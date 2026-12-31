//! The whole computer, not only the folders someone pointed at (#331, slice 1). The one reader (`lifestream survey`).
//!
//! It walks the whole home folder and sorts every area into one of five classes: backed up, left out (with why), private,
//! large data (`bulk`), or not covered. It also counts the installed software. An area is a top-level entry of the home
//! folder; folders that only hold other things (`.config`, `.local/share`, `snap`, a folder that holds a listed or a
//! private path) are opened and their entries are the areas.
//!
//! Strictly read-only. Only names, types and sizes are looked at. The only files opened are Hestia's own: the settings
//! file, the capture list, the never-capture rules of the home repository and the two left-out lists; `git ls-files` says
//! what the home repository has committed. No link is followed, no other filesystem is entered, and a private place
//! (`deny::private_place`, plus the person's own `sensitive = true` rules) is named and never entered. It is bounded by a
//! time budget, an entry count, per-area and depth caps; whatever was not measured is `null` and the summary says
//! `partial`. Memory is the areas (capped) plus one open folder per level.
//!
//! The one thing written is the cache for the app, `<share>/hestia/survey.json` (mode 600), on this computer only: it is
//! never put in the home repository (and `.local/share/hestia` is on the never-capture list).

use crate::coverage::{self, Where};
use crate::deny;
use anyhow::{Context, Result};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const DEFAULT_LIMIT: usize = 500;
pub const MAX_LIMIT: usize = 5000;
pub const DEFAULT_SECONDS: u64 = 60;
/// Entries looked at in all, and in any one area (past it the area's size is unknown).
const DEFAULT_ENTRIES: u64 = 3_000_000;
const DEFAULT_PER_AREA: u64 = 1_000_000;
/// Areas kept (and cached); entries taken from one opened folder.
const MAX_AREAS: usize = MAX_LIMIT;
const DIR_CAP: usize = 10_000;
/// Deeper than this is not measured (one folder is held open per level).
const MAX_DEPTH: usize = 64;
/// The same limits `coverage` suggests within: the backup is not a place for big or deep folders.
const SUGGEST_BYTES: u64 = 50 * 1024 * 1024;
const SUGGEST_ENTRIES: u64 = 2000;
const SUGGEST_DEPTH: usize = 4;
const OUTPUT_CAP: usize = 1024 * 1024;
const RULES_CAP: u64 = 1024 * 1024;
const COUNT_CAP: usize = 100_000;

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    BackedUp,
    LeftOut,
    Private,
    Bulk,
    Uncovered,
}

const CLASSES: [(Class, &str); 5] = [(Class::Uncovered, "uncovered"), (Class::LeftOut, "left_out"), (Class::BackedUp, "backed_up"), (Class::Private, "private"), (Class::Bulk, "bulk")];

/// One line of the output.
#[derive(Serialize, Debug, Clone)]
pub struct Area {
    /// relative to the home folder; null when it cannot be shown safely
    pub path: Option<String>,
    pub class: Class,
    /// null when not measured (private, a link, another drive, out of budget)
    pub bytes: Option<u64>,
    /// one plain sentence
    pub why: String,
    /// safe to add to the capture list
    pub suggest: bool,
    #[serde(skip)]
    rel: String,
    /// still to be measured
    #[serde(skip)]
    todo: Option<Todo>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Todo {
    Folder,
    File,
}

#[derive(Serialize, Debug, Clone, Default, PartialEq)]
pub struct Installed {
    /// system packages (dpkg)
    pub packages: Option<u64>,
    pub snaps: Option<u64>,
    pub flatpaks: Option<u64>,
    /// applications with a menu entry
    pub apps: Option<u64>,
    pub cargo_programs: Option<u64>,
}

pub struct Report {
    pub areas: Vec<Area>,
    pub installed: Installed,
    pub partial: bool,
    /// entries looked at
    pub entries: u64,
}

/// Where this computer's things are (tests point all of it at temporary folders).
pub struct Computer {
    pub at: Where,
    pub dpkg_info: PathBuf,
    pub snap_dir: PathBuf,
    pub flatpak_dirs: Vec<PathBuf>,
}

impl Computer {
    pub fn this_computer(home: PathBuf) -> Computer {
        let flatpak_dirs = vec![PathBuf::from("/var/lib/flatpak/app"), home.join(".local/share/flatpak/app")];
        Computer { at: Where::this_computer(home), dpkg_info: "/var/lib/dpkg/info".into(), snap_dir: "/snap".into(), flatpak_dirs }
    }
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub time: Duration,
    pub entries: u64,
    pub per_area: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Budget { time: Duration::from_secs(DEFAULT_SECONDS), entries: DEFAULT_ENTRIES, per_area: DEFAULT_PER_AREA }
    }
}

