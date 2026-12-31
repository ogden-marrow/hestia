//! Find, adopt and (next) create the person's home repository on GitHub, using the token that `auth` keeps in the
//! system keyring. Same output contract as `auth` (one JSON event per line, never a token; see issue #110).
//!
//! Rules enforced here:
//!  * Only a repository the person OWNS and that is PRIVATE can be a home repository. A public one is refused.
//!  * What is found on GitHub is untrusted: nothing in it runs. (The bootstrap script holds back executable config.)
//!  * Adopting never overwrites: it clones into a temporary sibling folder and moves it into place only if the
//!    destination is free, and it never replaces a different home that is already set.
//!  * git gets the token from the keyring through the credential helper, so it never appears on a command line,
//!    in the environment or in a file.

use crate::auth::{classify, emit, failed, whoami, Endpoints};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const TOPIC: &str = "hestia-home";
const NAMES: [&str; 3] = ["home", "hestia-home", "Home"];

/// `owner/name`: letters, digits, - _ . only (what GitHub allows), exactly one slash.
pub fn valid_full_name(s: &str) -> bool {
    let ok = |p: &str| !p.is_empty() && p.len() <= 100 && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && p != "." && p != "..";
    s.split_once('/').is_some_and(|(o, n)| ok(o) && ok(n) && !n.contains('/'))
}

#[allow(clippy::result_large_err)] // ureq's own error type
fn get(ep: &Endpoints, token: &str, path: &str) -> Result<Value, ureq::Error> {
    let r = crate::auth::agent()
        .get(&format!("{}{path}", ep.api))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/vnd.github+json")
        .call()?;
    Ok(r.into_json().unwrap_or(Value::Null))
}

fn fail_http(out: &mut dyn Write, e: ureq::Error) {
    let (kind, extra) = classify(e);
    failed(out, kind, extra.as_ref().map(|(k, v)| (*k, v.as_str())));
}

fn other(out: &mut dyn Write, msg: &str) -> bool {
    failed(out, "other", Some(("message", msg)));
    false
}

/// The signed-in person, or a failure event.
fn who(out: &mut dyn Write, ep: &Endpoints, token: &str) -> Option<String> {
    match whoami(ep, token) {
        Ok(Some(u)) => Some(u),
        Ok(None) => {
            other(out, "you are not signed in to GitHub");
            None
        }
        Err(e) => {
            fail_http(out, e);
            None
        }
    }
}

/// Look through the person's own private repositories for a home repository.
pub fn discover(out: &mut dyn Write, token: &str, ep: &Endpoints) -> bool {
    let Some(user) = who(out, ep, token) else { return false };
    let list = match get(ep, token, "/user/repos?affiliation=owner&visibility=private&sort=pushed&per_page=100") {
        Ok(v) => v,
        Err(e) => {
            fail_http(out, e);
            return false;
        }
    };
    let mut found = Vec::new();
    let mut checked = 0;
    for r in list.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        let (Some(name), Some(owner)) = (r["name"].as_str(), r["owner"]["login"].as_str()) else { continue };
        if r["private"].as_bool() != Some(true) || !owner.eq_ignore_ascii_case(&user) {
            continue;
        }
        let full = format!("{owner}/{name}");
        let tagged = r["topics"].as_array().is_some_and(|t| t.iter().any(|x| x.as_str() == Some(TOPIC)));
        let named = NAMES.contains(&name);
        let is_home = tagged || (named && checked < 10 && {
            checked += 1;
            get(ep, token, &format!("/repos/{full}/contents/tree.toml")).is_ok()
        });
        if is_home {
            found.push(json!({"name": full, "updated": r["pushed_at"].as_str().unwrap_or("")}));
        }
    }
    if found.is_empty() {
        emit(out, json!({"event": "none"}));
    } else {
        emit(out, json!({"event": "found", "repos": found}));
    }
    true
}

/// What the settings file says: `key=value` lines under ~/.config/hestia/settings.
fn settings_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var("HOME").ok()?).join(".config/hestia/settings"))
}

/// Set `home=<dir>` once. Refuses to replace a different home that is already set.
pub fn set_home_setting(file: &Path, dir: &Path) -> Result<()> {
    let want = dir.to_string_lossy().to_string();
    let text = std::fs::read_to_string(file).unwrap_or_default();
    if let Some(cur) = crate::setting_in(&text, "home").filter(|c| !c.is_empty() && *c != want) {
        bail!("a different home repository is already set ({cur}); switch it in Settings first");
    }
    crate::set_setting_in(file, "home", &want)?;
    Ok(())
}

/// The path of this program that stays put. An installed build lives in `<prefix>/lib/hestia/builds/<id>/`, which is removed
/// two updates later; `<prefix>/lib/hestia/current` is the link that always points at the installed one.
fn stable_program(exe: &Path) -> PathBuf {
    let build = exe.ancestors().nth(2).filter(|_| exe.parent().is_some_and(|b| b.ends_with("bin")));
    let root = build.and_then(Path::parent).filter(|builds| builds.ends_with("lib/hestia/builds")).and_then(Path::parent);
    match (root, exe.file_name()) {
        (Some(root), Some(name)) => Some(root.join("current/bin").join(name)).filter(|p| p.is_file()).unwrap_or_else(|| exe.to_path_buf()),
        _ => exe.to_path_buf(),
    }
}

