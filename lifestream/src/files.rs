//! "Your files" (#362, slice 1): what on this computer would be lost if the drive failed, and what only needs
//! instructions to get back. `lifestream files plan` walks the home folder and puts every folder into one of five
//! groups. Read-only: names, types and sizes, and `git` questions that write nothing. No link is followed, no other
//! drive is entered, private places are never opened. When unsure, something counts as yours.
//!
//! Hidden folders in the home folder are not looked at: settings are the home repository's job, and application data
//! (game saves kept there) is not covered yet. What the person marked `sensitive = true` in the home repository's
//! `manifest/rules.toml` is not looked at either.

use crate::{coverage, deny};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, UNIX_EPOCH};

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
    /// how it was recognised (for `describe`; not part of the output)
    #[serde(skip)]
    pub from: From,
    /// the newest modification time (epoch seconds) of the files counted, 0 if none
    #[serde(skip)]
    pub changed: i64,
}

/// What an item is, as found on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    /// your own files
    Files,
    /// a git repository
    Repo,
    /// a project folder without git
    Folder,
    /// an unpacked release
    Unpacked,
    /// a store's folder (Steam, snap)
    Store,
    /// one downloaded file: what it is
    File(&'static str),
}

/// Made again by building or running: neither uploaded nor listed.
pub(crate) const REBUILT: &[&str] = &["target", "node_modules", ".venv", "venv", "__pycache__", ".cache"];
/// Whole folders that a store or package manager brings back.
const STORES: &[(&str, &str)] = &[("SteamLibrary", "Steam games: sign in to Steam and install them again")];
/// Parts of a Steam library anywhere that Steam brings back (saved games are in `compatdata` and `userdata`, not here).
const STEAM_PARTS: &[&str] = &["common", "downloading", "music", "shadercache", "temp", "workshop"];
/// `~/snap` holds what snap apps saved, not the apps.
const SNAP: &str = "Data your snap apps saved: installing the apps again does not bring it back";
const DOWNLOADED: &[(&str, &str)] = &[
    ("iso", "disc image"), ("img", "disk image"), ("img.xz", "disk image"), ("deb", "installer"), ("rpm", "installer"), ("appimage", "application"),
    ("msi", "installer"), ("msix", "installer"), ("dmg", "installer"), ("flatpak", "application"), ("gguf", "AI model"), ("safetensors", "AI model"),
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
    // a Windows program named as what installs one
    let lower = name.to_ascii_lowercase();
    if e == "exe" && (lower.contains("setup") || lower.contains("install")) {
        return Some("installer");
    }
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

/// Where this repository was cloned from (`origin`, else the first remote), with any sign-in in the address removed.
pub(crate) fn origin(dir: &Path) -> Option<String> {
    let url = git(dir, &["remote", "get-url", "origin"]).or_else(|| {
        let first = git(dir, &["remote"])?.lines().next()?.to_string();
        git(dir, &["remote", "get-url", &first])
    })?;
    // credentials in a remote address are never repeated
    Some(match url.split_once("://").and_then(|(s, rest)| rest.split_once('@').map(|(_, h)| format!("{s}://{h}"))) {
        Some(clean) => clean,
        None => url,
    })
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

/// An address on another computer: a remote that is a folder here is lost with this drive.
pub(crate) fn elsewhere(url: &str) -> bool {
    match url.split_once("://") {
        Some((scheme, _)) => scheme != "file",
        // `user@host:path`
        None => url.split_once(':').is_some_and(|(host, _)| host.contains('@') && !host.contains('/')),
    }
}

/// A repository's group and sentence. `me` is the signed-in GitHub user, when known.
fn repository(dir: &Path, me: Option<&str>) -> (Kind, String) {
    let url = origin(dir);
    let changed = git(dir, &["status", "--porcelain"]).map(|s| s.lines().filter(|l| !scratch(dir, l)).count());
    // only the remote the address is of counts: what another remote has (a copy on this drive) GitHub may lack
    let remote = git(dir, &["remote"]).and_then(|r| r.lines().find(|n| *n == "origin").or_else(|| r.lines().next()).map(str::to_string));
    let there = remote.map_or_else(|| "--remotes".to_string(), |r| format!("--remotes={r}"));
    let unsent = git(dir, &["rev-list", "--count", "--branches", "--not", &there]).and_then(|s| s.parse::<usize>().ok());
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
    if !elsewhere(&url) {
        return (Kind::Project, "A git repository whose remote is a folder on this computer".into());
    }
    let mine = me.is_none_or(|m| url.to_ascii_lowercase().contains(&format!("github.com/{}/", m.to_ascii_lowercase())) || url.to_ascii_lowercase().contains(&format!("github.com:{}/", m.to_ascii_lowercase())));
    if mine { (Kind::Saved, "Fully on its remote".into()) } else { (Kind::Download, format!("git clone {url}")) }
}

struct Walk<'a> {
    home: &'a Path,
    dev: u64,
    me: Option<&'a str>,
    /// more private places than the deny-list's (the person's own), relative to home
    private: &'a dyn Fn(&str) -> bool,
    deadline: Option<Instant>,
    /// the deadline passed: something was not looked at
    partial: bool,
    items: BTreeMap<(String, Kind), Found>,
    /// when saving: every file of yours that is not inside a repository (which git lists itself)
    collect: Option<Vec<String>>,
    /// when saving: what is not looked into because it is private, (path, is a folder), so it can be said
    withheld: Vec<(String, bool)>,
    /// when saving: folders that could not be read
    unread: Vec<String>,
    /// names that are not text, so they can be neither shown nor saved
    unreadable_names: u64,
    /// as in [`Listing`]
    saves: Vec<String>,
    rebuilt: Vec<(String, u64)>,
}

struct Found {
    bytes: u64,
    why: String,
    from: From,
    changed: i64,
}

/// Modification time in epoch seconds (0 when unknown).
fn mtime(m: &fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

impl Walk<'_> {
    fn add(&mut self, path: &str, kind: Kind, from: From, meta: Option<&fs::Metadata>, why: &str) {
        let e = self.items.entry((path.to_string(), kind)).or_insert_with(|| Found { bytes: 0, why: why.to_string(), from, changed: 0 });
        if let Some(m) = meta {
            e.bytes += m.len();
            e.changed = e.changed.max(mtime(m));
        }
    }

    fn keep(&mut self, rel: &str, kind: Kind, from: From) {
        if matches!(kind, Kind::Personal | Kind::Project) && from != From::Repo {
            if let Some(c) = self.collect.as_mut() {
                c.push(rel.to_string());
            }
        }
    }

    fn skip(&self, rel: &str) -> bool {
        // saving keeps private-looking things too, encrypted: only what is never sent is kept out
        let denied = if self.collect.is_some() { crate::worth::never(rel, &[]).is_some() } else { deny::private_place(rel) };
        denied || (self.private)(rel)
    }

    /// A Wine or Proton folder, or Steam's `userdata`: when saving, only saves and settings are taken from it.
    fn saves_only(&mut self, dir: &Path, rel: &str, depth: usize) {
        let (found, unread) = crate::saves::under(self.home, rel, &[]);
        self.unread.extend(unread);
        let found: Vec<String> = found.into_iter().filter(|f| !self.skip(f)).collect();
        let taken: u64 = found.iter().filter_map(|f| fs::symlink_metadata(self.home.join(f)).ok()).map(|m| m.len()).sum();
        let rest = self.size(dir, rel, depth).saturating_sub(taken);
        self.saves.extend(found);
        if rest > 0 {
            self.rebuilt.push((rel.to_string(), rest));
        }
    }

    fn late(&mut self) -> bool {
        let late = self.deadline.is_some_and(|d| Instant::now() >= d);
        self.partial |= late;
        late
    }

    /// `owner` is the folder the files here are counted under; `rooted` says it is a repository or project, which keeps them all.
    fn dir(&mut self, dir: &Path, rel: &str, owner: (&str, Kind, From, &str), rooted: bool, depth: usize) {
        // saving leaves nothing out for being deep; the limit only keeps the walk from running away
        let deepest = if self.collect.is_some() { MAX_DEPTH * 4 } else { MAX_DEPTH };
        if depth > deepest || self.skip(rel) || self.late() {
            return;
        }
        let Ok(read) = fs::read_dir(dir) else {
            self.unread.push(rel.to_string());
            return;
        };
        let mut entries: Vec<(String, bool)> = Vec::new();
        for e in read.flatten() {
            match (e.file_name().into_string(), e.file_type()) {
                (Ok(n), Ok(t)) => entries.push((n, t.is_dir())),
                _ => self.unreadable_names += 1,
            }
        }
        entries.sort();
        if self.collect.is_some() && owner.2 != From::Repo && !entries.iter().any(|(n, _)| n == ".git") && crate::saves::prefix_root(&entries) {
            self.saves_only(dir, rel, depth);
            return;
        }
        let name = rel.rsplit('/').next().unwrap_or(rel);
        let (mut owned, mut kind, mut from, mut why) = (owner.0.to_string(), owner.1, owner.2, owner.3.to_string());
        let mut rooted = rooted;
        if entries.iter().any(|(n, _)| n == ".git") {
            // saving asks each repository in detail itself, so it is not asked here as well
            let (k, w) = if self.collect.is_some() { (Kind::Project, String::new()) } else { repository(dir, self.me) };
            (owned, kind, from, why, rooted) = (rel.to_string(), k, From::Repo, w, true);
            self.add(&owned, kind, from, None, &why);
        } else if !rooted {
            if unpacked_release(name, &entries) {
                (owned, kind, from, why, rooted) = (rel.to_string(), Kind::Download, From::Unpacked, format!("An unpacked download: get {name} again from its maker"), true);
            } else if depth > 1 && entries.iter().any(|(n, is_dir)| !is_dir && (MARKERS.contains(&n.to_ascii_lowercase().as_str()) || CODE.contains(&ext(n)))) {
                (owned, kind, from, why, rooted) = (rel.to_string(), Kind::Project, From::Folder, "A project folder without git: it is only on this computer".into(), true);
            }
        }
        // folders beside repositories are projects too, even with no code in them
        let projects = !rooted && entries.iter().filter(|(n, d)| *d && dir.join(n).join(".git").exists()).count() >= 2;
        for (n, is_dir) in &entries {
            let path = dir.join(n);
            let child = format!("{rel}/{n}");
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if meta.is_symlink() || meta.dev() != self.dev {
                continue;
            }
            if self.skip(&child) {
                if self.collect.is_some() && matches!(kind, Kind::Personal | Kind::Project) && from != From::Repo {
                    self.withheld.push((child, *is_dir));
                }
                continue;
            }
            if *is_dir {
                if n == ".git" || n == ".claude" || REBUILT.contains(&n.as_str()) || build_output(&path) {
                    continue;
                }
                // the settings and sign-ins of snap apps, like the hidden folders of the home folder, are not saved yet
                if self.collect.is_some() && n.starts_with('.') && child.starts_with("snap/") {
                    continue;
                }
                // Proton's prefixes, and Steam's per-account folder
                let proton = name.eq_ignore_ascii_case("steamapps") && n == "compatdata" || n == "userdata" && dir.join("steamapps").is_dir();
                if self.collect.is_some() && from != From::Repo && proton {
                    self.saves_only(&path, &child, depth + 1);
                } else if name.eq_ignore_ascii_case("steamapps") && STEAM_PARTS.contains(&n.as_str()) {
                    let bytes = self.size(&path, &child, depth + 1);
                    self.add(&child, Kind::Download, From::Store, None, "Steam games: sign in to Steam and install them again");
                    if let Some(e) = self.items.get_mut(&(child.clone(), Kind::Download)) {
                        e.bytes += bytes;
                    }
                } else if projects && !path.join(".git").exists() {
                    self.dir(&path, &child, (&child, Kind::Project, From::Folder, "A project folder without git: it is only on this computer"), true, depth + 1);
                } else {
                    self.dir(&path, &child, (&owned, kind, from, &why), rooted, depth + 1);
                }
            } else if let Some(what) = downloaded(n) {
                self.add(&child, Kind::Download, From::File(what), Some(&meta), &format!("Download the {what} {n} again"));
            } else if meta.is_file() {
                self.add(&owned, kind, from, Some(&meta), &why);
                self.keep(&child, kind, from);
            }
        }
    }
}

/// Where the home repository is: the `home=` setting of this home folder, else `~/Home`.
pub(crate) fn home_repo(home: &Path) -> PathBuf {
    let settings = fs::read_to_string(home.join(".config/hestia/settings")).ok();
    settings.and_then(|t| crate::parse_settings_home(&t, home)).unwrap_or_else(|| home.join("Home"))
}

/// What the person marked private in the home repository's rules, relative to the home folder. Rules that are there but
/// cannot be read are an error: guessing that nothing is private would send what they said to keep.
pub(crate) fn own_rules(home: &Path) -> Result<Vec<String>> {
    rule_paths(home, crate::sensitive_paths)
}

/// What the person said `files save` must keep though it looks like it can be got again (`keep = true`).
pub(crate) fn keep_rules(home: &Path) -> Result<Vec<String>> {
    rule_paths(home, |file, real| crate::flagged_paths(file, real, "keep"))
}

fn rule_paths(home: &Path, read: impl Fn(&Path, &Path) -> Result<Vec<PathBuf>>) -> Result<Vec<String>> {
    let file = home_repo(home).join("manifest/rules.toml");
    let damaged = || format!("{} could not be read, so what you marked private is unknown", file.display());
    match fs::metadata(&file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(m) if m.is_file() && m.len() <= 1 << 20 => {}
        _ => bail!("{}", damaged()),
    }
    let real = fs::canonicalize(home).with_context(|| format!("cannot read {}", home.display()))?;
    let mut out = Vec::new();
    for path in read(&file, &real).with_context(damaged)? {
        let Some(rel) = path.strip_prefix(&real).ok().or_else(|| path.strip_prefix(home).ok()).and_then(Path::to_str) else { continue };
        let rel = rel.strip_prefix("~/").unwrap_or(rel).split('/').filter(|c| !c.is_empty() && *c != ".").collect::<Vec<_>>().join("/");
        if !rel.is_empty() {
            out.push(rel);
        }
    }
    Ok(out)
}

/// The home repository relative to the home folder, when it is inside it.
pub(crate) fn home_repo_rel(home: &Path) -> Option<String> {
    let real = fs::canonicalize(home).ok()?;
    let repo = fs::canonicalize(home_repo(home)).ok()?;
    repo.strip_prefix(real).ok()?.to_str().filter(|r| !r.is_empty()).map(str::to_string)
}

/// The plan, and (for saving) every file of yours that is not inside a repository.
pub(crate) struct Listing {
    pub items: Vec<Item>,
    pub files: Vec<String>,
    /// private places beside them: (path, is a folder)
    pub withheld: Vec<(String, bool)>,
    /// saved games and settings found in Wine prefixes, Proton's and Steam's folders
    pub saves: Vec<String>,
    /// those folders, and the size of what is not a save or a setting
    pub rebuilt: Vec<(String, u64)>,
    /// folders that could not be read
    pub unread: Vec<String>,
    pub unreadable_names: u64,
}

/// What is never looked at here: the person's own private places, and the copies `files save` puts in the home repository.
fn kept_out(home: &Path) -> Result<Vec<String>> {
    let mut out = own_rules(home)?;
    out.extend(home_repo_rel(home).map(|r| format!("{r}/{}", crate::vault::COPIES)));
    Ok(out)
}

/// Every group of the home folder, biggest first within each group.
pub fn plan(home: &Path, me: Option<&str>) -> Result<Vec<Item>> {
    let out = kept_out(home)?;
    Ok(plan_within(home, me, &|rel| coverage::covered_by(&out, rel), None)?.0)
}

/// `plan` that also lists the files.
pub(crate) fn listing(home: &Path, me: Option<&str>) -> Result<Listing> {
    let out = kept_out(home)?;
    Ok(walk(home, me, &|rel| coverage::covered_by(&out, rel), None, true)?.0)
}

/// `plan` that also keeps out of `private` places and stops at `deadline`; the second value says it could not finish.
pub(crate) fn plan_within(home: &Path, me: Option<&str>, private: &dyn Fn(&str) -> bool, deadline: Option<Instant>) -> Result<(Vec<Item>, bool)> {
    let (listing, partial) = walk(home, me, private, deadline, false)?;
    Ok((listing.items, partial))
}

fn walk(home: &Path, me: Option<&str>, private: &dyn Fn(&str) -> bool, deadline: Option<Instant>, collect: bool) -> Result<(Listing, bool)> {
    let meta = fs::metadata(home).with_context(|| format!("cannot read {}", home.display()))?;
    let mut w = Walk { home, dev: meta.dev(), me, private, deadline, partial: false, items: BTreeMap::new(), collect: collect.then(Vec::new), withheld: Vec::new(), unread: Vec::new(), unreadable_names: 0, saves: Vec::new(), rebuilt: Vec::new() };
    let mut top: Vec<PathBuf> = fs::read_dir(w.home)?.flatten().map(|e| e.path()).collect();
    top.sort();
    for path in top {
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            w.unreadable_names += 1;
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if name.starts_with('.') || meta.is_symlink() || meta.dev() != w.dev {
            continue;
        }
        if w.skip(&name) {
            if collect {
                w.withheld.push((name, meta.is_dir()));
            }
            continue;
        }
        // saving walks a game library too: saved games lie in it
        if let Some((_, how)) = STORES.iter().find(|(n, _)| *n == name && !collect) {
            let bytes = w.size(&path, &name, 0);
            w.add(&name, Kind::Download, From::Store, None, how);
            if let Some(e) = w.items.get_mut(&(name.clone(), Kind::Download)) {
                e.bytes += bytes;
            }
        } else if name == "snap" && meta.is_dir() {
            if collect {
                w.dir(&path, &name, (&name, Kind::Personal, From::Files, SNAP), true, 1);
            } else {
                let bytes = w.size(&path, &name, 0);
                w.add(&name, Kind::Personal, From::Files, None, SNAP);
                if let Some(e) = w.items.get_mut(&(name.clone(), Kind::Personal)) {
                    e.bytes += bytes;
                }
            }
        } else if meta.is_dir() {
            w.dir(&path, &name, (&name, Kind::Personal, From::Files, "Your own files"), false, 1);
        } else if meta.is_file() {
            w.add(&name, Kind::Personal, From::Files, Some(&meta), "Your own file");
            w.keep(&name, Kind::Personal, From::Files);
        }
    }
    let mut out: Vec<Item> = w
        .items
        .into_iter()
        .filter(|((_, k), f)| f.bytes > 0 || matches!(k, Kind::Project | Kind::Saved | Kind::Download))
        .map(|((path, kind), f)| Item { path, kind, bytes: f.bytes, why: f.why, from: f.from, changed: f.changed })
        .collect();
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then(b.bytes.cmp(&a.bytes)).then(a.path.cmp(&b.path)));
    Ok((Listing { items: out, files: w.collect.unwrap_or_default(), withheld: w.withheld, saves: w.saves, rebuilt: w.rebuilt, unread: w.unread, unreadable_names: w.unreadable_names }, w.partial))
}

