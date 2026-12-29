//! Adding a non-Steam game to Steam: the one place Hestia writes another application's data.
//!
//! Steam keeps its "Add a Non-Steam Game" list in a binary file, `userdata/<id>/config/shortcuts.vdf`. Two facts make a
//! mistake costly: Steam deletes the Proton prefix (the game's saves) of a shortcut that disappears, and Steam rewrites
//! the file when it exits. So this module is deliberately small and paranoid:
//!
//!  * ADD-ONLY. One new entry is spliced in at the end of the list; every byte of every existing entry is untouched
//!    (the result is checked to be exactly the old bytes with the new entry inserted). Nothing is ever edited or removed
//!    in Steam's file, except by undo, which puts back a whole saved copy.
//!  * Refuses while Steam runs (checked again right before the file is swapped in).
//!  * The file must parse strictly and re-serialize to the same bytes, or nothing is written.
//!  * A timestamped copy goes to `config/hestia-backups/` first (the newest 5 are kept); the swap is atomic.
//!  * Undo restores the saved copy only if the file is still byte-for-byte what Hestia wrote.
//!  * No network. Paths in the undo journal are untrusted and re-checked.
//!
//! Journal: `<stream>/steam-shortcuts.jsonl`, one JSON object per line:
//!   steam_shortcut {"batch","kind","name","appid","file","backup","before","after","actor","reason"}
//!       `file` is the absolute shortcuts.vdf, `backup` the saved copy's file name (null if the file did not exist),
//!       `before`/`after` the SHA-256 of the file before and after (null before when it did not exist).
//!   steam_removed  {"batch","kind","of","name"}   undo took batch `of` back.

use crate::tree::UndoReport;
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Backups kept per Steam user.
pub const KEEP_BACKUPS: usize = 5;
const MAX_FILE: u64 = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const BACKUP_DIR: &str = "hestia-backups";
const CLOSE_STEAM: &str = "Close Steam first, then add the game";
pub const JOURNAL: &str = "steam-shortcuts.jsonl";

/// A refusal: a plain sentence for the person. Anything else that goes wrong is an ordinary error.
#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

fn refuse<T>(msg: impl Into<String>) -> Result<T> {
    Err(Refused(msg.into()).into())
}

// ---- Steam's binary key-value format ----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Val {
    Str(Vec<u8>),
    Int(u32),
    /// float, 64-bit values: kept as the exact bytes (type byte, payload)
    Raw(u8, Vec<u8>),
    /// children, and the offset of the closing 0x08 in the bytes it was read from
    Obj(Vec<Ent>, usize),
}

#[derive(Debug, Clone, PartialEq)]
struct Ent {
    key: Vec<u8>,
    val: Val,
}

fn cstr(b: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    let end = b.get(*i..)?.iter().position(|&c| c == 0)? + *i;
    let s = b[*i..end].to_vec();
    *i = end + 1;
    Some(s)
}

fn parse_obj(b: &[u8], i: &mut usize, depth: usize) -> Option<(Vec<Ent>, usize)> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let t = *b.get(*i)?;
        let at = *i;
        *i += 1;
        if t == 0x08 {
            return Some((out, at));
        }
        let key = cstr(b, i)?;
        let val = match t {
            0x00 => {
                let (kids, close) = parse_obj(b, i, depth + 1)?;
                Val::Obj(kids, close)
            }
            0x01 => Val::Str(cstr(b, i)?),
            0x02 => {
                let raw = b.get(*i..*i + 4)?;
                *i += 4;
                Val::Int(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
            }
            0x03 => {
                let raw = b.get(*i..*i + 4)?.to_vec();
                *i += 4;
                Val::Raw(t, raw)
            }
            0x07 | 0x0A => {
                let raw = b.get(*i..*i + 8)?.to_vec();
                *i += 8;
                Val::Raw(t, raw)
            }
            _ => return None,
        };
        out.push(Ent { key, val });
        if out.len() > 100_000 {
            return None;
        }
    }
}

fn write_ents(ents: &[Ent], out: &mut Vec<u8>) {
    for e in ents {
        match &e.val {
            Val::Str(s) => {
                out.push(0x01);
                out.extend(&e.key);
                out.push(0);
                out.extend(s);
                out.push(0);
            }
            Val::Int(n) => {
                out.push(0x02);
                out.extend(&e.key);
                out.push(0);
                out.extend(n.to_le_bytes());
            }
            Val::Raw(t, raw) => {
                out.push(*t);
                out.extend(&e.key);
                out.push(0);
                out.extend(raw);
            }
            Val::Obj(kids, _) => {
                out.push(0x00);
                out.extend(&e.key);
                out.push(0);
                write_ents(kids, out);
                out.push(0x08);
            }
        }
    }
}