/// The key of a repository's git settings that names the helper for GitHub.
const HELPER_KEY: &str = "credential.https://github.com.helper";

/// Versions before this one stored the helper with a build's own path, which stops existing. Put the stable path there
/// instead. Only Hestia's own line in this repository's settings is changed. True when something was changed.
pub fn repair_helper(repo: &Path) -> Result<bool> {
    if !repo.join(".git").exists() {
        return Ok(false);
    }
    let git = |args: &[&str]| Command::new("git").arg("-C").arg(repo).args(["config", "--local"]).args(args).output();
    let stored = git(&["--get-all", HELPER_KEY])?;
    let mut changed = false;
    for old in String::from_utf8_lossy(&stored.stdout).lines() {
        let Some(program) = old.strip_prefix("!'").and_then(|v| v.strip_suffix("' auth git-credential")) else { continue };
        if stable_program(Path::new(program)) == Path::new(program) {
            continue;
        }
        let new = helper_for(Path::new(program))?;
        let done = git(&["--fixed-value", "--replace-all", HELPER_KEY, &new, old])?;
        if !done.status.success() {
            bail!("git config: {}", String::from_utf8_lossy(&done.stderr).trim());
        }
        changed = true;
    }
    Ok(changed)
}

/// The credential helper git should use for this repository: ours, which answers from the keyring.
fn helper_for(exe: &Path) -> Result<String> {
    let exe = stable_program(exe);
    let p = exe.to_string_lossy();
    if p.contains('\'') {
        bail!("the Hestia program path has a quote in it; cannot hand it to git safely");
    }
    Ok(format!("!'{p}' auth git-credential"))
}