impl Walk<'_> {
    /// The size of a store's folder; a private place inside it (a browser's snap) is not opened.
    fn size(&mut self, dir: &Path, rel: &str, depth: usize) -> u64 {
        let Ok(meta) = fs::symlink_metadata(dir) else { return 0 };
        if meta.is_symlink() || meta.dev() != self.dev {
            return 0;
        }
        if !meta.is_dir() {
            return meta.len();
        }
        if depth > MAX_DEPTH || self.late() {
            return 0;
        }
        let Ok(read) = fs::read_dir(dir) else { return 0 };
        let mut sum = 0;
        for e in read.flatten() {
            let child = format!("{rel}/{}", e.file_name().to_string_lossy());
            if !self.skip(&child) {
                sum += self.size(&e.path(), &child, depth + 1);
            }
        }
        sum
    }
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

    #[test]
    fn snap_data_is_yours_own_rules_are_kept_and_a_remote_on_this_drive_is_no_copy() {
        let t = std::env::temp_dir().join(format!("hestia-files-rules-{}", std::process::id()));
        let _ = fs::remove_dir_all(&t);
        put(&t, "snap/editor/common/notes.txt", 4);
        put(&t, "snap/editor/common/.config/session", 8);
        put(&t, "snap/firefox/common/key", 100);
        put(&t, "Documents/ours/diary.txt", 5);
        put(&t, "Documents/other.txt", 1);
        put(&t, "games/steamapps/common/title/data.pak", 50);
        put(&t, "Home/files/Documents/other.txt", 1);
        put(&t, "Home/manifest/rules.toml", 0);
        fs::write(t.join("Home/manifest/rules.toml"), "[[rule]]\nsensitive = true\npath = \"Documents/ours\"\n").unwrap();
        pushed(&t.join("code/local"), "/srv/copies/local.git");

        let items = plan(&t, Some("me")).unwrap();
        let got = |path: &str| items.iter().find(|i| i.path == path).map(|i| (i.kind, i.bytes));
        assert_eq!(got("snap"), Some((Kind::Personal, 12)), "{items:?}");
        assert_eq!(got("Documents"), Some((Kind::Personal, 1)), "what is marked private is not looked at");
        assert_eq!(got("games/steamapps/common"), Some((Kind::Download, 50)));
        assert_eq!(got("Home").map(|g| g.1), Some(fs::metadata(t.join("Home/manifest/rules.toml")).unwrap().len()), "the copies are not counted again");
        assert_eq!(got("code/local").map(|g| g.0), Some(Kind::Project));

        let list = listing(&t, Some("me")).unwrap();
        for f in ["snap/editor/common/notes.txt", "Documents/other.txt"] {
            assert!(list.files.iter().any(|x| x == f), "{f} in {:?}", list.files);
        }
        assert!(list.files.iter().all(|f| !f.contains(".config") && !f.contains("ours") && !f.contains("steamapps") && !f.starts_with("Home/files/")), "{:?}", list.files);

        fs::write(t.join("Home/manifest/rules.toml"), "[[rule").unwrap();
        assert!(plan(&t, None).unwrap_err().to_string().contains("could not be read"));
        fs::remove_dir_all(&t).unwrap();
    }
}
