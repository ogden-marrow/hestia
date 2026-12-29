//! Automatic updates: off unless the person turned them on (`auto_update=on` in ~/.config/hestia/settings).
//! `hestia-update.timer` runs `lifestream update auto run` once a day. It goes ahead only when the public repository has
//! something newer, every GitHub check run on that exact commit passed, the computer is on mains power and quiet
//! (`quiet.sh`, the watcher's own rules) and no backup, restore check or update is running. Then the ordinary apply path
//! builds that commit and no other. Anything unclear means "not now"; a version that did not build or start, or that the
//! person rolled back, is not tried again.

use crate::update::{self, Failure};
use crate::{share_dir, setting};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const KEY: &str = "auto_update";
const STATE: &str = "auto-update.json";
/// One line per automatic update, for the feed.
pub(crate) const HISTORY: &str = "auto-updates.jsonl";
const API: &str = "https://api.github.com";
/// Tests answer for GitHub on this computer. Only a loopback `http://` address is accepted, anything else stops the update.
const API_ENV: &str = "HESTIA_UPDATE_CHECKS_API";
const API_TIMEOUT: Duration = Duration::from_secs(20);
/// CI's jobs (.github/workflows/ci.yml). A commit on which one of these has not reported is not yet checked, however green
/// the rest is.
const REQUIRED: [&str; 4] = ["build-test", "dependencies", "privacy", "shell"];
/// How many versions that must not be tried again are remembered.
const HELD: usize = 50;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct State {
    last_check: Option<String>,
    /// updated | up_to_date | deferred | failed
    last_result: Option<String>,
    last_updated: Option<String>,
    reason: Option<String>,
    /// commit ids (or their first 8 characters) that are not installed by itself again
    held: Vec<String>,
}

fn file(name: &str) -> Option<PathBuf> {
    share_dir().map(|s| s.join("hestia").join(name))
}

