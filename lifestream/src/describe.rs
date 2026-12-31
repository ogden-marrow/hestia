//! `lifestream describe`: a readable, layered description of this computer, from `/` down, as markdown pages in
//! `machines/<computer name>/` of the private home repository, so it can be browsed on GitHub.
//!
//! Rules enforced here:
//!  * Only names, sizes, dates and README titles. No other file of yours is opened (the home repository and Hestia's own
//!    lists are asked what they hold). Folders are summarised; files are never listed one by one.
//!  * A private place (`deny.rs`, and your own `sensitive = true` rules) is never opened.
//!  * No link is followed and no other filesystem entered. Time, entries and output are capped.
//!  * Every line goes past the secret scanner; one that trips it is left out.
//!  * The same computer gives the same pages: no time of writing, sizes are rounded.
//!  * It writes only into the person's home repository, and there only pages that carry its own mark.

use crate::coverage::{self, Where};
use crate::files::{self, From, Item, Kind};
use crate::machine::{self, Machine};
use crate::{deny, leftout, push, secrets, survey};
use anyhow::{bail, Context, Result};
use chrono::DateTime;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// The first line of every page Hestia writes; only a file that starts with it is ever replaced or removed.
const MARK: &str = "<!-- written by Hestia (lifestream describe); changes made here are replaced -->";
pub const DEFAULT_SECONDS: u64 = 300;
const MAX_ENTRIES: u64 = 10_000_000;
const MAX_DEPTH: usize = 64;
/// Folders this many levels below the home folder are told apart (the home repository gets one more).
const HOME_DEPTH: usize = 3;
/// Rows in one table, sections in one page, pages in all, and bytes in one page.
const ROWS: usize = 100;
const SECTIONS: usize = 30;
const PAGES: usize = 200;
const PAGE_CAP: usize = 200_000;
const README_CAP: u64 = 4096;

const KINDS: [(&str, &[&str]); 8] = [
    ("pictures", &["jpg", "jpeg", "png", "heic", "gif", "webp", "raw", "dng", "cr2", "cr3", "nef", "arw", "tif", "tiff", "svg", "xcf", "psd"]),
    ("videos", &["mp4", "mkv", "mov", "avi", "webm"]),
    ("music and sound", &["mp3", "flac", "wav", "ogg", "m4a", "opus"]),
    ("documents", &["pdf", "doc", "docx", "odt", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "txt", "md", "rtf", "epub"]),
    ("code", &["rs", "py", "js", "ts", "c", "h", "cpp", "hpp", "java", "go", "sh", "rb", "php", "html", "css"]),
    ("designs", &["kicad_pcb", "kicad_sch", "kicad_pro", "scad", "stl", "step", "stp", "3mf", "f3d", "blend", "fcstd", "gcode"]),
    ("archives", &["zip", "tar", "gz", "xz", "zst", "7z", "rar"]),
    ("data", &["json", "csv", "yaml", "yml", "toml", "xml", "db", "sqlite", "parquet"]),
];

const ROOT_WHAT: &[(&str, &str)] = &[
    ("bin", "basic programs"), ("boot", "what the computer starts from"), ("cdrom", "where a disc appears"), ("dev", "devices, not files"),
    ("etc", "settings of the whole computer"), ("home", "people's home folders"), ("lib", "system libraries"), ("lib32", "system libraries (32-bit)"),
    ("lib64", "system libraries (64-bit)"), ("libx32", "system libraries"), ("lost+found", "pieces recovered after a crash"),
    ("media", "where plugged-in drives appear"), ("mnt", "where drives are attached by hand"), ("opt", "programs installed by hand or by their maker"),
    ("proc", "the running system, not files"), ("root", "the administrator's home folder"), ("run", "notes of the running system, not files"),
    ("sbin", "system programs"), ("snap", "snap apps"), ("srv", "files a server on this computer offers"), ("sys", "the hardware as the system sees it, not files"),
    ("tmp", "temporary files"), ("usr", "installed programs and their files"), ("var", "logs, caches and the data of services"),
    ("swapfile", "room for when memory is full"), ("swap.img", "room for when memory is full"),
];
/// Never looked into: what is there changes by the minute.
const PASSING: &[&str] = &["proc", "sys", "dev", "run", "tmp", "var/tmp"];
/// With `files::REBUILT`: where caches and downloaded packages are kept.
const PACKAGES: &[&str] = &[".cargo", ".rustup", ".npm", ".nvm", ".pyenv", ".yarn", ".pnpm-store", ".bun", ".gradle", ".m2", ".nuget", ".vscode", "site-packages", "cache", "caches"];
/// Steam's own parts, not games.
const STEAM_TOOLS: &[&str] = &["Proton", "SteamLinuxRuntime", "Steamworks", "Steam.dll", "Steam Controller"];

/// Where this computer's things are (tests point all of it at temporary folders).
pub struct Computer {
    pub parts: survey::Computer,
    /// the top of the drive, `/`
    pub root: PathBuf,
    /// the data folder that holds `hestia/`
    pub share: PathBuf,
    pub machine: Machine,
}

impl Computer {
    pub fn this_computer(home: PathBuf, share: PathBuf) -> Computer {
        // HESTIA_ROOT_DIR: tests describe a stand-in drive, never the real one
        let root = std::env::var_os("HESTIA_ROOT_DIR").map(PathBuf::from).unwrap_or_else(|| "/".into());
        let machine = machine::probe("");
        Computer { parts: survey::Computer::this_computer(home), root, share, machine }
    }
}

pub struct Description {
    /// the folder under `machines/`
    pub name: String,
    /// (path below that folder, contents)
    pub pages: Vec<(String, String)>,
    /// the look ran out of time or entries
    pub partial: bool,
    /// lines the secret scanner took out
    pub dropped: usize,
}

// ---- measuring ---------------------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct Node {
    /// everything, and how much of it is git's own history
    bytes: u64,
    git_bytes: u64,
    /// files, not counting git's own
    files: u64,
    /// files (and their bytes) that the home repository has sent as they are
    kept: u64,
    kept_bytes: u64,
    changed: i64,
    kinds: [u64; KINDS.len()],
    /// something inside can only be read by an administrator
    denied: bool,
    /// it cannot be opened at all
    closed: bool,
}

impl Node {
    /// bytes of your files here that the home repository has not sent
    fn unkept(&self) -> u64 {
        self.bytes.saturating_sub(self.git_bytes + self.kept_bytes)
    }

    fn add(&mut self, o: &Node) {
        self.bytes += o.bytes;
        self.git_bytes += o.git_bytes;
        self.files += o.files;
        self.kept += o.kept;
        self.kept_bytes += o.kept_bytes;
        self.changed = self.changed.max(o.changed);
        for (a, b) in self.kinds.iter_mut().zip(o.kinds) {
            *a += b;
        }
        self.denied |= o.denied || o.closed;
    }
}

struct Walk {
    home: PathBuf,
    root: PathBuf,
    /// the home repository, when it is one
    repo: Option<PathBuf>,
    /// Hestia's own `machines/` there: not counted, or writing the description would change what it says
    own: Option<PathBuf>,
    /// files (and submodules) of it that GitHub also has
    tracked: HashSet<PathBuf>,
    /// the person's own private places, relative to home
    mine: Vec<String>,
    deadline: Instant,
    left: u64,
    partial: bool,
    nodes: BTreeMap<PathBuf, Node>,
    /// folders only an administrator can open
    admin: BTreeSet<PathBuf>,
    /// folders not opened because of their name (home-relative), and how many such files
    private_folders: BTreeSet<String>,
    private_files: u64,
    /// (Steam game folder name, the library's folder) to bytes
    games: BTreeMap<(String, PathBuf), u64>,
    /// files with more than one name already counted (device, inode)
    linked: HashSet<(u64, u64)>,
}