/// Folders that are opened (their entries are the areas), besides the parents of private and listed paths.
pub(crate) const CONTAINERS: &[&str] = &[".config", ".local", ".local/share", ".local/state", ".var", ".var/app", "snap", ".cargo"];

/// Large data by place (lower case): size only, never suggested.
const BULK_PLACES: &[(&str, &str)] = &[
    (".steam", "Games"), (".local/share/steam", "Games"), ("snap/steam", "Games"), (".var/app/com.valvesoftware.steam", "Games"),
    ("steam", "Games"), ("games", "Games"), (".wine", "Games and Windows programs"), (".local/share/lutris", "Games"),
    (".local/share/bottles", "Games and Windows programs"), (".local/share/heroic", "Games"),
    ("videos", "Videos"), ("music", "Music"), ("pictures", "Pictures"),
    (".local/share/trash", "Deleted files"), ("virtualbox vms", "Virtual machines"), (".local/share/libvirt", "Virtual machines"),
    (".local/share/gnome-boxes", "Virtual machines"), (".local/share/containers", "Containers"),
    (".local/share/flatpak", "Installed programs"), (".rustup", "Downloaded tools"), (".cargo/registry", "Downloaded tools"),
    (".cargo/git", "Downloaded tools"), (".npm", "Downloaded tools"), (".nvm", "Downloaded tools"), (".pyenv", "Downloaded tools"),
    (".m2", "Downloaded tools"), (".android", "Downloaded tools"), ("android", "Downloaded tools"),
    (".ollama", "Downloaded models"), (".lmstudio", "Downloaded models"),
];

/// Large or rebuildable data by folder name, wherever an area has that name (lower case).
const BULK_NAMES: &[(&str, &str)] = &[
    (".cache", "Caches"), ("cache", "Caches"), ("caches", "Caches"), ("__pycache__", "Build output"), ("node_modules", "Build output"),
    ("target", "Build output"), (".venv", "Build output"), ("venv", "Build output"), (".gradle", "Build output"),
    ("steamapps", "Games"), ("steamlibrary", "Games"),
];

fn bulk_of(rel: &str) -> Option<&'static str> {
    let lower = rel.to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    BULK_PLACES.iter().find(|(p, _)| *p == lower).or_else(|| BULK_NAMES.iter().find(|(n, _)| *n == name)).map(|(_, k)| *k)
}

/// Never suggested although not refused by the deny-list: places known to keep sign-ins, keys or a history of what you
/// did in ordinary files.
const NEVER_SUGGEST: &[&str] = &[
    ".config/hub", ".config/doctl", ".config/1password", ".config/nordvpn", ".config/obs-studio", ".config/filezilla", ".config/remmina",
    ".config/teams", ".config/spotify", ".config/code", ".config/zoom", ".config/dconf", ".config/libreoffice", ".config/syncthing",
    ".config/transmission", ".config/qbittorrent", ".s3cfg", ".boto", ".subversion", ".composer", ".pki", ".zoom", ".vnc", ".purple",
    ".irssi", ".weechat", ".muttrc", ".msmtprc", ".mbsyncrc", ".fetchmailrc", ".offlineimaprc", ".wget-hsts", ".minikube",
];

/// A name that says an app keeps sign-ins or a database there: look first, so never a suggestion.
fn session_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["cookie", "credential", "auth", "session", "login", "passwd", "apikey", "api_key", "local storage", "indexeddb", "wallet"].iter().any(|w| n.contains(w))
        || [".db", ".sqlite", ".sqlite3", ".ldb"].iter().any(|x| n.ends_with(x))
}