/// A whole file: the top-level entries, which must end exactly at the end of the bytes.
fn parse_doc(b: &[u8]) -> Option<Vec<Ent>> {
    let mut i = 0;
    let (root, _) = parse_obj(b, &mut i, 0)?;
    (i == b.len()).then_some(root)
}

fn write_doc(root: &[Ent]) -> Vec<u8> {
    let mut out = Vec::new();
    write_ents(root, &mut out);
    out.push(0x08);
    out
}

/// A document Hestia is willing to touch: it parses, writes back to exactly the same bytes, and has one `shortcuts` list.
struct Doc {
    root: Vec<Ent>,
    /// offset of the 0x08 that closes the `shortcuts` list: where a new entry goes
    close: usize,
}

fn read_doc(b: &[u8]) -> Result<Doc> {
    let unreadable = || Refused("Steam's shortcuts file is in a form Hestia does not recognise, so it was left alone".into());
    let root = parse_doc(b).ok_or_else(unreadable)?;
    if write_doc(&root) != b {
        return Err(unreadable().into());
    }
    let mut lists = root.iter().filter(|e| e.key.eq_ignore_ascii_case(b"shortcuts"));
    let (Some(Ent { val: Val::Obj(_, close), .. }), None) = (lists.next(), lists.next()) else { return Err(unreadable().into()) };
    Ok(Doc { close: *close, root })
}

impl Doc {
    fn list(&self) -> &[Ent] {
        match self.root.iter().find(|e| e.key.eq_ignore_ascii_case(b"shortcuts")) {
            Some(Ent { val: Val::Obj(k, _), .. }) => k,
            _ => &[],
        }
    }
}

fn field<'a>(entry: &'a [Ent], name: &str) -> Option<&'a Val> {
    entry.iter().find(|e| e.key.eq_ignore_ascii_case(name.as_bytes())).map(|e| &e.val)
}

fn text(entry: &[Ent], name: &str) -> Option<String> {
    match field(entry, name)? {
        Val::Str(s) => Some(String::from_utf8_lossy(s).into_owned()),
        _ => None,
    }
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// Steam's id for a non-Steam shortcut: the CRC-32 of the quoted exe followed by the name, with the top bit set.
pub fn appid_for(quoted_exe: &str, name: &str) -> u32 {
    crc32(format!("{quoted_exe}{name}").as_bytes()) | 0x8000_0000
}

/// The id `steam://rungameid/ID` takes for a non-Steam shortcut.
pub fn game_id(appid: u32) -> u64 {
    ((appid as u64) << 32) | 0x0200_0000
}

// ---- what to add ------------------------------------------------------------------------------------------------------

pub struct Shortcut<'a> {
    pub name: &'a str,
    pub exe: &'a Path,
    pub start_dir: Option<&'a Path>,
    pub launch_options: Option<&'a str>,
}

/// Everything the function needs from the world, so tests can use a fake one.
pub struct Env<'a> {
    pub home: &'a Path,
    /// Hestia's stream folder, where the undo journal lives
    pub stream: &'a Path,
    /// the Steam folder (`~/.local/share/Steam` and friends are searched when `None`)
    pub steam_dir: Option<&'a Path>,
    /// is Steam running? Asked twice: before anything is saved and again right before the swap
    pub running: &'a dyn Fn() -> bool,
    pub now: DateTime<Utc>,
    /// test hook: called with the temporary file after it is fully written and before it replaces the real one
    pub before_swap: Option<&'a dyn Fn(&Path)>,
}

#[derive(Debug, PartialEq)]
pub struct Added {
    pub name: String,
    pub appid: u32,
    pub batch: String,
}

/// Is a Steam process running? Reads the process names from /proc; nothing is started.
pub fn steam_running() -> bool {
    let Ok(rd) = fs::read_dir("/proc") else { return false };
    rd.flatten().filter(|e| e.file_name().to_string_lossy().bytes().all(|c| c.is_ascii_digit())).any(|e| {
        fs::read_to_string(e.path().join("comm")).is_ok_and(|c| matches!(c.trim(), "steam" | "steamwebhelper"))
    })
}

