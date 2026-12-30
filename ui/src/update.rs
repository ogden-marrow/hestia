//! Updating Hestia from Settings > About. The engine does the work (`lifestream update check|apply|rollback`:
//! it refuses during a backup, keeps the previous build and switches only after a smoke test); this shows what
//! it says, runs it as a job with its progress, and offers Restart when the new build is in place.

use super::{style, State};
use crate::design::Design;
use rune::tok::type_;
use rune::{col, row, text, El};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

/// What `lifestream update check` said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Check {
    pub installed: String,
    pub available: Option<String>,
    pub newer: bool,
    pub changes: Vec<String>,
    pub error: Option<String>,
}

pub fn parse_check(line: &str) -> Option<Check> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    Some(Check {
        installed: s("installed").unwrap_or_default(),
        available: s("available"),
        newer: v.get("newer").and_then(|x| x.as_bool()).unwrap_or(false),
        changes: v.get("changes").and_then(|x| x.as_array()).map(|a| a.iter().filter_map(|c| c.as_str().map(String::from)).collect()).unwrap_or_default(),
        error: s("error").filter(|e| !e.is_empty()),
    })
}

/// One line of `lifestream update apply`: a step with its percentage, or the end.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Progress { step: String, pct: u8 },
    Updated { version: String, relogin: bool },
    Failed { why: String },
}

pub fn parse_step(line: &str) -> Option<Step> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from);
    match s("event").as_deref() {
        Some("updated") | Some("rolled_back") => Some(Step::Updated { version: s("to").unwrap_or_default(), relogin: v.get("needs_relogin").and_then(|x| x.as_bool()).unwrap_or(false) }),
        Some("failed") => Some(Step::Failed { why: s("message").or_else(|| s("why")).unwrap_or_else(|| "The update did not finish. Nothing was changed.".into()) }),
        Some("step") | None => Some(Step::Progress { step: s("step")?, pct: v.get("pct").and_then(|x| x.as_u64()).unwrap_or(0).min(100) as u8 }),
        Some(_) => None,
    }
}

/// The step names as words.
pub fn step_words(step: &str) -> &'static str {
    match step {
        "fetch" => "Downloading",
        "build" => "Building",
        "test" => "Checking the new build",
        "switch" => "Switching over",
        _ => "Working",
    }
}

/// Where an update stands, shared with the thread that runs it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub check: Option<Check>,
    pub checking: bool,
    pub step: Option<(String, u8)>,
    pub done: Option<Result<String, String>>,
    /// The update changed the launcher, which only reloads after the user logs out and in.
    pub relogin: bool,
    pub auto: Option<Auto>,
}

/// What `lifestream update auto status` said.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Auto {
    pub enabled: bool,
    pub last_check: Option<chrono::DateTime<chrono::Utc>>,
    pub last_result: Option<String>,
    pub last_updated: Option<chrono::DateTime<chrono::Utc>>,
    pub reason: Option<String>,
}

pub fn parse_auto(line: &str) -> Option<Auto> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let when = |k: &str| v.get(k).and_then(|x| x.as_str()).and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&chrono::Utc));
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(String::from);
    Some(Auto { enabled: v.get("enabled")?.as_bool()?, last_check: when("last_check"), last_result: s("last_result"), last_updated: when("last_updated"), reason: s("reason") })
}

/// The status lines under the switch, in plain words.
pub fn auto_lines(a: &Auto, now: chrono::DateTime<chrono::Utc>) -> Vec<String> {
    let ago = |t: chrono::DateTime<chrono::Utc>| crate::backup::ago((now - t).num_seconds().max(0));
    let mut v = vec![];
    if let Some(t) = a.last_check { v.push(format!("Last checked {}.", ago(t))); }
    if let Some(t) = a.last_updated { v.push(format!("Last updated {}.", ago(t))); }
    if let (Some("deferred" | "failed"), Some(r)) = (a.last_result.as_deref(), &a.reason) { v.push(r.clone()); }
    v
}

fn engine(args: &[&str]) -> std::io::Result<std::process::Child> {
    Command::new(crate::engine::bin()).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
}