/// Is this a place settings live in (the only places ever suggested)? Documents and app data are the person's call.
fn settings_place(rel: &str) -> bool {
    if !rel.starts_with('.') {
        return false;
    }
    let under = |p: &str| rel == p || rel.strip_prefix(p).is_some_and(|r| r.starts_with('/'));
    let data = under(".local") || under(".var") || under(".cargo");
    !data || [".local/bin", ".local/share/fonts", ".local/share/themes", ".local/share/icons", ".local/share/applications", ".local/share/gnome-shell", ".local/share/nautilus"].iter().any(|p| under(p))
}

/// What a walk of one area found.
#[derive(Default)]
struct Size {
    bytes: u64,
    entries: u64,
    depth: usize,
    /// every entry was counted
    complete: bool,
    private_inside: bool,
    unreadable_inside: bool,
    mount_inside: bool,
    session_inside: bool,
}

struct Walk {
    deadline: Instant,
    left: u64,
    seen: u64,
    per_area: u64,
    dev: u64,
    partial: bool,
    /// the person's own never-read paths, relative to the home folder
    mine: Vec<String>,
}

impl Walk {
    fn private(&self, rel: &str) -> bool {
        deny::private_place(rel) || coverage::covered_by(&self.mine, rel)
    }

    /// Count one more entry; false when the budget is used up (and the result is partial from here on).
    fn spend(&mut self) -> bool {
        if self.left == 0 || Instant::now() >= self.deadline {
            self.partial = true;
            return false;
        }
        self.left -= 1;
        self.seen += 1;
        true
    }

    /// The size of a folder, from names and sizes only. Links are not followed, other filesystems and private places are
    /// not entered. None: the folder itself cannot be opened.
    fn measure(&mut self, dir: &Path, rel: &str) -> Option<Size> {
        let mut s = Size { complete: true, ..Size::default() };
        let mut stack = vec![(fs::read_dir(dir).ok()?, rel.to_string())];
        while let Some((rd, drel)) = stack.last_mut() {
            let Some(next) = rd.next() else {
                stack.pop();
                continue;
            };
            let Ok(entry) = next else {
                s.unreadable_inside = true;
                continue;
            };
            if s.entries >= self.per_area {
                self.partial = true;
                s.complete = false;
                break;
            }
            if !self.spend() {
                s.complete = false;
                break;
            }
            s.entries += 1;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let frel = format!("{drel}/{name}");
            if self.private(&frel) {
                s.private_inside = true;
                continue;
            }
            s.session_inside |= session_name(&name);
            let Ok(t) = entry.file_type() else {
                s.unreadable_inside = true;
                continue;
            };
            if !t.is_dir() && !t.is_file() {
                continue; // a link is never followed; sockets and pipes have no size
            }
            let Ok(m) = entry.metadata() else {
                s.unreadable_inside = true;
                continue;
            };
            if m.dev() != self.dev {
                s.mount_inside = true;
                continue;
            }
            if t.is_file() {
                s.bytes += m.len();
                continue;
            }
            let depth = stack.len() + 1;
            if depth > MAX_DEPTH {
                self.partial = true;
                s.complete = false;
                continue;
            }
            s.depth = s.depth.max(depth);
            match fs::read_dir(entry.path()) {
                Ok(rd) => stack.push((rd, frel)),
                Err(_) => s.unreadable_inside = true,
            }
        }
        Some(s)
    }
}

fn area(rel: &str, class: Class, bytes: Option<u64>, why: impl Into<String>) -> Area {
    Area { path: crate::leftout::shown(rel), class, bytes, why: why.into(), suggest: false, rel: rel.to_string(), todo: None }
}

const WHY_PRIVATE: &str = "Private: it can hold keys, sign-ins or passwords, so Hestia never opens or backs it up";
const WHY_LISTED: &str = "In your capture list, so it is part of your backup";
const WHY_REPO: &str = "Committed in your Hestia home folder, so it is part of your backup";
const WHY_REPO_NOT: &str = "In your Hestia home folder but not all committed there, so not all of it is backed up";

/// What the home repository has and has not committed, as the names directly in it. Names only, from git's index.
struct Repo {
    rel: String,
    tracked: HashSet<String>,
    untracked: HashSet<String>,
}