fn refuse_if_running(running: &dyn Fn() -> bool) -> Result<()> {
    if running() {
        return refuse(CLOSE_STEAM);
    }
    Ok(())
}

fn plain_text(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && !s.chars().any(|c| c.is_control() || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
}

/// A path for Steam's file: absolute, readable text, no quote characters (Steam stores paths inside quotes).
fn path_text(p: &Path) -> Option<&str> {
    let s = p.to_str()?;
    (p.is_absolute() && plain_text(s, 4000) && !s.contains('"')).then_some(s)
}

/// The game's program: an absolute path to a regular file that can be run (executable bit, or `.exe`/`.sh`). A symlink
/// anywhere on the way is followed only if it ends up inside the home folder.
fn check_exe(home: &Path, exe: &Path) -> Result<()> {
    if path_text(exe).is_none() {
        return refuse("The game's program must be a full path with no quote marks or odd characters");
    }
    let canon = fs::canonicalize(exe).or_else(|_| refuse::<PathBuf>("That program does not exist"))?;
    let meta = fs::metadata(&canon)?;
    if !meta.is_file() {
        return refuse("That program is not a regular file");
    }
    let ext = canon.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let by_name = matches!(ext.as_deref(), Some("exe" | "sh")) || exe.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "sh"));
    if meta.permissions().mode() & 0o111 == 0 && !by_name {
        return refuse("That program cannot be run: it is not marked executable and is not a .exe or .sh file");
    }
    let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    let mut cur = PathBuf::new();
    for c in exe.components() {
        cur.push(c);
        let Ok(m) = fs::symlink_metadata(&cur) else { continue };
        if m.file_type().is_symlink() && !fs::canonicalize(&cur).is_ok_and(|t| t.starts_with(&home)) && !home.starts_with(&cur) {
            return refuse("That program is reached through a link that leads outside your home folder");
        }
    }
    Ok(())
}

// ---- finding the file -------------------------------------------------------------------------------------------------

struct Target {
    /// `.../userdata/<id>/config`
    config: PathBuf,
    vdf: PathBuf,
}

pub(crate) const STEAM_ROOTS: [&str; 5] = [".local/share/Steam", ".steam/steam", "snap/steam/common/.local/share/Steam", "snap/steam/common/.steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"];

fn locate(home: &Path, steam_dir: Option<&Path>) -> Result<Target> {
    let mut roots: Vec<PathBuf> = Vec::new();
    match steam_dir {
        Some(d) => {
            let c = fs::canonicalize(d).or_else(|_| refuse::<PathBuf>("Hestia could not find that Steam folder"))?;
            roots.push(c);
        }
        None => {
            for r in STEAM_ROOTS {
                if let Ok(c) = fs::canonicalize(home.join(r)) {
                    if c.join("userdata").is_dir() && !roots.contains(&c) {
                        roots.push(c);
                    }
                }
            }
        }
    }
    let root = match roots.as_slice() {
        [] => return refuse("Hestia could not find Steam on this computer"),
        [one] => one,
        _ => return refuse("Hestia found more than one Steam on this computer and will not guess which one you mean"),
    };
    let userdata = root.join("userdata");
    if !fs::symlink_metadata(&userdata).is_ok_and(|m| m.file_type().is_dir()) {
        return refuse("Hestia could not find Steam's saved user data. Sign in to Steam once, then try again");
    }
    let mut users = Vec::new();
    for e in fs::read_dir(&userdata)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) && n != "0" && e.file_type().is_ok_and(|t| t.is_dir()) {
            users.push(e.path());
        }
    }
    let [user] = users.as_slice() else {
        return refuse(if users.is_empty() { "Hestia could not find a signed-in Steam account" } else { "There is more than one Steam account on this computer and Hestia will not guess which one you mean" });
    };
    let config = user.join("config");
    if !fs::symlink_metadata(&config).is_ok_and(|m| m.file_type().is_dir()) {
        return refuse("Hestia could not find that Steam account's settings folder");
    }
    let vdf = config.join("shortcuts.vdf");
    if let Ok(m) = fs::symlink_metadata(&vdf) {
        if !m.file_type().is_file() {
            return refuse("Steam's shortcuts file is not a plain file, so it was left alone");
        }
        if m.len() > MAX_FILE {
            return refuse("Steam's shortcuts file is far bigger than expected, so it was left alone");
        }
    }
    Ok(Target { config, vdf })
}

