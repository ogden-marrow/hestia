//! Is the backup working, and does anyone need to be told? The one place that policy lives (`lifestream backup-state`).
//! Inputs, all untrusted files: `<share>/hestia/watch.json` and `watch-history.jsonl` (written by the watcher) and
//! `<share>/hestia/notified.json` (the episode a notification was already sent for). Output: one JSON line with a
//! state, a plain sentence and a yes/no for "send a desktop notification now". No file contents and no paths are ever
//! printed: the sentence is chosen from a fixed list by the kind of failure, never copied from the watcher's text.
//! Also read, offline and cheap: the home repository's git config and commit times (found through the settings file's
//! `home=`, like the rest of the engine) and `<share>/hestia/private-check.json`, the last definite answer (sign-in's or the watcher's) to "is the push
//! target a private repository of yours". A backup only on the same disk is not a backup: no verified private remote is
//! `local_only`, and commits that have waited over a day to be pushed are `failing`.

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// No successful run for this long, while the timer should have fired many times: the backup is stale.
pub const STALE_AFTER: i64 = 36 * 3600;
/// A problem must last this long before anyone is told (not on the first blip).
pub const NOTIFY_AFTER: i64 = 6 * 3600;
/// A new home repository gets this long after its first commit to be signed in, and a commit gets this long to be pushed.
pub const GRACE: i64 = 24 * 3600;
/// Only the newest end of the history is read.
const READ_CAP: u64 = 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct State {
    pub state: &'static str,
    pub since: Option<i64>,
    pub reason: Option<String>,
    pub failing_runs: usize,
    pub last_ok: Option<i64>,
    pub notify: bool,
    pub rehearsal: Rehearsal,
}

/// What the size of the home repository adds (#229), beside the `State`: the measure, and whether the one notification that
/// it is nearly full is due. Advice only: it never changes the state, and it is told apart from `State::notify` (a problem).
#[derive(Debug, PartialEq, Clone, Default)]
pub struct Size {
    pub repo: Option<crate::reposize::RepoSize>,
    pub due: bool,
}

/// The last restore rehearsal (`<share>/hestia/rehearsal.json`, written by `rehearse.sh`). Only the time and the verdict are
/// read; the plain sentences in `problems` are never copied.
#[derive(Debug, PartialEq, Clone)]
pub struct Rehearsal {
    pub at: Option<i64>,
    /// `passed`, `failed` or `never` (no readable result yet)
    pub result: &'static str,
    pub age_days: Option<i64>,
}

/// A rehearsal older than this is worth a second line when the backup already needs you.
pub const REHEARSAL_OLD_DAYS: i64 = 14;

impl Rehearsal {
    fn never() -> Self {
        Rehearsal { at: None, result: "never", age_days: None }
    }
    /// A failed or overdue rehearsal: the one thing to add as a second line (only ever to a reason that already exists).
    fn second_line(&self) -> Option<&'static str> {
        match (self.result, self.age_days) {
            ("failed", _) => Some("Your last restore check failed: your backup may not restore. Open Hestia to see what to do."),
            (_, Some(d)) if d > REHEARSAL_OLD_DAYS => Some("Your backup has not been checked by a restore for more than two weeks."),
            _ => None,
        }
    }
}

fn rehearsal(dir: &Path, now: i64) -> Rehearsal {
    let Some(v) = read_tail(&dir.join("rehearsal.json")).and_then(|t| serde_json::from_str::<Value>(t.trim()).ok()) else { return Rehearsal::never() };
    let (Some(at), Some(result)) = (v["at"].as_i64(), v["result"].as_str()) else { return Rehearsal::never() };
    let result = match result {
        "passed" => "passed",
        "failed" => "failed",
        _ => return Rehearsal::never(),
    };
    Rehearsal { at: Some(at), result, age_days: Some(((now - at).max(0)) / 86400) }
}

impl State {
    fn quiet(state: &'static str, last_ok: Option<i64>) -> Self {
        State { state, since: None, reason: None, failing_runs: 0, last_ok, notify: false, rehearsal: Rehearsal::never() }
    }
    /// Does this state need a person (and so can it be an "episode")?
    pub fn needs_you(&self) -> bool {
        matches!(self.state, "failing" | "stale" | "local_only")
    }
    pub fn to_json(&self) -> String {
        let t = |s: Option<i64>| s.and_then(|s| DateTime::from_timestamp(s, 0)).map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, true));
        json!({"state": self.state, "since": t(self.since), "reason": self.reason, "failing_runs": self.failing_runs, "last_ok": t(self.last_ok), "notify": self.notify,
              "rehearsal": {"at": t(self.rehearsal.at), "result": self.rehearsal.result, "age_days": self.rehearsal.age_days}}).to_string()
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Ok,
    Failed,
    Routine, // waiting for a quiet moment, battery, git busy: neither good nor bad
}

