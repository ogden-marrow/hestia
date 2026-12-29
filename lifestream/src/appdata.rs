//! The folders an uninstall may touch, and the only two ways it touches them: a move to the freedesktop Trash
//! (restorable) or, for a cache, deleting it. Everything here errs on the side of leaving a folder alone: a folder is
//! removed only when nothing about it says otherwise, and no link is ever followed.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

/// Entries looked at in one folder before giving up: a folder that could not be checked whole is left alone.
const WALK_CAP: usize = 500_000;

/// Where per-app folders may be. A folder that is not a direct child of one of these is never removed.
pub const BASES: &[&str] = &[".config", ".local/share", ".cache", ".local/state", ".var/app", "snap", ".snap/data"];

/// Names many applications (or the system, or Hestia) keep things under. Never removed, whatever the app is called.
const SHARED_NAMES: &[&str] = &[
    "applications", "autostart", "backgrounds", "dbus-1", "dconf", "environment.d", "evolution", "flatpak", "fontconfig", "fonts",
    "gnome", "gnome-session", "gnome-shell", "goa-1.0", "google", "gtk-2.0", "gtk-3.0", "gtk-4.0", "gvfs-metadata", "hestia", "ibus",
    "icons", "jetbrains", "kde", "keyrings", "lifestream", "menus", "microsoft", "mime", "mozilla", "pipewire", "pki", "pulse",
    "sounds", "steam", "systemd", "themes", "thumbnails", "trash", "xdg-desktop-portal",
];

const SAVE_DIRS: &[&str] = &["save", "saves", "saved", "savegames", "savedgames", "saved games", "savedata", "save_data"];

/// What a folder check needs to know about this computer.
pub struct World<'a> {
    pub home: &'a Path,
    /// where the Trash is (`$XDG_DATA_HOME` or `~/.local/share`)
    pub data_home: &'a Path,
    /// the home repository: never removed, nor any folder that holds it
    pub home_repo: Option<&'a Path>,
    /// mount points, from /proc/self/mountinfo
    pub mounts: &'a [PathBuf],
}

/// The person's own folders (Documents, Pictures, ...): the usual names and whatever `user-dirs.dirs` says they are.
pub fn user_dirs(home: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos", "Templates", "Public"].iter().map(|d| home.join(d)).collect();
    for l in fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default().lines() {
        let Some((k, v)) = l.trim().split_once('=') else { continue };
        if !(k.starts_with("XDG_") && k.ends_with("_DIR")) {
            continue;
        }
        let v = v.trim().trim_matches('"');
        let p = match v.strip_prefix("$HOME/") {
            Some(rest) => home.join(rest),
            None if Path::new(v).is_absolute() => PathBuf::from(v),
            None => continue,
        };
        // "$HOME/" means "I do not have this folder", not "my whole home folder is my documents"
        if p.components().collect::<PathBuf>() != home {
            out.push(p.components().collect());
        }
    }
    out
}

/// May this path, by its name and place alone, ever be removed? `None` means yes; otherwise why not.
pub fn forbidden(w: &World, path: &Path) -> Option<&'static str> {
    let Ok(rel) = path.strip_prefix(w.home) else { return Some("it is outside your home folder") };
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Some("it is not a plain folder path");
    }
    let base_ok = path.parent().is_some_and(|p| BASES.iter().any(|b| p == w.home.join(b)));
    if !base_ok || BASES.iter().any(|b| path == w.home.join(b)) {
        return Some("it is not an application's own folder");
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if SHARED_NAMES.contains(&name.as_str()) || name.starts_with('.') {
        return Some("other programs use this folder too");
    }
    if user_dirs(w.home).iter().any(|d| path.starts_with(d) || d.starts_with(path)) {
        return Some("it is one of your own folders");
    }
    if w.home_repo.is_some_and(|r| path.starts_with(r) || r.starts_with(path)) {
        return Some("it holds your home repository");
    }
    None
}

/// Is any part of `path` below the home folder a link?
pub fn through_a_link(home: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(home) else { return true };
    let mut cur = home.to_path_buf();
    rel.components().any(|c| {
        cur.push(c);
        fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink())
    })
}

#[derive(Debug, Default)]
pub struct Look {
    pub bytes: u64,
    pub complete: bool,
    /// (device, inode) of the folder itself
    pub identity: (u64, u64),
    pub saves: bool,
    /// why it must be left alone, if it must
    pub keep: Option<&'static str>,
}