// ---- writing ----------------------------------------------------------------------------------------------------------

fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// Write `bytes` to `path` by writing a sibling temporary file and renaming it over the old one, so nobody ever sees a
/// half-written file. The old file's permissions are kept (a new file gets 0644).
fn write_atomic(path: &Path, bytes: &[u8], before_swap: Option<&dyn Fn(&Path)>) -> Result<()> {
    let tmp = path.with_file_name(format!(".shortcuts.vdf.hestia-{}", std::process::id()));
    let mode = fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o644);
    let go = || -> Result<()> {
        let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp).context("could not create a temporary file next to Steam's")?;
        f.write_all(bytes)?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        drop(f);
        if let Some(h) = before_swap {
            h(&tmp);
        }
        fs::rename(&tmp, path)?;
        Ok(())
    };
    let r = go();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn is_backup_name(n: &str) -> bool {
    n.strip_prefix("shortcuts-").and_then(|r| r.strip_suffix(".vdf")).is_some_and(|m| !m.is_empty() && m.len() <= 40 && m.bytes().all(|c| c.is_ascii_digit() || c == b'T'))
}

/// Save the current file as `hestia-backups/shortcuts-<time>.vdf`, then keep only the newest `KEEP_BACKUPS`.
fn save_backup(config: &Path, bytes: &[u8], now: DateTime<Utc>) -> Result<String> {
    let dir = config.join(BACKUP_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return refuse("Hestia's backup folder next to Steam's file is not a plain folder, so nothing was changed"),
        Err(_) => fs::create_dir(&dir).context("could not make a backup folder next to Steam's file")?,
    }
    let name = format!("shortcuts-{}.vdf", now.format("%Y%m%dT%H%M%S%9f"));
    let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join(&name)).context("could not save a backup copy")?;
    f.write_all(bytes)?;
    f.sync_all()?;
    let mut all: Vec<String> = fs::read_dir(&dir)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| is_backup_name(n)).collect();
    all.sort();
    let excess = all.len().saturating_sub(KEEP_BACKUPS);
    for old in all.iter().take(excess) {
        let _ = fs::remove_file(dir.join(old));
    }
    Ok(name)
}

fn journal_append(stream: &Path, line: &Value) -> Result<()> {
    fs::create_dir_all(stream)?;
    fs::OpenOptions::new().create(true).append(true).open(stream.join(JOURNAL))?.write_all(format!("{line}\n").as_bytes())?;
    Ok(())
}