fn load() -> State {
    file(STATE).and_then(|p| fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(s: &State) -> Result<()> {
    let path = file(STATE).context("no data folder (HOME is not set)")?;
    fs::create_dir_all(path.parent().context("no parent")?)?;
    let tmp = path.with_extension("json.new");
    fs::write(&tmp, serde_json::to_string(s)? + "\n")?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

/// Is it turned on? Only an explicit `on`.
pub fn enabled() -> bool {
    setting(KEY).as_deref() == Some("on")
}

pub fn set(on: bool) -> Result<()> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let file = PathBuf::from(home).join(".config/hestia/settings");
    crate::set_setting_in(&file, KEY, if on { "on" } else { "off" }).context("could not save the setting")
}

/// `{"enabled","last_check","last_result","last_updated","reason"}`
pub fn status() -> Value {
    let s = load();
    json!({"enabled": enabled(), "last_check": s.last_check, "last_result": s.last_result, "last_updated": s.last_updated, "reason": s.reason})
}

/// Do not install the version with this build id (or commit id) by itself again.
pub(crate) fn hold(build_id: &str) {
    let mut s = load();
    remember(&mut s, build_id);
    let _ = save(&s);
}

fn remember(s: &mut State, id: &str) {
    let id = id.split('+').next().unwrap_or(id);
    if id.len() >= 8 && !is_held(&s.held, id) {
        s.held.push(id.to_string());
        let extra = s.held.len().saturating_sub(HELD);
        s.held.drain(..extra);
    }
}

fn is_held(held: &[String], commit: &str) -> bool {
    held.iter().any(|h| commit.starts_with(h.as_str()))
}

fn finish(mut s: State, result: &str, reason: Option<String>) {
    s.last_result = Some(result.to_string());
    s.reason = reason;
    let _ = save(&s);
}

/// The build must not make the computer stutter: lowest CPU and disk priority (inherited by everything started from here),
/// and at most half the cores, never more than four.
fn go_easy() {
    let me = std::process::id().to_string();
    for args in [["renice", "-n", "19", "-p"].as_slice(), ["ionice", "-c", "3", "-p"].as_slice()] {
        let _ = Command::new(args[0]).args(&args[1..]).arg(&me).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let asked = std::env::var("CARGO_BUILD_JOBS").ok().and_then(|v| v.parse::<usize>().ok()).filter(|n| *n > 0);
    std::env::set_var("CARGO_BUILD_JOBS", jobs(cores, asked).to_string());
}

fn jobs(cores: usize, asked: Option<usize>) -> usize {
    let cap = (cores / 2).clamp(1, 4);
    asked.map_or(cap, |a| a.min(cap))
}

/// Mains power and a quiet computer, decided by the watcher's own `quiet.sh`.
fn quiet() -> std::result::Result<(), &'static str> {
    const UNKNOWN: &str = "Hestia could not tell whether the computer is busy, so it did not update.";
    let prefix = update::read_install().map(|i| i.prefix).ok_or(UNKNOWN)?;
    let script = prefix.join("libexec/hestia/quiet.sh");
    if !script.is_file() {
        return Err(UNKNOWN);
    }
    let mut c = Command::new("bash");
    c.arg(script).stdin(Stdio::null());
    match update::exit_code_within(c, Duration::from_secs(20)) {
        Ok(Some(0)) => Ok(()),
        Ok(Some(3)) => Err("The computer is on battery; Hestia updates when it is plugged in."),
        Ok(Some(4)) => Err("The computer is busy; Hestia will update at a quieter moment."),
        _ => Err(UNKNOWN),
    }
}

fn api_base() -> Option<String> {
    let v = std::env::var(API_ENV).unwrap_or_default();
    if v.is_empty() {
        return Some(API.to_string());
    }
    let port = ["http://127.0.0.1:", "http://[::1]:"].iter().find_map(|p| v.strip_prefix(p))?;
    port.parse::<u16>().ok().map(|_| v.clone())
}

const NOT_CHECKED: &str = "GitHub could not be asked whether the newest version passed its checks, so Hestia did not update. It will try again.";
const NOT_PASSED: &str = "The newest version has not passed all its checks (yet), so Hestia did not update. It will try again.";

/// Every check run on exactly this commit, from GitHub's public API: no token, https, no redirects, a time limit.
fn checks_passed(commit: &str) -> std::result::Result<(), &'static str> {
    let base = api_base().ok_or(NOT_CHECKED)?;
    let agent = ureq::AgentBuilder::new().timeout(API_TIMEOUT).redirects(0).https_only(base == API).user_agent("Hestia").build();
    let url = format!("{base}/repos/ogden-marrow/hestia/commits/{commit}/check-runs?filter=latest&per_page=100");
    let resp = agent.get(&url).set("Accept", "application/vnd.github+json").call().map_err(|_| NOT_CHECKED)?;
    if resp.status() != 200 {
        return Err(NOT_CHECKED);
    }
    let v: Value = resp.into_json().map_err(|_| NOT_CHECKED)?;
    if all_green(&v, commit) { Ok(()) } else { Err(NOT_PASSED) }
}

/// True only when the whole list is here, every run in it is for this commit, finished and succeeded, and CI's own jobs are
/// all among them.
fn all_green(v: &Value, commit: &str) -> bool {
    let Some(runs) = v["check_runs"].as_array() else { return false };
    v["total_count"].as_u64() == Some(runs.len() as u64)
        && runs.iter().all(|r| r["head_sha"] == commit && r["status"] == "completed" && r["conclusion"] == "success")
        && REQUIRED.iter().all(|name| runs.iter().any(|r| r["name"] == *name && r["app"]["slug"] == "github-actions"))
}

fn tell(needs_relogin: bool) {
    if setting("notifications").as_deref() == Some("off") {
        return;
    }
    let mut body = "Hestia updated itself. Restart Hestia to use it.".to_string();
    if needs_relogin {
        body.push_str(" Log out to refresh the launcher.");
    }
    crate::backup::desktop("normal", "Hestia", &body);
}

/// `lifestream update auto run`. False only when an update was tried and failed.
pub fn run(out: &mut impl Write) -> bool {
    if !enabled() {
        return true; // off: no network, nothing written
    }
    go_easy();
    let checked = update::check(None);
    let mut s = load();
    s.last_check = Some(update::now());
    let later = |s: State, why: &str| {
        finish(s, "deferred", Some(why.to_string()));
        true
    };
    if let Some(e) = checked["error"].as_str() {
        return later(s, e);
    }
    if checked["newer"] != true {
        finish(s, "up_to_date", None);
        return true;
    }
    let Some(target) = update::read_install().and_then(|i| update::git(&i.source_dir, &["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"]).ok()) else {
        return later(s, NOT_CHECKED);
    };
    if is_held(&s.held, &target) {
        return later(s, "The newest version did not work here or you went back from it, so Hestia is waiting for a newer one.");
    }
    if let Err(why) = quiet().and_then(|_| checks_passed(&target)) {
        return later(s, why);
    }
    if !enabled() {
        return true; // turned off while we were asking
    }
    let _ = save(&s);
    let result = update::apply_to(out, Some(&target));
    let mut s = load();
    match result {
        Ok(done) => {
            let at = update::now();
            s.last_updated = Some(at.clone());
            finish(s, "updated", None);
            if let Some(mut f) = file(HISTORY).and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok()) {
                let _ = writeln!(f, "{}", json!({"at": at, "from": done.from, "to": done.to, "needs_relogin": done.needs_relogin}));
            }
            tell(done.needs_relogin);
            true
        }
        Err(Failure::Refused(why)) => later(s, &why),
        Err(Failure::Bad(why)) => {
            remember(&mut s, &target);
            finish(s, "failed", Some(why));
            false
        }
        Err(Failure::Switch(why)) => {
            finish(s, "failed", Some(why));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn run_of(name: &str, status: &str, conclusion: Value) -> Value {
        json!({"name": name, "head_sha": SHA, "status": status, "conclusion": conclusion, "app": {"slug": "github-actions"}})
    }

    fn answer(runs: Vec<Value>) -> Value {
        json!({"total_count": runs.len(), "check_runs": runs})
    }

    fn green() -> Vec<Value> {
        REQUIRED.iter().map(|n| run_of(n, "completed", json!("success"))).collect()
    }

    #[test]
    fn only_a_complete_list_of_successes_counts() {
        assert!(all_green(&answer(green()), SHA));
        for bad in [
            run_of("linux", "completed", json!("failure")),
            run_of("linux", "completed", json!("skipped")),
            run_of("linux", "completed", json!("neutral")),
            run_of("linux", "completed", json!("cancelled")),
            run_of("linux", "in_progress", Value::Null),
            run_of("linux", "queued", Value::Null),
        ] {
            let mut runs = green();
            runs.push(bad.clone());
            assert!(!all_green(&answer(runs), SHA), "{bad}");
        }
        assert!(!all_green(&answer(vec![]), SHA), "no checks is not passed");
        assert!(!all_green(&answer(green()[1..].to_vec()), SHA), "a CI job that has not reported");
        assert!(!all_green(&answer(green()), "ffff456789abcdef0123456789abcdef01234567"), "another commit's runs");
        assert!(!all_green(&json!({"total_count": 101, "check_runs": green()}), SHA), "not the whole list");
        assert!(!all_green(&json!({"message": "API rate limit exceeded"}), SHA));
    }

    #[test]
    fn the_required_checks_are_cis_jobs() {
        let ci = include_str!("../../.github/workflows/ci.yml");
        for name in REQUIRED {
            assert!(ci.contains(&format!("\n  {name}:\n")), "ci.yml has no job {name}: automatic updates would never run");
        }
    }

    #[test]
    fn builds_use_half_the_cores_and_at_most_four() {
        assert_eq!((jobs(1, None), jobs(4, None), jobs(32, None), jobs(32, Some(2)), jobs(4, Some(16))), (1, 2, 4, 2, 2));
    }

    #[test]
    fn a_held_version_is_known_by_its_short_id_too() {
        let mut s = State::default();
        remember(&mut s, "01234567+local");
        assert!(is_held(&s.held, SHA) && !is_held(&s.held, "fedcba9876543210"));
        remember(&mut s, "");
        assert_eq!(s.held, vec!["01234567"]);
    }

    #[test]
    fn the_setting_writer_keeps_every_other_line() {
        let d = std::env::temp_dir().join(format!("ls-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let f = d.join("settings");
        crate::set_setting_in(&f, KEY, "on").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "auto_update=on\n");
        fs::write(&f, "# mine\nscheme=dark\nauto_update=off\nunknown=a=b\n\nauto_update=on\nhome=/x\n").unwrap();
        crate::set_setting_in(&f, KEY, "on").unwrap();
        assert_eq!(fs::read_to_string(&f).unwrap(), "# mine\nscheme=dark\nauto_update=on\nunknown=a=b\n\nhome=/x\n");
        fs::remove_dir_all(&d).unwrap();
    }
}