fn git_ok(args: &[&str], helper: Option<&str>) -> Result<()> {
    let mut c = Command::new("git");
    if let Some(h) = helper {
        c.args(["-c", "credential.helper=", "-c"]).arg(format!("credential.helper={h}"));
    }
    let o = c.args(args).env("GIT_TERMINAL_PROMPT", "0").output()?;
    if !o.status.success() {
        bail!("git {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(())
}

/// Everything `adopt` and `create` need besides what they are asked to do: who is signed in, where GitHub and git are, where the
/// setting lives, which program git should ask for the token, and today's date.
#[derive(Clone, Copy)]
pub struct Ctx<'a> {
    pub token: &'a str,
    pub ep: &'a Endpoints,
    pub git_base: &'a str,
    pub settings: &'a Path,
    pub exe: &'a Path,
    pub today: &'a str,
    /// `<share>/hestia`, where a definite private/public answer is recorded for `backup-state` (#269); None records nothing
    pub state: Option<&'a Path>,
}

impl<'a> Ctx<'a> {
    pub fn new(token: &'a str, ep: &'a Endpoints, git_base: &'a str, settings: &'a Path, exe: &'a Path, today: &'a str) -> Self {
        Self { token, ep, git_base, settings, exe, today, state: None }
    }
    /// Record what sign-in learns about the repository's privacy in `dir` (`<share>/hestia`).
    pub fn recording(self, dir: &'a Path) -> Self {
        Self { state: Some(dir), ..self }
    }
    /// A definite answer, through the one writer. Best effort: failing to write only means `backup-state` waits for the watcher.
    fn record(&self, full: &str, private: bool) {
        if let Some(d) = self.state {
            let _ = crate::backup::record_private(d, full, private);
        }
    }
}

/// What GitHub says about `owner/name`. `Private`, `Public` and `Missing` are definite answers (the only ones ever recorded);
/// `Unclear` (a redirect, an answer without a yes/no) and the HTTP error (offline, signed out, forbidden, a server error)
/// prove nothing. Every answer but `Private` fails closed.
#[derive(Debug, PartialEq)]
enum Visibility {
    Private,
    Public,
    Missing,
    Unclear,
}

#[allow(clippy::result_large_err)] // ureq's own error type
fn visibility(ep: &Endpoints, token: &str, full: &str) -> Result<Visibility, ureq::Error> {
    match get(ep, token, &format!("/repos/{full}")) {
        Ok(v) => Ok(match v["private"].as_bool() {
            Some(true) => Visibility::Private,
            Some(false) => Visibility::Public,
            None => Visibility::Unclear,
        }),
        Err(ureq::Error::Status(404, _)) => Ok(Visibility::Missing),
        Err(e) => Err(e),
    }
}

const UNCLEAR: &str = "GitHub did not say whether that repository is private";

/// Clone the person's own private home repository into `dest` and make it this computer's home.
/// `git_base` is where git fetches from (https://github.com in production; a local folder in tests).
pub fn adopt(out: &mut dyn Write, c: &Ctx, full: &str, dest: &Path) -> bool {
    let Ctx { token, ep, git_base, settings, exe, today, .. } = *c;
    if !valid_full_name(full) {
        return other(out, "that is not a repository name (use owner/name)");
    }
    let Some(user) = who(out, ep, token) else { return false };
    let (owner, name) = full.split_once('/').unwrap();
    if !owner.eq_ignore_ascii_case(&user) {
        return other(out, "a home repository must be one of your own");
    }
    match visibility(ep, token, full) {
        Ok(Visibility::Private) => {}
        Ok(Visibility::Public) => {
            c.record(full, false);
            return other(out, "that repository is public; a home repository must be private");
        }
        Ok(Visibility::Missing) => {
            c.record(full, false);
            return other(out, "that repository was not found");
        }
        Ok(Visibility::Unclear) => return other(out, UNCLEAR),
        Err(e) => {
            fail_http(out, e);
            return false;
        }
    }
    if get(ep, token, &format!("/repos/{full}/contents/tree.toml")).is_err() {
        return other(out, "that repository is not a Hestia home repository (no tree.toml)");
    }
    let helper = match helper_for(exe) {
        Ok(h) => h,
        Err(e) => return other(out, &e.to_string()),
    };
    let url = format!("{git_base}/{full}.git");
    let already = crate::home::is_home(dest) && crate::home::remote(dest).is_some_and(|r| r.trim_end_matches(".git").ends_with(&format!("/{full}")));
    if !already {
        if dest.exists() && std::fs::read_dir(dest).map(|mut d| d.next().is_some()).unwrap_or(true) {
            return other(out, &format!("{} already has files in it; choose an empty place", dest.display()));
        }
        let Some(parent) = dest.parent() else { return other(out, "no place to put it") };
        if std::fs::create_dir_all(parent).is_err() {
            return other(out, "could not create the folder for it");
        }
        // clone beside the destination and move it in only if the destination is still free
        let part = parent.join(format!(".{name}.hestia-part"));
        let _ = std::fs::remove_dir_all(&part); // our own leftover from an earlier attempt, never user data
        if let Err(e) = git_ok(&["clone", "--quiet", &url, &part.to_string_lossy()], Some(&helper)) {
            let _ = std::fs::remove_dir_all(&part);
            let m = e.to_string();
            if m.contains("Could not resolve") || m.contains("unable to access") {
                failed(out, "offline", None);
                return false;
            }
            return other(out, &format!("could not download it: {}", m.replace(token, "***")));
        }
        if !part.join("tree.toml").is_file() {
            let _ = std::fs::remove_dir_all(&part);
            return other(out, "that repository is not a Hestia home repository (no tree.toml)");
        }
        if dest.exists() {
            let _ = std::fs::remove_dir(dest); // an empty folder we were told is free
        }
        if std::fs::rename(&part, dest).is_err() {
            let _ = std::fs::remove_dir_all(&part);
            return other(out, "could not move it into place");
        }
    }
    // pushes from this repository use the keyring too
    let _ = git_ok(&["-C", &dest.to_string_lossy(), "config", HELPER_KEY, &helper], None);
    if let Err(e) = crate::machine::write(dest, &crate::machine::probe(today)) {
        return other(out, &format!("could not register this computer: {e}"));
    }
    if let Err(e) = set_home_setting(settings, dest) {
        return other(out, &e.to_string());
    }
    // the private check above was a definite yes: "only on this computer" clears now, not at the watcher's next run (#269)
    c.record(full, true);
    emit(out, json!({"event": "cloned", "path": dest.to_string_lossy(), "repo": full}));
    true
}

/// Is `owner/name` a PRIVATE repository that belongs to the signed-in person? The watcher asks before every push.
pub fn check_private(out: &mut dyn Write, token: &str, ep: &Endpoints, full: &str) -> bool {
    if !valid_full_name(full) {
        return other(out, "that is not a repository name (use owner/name)");
    }
    let Some(user) = who(out, ep, token) else { return false };
    if !full.split('/').next().is_some_and(|o| o.eq_ignore_ascii_case(&user)) {
        return other(out, "not one of your own repositories");
    }
    match visibility(ep, token, full) {
        Ok(Visibility::Private) => {
            emit(out, json!({"event": "private", "repo": full}));
            true
        }
        Ok(Visibility::Public) => other(out, "that repository is public"),
        Ok(Visibility::Missing) => other(out, "that repository was not found"),
        Ok(Visibility::Unclear) => other(out, UNCLEAR),
        Err(e) => {
            fail_http(out, e);
            false
        }
    }
}

/// Everything in this repository's history is about to become reachable on GitHub: look first.
pub fn guard_history(dir: &Path) -> Result<()> {
    let found = crate::secrets::scan_git(dir, crate::secrets::Scope::AllHistory)?;
    if !found.is_empty() {
        let list: Vec<String> = found.iter().take(5).map(|(f, x)| format!("{f} ({})", x.rule)).collect();
        bail!("not published: {} possible secret(s) in the history: {}. Nothing was sent.", found.len(), list.join(", "));
    }
    Ok(())
}

/// Make a new PRIVATE repository on GitHub for the person's home, create the local home repository, and push it.
/// Order matters: nothing is sent until the whole history has been scanned, and a name that is already taken is reported
/// (`exists`) rather than reused.
pub fn create(out: &mut dyn Write, c: &Ctx, name: &str, dest: &Path) -> bool {
    let Ctx { token, ep, git_base, settings, exe, today, .. } = *c;
    if !valid_full_name(&format!("x/{name}")) {
        return other(out, "that is not a repository name (letters, digits, - _ and . only)");
    }
    let Some(user) = who(out, ep, token) else { return false };
    let full = format!("{user}/{name}");
    if dest.exists() && std::fs::read_dir(dest).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return other(out, &format!("{} already has files in it; choose an empty place", dest.display()));
    }
    let helper = match helper_for(exe) {
        Ok(h) => h,
        Err(e) => return other(out, &e.to_string()),
    };
    // 1. the repository on GitHub: private, no extras
    let body = json!({"name": name, "private": true, "description": "My home repository, managed by Hestia", "has_issues": false, "has_wiki": false, "has_projects": false});
    match crate::auth::agent().post(&format!("{}/user/repos", ep.api)).set("Authorization", &format!("Bearer {token}")).set("Accept", "application/vnd.github+json").send_json(body) {
        Ok(_) => {}
        Err(ureq::Error::Status(422, _)) => {
            failed(out, "exists", Some(("repo", &full)));
            return false;
        }
        Err(ureq::Error::Status(401, _)) => return other(out, "you are not signed in to GitHub"),
        Err(ureq::Error::Status(403, r)) if r.header("x-github-sso").is_none() => return other(out, "GitHub did not allow creating a repository with this sign-in"),
        Err(e) => {
            fail_http(out, e);
            return false;
        }
    }
    // 2. the local repository, then the guard, then the push
    if let Err(e) = crate::home::create(dest, None, today) {
        return other(out, &format!("the repository was created on GitHub as {full} but the local copy failed: {e:#}"));
    }
    if let Err(e) = guard_history(dest) {
        return other(out, &e.to_string());
    }
    let d = dest.to_string_lossy().to_string();
    let url = format!("{git_base}/{full}.git");
    for args in [vec!["-C", d.as_str(), "remote", "add", "origin", url.as_str()], vec!["-C", d.as_str(), "config", HELPER_KEY, helper.as_str()]] {
        if let Err(e) = git_ok(&args, None) {
            return other(out, &e.to_string());
        }
    }
    if let Err(e) = git_ok(&["-C", &d, "push", "--quiet", "-u", "origin", "main"], Some(&helper)) {
        let m = e.to_string();
        if m.contains("Could not resolve") || m.contains("unable to access") {
            failed(out, "offline", None);
            return false;
        }
        return other(out, &format!("created {full} but could not send the first copy: {}", m.replace(token, "***")));
    }
    // 3. tag it so it is found again on any computer (best effort: discover also matches the name)
    let _ = crate::auth::agent().put(&format!("{}/repos/{full}/topics", ep.api)).set("Authorization", &format!("Bearer {token}")).set("Accept", "application/vnd.github+json").send_json(json!({"names": [TOPIC]}));
    if let Err(e) = set_home_setting(settings, dest) {
        return other(out, &e.to_string());
    }
    // asking for a private repository is not proof of one: ask GitHub what it made, and record only a definite answer, so
    // "only on this computer" clears now and not at the watcher's next run (#269)
    match visibility(ep, token, &full) {
        Ok(Visibility::Private) => c.record(&full, true),
        Ok(Visibility::Public | Visibility::Missing) => c.record(&full, false),
        Ok(Visibility::Unclear) | Err(_) => {}
    }
    emit(out, json!({"event": "created", "repo": full, "path": d}));
    true
}

