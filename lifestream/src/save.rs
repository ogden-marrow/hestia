//! "Your files" (#362, slice 3): `lifestream files save` keeps everything of the person's that would be lost with this drive
//! in their private home repository. A dry run unless `--yes`.
//!
//!  * Small text files (code, documents) are committed as they are under `files/<path from home>`.
//!  * Everything else is encrypted on this computer and attached to releases of the same repository, in pieces.
//!  * The history of a repository GitHub does not have in full goes as an encrypted git bundle.
//!  * `manifest/files/<computer>.jsonl` says where each file is.
//!
//! Rules enforced here:
//!  * Never sent, encrypted or not: private places (`deny.rs` and the person's own rules), AI chat transcripts, files that
//!    look like they hold a secret (the recovery key among them), what git is told to ignore, build output, and what can be
//!    downloaded again (how to get it is written down instead).
//!  * What is scanned is what is sent: a file that changed between the look and the sending is left for next time.
//!  * Before every upload and push, GitHub confirms the repository is private and the signed-in person's own.
//!  * Nothing is uploaded until the person says they saved a copy of the recovery key.
//!  * Nothing of the person's is changed or removed. Under `files/` only Hestia's own unedited copies are replaced.

use crate::auth::{emit, whoami, Endpoints, Store, StoreErr};
use crate::files::{self, From, Kind};
use crate::push::{self, Work};
pub use crate::vault::PIECE;
use crate::vault::{self, hex, http, sha256, FileEntry, HistoryEntry, Hub, Index, Key, Part, PieceEntry, PieceWriter, Repo, COPIES, INDEX_DIR};
use crate::{coverage, reposize, secrets};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Text files up to this size go into the repository as they are.
const TEXT_MAX: u64 = 1 << 20;
const CHUNK: usize = 1 << 20;
/// Text files per commit (each commit carries the whole list, so not too often).
const BATCH: usize = 5000;
/// Lines of one kind printed before the rest are only counted.
const SHOWN: usize = 200;

/// Where GitHub and git are, who may use them, and what a test replaces.
pub struct Ctx<'a> {
    pub token: &'a str,
    pub ep: &'a Endpoints,
    pub git_base: &'a str,
    /// the program git asks for the token
    pub exe: &'a Path,
    /// `<share>/hestia`
    pub data: &'a Path,
    /// where the recovery key is kept
    pub key: &'a dyn Store,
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

// ---- the recovery key --------------------------------------------------------------------------------------------

fn keyring_said(e: StoreErr) -> anyhow::Error {
    match e {
        StoreErr::NoKeyring => anyhow!("there is no system keyring to keep the recovery key in"),
        StoreErr::Other(m) => anyhow!("the keyring said: {m}"),
    }
}

/// `files key show`: the one place the key is ever printed.
pub fn key_show(out: &mut dyn Write, store: &dyn Store) -> Result<()> {
    let Some(key) = store.get().map_err(keyring_said)? else { bail!("there is no recovery key yet: it is made on the first `lifestream files save --yes`") };
    writeln!(out, "# Hestia's recovery key. Keep a copy somewhere other than this computer (a password manager, or on paper).")?;
    writeln!(out, "# Anyone with it and your repository can open your files; without it nobody can, not even you.")?;
    writeln!(out, "{}", Key::parse(&key)?.secret())?;
    Ok(())
}

/// `files key use`: keep a saved key in this computer's keyring. A different one already there is never replaced.
pub fn key_use(out: &mut dyn Write, store: &dyn Store, text: &str) -> Result<()> {
    let key = Key::parse(text)?;
    if let Some(old) = store.get().map_err(keyring_said)? {
        if Key::parse(&old).is_ok_and(|o| o.recipient() != key.recipient()) {
            bail!("a different recovery key is already in the keyring, and it was kept");
        }
    }
    store.set(&key.secret()).map_err(keyring_said)?;
    emit(out, json!({"event": "key_kept", "message": "The recovery key is in your keyring."}));
    Ok(())
}

