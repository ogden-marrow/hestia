//! "Your files" (#362, slice 1): what on this computer would be lost if the drive failed, and what only needs
//! instructions to get back. `lifestream files plan` walks the home folder and puts every folder into one of five
//! groups. Read-only: names, types and sizes, and `git` questions that write nothing. No link is followed, no other
//! drive is entered, private places are never opened. When unsure, something counts as yours.
//!
//! Hidden folders in the home folder are not looked at: settings are the home repository's job, and application data
//! (game saves kept there) is not covered yet.

use crate::deny;
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A repository with work GitHub does not have, or a project folder without git: goes to a private repository.
    Project,
    /// Your own files: encrypted before they leave the computer.
    Personal,
    /// Can be downloaded again: instructions only.
    Download,
    /// A repository that is already fully on a remote.
    Saved,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// relative to the home folder
    pub path: String,
    pub kind: Kind,
    pub bytes: u64,
    /// one plain sentence; for a download, how to get it back
    pub why: String,
}

/// Made again by building or running: neither uploaded nor listed.
pub(crate) const REBUILT: &[&str] = &["target", "node_modules", ".venv", "venv", "__pycache__", ".cache"];
/// Whole folders that a store or package manager brings back.
const STORES: &[(&str, &str)] = &[("SteamLibrary", "Steam games: sign in to Steam and install them again"), ("snap", "Snap apps and their data: install the apps again")];
const DOWNLOADED: &[(&str, &str)] = &[
    ("iso", "disc image"), ("img", "disk image"), ("img.xz", "disk image"), ("deb", "installer"), ("rpm", "installer"), ("appimage", "application"),
    ("msi", "installer"), ("gguf", "AI model"), ("safetensors", "AI model"),
];
const MARKERS: &[&str] = &["cargo.toml", "package.json", "pyproject.toml", "go.mod", "makefile", "cmakelists.txt", "modelfile"];
const CODE: &[&str] = &["py", "rs", "sh", "c", "cpp", "js", "ts", "go", "kicad_pro", "scad"];
const MAX_DEPTH: usize = 32;
/// A folder holding one of these was made by a build tool.
const BUILD_MARKS: &[&str] = &["CMakeCache.txt", "build.ninja", ".ninja_log", "CACHEDIR.TAG"];

/// Made again by building: by its name, or by what the build tool left in it.
pub(crate) fn build_output(dir: &Path) -> bool {
    BUILD_MARKS.iter().any(|m| dir.join(m).is_file())
}

/// A line of `git status` that is only a tool's own scratch, not work of yours.
fn scratch(dir: &Path, line: &str) -> bool {
    let Some(path) = line.strip_prefix("?? ") else { return false };
    let path = path.trim_matches('"');
    path == ".claude/" || path.starts_with(".claude/") || path.ends_with(".lck") || (path.ends_with('/') && build_output(&dir.join(path)))
}

fn ext(name: &str) -> &str {
    if name.to_ascii_lowercase().ends_with(".img.xz") { "img.xz" } else { name.rsplit_once('.').map(|(_, e)| e).unwrap_or("") }
}

pub(crate) fn downloaded(name: &str) -> Option<&'static str> {
    let e = ext(name).to_ascii_lowercase();
    DOWNLOADED.iter().find(|(x, _)| *x == e).map(|(_, what)| *what)
}

/// `jdk-21.0.1`, `tool_12.1.4_PUBLIC`: an unpacked release, known by a version in its name and the files a release ships.
fn unpacked_release(name: &str, entries: &[(String, bool)]) -> bool {
    let versioned = name.split(['-', '_']).any(|p| {
        let mut n = p.trim_start_matches('v').split('+').next().unwrap_or("").split('.');
        n.clone().count() >= 3 && n.all(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    });
    versioned && entries.iter().any(|(e, _)| matches!(e.as_str(), "bin" | "lib" | "LICENSE"))
}

/// git that runs nothing of the repository's own: no hooks, no fsmonitor, no index refresh written back.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A repository's group and sentence. `me` is the signed-in GitHub user, when known.
fn repository(dir: &Path, me: Option<&str>) -> (Kind, String) {
    let url = git(dir, &["remote", "get-url", "origin"]).or_else(|| {
        let first = git(dir, &["remote"])?.lines().next()?.to_string();
        git(dir, &["remote", "get-url", &first])
    });
    let changed = git(dir, &["status", "--porcelain"]).map(|s| s.lines().filter(|l| !scratch(dir, l)).count());
    let unsent = git(dir, &["rev-list", "--count", "--branches", "--not", "--remotes"]).and_then(|s| s.parse::<usize>().ok());
    let stashed = git(dir, &["stash", "list"]).map(|s| s.lines().count()).unwrap_or(0);
    // a linked worktree shares its branches and stashes with the main folder, which reports them
    let linked = git(dir, &["rev-parse", "--git-dir"]) != git(dir, &["rev-parse", "--git-common-dir"]);
    let (unsent, stashed) = if linked { (unsent.map(|_| 0), 0) } else { (unsent, stashed) };
    let (Some(changed), Some(unsent)) = (changed, unsent) else {
        return (Kind::Project, "A git repository Hestia could not read, so it counts as unsaved".into());
    };
    let Some(url) = url else { return (Kind::Project, "A git repository with no remote: it is only on this computer".into()) };
    if changed + unsent + stashed > 0 {
        return (Kind::Project, format!("Not on GitHub yet: {changed} changed files, {unsent} unpushed commits, {stashed} stashes"));
    }
    // credentials in a remote address are never repeated
    let url = match url.split_once("://").and_then(|(s, rest)| rest.split_once('@').map(|(_, h)| format!("{s}://{h}"))) {
        Some(clean) => clean,
        None => url,
    };
    let mine = me.is_none_or(|m| url.to_ascii_lowercase().contains(&format!("github.com/{}/", m.to_ascii_lowercase())) || url.to_ascii_lowercase().contains(&format!("github.com:{}/", m.to_ascii_lowercase())));
    if mine { (Kind::Saved, "Fully on its remote".into()) } else { (Kind::Download, format!("git clone {url}")) }
}

struct Walk<'a> {
    home: &'a Path,
    dev: u64,
    me: Option<&'a str>,
    /// (path, kind) to (bytes, why)
    items: BTreeMap<(String, Kind), (u64, String)>,
}