fn read_tail(p: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    if len > READ_CAP {
        f.seek(SeekFrom::Start(len - READ_CAP)).ok()?;
    }
    let mut buf = Vec::new();
    f.take(READ_CAP).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn run_of(v: &Value) -> Option<(i64, Kind, String)> {
    let at = v["at"].as_i64()?;
    let result = v["result"].as_str()?;
    let kind = if result.starts_with("FAILED") {
        Kind::Failed
    } else if result.starts_with("ok") {
        Kind::Ok
    } else {
        Kind::Routine
    };
    Some((at, kind, result.to_string()))
}

/// Every run we can read, oldest first. A line that does not parse is skipped.
fn runs(dir: &Path) -> Vec<(i64, Kind, String)> {
    let mut out: Vec<_> = read_tail(&dir.join("watch-history.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| run_of(&v))
        .collect();
    // the last run's own file covers a history that is missing or behind
    if let Some(last) = read_tail(&dir.join("watch.json")).and_then(|t| serde_json::from_str::<Value>(t.trim()).ok()).and_then(|v| run_of(&v)) {
        if out.iter().all(|r| r.0 < last.0) {
            out.push(last);
        }
    }
    out.sort_by_key(|r| r.0);
    out
}

fn notified_episode(dir: &Path) -> Option<i64> {
    serde_json::from_str::<Value>(&read_tail(&dir.join("notified.json"))?).ok()?["episode"].as_i64()
}

fn hours(secs: i64) -> String {
    let h = (secs / 3600).max(1);
    if h < 48 { format!("about {h} hour{}", if h == 1 { "" } else { "s" }) } else { format!("about {} days", h / 24) }
}

/// A fixed sentence for the kind of failure. Nothing from the watcher's own words is copied (they can hold paths).
fn failure_sentence(result: &str) -> &'static str {
    let r = result.to_lowercase();
    if r.contains("offline") || r.contains("timed out") {
        "Your backup can't reach GitHub. Check your internet connection."
    } else if r.contains("signed out") {
        "Hestia is signed out of GitHub, so your backup can't be sent. Open Hestia to sign in again."
    } else if r.contains("repository is gone") {
        "GitHub says your backup repository no longer exists. Open Hestia to set it up again."
    } else if r.contains("is public") {
        "Your backup repository is public, so nothing is sent to it. Open Hestia to fix this."
    } else if r.contains("sso") {
        "Your organisation needs you to approve Hestia on GitHub."
    } else if r.contains("too big") {
        crate::reposize::REFUSED_SIZE
    } else if r.contains("secret") {
        "Hestia held your backup back because a file may hold a secret. Open Hestia to see what to do."
    } else {
        "Your backup keeps failing. Open Hestia to see why."
    }
}

/// The policy. `dir` is `<share>/hestia`; `now` is epoch seconds; `notifications` is the setting.
/// The restore rehearsal rides along: it never changes the state or `notify`; a failed or overdue one only adds a second line
/// to a reason that already exists (a healthy backup has no reason).
pub fn compute(dir: &Path, now: i64, notifications: bool) -> State {
    compute_in(dir, repo_dir().as_deref(), now, notifications)
}

/// `compute` for a given home repository (`None`: no opinion about it, only the watcher's files count).
pub fn compute_in(dir: &Path, repo: Option<&Path>, now: i64, notifications: bool) -> State {
    compute_sized(dir, repo, now, notifications, crate::reposize::budget_bytes()).0
}

/// `compute_in` with the repository's space budget given (bytes).
pub fn compute_sized(dir: &Path, repo: Option<&Path>, now: i64, notifications: bool, budget: u64) -> (State, Size) {
    let mut st = policy(dir, now, notifications);
    if !st.needs_you() {
        let local = repo.map_or(Local::NoOpinion, |r| local_view(r, dir, now));
        st = overlay(st, local, dir, notifications);
    }
    st.rehearsal = rehearsal(dir, now);
    if let (Some(r), Some(line)) = (st.reason.as_mut(), st.rehearsal.second_line()) {
        r.push('\n');
        r.push_str(line);
    }
    size_advice(st, repo, dir, budget, notifications)
}

/// #229: how big the home repository is. From 80% of its budget the reason says so (a second line when there already is one);
/// from 90% the one notification is due, once, until it falls below 80% again. It never changes `state`: it is advice.
fn size_advice(mut st: State, repo: Option<&Path>, dir: &Path, budget: u64, notifications: bool) -> (State, Size) {
    use crate::reposize::{advice, measure, NOTIFY_PERCENT, WARN_PERCENT};
    // the same gate as the rest of the home repository's judging: nothing to say until Hestia has made it
    let Some(r) = repo.filter(|r| r.join("tree.toml").is_file()).and_then(|r| measure(r, budget)) else { return (st, Size::default()) };
    let mut due = false;
    if r.percent >= WARN_PERCENT {
        let line = advice(r.percent);
        st.reason = Some(match st.reason.take() {
            Some(first) => format!("{first}\n{line}"),
            None => line,
        });
        due = r.percent >= NOTIFY_PERCENT && notifications && !size_told(dir);
    }
    (st, Size { repo: Some(r), due })
}

/// Was the size warning already told? One record, `notified-size.json`; removed when the repository is under 80% again.
fn size_told(dir: &Path) -> bool {
    dir.join("notified-size.json").is_file()
}

/// What the home repository itself says, read offline.
#[derive(Debug, PartialEq)]
enum Local {
    /// no home repository, or nothing committed yet: nothing to say
    NoOpinion,
    Fine,
    /// no verified private push target, past the sign-in grace; `since` = first commit + grace
    OnlyHere { since: i64 },
    /// a verified target, but the oldest unpushed commit is over a day old; `since` = its time + grace
    Unpushed { since: i64 },
    /// git cannot be read (broken repository, odd config)
    Garbage,
}

/// The home repository: `home=` in the settings file, else `~/Home` (what `watch.sh` and `home-repo.sh` decide).
fn repo_dir() -> Option<PathBuf> {
    crate::settings_home().or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join("Home")))
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The commit times (epoch seconds) git prints one per line; None if any line is not a number.
fn times(out: &str) -> Option<Vec<i64>> {
    out.lines().filter(|l| !l.trim().is_empty()).map(|l| l.trim().parse::<i64>().ok()).collect()
}

/// `owner/name` of a GitHub URL, the same way `watch.sh` takes it. Anything else (a token in the URL, another host) is None.
fn slug_of(url: &str) -> Option<String> {
    let u = url.trim();
    let rest = u.strip_prefix("https://github.com/").or_else(|| u.strip_prefix("git@github.com:"))?;
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let ok = rest.split('/').count() == 2 && rest.split('/').all(|p| !p.is_empty()) && rest.chars().all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c));
    ok.then(|| rest.to_string())
}

/// The ONE writer of `private-check.json` (#269): the last definite answer to "is `slug` a private repository of the person's".
/// Called by sign-in (adopting or creating the home repository, `ghrepo`) and by the watcher (`lifestream home record-private`).
/// Only a definite answer is ever recorded: callers never call it for an offline or signed-out check. Repository name and
/// yes/no only; written whole (a temporary file, then rename) so a reader never sees half of it.
pub fn record_private(dir: &Path, slug: &str, private: bool) -> Result<()> {
    if !crate::ghrepo::valid_full_name(slug) {
        anyhow::bail!("that is not a repository name (use owner/name)");
    }
    fs::create_dir_all(dir)?;
    let tmp = dir.join("private-check.json.tmp");
    fs::write(&tmp, json!({"at": Utc::now().timestamp(), "slug": slug, "private": private}).to_string() + "\n")?;
    fs::rename(&tmp, dir.join("private-check.json"))?;
    Ok(())
}

/// Did sign-in or the watcher last find `slug` to be a private repository of the person's? (`private-check.json`)
fn verified_private(dir: &Path, slug: &str) -> bool {
    let Some(v) = read_tail(&dir.join("private-check.json")).and_then(|t| serde_json::from_str::<Value>(t.trim()).ok()) else { return false };
    v["private"].as_bool() == Some(true) && v["slug"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(slug))
}

fn local_view(repo: &Path, dir: &Path, now: i64) -> Local {
    // the same gate as the watcher: nothing to judge until Hestia has made the home repository
    if !repo.join("tree.toml").is_file() || !repo.join(".git").exists() {
        return Local::NoOpinion;
    }
    if git(repo, &["rev-parse", "--git-dir"]).is_none() {
        return Local::Garbage;
    }
    if git(repo, &["rev-parse", "-q", "--verify", "HEAD"]).is_none() {
        return Local::NoOpinion; // nothing committed yet
    }
    let Some(first) = git(repo, &["log", "--max-parents=0", "--format=%ct", "HEAD"]).and_then(|o| times(&o)).and_then(|t| t.into_iter().min()) else { return Local::Garbage };
    let Some(remotes) = git(repo, &["remote"]) else { return Local::Garbage };
    let verified = if remotes.lines().any(|l| l.trim() == "origin") {
        let Some(url) = git(repo, &["remote", "get-url", "--push", "origin"]) else { return Local::Garbage };
        slug_of(&url).is_some_and(|s| verified_private(dir, &s))
    } else {
        false
    };
    if !verified {
        return if now - first > GRACE { Local::OnlyHere { since: first + GRACE } } else { Local::Fine };
    }
    let range = if git(repo, &["rev-parse", "-q", "--verify", "origin/main"]).is_some() { "origin/main..HEAD" } else { "HEAD" };
    let Some(unpushed) = git(repo, &["log", "--format=%ct", range]).and_then(|o| times(&o)) else { return Local::Garbage };
    match unpushed.into_iter().min() {
        Some(oldest) if now - oldest > GRACE => Local::Unpushed { since: oldest + GRACE },
        _ => Local::Fine,
    }
}