impl Walk {
    /// The path relative to the home folder it is in (this person's, another's, or the administrator's).
    fn private(&self, path: &Path) -> bool {
        if let Ok(rel) = path.strip_prefix(&self.home) {
            let rel = rel.to_string_lossy();
            return deny::private_place(&rel) || coverage::covered_by(&self.mine, &rel);
        }
        let Ok(rel) = path.strip_prefix(&self.root) else { return false };
        let mut parts = rel.components();
        let skip = match parts.next().and_then(|c| c.as_os_str().to_str()) {
            Some("home") if parts.next().is_some() => 2,
            Some("root") => 1,
            _ => return false,
        };
        let rest: PathBuf = rel.components().skip(skip).collect();
        !rest.as_os_str().is_empty() && deny::private_place(&rest.to_string_lossy())
    }

    fn wanted(&self, path: &Path) -> bool {
        let depth = |base: &Path| path.strip_prefix(base).ok().map(|r| r.components().count());
        let deeper = self.repo.as_ref().is_some_and(|r| path.starts_with(r));
        depth(&self.home).is_some_and(|d| d <= HOME_DEPTH + usize::from(deeper)) || depth(&self.root).is_some_and(|d| d <= 2)
    }

    fn spend(&mut self) -> bool {
        if self.left == 0 || Instant::now() >= self.deadline {
            self.partial = true;
            return false;
        }
        self.left -= 1;
        true
    }

    /// `built`: made by building, so the dates say nothing. `git`: git's own files. `kept`: inside a committed submodule.
    fn dir(&mut self, dir: &Path, dev: u64, depth: usize, built: bool, git: bool, kept: bool) -> Node {
        let mut node = Node::default();
        let read = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(e) => {
                node.closed = true;
                let near = dir.strip_prefix(&self.root).is_ok_and(|r| r.components().count() <= 3) || dir.starts_with(&self.home);
                if e.kind() == ErrorKind::PermissionDenied && near {
                    self.admin.insert(dir.to_path_buf());
                }
                return node;
            }
        };
        for entry in read {
            if !self.spend() {
                break;
            }
            let Ok(entry) = entry else {
                node.denied = true;
                continue;
            };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let repo_git = name == ".git" && self.repo.as_deref() == Some(dir);
            if repo_git || self.own.as_ref() == Some(&path) {
                continue;
            }
            if self.private(&path) {
                if let Ok(rel) = path.strip_prefix(&self.home) {
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        self.private_folders.insert(rel.to_string_lossy().into_owned());
                    } else {
                        self.private_files += 1;
                    }
                }
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                node.denied = true;
                continue;
            };
            if meta.file_type().is_symlink() || meta.dev() != dev {
                continue;
            }
            if meta.is_file() {
                if meta.nlink() > 1 && !self.linked.insert((meta.dev(), meta.ino())) {
                    continue;
                }
                node.bytes += meta.len();
                if git {
                    node.git_bytes += meta.len();
                    continue;
                }
                node.files += 1;
                if !built {
                    let changed = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                    node.changed = node.changed.max(changed);
                    let ext = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
                    if let Some(k) = KINDS.iter().position(|(_, list)| list.contains(&ext.as_str())) {
                        node.kinds[k] += 1;
                    }
                }
                if kept || self.tracked.contains(&path) {
                    node.kept += 1;
                    node.kept_bytes += meta.len();
                }
            } else if meta.is_dir() {
                let passing = path.strip_prefix(&self.root).ok().and_then(Path::to_str).is_some_and(|r| PASSING.contains(&r));
                if passing {
                    continue;
                }
                if depth >= MAX_DEPTH {
                    self.partial = true;
                    continue;
                }
                let child = match self.nodes.get(&path) {
                    // the home folder was measured first
                    Some(done) if path == self.home => done.clone(),
                    _ => {
                        let built = built || files::REBUILT.contains(&name.as_str()) || files::build_output(&path);
                        let kept = kept || self.tracked.contains(&path);
                        let child = self.dir(&path, dev, depth + 1, built, git || name == ".git", kept);
                        if self.wanted(&path) {
                            self.nodes.insert(path.clone(), child.clone());
                        }
                        child
                    }
                };
                if dir.ends_with("steamapps/common") {
                    self.games.insert((name, dir.parent().and_then(Path::parent).unwrap_or(dir).to_path_buf()), child.bytes);
                }
                node.add(&child);
            }
        }
        node
    }
}

// ---- words and numbers -------------------------------------------------------------------------------------------

/// `n` to `figures` significant figures.
fn rounded(n: u64, figures: u32) -> u64 {
    let digits = n.checked_ilog10().map_or(1, |d| d + 1);
    if digits <= figures {
        return n;
    }
    let step = 10u64.pow(digits - figures);
    (n.saturating_add(step / 2) / step).saturating_mul(step)
}

fn size_to(bytes: u64, figures: i32) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes == 0 {
        return "nothing".into();
    }
    let b = bytes as f64;
    if b < MB {
        return "under 1 MB".into();
    }
    let (v, unit) = if b < 1024.0 * MB { (b / MB, "MB") } else if b < MB * MB { (b / (1024.0 * MB), "GB") } else { (b / (MB * MB), "TB") };
    let step = 10f64.powi(v.log10().floor() as i32 + 1 - figures);
    let r = (v / step).round() * step;
    if r < 10.0 && figures > 1 { format!("{r:.1} {unit}") } else { format!("{r:.0} {unit}") }
}

fn size(bytes: u64) -> String {
    size_to(bytes, 2)
}

fn number(n: u64) -> String {
    let s = rounded(n, 2).to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn plural(n: u64, one: &str) -> String {
    format!("{} {one}{}", number(n), if n == 1 { "" } else { "s" })
}

fn date(secs: i64, format: &str) -> String {
    match DateTime::from_timestamp(secs, 0) {
        Some(d) if secs > 0 => d.format(format).to_string(),
        _ => "-".into(),
    }
}

/// A name as plain markdown text: nothing in it is read as formatting.
fn text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' | '~') {
            out.push('\\');
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

/// A path in code style; one that cannot be shown safely is not.
fn code(rel: &str) -> String {
    match leftout::shown(rel) {
        Some(p) => format!("`{}`", p.replace('`', "'").replace('|', "\\|")),
        None => "(a name that cannot be shown)".into(),
    }
}

/// Is this a folder whose contents may be named? Not an AI chat export: its names are what was talked about.
fn listable(rel: &str) -> bool {
    leftout::shown(rel).is_some() && !push::transcript_path(rel) && secrets::scan(rel.as_bytes()).is_empty()
}

/// The top kinds of file, from their endings.
fn mostly(n: &Node) -> String {
    let mut k: Vec<(u64, &str)> = n.kinds.iter().zip(KINDS).filter(|(c, _)| **c > 0).map(|(c, (name, _))| (rounded(*c, 2), name)).collect();
    k.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    k.iter().take(3).map(|(c, name)| format!("{name} ({})", number(*c))).collect::<Vec<_>>().join(", ")
}

fn table(out: &mut String, head: &[&str], rows: &[Vec<String>]) {
    if rows.is_empty() {
        return;
    }
    out.push_str(&format!("| {} |\n|{}\n", head.join(" | "), " --- |".repeat(head.len())));
    for r in rows.iter().take(ROWS) {
        out.push_str(&format!("| {} |\n", r.join(" | ")));
    }
    if rows.len() > ROWS {
        out.push_str(&format!("\nAnd {} more, smaller ones.\n", number((rows.len() - ROWS) as u64)));
    }
}

/// The title of the folder's README: its first heading, and nothing else of the file.
fn readme_title(dir: &Path, rel: &str) -> Option<String> {
    let mut names: Vec<String> = fs::read_dir(dir).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| matches!(n.to_ascii_lowercase().as_str(), "readme" | "readme.md" | "readme.markdown" | "readme.txt" | "readme.rst"))
        .collect();
    names.sort();
    let name = names.first()?;
    let path = dir.join(name);
    if deny::private_place(&format!("{rel}/{name}")) || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut head = Vec::new();
    fs::File::open(&path).ok()?.take(README_CAP).read_to_end(&mut head).ok()?;
    title_of(&String::from_utf8_lossy(&head))
}