fn first_names(listing: &str) -> HashSet<String> {
    listing.split('\0').filter_map(|p| p.split('/').next()).filter(|n| !n.is_empty()).map(String::from).collect()
}

/// The home repository when it is a git repository inside the home folder (reached through no link out of it).
fn home_repo(w: &Where) -> Option<Repo> {
    let dir = fs::canonicalize(coverage::repo_of(w)).ok()?;
    let rel = dir.strip_prefix(&w.home).ok()?.to_str()?.to_string();
    if rel.is_empty() || !dir.join(".git").exists() {
        return None;
    }
    let git = |args: &[&str]| crate::backup::git(&dir, &[&["-c", "core.fsmonitor=false"], args].concat());
    let tracked = first_names(&git(&["ls-files", "-z"])?);
    let untracked = first_names(&git(&["ls-files", "-z", "--others", "--directory", "--no-empty-directory"])?);
    Some(Repo { rel, tracked, untracked })
}

/// The person's own never-read paths (`manifest/rules.toml` of the home repository), relative to the home folder.
pub(crate) fn own_private(w: &Where) -> Vec<String> {
    let p = coverage::repo_of(w).join("manifest/rules.toml");
    if !fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file() && m.len() <= RULES_CAP) {
        return vec![];
    }
    crate::sensitive_paths(&p, &w.home)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.strip_prefix(&w.home).ok()?.to_str())
        .map(|p| p.trim_end_matches('/').to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

struct Sorter<'a> {
    walk: Walk,
    list: &'a [String],
    repo: Option<Repo>,
    areas: Vec<Area>,
}