// ---- what there is to save ---------------------------------------------------------------------------------------

struct Source {
    rel: String,
    size: u64,
    /// nanoseconds
    mtime: i64,
    exec: bool,
}

struct Gathered {
    sources: Vec<Source>,
    /// repositories with work GitHub lacks
    histories: Vec<String>,
    /// not saved because it can be got again: path to how
    again: BTreeMap<String, String>,
    /// never sent, and why
    refused: BTreeMap<String, &'static str>,
    /// folders and repositories that could not be read: what was saved from them before is left as it is
    unread: Vec<String>,
    unreadable_names: u64,
}

fn split0(b: &[u8]) -> impl Iterator<Item = String> + '_ {
    b.split(|x| *x == 0).filter(|p| !p.is_empty()).filter_map(|p| std::str::from_utf8(p).ok().map(str::to_string))
}

/// Names that are not text are dropped by `split0`; how many.
fn not_text(b: &[u8]) -> u64 {
    b.split(|x| *x == 0).filter(|p| std::str::from_utf8(p).is_err()).count() as u64
}

/// The files of one repository: what git tracks and what it has not been told to ignore. In the home repository, only what
/// git does not already keep there.
fn repo_files(home: &Path, rel: &str, is_home: bool, rels: &mut BTreeSet<String>, again: &mut BTreeMap<String, String>, unreadable_names: &mut u64) -> Result<()> {
    let dir = home.join(rel);
    let list = |args: &[&str]| {
        let mut c = push::theirs(&dir);
        c.args(args);
        vault::run(c, b"").with_context(|| format!("git cannot read {rel}"))
    };
    let tracked = list(if is_home { &["ls-files", "-z", "-m"] } else { &["ls-files", "-z"] })?;
    let others = list(&["ls-files", "-z", "--others", "--exclude-standard"])?;
    *unreadable_names += not_text(&tracked) + not_text(&others);
    // the home repository's own parts are Hestia's to keep
    let own = |p: &str| is_home && ["files/", "machines/", "applications/", "manifest/files/", "hestia/"].iter().any(|o| p.starts_with(o));
    rels.extend(split0(&tracked).filter(|p| !own(p)).map(|p| format!("{rel}/{p}")));
    for p in split0(&others).filter(|p| !own(p) && !p.ends_with('/')) {
        let full = dir.join(&p);
        let built = full.ancestors().skip(1).take_while(|d| *d != dir).any(files::build_output);
        if built || p.split('/').any(|c| c == ".claude" || files::REBUILT.contains(&c)) {
            continue;
        }
        let name = p.rsplit('/').next().unwrap_or(&p);
        if let Some(what) = files::downloaded(name) {
            again.insert(format!("{rel}/{p}"), format!("Download the {what} {name} again"));
        } else {
            rels.insert(format!("{rel}/{p}"));
        }
    }
    Ok(())
}

/// Leave out what a `.gitignore` in a folder without git names. Git itself decides, in a scratch repository elsewhere.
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
        let scratch = std::env::temp_dir().join(format!("hestia-ignore-{}", vault::random_name()?));
        fs::DirBuilder::new().mode(0o700).create(&scratch)?;
        let kept = (|| -> Result<HashSet<String>> {
            let mut init = vault::plain_git();
            init.arg("--git-dir").arg(&scratch).args(["init", "-q", "--bare", "--template="]);
            vault::run(init, b"")?;
            let dir = home.join(&top);
            let mut c = vault::plain_git();
            c.arg("-C").arg(&dir).arg("--git-dir").arg(&scratch).arg("--work-tree").arg(&dir).args(["-c", "core.bare=false", "ls-files", "-z", "--others", "--exclude-standard"]);
            Ok(split0(&vault::run(c, b"")?).map(|p| format!("{top}/{p}")).collect())
        })();
        let _ = fs::remove_dir_all(&scratch);
        let kept = kept?;
        out.extend(rels.into_iter().filter(|r| kept.contains(r)));
    }
    Ok(out)
}