/// Fold what the repository says into the watcher's verdict (which is not failing or stale: those win, their sentence is the
/// more specific). The sentences are fixed; nothing from git is copied.
fn overlay(st: State, local: Local, dir: &Path, notifications: bool) -> State {
    let (state, since, sentence) = match local {
        Local::NoOpinion | Local::Fine => return st,
        Local::Garbage => return State::quiet("unknown", st.last_ok),
        Local::OnlyHere { since } => ("local_only", since, "Your backup is only on this computer. Sign in to keep a private copy online."),
        Local::Unpushed { since } => ("failing", since, "Your newest changes have not reached your private copy for over a day."),
    };
    let notify = notifications && notified_episode(dir) != Some(since);
    State { state, since: Some(since), reason: Some(sentence.to_string()), failing_runs: 0, last_ok: st.last_ok, notify, rehearsal: Rehearsal::never() }
}

fn policy(dir: &Path, now: i64, notifications: bool) -> State {
    let all = runs(dir);
    let real: Vec<_> = all.iter().filter(|r| r.1 != Kind::Routine).collect();
    let last_ok = real.iter().rev().find(|r| r.1 == Kind::Ok).map(|r| r.0);
    let Some(latest) = real.last() else { return State::quiet("unknown", None) };
    let notified = notified_episode(dir);
    let (state, since, runs_n, sentence) = if latest.1 == Kind::Failed {
        let n = real.iter().rev().take_while(|r| r.1 == Kind::Failed).count();
        let mut since = real[real.len() - n].0;
        // the history keeps 200 runs: a failure that outlasts it must not look like a new episode
        if n == real.len() {
            if let Some(e) = notified.filter(|e| *e <= since) {
                since = e;
            }
        }
        ("failing", since, n, failure_sentence(&latest.2).to_string())
    } else {
        match last_ok {
            Some(ok) if now - ok > STALE_AFTER => ("stale", ok + STALE_AFTER, 0, "No backup has finished lately. Is the computer off, or has Hestia's timer stopped? Open Hestia to check.".to_string()),
            Some(_) => return State::quiet("ok", last_ok),
            None => return State::quiet("unknown", None),
        }
    };
    let age = (now - since).max(0);
    let reason = if state == "failing" { format!("{} It has not worked for {}.", sentence, hours(age)) } else { format!("{} Nothing has finished for {}.", sentence, hours(now - last_ok.unwrap_or(since))) };
    let notify = notifications && age >= NOTIFY_AFTER && notified != Some(since);
    State { state, since: Some(since), reason: Some(reason), failing_runs: runs_n, last_ok, notify, rehearsal: Rehearsal::never() }
}

/// `<share>/hestia`: where the watcher keeps its files.
pub fn dir_of(share: Option<PathBuf>) -> Result<PathBuf> {
    Ok(share.or_else(crate::share_dir).context("no data folder (is HOME set?)")?.join("hestia"))
}

/// The words of the one desktop notification, for everyone who sends it (the watcher after each run and the tray every
/// minute, both through `tell_in`). The body of "needs you" is the state's own plain sentence.
pub const TITLE: &str = "Hestia: your backup needs you";
/// The title of the one notification that the private repository is nearly full (#229).
pub const TITLE_SIZE: &str = "Hestia: your private backup is getting big";
/// The one quiet line when a told problem is over.
pub const RECOVERED_TITLE: &str = "Hestia";
pub const RECOVERED_BODY: &str = "Your backup is working again.";

/// What `tell_in` sent.
#[derive(Debug, PartialEq)]
pub enum Told {
    Nothing,
    NeedsYou,
    Recovered,
}

/// Decide, send at most one notification, and remember it: the one place that does (#225, #252). The watcher calls it after
/// every run (`backup-state --notify`) and the tray every minute, so a stopped timer or a dead watcher is still told. An
/// exclusive lock on `notified.lock` makes decide-send-remember one at a time, so the tray and the watcher never both tell
/// the same episode. `send(urgency, title, body)` is true when the notification went out; only then is the episode recorded.
pub fn tell_in(dir: &Path, repo: Option<&Path>, now: i64, on: bool, send: &mut dyn FnMut(&str, &str, &str) -> bool) -> Result<(State, Told)> {
    tell_sized(dir, repo, now, on, crate::reposize::budget_bytes(), send).map(|(st, told, _)| (st, told))
}

/// `tell_in` with the repository's space budget given (bytes).
pub fn tell_sized(dir: &Path, repo: Option<&Path>, now: i64, on: bool, budget: u64, send: &mut dyn FnMut(&str, &str, &str) -> bool) -> Result<(State, Told, Size)> {
    fs::create_dir_all(dir)?;
    let lock = fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("notified.lock"))?;
    lock.lock()?;
    let (mut st, mut size) = compute_sized(dir, repo, now, on, budget);
    let size_line = size.repo.as_ref().map(|r| crate::reposize::advice(r.percent));
    let told = if st.state == "ok" {
        if mark(dir, &st)? && on && send("low", RECOVERED_TITLE, RECOVERED_BODY) {
            Told::Recovered
        } else if let (true, Some(line)) = (size.due, size_line.as_deref()) {
            // the repository is nearly full: the one piece of advice that is told while the backup itself is fine
            if send("normal", TITLE_SIZE, line) { mark_size(dir)?; size.due = false; Told::NeedsYou } else { Told::Nothing }
        } else {
            Told::Nothing
        }
    } else if st.notify {
        // a second line (the restore check, the size advice) joins the first in a one-line notification
        let body = st.reason.as_deref().unwrap_or_default().replace('\n', " ");
        if !body.is_empty() && send("normal", TITLE, &body) {
            mark(dir, &st)?;
            if size.due {
                mark_size(dir)?;
                size.due = false;
            }
            st.notify = false;
            Told::NeedsYou
        } else {
            Told::Nothing
        }
    } else if let (true, Some(line)) = (size.due, size_line.as_deref()) {
        // a problem exists but is not yet due; the size advice alone is
        if send("normal", TITLE_SIZE, line) { mark_size(dir)?; size.due = false; Told::NeedsYou } else { Told::Nothing }
    } else {
        Told::Nothing
    };
    if size.repo.as_ref().is_some_and(|r| r.percent < crate::reposize::WARN_PERCENT) {
        let _ = fs::remove_file(dir.join("notified-size.json"));
    }
    Ok((st, told, size))
}