fn title_of(head: &str) -> Option<String> {
    let mut lines = head.trim_start_matches('\u{feff}').lines().take(40).map(str::trim).peekable();
    // front matter is data about the page, not its heading
    if lines.peek() == Some(&"---") {
        lines.next();
        lines.find(|l| *l == "---");
    }
    let rule = |l: &str, c: char| l.len() >= 3 && l.chars().all(|x| x == c);
    let (mut fenced, mut comment, mut first, mut texts) = (false, false, "", 0);
    for line in lines {
        if line.starts_with("```") || line.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if comment || line.starts_with("<!--") {
            comment = !line.contains("-->");
            continue;
        }
        if fenced || line.is_empty() {
            continue;
        }
        let found = if let Some(t) = line.strip_prefix("# ") {
            clean_title(t)
        } else if rule(line, '=') || rule(line, '-') {
            // an underline makes a title only of the very first words: further down it is an ordinary rule
            if texts == 1 { clean_title(first) } else { None }
        } else if line.to_ascii_lowercase().starts_with("<h1") {
            clean_title(line)
        } else {
            if texts == 0 {
                first = line;
            }
            texts += usize::from(clean_title(line).is_some());
            None
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

/// A heading as words: no pictures, addresses or HTML.
fn clean_title(t: &str) -> Option<String> {
    static RULES: std::sync::OnceLock<[regex::Regex; 4]> = std::sync::OnceLock::new();
    let [images, links, tags, urls] = RULES.get_or_init(|| {
        [r"!\[[^\]]*\](\([^)]*\)|\[[^\]]*\])?", r"\[([^\]]*)\](\([^)]*\)|\[[^\]]*\])", r"<[^>]*>", r"[a-zA-Z][a-zA-Z0-9+.\-]*://\S+"].map(|p| regex::Regex::new(p).expect("title rule compiles"))
    });
    let t = images.replace_all(t, "");
    let t = links.replace_all(&t, "$1");
    let t = tags.replace_all(&t, "");
    let t = urls.replace_all(&t, "");
    let t: String = t.chars().filter(|c| !matches!(c, '`' | '*' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t = t.trim_end_matches('#').trim();
    t.chars().any(char::is_alphanumeric).then(|| t.chars().take(100).collect())
}

// ---- what is known -----------------------------------------------------------------------------------------------

struct Known {
    home: PathBuf,
    root: PathBuf,
    repo: PathBuf,
    /// the home repository relative to the home folder, when it is inside it
    repo_rel: Option<String>,
    items: Vec<Item>,
    saved: BTreeMap<String, push::Saved>,
    list: Vec<String>,
    mine: Vec<String>,
    walk: Walk,
}

fn under(path: &str, base: &str) -> bool {
    path == base || path.strip_prefix(base).is_some_and(|r| r.starts_with('/'))
}

/// A folder that is kept or lost as one thing.
fn folder(i: &Item) -> bool {
    matches!(i.from, From::Repo | From::Folder | From::Unpacked | From::Store)
}

impl Known {
    fn node(&self, rel: &str) -> Option<&Node> {
        self.walk.nodes.get(&self.home.join(rel))
    }

    /// The folders directly in `dir`, biggest first.
    fn children(&self, dir: &Path) -> Vec<(String, &Node)> {
        let mut out: Vec<(String, &Node)> = self
            .walk
            .nodes
            .range(dir.to_path_buf()..)
            .take_while(|(p, _)| p.starts_with(dir))
            .filter(|(p, _)| p.parent() == Some(dir))
            .filter_map(|(p, n)| Some((p.file_name()?.to_string_lossy().into_owned(), n)))
            .collect();
        out.sort_by(|a, b| rounded(b.1.bytes, 2).cmp(&rounded(a.1.bytes, 2)).then(a.0.cmp(&b.0)));
        out
    }

    fn saved_copy(&self, rel: &str) -> Option<&push::Saved> {
        self.saved.get(rel).filter(|s| !s.restore.is_empty())
    }

    /// Is this item inside the home repository (where git, not the plan, says what is kept)?
    fn in_repo(&self, rel: &str) -> bool {
        self.repo_rel.as_deref().is_some_and(|r| under(rel, r))
    }

    fn item_status(&self, i: &Item) -> String {
        if let Some(s) = self.saved_copy(&i.path) {
            let on = date(s.date, "%Y-%m-%d");
            return if i.changed > s.date { format!("a private copy from {on}; **changed since**") } else { format!("yes, a private copy from {on}") };
        }
        match i.kind {
            Kind::Saved => "yes, on its remote".into(),
            Kind::Download => "can be downloaded again".into(),
            _ => "**no, only on this computer**".into(),
        }
    }

    /// "Is it safe elsewhere?" for a folder of the home folder.
    fn safety(&self, rel: &str) -> String {
        let holder = self.items.iter().filter(|i| folder(i) && under(rel, &i.path) && self.repo_rel.as_deref() != Some(i.path.as_str())).max_by_key(|i| i.path.len());
        if let Some(i) = holder {
            return self.item_status(i);
        }
        let node = self.node(rel);
        if self.in_repo(rel) {
            return match node {
                Some(n) if n.files == 0 => "empty".into(),
                Some(n) if n.kept == n.files => "yes, in your home repository on GitHub".into(),
                Some(n) if n.kept == 0 => "**no, only on this computer**".into(),
                Some(n) => format!("partly: {} of it is **not** in your home repository", size(n.unkept())),
                None => "-".into(),
            };
        }
        if coverage::covered_by(&self.list, rel) {
            return "yes, a copy is in your home repository".into();
        }
        let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
        if name == "cache" || files::REBUILT.contains(&name.as_str()) {
            return "made again by itself".into();
        }
        let again: u64 = self.items.iter().filter(|i| matches!(i.from, From::File(_)) && under(&i.path, rel)).map(|i| i.bytes).sum();
        if again > 0 && node.is_some_and(|n| again >= n.bytes) {
            return "can be downloaded again".into();
        }
        let inside: Vec<&Item> = self.items.iter().filter(|i| folder(i) && under(&i.path, rel)).collect();
        if inside.is_empty() {
            return match node {
                Some(n) if n.files == 0 && !n.denied && !n.closed => "empty".into(),
                _ => "**no, only on this computer**".into(),
            };
        }
        let lost = inside.iter().filter(|i| i.kind == Kind::Project && self.saved_copy(&i.path).is_none()).count() as u64;
        let others = self.items.iter().any(|i| i.kind == Kind::Personal && under(&i.path, rel));
        let mut s = format!("holds {}", plural(inside.len() as u64, "project or download folder"));
        if lost > 0 {
            s += &format!(", {} only on this computer", number(lost));
        }
        if others {
            s += "; its other files are only on this computer";
        }
        s
    }
}

// ---- the pages ---------------------------------------------------------------------------------------------------

fn page(title: &str, up: Option<&str>) -> String {
    let mut s = format!("{MARK}\n# {title}\n\n");
    if let Some(up) = up {
        s.push_str(&format!("[Back to the overview]({up})\n\n"));
    }
    s
}

fn hardware(c: &Computer) -> String {
    let m = &c.machine;
    let mut s = page("Hardware and system", Some("README.md"));
    let mut rows = vec![
        ("Computer", m.hardware.clone()),
        ("Processor", m.cpu.clone()),
        ("Memory", if m.memory_gb > 0 { format!("{} GB", m.memory_gb) } else { String::new() }),
        ("Graphics", m.gpu.clone()),
        ("System", format!("{} {}", m.distro, m.version).trim().to_string()),
        ("Kernel", m.kernel.clone()),
        ("Architecture", m.arch.clone()),
    ];
    // the disks, as the system names them; a plugged-in one is not part of the computer
    let block = c.root.join("sys/block");
    let read = |p: PathBuf| fs::read_to_string(p).unwrap_or_default().trim().to_string();
    let mut disks: Vec<String> = fs::read_dir(&block).into_iter().flatten().flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            let d = block.join(&n);
            if ["loop", "ram", "zram", "dm-", "md", "sr", "fd"].iter().any(|p| n.starts_with(p)) || read(d.join("removable")) == "1" {
                return None;
            }
            let bytes = read(d.join("size")).parse::<u64>().ok()?.saturating_mul(512);
            (bytes > 0).then(|| format!("{} {}", read(d.join("device/model")), size(bytes)).trim().to_string())
        })
        .collect();
    disks.sort();
    rows.push(("Disks", disks.join(", ")));
    let df = Command::new("df").args(["-B1", "--output=size"]).arg(&c.root).output().ok();
    let total = df.and_then(|o| String::from_utf8_lossy(&o.stdout).lines().nth(1)?.trim().parse::<u64>().ok());
    rows.push(("Size of the main filesystem", total.map_or(String::new(), size)));
    let rows: Vec<Vec<String>> = rows.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| vec![k.to_string(), text(&v)]).collect();
    table(&mut s, &["", ""], &rows);
    s
}

fn drive(k: &Known) -> String {
    let mut s = page("The drive, from /", Some("README.md"));
    s.push_str("What is on the main filesystem, folder by folder. Other drives, network folders and private places are not counted.\n\n");
    let dev = fs::metadata(&k.root).map(|m| m.dev()).unwrap_or(0);
    let mut entries: Vec<PathBuf> = fs::read_dir(&k.root).into_iter().flatten().flatten().map(|e| e.path()).collect();
    entries.sort();
    let mut rows = Vec::new();
    for path in &entries {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let Ok(meta) = fs::symlink_metadata(path) else { continue };
        let what = ROOT_WHAT.iter().find(|(n, _)| *n == name).map_or("not a standard system folder", |(_, w)| *w);
        let (bytes, files) = if meta.is_symlink() {
            let to = fs::read_link(path).map(|t| t.to_string_lossy().into_owned()).unwrap_or_default();
            (format!("a link to {}", code(to.trim_start_matches('/'))), "-".into())
        } else if PASSING.contains(&name.as_str()) {
            ("not measured".into(), "-".into())
        } else if meta.dev() != dev {
            ("on another filesystem".into(), "-".into())
        } else if meta.is_file() {
            (size(meta.len()), "a file".into())
        } else {
            measured(k.walk.nodes.get(path), &name)
        };
        rows.push(vec![code(&name), what.to_string(), bytes, files]);
    }
    table(&mut s, &["Folder", "What it is", "Size", "Files"], &rows);
    for top in ["usr", "var", "opt", "srv", "home"] {
        let dir = k.root.join(top);
        // by name: what changes all day must not reorder the page
        let mut inner = k.children(&dir);
        inner.sort_by(|a, b| a.0.cmp(&b.0));
        let rows: Vec<Vec<String>> = inner
            .iter()
            .filter(|(n, _)| listable(n))
            .map(|(n, node)| {
                let (bytes, files) = measured(Some(node), top);
                vec![code(&format!("{top}/{n}")), bytes, files]
            })
            .collect();
        if !rows.is_empty() {
            s.push_str(&format!("\n## Inside /{top}\n\n"));
            table(&mut s, &["Folder", "Size", "Files"], &rows);
        }
    }
    s
}

/// Size and file count of a system folder; the ones that change all day are rounded more.
fn measured(node: Option<&Node>, top: &str) -> (String, String) {
    match node {
        None => ("not measured".into(), "-".into()),
        Some(n) if n.closed => ("only an administrator can look".into(), "-".into()),
        Some(n) => {
            let figures = if top == "var" { 1 } else { 2 };
            let mut bytes = size_to(n.bytes, figures);
            if n.denied {
                bytes += " (and what only an administrator can read)";
            }
            (bytes, number(rounded(n.files, figures as u32)))
        }
    }
}

fn lines_of(path: &Path) -> Option<u64> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut t = String::new();
    fs::File::open(path).ok()?.take(1 << 20).read_to_string(&mut t).ok()?;
    Some(t.lines().filter(|l| !l.trim().is_empty()).count() as u64)
}

fn software(c: &Computer, k: &Known) -> String {
    let mut s = page("Installed software", Some("README.md"));
    s.push_str("How much comes from each place. The lists themselves are kept by the backup, in `applications/`; they are linked here, not repeated.\n\n");
    let n = survey::installed(&c.parts);
    let profile = &c.machine.profile;
    let list = |file: &str| lines_of(&k.repo.join(profile).join(file));
    let link = |file: &str| match list(file) {
        Some(lines) => format!("[{file}](../../{profile}/{file}), {} listed", number(lines)),
        None => "-".into(),
    };
    let count = |v: Option<u64>| v.map_or("-".to_string(), number);
    let apt = if list("dnf-user.txt").is_some() { "dnf-user.txt" } else { "apt-manual.txt" };
    let sources = [
        ("System packages", count(n.packages), link(apt)),
        ("Snap", count(n.snaps), link("snap.txt")),
        ("Flatpak", count(n.flatpaks), link("flatpak.txt")),
        ("Programs built with cargo", count(n.cargo_programs), link("cargo-bins.txt")),
        ("Docker images", count(list("docker-images.txt")), link("docker-images.txt")),
        ("Applications with a menu entry", count(n.apps), "-".into()),
    ];
    let rows: Vec<Vec<String>> = sources.into_iter().filter(|(_, a, b)| a != "-" || b != "-").map(|(a, b, c)| vec![a.into(), b, c]).collect();
    table(&mut s, &["From", "Installed", "The list"], &rows);
    if fs::symlink_metadata(k.repo.join(profile).join("apt-sources")).is_ok_and(|m| m.is_dir()) {
        s.push_str(&format!("\nExtra package sources: [apt-sources](../../{profile}/apt-sources)\n"));
    }
    let names = |dir: PathBuf| -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        v.sort();
        v
    };
    s.push_str("\n## Installed by hand\n\n");
    let opt: Vec<String> = names(k.root.join("opt")).iter().filter(|n| listable(n)).take(ROWS).map(|n| code(&format!("opt/{n}"))).collect();
    s.push_str(&format!("- In `/opt`: {}\n", if opt.is_empty() { "nothing".to_string() } else { opt.join(", ") }));
    s.push_str(&format!("- In `/usr/local/bin`: {}\n", plural(names(k.root.join("usr/local/bin")).len() as u64, "program")));
    s.push_str(&format!("- In your `.local/bin`: {}\n", plural(names(k.home.join(".local/bin")).len() as u64, "program")));
    let apps = k.items.iter().filter(|i| i.from == From::File("application")).count() as u64;
    s.push_str(&format!("- AppImage files in your folders: {}\n", number(apps)));
    s
}

