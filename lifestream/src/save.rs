//! "Your files" (#362, slice 3): `lifestream files save` keeps everything of the person's that would be lost with this drive
//! in their private home repository. A dry run unless `--yes`. `lifestream files setup` is run once before it.
//!
//!  * Small text files (code, documents) are committed as they are under `files/<path from home>`.
//!  * Everything else is encrypted on this computer and attached to releases of the same repository, in pieces: larger and
//!    binary files, what looks like it holds a secret or something private, and AI chat transcripts.
//!  * A repository with a remote is not copied: only what the remote lacks (`unsent.rs`).
//!  * `manifest/files/<computer>.jsonl` says where each file is.
//!
//! Rules enforced here:
//!  * Never sent, encrypted or not: sign-in stores and keyrings, browser profiles, SSH and GPG key folders, Hestia's own
//!    data, what the person marked `sensitive = true`, build output, and what can be downloaded again (how to get it is
//!    written down instead) (`worth.rs`).
//!  * Secrets and chats are never a plain file in git, and their contents are in no list, message or log.
//!  * What is looked at is what is sent: a file that changed between the look and the sending is left for next time.
//!  * Before every upload and push, GitHub confirms the repository is private and the signed-in person's own.
//!  * Saving needs only the public half of the recovery key; the passphrase is asked only to set up and to restore.
//!  * Nothing of the person's is changed or removed. Under `files/` only Hestia's own unedited copies are replaced.

use crate::auth::{emit, whoami, Endpoints};
use crate::passphrase::{self, Ask};
use crate::push::{self, Work};
use crate::unsent::{self, Look as Repository, Unsaved};
pub use crate::vault::PIECE;
use crate::vault::{self, hex, http, sha256, FileEntry, HistoryEntry, Hub, Index, Key, Part, PieceEntry, PieceWriter, Repo, COPIES, INDEX_DIR, KEY_FILE, PUBLIC_FILE};
use crate::saves;
use crate::scratch::Scratch;
use crate::worth::{self, Left};
use crate::files::{From, Kind};
use crate::{coverage, files, reposize, secrets};
use age::secrecy::ExposeSecret;
use anyhow::{anyhow, bail, Context, Result};
use rayon::prelude::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const SIGN_IN: &str = "it holds a sign-in";
/// Text files up to this size go into the repository as they are.
const TEXT_MAX: u64 = 1 << 20;
const CHUNK: usize = 1 << 20;
/// Text files per commit (each commit carries the whole list, so not too often).
const BATCH: usize = 5000;
/// Lines of one kind printed before the rest are only counted.
const SHOWN: usize = 200;
const SET_UP_FIRST: &str = "Run `lifestream files setup` first: it chooses the passphrase that protects your files. Nothing has been sent.";

/// Where GitHub and git are, who may use them, and what a test replaces.
pub struct Ctx<'a> {
    pub token: &'a str,
    pub ep: &'a Endpoints,
    pub git_base: &'a str,
    /// the program git asks for the token
    pub exe: &'a Path,
    /// `<share>/hestia`
    pub data: &'a Path,
    /// who types the passphrase
    pub ask: &'a dyn Ask,
    /// how much work one guess at the passphrase takes
    pub work_factor: u8,
    /// this computer's name
    pub machine: &'a str,
    /// plaintext bytes per piece
    pub piece: u64,
    /// the watcher's lock: held while the home repository is committed to and pushed
    pub lock: &'a Path,
}

/// This computer's name, as the index is filed under it.
pub fn machine_name() -> String {
    Some(crate::machine::slug(&crate::machine::probe("").name)).filter(|n| !n.is_empty()).unwrap_or_else(|| "this-computer".into())
}

// ---- what there is to save ---------------------------------------------------------------------------------------

struct Source {
    rel: String,
    size: u64,
    /// nanoseconds
    mtime: i64,
    exec: bool,
    /// a chat transcript by where it was found
    chat: bool,
    /// part of a repository that has its own place: never moved to the chats
    stays: bool,
    /// a saved game or a game's settings: only ever sent encrypted
    save: bool,
    /// a change in a repository that is otherwise cloned again
    repo: Option<String>,
}

struct Gathered {
    sources: Vec<Source>,
    /// repositories with something their remote lacks
    repos: Vec<(String, Unsaved)>,
    /// not saved because it can be got again
    again: BTreeMap<String, Left>,
    /// never sent, and why
    refused: BTreeMap<String, &'static str>,
    /// folders and repositories that could not be read: what was saved from them before is left as it is
    unread: Vec<String>,
    unreadable_names: u64,
    /// Steam libraries whose saves are out of reach
    outside: Vec<String>,
}

fn split0(b: &[u8]) -> impl Iterator<Item = String> + '_ {
    b.split(|x| *x == 0).filter(|p| !p.is_empty()).filter_map(|p| std::str::from_utf8(p).ok().map(str::to_string))
}

/// Leave out what a `.gitignore` in a folder without git names. Git itself decides, in a scratch repository elsewhere.
/// What holds secrets or chats stays: nothing else has it.
fn unignored(home: &Path, loose: Vec<String>) -> Result<Vec<String>> {
    let mut by_top: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut out = Vec::new();
    for rel in loose {
        match rel.split_once('/') {
            Some((top, _)) => by_top.entry(top.to_string()).or_default().push(rel),
            None => out.push(rel),
        }
    }
    for (top, rels) in by_top {
        if !rels.iter().any(|r| r.ends_with("/.gitignore")) {
            out.extend(rels);
            continue;
        }
        let folder = Scratch::new("ignore")?;
        let scratch = folder.path();
        let kept = (|| -> Result<HashSet<String>> {
            let mut init = vault::plain_git();
            init.arg("--git-dir").arg(scratch).args(["init", "-q", "--bare", "--template="]);
            vault::run(init, b"")?;
            let dir = home.join(&top);
            let mut c = vault::plain_git();
            c.arg("-C").arg(&dir).arg("--git-dir").arg(scratch).arg("--work-tree").arg(&dir).args(["-c", "core.bare=false", "ls-files", "-z", "--others", "--exclude-standard"]);
            Ok(split0(&vault::run(c, b"")?).map(|p| format!("{top}/{p}")).collect())
        })();
        let kept = kept?;
        out.extend(rels.into_iter().filter(|r| kept.contains(r) || crate::looks_secret(r.rsplit('/').next().unwrap_or(r)) || worth::is_chat(r, b"")));
    }
    Ok(out)
}

/// A plain file really at this place: no link is followed, and no other drive entered.
fn source(home: &Path, dev: u64, rel: &str) -> Option<Source> {
    let full = home.join(rel);
    let m = fs::symlink_metadata(&full).ok()?;
    let straight = fs::canonicalize(full.parent()?).ok()? == full.parent()?;
    (m.is_file() && m.dev() == dev && straight).then(|| Source { rel: rel.to_string(), size: m.len(), mtime: m.mtime().saturating_mul(1_000_000_000).saturating_add(m.mtime_nsec()), exec: m.mode() & 0o111 != 0, chat: false, stays: false, save: false, repo: None })
}

/// The files of the home repository that git does not already keep there.
fn home_files(home: &Path, rel: &str, unreadable_names: &mut u64) -> Result<(Vec<String>, unsent::Untracked)> {
    let mut c = push::theirs(&home.join(rel));
    c.args(["ls-files", "-z", "-m"]);
    let tracked = vault::run(c, b"").with_context(|| format!("git cannot read {rel}"))?;
    let mut loose = unsent::untracked(home, rel, unreadable_names)?;
    // its own parts are Hestia's to keep
    let own = |p: &str| ["files/", "machines/", "applications/", "manifest/files/", "hestia/"].iter().any(|o| p.starts_with(o));
    loose.files.retain(|p| !own(p));
    loose.chats.retain(|p| !own(p));
    loose.again.retain(|(p, _, _)| !own(p));
    Ok((split0(&tracked).filter(|p| !own(p)).collect(), loose))
}