fn new_batch(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn int(name: &str, v: u32) -> Ent {
    Ent { key: name.as_bytes().to_vec(), val: Val::Int(v) }
}
fn st(name: &str, v: &str) -> Ent {
    Ent { key: name.as_bytes().to_vec(), val: Val::Str(v.as_bytes().to_vec()) }
}

/// Add one non-Steam game to Steam's list. See the module notes for every guarantee.
pub fn add_shortcut(env: &Env, sc: &Shortcut) -> Result<Added> {
    if !plain_text(sc.name, 200) {
        return refuse("The game needs a name of plain text, at most 200 characters");
    }
    if sc.launch_options.is_some_and(|o| !(o.chars().count() <= 1000 && !o.chars().any(|c| c.is_control()))) {
        return refuse("The launch options must be plain text on one line");
    }
    check_exe(env.home, sc.exe)?;
    let start_dir = match sc.start_dir {
        Some(d) => d.to_path_buf(),
        None => sc.exe.parent().map(Path::to_path_buf).unwrap_or_default(),
    };
    if path_text(&start_dir).is_none() || !start_dir.is_dir() {
        return refuse("The start folder must be an existing folder, given as a full path");
    }
    refuse_if_running(env.running)?;
    let target = locate(env.home, env.steam_dir)?;
    let old = match fs::read(&target.vdf) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("could not read Steam's shortcuts file"),
    };
    // a missing file is Steam's own empty list
    let empty = write_doc(&[Ent { key: b"shortcuts".to_vec(), val: Val::Obj(vec![], 0) }]);
    let base = old.as_deref().unwrap_or(&empty);
    let doc = read_doc(base)?;

    let quoted_exe = format!("\"{}\"", path_text(sc.exe).unwrap_or_default());
    let appid = appid_for(&quoted_exe, sc.name);
    for e in doc.list() {
        let Val::Obj(f, _) = &e.val else { continue };
        let same_game = text(f, "AppName").as_deref() == Some(sc.name) && text(f, "Exe").is_some_and(|x| unquote(&x) == unquote(&quoted_exe));
        if same_game || matches!(field(f, "appid"), Some(Val::Int(a)) if *a == appid) {
            return refuse(format!("{} is already in Steam", sc.name));
        }
    }
    let index = doc.list().iter().filter_map(|e| std::str::from_utf8(&e.key).ok()?.parse::<u32>().ok()).max().map_or(0, |m| m.saturating_add(1));
    if doc.list().iter().any(|e| e.key == index.to_string().as_bytes()) {
        return refuse("Steam's shortcuts file has an unexpected list of numbers, so it was left alone");
    }
    let entry = Ent {
        key: index.to_string().into_bytes(),
        val: Val::Obj(
            vec![
                int("appid", appid),
                st("AppName", sc.name),
                st("Exe", &quoted_exe),
                st("StartDir", &format!("\"{}\"", path_text(&start_dir).unwrap_or_default())),
                st("icon", ""),
                st("ShortcutPath", ""),
                st("LaunchOptions", sc.launch_options.unwrap_or("")),
                int("IsHidden", 0),
                int("AllowDesktopConfig", 1),
                int("AllowOverlay", 1),
                int("OpenVR", 0),
                int("Devkit", 0),
                st("DevkitGameID", ""),
                int("DevkitOverrideAppID", 0),
                int("LastPlayTime", 0),
                st("FlatpakAppID", ""),
                Ent { key: b"tags".to_vec(), val: Val::Obj(vec![], 0) },
            ],
            0,
        ),
    };
    let mut bytes = Vec::new();
    write_ents(std::slice::from_ref(&entry), &mut bytes);
    // splice: the old bytes, untouched, with the new entry inserted at the end of the list
    let mut new = Vec::with_capacity(base.len() + bytes.len());
    new.extend(&base[..doc.close]);
    new.extend(&bytes);
    new.extend(&base[doc.close..]);
    // belt and braces: the result must read back, hold exactly one more entry, and carry every old byte in order
    let check = read_doc(&new)?;
    let (old_n, new_n) = (doc.list().len(), check.list().len());
    if new_n != old_n + 1 || check.list()[..old_n] != *doc.list() || !same_entry_ignoring_close(&check.list()[old_n], &entry) {
        return Err(anyhow::anyhow!("internal check failed: the new shortcuts file would not be exactly the old one plus one game, so nothing was written"));
    }

    let backup = match &old {
        Some(b) => Some(save_backup(&target.config, b, env.now)?),
        None => None,
    };
    // Steam may have been started while the copy was being made
    refuse_if_running(env.running)?;
    write_atomic(&target.vdf, &new, env.before_swap)?;
    let batch = new_batch(env.now);
    let line = json!({
        "batch": batch, "kind": "steam_shortcut", "name": sc.name, "appid": appid, "file": target.vdf.to_string_lossy(),
        "backup": backup, "before": old.as_deref().map(sha), "after": sha(&new), "actor": "you", "reason": "you added a game to Steam",
    });
    if let Err(e) = journal_append(env.stream, &line) {
        // without a journal line nothing could undo this: put it back (Steam is closed and the file is still ours)
        let _ = restore(&target.vdf, old.as_deref());
        return Err(e).context("the undo journal could not be written, so nothing was changed");
    }
    Ok(Added { name: sc.name.to_string(), appid, batch })
}

/// Entries compare equal apart from the recorded close offsets (which differ between two parses of different bytes).
fn same_entry_ignoring_close(a: &Ent, b: &Ent) -> bool {
    let mut x = Vec::new();
    let mut y = Vec::new();
    write_ents(std::slice::from_ref(a), &mut x);
    write_ents(std::slice::from_ref(b), &mut y);
    x == y
}

fn restore(vdf: &Path, old: Option<&[u8]>) -> Result<()> {
    match old {
        Some(b) => write_atomic(vdf, b, None),
        None => fs::remove_file(vdf).map_err(Into::into),
    }
}

// ---- undo -------------------------------------------------------------------------------------------------------------

/// Is this journal line's `file` a Steam shortcuts file in the shape Hestia writes (and not some other file)?
fn vdf_path_ok(p: &str) -> Option<PathBuf> {
    let p = PathBuf::from(p);
    let parts: Vec<_> = p.components().collect();
    let n = parts.len();
    let name = |i: usize| parts.get(i).and_then(|c| c.as_os_str().to_str());
    let ok = p.is_absolute() && n >= 5 && !p.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
        && name(n - 1) == Some("shortcuts.vdf") && name(n - 2) == Some("config") && name(n - 4) == Some("userdata")
        && name(n - 3).is_some_and(|u| !u.is_empty() && u.bytes().all(|c| c.is_ascii_digit()));
    ok.then_some(p)
}