fn games(k: &Known) -> String {
    let mut s = page("Steam games", Some("README.md"));
    let (tools, mut games): (Vec<_>, Vec<_>) = k.walk.games.iter().filter(|((n, _), _)| listable(n)).partition(|((n, _), _)| steam_tool(n));
    games.sort_by(|a, b| rounded(*b.1, 2).cmp(&rounded(*a.1, 2)).then(a.0.cmp(b.0)));
    if games.is_empty() {
        s.push_str("No installed Steam games were found on this drive.\n");
    } else {
        let total: u64 = games.iter().map(|g| *g.1).sum();
        s.push_str(&format!("{}, {} in all. To get them back: sign in to Steam and install them again.\n\n", plural(games.len() as u64, "game"), size(total)));
        let rows: Vec<Vec<String>> = games
            .iter()
            .map(|((name, library), bytes)| {
                let at = library.strip_prefix(&k.home).map_or_else(|_| library.strip_prefix(&k.root).unwrap_or(library), |p| p);
                vec![text(name), size(**bytes), code(&at.to_string_lossy())]
            })
            .collect();
        table(&mut s, &["Game", "Size", "Where"], &rows);
    }
    if !tools.is_empty() {
        s.push_str(&format!("\nSteam's own tools: {} ({}).\n", number(tools.len() as u64), size(tools.iter().map(|t| *t.1).sum())));
    }
    s.push_str("\nSaved games are not listed: many are kept in Steam's own folders, some in Steam Cloud and some nowhere else.\n");
    s
}