/// `home` is canonical. `scratch` is a folder that does not matter, for git's workings.
fn gather(home: &Path, me: Option<&str>, scratch: &Path) -> Result<Gathered> {
    let mine = files::own_rules(home)?;
    // a hidden folder is never restored into, so keeping one would be a promise that cannot be kept
    let keep: Vec<String> = files::keep_rules(home)?.into_iter().filter(|k| !k.starts_with('.')).collect();
    let kept = |rel: &str| coverage::covered_by(&keep, rel);
    let listing = files::listing(home, me)?;
    let home_repo = files::home_repo_rel(home);
    let mut g = Gathered { sources: vec![], repos: vec![], again: BTreeMap::new(), refused: BTreeMap::new(), unread: listing.unread, unreadable_names: listing.unreadable_names, outside: saves::outside_libraries(home) };
    for (rel, _) in listing.withheld {
        g.refused.insert(rel.clone(), worth::never(&rel, &mine).unwrap_or(worth::PRIVATE));
    }
    let mut loose = listing.files;
    // path to (a chat, stays in its repository)
    let mut rels: BTreeMap<String, (bool, bool)> = BTreeMap::new();
    let left = |bytes: u64, how: String| Left { bytes, how };
    let mut repos: Vec<(String, u64, bool)> = Vec::new();
    for item in listing.items {
        let path = item.path;
        match (item.from, item.kind) {
            (From::Repo, _) if home_repo.as_deref() == Some(&path) => {
                let (tracked, loose) = home_files(home, &path, &mut g.unreadable_names)?;
                rels.extend(tracked.into_iter().chain(loose.files).map(|p| (format!("{path}/{p}"), (false, false))));
                rels.extend(loose.chats.into_iter().map(|p| (format!("{path}/{p}"), (true, false))));
                g.again.extend(loose.again.into_iter().map(|(p, size, how)| (format!("{path}/{p}"), left(size, how))));
            }
            (From::Repo, _) => {
                let overlaps = keep.iter().any(|k| coverage::covered_by(std::slice::from_ref(&path), k) || coverage::covered_by(std::slice::from_ref(k), &path));
                repos.push((path, item.bytes, overlaps));
            }
            (From::File(_), Kind::Download) => {
                g.again.insert(path, left(item.bytes, item.why));
            }
            // a folder named like a release that holds sources may be the person's own: when unsure it is saved
            (From::Unpacked, Kind::Download) if worth::own_project(home, &path) => loose.extend(worth::files_under(home, &path, &mine)),
            (From::Unpacked | From::Store, Kind::Download) => {
                let (theirs, bytes) = match item.from {
                    // what Steam installed: the game's own files are not the person's, whatever their type
                    From::Store => worth::theirs_in_games(home, &path, &mine, &kept),
                    _ => worth::theirs_in(home, &path, &mine, &kept),
                };
                loose.extend(theirs);
                g.again.insert(path, left(bytes, item.why));
            }
            _ => {}
        }
    }
    // git is asked about several repositories at once: most of the time is spent waiting for it
    let looked: Vec<_> = repos.par_iter().enumerate().map(|(i, (path, _, overlaps))| {
        let scratch = scratch.join(i.to_string());
        let answer = unsent::look(home, path, me, &mine, &scratch, *overlaps);
        let _ = fs::remove_dir_all(&scratch);
        answer
    }).collect();
    for ((path, bytes, _), answer) in repos.into_iter().zip(looked) {
        // one repository git cannot read does not stop the rest
        match answer {
            Ok(Repository::Clean { url, again, chats }) => {
                rels.extend(chats.into_iter().map(|p| (format!("{path}/{p}"), (true, false))));
                g.again.extend(again.into_iter().map(|(p, size, how)| (format!("{path}/{p}"), left(size, how))));
                g.again.insert(path, left(bytes, format!("git clone {url}")));
            }
            Ok(Repository::Save(u)) => {
                g.unreadable_names += u.unreadable_names;
                g.again.extend(u.again.iter().map(|(p, size, how)| (format!("{path}/{p}"), left(*size, how.clone()))));
                g.repos.push((path, *u));
            }
            Err(_) => g.unread.push(path),
        }
    }
    let (loose, downloads) = worth::sort_out(home, unignored(home, loose)?, &kept);
    g.again.extend(downloads);
    for rel in loose {
        rels.entry(rel).or_insert((false, false));
    }
    // saved games: those in hidden folders, and those of Wine prefixes and Steam in plain sight
    let (hidden, unread) = saves::hidden(home, &mine);
    g.unread.extend(unread);
    let games: BTreeSet<String> = hidden.into_iter().chain(listing.saves).collect();
    g.again.extend(listing.rebuilt.into_iter().map(|(p, size)| (p, left(size, "Only its saves and settings are kept: Steam or Wine makes the rest again".into()))));
    for rel in &games {
        rels.entry(rel.clone()).or_insert((false, false));
    }
    let (chats, unread) = worth::assistant_chats(home, &mine);
    g.unread.extend(unread);
    rels.extend(chats.into_iter().map(|c| (c, (true, false))));
    // what the person said to keep, however it looked
    for k in &keep {
        for rel in worth::files_under(home, k, &mine) {
            rels.entry(rel).or_insert((false, false));
        }
    }
    g.again.retain(|p, how| !kept(p) && worth::never(p, &mine).is_none() && secrets::scan(how.how.as_bytes()).is_empty());

    let mut partial: Vec<&str> = Vec::new();
    for (root, u) in &g.repos {
        if u.url.is_some() {
            partial.push(root);
        }
        rels.extend(u.files.iter().map(|p| (format!("{root}/{p}"), (false, true))));
        rels.extend(u.chats.iter().map(|p| (format!("{root}/{p}"), (true, false))));
    }
    let dev = fs::metadata(home)?.dev();
    for (rel, (chat, stays)) in rels {
        if let Some(why) = worth::never(&rel, &mine) {
            g.refused.insert(rel, why);
        } else if let Some(mut s) = source(home, dev, &rel) {
            (s.chat, s.stays) = (chat, stays);
            s.save = !chat && (games.contains(&rel) || saves::save_file(&rel) || saves::prefix_of(&rel).is_some());
            // a game's file is never taken for a chat and restored elsewhere
            s.stays |= s.save;
            // a game's settings can hold a launcher's sign-in, which is never taken
            if games.contains(&rel) && s.size <= TEXT_MAX && fs::read(home.join(&rel)).is_ok_and(|t| !t.contains(&0) && saves::holds_sign_in(&t)) {
                g.refused.insert(rel, SIGN_IN);
                continue;
            }
            // the deepest repository it is inside
            s.repo = partial.iter().filter(|r| !chat && rel.strip_prefix(**r).is_some_and(|x| x.starts_with('/'))).max_by_key(|r| r.len()).map(|r| r.to_string());
            g.sources.push(s);
        }
    }
    g.repos.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(g)
}

// ---- looking at one file -----------------------------------------------------------------------------------------

/// Reads a file in chunks, remembering each chunk's hash, so the sending can check it sends what was looked at.
struct Chunks {
    file: std::io::Take<fs::File>,
    buf: Vec<u8>,
    at: usize,
    hashes: Vec<[u8; 32]>,
    total: Sha256,
    len: u64,
    head: Vec<u8>,
}

fn fill(r: &mut impl Read, buf: &mut Vec<u8>, n: usize) -> std::io::Result<()> {
    buf.clear();
    r.take(n as u64).read_to_end(buf)?;
    Ok(())
}