impl State {
    /// A quiet look at the public repository: is there a newer Hestia?
    pub(crate) fn update_check(&mut self) {
        let (st, wake) = (self.update.clone(), self.jobs.waker());
        st.lock().unwrap().checking = true;
        std::thread::spawn(move || {
            let check = engine(&["update", "check"]).ok().and_then(|c| c.wait_with_output().ok())
                .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().find_map(parse_check))
                .unwrap_or(Check { error: Some("Couldn't check for updates right now.".into()), ..Default::default() });
            { let mut s = st.lock().unwrap(); s.check = Some(check); s.checking = false; }
            if let Some(w) = wake { w(); }
        });
    }

    /// Ask the engine whether automatic updates are on, and what the last run did.
    pub(crate) fn auto_refresh(&mut self) { self.auto_run(None); }

    /// Turn automatic updates on or off (the engine writes the setting), then show the status it prints.
    pub(crate) fn auto_set(&mut self, on: bool) { self.auto_run(Some(on)); }

    fn auto_run(&mut self, set: Option<bool>) {
        let (st, wake) = (self.update.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let arg = match set { Some(true) => "on", Some(false) => "off", None => "status" };
            let auto = engine(&["update", "auto", arg]).ok().and_then(|c| c.wait_with_output().ok())
                .and_then(|o| String::from_utf8_lossy(&o.stdout).lines().find_map(parse_auto));
            // an engine that does not know the command leaves the switch where it was
            if auto.is_some() { st.lock().unwrap().auto = auto; }
            if let Some(w) = wake { w(); }
        });
    }

    /// Install the newer build as a background job, showing each step; the engine refuses during a backup.
    pub(crate) fn update_apply(&mut self) {
        self.update_run("apply");
    }

    /// Go back to the build before the last update (a second rollback goes forward again).
    pub(crate) fn update_rollback(&mut self) {
        self.update_run("rollback");
    }

    fn update_run(&mut self, what: &'static str) {
        let (st, wake) = (self.update.clone(), self.jobs.waker());
        { let mut s = st.lock().unwrap(); s.step = Some((if what == "apply" { "fetch" } else { "switch" }.into(), 0)); s.done = None; }
        std::thread::spawn(move || {
            let mut finished = None;
            if let Ok(mut child) = engine(&["update", what]) {
                if let Some(out) = child.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        match parse_step(&line) {
                            Some(Step::Progress { step, pct }) => st.lock().unwrap().step = Some((step, pct)),
                            Some(Step::Updated { version, relogin }) => { finished = Some(Ok(version)); st.lock().unwrap().relogin = relogin; }
                            Some(Step::Failed { why }) => finished = Some(Err(why)),
                            None => {}
                        }
                        if let Some(w) = &wake { w(); }
                    }
                }
                let _ = child.wait();
            }
            let mut s = st.lock().unwrap();
            s.step = None;
            s.done = Some(finished.unwrap_or_else(|| Err("The update stopped before it finished. Nothing was changed.".into())));
            drop(s);
            if let Some(w) = wake { w(); }
        });
    }
}

/// The program path is resolved to the running build's own folder, so starting it again would start the OLD build:
/// for `<prefix>/lib/hestia/builds/<build>/bin/<name>` start `<prefix>/bin/<name>`, the link to the current one.
fn current_program(exe: &std::path::Path) -> std::path::PathBuf {
    let installed = exe.ancestors().nth(3).is_some_and(|d| d.ends_with("lib/hestia/builds"));
    match (installed, exe.ancestors().nth(6), exe.file_name()) {
        (true, Some(prefix), Some(name)) => prefix.join("bin").join(name),
        _ => exe.to_path_buf(),
    }
}

/// Start the new build and close this one.
fn restart() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(current_program(&exe)).spawn();
    }
    std::process::exit(0);
}

pub const AUTO_SENTENCE: &str = "Installs new versions from the public project when its tests pass, while your computer is idle and plugged in. You can go back a version.";

/// The Updates row for Settings > About: one status line, the changes when there are some, and one action.
pub fn section(s: &State, d: &Design) -> El {
    let t = d.theme();
    let u = s.update.lock().unwrap().clone();
    let (line, action): (String, Option<El>) = if let Some(done) = &u.done {
        match done {
            Ok(v) => (format!("Hestia build {v} is in place. Restart to use it."), Some(crate::questions::button(d, "upd-restart", "Restart Hestia".into(), true, |_: &mut State| restart()))),
            Err(why) => (why.clone(), Some(crate::questions::button(d, "upd-retry", "Try again".into(), false, |s: &mut State| s.update_apply()))),
        }
    } else if let Some((step, pct)) = &u.step {
        (format!("{}… {pct}%", step_words(step)), None)
    } else if u.checking {
        ("Checking for updates…".into(), None)
    } else {
        match &u.check {
            Some(c) if c.error.as_deref().is_some_and(|e| e.contains("install.sh")) => ("Run the installer once to enable updates from here.".into(), None),
            Some(c) if c.error.is_some() => (c.error.clone().unwrap_or_default(), Some(crate::questions::button(d, "upd-check", "Check again".into(), false, |s: &mut State| s.update_check()))),
            Some(c) if c.newer => (format!("Hestia {} is available.", c.available.clone().unwrap_or_default()), Some(crate::questions::button(d, "upd-apply", "Update Hestia".into(), true, |s: &mut State| s.update_apply()))),
            Some(_) => ("Hestia is up to date.".into(), Some(row().gap(d.gap())
                .child(crate::questions::button(d, "upd-back", "Go back a version".into(), false, |s: &mut State| s.update_rollback()))
                .child(crate::questions::button(d, "upd-check", "Check again".into(), false, |s: &mut State| s.update_check())))),
            None => ("Hestia checks for a newer version when you ask.".into(), Some(crate::questions::button(d, "upd-check", "Check for updates".into(), false, |s: &mut State| s.update_check()))),
        }
    };
    let mut c = col().w_full().gap(d.gap()).pt(d.gap() * 1.5)
        .child(row().w_full().gap(d.pad()).center_y()
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text("Updates".to_string()).font(style(d, type_::BODY)).color(t.text))
                .child(text(line).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()))
            .children(action));
    if let Some(ch) = u.check.as_ref().filter(|c| c.newer && u.done.is_none()) {
        for l in ch.changes.iter().take(5) {
            c = c.child(text(format!("•  {l}")).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
        }
    }
    if u.relogin {
        c = c.child(text("Log out to refresh the launcher.".to_string()).font(style(d, type_::LABEL)).color(d.accent_color()).wrap_anywhere().shrink());
    }
    if let Some(a) = &u.auto {
        c = c.child(row().w_full().gap(d.pad()).center_y().pt(d.gap())
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text("Update automatically".to_string()).font(style(d, type_::BODY)).color(t.text))
                .child(text(AUTO_SENTENCE.to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()))
            .child(crate::prefs::on_off(d, "auto-update", a.enabled, |s: &mut State, on| s.auto_set(on))));
        let bad = a.last_result.as_deref() == Some("failed");
        for l in auto_lines(a, chrono::Utc::now()) {
            c = c.child(text(l).font(style(d, type_::LABEL)).color(if bad { d.danger() } else { t.text_secondary }).wrap_anywhere().shrink());
        }
    }
    c.pb(d.gap() * 1.5)
}