fn steam_tool(name: &str) -> bool {
    STEAM_TOOLS.iter().any(|t| name.starts_with(t))
}

/// `name` as a file name nobody else has.
fn slug(name: &str, taken: &mut BTreeSet<String>) -> String {
    let base: String = machine::slug(name).chars().take(60).collect();
    let base = if base.is_empty() { "folder".to_string() } else { base };
    let mut s = base.clone();
    let mut i = 2;
    while !taken.insert(s.clone()) {
        s = format!("{base}-{i}");
        i += 1;
    }
    s
}

/// The subfolders of one folder as a table; `links` gives some of them their own page.
fn inside(k: &Known, rel: &str, links: &BTreeMap<String, String>) -> Vec<Vec<String>> {
    if !listable(rel) {
        return vec![];
    }
    k.children(&k.home.join(rel))
        .into_iter()
        .filter(|(n, _)| !n.starts_with('.') && listable(&format!("{rel}/{n}")))
        .map(|(n, node)| {
            let child = format!("{rel}/{n}");
            let name = match links.get(&child) {
                Some(file) => format!("[{}]({file}.md)", text(&n)),
                None => text(&n),
            };
            vec![name, size(node.bytes), number(node.files), date(node.changed, "%Y-%m"), mostly(node), k.safety(&child)]
        })
        .collect()
}

const HEAD: [&str; 6] = ["Folder", "Size", "Files", "Last change", "Mostly", "Safe elsewhere?"];

/// One page for a folder of the home folder: what is directly inside it, then one section for each of those that has folders.
fn folder_page(k: &Known, rel: &str, links: &BTreeMap<String, String>) -> String {
    let node = k.node(rel).cloned().unwrap_or_default();
    let mut s = page(&text(rel), Some("../README.md"));
    s.push_str("[The home folder](../home.md)\n\n");
    s.push_str(&format!("{} in {}. Last change: {}. Safe elsewhere: {}.\n", size(node.bytes), plural(node.files, "file"), date(node.changed, "%Y-%m"), k.safety(rel)));
    if !mostly(&node).is_empty() {
        s.push_str(&format!("Mostly: {}.\n", mostly(&node)));
    }
    let rows = inside(k, rel, links);
    if rows.is_empty() {
        s.push_str("\nNo folders inside to tell apart.\n");
        return s;
    }
    s.push_str("\n## Inside\n\n");
    table(&mut s, &HEAD, &rows);
    let mut sections = 0;
    for (name, _) in k.children(&k.home.join(rel)) {
        let child = format!("{rel}/{name}");
        if sections >= SECTIONS || name.starts_with('.') || links.contains_key(&child) || !listable(&child) {
            continue;
        }
        let rows = inside(k, &child, links);
        if !rows.is_empty() {
            sections += 1;
            s.push_str(&format!("\n## {}\n\n", text(&child)));
            table(&mut s, &HEAD, &rows);
        }
    }
    s
}

/// `home.md` and one page per visible folder of the home folder (the home repository's own folders get theirs too).
fn home_pages(k: &Known) -> Vec<(String, String)> {
    let top = k.children(&k.home);
    let visible: Vec<&(String, &Node)> = top.iter().filter(|(n, _)| !n.starts_with('.') && listable(n)).collect();
    let mut wanted: Vec<String> = visible.iter().map(|(n, _)| n.clone()).collect();
    if let Some(repo) = k.repo_rel.as_deref() {
        wanted.extend(k.children(&k.home.join(repo)).into_iter().filter(|(n, _)| !n.starts_with('.')).map(|(n, _)| format!("{repo}/{n}")).filter(|r| listable(r)));
    }
    wanted.sort();
    let mut taken = BTreeSet::new();
    let links: BTreeMap<String, String> = wanted.into_iter().filter(|r| !k.children(&k.home.join(r)).is_empty()).take(PAGES).map(|r| {
        let s = slug(&r, &mut taken);
        (r, s)
    }).collect();

    let mut s = page("The home folder", Some("README.md"));
    s.push_str("## Your folders\n\n");
    let rows: Vec<Vec<String>> = visible
        .iter()
        .map(|(n, node)| {
            let name = match links.get(n) {
                Some(file) => format!("[{}](home/{file}.md)", text(n)),
                None => text(n),
            };
            let what = if k.repo_rel.as_deref() == Some(n) { "your home repository".to_string() } else { mostly(node) };
            vec![name, size(node.bytes), number(node.files), date(node.changed, "%Y-%m"), what, k.safety(n)]
        })
        .collect();
    table(&mut s, &HEAD, &rows);

    let loose: Vec<&Item> = k.items.iter().filter(|i| i.from == From::Files && !i.path.contains('/') && k.home.join(&i.path).is_file()).collect();
    if !loose.is_empty() {
        s.push_str(&format!("\n## Loose files in the home folder\n\n{}, {}: **only on this computer**.\n", plural(loose.len() as u64, "file"), size(loose.iter().map(|i| i.bytes).sum())));
    }

    // settings and app data: the hidden folders, opened one level where they only hold other things
    let mut hidden: Vec<(String, &Node)> = Vec::new();
    let mut stack: Vec<(String, &Node)> = top.iter().filter(|(n, _)| n.starts_with('.') || n == "snap").cloned().collect();
    while let Some((rel, node)) = stack.pop() {
        if survey::CONTAINERS.contains(&rel.as_str()) {
            stack.extend(k.children(&k.home.join(&rel)).into_iter().map(|(n, c)| (format!("{rel}/{n}"), c)));
        } else {
            hidden.push((rel, node));
        }
    }
    hidden.sort_by(|a, b| rounded(b.1.bytes, 1).cmp(&rounded(a.1.bytes, 1)).then(a.0.cmp(&b.0)));
    let (big, small): (Vec<_>, Vec<_>) = hidden.into_iter().filter(|(r, _)| listable(r) && k.repo_rel.as_deref() != Some(r)).partition(|(r, n)| n.bytes >= 1 << 20 || coverage::covered_by(&k.list, r));
    s.push_str("\n## Settings and app data (hidden folders)\n\n");
    let rows: Vec<Vec<String>> = big.iter().map(|(rel, n)| vec![code(rel), size_to(n.bytes, 1), k.safety(rel)]).collect();
    table(&mut s, &["Place", "Size", "Safe elsewhere?"], &rows);
    if !small.is_empty() {
        s.push_str("\nSmaller places under 1 MB are not listed.\n");
    }
    let captured: Vec<String> = k.list.iter().filter(|p| !deny::capture_refused(p) && fs::symlink_metadata(k.home.join(p)).is_ok_and(|m| m.is_file())).take(ROWS).map(|p| code(p)).collect();
    if !captured.is_empty() {
        s.push_str(&format!("\nSingle settings files with a copy in your home repository: {}.\n", captured.join(", ")));
    }

    let mut pages = vec![("home.md".to_string(), s)];
    pages.extend(links.iter().map(|(rel, file)| {
        let inner: BTreeMap<String, String> = links.iter().filter(|(r, _)| under(r, rel) && *r != rel).map(|(r, f)| (r.clone(), f.clone())).collect();
        (format!("home/{file}.md"), folder_page(k, rel, &inner))
    }));
    pages
}