impl Read for Chunks {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buf.len() {
            fill(&mut self.file, &mut self.buf, CHUNK)?;
            self.at = 0;
            if self.buf.is_empty() {
                return Ok(0);
            }
            self.hashes.push(Sha256::digest(&self.buf).into());
            self.total.update(&self.buf);
            self.len += self.buf.len() as u64;
            if self.head.is_empty() {
                self.head = self.buf.clone();
            }
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

struct Look {
    sha: String,
    hashes: Vec<[u8; 32]>,
    /// the first chunk: the whole of a small file
    head: Vec<u8>,
    /// the scanner found a secret in it (only small files are scanned: the others are only ever sent encrypted)
    secret: bool,
}

impl Look {
    /// Small and readable as text: kept in the repository as it is.
    fn text(&self, size: u64) -> bool {
        size <= TEXT_MAX && !self.head.contains(&0) && std::str::from_utf8(&self.head).is_ok()
    }

    /// May this small text file lie readable in the repository?
    fn may_be_plain(&self, s: &Source, chat: bool) -> bool {
        self.text(s.size) && !chat && !s.save && !self.secret && !worth::private_looking(&s.rel) && !worth::says_password(&s.rel, &self.head)
    }
}

fn look(home: &Path, s: &Source) -> Result<Look> {
    let file = fs::File::open(home.join(&s.rel)).context("it could not be read")?;
    let mut c = Chunks { file: file.take(s.size), buf: vec![], at: 0, hashes: vec![], total: Sha256::new(), len: 0, head: vec![] };
    let secret = if s.size <= TEXT_MAX {
        !secrets::scan_reader_named(&s.rel, BufReader::new(&mut c)).context("it could not be read")?.is_empty()
    } else {
        std::io::copy(&mut c, &mut std::io::sink()).context("it could not be read")?;
        false
    };
    if c.len != s.size {
        bail!("it changed while it was being read");
    }
    Ok(Look { sha: hex(&c.total.finalize()), hashes: c.hashes, head: c.head, secret })
}

fn unchanged(old: &FileEntry, s: &Source) -> bool {
    old.gone.is_none() && old.size == s.size && old.mtime == s.mtime && old.exec == s.exec
}

/// How many more bytes of plain files the repository takes before it is no longer comfortably inside its budget.
fn room(home: &Path, repo: &Path) -> u64 {
    let settings = fs::read_to_string(home.join(".config/hestia/settings")).unwrap_or_default();
    let budget = reposize::budget_bytes_in(&settings);
    (budget / 4 * 3).saturating_sub(reposize::measure(repo, budget).map_or(0, |s| s.bytes))
}

// ---- the dry run -------------------------------------------------------------------------------------------------

fn report(out: &mut dyn Write, event: &str, lines: impl ExactSizeIterator<Item = Value>) {
    let n = lines.len();
    lines.take(SHOWN).for_each(|v| emit(out, v));
    if n > SHOWN {
        emit(out, json!({"event": event, "more": n - SHOWN, "message": format!("And {} more.", n - SHOWN)}));
    }
}

fn say_refused(out: &mut dyn Write, refused: &BTreeMap<String, &'static str>) {
    let each: Vec<_> = refused.iter().collect();
    report(out, "refused", each.into_iter().map(|(p, why)| {
        let p = push::shown(p);
        json!({"event": "refused", "path": p, "why": why, "message": format!("{p} is not sent: {why}.")})
    }));
}

fn readable_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{} KB", b / 1_000),
        b => format!("{b} bytes"),
    }
}

/// What is left out because it can be got again, biggest first.
fn biggest_first(again: &BTreeMap<String, Left>) -> Vec<(&String, &Left)> {
    let mut all: Vec<_> = again.iter().collect();
    all.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then(a.0.cmp(b.0)));
    all
}

/// What `--yes` would do. No network, and nothing is created, here or on GitHub, but the list when one is asked for:
/// a new file naming everything that would be sent, and everything that would not.
pub fn dry_run(out: &mut dyn Write, home: &Path, me: Option<&str>, list: Option<&Path>) -> Result<()> {
    let home = fs::canonicalize(home).context("cannot find the home folder")?;
    // said before the long look, not after it
    let unusable = |p: &Path| format!("cannot make the list {} (a file that is there is not written over)", p.display());
    if let Some(p) = list {
        if fs::symlink_metadata(p).is_ok() || !p.parent().is_none_or(|d| d.as_os_str().is_empty() || d.is_dir()) {
            bail!(unusable(p));
        }
    }
    let g = {
        let scratch = Scratch::new("look")?;
        gather(&home, me, &scratch.path().join("repo"))
    }?;
    // made after the look, so that it does not list itself
    let mut listed = match list {
        Some(p) => Some((p, std::io::BufWriter::new(fs::File::options().write(true).create_new(true).mode(0o600).open(p).with_context(|| unusable(p))?))),
        None => None,
    };
    let dir = files::home_repo(&home);
    let repo = Repo(dir.clone());
    let there = dir.join(".git").exists();
    let set_up = there && repo.committed(PUBLIC_FILE)?.is_some();
    let mut saved = if there { repo.indexes()? } else { BTreeMap::new() };
    let index = saved.remove(&machine_name()).unwrap_or_default();
    let mut left = room(&home, &dir);
    let old = |s: &Source| index.files.get(&s.rel).is_some_and(|old| unchanged(old, s));
    // small files are looked at; large ones only when they are sent
    let looks: Vec<Option<Look>> = g.sources.par_iter().map(|s| (s.size <= TEXT_MAX && !old(s)).then(|| look(&home, s).ok()).flatten()).collect();
    // by top folder: (plain files, their bytes, encrypted files, their bytes)
    let mut tops: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
    let (mut same, mut chats, mut chat_bytes) = (0, 0u64, 0u64);
    let mut each = |how: &str, size: u64, path: &str, more: &str| -> std::io::Result<()> {
        let Some((_, w)) = listed.as_mut() else { return Ok(()) };
        let path = path.replace(['\t', '\n', '\r'], " ");
        writeln!(w, "{how}\t{size}\t{path}{}{}", if more.is_empty() { "" } else { "\t" }, more.replace(['\t', '\n', '\r'], " "))
    };
    for (s, l) in g.sources.iter().zip(&looks) {
        if old(s) {
            same += 1;
            each("already saved", s.size, &s.rel, "")?;
            continue;
        }
        let (mut plain, mut chat) = (false, s.chat || (!s.stays && worth::is_chat(&s.rel, b"")));
        if let Some(l) = l {
            chat |= !s.stays && worth::is_chat(&s.rel, &l.head);
            plain = l.may_be_plain(s, chat) && s.size <= left;
        }
        if chat {
            chats += 1;
            chat_bytes += s.size;
            each("chat, encrypted", s.size, &s.rel, "")?;
            continue;
        }
        // saved games are counted together, wherever their hidden folders are
        let top = match s.save && s.rel.starts_with('.') {
            true => GAMES,
            false => s.rel.split('/').next().unwrap_or(&s.rel),
        };
        let t = tops.entry(top).or_default();
        let at = if plain { 0 } else { 2 };
        t[at] += 1;
        t[at + 1] += s.size;
        if plain {
            left -= s.size;
        }
        each(if plain { "as it is" } else { "encrypted" }, s.size, &s.rel, "")?;
    }
    let mut sum = [0u64; 4];
    for (top, t) in &tops {
        sum.iter_mut().zip(t).for_each(|(a, b)| *a += b);
        let p = push::shown(top);
        let message = format!("{p}: {} files ({}) as they are into the home repository, {} files ({}) encrypted.", t[0], readable_size(t[1]), t[2], readable_size(t[3]));
        emit(out, json!({"event": "would_save", "path": p, "repository": t[0], "repository_bytes": t[1], "encrypted": t[2], "encrypted_bytes": t[3], "message": message}));
    }
    if chats > 0 {
        emit(out, json!({"event": "would_save_chats", "files": chats, "bytes": chat_bytes, "message": format!("AI chats: {chats} files ({}), encrypted.", readable_size(chat_bytes))}));
    }
    for (path, u) in &g.repos {
        let p = push::shown(path);
        let bytes: u64 = u.files.iter().filter_map(|f| fs::symlink_metadata(home.join(path).join(f)).ok()).map(|m| m.len()).sum();
        let refs = u.refs.branches.len() + u.refs.tags.len() + u.refs.stashes.len();
        let message = match &u.url {
            None => format!("{p} has no remote, so it is saved whole ({} of files), its history encrypted.", readable_size(bytes)),
            Some(url) => format!("{p}: only what its remote lacks ({} changed or new files ({}), {} deleted, {refs} branches, tags or stashes); the rest comes from {url}.",
                u.files.len(), readable_size(bytes), u.deleted.len()),
        };
        let names: Vec<&str> = u.refs.branches.iter().chain(&u.refs.tags).map(|(n, _)| n.as_str()).collect();
        each("history, encrypted", 0, path, &names.join(" "))?;
        emit(out, json!({"event": "would_save_history", "path": p, "clone": u.url, "changed": u.files.len(), "changed_bytes": bytes, "deleted": u.deleted.len(), "message": message}));
    }
    let bytes: u64 = g.again.values().map(|l| l.bytes).sum();
    for (p, l) in biggest_first(&g.again) {
        each("not saved", l.bytes, p, &l.how)?;
    }
    for (p, why) in &g.refused {
        each("never sent", 0, p, why)?;
    }
    for p in &g.unread {
        each("could not be read", 0, p, "")?;
    }
    report(out, "again", biggest_first(&g.again).into_iter().map(|(p, l)| {
        json!({"event": "again", "path": p, "bytes": l.bytes, "how": l.how, "message": format!("{p} ({}) is not saved: {}.", readable_size(l.bytes), l.how)})
    }));
    say_refused(out, &g.refused);
    say_unread(out, &g.unread);
    say_outside(out, &g.outside);
    if let Some((p, mut w)) = listed {
        w.flush().context("the list could not be written")?;
        emit(out, json!({"event": "listed", "file": p.display().to_string(), "message": format!("Every file is listed in {}.", p.display())}));
    }
    let next = if set_up { "Run again with --yes to save." } else { "Run `lifestream files setup` once, then `lifestream files save --yes`." };
    let see = if list.is_some() { "" } else { " To see every file, run again with --list <a new file>." };
    let keep = format!("To save something listed as not saved, add to {}:\n[[rule]]\nkeep = true\npath = \"the/path\"", dir.join("manifest/rules.toml").display());
    emit(out, json!({"event": "summary", "dry_run": true, "repository": sum[0], "repository_bytes": sum[1], "encrypted": sum[2], "encrypted_bytes": sum[3], "chats": chats, "unchanged": same,
        "histories": g.repos.len(), "left_out": g.again.len(), "left_out_bytes": bytes, "refused": g.refused.len(), "unreadable_names": g.unreadable_names, "set_up": set_up,
        "message": format!("Nothing was sent.{see} {next} {keep}")}));
    Ok(())
}