/// Where the settings file lives for the CLI.
pub fn default_settings() -> Option<PathBuf> {
    settings_path()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn tok() -> String {
        format!("{}_{}", "gho", "FAKE0123".repeat(5))
    }

    /// A GitHub that answers GET paths from a table (path -> (status, body)).
    fn fake(routes: Vec<(String, u16, String)>) -> (Endpoints, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { break };
                let mut data = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 { break }
                    data.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&data).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let want = text[..h].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                        if data.len() >= h + 4 + want { break }
                    }
                }
                let req = String::from_utf8_lossy(&data).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                seen2.lock().unwrap().push(req);
                let (code, body) = routes.iter().find(|(p, _, _)| *p == path).map(|(_, c, b)| (*c, b.clone())).unwrap_or((404, "{}".into()));
                let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        (Endpoints { web: base.clone(), api: base }, seen)
    }

    const LIST: &str = "/user/repos?affiliation=owner&visibility=private&sort=pushed&per_page=100";
    fn run_discover(routes: Vec<(String, u16, String)>) -> (bool, String) {
        let (ep, _) = fake(routes);
        let mut out = Vec::new();
        let ok = discover(&mut out, &tok(), &ep);
        (ok, String::from_utf8(out).unwrap())
    }
    fn me() -> (String, u16, String) {
        ("/user".into(), 200, r#"{"login":"ada"}"#.into())
    }
    fn repo(name: &str, private: bool, owner: &str, topics: &str, pushed: &str) -> String {
        format!(r#"{{"name":"{name}","private":{private},"owner":{{"login":"{owner}"}},"topics":{topics},"pushed_at":"{pushed}"}}"#)
    }

    #[test]
    fn finds_by_topic_and_by_name_with_tree_toml_newest_first_and_ignores_the_rest() {
        let list = format!("[{},{},{},{},{}]",
            repo("my-setup", true, "ada", r#"["hestia-home"]"#, "2026-11-10T12:00:00Z"),
            repo("home", true, "ada", "[]", "2026-11-09T12:00:00Z"),
            repo("hestia-home", true, "ada", "[]", "2026-11-08T12:00:00Z"),     // named right but no tree.toml
            repo("holiday-photos", true, "ada", "[]", "2026-11-07T12:00:00Z"),  // not a home
            repo("home", true, "someone-else", "[]", "2026-11-06T12:00:00Z"));  // not mine
        let (ok, out) = run_discover(vec![me(), (LIST.into(), 200, list), ("/repos/ada/home/contents/tree.toml".into(), 200, "{}".into())]);
        assert!(ok, "{out}");
        assert!(out.contains(r#""event":"found""#) && out.contains("ada/my-setup") && out.contains("ada/home"), "{out}");
        assert!(out.find("ada/my-setup").unwrap() < out.find("ada/home").unwrap(), "newest first: {out}");
        assert!(!out.contains("hestia-home\"") && !out.contains("holiday") && !out.contains("someone-else"), "{out}");
        assert!(!out.contains(&tok()) && !out.contains("gho_"));
    }

    #[test]
    fn none_when_nothing_qualifies_and_public_repos_never_count() {
        let list = format!("[{},{}]", repo("home", false, "ada", r#"["hestia-home"]"#, "2026-11-10T12:00:00Z"), repo("stuff", true, "ada", "[]", "2026-11-09T12:00:00Z"));
        let (ok, out) = run_discover(vec![me(), (LIST.into(), 200, list)]);
        assert!(ok && out.trim() == r#"{"event":"none"}"#, "{out}");
    }

    #[test]
    fn signed_out_and_offline_are_reported() {
        let (ok, out) = run_discover(vec![("/user".into(), 401, "{}".into())]);
        assert!(!ok && out.contains("not signed in"), "{out}");
        let dead = Endpoints { web: "http://127.0.0.1:9".into(), api: "http://127.0.0.1:9".into() };
        let mut o = Vec::new();
        assert!(!discover(&mut o, &tok(), &dead));
        assert!(String::from_utf8(o).unwrap().contains(r#""kind":"offline""#));
    }

    #[test]
    fn names_are_validated() {
        for ok in ["ada/home", "a-b/c_d.e"] { assert!(valid_full_name(ok), "{ok}"); }
        for bad in ["", "home", "ada/", "/home", "ada/home/x", "ada/../x", "a b/c", "ada/ho;me", "ada/.."] { assert!(!valid_full_name(bad), "{bad}"); }
    }

    #[test]
    fn the_home_setting_is_written_once_and_never_replaced_by_a_different_one() {
        let d = std::env::temp_dir().join(format!("ls-ghrepo-set-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let f = d.join("settings");
        set_home_setting(&f, Path::new("/home/x/Home")).unwrap();
        std::fs::write(&f, "scheme=dark\nhome=/home/x/Home\nwatch=on\n").unwrap();
        set_home_setting(&f, Path::new("/home/x/Home")).unwrap(); // same: fine
        assert!(set_home_setting(&f, Path::new("/home/x/Other")).unwrap_err().to_string().contains("already set"));
        let t = std::fs::read_to_string(&f).unwrap();
        assert!(t.contains("scheme=dark") && t.contains("watch=on") && t.matches("home=").count() == 1, "{t}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn git(dir: &Path, a: &[&str]) {
        let o = Command::new("git").arg("-C").arg(dir).args(a).env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t.t").env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@t.t").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    /// A pretend GitHub's git side: <base>/ada/home.git (a bare repo holding a home repository).
    fn git_side(tag: &str, with_tree: bool) -> (PathBuf, String) {
        let root = std::env::temp_dir().join(format!("ls-ghrepo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        if with_tree { std::fs::write(work.join("tree.toml"), "").unwrap(); } else { std::fs::write(work.join("readme"), "x").unwrap(); }
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-q", "-m", "init"]);
        let bare = root.join("git/ada/home.git");
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(&root, &["clone", "-q", "--bare", work.to_str().unwrap(), bare.to_str().unwrap()]);
        (root.clone(), format!("file://{}", root.join("git").display()))
    }

    fn adopt_routes(private: bool, tree: bool) -> Vec<(String, u16, String)> {
        vec![me(), ("/repos/ada/home".into(), 200, format!(r#"{{"private":{private}}}"#)), ("/repos/ada/home/contents/tree.toml".into(), if tree { 200 } else { 404 }, "{}".into())]
    }

    #[test]
    fn the_stored_helper_names_the_stable_path_and_a_stale_one_is_repaired() {
        let root = std::env::temp_dir().join(format!("ls-ghrepo-helper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("prefix/lib/hestia");
        for build in ["builds/b1/bin", "builds/b2/bin"] {
            std::fs::create_dir_all(lib.join(build)).unwrap();
            std::fs::write(lib.join(build).join("lifestream"), "").unwrap();
        }
        let b1 = lib.join("builds/b1/bin/lifestream");
        assert_eq!(stable_program(&b1), b1, "no `current` link: the program itself");
        std::os::unix::fs::symlink("builds/b2", lib.join("current")).unwrap();
        let stable = lib.join("current/bin/lifestream");
        assert_eq!(helper_for(&b1).unwrap(), format!("!'{}' auth git-credential", stable.display()));
        for other in ["/usr/bin/lifestream", "/x/target/release/lifestream", "/x/lib/hestia/builds/lifestream"] {
            assert_eq!(stable_program(Path::new(other)), Path::new(other));
        }

        let repo = root.join("Home");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        let gone = format!("!'{}' auth git-credential", lib.join("builds/pruned-long-ago/bin/lifestream").display());
        let theirs = "!'/usr/bin/gh' auth git-credential";
        git(&repo, &["config", "--add", HELPER_KEY, theirs]);
        git(&repo, &["config", "--add", HELPER_KEY, &gone]);
        assert!(repair_helper(&repo).unwrap());
        let now = Command::new("git").arg("-C").arg(&repo).args(["config", "--local", "--get-all", HELPER_KEY]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&now.stdout), format!("{theirs}\n!'{}' auth git-credential\n", stable.display()));
        assert!(!repair_helper(&repo).unwrap(), "already right: nothing changes");
        assert!(!repair_helper(&root.join("nowhere")).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adopt_clones_registers_this_computer_sets_home_once_and_never_prints_the_token() {
        let (root, base) = git_side("ok", true);
        let (ep, _) = fake(adopt_routes(true, true));
        let dest = root.join("Home");
        let settings = root.join("cfg/settings");
        let mut out = Vec::new();
        let ok = adopt(&mut out, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), "ada/home", &dest);
        let o = String::from_utf8(out).unwrap();
        assert!(ok, "{o}");
        assert!(o.contains(r#""event":"cloned""#) && o.contains("ada/home") && !o.contains("gho_"), "{o}");
        assert!(dest.join("tree.toml").is_file() && crate::home::is_home(&dest));
        assert_eq!(crate::machine::list(&dest).len(), 1, "this computer is registered");
        assert!(std::fs::read_to_string(&settings).unwrap().contains(&format!("home={}", dest.display())));
        // pushes from here use the keyring helper
        let c = Command::new("git").arg("-C").arg(&dest).args(["config", "--get", "credential.https://github.com.helper"]).output().unwrap();
        assert!(String::from_utf8_lossy(&c.stdout).contains("auth git-credential"));
        // doing it again is fine and changes nothing
        let mut out2 = Vec::new();
        assert!(adopt(&mut out2, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), "ada/home", &dest), "{}", String::from_utf8_lossy(&out2));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adopt_refuses_public_foreign_missing_nonhome_and_busy_destinations() {
        let (root, base) = git_side("no", true);
        let settings = root.join("cfg/settings");
        let run = |routes: Vec<(String, u16, String)>, full: &str, dest: &Path| {
            let (ep, _) = fake(routes);
            let mut out = Vec::new();
            let ok = adopt(&mut out, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), full, dest);
            (ok, String::from_utf8(out).unwrap())
        };
        let dest = root.join("Home");
        let (ok, o) = run(adopt_routes(false, true), "ada/home", &dest);
        assert!(!ok && o.contains("public") && !dest.exists(), "{o}");
        let (ok, o) = run(adopt_routes(true, true), "someone/home", &dest);
        assert!(!ok && o.contains("one of your own") && !dest.exists(), "{o}");
        let (ok, o) = run(adopt_routes(true, false), "ada/home", &dest);
        assert!(!ok && o.contains("tree.toml") && !dest.exists(), "{o}");
        let (ok, o) = run(adopt_routes(true, true), "not a name", &dest);
        assert!(!ok && o.contains("owner/name"), "{o}");
        // a folder that already has files is never touched
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("mine.txt"), "keep me").unwrap();
        let (ok, o) = run(adopt_routes(true, true), "ada/home", &dest);
        assert!(!ok && o.contains("already has files"), "{o}");
        assert_eq!(std::fs::read_to_string(dest.join("mine.txt")).unwrap(), "keep me");
        // a clone that turns out not to be a home repository is not left behind
        let (root2, base2) = git_side("nothome", false);
        let (ep, _) = fake(adopt_routes(true, true));
        let dest2 = root2.join("Home");
        let mut out = Vec::new();
        assert!(!adopt(&mut out, &Ctx::new(&tok(), &ep, &base2, &root2.join("s"), Path::new("/usr/bin/true"), "2026-11-11"), "ada/home", &dest2));
        assert!(!dest2.exists() && !root2.join(".home.hestia-part").exists());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&root2).unwrap();
    }
    #[test]
    fn check_private_accepts_only_your_own_private_repository() {
        let run = |routes: Vec<(String, u16, String)>, full: &str| {
            let (ep, _) = fake(routes);
            let mut out = Vec::new();
            let ok = check_private(&mut out, &tok(), &ep, full);
            (ok, String::from_utf8(out).unwrap())
        };
        let (ok, o) = run(vec![me(), ("/repos/ada/home".into(), 200, r#"{"private":true}"#.into())], "ada/home");
        assert!(ok && o.contains(r#""event":"private""#), "{o}");
        let (ok, o) = run(vec![me(), ("/repos/ada/home".into(), 200, r#"{"private":false}"#.into())], "ada/home");
        assert!(!ok && o.contains("public"), "{o}");
        let (ok, o) = run(vec![me()], "someone/home");
        assert!(!ok && o.contains("your own"), "{o}");
        let (ok, o) = run(vec![me()], "ada/missing");
        assert!(!ok && o.contains("not found"), "{o}");
    }

    #[test]
    fn check_private_fails_closed_on_renamed_transferred_forbidden_and_odd_answers() {
        let run = |routes: Vec<(String, u16, String)>| {
            let (ep, _) = fake(routes);
            let mut out = Vec::new();
            let ok = check_private(&mut out, &tok(), &ep, "ada/home");
            (ok, String::from_utf8(out).unwrap())
        };
        // a renamed or transferred repository answers with a redirect: never followed, never accepted
        for code in [301u16, 302, 307, 308] {
            let (ok, o) = run(vec![me(), ("/repos/ada/home".into(), code, "{}".into())]);
            assert!(!ok && o.contains(r#""event":"failed""#), "{code}: {o}");
        }
        // forbidden, rate-limited and server errors are refusals, not "probably private"
        for code in [403u16, 429, 500, 502] {
            let (ok, _) = run(vec![me(), ("/repos/ada/home".into(), code, "{}".into())]);
            assert!(!ok, "{code} must not count as private");
        }
        // an answer that does not say private:true (missing field, string, null) is not private
        for body in ["{}", r#"{"private":"true"}"#, r#"{"private":null}"#, "[]", "not json"] {
            let (ok, _) = run(vec![me(), ("/repos/ada/home".into(), 200, body.into())]);
            assert!(!ok, "{body} must not count as private");
        }
        // someone else's repository, even a private one, is not yours to push to
        let (ep, _) = fake(vec![me(), ("/repos/ada/home".into(), 200, r#"{"private":true}"#.into())]);
        let mut out = Vec::new();
        assert!(!check_private(&mut out, &tok(), &ep, "ada-org/home"));
        assert!(String::from_utf8(out).unwrap().contains("your own"));
    }

    fn create_routes(post_status: u16) -> Vec<(String, u16, String)> {
        vec![me(), ("/user/repos".into(), post_status, "{}".into()), ("/repos/ada/home/topics".into(), 200, "{}".into())]
    }

    /// The git side already holds an empty bare repository, as GitHub does right after creating one.
    fn empty_remote(tag: &str) -> (PathBuf, String, PathBuf) {
        let root = std::env::temp_dir().join(format!("ls-ghrepo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bare = root.join("git/ada/home.git");
        std::fs::create_dir_all(&bare).unwrap();
        git(&root, &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
        (root.clone(), format!("file://{}", root.join("git").display()), bare)
    }

    #[test]
    fn create_makes_the_private_repo_pushes_it_tags_it_and_sets_home_once() {
        for (k, v) in [("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t.t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t.t")] { unsafe { std::env::set_var(k, v) } }
        let (root, base, bare) = empty_remote("create");
        let (ep, seen) = fake(create_routes(201));
        let dest = root.join("Home");
        let settings = root.join("cfg/settings");
        let mut out = Vec::new();
        let ok = create(&mut out, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), "home", &dest);
        let o = String::from_utf8(out).unwrap();
        assert!(ok, "{o}");
        assert!(o.contains(r#""event":"created""#) && o.contains("ada/home") && !o.contains("gho_"), "{o}");
        assert!(crate::home::is_home(&dest));
        let pushed = Command::new("git").arg("-C").arg(&bare).args(["show", "main:tree.toml"]).output().unwrap();
        assert!(pushed.status.success(), "the first copy reached the remote");
        let reqs = seen.lock().unwrap().join("\n");
        assert!(reqs.contains("POST /user/repos") && reqs.contains(r#""private":true"#), "must ask for a PRIVATE repository");
        assert!(reqs.contains("PUT /repos/ada/home/topics") && reqs.contains("hestia-home"), "tagged so it is found again");
        assert!(std::fs::read_to_string(&settings).unwrap().contains(&format!("home={}", dest.display())));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn create_reports_a_taken_name_and_a_busy_folder_before_changing_anything() {
        let (root, base, _) = empty_remote("create-no");
        let settings = root.join("cfg/settings");
        let dest = root.join("Home");
        let (ep, _) = fake(create_routes(422));
        let mut out = Vec::new();
        assert!(!create(&mut out, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), "home", &dest));
        let o = String::from_utf8(out).unwrap();
        assert!(o.contains(r#""kind":"exists""#) && o.contains("ada/home") && !dest.exists(), "{o}");
        // a folder with files: refused without even contacting GitHub's create endpoint
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("mine.txt"), "keep me").unwrap();
        let (ep, seen) = fake(create_routes(201));
        let mut out = Vec::new();
        assert!(!create(&mut out, &Ctx::new(&tok(), &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11"), "home", &dest));
        assert!(String::from_utf8(out).unwrap().contains("already has files"));
        assert!(!seen.lock().unwrap().iter().any(|r| r.starts_with("POST")), "must not create anything on GitHub");
        assert_eq!(std::fs::read_to_string(dest.join("mine.txt")).unwrap(), "keep me");
        assert!(!settings.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// What sign-in recorded in `<share>/hestia` (all under the test's temp folder): (slug, private), or None.
    fn recorded(state: &Path) -> Option<(String, bool)> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(state.join("private-check.json")).ok()?).ok()?;
        Some((v["slug"].as_str()?.to_string(), v["private"].as_bool()?))
    }

    /// `backup-state` two days after sign-in (past the sign-in grace), with no watcher run since the one before sign-in: the
    /// push target is the GitHub address git really has after a real adopt.
    fn backup_state_after_signin(dest: &Path, state: &Path) -> &'static str {
        git(dest, &["remote", "set-url", "origin", "https://github.com/ada/home.git"]);
        let now = chrono::Utc::now().timestamp() + 2 * crate::backup::GRACE;
        std::fs::create_dir_all(state).unwrap();
        std::fs::write(state.join("watch-history.jsonl"), format!("{}\n", json!({"at": now - 3600, "result": "ok: 0 commit(s) (no remote yet)", "commits": 0}))).unwrap();
        crate::backup::compute_in(state, Some(dest), now, true).state
    }

    #[test]
    fn adopting_a_private_repository_clears_only_on_this_computer_at_once_without_a_watcher_run() {
        let (root, base) = git_side("rec-adopt", true);
        let state = root.join("share/hestia");
        let (ep, _) = fake(adopt_routes(true, true));
        let dest = root.join("Home");
        let mut out = Vec::new();
        let (settings, token) = (root.join("cfg/settings"), tok());
        let c = Ctx::new(&token, &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11").recording(&state);
        assert!(adopt(&mut out, &c, "ada/home", &dest), "{}", String::from_utf8_lossy(&out));
        assert_eq!(recorded(&state), Some(("ada/home".into(), true)), "sign-in records the definite private answer");
        assert!(!state.join("private-check.json.tmp").exists());
        assert_eq!(backup_state_after_signin(&dest, &state), "ok", "no longer local_only, and no watcher ran");
        // the same home without that record (what sign-in did before #269) is local_only until the watcher's next run
        std::fs::remove_file(state.join("private-check.json")).unwrap();
        assert_eq!(backup_state_after_signin(&dest, &state), "local_only");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adopting_a_public_or_gone_repository_records_false_and_offline_or_signed_out_records_nothing() {
        let (root, base) = git_side("rec-no", true);
        let run = |routes: Option<Vec<(String, u16, String)>>, tag: &str| {
            let state = root.join(format!("share-{tag}/hestia"));
            let dead = Endpoints { web: "http://127.0.0.1:9".into(), api: "http://127.0.0.1:9".into() };
            let ep = routes.map(|r| fake(r).0).unwrap_or(dead);
            let mut out = Vec::new();
            let (settings, token) = (root.join("cfg/settings"), tok());
            let c = Ctx::new(&token, &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11").recording(&state);
            assert!(!adopt(&mut out, &c, "ada/home", &root.join(format!("Home-{tag}"))), "{tag}");
            recorded(&state)
        };
        assert_eq!(run(Some(adopt_routes(false, true)), "public"), Some(("ada/home".into(), false)));
        assert_eq!(run(Some(vec![me()]), "gone"), Some(("ada/home".into(), false)));
        assert_eq!(run(None, "offline"), None, "an offline check proves nothing");
        assert_eq!(run(Some(vec![("/user".into(), 401, "{}".into())]), "signed-out"), None, "a signed-out check proves nothing");
        assert_eq!(run(Some(vec![me(), ("/repos/ada/home".into(), 500, "{}".into())]), "error"), None, "a server error proves nothing");
        assert_eq!(run(Some(vec![me(), ("/repos/ada/home".into(), 301, "{}".into())]), "moved"), None, "a redirect proves nothing");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn creating_records_what_github_says_it_made_and_nothing_when_it_cannot_say() {
        for (k, v) in [("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t.t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t.t")] { unsafe { std::env::set_var(k, v) } }
        for (tag, answer, want) in [("priv", (200u16, r#"{"private":true}"#), Some(true)), ("pub", (200, r#"{"private":false}"#), Some(false)), ("err", (502, "{}"), None), ("unclear", (200, "{}"), None)] {
            let (root, base, _) = empty_remote(&format!("rec-create-{tag}"));
            let state = root.join("share/hestia");
            let mut routes = create_routes(201);
            routes.push(("/repos/ada/home".into(), answer.0, answer.1.into()));
            let (ep, _) = fake(routes);
            let mut out = Vec::new();
            let (settings, token) = (root.join("cfg/settings"), tok());
            let c = Ctx::new(&token, &ep, &base, &settings, Path::new("/usr/bin/true"), "2026-11-11").recording(&state);
            assert!(create(&mut out, &c, "home", &root.join("Home")), "{tag}: {}", String::from_utf8_lossy(&out));
            assert_eq!(recorded(&state), want.map(|p| ("ada/home".to_string(), p)), "{tag}");
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[test]
    fn the_history_guard_refuses_a_secret_before_anything_is_sent() {
        for (k, v) in [("GIT_AUTHOR_NAME", "t"), ("GIT_AUTHOR_EMAIL", "t@t.t"), ("GIT_COMMITTER_NAME", "t"), ("GIT_COMMITTER_EMAIL", "t@t.t")] { unsafe { std::env::set_var(k, v) } }
        let d = std::env::temp_dir().join(format!("ls-ghrepo-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        crate::home::create(&d, None, "2026-01-01").unwrap();
        guard_history(&d).unwrap();
        std::fs::write(d.join("notes.txt"), format!("API_TOKEN={}\n", "aB1cD2eF3g".repeat(4))).unwrap();
        git(&d, &["add", "-A"]);
        git(&d, &["commit", "-q", "-m", "oops"]);
        let e = guard_history(&d).unwrap_err().to_string();
        assert!(e.contains("possible secret") && e.contains("notes.txt") && !e.contains("aB1cD2eF3g"), "{e}");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