/// The projects and repositories, the ones at risk first. Returns the page and how many are only on this computer.
fn projects(k: &Known) -> (String, u64, u64) {
    let all: Vec<&Item> = k.items.iter().filter(|i| matches!(i.from, From::Repo | From::Folder) && k.repo_rel.as_deref() != Some(i.path.as_str())).collect();
    let (mut shown, mut kept_back): (Vec<&Item>, u64) = (vec![], 0);
    for i in &all {
        if listable(&i.path) {
            shown.push(i);
        } else {
            kept_back += 1;
        }
    }
    shown.sort_by(|a, b| a.path.cmp(&b.path));
    let group = |i: &Item| {
        if k.saved_copy(&i.path).is_some() {
            1
        } else {
            match i.kind {
                Kind::Saved => 2,
                Kind::Download => 3,
                _ => 0,
            }
        }
    };
    const GROUPS: [&str; 4] = ["Only on this computer", "Saved as a private copy", "On its remote (GitHub or another)", "Someone else's code, to download again"];
    let mut s = page("Projects and repositories", Some("README.md"));
    let rows: Vec<Vec<String>> = GROUPS.iter().enumerate().map(|(g, name)| {
        let of: Vec<&&Item> = shown.iter().filter(|i| group(i) == g).collect();
        vec![name.to_string(), number(of.len() as u64), size(of.iter().map(|i| i.bytes).sum())]
    }).collect();
    table(&mut s, &["", "Projects", "Size"], &rows);
    s.push_str("\nSizes leave out build output and git history. Files git is told to ignore are not in any copy.\n");
    if let Some(r) = k.repo_rel.as_deref() {
        s.push_str(&format!("\nYour home repository, {}, is described in [the home folder](home.md).\n", code(r)));
    }
    if kept_back > 0 {
        s.push_str(&format!("\n{} not listed, because the names are of chats or cannot be shown.\n", plural(kept_back, "folder")));
    }
    let lost = shown.iter().filter(|i| group(i) == 0).count() as u64;
    let total = shown.len() as u64;
    let mut listed = 0;
    for (g, name) in GROUPS.iter().enumerate() {
        let of: Vec<&&Item> = shown.iter().filter(|i| group(i) == g).collect();
        if of.is_empty() {
            continue;
        }
        s.push_str(&format!("\n## {name}\n"));
        for i in of {
            if listed >= 500 || s.len() > PAGE_CAP - 2000 {
                break;
            }
            listed += 1;
            let dir = k.home.join(&i.path);
            s.push_str(&format!("\n### {}\n\n", text(&i.path)));
            if let Some(t) = readme_title(&dir, &i.path) {
                s.push_str(&format!("{}\n\n", text(&t)));
            }
            s.push_str(&format!("- Last change: {}\n- Size: {}\n", date(i.changed, "%Y-%m-%d"), size(i.bytes)));
            let url = if i.from == From::Repo { files::origin(&dir).map(|u| u.split(['?', '#']).next().unwrap_or("").to_string()) } else { None };
            let mut restore: Vec<String> = vec![];
            let clone = url.as_ref().map(|u| format!("git clone {u} '{}'", i.path.replace('\'', "'\\''")));
            let mut saved_at: Vec<String> = vec![];
            if let Some(c) = k.saved_copy(&i.path) {
                let since = if i.changed > c.date { "; changed since then, and those changes are only here" } else { "" };
                saved_at.push(format!("a private copy in {}, saved {}{since}", code(&c.repo), date(c.date, "%Y-%m-%d")));
                restore.push(c.restore.clone());
            }
            match (i.kind, &url) {
                (Kind::Saved, Some(u)) => saved_at.push(format!("all its work is on its remote, {}", text(u))),
                (Kind::Download, Some(u)) => saved_at.push(format!("someone else's code, from {}", text(u))),
                (_, Some(u)) => saved_at.push(format!("{} (its remote is {})", text(&i.why), text(u))),
                (_, None) => saved_at.push(text(&i.why)),
            }
            if restore.is_empty() && matches!(i.kind, Kind::Saved | Kind::Download) {
                restore.extend(clone);
            }
            s.push_str(&format!("- Where it is saved: {}\n", saved_at.join("; ")));
            if !restore.is_empty() {
                // a command with a line break or a fence in it is not one to paste
                restore.retain(|r| !r.chars().any(char::is_control) && !r.contains("```"));
                for r in restore {
                    s.push_str(&format!("- Get it back:\n\n```sh\n{r}\n```\n"));
                }
            }
        }
    }
    if listed < total {
        s.push_str(&format!("\nAnd {} more.\n", number(total - listed)));
    }
    (s, total, lost)
}

fn downloads(k: &Known) -> String {
    let mut s = page("What can be downloaded again", Some("README.md"));
    s.push_str("These need no backup: here is how to get each back.\n\n");
    s.push_str("- [Installed software](software.md): install the packages in the lists of `applications/`.\n");
    s.push_str("- [Steam games](games.md): sign in to Steam and install them again.\n");
    s.push_str("- Code by other people: clone it again, see [projects](projects.md).\n");
    let folders: Vec<&Item> = k.items.iter().filter(|i| matches!(i.from, From::Unpacked | From::Store) && listable(&i.path)).collect();
    if !folders.is_empty() {
        s.push_str("\n## Whole folders\n\n");
        let rows: Vec<Vec<String>> = folders.iter().map(|i| vec![code(&i.path), size(i.bytes), text(&i.why)]).collect();
        table(&mut s, &["Folder", "Size", "How"], &rows);
    }
    // single downloaded files, counted by folder and by what they are; never by name
    let mut groups: BTreeMap<(String, &str), (u64, u64)> = BTreeMap::new();
    for i in &k.items {
        if let From::File(what) = i.from {
            let at = i.path.rsplit_once('/').map_or("", |(d, _)| d);
            let g = groups.entry((at.to_string(), what)).or_default();
            *g = (g.0 + 1, g.1 + i.bytes);
        }
    }
    if !groups.is_empty() {
        s.push_str("\n## Downloaded files\n\n");
        let mut rows: Vec<(u64, Vec<String>)> = groups
            .into_iter()
            .filter(|((at, _), _)| at.is_empty() || listable(at))
            .map(|((at, what), (n, bytes))| (rounded(bytes, 2), vec![if at.is_empty() { "the home folder".into() } else { code(&at) }, text(what), number(n), size(bytes)]))
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        table(&mut s, &["Folder", "What", "How many", "Size"], &rows.into_iter().map(|r| r.1).collect::<Vec<_>>());
        s.push_str("\nDownload each again from where you got it.\n");
    }
    if k.walk.games.keys().next().is_some() {
        s.push_str("\nGames come back from Steam; a saved game kept beside them may be nowhere else.\n");
    }
    s.push_str("\nBuild output and caches (`target`, `node_modules`, `.venv`, `.cache`) are made again by building and running.\n");
    s
}

/// Is this folder inside a cache or downloaded packages? A name there that says "secret" or "token" is nearly always a
/// library named after them, and there can be hundreds, so they are counted and not listed.
fn downloaded(rel: &str) -> bool {
    let mut above: Vec<String> = rel.split('/').map(str::to_lowercase).collect();
    above.pop(); // the folder's own name does not count
    above.iter().any(|p| files::REBUILT.contains(&p.as_str()) || PACKAGES.contains(&p.as_str())) || above.windows(2).any(|w| w == ["go", "pkg"])
}