impl Walk<'_> {
    fn add(&mut self, path: &str, kind: Kind, bytes: u64, why: &str) {
        let e = self.items.entry((path.to_string(), kind)).or_insert_with(|| (0, why.to_string()));
        e.0 += bytes;
    }

    /// `owner` is the folder the files here are counted under; `rooted` says it is a repository or project, which keeps them all.
    fn dir(&mut self, dir: &Path, rel: &str, owner: (&str, Kind, &str), rooted: bool, depth: usize) {
        if depth > MAX_DEPTH || deny::private_place(rel) {
            return;
        }
        let Ok(read) = fs::read_dir(dir) else { return };
        let mut entries: Vec<(String, bool)> = read.flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e.file_type().ok()?.is_dir()))).collect();
        entries.sort();
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let (mut owned, mut kind, mut why) = (owner.0.to_string(), owner.1, owner.2.to_string());
        let mut rooted = rooted;
        if entries.iter().any(|(n, _)| n == ".git") {
            let (k, w) = repository(dir, self.me);
            (owned, kind, why, rooted) = (rel.to_string(), k, w, true);
            self.add(&owned, kind, 0, &why);
        } else if !rooted {
            if unpacked_release(name, &entries) {
                (owned, kind, why, rooted) = (rel.to_string(), Kind::Download, format!("An unpacked download: get {name} again from its maker"), true);
            } else if depth > 1 && entries.iter().any(|(n, is_dir)| !is_dir && (MARKERS.contains(&n.to_ascii_lowercase().as_str()) || CODE.contains(&ext(n)))) {
                (owned, kind, why, rooted) = (rel.to_string(), Kind::Project, "A project folder without git: it is only on this computer".into(), true);
            }
        }
        // folders beside repositories are projects too, even with no code in them
        let projects = !rooted && entries.iter().filter(|(n, d)| *d && dir.join(n).join(".git").exists()).count() >= 2;
        for (n, is_dir) in &entries {
            let path = dir.join(n);
            let child = format!("{rel}/{n}");
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.is_symlink() || meta.dev() != self.dev || deny::private_place(&child) {
                continue;
            }
            if *is_dir {
                if n == ".git" || n == ".claude" || REBUILT.contains(&n.as_str()) || build_output(&path) {
                    continue;
                }
                if projects && !path.join(".git").exists() {
                    self.dir(&path, &child, (&child, Kind::Project, "A project folder without git: it is only on this computer"), true, depth + 1);
                } else {
                    self.dir(&path, &child, (&owned, kind, &why), rooted, depth + 1);
                }
            } else if let Some(what) = downloaded(n) {
                self.add(&child, Kind::Download, meta.len(), &format!("Download the {what} {n} again"));
            } else if meta.is_file() {
                self.add(&owned, kind, meta.len(), &why);
            }
        }
    }
}

/// Every group of the home folder, biggest first within each group.
pub fn plan(home: &Path, me: Option<&str>) -> Result<Vec<Item>> {
    let meta = fs::metadata(home).with_context(|| format!("cannot read {}", home.display()))?;
    let mut w = Walk { home, dev: meta.dev(), me, items: BTreeMap::new() };
    let mut top: Vec<PathBuf> = fs::read_dir(w.home)?.flatten().map(|e| e.path()).collect();
    top.sort();
    for path in top {
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if name.starts_with('.') || meta.is_symlink() || meta.dev() != w.dev || deny::private_place(&name) {
            continue;
        }
        if let Some((_, how)) = STORES.iter().find(|(n, _)| *n == name) {
            w.add(&name, Kind::Download, size(&path, w.dev), how);
        } else if meta.is_dir() {
            w.dir(&path, &name, (&name, Kind::Personal, "Your own files"), false, 1);
        } else if meta.is_file() {
            w.add(&name, Kind::Personal, meta.len(), "Your own file");
        }
    }
    let mut out: Vec<Item> = w.items.into_iter().filter(|((_, k), (b, _))| *b > 0 || matches!(k, Kind::Project | Kind::Saved | Kind::Download)).map(|((path, kind), (bytes, why))| Item { path, kind, bytes, why }).collect();
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(b.bytes.cmp(&a.bytes)).then(a.path.cmp(&b.path)));
    Ok(out)
}