/// What the top-folder lines call saved games from hidden folders.
const GAMES: &str = "Game saves and settings in hidden folders";

fn say_outside(out: &mut dyn Write, outside: &[String]) {
    report(out, "outside", outside.iter().map(|p| {
        let p = push::shown(p);
        json!({"event": "outside", "path": p, "message": format!("The Steam library at {p} is outside your home folder or on another drive: its saves are not saved.")})
    }));
}

fn say_unread(out: &mut dyn Write, unread: &[String]) {
    report(out, "failed", unread.iter().map(|p| {
        let p = push::shown(p);
        json!({"event": "failed", "path": p, "message": format!("{p} could not be read, so it is not saved.")})
    }));
}

// ---- the home repository -----------------------------------------------------------------------------------------

/// The home repository on this computer and on GitHub.
struct Target {
    repo: Repo,
    branch: String,
    /// `owner/name`
    full: String,
}

fn target(c: &Ctx, home: &Path) -> Result<Target> {
    let dir = files::home_repo(home);
    if !dir.join(".git").is_dir() || !dir.join("tree.toml").is_file() {
        bail!("there is no home repository at {}; sign in to Hestia and create one first", dir.display());
    }
    let repo = Repo(fs::canonicalize(&dir)?);
    let branch = repo.text(&["symbolic-ref", "--short", "-q", "HEAD"]).map_err(|_| anyhow!("the home repository is not on a branch"))?;
    repo.text(&["rev-parse", "-q", "--verify", "HEAD"]).map_err(|_| anyhow!("the home repository has no commit yet"))?;
    if repo.text(&["config", "--local", "--get-regexp", "^url\\."]).is_ok_and(|v| !v.is_empty()) {
        bail!("the home repository rewrites addresses (a url setting in its .git/config), so where it would be sent is not certain");
    }
    // as git would push: after pushurl and the person's own rewrites
    let url = Command::new("git").arg("-C").arg(&repo.0).args(["remote", "get-url", "--push", "origin"]).output()?;
    let url = String::from_utf8_lossy(&url.stdout).trim().to_string();
    let prefixes = ["https://github.com/".to_string(), "git@github.com:".to_string(), format!("{}/", c.git_base)];
    let full = prefixes.iter().find_map(|p| url.strip_prefix(p.as_str())).map(|s| s.trim_end_matches(".git").to_string());
    let Some(full) = full.filter(|f| crate::ghrepo::valid_full_name(f)) else { bail!("the home repository's copy is not on GitHub, so nothing was sent") };
    Ok(Target { repo, branch, full })
}