fn not_looked_at(k: &Known) -> String {
    let mut s = page("What Hestia did not look into", Some("README.md"));
    s.push_str("## Private places\n\nThey can hold keys, sign-ins or passwords, so they are never opened. Only the names are given.\n\n");
    let mut places: BTreeMap<String, &str> = deny::SENSITIVE_DIRS.iter().filter(|(d, _)| fs::symlink_metadata(k.home.join(d)).is_ok()).map(|(d, why)| (d.to_string(), *why)).collect();
    for p in k.mine.iter().filter(|p| fs::symlink_metadata(k.home.join(p)).is_ok()) {
        places.entry(p.clone()).or_insert("private by your own rule");
    }
    // one line per top folder of the home folder for what is in caches and packages
    let mut cached: BTreeMap<&str, u64> = BTreeMap::new();
    for p in &k.walk.private_folders {
        if places.keys().any(|d| under(p, d)) {
            continue;
        }
        if downloaded(p) {
            *cached.entry(p.split('/').next().unwrap_or(p)).or_default() += 1;
        } else {
            places.insert(p.clone(), "its name suggests passwords or keys");
        }
    }
    let rows: Vec<Vec<String>> = places.iter().filter(|(p, _)| listable(p)).map(|(p, why)| vec![code(p), why.to_string()]).collect();
    table(&mut s, &["Place", "Why"], &rows);
    if !cached.is_empty() {
        s.push_str("\nCaches and downloaded packages hold more folders with such names, mostly libraries named after them. They are not opened either, only counted:\n\n");
        for (top, n) in cached.iter().filter(|(top, _)| listable(top)) {
            s.push_str(&format!("- in {}: {}\n", code(top), plural(*n, "folder")));
        }
    }
    if k.walk.private_files > 0 {
        s.push_str(&format!("\nAnd {} whose names suggest secrets: not opened, not named.\n", plural(k.walk.private_files, "file")));
    }
    s.push_str("\n## Folders only an administrator can read\n\n");
    let admin: Vec<String> = k.walk.admin.iter().filter_map(|p| p.strip_prefix(&k.root).unwrap_or(p).to_str()).filter(|r| listable(r)).take(ROWS).map(code).collect();
    if admin.is_empty() {
        s.push_str("None found.\n");
    } else {
        for a in admin {
            s.push_str(&format!("- {a}\n"));
        }
    }
    s.push_str("\n## Also not looked at\n\n");
    s.push_str("- What is inside files. Only names, sizes, dates and the title of a project's README are read.\n");
    s.push_str("- Other drives and network folders.\n- Links: they are never followed.\n");
    s.push_str("- `/proc`, `/sys`, `/dev`, `/run` and temporary folders, which change by the minute.\n");
    s.push_str("- Hidden folders are measured, but no projects are looked for in them.\n");
    s
}

fn overview(c: &Computer, k: &Known, name: &str, total: u64, lost: u64) -> String {
    let m = &c.machine;
    let mut s = page(&text(name), None);
    let what = [m.hardware.as_str(), format!("{} {}", m.distro, m.version).trim()].iter().filter(|v| !v.is_empty()).map(|v| text(v)).collect::<Vec<_>>().join(", ");
    if !what.is_empty() {
        s.push_str(&format!("{what}.\n\n"));
    }
    s.push_str("This computer as Hestia sees it, from names, sizes, dates and README titles. The pages are rewritten when it changes.\n\n");
    let home = k.node("").cloned().unwrap_or_default();
    let games = k.walk.games.keys().filter(|(n, _)| listable(n) && !steam_tool(n)).count() as u64;
    let rows = vec![
        vec!["[Hardware and system](hardware.md)".to_string(), text(&m.cpu)],
        vec!["[The drive, from /](drive.md)".into(), "every top folder, its size and what it is".into()],
        vec!["[Installed software](software.md)".into(), "by where it comes from".into()],
        vec!["[Steam games](games.md)".into(), plural(games, "game")],
        vec!["[The home folder](home.md)".into(), format!("{} in {}", size(home.bytes), plural(home.files, "file"))],
        vec!["[Projects and repositories](projects.md)".into(), format!("{}, {} only on this computer", plural(total, "project"), number(lost))],
        vec!["[What can be downloaded again](downloads.md)".into(), "and how".into()],
        vec!["[What was not looked into](not-looked-at.md)".into(), "private places and locked folders".into()],
    ];
    table(&mut s, &["Page", "What is in it"], &rows);

    // what would be lost, from the plan of the visible folders (and git's word for the home repository)
    let (mut here, mut copies, mut remote, mut again) = (0u64, 0u64, 0u64, 0u64);
    for i in k.items.iter().filter(|i| !k.in_repo(&i.path)) {
        match i.kind {
            Kind::Saved => remote += i.bytes,
            Kind::Download => again += i.bytes,
            _ if k.saved_copy(&i.path).is_some() => copies += i.bytes,
            _ => here += i.bytes,
        }
    }
    s.push_str("\n## If the drive failed today\n\nYour visible folders, without settings and app data:\n\n");
    let mut rows = vec![
        vec!["**Only on this computer**".to_string(), size(here)],
        vec!["Saved as private copies (as of when each was saved)".into(), size(copies)],
        vec!["On a remote such as GitHub".into(), size(remote)],
        vec!["Can be downloaded again".into(), size(again)],
    ];
    if let Some(n) = k.repo_rel.as_deref().and_then(|r| k.node(r)) {
        rows.push(vec!["In your home repository on GitHub".into(), size(n.kept_bytes)]);
        rows.push(vec!["In the home repository's folder but **not** sent there".into(), size(n.unkept())]);
    }
    table(&mut s, &["", "Size"], &rows);
    s
}

// ---- putting it together -----------------------------------------------------------------------------------------