/// One desktop notification through `notify-send`; false when it could not be sent (no notify-send, no session).
pub fn desktop(urgency: &str, title: &str, body: &str) -> bool {
    Command::new("notify-send")
        .args(["-u", urgency, "-a", "Hestia", title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn notifications_on() -> bool {
    crate::setting("notifications").as_deref() != Some("off")
}

/// For the tray, every minute: tell if it is due (the same `tell_in` as the watcher, so a stopped timer is still told, #252),
/// then the plain sentence when the backup needs a person (failing, stale, or local_only after its grace), else None.
pub fn check() -> Option<String> {
    let dir = dir_of(None).ok()?;
    let now = Utc::now().timestamp();
    let st = tell_in(&dir, repo_dir().as_deref(), now, notifications_on(), &mut desktop).map_or_else(|_| compute(&dir, now, true), |(st, _)| st);
    if st.needs_you() { st.reason } else { None }
}

fn mark_size(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    let tmp = dir.join("notified-size.json.tmp");
    fs::write(&tmp, "{\"told\":true}\n")?;
    fs::rename(&tmp, dir.join("notified-size.json"))?;
    Ok(())
}

/// Remember that this episode was told (a problem), or forget it (the backup works again). Unknown changes nothing.
/// True when it just closed an episode that had been told.
pub fn mark(dir: &Path, st: &State) -> Result<bool> {
    let p = dir.join("notified.json");
    match (st.state, st.since) {
        ("ok", _) => return Ok(fs::remove_file(&p).is_ok()),
        ("failing" | "stale" | "local_only", Some(since)) => {
            fs::create_dir_all(dir)?;
            let tmp = dir.join("notified.json.tmp");
            fs::write(&tmp, json!({"episode": since}).to_string() + "\n")?;
            fs::rename(&tmp, &p)?;
        }
        _ => {}
    }
    Ok(false)
}

/// `backup-state`: print the state; with `notify`, first tell if it is due (`tell_in`).
pub fn cmd(share: Option<PathBuf>, notify: bool) -> Result<()> {
    let dir = dir_of(share)?;
    let on = notifications_on();
    let now = Utc::now().timestamp();
    let budget = crate::reposize::budget_bytes();
    let (st, size) = if notify {
        let (st, _, size) = tell_sized(&dir, repo_dir().as_deref(), now, on, budget, &mut desktop)?;
        (st, size)
    } else {
        compute_sized(&dir, repo_dir().as_deref(), now, on, budget)
    };
    // the largest files are only listed here, for the person looking (cached; the tray's every-minute check never scans)
    let full = size.repo.as_ref().and_then(|_| repo_dir()).and_then(|r| crate::reposize::measure_full(&r, budget, &dir));
    println!("{}", report(&st, &dir, crate::coverage::missing_count(), full, size.due));
    Ok(())
}

/// The line `backup-state` prints: the state plus `left_out` (`{"count":N,"by_why":{...}}`, from the left-out lists in `dir`:
/// counts only, never a path). It never changes the state or `notify`: something left out is not a failing backup.
pub fn report(st: &State, dir: &Path, coverage_missing: usize, repo: Option<crate::reposize::RepoSize>, size_due: bool) -> String {
    let mut v: Value = serde_json::from_str(&st.to_json()).unwrap_or_else(|_| json!({}));
    v["left_out"] = crate::leftout::summary_json(dir);
    // #228: how many places that matter are not captured (`lifestream coverage`); a count, never a path, never the state
    v["coverage"] = json!({"missing": coverage_missing});
    // #229: `repo` (size, budget, percent, the largest files); advice only, it never changes the state
    v["repo"] = repo.map_or(Value::Null, |r| r.to_json());
    // the nearly-full notification is due (from 90%, once per episode): `notify` says "a notification is due", either kind
    v["notify"] = json!(st.notify || size_due);
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3600;
    const NOW: i64 = 2_000_000_000;

    /// The watcher-only tests: no home repository, so nothing here can read the real one.
    fn compute(d: &Path, now: i64, notifications: bool) -> State {
        compute_in(d, None, now, notifications)
    }

    /// a fresh folder under the temp dir, one per call
    fn fresh() -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("ls-backup-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn dir_with(lines: &[(i64, &str)]) -> PathBuf {
        let d = fresh();
        let hist: String = lines.iter().map(|(a, r)| format!("{}\n", json!({"at": a, "result": r, "commits": 0}))).collect();
        fs::write(d.join("watch-history.jsonl"), hist).unwrap();
        d
    }

    #[test]
    fn ok_never_notifies() {
        let d = dir_with(&[(NOW - H, "ok: 1 commit(s), pushed")]);
        let s = compute(&d, NOW, true);
        assert_eq!((s.state, s.notify, s.reason), ("ok", false, None));
        assert_eq!(s.last_ok, Some(NOW - H));
    }

    #[test]
    fn failing_waits_six_hours_then_tells_once() {
        let f = "FAILED: offline: push could not reach GitHub, will retry";
        let d = dir_with(&[(NOW - 10 * H, "ok: 0 commit(s), up to date"), (NOW - 5 * H, f), (NOW - 4 * H, f), (NOW, f)]);
        let s = compute(&d, NOW, true);
        assert_eq!((s.state, s.failing_runs, s.since, s.notify), ("failing", 3, Some(NOW - 5 * H), false));
        let s = compute(&d, NOW + 2 * H, true);
        assert!(s.notify, "7 hours in");
        assert!(s.reason.as_deref().unwrap().contains("internet"));
        mark(&d, &s).unwrap();
        assert!(!compute(&d, NOW + 3 * H, true).notify, "already told for this episode");
        assert!(!compute(&d, NOW + 2 * H, false).notify, "notifications are off");
        // ok again clears; a new failure is a new episode
        assert!(mark(&d, &State::quiet("ok", None)).unwrap(), "a told episode was closed");
        assert!(!mark(&d, &State::quiet("ok", None)).unwrap(), "nothing left to close");
        assert!(notified_episode(&d).is_none());
    }

    #[test]
    fn a_failure_that_outlasts_the_history_is_one_episode() {
        let f = "FAILED: x";
        let d = dir_with(&[(NOW, f)]);
        fs::write(d.join("notified.json"), r#"{"episode":1999900000}"#).unwrap();
        let s = compute(&d, NOW + 10 * H, true);
        assert_eq!((s.since, s.notify), (Some(1_999_900_000), false));
    }

    #[test]
    fn stale_when_nothing_finished_for_a_day_and_a_half() {
        let d = dir_with(&[(NOW - 40 * H, "ok: 0 commit(s), up to date"), (NOW - 39 * H, "busy: waiting for a quieter moment")]);
        let s = compute(&d, NOW, true);
        assert_eq!((s.state, s.since, s.notify), ("stale", Some(NOW - 4 * H), false));
        assert!(compute(&d, NOW + 2 * H, true).notify);
    }

    #[test]
    fn garbage_or_missing_files_are_unknown_and_quiet() {
        let d = fresh();
        assert_eq!(compute(&d, NOW, true).state, "unknown");
        fs::write(d.join("watch-history.jsonl"), "not json\n{\"at\":\"x\"}\n\u{0}\u{1}").unwrap();
        fs::write(d.join("watch.json"), "{{{{").unwrap();
        let s = compute(&d, NOW, true);
        assert_eq!((s.state, s.notify), ("unknown", false));
    }

    #[test]
    fn left_out_is_counted_by_reason_without_paths_and_never_changes_the_state() {
        let d = dir_with(&[(NOW - H, "ok: 1 commit(s), pushed")]);
        let r = report(&compute(&d, NOW, true), &d, 4, None, false);
        assert!(r.contains(r#""left_out":{"by_why":{"link_outside_home":0,"#) && r.contains(r#""count":0}"#), "{r}");
        fs::write(d.join("skipped.jsonl"), concat!(r#"{"why":"too_large","path":".config/secretive-name","since":1,"bytes":9,"limit":1}"#, "\n", "garbage\n", r#"{"why":"private_by_rule","path":".ssh/config","since":1}"#, "\n")).unwrap();
        fs::write(d.join("withheld.jsonl"), r#"{"why":"withheld_secret_lines","path":".bashrc","since":1,"count":2}"#).unwrap();
        let s = compute(&d, NOW, true);
        let r = report(&s, &d, 0, None, false);
        let v: Value = serde_json::from_str(&r).unwrap();
        assert_eq!((v["state"].as_str(), v["notify"].as_bool()), (Some("ok"), Some(false)), "left out is not a failing backup");
        assert_eq!(v["left_out"]["count"], 3);
        assert_eq!((v["left_out"]["by_why"]["too_large"].as_u64(), v["left_out"]["by_why"]["private_by_rule"].as_u64(), v["left_out"]["by_why"]["withheld_secret_lines"].as_u64()), (Some(1), Some(1), Some(1)));
        assert_eq!(v["coverage"]["missing"], 0, "the count rides along");
        assert!(report(&s, &d, 4, None, false).contains(r#""coverage":{"missing":4}"#));
        assert!(!r.contains("secretive") && !r.contains(".ssh") && !r.contains("bashrc"), "counts only, never a path: {r}");
    }

    fn with_rehearsal(d: &Path, at: i64, result: &str) {
        fs::write(d.join("rehearsal.json"), json!({"at": at, "result": result, "checked": 9, "problems": ["/home/me/.ssh/id_rsa ghp_abcdefghijklmnopqrstuvwxyz0123456789"], "repo_commit": "abc1234"}).to_string()).unwrap();
    }

    #[test]
    fn no_rehearsal_yet_is_never_and_adds_nothing() {
        let d = dir_with(&[(NOW - 9 * H, "FAILED: offline: x")]);
        let s = compute(&d, NOW, true);
        assert_eq!(s.rehearsal, Rehearsal::never());
        assert!(!s.reason.clone().unwrap().contains('\n'));
        assert!(s.to_json().contains(r#""rehearsal":{"age_days":null,"at":null,"result":"never"}"#), "{}", s.to_json());
    }

    #[test]
    fn a_passed_rehearsal_is_reported_with_its_age() {
        let d = dir_with(&[(NOW - H, "ok: 1 commit(s), pushed")]);
        with_rehearsal(&d, NOW - 3 * 86400 - 5, "passed");
        let s = compute(&d, NOW, true);
        assert_eq!((s.state, s.rehearsal.result, s.rehearsal.age_days), ("ok", "passed", Some(3)));
        assert!(s.reason.is_none());
        assert!(s.to_json().contains(r#""age_days":3"#));
    }

    #[test]
    fn a_failed_or_overdue_rehearsal_is_only_a_second_line_and_never_makes_ok_failing() {
        let ok = dir_with(&[(NOW - H, "ok: 1 commit(s), pushed")]);
        with_rehearsal(&ok, NOW - H, "failed");
        let s = compute(&ok, NOW, true);
        assert_eq!((s.state, s.notify, s.reason, s.rehearsal.result), ("ok", false, None, "failed"));
        let old = dir_with(&[(NOW - H, "ok: 1 commit(s), pushed")]);
        with_rehearsal(&old, NOW - 15 * 86400, "passed");
        let s = compute(&old, NOW, true);
        assert_eq!((s.state, s.reason), ("ok", None));
        assert_eq!(s.rehearsal.age_days, Some(15));
        // a backup that already needs you gets the second line, after the first
        let bad = dir_with(&[(NOW - 9 * H, "FAILED: offline: x")]);
        with_rehearsal(&bad, NOW - H, "failed");
        let s = compute(&bad, NOW, true);
        let r = s.reason.clone().unwrap();
        let lines: Vec<_> = r.lines().collect();
        assert_eq!(lines.len(), 2, "{r}");
        assert!(lines[0].contains("internet") && lines[1].contains("restore check failed"), "{r}");
        assert!(s.notify, "the notification policy is unchanged");
        // a fresh pass adds nothing; an old pass says it has been a while
        with_rehearsal(&bad, NOW - H, "passed");
        assert_eq!(compute(&bad, NOW, true).reason.unwrap().lines().count(), 1);
        with_rehearsal(&bad, NOW - 20 * 86400, "passed");
        assert!(compute(&bad, NOW, true).reason.unwrap().contains("two weeks"));
    }

    #[test]
    fn a_garbage_rehearsal_file_is_never_and_its_words_are_never_copied() {
        let d = dir_with(&[(NOW - 9 * H, "FAILED: offline: x")]);
        for junk in ["{{{{", r#"{"at":"x","result":"passed"}"#, r#"{"at":1,"result":"bogus"}"#] {
            fs::write(d.join("rehearsal.json"), junk).unwrap();
            assert_eq!(compute(&d, NOW, true).rehearsal, Rehearsal::never(), "{junk}");
        }
        with_rehearsal(&d, NOW - H, "failed");
        let j = compute(&d, NOW, true).to_json();
        assert!(!j.contains("ghp_") && !j.contains(".ssh") && !j.contains("abc1234"), "{j}");
    }

    #[test]
    fn the_sentence_never_copies_the_watchers_words() {
        let d = dir_with(&[(NOW - 9 * H, "FAILED: git commit failed: /home/me/secret ghp_abcdefghijklmnopqrstuvwxyz0123456789")]);
        let r = compute(&d, NOW, true).reason.unwrap();
        assert!(!r.contains('/') && !r.contains("ghp_") && !r.contains("secret ghp"), "{r}");
    }

    // ---- #252: the one notifier (`tell_in`), run by the watcher after each run and by the tray every minute.

    /// `tell_in` with a recording sender (never the real notify-send)
    fn told(d: &Path, now: i64, on: bool, sent: &mut Vec<(String, String, String)>) -> Told {
        assert!(d.starts_with(std::env::temp_dir()));
        tell_in(d, None, now, on, &mut |u, t, b| {
            sent.push((u.into(), t.into(), b.into()));
            true
        })
        .unwrap()
        .1
    }

    #[test]
    fn a_watcher_that_never_runs_for_two_days_is_told_once_and_recovery_once() {
        let d = dir_with(&[(NOW - 48 * H, "ok: 0 commit(s), up to date")]);
        let mut sent = vec![];
        assert_eq!(told(&d, NOW, true, &mut sent), Told::NeedsYou);
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].0.as_str(), sent[0].1.as_str()), ("normal", TITLE));
        assert!(sent[0].2.contains("timer") && !sent[0].2.contains('/'), "{}", sent[0].2);
        // the tray every minute and the watcher after its runs: the same episode, never told again
        for m in 1..5 {
            assert_eq!(told(&d, NOW + m * 60, true, &mut sent), Told::Nothing);
        }
        assert_eq!(sent.len(), 1);
        // it works again: one quiet line, the episode forgotten, then quiet
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW + H, "result": OK_RUN, "commits": 1}))).unwrap();
        assert_eq!(told(&d, NOW + H, true, &mut sent), Told::Recovered);
        assert_eq!(sent[1], ("low".into(), RECOVERED_TITLE.into(), RECOVERED_BODY.into()));
        assert!(notified_episode(&d).is_none());
        assert_eq!(told(&d, NOW + 2 * H, true, &mut sent), Told::Nothing);
        assert_eq!(sent.len(), 2);
    }

    #[test]
    fn tell_respects_off_and_only_remembers_what_was_sent() {
        let d = dir_with(&[(NOW - 48 * H, OK_RUN)]);
        let mut sent = vec![];
        assert_eq!(told(&d, NOW, false, &mut sent), Told::Nothing);
        assert!(sent.is_empty() && notified_episode(&d).is_none(), "notifications=off: nothing sent, nothing remembered");
        // a notification that could not be sent is not remembered: the next check tries again
        let (st, t) = tell_in(&d, None, NOW, true, &mut |_, _, _| false).unwrap();
        assert_eq!((st.notify, t), (true, Told::Nothing));
        assert!(notified_episode(&d).is_none());
        assert_eq!(told(&d, NOW, true, &mut sent), Told::NeedsYou);
    }

    #[test]
    fn tray_and_watcher_at_the_same_moment_tell_once() {
        let d = dir_with(&[(NOW - 10 * H, OK_RUN), (NOW - 7 * H, "FAILED: offline: x")]);
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (d, count) = (d.clone(), count.clone());
                std::thread::spawn(move || {
                    tell_in(&d, None, NOW, true, &mut |_, _, _| {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        true
                    })
                    .unwrap();
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1, "one episode, one notification");
    }

    // ---- #256: a backup only on this disk is not a backup. Every repository below lives in a temp folder; git is
    // told to ignore the real user and system config, and nothing here reads HOME.

    const LOCAL_ONLY: &str = "Your backup is only on this computer. Sign in to keep a private copy online.";
    const UNPUSHED: &str = "Your newest changes have not reached your private copy for over a day.";

    fn git_in(r: &Path, at: i64, args: &[&str]) {
        assert!(r.starts_with(std::env::temp_dir()), "the test repository must be under the temp dir: {r:?}");
        let date = format!("@{at} +0000");
        let o = Command::new("git")
            .arg("-C")
            .arg(r)
            .args(["-c", "user.name=t", "-c", "user.email=t@t.t", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    }

    fn commit(r: &Path, at: i64) {
        let n = fs::read_dir(r).unwrap().count();
        fs::write(r.join(format!("f{n}.txt")), format!("{at}")).unwrap();
        git_in(r, at, &["add", "-A"]);
        git_in(r, at, &["commit", "-q", "-m", "machine: change"]);
    }

    /// (hestia data dir, home repository whose first commit is `first_h` hours before NOW, with a tree.toml)
    fn home_repo(first_h: i64) -> (PathBuf, PathBuf) {
        let d = fresh();
        let r = d.join("repo");
        fs::create_dir_all(&r).unwrap();
        git_in(&r, NOW, &["init", "-q"]);
        fs::write(r.join("tree.toml"), "").unwrap();
        git_in(&r, NOW, &["add", "-A"]);
        git_in(&r, NOW - first_h * H, &["commit", "-q", "-m", "init"]);
        // the watcher has been running fine (tests that need otherwise overwrite this)
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - H, "result": OK_RUN, "commits": 1}))).unwrap();
        (d, r)
    }

    fn with_remote(r: &Path, url: &str) {
        git_in(r, NOW, &["remote", "add", "origin", url]);
    }

    fn verified(d: &Path, slug: &str, private: bool) {
        fs::write(d.join("private-check.json"), json!({"at": NOW, "slug": slug, "private": private}).to_string()).unwrap();
    }

    fn pushed(r: &Path) {
        git_in(r, NOW, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    fn judge(d: &Path, r: &Path, now: i64) -> State {
        compute_in(d, Some(r), now, true)
    }

    const OK_RUN: &str = "ok: 1 commit(s), pushed";

    #[test]
    fn a_fresh_repository_with_no_remote_is_fine_inside_the_grace_and_local_only_after() {
        let (d, r) = home_repo(2);
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - H, "result": "ok: 0 commit(s) (no remote yet)", "commits": 0}))).unwrap();
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.notify, s.reason), ("ok", false, None), "2 hours in: signing in is not expected yet");
        let (d, r) = home_repo(23);
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.notify), ("ok", false), "just inside the grace");
        let (d, r) = home_repo(25);
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.reason.as_deref(), s.notify, s.since), ("local_only", Some(LOCAL_ONLY), true, Some(NOW - 25 * H + 24 * H)));
        assert!(s.needs_you(), "the tray treats it as needs-you");
        assert_eq!(s.failing_runs, 0);
        assert!(s.to_json().contains(r#""state":"local_only""#));
    }

    #[test]
    fn local_only_notifies_once_per_episode_and_respects_notifications_off() {
        let (d, r) = home_repo(30);
        assert!(!compute_in(&d, Some(&r), NOW, false).notify, "notifications=off");
        let s = judge(&d, &r, NOW);
        assert!(s.notify);
        mark(&d, &s).unwrap();
        assert_eq!(notified_episode(&d), s.since);
        let again = judge(&d, &r, NOW + 5 * H);
        assert_eq!((again.state, again.notify), ("local_only", false), "told once for this episode");
        // signing in (a verified remote that is pushed) closes it
        with_remote(&r, "https://github.com/ada/home.git");
        verified(&d, "ada/home", true);
        pushed(&r);
        let ok = judge(&d, &r, NOW + 6 * H);
        assert_eq!(ok.state, "ok");
        assert!(mark(&d, &ok).unwrap(), "the told episode was closed");
        assert!(notified_episode(&d).is_none());
    }

    #[test]
    fn a_remote_nobody_verified_is_still_local_only() {
        let url = "https://github.com/ada/home.git";
        // never checked
        let (d, r) = home_repo(30);
        with_remote(&r, url);
        pushed(&r);
        assert_eq!(judge(&d, &r, NOW).state, "local_only");
        // checked: not private
        verified(&d, "ada/home", false);
        assert_eq!(judge(&d, &r, NOW).state, "local_only");
        // verified, but for another repository (the remote was swapped)
        verified(&d, "ada/other", true);
        assert_eq!(judge(&d, &r, NOW).state, "local_only");
        // not GitHub at all, and GitHub URLs the watcher would not read as owner/name
        for u in ["https://example.com/ada/home.git", "ssh://github.com/ada/home.git", "https://github.com/ada/home/extra.git", "/tmp/somewhere/bare.git"] {
            git_in(&r, NOW, &["remote", "set-url", "origin", u]);
            verified(&d, "ada/home", true);
            let s = judge(&d, &r, NOW);
            assert_eq!(s.state, "local_only", "{u}");
            assert!(!s.to_json().contains("github") && !s.to_json().contains("example.com"), "the URL is never printed");
        }
        // garbage in the record is not a verification
        fs::write(d.join("private-check.json"), "{{{{").unwrap();
        git_in(&r, NOW, &["remote", "set-url", "origin", url]);
        assert_eq!(judge(&d, &r, NOW).state, "local_only");
        // the remote is removed after being verified
        verified(&d, "ada/home", true);
        assert_eq!(judge(&d, &r, NOW).state, "ok");
        git_in(&r, NOW, &["remote", "remove", "origin"]);
        assert_eq!(judge(&d, &r, NOW).state, "local_only");
    }

    #[test]
    fn a_verified_remote_with_everything_pushed_is_ok_and_ssh_urls_count() {
        for url in ["https://github.com/ada/home.git", "git@github.com:Ada/Home.git", "https://github.com/ada/home"] {
            let (d, r) = home_repo(100);
            with_remote(&r, url);
            verified(&d, "ada/home", true);
            pushed(&r);
            let s = judge(&d, &r, NOW);
            assert_eq!((s.state, s.notify, s.reason), ("ok", false, None), "{url}");
        }
    }

    #[test]
    fn commits_unpushed_for_over_a_day_are_failing_and_younger_ones_are_fine() {
        let (d, r) = home_repo(100);
        with_remote(&r, "https://github.com/ada/home.git");
        verified(&d, "ada/home", true);
        pushed(&r);
        commit(&r, NOW - 23 * H);
        assert_eq!(judge(&d, &r, NOW).state, "ok", "23 hours is inside the day");
        let (d, r) = home_repo(100);
        with_remote(&r, "https://github.com/ada/home.git");
        verified(&d, "ada/home", true);
        pushed(&r);
        commit(&r, NOW - 25 * H);
        commit(&r, NOW - H);
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.reason.as_deref(), s.notify, s.since), ("failing", Some(UNPUSHED), true, Some(NOW - 25 * H + 24 * H)));
        assert!(s.needs_you());
        // told once
        mark(&d, &s).unwrap();
        assert!(!judge(&d, &r, NOW + H).notify);
        // pushed: clears
        pushed(&r);
        assert_eq!(judge(&d, &r, NOW + 2 * H).state, "ok");
        // a remote that was never fetched or pushed (no origin/main yet): everything is unpushed
        let (d, r) = home_repo(30);
        with_remote(&r, "https://github.com/ada/home.git");
        verified(&d, "ada/home", true);
        assert_eq!(judge(&d, &r, NOW).state, "failing");
    }

    #[test]
    fn failing_and_stale_from_the_watcher_win_over_the_repository() {
        let f = "FAILED: offline: push could not reach GitHub, will retry";
        // local_only conditions too, but the watcher's own sentence is the more specific one
        let (d, r) = home_repo(40);
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - 8 * H, "result": f, "commits": 0}))).unwrap();
        let s = judge(&d, &r, NOW);
        assert_eq!(s.state, "failing");
        assert!(s.reason.unwrap().contains("internet"));
        // stale likewise
        let (d, r) = home_repo(100);
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - 40 * H, "result": OK_RUN, "commits": 0}))).unwrap();
        assert_eq!(judge(&d, &r, NOW).state, "stale");
        // a healthy watcher does not hide a local-only backup
        let (d, r) = home_repo(40);
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - H, "result": "ok: 0 commit(s) (no remote yet)", "commits": 0}))).unwrap();
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.last_ok), ("local_only", Some(NOW - H)));
    }

    #[test]
    fn the_rehearsal_second_line_rides_along_on_local_only() {
        let (d, r) = home_repo(40);
        with_rehearsal(&d, NOW - H, "failed");
        let s = judge(&d, &r, NOW);
        let reason = s.reason.unwrap();
        assert!(reason.starts_with(LOCAL_ONLY) && reason.lines().count() == 2, "{reason}");
    }

    #[test]
    fn garbage_git_state_is_unknown_never_a_panic_and_never_a_notification() {
        // a .git that is not a repository
        let d = fresh();
        let r = d.join("repo");
        fs::create_dir_all(r.join(".git")).unwrap();
        fs::write(r.join("tree.toml"), "").unwrap();
        fs::write(r.join(".git/HEAD"), "\u{0}\u{1}garbage").unwrap();
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": NOW - H, "result": OK_RUN, "commits": 1}))).unwrap();
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.notify, s.reason), ("unknown", false, None));
        // .git is a file with junk
        let r2 = d.join("repo2");
        fs::create_dir_all(&r2).unwrap();
        fs::write(r2.join("tree.toml"), "").unwrap();
        fs::write(r2.join(".git"), "gitdir: /does/not/exist").unwrap();
        let s = judge(&d, &r2, NOW);
        assert_eq!((s.state, s.notify), ("unknown", false));
        // a good repository with a broken config
        let (d, r) = home_repo(40);
        fs::write(r.join(".git/config"), "[remote \"origin\"\n\u{0}garbage = =").unwrap();
        let s = judge(&d, &r, NOW);
        assert_eq!((s.state, s.notify), ("unknown", false));
        // a missing folder, a folder without tree.toml and a repository with no commit say nothing
        let d = fresh();
        assert_eq!(compute_in(&d, Some(&d.join("nope")), NOW, true).state, "unknown");
        let empty = d.join("empty");
        fs::create_dir_all(&empty).unwrap();
        git_in(&empty, NOW, &["init", "-q"]);
        fs::write(empty.join("tree.toml"), "").unwrap();
        let s = compute_in(&d, Some(&empty), NOW, true);
        assert_eq!((s.state, s.notify), ("unknown", false), "nothing committed yet");
    }

    #[test]
    fn the_repository_is_found_through_the_settings_file_like_everywhere_else() {
        let home = fresh();
        let text = "home=~/Documents/MyHome\nnotifications=off\n";
        assert_eq!(crate::parse_settings_home(text, &home), Some(home.join("Documents/MyHome")));
    }

    #[test]
    fn the_one_writer_records_what_backup_state_reads_and_refuses_a_non_name() {
        let d = fresh().join("hestia"); // not there yet: the writer makes it
        record_private(&d, "Ada/Home", true).unwrap();
        assert!(verified_private(&d, "ada/home") && !d.join("private-check.json.tmp").exists());
        record_private(&d, "ada/home", false).unwrap();
        assert!(!verified_private(&d, "ada/home"), "the newest definite answer wins");
        for bad in ["", "ada", "ada/home/x", "ada/\"home", "ada/ho me", "../x"] {
            assert!(record_private(&d, bad, true).is_err(), "{bad}");
        }
        let v: Value = serde_json::from_str(&fs::read_to_string(d.join("private-check.json")).unwrap()).unwrap();
        assert_eq!((v["slug"].as_str(), v["private"].as_bool()), (Some("ada/home"), Some(false)), "a refused record changes nothing");
        assert_eq!(v.as_object().unwrap().len(), 3, "time, name and yes/no only: {v}");
    }

    // ---- #229: the size of the private repository

    /// a home repository (tree.toml and one incompressible file, committed now) and a data folder; returns (share, repo, bytes)
    fn sized_home(tag: &str) -> (PathBuf, PathBuf, u64) {
        let d = fresh();
        let r = d.join(format!("home-{tag}"));
        fs::create_dir_all(&r).unwrap();
        let g = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&r).args(["-c", "user.email=t@t.t", "-c", "user.name=t", "-c", "commit.gpgsign=false"]).args(a).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
        g(&["init", "-q", "-b", "main"]);
        fs::write(r.join("tree.toml"), "").unwrap();
        let mut x = 12345u32;
        let blob: Vec<u8> = (0..400_000u32).map(|_| { x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (x >> 24) as u8 }).collect();
        fs::write(r.join("big.bin"), blob).unwrap();
        g(&["add", "-A"]);
        g(&["commit", "-q", "-m", "x"]);
        let bytes = crate::reposize::measure(&r, 1 << 30).unwrap().bytes;
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": now_real() - 60, "result": "ok: 1 commit(s), pushed", "commits": 1}))).unwrap();
        (d, r, bytes)
    }
    /// the budget at which the repository is exactly `pct` percent full
    fn budget_for(bytes: u64, pct: u64) -> u64 {
        let b = (bytes * 100).div_ceil(pct + 1) + 1; // the largest budget that still gives pct (floor)
        assert_eq!(bytes * 100 / b, pct, "test setup");
        b
    }
    fn now_real() -> i64 {
        Utc::now().timestamp()
    }

    #[test]
    fn the_size_thresholds_are_advice_only() {
        let (d, r, bytes) = sized_home("t");
        for (pct, advice, due) in [(79, false, false), (80, true, false), (89, true, false), (90, true, true), (100, true, true), (250, true, true)] {
            let (s, z) = compute_sized(&d, Some(&r), now_real(), true, budget_for(bytes, pct));
            assert_eq!(z.repo.as_ref().unwrap().percent, pct);
            assert_eq!(s.reason.is_some(), advice, "{pct}%");
            assert_eq!((z.due, s.state), (due, "ok"), "{pct}%: advice never changes the state");
            assert!(!s.notify, "{pct}%: `notify` is for problems");
            if advice {
                assert_eq!(s.reason.as_deref(), Some(format!("Your private backup is getting big ({pct}% of its space). Hestia leaves large files out; see what is taking space.").as_str()));
            }
            let j: Value = serde_json::from_str(&report(&s, &d, 0, z.repo.clone(), z.due)).unwrap();
            assert_eq!(j["notify"], due, "{pct}%: the printed notify says a notification is due");
            assert_eq!(j["repo"]["percent"], pct);
            assert_eq!(j["repo"]["bytes"], bytes);
        }
        // notifications off: the advice stays, nothing is due
        let (s, z) = compute_sized(&d, Some(&r), now_real(), false, budget_for(bytes, 95));
        assert_eq!((s.reason.is_some(), z.due), (true, false));
    }

    #[test]
    fn the_size_notification_is_one_per_episode_and_only_from_ninety_percent() {
        let (d, r, bytes) = sized_home("e");
        let calls = std::cell::RefCell::new(Vec::<(String, String, String)>::new());
        let tell = |pct: u64, on: bool| {
            let mut send = |u: &str, t: &str, b: &str| {
                calls.borrow_mut().push((u.into(), t.into(), b.into()));
                true
            };
            tell_sized(&d, Some(&r), now_real(), on, budget_for(bytes, pct), &mut send).unwrap()
        };
        tell(79, true);
        tell(89, true);
        assert!(calls.borrow().is_empty(), "nothing below 90%");
        tell(95, false);
        assert!(calls.borrow().is_empty(), "notifications are off");
        let (st, told, z) = tell(95, true);
        assert_eq!((told, z.due, st.state), (Told::NeedsYou, false, "ok"));
        assert_eq!(calls.borrow().len(), 1);
        assert_eq!(calls.borrow()[0].0, "normal");
        assert_eq!(calls.borrow()[0].1, TITLE_SIZE);
        assert!(calls.borrow()[0].2.starts_with("Your private backup is getting big (95% of its space)."));
        tell(96, true);
        tell(85, true); // still the same episode: it has not fallen below 80%
        tell(95, true);
        assert_eq!(calls.borrow().len(), 1, "once per episode");
        tell(70, true); // the episode is over
        tell(92, true);
        assert_eq!(calls.borrow().len(), 2, "a new episode is told again");
    }

    #[test]
    fn size_advice_joins_a_real_problem_and_is_told_with_it_once() {
        let (d, r, bytes) = sized_home("p");
        let now = now_real();
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": now - 10 * H, "result": "FAILED: push failed: boom", "commits": 0}))).unwrap();
        let sent = std::cell::RefCell::new(Vec::<String>::new());
        let mut send = |_: &str, _: &str, b: &str| {
            sent.borrow_mut().push(b.to_string());
            true
        };
        let (st, told, _) = tell_sized(&d, Some(&r), now, true, budget_for(bytes, 93), &mut send).unwrap();
        assert_eq!((st.state, told), ("failing", Told::NeedsYou));
        assert_eq!(sent.borrow().len(), 1, "one notification carries both lines");
        assert!(sent.borrow()[0].contains("Your backup keeps failing") && sent.borrow()[0].contains("getting big (93%"), "{sent:?}");
        assert!(d.join("notified-size.json").is_file(), "the size episode was told with it");
        let (_, told, _) = tell_sized(&d, Some(&r), now, true, budget_for(bytes, 93), &mut send).unwrap();
        assert_eq!(told, Told::Nothing);
    }

    #[test]
    fn a_size_advice_alone_does_not_hurry_a_young_problem() {
        let (d, r, bytes) = sized_home("y");
        let now = now_real();
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": now - H, "result": "FAILED: push failed: boom", "commits": 0}))).unwrap();
        let sent = std::cell::RefCell::new(Vec::<String>::new());
        let mut send = |_: &str, _: &str, b: &str| {
            sent.borrow_mut().push(b.to_string());
            true
        };
        tell_sized(&d, Some(&r), now, true, budget_for(bytes, 91), &mut send).unwrap();
        assert_eq!(sent.borrow().len(), 1);
        assert!(!sent.borrow()[0].contains("keeps failing"), "the one-hour-old failure is not told early: {sent:?}");
        assert!(sent.borrow()[0].contains("getting big"));
    }

    #[test]
    fn github_refusing_a_big_file_is_a_failing_backup_with_a_fixed_sentence() {
        let (d, r, bytes) = sized_home("g");
        let now = now_real();
        let run = "FAILED: push refused: a file is too big for GitHub (its size limit): big/secret-name.bin";
        fs::write(d.join("watch-history.jsonl"), format!("{}\n", json!({"at": now - 8 * H, "result": run, "commits": 0}))).unwrap();
        let (s, _) = compute_sized(&d, Some(&r), now, true, budget_for(bytes, 10));
        assert_eq!(s.state, "failing");
        assert!(s.notify);
        let reason = s.reason.unwrap();
        assert!(reason.starts_with("GitHub refused a file because it is too big. It has not worked for"), "{reason}");
        assert!(!reason.contains("secret-name"), "nothing from the watcher's words is copied");
        // and a different failure is not mistaken for it
        assert_eq!(failure_sentence("FAILED: push failed: remote hung up"), "Your backup keeps failing. Open Hestia to see why.");
    }

    #[test]
    fn a_garbage_repository_is_unknown_and_has_no_repo() {
        let d = fresh();
        let r = d.join("junk");
        fs::create_dir_all(r.join(".git/objects")).unwrap();
        fs::write(r.join("tree.toml"), "").unwrap();
        fs::write(r.join(".git/HEAD"), "\u{0}garbage").unwrap();
        let (s, z) = compute_sized(&d, Some(&r), now_real(), true, 1 << 20);
        assert_eq!((s.state, z.repo.is_none(), z.due), ("unknown", true, false));
        let j: Value = serde_json::from_str(&report(&s, &d, 0, None, false)).unwrap();
        assert!(j["repo"].is_null());
    }

    #[test]
    fn the_report_carries_the_largest_files_without_changing_the_state() {
        let (d, r, bytes) = sized_home("l");
        let (s, _) = compute_sized(&d, Some(&r), now_real(), true, budget_for(bytes, 50));
        let full = crate::reposize::measure_full(&r, budget_for(bytes, 50), &d);
        let j: Value = serde_json::from_str(&report(&s, &d, 0, full, false)).unwrap();
        assert_eq!(j["state"], "ok");
        assert_eq!(j["repo"]["largest"][0]["path"], "big.bin");
        assert_eq!(j["repo"]["largest"][0]["bytes"], 400_000);
        assert_eq!(j["repo"]["budget_bytes"], budget_for(bytes, 50));
    }
}