/// Look through a folder without following any link: how big it is, and whether anything about it says to leave it.
pub fn look(w: &World, path: &Path) -> Look {
    let mut l = Look { complete: true, keep: forbidden(w, path), ..Default::default() };
    let Ok(top) = fs::symlink_metadata(path) else {
        l.complete = false;
        l.keep = l.keep.or(Some("it could not be read"));
        return l;
    };
    l.identity = (top.dev(), top.ino());
    if through_a_link(w.home, path) {
        l.keep = l.keep.or(Some("it is a link, or is reached through one, and links are not followed"));
        return l;
    }
    if !top.is_dir() {
        l.keep = l.keep.or(Some("it is not a folder"));
        return l;
    }
    let home_dev = fs::metadata(w.home).map(|m| m.dev()).ok();
    let trash_dev = fs::metadata(w.data_home).map(|m| m.dev()).ok();
    if Some(top.dev()) != home_dev || trash_dev.is_some_and(|d| d != top.dev()) || w.mounts.iter().any(|m| m.starts_with(path)) {
        l.keep = l.keep.or(Some("it is on, or holds, another disk"));
        return l;
    }
    let own: Vec<String> = user_dirs(w.home).iter().filter_map(|d| d.file_name().map(|n| n.to_string_lossy().to_lowercase())).collect();
    let mut stack = vec![(path.to_path_buf(), 1usize)];
    let mut seen = 0usize;
    let (mut games, mut documents, mut repo) = (false, false, false);
    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            l.complete = false;
            continue;
        };
        for e in rd {
            seen += 1;
            if seen > WALK_CAP {
                stack.clear();
                l.complete = false;
                break;
            }
            let Ok(e) = e else {
                l.complete = false;
                continue;
            };
            let Ok(m) = fs::symlink_metadata(e.path()) else {
                l.complete = false;
                continue;
            };
            let name = e.file_name().to_string_lossy().to_lowercase();
            if depth == 1 && name == ".git" {
                repo = true;
            }
            if m.is_dir() {
                if m.dev() != top.dev() {
                    l.keep = l.keep.or(Some("it is on, or holds, another disk"));
                    continue;
                }
                games |= name == "steamapps";
                l.saves |= SAVE_DIRS.contains(&name.as_str());
                if depth <= 3 && own.contains(&name) && fs::read_dir(e.path()).is_ok_and(|r| r.flatten().any(|x| x.file_type().is_ok_and(|t| !t.is_symlink()))) {
                    documents = true;
                }
                stack.push((e.path(), depth + 1));
            } else if m.is_file() {
                l.bytes += m.len();
                l.saves |= name.ends_with(".sav") || name.ends_with(".save");
            }
        }
    }
    let why = if games {
        Some("it holds installed games and their saves")
    } else if documents {
        Some("it holds a folder of your own files")
    } else if repo {
        Some("it is a project under version control")
    } else if !l.complete {
        Some("Hestia could not look through all of it")
    } else {
        None
    };
    l.keep = l.keep.or(why);
    l
}

/// One thing Hestia put in the Trash, as recorded in the journal.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Trashed {
    /// its name under `Trash/files`
    pub name: String,
    /// where it was
    pub original: String,
    /// the `DeletionDate` written beside it
    pub at: String,
}

/// The path as a `.trashinfo` file writes it.
fn encode(p: &Path) -> String {
    p.as_os_str()
        .as_bytes()
        .iter()
        .map(|&b| if b.is_ascii_alphanumeric() || b"-_.~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// `Trash/files` and `Trash/info`, made if missing; refused if any of the three is a link.
fn trash_dirs(data_home: &Path, make: bool) -> Result<(PathBuf, PathBuf)> {
    let trash = data_home.join("Trash");
    let (files, info) = (trash.join("files"), trash.join("info"));
    for d in [&trash, &files, &info] {
        if make && fs::symlink_metadata(d).is_err() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(d).context("could not make the Trash folder")?;
        }
        if !fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_dir()) {
            bail!("the Trash is not a plain folder, so nothing was put in it");
        }
    }
    Ok((files, info))
}

/// Move `src` to the Trash, recorded as having been at `original`. A rename only: never a copy and delete, so a link is
/// moved as a link and nothing is half moved.
pub fn trash(data_home: &Path, src: &Path, original: &Path, now: DateTime<Utc>) -> Result<Trashed> {
    let (files, info) = trash_dirs(data_home, true)?;
    let base = original.file_name().context("nothing to move")?.to_string_lossy().into_owned();
    let at = now.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S").to_string();
    for n in 1..1000 {
        let name = if n == 1 { base.clone() } else { format!("{base}.{n}") };
        if fs::symlink_metadata(files.join(&name)).is_ok() {
            continue;
        }
        let note = info.join(format!("{name}.trashinfo"));
        let mut f = match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&note) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("could not write to the Trash"),
        };
        let moved = f.write_all(format!("[Trash Info]\nPath={}\nDeletionDate={at}\n", encode(original)).as_bytes()).and_then(|()| fs::rename(src, files.join(&name)));
        if let Err(e) = moved {
            let _ = fs::remove_file(&note);
            return Err(e).context("could not move it to the Trash");
        }
        return Ok(Trashed { name, original: original.to_string_lossy().into_owned(), at });
    }
    bail!("the Trash already holds too many things with that name")
}

/// Delete for good one thing this module put in the Trash, only if its note still says it is that thing.
pub fn empty_one(w: &World, t: &Trashed) -> Result<()> {
    let (files, info) = trash_dirs(w.data_home, false)?;
    let mut parts = Path::new(&t.name).components();
    if !matches!((parts.next(), parts.next()), (Some(Component::Normal(_)), None)) || !Path::new(&t.original).starts_with(w.home) {
        bail!("the record is not one Hestia wrote");
    }
    let note = info.join(format!("{}.trashinfo", t.name));
    let text = fs::read_to_string(&note).context("it is no longer in the Trash")?;
    let says = |line: String| text.lines().any(|l| l == line);
    if !says(format!("Path={}", encode(Path::new(&t.original)))) || !says(format!("DeletionDate={}", t.at)) {
        bail!("something else is in the Trash under that name now");
    }
    let item = files.join(&t.name);
    if w.mounts.iter().any(|m| m.starts_with(&item)) {
        bail!("another disk is attached inside it");
    }
    match fs::symlink_metadata(&item) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(&item)?,
        Ok(_) => fs::remove_file(&item)?,
        Err(e) => return Err(e).context("it is no longer in the Trash"),
    }
    fs::remove_file(&note)?;
    Ok(())
}

/// The mount points in `/proc/self/mountinfo` text (the fifth field, with its octal escapes).
pub fn mount_points(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|m| PathBuf::from(m.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\")))
        .collect()
}