/// Undo one add, if `batch` is one: restore the saved copy, but only if the file is still exactly what Hestia wrote.
/// `None` means the batch is not a Steam batch (the caller looks elsewhere). Anything else is a report.
pub fn undo(stream: &Path, batch: &str, running: &dyn Fn() -> bool, now: DateTime<Utc>) -> Result<Option<UndoReport>> {
    let text = fs::read_to_string(stream.join(JOURNAL)).unwrap_or_default();
    let lines: Vec<Value> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let Some(v) = lines.iter().find(|v| v["kind"] == "steam_shortcut" && v["batch"].as_str() == Some(batch)) else { return Ok(None) };
    let mut report = UndoReport::default();
    let skip = |why: &str, r: &mut UndoReport| r.skipped.push(("Steam".to_string(), why.to_string()));
    if lines.iter().any(|u| u["kind"] == "steam_removed" && u["of"].as_str() == Some(batch)) {
        skip("this was already taken out of Steam", &mut report);
        return Ok(Some(report));
    }
    if running() {
        skip("Close Steam first, then undo", &mut report);
        return Ok(Some(report));
    }
    let Some(vdf) = v["file"].as_str().and_then(vdf_path_ok) else {
        skip("the saved record does not point at a Steam shortcuts file", &mut report);
        return Ok(Some(report));
    };
    let config = vdf.parent().unwrap_or(Path::new("/"));
    if !fs::symlink_metadata(config).is_ok_and(|m| m.file_type().is_dir()) || !fs::symlink_metadata(&vdf).is_ok_and(|m| m.file_type().is_file()) {
        skip("Steam's shortcuts file is not where it was", &mut report);
        return Ok(Some(report));
    }
    let current = fs::read(&vdf).context("could not read Steam's shortcuts file")?;
    if v["after"].as_str() != Some(sha(&current).as_str()) {
        skip("Steam has changed its shortcuts file since, so Hestia left it alone. You can remove the game in Steam", &mut report);
        return Ok(Some(report));
    }
    match (v["backup"].as_str(), v["before"].as_str()) {
        (Some(name), Some(before)) if is_backup_name(name) => {
            let saved = fs::read(config.join(BACKUP_DIR).join(name)).ok().filter(|b| sha(b) == before);
            let Some(saved) = saved else {
                skip("the saved copy of Steam's file is gone or changed, so Hestia left it alone. You can remove the game in Steam", &mut report);
                return Ok(Some(report));
            };
            write_atomic(&vdf, &saved, None)?;
        }
        (None, None) => fs::remove_file(&vdf)?,
        _ => {
            skip("the saved record is incomplete", &mut report);
            return Ok(Some(report));
        }
    }
    report.restored = 1;
    journal_append(stream, &json!({"batch": new_batch(now), "kind": "steam_removed", "of": batch, "name": v["name"]}))?;
    Ok(Some(report))
}

// ---- command line -----------------------------------------------------------------------------------------------------

/// `lifestream steam add-shortcut`: one JSON line, `added` or `failed` (exit code 1).
pub fn cmd_add(name: &str, exe: &Path, start_dir: Option<&Path>, launch_options: Option<&str>, steam_dir: Option<&Path>, stream: &Path) -> Result<()> {
    let home = crate::home()?;
    let env = Env { home: &home, stream, steam_dir, running: &steam_running, now: Utc::now(), before_swap: None };
    let mut out = std::io::stdout();
    match add_shortcut(&env, &Shortcut { name, exe, start_dir, launch_options }) {
        Ok(a) => {
            crate::auth::emit(&mut out, json!({"event": "added", "name": a.name, "appid": a.appid, "game_id": game_id(a.appid).to_string(), "batch": a.batch}));
            Ok(())
        }
        Err(e) => {
            let (kind, msg) = match e.downcast_ref::<Refused>() {
                Some(r) => ("refused", r.0.clone()),
                None => ("other", format!("{e:#}")),
            };
            crate::auth::emit(&mut out, json!({"event": "failed", "kind": kind, "message": msg}));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
#[path = "steam_tests.rs"]
mod tests;