impl Sorter<'_> {
    fn push(&mut self, a: Area) {
        if self.areas.len() < MAX_AREAS {
            self.areas.push(a);
        } else {
            self.walk.partial = true;
        }
    }

    /// Is this folder opened so its entries are told apart?
    fn holds_things(&self, rel: &str) -> bool {
        let below = |p: &str| p.strip_prefix(rel).is_some_and(|r| r.starts_with('/'));
        CONTAINERS.contains(&rel)
            || deny::SENSITIVE_DIRS.iter().any(|(d, _)| below(d))
            || self.walk.mine.iter().chain(self.list).any(|p| below(p))
            || self.repo.as_ref().is_some_and(|r| r.rel == rel || below(&r.rel))
    }

    /// Classify every entry of one folder (`rel` empty: the home folder).
    fn open(&mut self, dir: &Path, rel: &str) {
        let Ok(rd) = fs::read_dir(dir) else {
            self.push(area(rel, Class::Uncovered, None, "Hestia cannot open this folder, so it cannot say what is in it"));
            return;
        };
        let mut entries: Vec<(std::ffi::OsString, fs::DirEntry)> = Vec::new();
        for e in rd.flatten() {
            if entries.len() >= DIR_CAP {
                self.walk.partial = true;
                break;
            }
            if !self.walk.spend() {
                break;
            }
            entries.push((e.file_name(), e));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, e) in entries {
            let name = name.to_string_lossy();
            let frel = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
            self.one(&e, &frel, &name);
        }
    }

    fn one(&mut self, e: &fs::DirEntry, rel: &str, name: &str) {
        if self.walk.private(rel) {
            self.push(area(rel, Class::Private, None, WHY_PRIVATE));
            return;
        }
        let listed = coverage::covered_by(self.list, rel);
        let Ok(t) = e.file_type() else { return };
        if t.is_symlink() {
            let a = if listed {
                area(rel, Class::BackedUp, None, "A link in your capture list; what it points to inside your home folder is backed up")
            } else {
                area(rel, Class::Uncovered, None, "A link to somewhere else; Hestia does not follow it")
            };
            self.push(a);
            return;
        }
        let Ok(m) = e.metadata() else {
            self.push(area(rel, Class::Uncovered, None, "Hestia cannot look at this"));
            return;
        };
        if m.dev() != self.walk.dev {
            self.push(area(rel, Class::Uncovered, None, "Another drive or network folder is attached here; Hestia does not look inside it"));
            return;
        }
        if !t.is_dir() && !t.is_file() {
            return; // sockets and pipes hold nothing
        }
        let mut class = Class::Uncovered;
        let mut why = String::new();
        if let Some(repo) = self.repo.as_ref() {
            // entries directly in the home repository: what git has, from its index
            if rel.strip_suffix(name).and_then(|p| p.strip_suffix('/')) == Some(repo.rel.as_str()) {
                if name == ".git" {
                    return;
                }
                if repo.untracked.contains(name) {
                    why = WHY_REPO_NOT.into();
                } else if repo.tracked.contains(name) {
                    (class, why) = (Class::BackedUp, WHY_REPO.into());
                }
            }
        }
        if listed {
            (class, why) = (Class::BackedUp, WHY_LISTED.into());
        } else if class == Class::Uncovered && why.is_empty() {
            if let Some(kind) = bulk_of(rel).filter(|_| t.is_dir()) {
                (class, why) = (Class::Bulk, format!("{kind}: large data that is not backed up; only its size is looked at"));
            }
        }
        // a large-data folder is never opened, even when a listed path is inside it (that path gets its own line)
        if t.is_dir() && !listed && class != Class::Bulk && self.holds_things(rel) {
            self.open(&e.path(), rel);
            return;
        }
        let mut a = area(rel, class, None, why);
        if t.is_dir() {
            a.todo = Some(Todo::Folder);
        } else {
            a.bytes = Some(m.len());
            a.todo = Some(Todo::File);
        }
        self.push(a);
    }

    /// Measure one area and, when it is not covered, say why and whether it can be suggested.
    fn finish(&mut self, home: &Path, i: usize) {
        let Some(todo) = self.areas[i].todo.take() else { return };
        let rel = self.areas[i].rel.clone();
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        let size = match todo {
            Todo::File => Some(Size { bytes: self.areas[i].bytes.unwrap_or(0), complete: true, session_inside: session_name(&name), ..Size::default() }),
            Todo::Folder => self.walk.measure(&home.join(&rel), &rel),
        };
        let code = todo == Todo::Folder && !rel.starts_with('.') && fs::symlink_metadata(home.join(&rel).join(".git")).is_ok();
        let a = &mut self.areas[i];
        let Some(s) = size else {
            a.bytes = None;
            if a.class == Class::Uncovered {
                a.why = "Hestia cannot open this folder, so it cannot say what is in it".into();
            }
            return;
        };
        a.bytes = s.complete.then_some(s.bytes);
        if a.class == Class::Bulk && !s.complete {
            a.why.push_str("; too big to measure in one go");
        }
        if a.class == Class::BackedUp && s.private_inside {
            a.why.push_str("; private things inside are left out");
        }
        if a.class != Class::Uncovered || !a.why.is_empty() {
            return;
        }
        let fits = s.complete && s.bytes > 0 && s.bytes <= SUGGEST_BYTES && s.entries <= SUGGEST_ENTRIES && s.depth <= SUGGEST_DEPTH;
        let risky = s.session_inside || session_name(&name) || NEVER_SUGGEST.contains(&rel.to_lowercase().as_str());
        a.suggest = fits && !risky && !s.private_inside && !s.unreadable_inside && !s.mount_inside && a.path.is_some() && settings_place(&rel) && !deny::capture_refused(&rel);
        a.why = if code {
            "A code project: Hestia does not back it up, so keep it pushed to its own repository".into()
        } else if a.suggest {
            "Settings that are not backed up yet, small enough to add".into()
        } else if s.private_inside {
            "Not backed up; some things inside look private and would be left out".into()
        } else if s.complete && s.bytes == 0 {
            "Not backed up; there is nothing in it".into()
        } else if risky {
            "Not backed up; it looks like it holds an app's sign-ins or databases, so it is not suggested".into()
        } else if !s.complete || s.bytes > SUGGEST_BYTES {
            "Not backed up, and too big to add to the capture list".into()
        } else {
            "Not backed up yet".into()
        };
    }
}

/// `rel` under `home` exists, reached through no link (the last part may be one).
fn exists_without_links(home: &Path, rel: &str) -> Option<fs::Metadata> {
    let mut p = home.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(c) = parts.next() {
        if c.is_empty() || c == "." || c == ".." {
            return None;
        }
        p.push(c);
        let m = fs::symlink_metadata(&p).ok()?;
        if parts.peek().is_none() {
            return Some(m);
        }
        if !m.is_dir() {
            return None;
        }
    }
    None
}