/// A plain file really at this place: no link is followed, and no other drive entered.
fn source(home: &Path, dev: u64, rel: &str) -> Option<Source> {
    let full = home.join(rel);
    let m = fs::symlink_metadata(&full).ok()?;
    let straight = fs::canonicalize(full.parent()?).ok()? == full.parent()?;
    (m.is_file() && m.dev() == dev && straight).then(|| Source { rel: rel.to_string(), size: m.len(), mtime: m.mtime().saturating_mul(1_000_000_000).saturating_add(m.mtime_nsec()), exec: m.mode() & 0o111 != 0 })
}

/// `home` is canonical.
fn gather(home: &Path, me: Option<&str>) -> Result<Gathered> {
    let mine = files::own_rules(home)?;
    let listing = files::listing(home, me)?;
    let home_repo = files::home_repo_rel(home);
    let mut g = Gathered { sources: vec![], histories: vec![], again: BTreeMap::new(), refused: BTreeMap::new(), unread: listing.unread, unreadable_names: listing.unreadable_names };
    let mut loose = listing.files;
    for (rel, is_dir) in listing.withheld {
        match push::never(&rel, &mine) {
            // a source file may be named for what it handles (`tokenizer.py`): its contents are read, as in a repository
            None if !is_dir && secrets::is_code(&rel) => loose.push(rel),
            why => {
                g.refused.insert(rel, why.unwrap_or("a private place (keys, sign-ins or passwords)"));
            }
        }
    }
    let mut rels: BTreeSet<String> = unignored(home, loose)?.into_iter().collect();
    for item in listing.items {
        match (item.from, item.kind) {
            (From::Repo, _) if home_repo.as_deref() == Some(&item.path) => repo_files(home, &item.path, true, &mut rels, &mut g.again, &mut g.unreadable_names)?,
            // one repository git cannot read does not stop the rest
            (From::Repo, Kind::Project) => match repo_files(home, &item.path, false, &mut rels, &mut g.again, &mut g.unreadable_names) {
                Ok(()) => g.histories.push(item.path),
                Err(_) => g.unread.push(item.path),
            },
            (From::Repo, Kind::Saved) => {
                let how = files::origin(&home.join(&item.path)).map_or(item.why, |u| format!("git clone {u}"));
                g.again.insert(item.path, how);
            }
            (From::Repo | From::File(_) | From::Unpacked | From::Store, Kind::Download) => {
                g.again.insert(item.path, item.why);
            }
            _ => {}
        }
    }
    let dev = fs::metadata(home)?.dev();
    for rel in rels {
        if let Some(why) = push::never(&rel, &mine) {
            g.refused.insert(rel, why);
        } else if let Some(s) = source(home, dev, &rel) {
            g.sources.push(s);
        }
    }
    // names are written down too
    g.again.retain(|p, how| push::never(p, &mine).is_none() && secrets::scan(how.as_bytes()).is_empty());
    g.histories.sort();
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
    refused: Option<&'static str>,
}

impl Look {
    /// Small and readable as text: kept in the repository as it is.
    fn text(&self, size: u64) -> bool {
        size <= TEXT_MAX && !self.head.contains(&0) && std::str::from_utf8(&self.head).is_ok()
    }
}