/// Hestia's own word on who the person is on GitHub, without asking anyone.
fn me(share: &Path, saved: &BTreeMap<String, push::Saved>) -> Option<String> {
    let check = fs::read_to_string(share.join("hestia/private-check.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let slug = check.and_then(|v| v["slug"].as_str().map(str::to_string)).or_else(|| saved.values().next().map(|s| s.repo.clone()))?;
    slug.split_once('/').map(|(o, _)| o.to_string())
}

/// Files of the home repository that GitHub also has: committed, unchanged and sent (as far as this computer knows). What
/// the watcher captures (`applications/`, `machines/`) counts once committed: it is sent right after.
fn kept_elsewhere(repo: &Path) -> HashSet<PathBuf> {
    let git = |args: &[&str]| crate::backup::git(repo, &[&["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"], args].concat());
    let names = |out: Option<String>| -> HashSet<String> { out.unwrap_or_default().split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect() };
    let Some(sent) = ["refs/remotes/origin/main", "@{upstream}"].into_iter().find(|r| git(&["rev-parse", "-q", "--verify", r]).is_some()) else {
        return HashSet::new(); // nothing was ever sent
    };
    let changed = names(git(&["ls-files", "-z", "-m"]));
    let unsent = names(git(&["diff", "-z", "--name-only", "--no-renames", sent, "HEAD"]));
    let own = |p: &str| p.starts_with("applications/") || p.starts_with("machines/");
    names(git(&["ls-files", "-z"])).iter().filter(|p| !changed.contains(*p) && (own(p) || !unsent.contains(*p))).map(|p| repo.join(p)).collect()
}

/// Look at the computer and write the pages (in memory). `repo` is the home repository.
pub fn describe(c: &Computer, repo: &Path, time: Duration) -> Result<Description> {
    let deadline = Instant::now() + time;
    let home = fs::canonicalize(&c.parts.at.home).context("cannot find the home folder")?;
    let root = fs::canonicalize(&c.root).context("cannot find the top of the drive")?;
    let repo = fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let is_repo = repo.join(".git").exists();
    let repo_rel = repo.strip_prefix(&home).ok().and_then(Path::to_str).filter(|r| is_repo && !r.is_empty()).map(String::from);
    let at = Where { home: home.clone(), os: c.parts.at.os.clone(), app_dirs: c.parts.at.app_dirs.clone(), bin_dirs: c.parts.at.bin_dirs.clone() };
    let mine = survey::own_private(&at);
    let name = Some(machine::slug(&c.machine.name)).filter(|n| !n.is_empty()).unwrap_or_else(|| "this-computer".into());
    let saved = push::load(&c.share.join("hestia"))?;
    let me = me(&c.share, &saved);
    let (items, unfinished) = files::plan_within(&home, me.as_deref(), &|rel| coverage::covered_by(&mine, rel), Some(deadline))?;

    let mut walk = Walk {
        home: home.clone(),
        root: root.clone(),
        repo: is_repo.then(|| repo.clone()),
        own: is_repo.then(|| repo.join("machines")),
        tracked: if is_repo { kept_elsewhere(&repo) } else { HashSet::new() },
        mine: mine.clone(),
        deadline,
        left: MAX_ENTRIES,
        partial: unfinished,
        nodes: BTreeMap::new(),
        admin: BTreeSet::new(),
        private_folders: BTreeSet::new(),
        private_files: 0,
        games: BTreeMap::new(),
        linked: HashSet::new(),
    };
    // the home folder first: it matters most if time runs out
    let dev = |p: &Path| fs::metadata(p).map(|m| m.dev()).with_context(|| format!("cannot look at {}", p.display()));
    let h = walk.dir(&home, dev(&home)?, 0, false, false, false);
    walk.nodes.insert(home.clone(), h);
    let r = walk.dir(&root, dev(&root)?, 0, false, false, false);
    walk.nodes.insert(root.clone(), r);

    let list = coverage::capture_list(&at).into_iter().filter(|p| !deny::capture_refused(p)).collect();
    let k = Known { home, root, repo, repo_rel, items, saved, list, mine, walk };
    let (projects, total, lost) = projects(&k);
    let mut pages = vec![
        ("README.md".to_string(), overview(c, &k, &name, total, lost)),
        ("hardware.md".into(), hardware(c)),
        ("drive.md".into(), drive(&k)),
        ("software.md".into(), software(c, &k)),
        ("games.md".into(), games(&k)),
        ("projects.md".into(), projects),
        ("downloads.md".into(), downloads(&k)),
        ("not-looked-at.md".into(), not_looked_at(&k)),
    ];
    pages.extend(home_pages(&k));
    if k.walk.partial {
        pages[0].1.push_str("\n**This look did not finish**, so some sizes are too small.\n");
    }
    let dropped = guard(&mut pages);
    if dropped > 0 {
        pages[0].1.push_str(&format!("\n{} left out because it looked like it held a secret.\n", plural(dropped as u64, "line")));
    }
    Ok(Description { name, pages, partial: k.walk.partial, dropped })
}

/// Every line past the secret scanner, and every page within its size.
fn guard(pages: &mut [(String, String)]) -> usize {
    let mut dropped = 0;
    for (_, body) in pages {
        let mut out = String::new();
        for line in body.lines() {
            if !secrets::scan(line.as_bytes()).is_empty() {
                dropped += 1;
                continue;
            }
            if out.len() + line.len() >= PAGE_CAP {
                out.push_str("\nThe rest of this page is left out: it got too long.\n");
                break;
            }
            out.push_str(line);
            out.push('\n');
        }
        *body = out;
    }
    dropped
}

// ---- writing -----------------------------------------------------------------------------------------------------

/// Refuses every folder but the person's own home repository.
fn home_repository(at: &Where, repo: &Path) -> Result<PathBuf> {
    let mine = coverage::repo_of(at);
    let (Ok(repo), Ok(mine)) = (fs::canonicalize(repo), fs::canonicalize(&mine)) else {
        bail!("there is no home repository at {}, so nothing was written", mine.display());
    };
    if repo != mine {
        bail!("{} is not your home repository ({}), so nothing was written", repo.display(), mine.display());
    }
    if !repo.join(".git").exists() || !repo.join("tree.toml").is_file() {
        bail!("{} is not a Hestia home repository, so nothing was written", repo.display());
    }
    Ok(repo)
}

fn ours(path: &Path) -> bool {
    let mut head = vec![0; MARK.len()];
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) && fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == MARK.as_bytes()
}

/// A folder of the repository, made if missing; a link would lead the pages somewhere else.
fn real_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => Ok(()),
        Ok(_) => bail!("{} is not a plain folder, so nothing was written", dir.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(fs::create_dir(dir)?),
        Err(e) => Err(e).with_context(|| format!("cannot look at {}", dir.display())),
    }
}

const PART: &str = ".hestia-part";

/// Put the pages in `machines/<name>/`: only what differs is written, a file without the mark is left alone, and a page of
/// ours that is no longer made is removed. Returns (written, removed).
pub fn write(at: &Where, repo: &Path, d: &Description) -> Result<(usize, usize)> {
    let repo = home_repository(at, repo)?;
    let base = repo.join("machines").join(&d.name);
    if d.partial && ours(&base.join("README.md")) {
        bail!("the look did not finish in time, so the last description is kept");
    }
    for dir in [repo.join("machines"), base.clone(), base.join("home")] {
        real_dir(&dir)?;
    }
    let (mut written, mut removed) = (0, 0);
    for (rel, body) in &d.pages {
        let file = base.join(rel);
        if fs::symlink_metadata(&file).is_ok() && (!ours(&file) || fs::read(&file).is_ok_and(|b| b == body.as_bytes())) {
            continue;
        }
        let tmp = file.with_extension(format!("md{PART}"));
        let _ = fs::remove_file(&tmp);
        fs::write(&tmp, body)?;
        fs::rename(&tmp, &file)?;
        written += 1;
    }
    let made: HashSet<PathBuf> = d.pages.iter().map(|(rel, _)| base.join(rel)).collect();
    for dir in [base.clone(), base.join("home")] {
        for e in fs::read_dir(&dir)?.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(PART) {
                let _ = fs::remove_file(&p);
            } else if name.ends_with(".md") && !made.contains(&p) && ours(&p) {
                fs::remove_file(&p)?;
                removed += 1;
            }
        }
    }
    let _ = fs::remove_dir(base.join("home")); // only if empty
    Ok((written, removed))
}

pub fn cmd(write_it: bool, repo: Option<PathBuf>, home: Option<PathBuf>, share: Option<PathBuf>, seconds: u64) -> Result<()> {
    let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share"))).or_else(crate::share_dir).context("no data folder (is HOME set?)")?;
    let home = match home {
        Some(h) => fs::canonicalize(h).context("cannot find the home folder")?,
        None => crate::home()?,
    };
    let c = Computer::this_computer(home, share);
    let repo = repo.unwrap_or_else(|| coverage::repo_of(&c.parts.at));
    if write_it {
        home_repository(&c.parts.at, &repo)?; // before the long look
    }
    let d = describe(&c, &repo, Duration::from_secs(seconds.min(3600)))?;
    if write_it {
        let (written, removed) = write(&c.parts.at, &repo, &d)?;
        println!("{}", json!({"event": "described", "path": format!("machines/{}", d.name), "written": written, "removed": removed, "partial": d.partial, "lines_left_out": d.dropped}));
    } else {
        use std::io::Write;
        let mut out = std::io::stdout();
        for (rel, body) in &d.pages {
            // a reader that stops early is not an error
            if write!(out, "==> machines/{}/{rel} <==\n{body}\n", d.name).is_err() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "describe_tests.rs"]
mod tests;