fn size(dir: &Path, dev: u64) -> u64 {
    let Ok(meta) = fs::symlink_metadata(dir) else { return 0 };
    if meta.is_symlink() || meta.dev() != dev {
        return 0;
    }
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(dir).map(|r| r.flatten().map(|e| size(&e.path(), dev)).sum()).unwrap_or(0)
}

/// One JSON line per item, then a summary with the total of each group.
pub fn cmd(home: Option<PathBuf>, me: Option<String>) -> Result<()> {
    let home = home.or_else(|| std::env::var_os("HOME").map(PathBuf::from)).context("no home folder")?;
    let items = plan(&home, me.as_deref())?;
    let mut totals: BTreeMap<Kind, (usize, u64)> = BTreeMap::new();
    for i in &items {
        let t = totals.entry(i.kind).or_default();
        *t = (t.0 + 1, t.1 + i.bytes);
        println!("{}", serde_json::to_string(i)?);
    }
    let summary: Vec<_> = totals.into_iter().map(|(kind, (count, bytes))| serde_json::json!({"kind": kind, "count": count, "bytes": bytes})).collect();
    println!("{}", serde_json::json!({"event": "summary", "groups": summary}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, rel: &str, bytes: usize) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![b'x'; bytes]).unwrap();
    }

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]).args(args).output().unwrap().status.success();
        assert!(ok, "git {args:?}");
    }

    /// a repository with one commit that its `origin` already has
    fn pushed(dir: &Path, url: &str) {
        fs::create_dir_all(dir).unwrap();
        run(dir, &["init", "-q"]);
        put(dir, "a.txt", 3);
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-qm", "one"]);
        run(dir, &["remote", "add", "origin", url]);
        run(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    #[test]
    fn every_folder_lands_in_the_group_that_protects_it() {
        let t = std::env::temp_dir().join(format!("hestia-files-plan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        put(&t, "Pictures/trip/a.jpg", 10);
        put(&t, "Downloads/distro.iso", 20);
        put(&t, "Downloads/notes.txt", 5);
        put(&t, "tools/jdk-21.0.1+9/bin/java", 30);
        put(&t, "SteamLibrary/steamapps/common/game.bin", 40);
        put(&t, ".ssh/id_ed25519", 9);
        put(&t, "code/loose/main.py", 7);
        put(&t, "code/loose/node_modules/dep/index.js", 1000);
        pushed(&t.join("code/done"), "https://github.com/me/done.git");
        // a remote address with a user name in it (put together here so it does not read as an email address)
        pushed(&t.join("code/theirs"), &["https://someone", "github.com/them/theirs.git"].join("@"));
        pushed(&t.join("code/dirty"), "https://github.com/me/dirty.git");
        put(&t, "code/dirty/new.txt", 4);
        put(&t, "code/renders/view.png", 6);
        // a clone of someone else's code that was only built, and one of your own with only a tool's folder, hold no work
        pushed(&t.join("code/built"), "https://github.com/them/built.git");
        put(&t, "code/built/b/CMakeCache.txt", 3);
        pushed(&t.join("code/tooled"), "https://github.com/me/tooled.git");
        put(&t, "code/tooled/.claude/launch.json", 3);
        let items = plan(&t, Some("me")).unwrap();
        let got = |path: &str| items.iter().find(|i| i.path == path).map(|i| (i.kind, i.bytes));
        assert_eq!(got("Pictures"), Some((Kind::Personal, 10)));
        assert_eq!(got("Downloads"), Some((Kind::Personal, 5)));
        assert_eq!(got("Downloads/distro.iso"), Some((Kind::Download, 20)));
        assert_eq!(got("tools/jdk-21.0.1+9"), Some((Kind::Download, 30)));
        assert_eq!(got("SteamLibrary"), Some((Kind::Download, 40)));
        assert_eq!(got("code/loose"), Some((Kind::Project, 7)), "build output is not counted");
        assert_eq!(got("code/renders"), Some((Kind::Project, 6)), "a folder beside repositories is a project");
        assert_eq!(got("code/done").map(|g| g.0), Some(Kind::Saved));
        assert_eq!(got("code/dirty").map(|g| g.0), Some(Kind::Project));
        let theirs = items.iter().find(|i| i.path == "code/theirs").unwrap();
        assert_eq!((theirs.kind, theirs.why.as_str()), (Kind::Download, "git clone https://github.com/them/theirs.git"));
        assert_eq!(got("code/built").map(|g| g.0), Some(Kind::Download));
        assert_eq!(got("code/tooled").map(|g| g.0), Some(Kind::Saved));
        assert!(items.iter().all(|i| !i.path.contains(".ssh")));
        fs::remove_dir_all(&t).unwrap();
    }
}