fn look(home: &Path, s: &Source) -> Result<Look> {
    let file = fs::File::open(home.join(&s.rel)).context("it could not be read")?;
    let mut c = Chunks { file: file.take(s.size), buf: vec![], at: 0, hashes: vec![], total: Sha256::new(), len: 0, head: vec![] };
    let secret = !secrets::scan_reader_named(&s.rel, BufReader::new(&mut c)).context("it could not be read")?.is_empty();
    if c.len != s.size {
        bail!("it changed while it was being read");
    }
    let chat = push::transcript_content(s.rel.to_lowercase().ends_with(".jsonl"), &c.head);
    let refused = if secret { Some(push::SECRET) } else { chat.then_some(push::TRANSCRIPT) };
    Ok(Look { sha: hex(&c.total.finalize()), hashes: c.hashes, head: c.head, refused })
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

/// What `--yes` would do. Reads only: nothing is created, here or on GitHub.
pub fn dry_run(out: &mut dyn Write, home: &Path, me: Option<&str>) -> Result<()> {
    let home = fs::canonicalize(home).context("cannot find the home folder")?;
    let g = gather(&home, me)?;
    let repo = files::home_repo(&home);
    let mut kept = if repo.join(".git").exists() { Repo(repo.clone()).indexes()? } else { BTreeMap::new() };
    let index = kept.remove(&machine_name()).unwrap_or_default();
    let mut left = room(&home, &repo);
    // by top folder: (plain files, their bytes, encrypted files, their bytes)
    let mut tops: BTreeMap<&str, [u64; 4]> = BTreeMap::new();
    let (mut same, mut refused) = (0, g.refused.clone());
    for s in &g.sources {
        if index.files.get(&s.rel).is_some_and(|old| unchanged(old, s)) {
            same += 1;
            continue;
        }
        // small files are looked at; large ones only when they are sent
        let mut plain = false;
        if s.size <= TEXT_MAX {
            match look(&home, s) {
                Ok(l) if l.refused.is_some() => {
                    refused.extend(l.refused.map(|w| (s.rel.clone(), w)));
                    continue;
                }
                Ok(l) => plain = l.text(s.size) && s.size <= left,
                Err(_) => {}
            }
        }
        let t = tops.entry(s.rel.split('/').next().unwrap_or(&s.rel)).or_default();
        let at = if plain { 0 } else { 2 };
        t[at] += 1;
        t[at + 1] += s.size;
        if plain {
            left -= s.size;
        }
    }
    let mut sum = [0u64; 4];
    for (top, t) in &tops {
        sum.iter_mut().zip(t).for_each(|(a, b)| *a += b);
        emit(out, json!({"event": "would_save", "path": push::shown(top), "repository": t[0], "repository_bytes": t[1], "encrypted": t[2], "encrypted_bytes": t[3],
            "message": format!("{}: {} files as they are into the home repository, {} encrypted.", push::shown(top), t[0], t[2])}));
    }
    for h in &g.histories {
        emit(out, json!({"event": "would_save_history", "path": push::shown(h), "message": format!("The history of {} would be saved, encrypted.", push::shown(h))}));
    }
    report(out, "again", g.again.iter().map(|(p, how)| json!({"event": "again", "path": p, "how": how, "message": format!("{p} is not saved: {how}.")})));
    say_refused(out, &refused);
    say_unread(out, &g.unread);
    emit(out, json!({"event": "summary", "dry_run": true, "repository": sum[0], "repository_bytes": sum[1], "encrypted": sum[2], "encrypted_bytes": sum[3], "unchanged": same, "histories": g.histories.len(), "refused": refused.len(), "unreadable_names": g.unreadable_names,
        "message": "Nothing was sent; run again with --yes to save."}));
    Ok(())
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
        let again: String = self.index.again.iter().map(|(p, how)| format!("- `{}`: {}\n", p.replace('`', "'"), how.replace(['\n', '\r'], " "))).collect();
        let readme = "# Your files\n\nWritten by `lifestream files save`. `<computer>.jsonl` lists what is saved and where; `<computer>-again.md` what was not saved because it can be got again.\n\nText files are in `files/`. Everything else is in this repository's releases, encrypted: only your recovery key opens it. `lifestream files restore` brings it all back.\n";
        let index = self.index.render();
        let again = format!("# What can be got again\n\nNot saved: here is how to get each back.\n\n{again}");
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

    /// Send a file's bytes, checking each chunk is the one that was looked at. None: it changed, so it waits for next time.
    fn seal_file(&mut self, path: &Path, hashes: &[[u8; 32]], out: &mut dyn Write) -> Result<Option<Vec<Part>>> {
        let Ok(mut file) = fs::File::open(path) else { return Ok(None) };
        let (mut parts, mut buf) = (Vec::new(), Vec::new());
        for hash in hashes {
            if fill(&mut file, &mut buf, CHUNK).is_err() || <[u8; 32]>::from(Sha256::digest(&buf)) != *hash {
                return Ok(None);
            }
            self.seal(&buf, &mut parts, out)?;
        }
        Ok(Some(parts))
    }

    /// The history of one repository GitHub lacks, as an encrypted bundle. `Ok(false)`: nothing new.
    fn history(&mut self, home: &Path, mine: &[String], rel: &str, out: &mut dyn Write) -> Result<std::result::Result<bool, String>> {
        let dir = home.join(rel);
        let scratch = self.work.join("repo");
        // what goes wrong here is this repository's own; the rest goes on
        let prepared = (|| -> Result<_> {
            let w = Work::new(&scratch, &dir, rel, mine, true, false)?;
            let h = push::history(&w)?;
            let found = w.scan(&h.tips())?;
            let whole = !h.shallow && found.clean();
            let mut refs = push::history_refs(&w, &h, &found, whole)?;
            if let Some(head) = h.head.as_ref().filter(|head| whole && !refs.iter().any(|(_, s)| s == *head)) {
                refs.push((format!("refs/heads/hestia-saved/head-{}", &head[..12]), head.clone()));
            }
            let tips: Vec<String> = refs.iter().map(|(_, s)| s.clone()).collect();
            if !w.scan(&tips)?.clean() {
                bail!("something that must never be sent was still in its history");
            }
            for (name, sha) in &refs {
                let mut c = w.ours();
                c.args(["update-ref", name, sha]);
                vault::run(c, b"")?;
            }
            refs.sort();
            let listed: String = refs.iter().map(|(n, s)| format!("{s} {n}\n")).collect();
            let mut c = push::theirs(&dir);
            c.args(["symbolic-ref", "--short", "-q", "HEAD"]);
            let head = vault::run(c, b"").ok().map(|b| String::from_utf8_lossy(&b).trim().to_string()).filter(|b| whole && refs.iter().any(|(n, _)| *n == format!("refs/heads/{b}")));
            let mut bundle = w.ours();
            bundle.args(["bundle", "create", "--quiet", "-", "--all"]).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
            Ok((refs.is_empty(), sha256(listed.as_bytes()), head, whole, bundle))
        })();
        let (empty, key, head, whole, mut bundle) = match prepared {
            Ok(p) => p,
            Err(e) => return Ok(Err(format!("{e:#}"))),
        };
        if empty {
            self.index.history.remove(rel);
            return Ok(Ok(false));
        }
        let origin = files::origin(&dir).filter(|u| secrets::scan(u.as_bytes()).is_empty());
        let same = self.index.history.values().chain(&self.pending_history).find(|h| h.key == key).cloned();
        if let Some(old) = same {
            let changed = old.path != rel;
            let entry = HistoryEntry { path: rel.to_string(), head, origin, gone: None, ..old };
            if changed {
                self.pending_history.push(entry);
            } else {
                self.index.history.insert(rel.to_string(), entry);
            }
            return Ok(Ok(changed));
        }
        let mut child = bundle.spawn().context("git is not installed")?;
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
        self.pending_history.push(HistoryEntry { path: rel.to_string(), key, size, sha256: hex(&hash.finalize()), parts, head, origin, whole, gone: None });
        Ok(Ok(true))
    }
}

/// The recovery key this run may lock files with. None: the person has to save it first, and was told.
fn recovery_key(out: &mut dyn Write, c: &Ctx, recorded: &BTreeSet<String>, saved_flag: bool) -> Result<Option<String>> {
    let key = match c.key.get().map_err(keyring_said)? {
        Some(s) => Key::parse(&s)?,
        None if !recorded.is_empty() => bail!("this home repository already has files locked with a recovery key; enter it with `lifestream files key use`"),
        None => {
            let key = Key::generate();
            c.key.set(&key.secret()).map_err(keyring_said)?;
            if c.key.get().map_err(keyring_said)?.as_deref() != Some(key.secret().as_str()) {
                bail!("the keyring did not keep the recovery key");
            }
            emit(out, json!({"event": "key_made", "message": "A recovery key was made and put in your keyring. Show it with `lifestream files key show`, keep a copy somewhere other than this computer, then run `lifestream files save --yes --key-saved`. Without it the encrypted files cannot be opened by anyone. Nothing has been sent."}));
            return Ok(None);
        }
    };
    let recipient = key.recipient();
    if !recorded.is_empty() && !recorded.contains(&recipient) {
        bail!("the recovery key in the keyring is not the one these files are locked with");
    }
    let marker = c.data.join("files-key-confirmed");
    let confirmed = recorded.contains(&recipient) || fs::read_to_string(&marker).is_ok_and(|m| m == recipient);
    if !confirmed && !saved_flag {
        emit(out, json!({"event": "key_unconfirmed", "message": "Save a copy of your recovery key first (`lifestream files key show`), then run `lifestream files save --yes --key-saved`. Without it the encrypted files cannot be opened by anyone. Nothing has been sent."}));
        return Ok(None);
    }
    fs::write(&marker, &recipient)?;
    Ok(Some(recipient))
}

/// Save everything. True when all that should be saved was.
pub fn save(out: &mut dyn Write, c: &Ctx, home: &Path, key_saved: bool) -> bool {
    match save_all(out, c, home, key_saved) {
        Ok(ok) => ok,
        Err(e) => {
            let e = format!("{e:#}").replace(c.token, "***");
            emit(out, json!({"event": "failed", "message": format!("The save stopped: {e}. What was already sent is kept.")}));
            false
        }
    }
}

fn save_all(out: &mut dyn Write, c: &Ctx, home: &Path, key_saved: bool) -> Result<bool> {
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
    let done = in_work(out, c, &home, t, &user, &work, key_saved);
    let _ = fs::remove_dir_all(&work);
    done
}

fn in_work(out: &mut dyn Write, c: &Ctx, home: &Path, t: Target, user: &str, work: &Path, key_saved: bool) -> Result<bool> {
    let hub = Hub { token: c.token, ep: c.ep, full: t.full, user: user.to_string() };
    let mut s = Session { c, hub, repo: t.repo, branch: t.branch, work: work.to_path_buf(), index: Index::default(), others: vec![], piece: None, pending: vec![], pending_history: vec![], staged: vec![], uploaded: 0 };
    s.pull()?;
    let mut indexes = s.repo.indexes()?;
    let recorded: BTreeSet<String> = indexes.values().map(|i| i.recipient.clone()).filter(|r| !r.is_empty()).collect();
    let Some(recipient) = recovery_key(out, c, &recorded, key_saved)? else { return Ok(false) };
    s.index = indexes.remove(c.machine).unwrap_or_default();
    s.index.recipient = recipient;
    s.others = indexes.into_values().collect();
    s.drop_lost_pieces(out)?;

    let mine = files::own_rules(home)?;
    let g = gather(home, Some(user))?;
    let mut refused = g.refused.clone();
    let mut failed: Vec<(String, String)> = Vec::new();

    // what is listed and no longer among the files: deleted ones are kept, the rest is no longer sent
    let now = chrono::Utc::now().timestamp();
    let present: HashSet<&str> = g.sources.iter().map(|f| f.rel.as_str()).collect();
    let deleted = |rel: &str| matches!(fs::symlink_metadata(home.join(rel)), Err(e) if e.kind() == ErrorKind::NotFound);
    let readable = |rel: &str| home.join(rel).parent().is_some_and(|p| fs::read_dir(p).is_ok());
    let kept_as_is = |rel: &str| g.unread.iter().any(|u| coverage::covered_by(std::slice::from_ref(u), rel));
    let missing: Vec<String> = s.index.files.keys().filter(|k| !present.contains(k.as_str()) && !kept_as_is(k)).cloned().collect();
    for rel in missing {
        if deleted(&rel) {
            if let Some(e) = s.index.files.get_mut(&rel) {
                e.gone.get_or_insert(now);
            }
        } else if readable(&rel) {
            s.forget(&rel)?;
        }
    }
    let histories: Vec<String> = s.index.history.keys().filter(|k| !g.histories.contains(k) && !kept_as_is(k)).cloned().collect();
    for rel in histories {
        if deleted(&rel) {
            if let Some(e) = s.index.history.get_mut(&rel) {
                e.gone.get_or_insert(now);
            }
        } else {
            s.index.history.remove(&rel);
        }
    }
    s.index.again = g.again.clone();

    // text first, in batches; the rest is remembered for the encrypted pieces
    let mut left = room(home, &s.repo.0);
    let (mut plain, mut same, mut batch) = (0u64, 0u64, 0usize);
    let mut sealed: Vec<(&Source, String, Vec<[u8; 32]>)> = Vec::new();
    for f in &g.sources {
        if s.index.files.get(&f.rel).is_some_and(|old| unchanged(old, f)) {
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
        if let Some(why) = l.refused {
            s.forget(&f.rel)?;
            refused.insert(f.rel.clone(), why);
            continue;
        }
        let entry = FileEntry { path: f.rel.clone(), size: f.size, sha256: l.sha.clone(), mtime: f.mtime, exec: f.exec, git: None, parts: vec![], gone: None };
        if l.text(f.size) && f.size <= left {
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
            None => sealed.push((f, l.sha, l.hashes)),
        }
    }
    s.record("files: text files and the list of saved files")?;

    let mut encrypted = 0u64;
    let mut sent: HashMap<String, Vec<Part>> = HashMap::new();
    for (f, sha, hashes) in sealed {
        let parts = match sent.get(&sha) {
            Some(p) => Some(p.clone()),
            None => s.seal_file(&home.join(&f.rel), &hashes, out)?,
        };
        let Some(parts) = parts else {
            failed.push((f.rel.clone(), "it changed while it was being sent".into()));
            continue;
        };
        sent.insert(sha.clone(), parts.clone());
        if s.index.files.get(&f.rel).is_some_and(|o| o.git.is_some()) {
            s.drop_copy(&f.rel)?;
        }
        s.pending.push(FileEntry { path: f.rel.clone(), size: f.size, sha256: sha, mtime: f.mtime, exec: f.exec, git: None, parts, gone: None });
        encrypted += 1;
    }
    let mut histories = 0u64;
    for rel in &g.histories {
        match s.history(home, &mine, rel, out)? {
            Ok(new) => histories += u64::from(new),
            Err(e) => failed.push((rel.clone(), format!("its history was not saved: {e}"))),
        }
    }
    s.flush(out)?;
    s.record("files: the list of saved files")?;

    say_refused(out, &refused);
    say_unread(out, &g.unread);
    report(out, "failed", failed.iter().map(|(p, why)| {
        let p = push::shown(p);
        json!({"event": "failed", "path": p, "message": format!("{p} was not saved: {why}.")})
    }));
    let not_saved = failed.len() + g.unread.len();
    let message = match not_saved {
        0 => "Your files are saved in your home repository. Not among them: private places, chats, secrets, ignored files and hidden app data. Keep your recovery key safe.".to_string(),
        n => format!("Saved, except {n} that could not be."),
    };
    emit(out, json!({"event": "summary", "repository": plain, "encrypted": encrypted, "pieces": s.uploaded, "histories": histories, "unchanged": same, "refused": refused.len(), "failed": not_saved, "unreadable_names": g.unreadable_names, "message": message}));
    Ok(not_saved == 0)
}

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