/// Shared status for a new window.
pub fn new_status() -> Arc<Mutex<Status>> {
    Arc::new(Mutex::new(Status::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_reads_newer_and_its_changes() {
        let c = parse_check(r#"{"installed":"0.1.0+abc","available":"0.2.0","newer":true,"changes":["Search opens apps on Enter","Calmer dark mode"],"source":"github","checked_at":"2026-11-25T10:00:00Z","error":null}"#).unwrap();
        assert!(c.newer && c.error.is_none());
        assert_eq!((c.available.as_deref(), c.changes.len()), (Some("0.2.0"), 2));
        let e = parse_check(r#"{"installed":"0.1.0","newer":false,"changes":[],"error":"offline"}"#).unwrap();
        assert_eq!(e.error.as_deref(), Some("offline"));
    }

    #[test]
    fn needs_relogin_is_read_and_auto_status_is_parsed() {
        assert_eq!(parse_step(r#"{"event":"updated","to":"x","needs_relogin":true}"#), Some(Step::Updated { version: "x".into(), relogin: true }));
        let a = parse_auto(r#"{"enabled":true,"last_check":"2026-12-29T01:00:00Z","last_result":"deferred","last_updated":null,"reason":"Waiting until your computer is plugged in."}"#).unwrap();
        assert!(a.enabled && a.last_updated.is_none());
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-29T03:00:00Z").unwrap().with_timezone(&chrono::Utc);
        let l = auto_lines(&a, now);
        assert_eq!(l.len(), 2);
        assert_eq!(l[1], "Waiting until your computer is plugged in.");
        let off = parse_auto(r#"{"enabled":false,"last_check":null,"last_result":null,"last_updated":null,"reason":null}"#).unwrap();
        assert!(!off.enabled && auto_lines(&off, now).is_empty());
        assert!(parse_auto("nope").is_none());
    }

    #[test]
    fn apply_lines_become_steps_and_an_end() {
        assert_eq!(parse_step(r#"{"event":"step","pct":40,"step":"build"}"#), Some(Step::Progress { step: "build".into(), pct: 40 }));
        assert_eq!(parse_step(r#"{"event":"updated","from":"9641b2ee","to":"a1b2c3d4"}"#), Some(Step::Updated { version: "a1b2c3d4".into(), relogin: false }));
        assert_eq!(parse_step(r#"{"event":"rolled_back","from":"a1b2c3d4","to":"9641b2ee"}"#), Some(Step::Updated { version: "9641b2ee".into(), relogin: false }));
        assert!(matches!(parse_step(r#"{"event":"failed","message":"A backup is running; try again in a minute."}"#), Some(Step::Failed { .. })));
        assert_eq!(parse_step("not json"), None);
        assert_eq!(step_words("test"), "Checking the new build");
    }
}

#[cfg(test)]
mod restart_tests {
    use std::path::Path;

    #[test]
    fn restart_starts_the_current_build_not_the_one_running() {
        assert_eq!(super::current_program(Path::new("/p/lib/hestia/builds/old/bin/hestia")), Path::new("/p/bin/hestia"));
        assert_eq!(super::current_program(Path::new("/p/target/debug/hestia")), Path::new("/p/target/debug/hestia"));
    }
}