struct Session<'a> {
    c: &'a Ctx<'a>,
    hub: Hub<'a>,
    repo: Repo,
    branch: String,
    /// `<data>/files-save-work`, ours alone and emptied afterwards
    work: PathBuf,
    index: Index,
    /// what other computers keep in this repository
    others: Vec<Index>,
    piece: Option<PieceWriter>,
    /// entries waiting for the piece that holds their last bytes
    pending: Vec<FileEntry>,
    pending_history: Vec<HistoryEntry>,
    /// what was not saved, biggest first, as it is written into the repository
    again_list: String,
    /// changes to the home repository not committed yet: path to (mode, object), or None to take it out
    staged: Vec<(String, Option<(&'static str, String)>)>,
    uploaded: u64,
}

impl Session<'_> {
    // ---- git

    /// The watcher commits to the same repository: one at a time.
    fn locked(&self) -> Result<fs::File> {
        let f = fs::File::options().create(true).truncate(false).write(true).open(self.c.lock).context("cannot take the backup's lock")?;
        let until = Instant::now() + Duration::from_secs(900);
        while f.try_lock().is_err() {
            if Instant::now() > until {
                bail!("the backup has been busy for a long time; try again later");
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok(f)
    }

    /// git for the home repository that talks to GitHub with the sign-in from the keyring.
    fn net(&self) -> Result<Command> {
        let exe = self.c.exe.to_string_lossy();
        if exe.contains('\'') {
            bail!("the Hestia program path has a quote in it");
        }
        let mut g = self.repo.git();
        g.args(["-c", "credential.helper=", "-c"]).arg(format!("credential.helper=!'{exe}' auth git-credential"));
        g.args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=60"]);
        Ok(g)
    }

    fn url(&self) -> String {
        format!("{}/{}.git", self.c.git_base, self.hub.full)
    }

    fn remote_ref(&self) -> String {
        format!("refs/remotes/origin/{}", self.branch)
    }

    /// Take in what another computer sent, so this computer's commits go on top of it.
    fn pull(&self) -> Result<()> {
        let _lock = self.locked()?;
        self.hub.check()?;
        let mut ls = self.net()?;
        ls.args(["ls-remote", &self.url(), &format!("refs/heads/{}", self.branch)]);
        if vault::run(ls, b"")?.is_empty() {
            return Ok(());
        }
        let mut fetch = self.net()?;
        fetch.args(["fetch", "--quiet", "--no-tags", &self.url(), &format!("+refs/heads/{}:{}", self.branch, self.remote_ref())]);
        vault::run(fetch, b"")?;
        if self.repo.text(&["merge-base", "--is-ancestor", &self.remote_ref(), "HEAD"]).is_ok() {
            return Ok(());
        }
        let mut rebase = self.repo.git();
        rebase.env("GIT_COMMITTER_NAME", "Hestia").env("GIT_COMMITTER_EMAIL", "noreply@hestia.app").args(["rebase", "--quiet", "--autostash", &self.remote_ref()]);
        if vault::run(rebase, b"").is_err() {
            let _ = self.repo.text(&["rebase", "--abort"]);
            bail!("the home repository could not be combined with another computer's changes");
        }
        Ok(())
    }

    /// Commit the staged changes with a throwaway index, so nothing else the person staged goes along.
    fn commit(&mut self, message: &str) -> Result<()> {
        let head = self.repo.text(&["rev-parse", "HEAD"])?;
        let index = self.work.join("index");
        let _ = fs::remove_file(&index);
        let mut records = Vec::new();
        for (path, what) in &self.staged {
            let (mode, sha) = what.as_ref().map_or(("0", "0".repeat(40)), |(m, s)| (m, s.clone()));
            records.extend_from_slice(format!("{mode} {sha}\t{path}\0").as_bytes());
        }
        let temp = |args: &[&str], input: &[u8]| {
            let mut c = self.repo.git();
            c.env("GIT_INDEX_FILE", &index).args(args);
            vault::run(c, input)
        };
        temp(&["read-tree", &head], b"")?;
        temp(&["update-index", "-z", "--index-info"], &records)?;
        let tree = String::from_utf8_lossy(&temp(&["write-tree"], b"")?).trim().to_string();
        if tree != self.repo.text(&["rev-parse", &format!("{head}^{{tree}}")])? {
            let mut c = self.repo.git();
            for who in ["AUTHOR", "COMMITTER"] {
                c.env(format!("GIT_{who}_NAME"), "Hestia").env(format!("GIT_{who}_EMAIL"), "noreply@hestia.app");
            }
            c.args(["commit-tree", &tree, "-p", &head, "-m", message]);
            let new = String::from_utf8_lossy(&vault::run(c, b"")?).trim().to_string();
            self.repo.text(&["update-ref", &format!("refs/heads/{}", self.branch), &new, &head])?;
            // the person's index learns the same, so `git status` stays clean
            let mut c = self.repo.git();
            c.args(["update-index", "-z", "--index-info"]);
            vault::run(c, &records)?;
        }
        self.staged.clear();
        Ok(())
    }

    fn push(&self) -> Result<()> {
        let head = self.repo.text(&["rev-parse", &format!("refs/heads/{}", self.branch)])?;
        let sent = self.repo.text(&["rev-parse", "-q", "--verify", &self.remote_ref()]).ok();
        if sent.as_deref() == Some(head.as_str()) {
            return Ok(());
        }
        // commits of others (the watcher's) go along: the whole of what is new is looked at
        let range = sent.map(|s| format!("{s}..{head}"));
        let scope = range.as_deref().map_or(secrets::Scope::AllHistory, secrets::Scope::Range);
        let found = secrets::scan_git(&self.repo.0, scope)?;
        if let Some((file, f)) = found.first() {
            bail!("the home repository has an unsent commit with a possible secret ({} in {}), so nothing was pushed", f.rule, push::shown(file));
        }
        self.hub.check()?;
        let mut g = self.net()?;
        g.args(["push", "--quiet", "--no-verify", &self.url(), &format!("{head}:refs/heads/{}", self.branch)]);
        vault::run(g, b"")?;
        self.repo.text(&["update-ref", &self.remote_ref(), &head])?;
        Ok(())
    }

    fn stage_bytes(&mut self, path: &str, mode: &'static str, data: &[u8]) -> Result<String> {
        let mut c = self.repo.git();
        c.args(["hash-object", "-w", "--stdin"]);
        let sha = String::from_utf8_lossy(&vault::run(c, data)?).trim().to_string();
        self.staged.push((path.to_string(), Some((mode, sha.clone()))));
        Ok(sha)
    }

    /// Write one of Hestia's own files into the home repository's folder and stage it.
    fn write_own(&mut self, path: &str, data: &[u8]) -> Result<()> {
        let mut at = self.repo.0.clone();
        for part in path.split('/') {
            if fs::symlink_metadata(&at).is_ok_and(|m| !m.is_dir()) {
                bail!("{} is not a plain folder, so nothing was written there", at.display());
            }
            let _ = fs::create_dir(&at);
            at.push(part);
        }
        if fs::symlink_metadata(&at).is_ok_and(|m| !m.is_file()) {
            bail!("{} is not a plain file, so it was not replaced", at.display());
        }
        fs::write(&at, data)?;
        self.stage_bytes(path, "100644", data)?;
        Ok(())
    }

    /// Commit the list of what is saved with whatever copies are staged, and send it.
    fn record(&mut self, message: &str) -> Result<()> {
        let _lock = self.locked()?;
        let readme = "# Your files\n\nWritten by `lifestream files save`. `<computer>.jsonl` lists what is saved and where; `<computer>-again.md` what was not saved because it can be got again.\n\nText files are in `files/`. Everything else is in this repository's releases, encrypted: only the recovery key opens it. The recovery key is `recovery-key.age`, locked with your passphrase. Without the passphrase nobody can open the encrypted files. `lifestream files restore` brings it all back.\n";
        let index = self.index.render();
        let again = format!("# What can be got again\n\nNot saved, biggest first: here is how to get each back.\n\n{}", self.again_list);
        let machine = self.c.machine;
        self.write_own(&format!("{INDEX_DIR}/README.md"), readme.as_bytes())?;
        self.write_own(&format!("{INDEX_DIR}/{machine}.jsonl"), index.as_bytes())?;
        self.write_own(&format!("{INDEX_DIR}/{machine}-again.md"), again.as_bytes())?;
        self.commit(message)?;
        self.push()
    }

    // ---- the plain copies

    /// Is the file at `at` one of Hestia's copies of `rel`, as Hestia left it?
    fn our_copy(&self, rel: &str, at: &Path) -> bool {
        let Ok(sha) = vault::file_sha256(at) else { return false };
        std::iter::once(&self.index).chain(&self.others).any(|i| i.files.get(rel).is_some_and(|f| f.git.is_some() && f.sha256 == sha))
    }

    /// Put a text file under `files/`. None: something there is not Hestia's to replace, so it goes encrypted instead.
    fn put_copy(&mut self, rel: &str, data: &[u8], exec: bool) -> Result<Option<String>> {
        // git takes no path through anything called `.git`
        if rel.split('/').any(|c| c.eq_ignore_ascii_case(".git") || c.to_ascii_lowercase().starts_with("git~")) {
            return Ok(None);
        }
        let mut at = self.repo.0.join(COPIES);
        if fs::symlink_metadata(&at).is_ok_and(|m| !m.is_dir()) {
            return Ok(None);
        }
        let mut so_far = String::new();
        let parts: Vec<&str> = rel.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            at.push(part);
            so_far = if i == 0 { part.to_string() } else { format!("{so_far}/{part}") };
            if i + 1 == parts.len() {
                break;
            }
            match fs::symlink_metadata(&at) {
                Ok(m) if m.is_dir() => {}
                // our copy of a file that is a folder now
                Ok(m) if m.is_file() && self.our_copy(&so_far, &at) => {
                    fs::remove_file(&at)?;
                    self.staged.push((format!("{COPIES}/{so_far}"), None));
                }
                Ok(_) => return Ok(None),
                Err(_) => {}
            }
        }
        if let Ok(m) = fs::symlink_metadata(&at) {
            if !m.is_file() || (vault::file_sha256(&at)? != sha256(data) && !self.our_copy(&so_far, &at)) {
                return Ok(None);
            }
        }
        fs::create_dir_all(at.parent().context("no folder for the copy")?)?;
        fs::write(&at, data)?;
        fs::set_permissions(&at, fs::Permissions::from_mode(if exec { 0o755 } else { 0o644 }))?;
        let sha = self.stage_bytes(&format!("{COPIES}/{rel}"), if exec { "100755" } else { "100644" }, data)?;
        Ok(Some(sha))
    }

    /// Take Hestia's copy of `rel` out of the repository's folder (its history keeps it), unless it was edited there or
    /// another computer keeps the same name.
    fn drop_copy(&mut self, rel: &str) -> Result<()> {
        let at = self.repo.0.join(COPIES).join(rel);
        let shared = self.others.iter().any(|i| i.files.get(rel).is_some_and(|f| f.git.is_some()));
        let straight = at.parent().and_then(|p| fs::canonicalize(p).ok()).as_deref() == at.parent();
        if !shared && straight && fs::symlink_metadata(&at).is_ok_and(|m| m.is_file()) && self.our_copy(rel, &at) {
            fs::remove_file(&at)?;
            self.staged.push((format!("{COPIES}/{rel}"), None));
        }
        Ok(())
    }

    /// An entry that is no longer sent: out of the list, and its plain copy out of the folder.
    fn forget(&mut self, rel: &str) -> Result<()> {
        if self.index.files.get(rel).is_some_and(|f| f.git.is_some()) {
            self.drop_copy(rel)?;
        }
        self.index.files.remove(rel);
        Ok(())
    }

    // ---- the encrypted pieces

    /// A piece that is gone from GitHub or cut short is taken off the list, with what it held, so that is sent again.
    /// What was deleted here since stays listed: `verify` goes on saying it is broken.
    fn drop_lost_pieces(&mut self, out: &mut dyn Write) -> Result<()> {
        let mut lost = Vec::new();
        for p in self.index.pieces.values() {
            if self.hub.asset_size(p.asset)? != Some(p.size) {
                lost.push(p.id.clone());
            }
        }
        if lost.is_empty() {
            return Ok(());
        }
        let hit = |parts: &[Part]| parts.iter().any(|p| lost.contains(&p.piece));
        self.index.files.retain(|_, f| f.gone.is_some() || !hit(&f.parts));
        self.index.history.retain(|_, h| h.gone.is_some() || !hit(&h.parts));
        lost.iter().for_each(|id| {
            self.index.pieces.remove(id);
        });
        emit(out, json!({"event": "lost", "pieces": lost.len(), "message": format!("{} encrypted pieces are no longer on GitHub; what they held is sent again.", lost.len())}));
        Ok(())
    }

    /// Encrypt `data` into the current piece, sending each piece as it fills. Where it went is added to `parts`.
    fn seal(&mut self, mut data: &[u8], parts: &mut Vec<Part>, out: &mut dyn Write) -> Result<()> {
        while !data.is_empty() {
            let piece = match &mut self.piece {
                Some(p) => p,
                empty => empty.insert(PieceWriter::new(&self.work, &self.index.recipient)?),
            };
            let n = data.len().min((self.c.piece - piece.plain) as usize);
            let at = piece.plain;
            piece.write(&data[..n])?;
            match parts.last_mut().filter(|p| p.piece == piece.id && p.at + p.len == at) {
                Some(p) => p.len += n as u64,
                None => parts.push(Part { piece: piece.id.clone(), at, len: n as u64 }),
            }
            data = &data[n..];
            if piece.plain == self.c.piece {
                self.flush(out)?;
            }
        }
        Ok(())
    }

    /// Send the current piece, then record everything that is now wholly on GitHub.
    fn flush(&mut self, out: &mut dyn Write) -> Result<()> {
        if let Some(piece) = self.piece.take() {
            let (id, plain) = (piece.id.clone(), piece.plain);
            let (path, size, sha) = piece.finish()?;
            let release = self.index.next_release(self.c.machine);
            let asset = self.hub.upload(self.hub.release(&release)?, &format!("{id}.age"), &path);
            let _ = fs::remove_file(&path);
            self.index.pieces.insert(id.clone(), PieceEntry { id: id.clone(), release, asset: asset?, size, sha256: sha });
            self.uploaded += 1;
            emit(out, json!({"event": "uploaded", "piece": id, "bytes": plain, "message": format!("Sent an encrypted piece of {} MB.", plain.div_ceil(1 << 20))}));
        }
        if self.pending.is_empty() && self.pending_history.is_empty() {
            return Ok(());
        }
        for f in std::mem::take(&mut self.pending) {
            self.index.files.insert(f.path.clone(), f);
        }
        for h in std::mem::take(&mut self.pending_history) {
            self.index.history.insert(h.path.clone(), h);
        }
        self.record("files: encrypted files saved")
    }

    /// Send the `size` bytes that were looked at, checking each chunk is the same (a chat being written grows meanwhile).
    /// None: it changed, so it waits for next time.
    fn seal_file(&mut self, path: &Path, size: u64, hashes: &[[u8; 32]], out: &mut dyn Write) -> Result<Option<Vec<Part>>> {
        let Ok(file) = fs::File::open(path) else { return Ok(None) };
        let mut file = file.take(size);
        let (mut parts, mut buf) = (Vec::new(), Vec::new());
        for hash in hashes {
            if fill(&mut file, &mut buf, CHUNK).is_err() || <[u8; 32]>::from(Sha256::digest(&buf)) != *hash {
                return Ok(None);
            }
            self.seal(&buf, &mut parts, out)?;
        }
        Ok(Some(parts))
    }

    /// What one repository has that its remote lacks: an encrypted bundle, and what is needed to rebuild the folder.
    /// `Ok(false)`: nothing new to send.
    fn history(&mut self, home: &Path, mine: &[String], rel: &str, u: &Unsaved, out: &mut dyn Write) -> Result<std::result::Result<bool, String>> {
        let dir = home.join(rel);
        let scratch = self.work.join("repo");
        // what goes wrong here is this repository's own; the rest goes on
        let prepared = (|| -> Result<_> {
            let w = Work::new(&scratch, &dir, rel, mine, true, false)?;
            unsent::borrow(&scratch, &dir)?;
            unsent::pack(&w, u)
        })();
        let packed = match prepared {
            Ok(p) => p,
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        let entry = HistoryEntry {
            path: rel.to_string(), key: String::new(), size: 0, sha256: sha256(b""), parts: vec![], whole: true, gone: None,
            head: u.branch.clone(), origin: u.url.clone().or_else(|| files::origin(&dir).filter(|u| secrets::scan(u.as_bytes()).is_empty())),
            clone: u.url.clone(), commit: u.commit.clone(), deleted: u.deleted.clone(),
        };
        let Some(mut packed) = packed else {
            // nothing to bundle: a folder that is cloned again still needs its changes put back
            match entry.clone {
                Some(_) => {
                    self.index.history.insert(rel.to_string(), entry);
                }
                None => {
                    self.index.history.remove(rel);
                }
            }
            return Ok(Ok(false));
        };
        let still_there = |h: &&HistoryEntry| h.key == packed.key && !h.parts.is_empty() && h.parts.iter().all(|p| self.index.pieces.contains_key(&p.piece));
        // (a bundle still waiting for its last piece is not listed there yet)
        let same = self.index.history.values().find(still_there).or_else(|| self.pending_history.iter().find(|h| h.key == packed.key && !h.parts.is_empty())).cloned();
        if let Some(old) = same {
            let changed = old.path != rel;
            let entry = HistoryEntry { key: old.key, size: old.size, sha256: old.sha256, parts: old.parts, whole: old.whole, ..entry };
            if changed {
                self.pending_history.push(entry);
            } else {
                self.index.history.insert(rel.to_string(), entry);
            }
            return Ok(Ok(changed));
        }
        let mut child = packed.command.spawn().context("git is not installed")?;
        let mut from = child.stdout.take().context("no output from git")?;
        let (mut parts, mut buf, mut hash, mut size) = (Vec::new(), Vec::new(), Sha256::new(), 0u64);
        loop {
            fill(&mut from, &mut buf, CHUNK)?;
            if buf.is_empty() {
                break;
            }
            hash.update(&buf);
            size += buf.len() as u64;
            self.seal(&buf, &mut parts, out)?;
        }
        if !child.wait()?.success() {
            return Ok(Err("git could not pack its history".into()));
        }
        self.pending_history.push(HistoryEntry { key: packed.key, size, sha256: hex(&hash.finalize()), parts, whole: packed.whole, ..entry });
        Ok(Ok(true))
    }
}

// ---- the recovery key --------------------------------------------------------------------------------------------

/// The public half of the recovery key in the repository, or None when `setup` has not been run. Refused when it is not
/// the one the saved files are locked to, or not the one this computer used before.
fn recipient(c: &Ctx, repo: &Repo, recorded: &BTreeSet<String>) -> Result<Option<String>> {
    let (public, locked) = (repo.committed(PUBLIC_FILE)?, repo.committed(KEY_FILE)?);
    let (Some(public), Some(_)) = (public, locked) else {
        if !recorded.is_empty() {
            bail!("the home repository has saved files but its recovery key is missing; restore {KEY_FILE} from its history");
        }
        return Ok(None);
    };
    let public = String::from_utf8_lossy(&public).trim().to_string();
    if public.parse::<age::pq::Recipient>().is_err() {
        bail!("{PUBLIC_FILE} in the home repository is damaged");
    }
    if !recorded.is_empty() && recorded.iter().any(|r| *r != public) {
        bail!("the recovery key in the home repository is not the one these files are locked with, so nothing was sent");
    }
    let pin = c.data.join("files-key-recipient");
    if fs::read_to_string(&pin).is_ok_and(|p| p != public) {
        bail!("the recovery key in the home repository is not the one this computer has been using, so nothing was sent. If you changed it yourself, delete {}", pin.display());
    }
    fs::write(&pin, &public)?;
    Ok(Some(public))
}

/// A new passphrase, typed twice.
fn choose_passphrase(out: &mut dyn Write, ask: &dyn Ask) -> Result<age::secrecy::SecretString> {
    for _ in 0..3 {
        let first = ask.ask("Choose a passphrase (12 characters or more; four unrelated words work well): ")?;
        if let Some(why) = passphrase::weak(first.expose_secret()) {
            emit(out, json!({"event": "weak", "message": format!("That passphrase is too easy to guess: {why}. Choose another.")}));
            continue;
        }
        if !passphrase::same(&first, &ask.ask("Type it again: ")?) {
            emit(out, json!({"event": "mismatch", "message": "The two did not match. Try again."}));
            continue;
        }
        return Ok(first);
    }
    bail!("no passphrase was set")
}

/// Sign-in confirmed, the home repository found, one run at a time, and a scratch folder that is emptied afterwards.
fn session(c: &Ctx, home: &Path, then: impl FnOnce(&mut Session, &Path) -> Result<bool>) -> Result<bool> {
    let user = whoami(c.ep, c.token).map_err(http)?.ok_or_else(|| anyhow!("you are not signed in to GitHub"))?;
    let home = fs::canonicalize(home).context("cannot find the home folder")?;
    let t = target(c, &home)?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
    let lock = fs::File::options().create(true).truncate(false).write(true).open(c.data.join("files-save.lock"))?;
    if lock.try_lock().is_err() {
        bail!("another save is already running");
    }
    // not `files-work`, which `files push` empties
    let work = c.data.join("files-save-work");
    let _ = fs::remove_dir_all(&work); // ours alone: what an interrupted run left
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let hub = Hub { token: c.token, ep: c.ep, full: t.full, user };
    let mut s = Session { c, hub, repo: t.repo, branch: t.branch, work: work.clone(), index: Index::default(), others: vec![], piece: None, pending: vec![], pending_history: vec![], again_list: String::new(), staged: vec![], uploaded: 0 };
    let done = then(&mut s, &home);
    let _ = fs::remove_dir_all(&work);
    done
}

fn said(out: &mut dyn Write, c: &Ctx, what: &str, done: Result<bool>) -> bool {
    done.unwrap_or_else(|e| {
        let e = format!("{e:#}").replace(c.token, "***");
        emit(out, json!({"event": "failed", "message": format!("{what}: {e}.")}));
        false
    })
}

/// One command, run once: choose the passphrase, make the recovery key, and put it, locked, in the home repository.
pub fn setup(out: &mut dyn Write, c: &Ctx, home: &Path) -> bool {
    let done = session(c, home, |s, _| set_up(out, s));
    said(out, c, "The set-up stopped", done)
}

fn set_up(out: &mut dyn Write, s: &mut Session) -> Result<bool> {
    s.pull()?;
    let recorded: BTreeSet<String> = s.repo.indexes()?.into_values().map(|i| i.recipient).filter(|r| !r.is_empty()).collect();
    if recipient(s.c, &s.repo, &recorded)?.is_some() {
        // a set-up that could not be sent last time goes now
        let _lock = s.locked()?;
        s.push()?;
        emit(out, json!({"event": "already", "message": "This home repository already has a recovery key, locked with the passphrase chosen then. Nothing was changed. Run `lifestream files save` to see what would be saved."}));
        return Ok(true);
    }
    s.c.ask.there()?;
    emit(out, json!({"event": "choose", "message": "Choose the passphrase that protects your saved files. Without it the encrypted files cannot be opened, by anyone: there is no reset. Keep it in a password manager."}));
    let chosen = choose_passphrase(out, s.c.ask)?;
    let key = Key::generate();
    let secret = key.secret();
    let locked = passphrase::lock(secret.expose_secret(), &chosen, s.c.work_factor)?;
    // what is stored must open again with what was typed
    if !passphrase::unlock(&locked, &chosen)?.is_some_and(|k| passphrase::same(&k, &secret)) {
        bail!("the locked recovery key did not open again, so nothing was saved");
    }
    let _lock = s.locked()?;
    s.write_own(KEY_FILE, &locked)?;
    s.write_own(PUBLIC_FILE, format!("{}\n", key.recipient()).as_bytes())?;
    s.commit("files: the recovery key, locked with a passphrase")?;
    s.push()?;
    fs::write(s.c.data.join("files-key-recipient"), key.recipient())?;
    emit(out, json!({"event": "set_up", "message": "Done. The recovery key is in your home repository, locked with your passphrase. Saving does not ask for it; restoring on a new computer does. Without the passphrase your encrypted files cannot be opened. Next: `lifestream files save` shows what would be saved, and `lifestream files save --yes` saves it."}));
    Ok(true)
}

/// Save everything. True when all that should be saved was.
pub fn save(out: &mut dyn Write, c: &Ctx, home: &Path) -> bool {
    let done = session(c, home, |s, home| save_in(out, s, home));
    said(out, c, "The save stopped (what was already sent is kept)", done)
}

fn save_in(out: &mut dyn Write, s: &mut Session, home: &Path) -> Result<bool> {
    s.pull()?;
    let mut indexes = s.repo.indexes()?;
    let recorded: BTreeSet<String> = indexes.values().map(|i| i.recipient.clone()).filter(|r| !r.is_empty()).collect();
    let Some(recipient) = recipient(s.c, &s.repo, &recorded)? else {
        emit(out, json!({"event": "not_set_up", "message": SET_UP_FIRST}));
        return Ok(false);
    };
    s.index = indexes.remove(s.c.machine).unwrap_or_default();
    s.index.recipient = recipient;
    s.others = indexes.into_values().collect();
    s.drop_lost_pieces(out)?;

    let mine = files::own_rules(home)?;
    let user = s.hub.user.clone();
    let g = gather(home, Some(&user), &s.work.join("repo"))?;
    let mut failed: Vec<(String, String)> = Vec::new();

    // what is listed and no longer among the files: deleted ones are kept, the rest is no longer sent
    let now = chrono::Utc::now().timestamp();
    let present: HashSet<&str> = g.sources.iter().map(|f| f.rel.as_str()).collect();
    let deleted = |rel: &str| matches!(fs::symlink_metadata(home.join(rel)), Err(e) if e.kind() == ErrorKind::NotFound);
    let readable = |rel: &str| home.join(rel).parent().is_some_and(|p| fs::read_dir(p).is_ok());
    let kept_as_is = |rel: &str| g.unread.iter().any(|u| coverage::covered_by(std::slice::from_ref(u), rel));
    let missing: Vec<(String, Option<String>)> = s.index.files.iter().filter(|(k, _)| !present.contains(k.as_str()) && !kept_as_is(k)).map(|(k, f)| (k.clone(), f.repo.clone())).collect();
    for (rel, repo) in missing {
        // a change in a repository that is still here is git's business: it is committed, pushed, or listed as deleted
        if repo.is_some_and(|r| !deleted(&r)) {
            s.forget(&rel)?;
        } else if deleted(&rel) {
            if let Some(e) = s.index.files.get_mut(&rel) {
                e.gone.get_or_insert(now);
            }
        } else if readable(&rel) {
            s.forget(&rel)?;
        }
    }
    let saved_repos: HashSet<&str> = g.repos.iter().map(|(p, _)| p.as_str()).collect();
    let histories: Vec<String> = s.index.history.keys().filter(|k| !saved_repos.contains(k.as_str()) && !kept_as_is(k)).cloned().collect();
    for rel in histories {
        if deleted(&rel) {
            if let Some(e) = s.index.history.get_mut(&rel) {
                e.gone.get_or_insert(now);
            }
        } else {
            s.index.history.remove(&rel);
        }
    }
    s.index.again = g.again.iter().map(|(p, l)| (p.clone(), l.how.clone())).collect();
    s.again_list = biggest_first(&g.again).iter().map(|(p, l)| format!("- `{}` ({}): {}\n", p.replace('`', "'").replace(['\n', '\r'], " "), readable_size(l.bytes), l.how.replace(['\n', '\r'], " "))).collect();

    // text first, in batches; the rest is remembered for the encrypted pieces
    let mut left = room(home, &s.repo.0);
    let (mut plain, mut same, mut batch) = (0u64, 0u64, 0usize);
    let mut sealed: Vec<(FileEntry, Vec<[u8; 32]>)> = Vec::new();
    for f in &g.sources {
        if let Some(old) = s.index.files.get_mut(&f.rel).filter(|old| unchanged(old, f)) {
            old.repo = f.repo.clone();
            same += 1;
            continue;
        }
        let l = match look(home, f) {
            Ok(l) => l,
            Err(e) => {
                failed.push((f.rel.clone(), format!("{e:#}")));
                continue;
            }
        };
        let a_chat = f.chat || worth::is_chat(&f.rel, &l.head);
        let entry = FileEntry { path: f.rel.clone(), size: f.size, sha256: l.sha.clone(), mtime: f.mtime, exec: f.exec, git: None, parts: vec![], gone: None, chat: f.chat || (!f.stays && a_chat), repo: f.repo.clone() };
        if l.may_be_plain(f, a_chat) && f.size <= left {
            if let Some(sha) = s.put_copy(&f.rel, &l.head, f.exec)? {
                left -= f.size;
                s.index.files.insert(f.rel.clone(), FileEntry { git: Some(sha), ..entry });
                plain += 1;
                batch += 1;
                if batch >= BATCH {
                    s.record("files: text files saved")?;
                    batch = 0;
                }
                continue;
            }
        }
        // the same bytes already sent are pointed at, not sent again
        match s.index.files.values().find(|o| o.sha256 == l.sha && !o.parts.is_empty() && o.parts.iter().all(|p| s.index.pieces.contains_key(&p.piece))).map(|o| o.parts.clone()) {
            Some(parts) => {
                s.forget(&f.rel)?;
                s.index.files.insert(f.rel.clone(), FileEntry { parts, ..entry });
                same += 1;
            }
            None => {
                // a plain copy of what may no longer lie readable goes now, not after the upload
                if !l.may_be_plain(f, a_chat) && s.index.files.get(&f.rel).is_some_and(|o| o.git.is_some()) {
                    s.forget(&f.rel)?;
                }
                sealed.push((entry, l.hashes));
            }
        }
    }
    s.record("files: text files and the list of saved files")?;

    let mut encrypted = 0u64;
    let mut sent: HashMap<String, Vec<Part>> = HashMap::new();
    for (entry, hashes) in sealed {
        let parts = match sent.get(&entry.sha256) {
            Some(p) => Some(p.clone()),
            None => s.seal_file(&home.join(&entry.path), entry.size, &hashes, out)?,
        };
        let Some(parts) = parts else {
            failed.push((entry.path.clone(), "it changed while it was being sent".into()));
            continue;
        };
        sent.insert(entry.sha256.clone(), parts.clone());
        // a plain copy of an older version goes once the new one is up
        if s.index.files.get(&entry.path).is_some_and(|o| o.git.is_some()) {
            s.drop_copy(&entry.path)?;
        }
        s.pending.push(FileEntry { parts, ..entry });
        encrypted += 1;
    }
    let mut histories = 0u64;
    for (rel, u) in &g.repos {
        match s.history(home, &mine, rel, u, out)? {
            Ok(new) => histories += u64::from(new),
            Err(e) => failed.push((rel.clone(), format!("its history was not saved: {e}"))),
        }
    }
    s.flush(out)?;
    s.record("files: the list of saved files")?;

    say_refused(out, &g.refused);
    say_unread(out, &g.unread);
    say_outside(out, &g.outside);
    report(out, "failed", failed.iter().map(|(p, why)| {
        let p = push::shown(p);
        json!({"event": "failed", "path": p, "message": format!("{p} was not saved: {why}.")})
    }));
    let not_saved = failed.len() + g.unread.len();
    let message = match not_saved {
        0 => "Your files are saved in your home repository. Not among them: what can be downloaded again, sign-in stores and keys, what you marked sensitive, ignored files and hidden app data. Without your passphrase the encrypted files cannot be opened.".to_string(),
        n => format!("Saved, except {n} that could not be."),
    };
    emit(out, json!({"event": "summary", "repository": plain, "encrypted": encrypted, "pieces": s.uploaded, "histories": histories, "unchanged": same, "left_out": g.again.len(), "refused": g.refused.len(), "failed": not_saved, "unreadable_names": g.unreadable_names, "message": message}));
    Ok(not_saved == 0)
}

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