fn names(dir: &Path) -> Option<Vec<String>> {
    Some(fs::read_dir(dir).ok()?.flatten().take(COUNT_CAP).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}

/// How much software is installed, counted from names only. None: that kind cannot be counted here.
pub(crate) fn installed(c: &Computer) -> Installed {
    let count = |v: Vec<String>| v.len() as u64;
    let flatpaks: Vec<Vec<String>> = c.flatpak_dirs.iter().filter_map(|d| names(d)).collect();
    let apps: Vec<Vec<String>> = c.at.app_dirs.iter().filter_map(|d| names(d)).collect();
    let rustup = |n: &str| ["cargo", "clippy-driver", "rls", "rustc", "rustdoc", "rustfmt", "rustup"].contains(&n) || n.starts_with("cargo-") || n.starts_with("rust-");
    Installed {
        packages: names(&c.dpkg_info).map(|v| count(v.into_iter().filter(|n| n.ends_with(".list")).collect())),
        snaps: names(&c.snap_dir).map(|v| count(v.into_iter().filter(|n| n != "bin" && n != "README").collect())),
        flatpaks: (!flatpaks.is_empty()).then(|| flatpaks.concat().into_iter().collect::<BTreeSet<_>>().len() as u64),
        apps: (!apps.is_empty()).then(|| apps.concat().into_iter().filter(|n| n.ends_with(".desktop")).collect::<BTreeSet<_>>().len() as u64),
        cargo_programs: names(&c.at.home.join(".cargo/bin")).map(|v| count(v.into_iter().filter(|n| !rustup(n)).collect())),
    }
}

/// Look over the whole home folder. `share` is the data folder that holds `hestia/` (the left-out lists).
pub fn survey(c: &Computer, share: &Path, budget: Budget) -> Result<Report> {
    let dev = fs::metadata(&c.at.home).context("cannot look at the home folder")?.dev();
    survey_on(c, share, budget, dev)
}

/// `survey`, staying on the filesystem `dev`.
fn survey_on(c: &Computer, share: &Path, budget: Budget, dev: u64) -> Result<Report> {
    let home = fs::canonicalize(&c.at.home).context("cannot find the home folder")?;
    fs::read_dir(&home).context("cannot open the home folder")?;
    let w = Where { home: home.clone(), os: c.at.os.clone(), app_dirs: c.at.app_dirs.clone(), bin_dirs: c.at.bin_dirs.clone() };
    // a listed path the deny-list refuses is never captured, so it covers nothing
    let list: Vec<String> = coverage::capture_list(&w).into_iter().filter(|p| !deny::capture_refused(p)).collect();
    let deadline = Instant::now() + budget.time;
    let walk = Walk { deadline, left: budget.entries, seen: 0, per_area: budget.per_area, dev, partial: false, mine: own_private(&w) };
    let mut s = Sorter { walk, list: &list, repo: home_repo(&w), areas: Vec::new() };
    s.open(&home, "");

    // measure: what could be suggested first (small, and what a person can act on), large data last
    let mut order: Vec<usize> = (0..s.areas.len()).filter(|i| s.areas[*i].todo.is_some()).collect();
    order.sort_by_key(|&i| (s.areas[i].class == Class::Bulk, !settings_place(&s.areas[i].rel)));
    for i in order {
        s.finish(&home, i);
    }

    // listed paths that no area covers (inside large data)
    for rel in &list {
        if s.areas.iter().any(|a| a.class == Class::BackedUp && coverage::covered_by(std::slice::from_ref(&a.rel), rel)) || s.walk.private(rel) {
            continue;
        }
        if let Some(m) = exists_without_links(&home, rel) {
            s.push(area(rel, Class::BackedUp, m.is_file().then_some(m.len()), WHY_LISTED));
        }
    }

    // what the last capture left out, by the one reader of those lists
    for item in crate::leftout::items(&share.join("hestia")) {
        let Some(path) = item.path else { continue };
        // nothing more is said about what is inside a place already shown as private
        if s.areas.iter().any(|a| a.class == Class::Private && coverage::covered_by(std::slice::from_ref(&a.rel), &path)) {
            continue;
        }
        let private = item.why == "private_by_rule" || s.walk.private(&path);
        let class = if private { Class::Private } else { Class::LeftOut };
        match s.areas.iter_mut().find(|a| a.rel == path) {
            Some(a) => {
                (a.class, a.why, a.suggest) = (class, item.detail, false);
            }
            None => s.push(area(&path, class, None, item.detail)),
        }
    }

    let mut areas = s.areas;
    let rank = |c: Class| CLASSES.iter().position(|x| x.0 == c).unwrap_or(CLASSES.len());
    areas.sort_by(|a, b| {
        rank(a.class).cmp(&rank(b.class)).then(b.suggest.cmp(&a.suggest)).then(b.bytes.cmp(&a.bytes)).then_with(|| a.rel.cmp(&b.rel))
    });
    Ok(Report { areas, installed: installed(c), partial: s.walk.partial, entries: s.walk.seen })
}

impl Report {
    /// `{"event":"summary",...}`: everything, whatever `--limit` showed.
    pub fn summary(&self) -> Value {
        let totals: serde_json::Map<String, Value> = CLASSES
            .iter()
            .map(|(c, name)| {
                let of = || self.areas.iter().filter(|a| a.class == *c);
                let bytes: u64 = of().filter_map(|a| a.bytes).fold(0, u64::saturating_add);
                (name.to_string(), json!({"areas": of().count(), "bytes": bytes, "unmeasured": of().filter(|a| a.bytes.is_none()).count()}))
            })
            .collect();
        json!({"event": "summary", "partial": self.partial, "totals": totals, "suggested": self.areas.iter().filter(|a| a.suggest).count(),
               "installed": self.installed, "entries": self.entries})
    }
}

/// JSON lines: at most `limit` areas (clamped to 1..=5000, and to 1 MB), then the summary of everything.
pub fn render(r: &Report, limit: usize) -> String {
    let mut out = String::new();
    for a in r.areas.iter().take(limit.clamp(1, MAX_LIMIT)) {
        let Ok(line) = serde_json::to_string(a) else { continue };
        if out.len() + line.len() + 1 > OUTPUT_CAP {
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(&r.summary().to_string());
    out.push('\n');
    out
}

/// Keep the result for the app: `<share>/hestia/survey.json`, readable only by the person, written whole. Never inside
/// the home repository (a data folder that is there gets no cache).
fn cache(share: &Path, repo: &Path, r: &Report) -> Result<()> {
    let dir = share.join("hestia");
    let real = |p: &Path| p.ancestors().find_map(|a| Some(fs::canonicalize(a).ok()?.join(p.strip_prefix(a).ok()?)));
    if let (Some(d), Ok(repo)) = (real(&dir), fs::canonicalize(repo)) {
        anyhow::ensure!(!d.starts_with(&repo), "the data folder is inside the home repository, so the result is not kept");
    }
    fs::create_dir_all(&dir)?;
    let mut summary = r.summary();
    if let Some(o) = summary.as_object_mut() {
        o.remove("event");
    }
    let body = json!({"at": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true), "areas": r.areas, "summary": summary}).to_string() + "\n";
    let tmp = dir.join(format!("survey.json.tmp.{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let written = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).and_then(|mut f| f.write_all(body.as_bytes()));
    let done = written.and_then(|()| fs::rename(&tmp, dir.join("survey.json")));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(done?)
}

pub fn cmd(home: Option<PathBuf>, share: Option<PathBuf>, limit: usize, seconds: u64) -> Result<()> {
    // with --home the cache stays inside that home: looking at another folder never overwrites your own result
    let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share"))).or_else(crate::share_dir).context("no data folder (is HOME set?)")?;
    let home = match home {
        Some(h) => fs::canonicalize(h).context("cannot find the home folder")?,
        None => crate::home()?,
    };
    let c = Computer::this_computer(home);
    let budget = Budget { time: Duration::from_secs(seconds.min(3600)), ..Budget::default() };
    let r = survey(&c, &share, budget)?;
    print!("{}", render(&r, limit));
    if let Err(e) = cache(&share, &coverage::repo_of(&c.at), &r) {
        eprintln!("survey: the result was not kept: {e}");
    }
    Ok(())
}

#[cfg(test)]
#[path = "survey_tests.rs"]
mod tests;
