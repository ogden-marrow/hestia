//! `lifestream files restore` and `verify`: what `files save` sent (#362, slice 3), brought back or checked.
//!
//! Rules enforced here:
//!  * Nothing of the person's is ever overwritten: a file that is already there is left as it is, and no link is written
//!    through. (Inside a repository this very run cloned, the saved changes replace what the clone brought.)
//!  * The list of saved files comes from GitHub and is not trusted: only plain paths under the destination, none in a
//!    hidden folder of it (where programs start things by themselves) or in a private place.
//!  * A file is put in place only when its bytes match what was recorded.
//!  * AI chat transcripts go into a folder of their own, never back into the folders they came from.
//!  * The passphrase is asked only when something encrypted is needed, and before anything is written.

use crate::auth::{emit, whoami};
use crate::passphrase;
use crate::save::Ctx;
use crate::vault::{self, hex, http, sha256, FileEntry, HistoryEntry, Hub, Index, Key, Part, Repo, KEY_FILE};
use crate::{files, saves, worth};
use age::secrecy::ExposeSecret;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

pub struct Options {
    /// the folder to restore into
    pub to: PathBuf,
    /// only this file or folder
    pub only: Option<String>,
    /// whose files (a computer name), when the repository holds several
    pub from: Option<String>,
    /// leave out what had been deleted by the time of the last save
    pub skip_deleted: bool,
    pub yes: bool,
}

/// What was saved, and the way to it.
struct Saved<'a> {
    hub: Hub<'a>,
    repo: Repo,
    indexes: BTreeMap<String, Index>,
}

fn open<'a>(c: &'a Ctx, home: &Path) -> Result<Saved<'a>> {
    let user = whoami(c.ep, c.token).map_err(http)?.ok_or_else(|| anyhow!("you are not signed in to GitHub"))?;
    let dir = files::home_repo(home);
    if !dir.join(".git").is_dir() {
        bail!("there is no home repository at {}; sign in to Hestia and get it first", dir.display());
    }
    let repo = Repo(fs::canonicalize(dir)?);
    let url = repo.text(&["remote", "get-url", "origin"]).map_err(|_| anyhow!("the home repository has no copy on GitHub"))?;
    let prefixes = ["https://github.com/".to_string(), "git@github.com:".to_string(), format!("{}/", c.git_base)];
    let full = prefixes.iter().find_map(|p| url.strip_prefix(p.as_str())).map(|s| s.trim_end_matches(".git").to_string());
    let full = full.filter(|f| crate::ghrepo::valid_full_name(f)).context("the home repository's copy is not on GitHub")?;
    let hub = Hub { token: c.token, ep: c.ep, full, user };
    hub.check()?;
    let indexes = repo.indexes()?;
    if indexes.is_empty() {
        bail!("nothing has been saved from any computer yet");
    }
    Ok(Saved { hub, repo, indexes })
}

/// The recovery key, opened with the passphrase. Three tries.
fn unlock(out: &mut dyn Write, c: &Ctx, s: &Saved, recipient: &str) -> Result<Key> {
    let locked = s.repo.committed(KEY_FILE)?.with_context(|| format!("the home repository has no recovery key ({KEY_FILE})"))?;
    for attempt in 1..=3 {
        let typed = c.ask.ask("Passphrase for your saved files: ")?;
        if let Some(text) = passphrase::unlock(&locked, &typed)? {
            let key = Key::parse(text.expose_secret())?;
            if key.recipient() != recipient {
                bail!("the recovery key in the repository is not the one these files are locked with");
            }
            return Ok(key);
        }
        if attempt < 3 {
            emit(out, json!({"event": "wrong_passphrase", "message": "That is not the passphrase. Try again."}));
        }
    }
    bail!("that is not the passphrase")
}

/// Plain parts, no repository's own folder, nothing that is never saved.
fn plain_path(rel: &str) -> bool {
    let parts: Vec<Component> = Path::new(rel).components().collect();
    !parts.is_empty()
        && parts.iter().all(|c| matches!(c, Component::Normal(n) if !n.eq_ignore_ascii_case(".git")))
        && !rel.starts_with('/')
        && worth::never(rel, &[]).is_none()
}

/// A path the list may name: plain, and nothing hidden at the top (where programs start things by themselves).
fn safe(rel: &str) -> bool {
    plain_path(rel) && !rel.starts_with('.')
}

/// Where a saved file goes, under the destination. None: the list names something it may not.
fn destination(f: &FileEntry) -> Option<String> {
    // chats, and the game saves that came out of hidden folders, which are never written into
    let apart = match (f.chat, f.path.starts_with('.')) {
        (true, _) => worth::CHATS_DIR,
        (false, true) => saves::GAMES_DIR,
        (false, false) => return safe(&f.path).then(|| f.path.clone()),
    };
    // folders keep their names, without the dots that would hide them
    let shown: Vec<&str> = f.path.split('/').map(|p| p.trim_start_matches('.')).map(|p| if p.is_empty() { "_" } else { p }).collect();
    plain_path(&f.path).then(|| format!("{apart}/{}", shown.join("/")))
}

fn within(rel: &str, only: &Option<String>) -> bool {
    only.as_deref().is_none_or(|o| {
        let o = o.trim_matches('/');
        rel == o || rel.strip_prefix(o).is_some_and(|r| r.starts_with('/'))
    })
}

/// Is there something at `to/rel`, or a link or file where one of its folders should be?
fn taken(to: &Path, rel: &str) -> bool {
    let mut at = to.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, p) in parts.iter().enumerate() {
        at.push(p);
        match fs::symlink_metadata(&at) {
            Ok(m) if i + 1 < parts.len() && m.is_dir() => {}
            Ok(_) => return true,
            Err(e) => return e.kind() != ErrorKind::NotFound,
        }
    }
    false
}

/// The folder `to/rel/..`, made as needed, never through a link.
fn folder_of(to: &Path, rel: &str) -> Result<PathBuf> {
    let mut at = to.to_path_buf();
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.pop();
    for p in parts {
        at.push(p);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => bail!("something is in the way of a folder"),
            Err(_) => fs::create_dir(&at)?,
        }
    }
    Ok(at)
}

/// A new file beside where `rel` goes, under a name nobody has.
fn part_file(to: &Path, rel: &str) -> Result<PathBuf> {
    let path = folder_of(to, rel)?.join(format!(".hestia-restoring-{}", vault::random_name()?));
    fs::File::options().write(true).create_new(true).mode(0o600).open(&path)?;
    Ok(path)
}

/// Give the finished file its name, only if nothing has it (or `replace`: it is a repository this run cloned). The
/// temporary name goes either way.
fn place(part: &Path, to: &Path, rel: &str, f: &FileEntry, replace: bool) -> Result<bool> {
    fs::set_permissions(part, fs::Permissions::from_mode(if f.exec { 0o755 } else { 0o644 }))?;
    if let Ok(nanos) = u64::try_from(f.mtime) {
        fs::File::options().write(true).open(part)?.set_modified(UNIX_EPOCH + Duration::from_nanos(nanos))?;
    }
    let target = to.join(rel);
    if replace {
        // renaming takes the place of a link, never writes through it
        fs::rename(part, &target)?;
        return Ok(true);
    }
    let done = match fs::hard_link(part, &target) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
        // a drive without hard links
        Err(_) if fs::symlink_metadata(&target).is_err() => {
            fs::rename(part, &target)?;
            return Ok(true);
        }
        Err(_) => false,
    };
    fs::remove_file(part)?;
    Ok(done)
}

/// Download one piece and check it is the one that was sent.
fn fetch(s: &Saved, index: &Index, id: &str, work: &Path) -> Result<PathBuf> {
    let p = index.pieces.get(id).context("the list of saved files names a piece it does not describe")?;
    let path = work.join("piece.age");
    s.hub.download(p.asset, &path)?;
    if vault::file_sha256(&path)? != p.sha256 {
        bail!("a piece on GitHub is not what was sent");
    }
    Ok(path)
}

/// The pieces these runs of bytes are in, each after every piece holding an earlier part of one of them.
fn in_order<'a>(wanted: impl Iterator<Item = &'a [Part]>) -> Vec<String> {
    let mut after: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for parts in wanted {
        for p in parts {
            after.entry(&p.piece).or_default();
        }
        for pair in parts.windows(2) {
            after.entry(&pair[1].piece).or_default().insert(&pair[0].piece);
        }
    }
    let mut done = Vec::new();
    while !after.is_empty() {
        let next = after.iter().find(|(_, before)| before.iter().all(|b| !after.contains_key(b))).or_else(|| after.iter().next()).map(|(id, _)| *id);
        let Some(next) = next else { break };
        after.remove(next);
        done.push(next.to_string());
    }
    done
}

/// (what wants it, the offset in that thing, the bytes)
type Give<'a> = dyn FnMut(usize, u64, &[u8]) -> Result<()> + 'a;

/// Read one piece once, handing each wanted run of bytes to `give(what wants it, offset in that thing, bytes)`.
/// `wants` is the parts of each thing; things that share bytes get the same ones.
fn read_piece(plain: &mut impl Read, id: &str, wants: &[&[Part]], give: &mut Give) -> Result<()> {
    // (start, length) in the piece to who wants it and at which offset
    let mut runs: BTreeMap<(u64, u64), Vec<(usize, u64)>> = BTreeMap::new();
    for (i, parts) in wants.iter().enumerate() {
        let mut offset = 0;
        for p in parts.iter() {
            if p.piece == id {
                runs.entry((p.at, p.len)).or_default().push((i, offset));
            }
            offset += p.len;
        }
    }
    let (mut pos, mut buf) = (0u64, Vec::new());
    for ((at, len), who) in runs {
        if at < pos {
            bail!("the list of saved files is damaged");
        }
        std::io::copy(&mut plain.take(at - pos), &mut std::io::sink())?;
        let mut done = 0;
        while done < len {
            buf.clear();
            plain.take((len - done).min(1 << 20)).read_to_end(&mut buf).context("a piece could not be decrypted: it is damaged")?;
            if buf.is_empty() {
                bail!("a piece is shorter than it should be");
            }
            for (i, offset) in &who {
                give(*i, offset + done, &buf)?;
            }
            done += buf.len() as u64;
        }
        pos = at + len;
    }
    Ok(())
}

/// A file with no pieces: the repository holds it as it is, or it is empty.
fn plain_bytes(s: &Saved, f: &FileEntry) -> Result<Vec<u8>> {
    match f.git.as_deref() {
        Some(g) => s.repo.blob(g),
        None if f.size == 0 => Ok(Vec::new()),
        None => bail!("the list does not say where it is"),
    }
}

/// Put the bytes of `things` (each a list of parts) into the files `into`. The reason, for each that failed.
fn assemble(s: &Saved, index: &Index, k: &Key, work: &Path, things: &[&[Part]], into: &[PathBuf], out: &mut dyn Write) -> Vec<Option<String>> {
    let mut failed: Vec<Option<String>> = vec![None; things.len()];
    for id in in_order(things.iter().copied()) {
        let read = fetch(s, index, &id, work).and_then(|path| {
            let mut plain = vault::open_piece(&path, k)?;
            read_piece(&mut plain, &id, things, &mut |i, offset, bytes| {
                let mut f = fs::File::options().write(true).open(&into[i])?;
                f.seek(SeekFrom::Start(offset))?;
                Ok(f.write_all(bytes)?)
            })
        });
        let _ = fs::remove_file(work.join("piece.age"));
        match read {
            Ok(()) => emit(out, json!({"event": "downloaded", "piece": id})),
            Err(e) => {
                for (i, parts) in things.iter().enumerate() {
                    if parts.iter().any(|p| p.piece == id) {
                        failed[i].get_or_insert_with(|| format!("{e:#}"));
                    }
                }
            }
        }
    }
    failed
}

/// Put a repository's history back beside the files already restored.
fn history(to: &Path, h: &HistoryEntry, bundle: &Path) -> Result<String> {
    let dir = to.join(&h.path);
    folder_of(to, &format!("{}/x", h.path))?;
    let kept = format!("{}.history.bundle", h.path);
    if fs::symlink_metadata(dir.join(".git")).is_ok() {
        if taken(to, &kept) {
            return Ok(format!("{} is already a git repository; nothing was changed", h.path));
        }
        fs::copy(bundle, to.join(&kept))?;
        return Ok(format!("{} is already a git repository, so its saved history is beside it in {kept}", h.path));
    }
    let repo = Repo(dir);
    let head = h.head.as_deref().filter(|b| !b.starts_with('-') && !b.contains(".."));
    let mut init = vec!["init", "-q", "--template="];
    if let Some(b) = head {
        init.extend(["-b", b]);
    }
    repo.text(&init)?;
    let bundle = bundle.to_str().context("the temporary folder's name is not text")?;
    repo.text(&["fetch", "-q", "--update-head-ok", "--no-tags", bundle, "+refs/*:refs/*"])?;
    // the index matches the history; the files stay exactly as they were restored
    if head.is_some() {
        repo.text(&["reset", "-q"])?;
    }
    if let Some(url) = h.origin.as_deref().filter(|u| u.starts_with("https://") || u.starts_with("git@") || u.starts_with("ssh://")) {
        repo.text(&["remote", "add", "origin", url])?;
    }
    Ok(if h.whole {
        format!("{} has its history again", h.path)
    } else {
        format!("{}: the files of each branch and stash are back as branches (git branch -a); their history held something that is never sent", h.path)
    })
}

/// Nothing is there, or only an empty folder.
fn vacant(to: &Path, rel: &str) -> bool {
    !taken(to, rel) || fs::symlink_metadata(to.join(rel)).is_ok_and(|m| m.is_dir()) && fs::read_dir(to.join(rel)).is_ok_and(|mut d| d.next().is_none())
}

/// git for cloning `url` again, set up as the person has it (so large files tracked with LFS come too), and for GitHub
/// with the sign-in from the keyring.
fn cloning(c: &Ctx, url: &str) -> Result<(std::process::Command, String)> {
    let base = format!("{}/", c.git_base);
    let github = ["https://github.com/", "git@github.com:", "ssh://git@github.com/", base.as_str()].iter().find_map(|p| url.strip_prefix(p));
    let mut git = std::process::Command::new("git");
    git.args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"]).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(path) = github {
        let exe = c.exe.to_string_lossy();
        if exe.contains('\'') {
            bail!("the Hestia program path has a quote in it");
        }
        git.args(["-c", "credential.helper=", "-c"]).arg(format!("credential.helper=!'{exe}' auth git-credential"));
        return Ok((git, format!("{}/{path}", c.git_base)));
    }
    if !["https://", "ssh://", "git@"].iter().any(|p| url.starts_with(p)) {
        bail!("its address is not one that is cloned from");
    }
    Ok((git, url.to_string()))
}

/// Clone the repository again into `dir`, bring back the unsent commits and check out what was checked out. What could
/// not be done exactly is returned in words.
fn rebuild(c: &Ctx, dir: &Path, h: &HistoryEntry, bundle: Option<&Path>) -> Result<Option<String>> {
    let url = h.clone.as_deref().context("it has no address")?;
    let (mut git, from) = cloning(c, url)?;
    git.args(["clone", "--quiet", "--no-checkout", "--template=", "--"]).arg(&from).arg(dir);
    vault::run(git, b"").with_context(|| format!("{url} could not be cloned"))?;
    let repo = Repo(dir.to_path_buf());
    repo.text(&["remote", "set-url", "origin", url])?;
    let mut left = None;
    if let Some(b) = bundle {
        let b = b.to_str().context("the temporary folder's name is not text")?;
        if repo.text(&["fetch", "-q", "--update-head-ok", "--no-tags", b, "+refs/*:refs/*"]).is_err() {
            left = Some("its unsent commits do not fit what the remote has now");
        }
    }
    let commit = h.commit.as_deref().filter(|c| c.len() >= 40 && c.bytes().all(|b| b.is_ascii_hexdigit()));
    let branch = h.head.as_deref().filter(|b| !b.starts_with('-') && !b.contains(".."));
    let out = match (commit, branch) {
        (Some(commit), Some(branch)) => repo.text(&["checkout", "-q", "-f", "-B", branch, commit]),
        (Some(commit), None) => repo.text(&["checkout", "-q", "-f", "--detach", commit]),
        (None, _) => repo.text(&["checkout", "-q", "-f"]),
    };
    if out.is_err() {
        repo.text(&["checkout", "-q", "-f"])?;
        left = Some("the commit it was on is no longer there, so it has the remote's default branch");
    } else if let (Some(commit), Some(_)) = (commit, branch) {
        // the name it was carried under, when the branch now holds it
        let _ = repo.text(&["update-ref", "-d", &format!("refs/heads/hestia-saved/head-{}", &commit[..12])]);
    }
    Ok(left.map(str::to_string))
}

/// Does the repository at `dir` already hold the saved commit and everything the bundle carries?
fn holds(dir: &Path, h: &HistoryEntry, bundle: Option<&Path>) -> bool {
    if !dir.join(".git").exists() {
        return false;
    }
    let repo = Repo(dir.to_path_buf());
    let has = |sha: &str| repo.text(&["cat-file", "-e", &format!("{sha}^{{object}}")]).is_ok();
    let carried = bundle.and_then(|b| b.to_str()).map(|b| repo.text(&["bundle", "list-heads", b]));
    h.commit.as_deref().is_none_or(has)
        && match carried {
            None => true,
            Some(Ok(list)) => list.lines().filter(|l| !l.contains("refs/heads/hestia-saved/head-")).filter_map(|l| l.split(' ').next()).all(has),
            Some(Err(_)) => false,
        }
}

/// Files that were deleted and not committed go again from a fresh clone.
fn delete(dir: &Path, h: &HistoryEntry) {
    for rel in h.deleted.iter().filter(|r| plain_path(r)) {
        let at = dir.join(rel);
        // only when every folder on the way is a real one
        let straight = at.parent().and_then(|p| fs::canonicalize(p).ok()).as_deref() == at.parent();
        if straight && fs::symlink_metadata(&at).is_ok_and(|m| !m.is_dir()) {
            let _ = fs::remove_file(&at);
        }
    }
}

/// The computer whose files are meant.
fn choose<'a>(s: &'a Saved, from: Option<&str>, this: &str) -> Result<&'a Index> {
    let names: Vec<&str> = s.indexes.keys().map(String::as_str).collect();
    let name = match from {
        Some(f) => f,
        None if s.indexes.contains_key(this) => this,
        None if names.len() == 1 => names[0],
        None => bail!("files of several computers are saved ({}); say which with --from", names.join(", ")),
    };
    s.indexes.get(name).with_context(|| format!("nothing was saved from a computer called {name} (there is: {})", names.join(", ")))
}

/// One saved file and where it goes.
struct Wanted<'a> {
    f: &'a FileEntry,
    dest: String,
    /// inside a repository this run cloned
    replace: bool,
}

/// Bring back what was saved. A dry run unless `yes`.
pub fn restore(out: &mut dyn Write, c: &Ctx, home: &Path, o: &Options) -> bool {
    match restore_all(out, c, home, o) {
        Ok(ok) => ok,
        Err(e) => {
            emit(out, json!({"event": "failed", "message": format!("Nothing more was restored: {e:#}.").replace(c.token, "***")}));
            false
        }
    }
}

fn restore_all(out: &mut dyn Write, c: &Ctx, home: &Path, o: &Options) -> Result<bool> {
    let s = open(c, home)?;
    let index = choose(&s, o.from.as_deref(), c.machine)?;
    let mut to = fs::canonicalize(&o.to).unwrap_or_else(|_| o.to.clone());
    let histories: Vec<&HistoryEntry> = index.history.values().filter(|h| within(&h.path, &o.only) && safe(&h.path) && !(o.skip_deleted && h.gone.is_some())).collect();
    // parents come before what is inside them
    let cloned: BTreeMap<&str, &HistoryEntry> = histories.iter().filter(|h| h.clone.is_some()).map(|h| (h.path.as_str(), *h)).collect();
    let (mut there, mut deleted, mut refused) = (0u64, 0u64, 0u64);
    let mut wanted: Vec<Wanted> = Vec::new();
    let mut changes: BTreeMap<&str, Vec<&FileEntry>> = BTreeMap::new();
    for f in index.files.values().filter(|f| within(&f.path, &o.only)) {
        if o.skip_deleted && f.gone.is_some() {
            deleted += 1;
            continue;
        }
        let Some(dest) = destination(f) else {
            refused += 1;
            continue;
        };
        let inside = f.repo.as_deref().filter(|r| !f.chat && f.path.strip_prefix(r).is_some_and(|x| x.starts_with('/')));
        match inside.and_then(|r| cloned.get_key_value(r)) {
            Some((root, _)) => changes.entry(root).or_default().push(f),
            None if taken(&to, &dest) => there += 1,
            None => wanted.push(Wanted { f, dest, replace: false }),
        }
    }
    let all = || wanted.iter().map(|w| w.f).chain(changes.values().flatten().copied());
    let count = all().count();
    let bytes: u64 = all().map(|f| f.size).sum();
    let chats = all().filter(|f| f.chat).count();
    if !o.yes {
        for h in cloned.values() {
            let message = match vacant(&to, &h.path) {
                true => format!("{} would be cloned from {} and its saved changes put back.", h.path, h.clone.as_deref().unwrap_or_default()),
                false => format!("{} is already there: it would be left as it is, and saved changes it does not have put beside it.", h.path),
            };
            emit(out, json!({"event": "would_clone", "path": h.path, "from": h.clone, "message": message}));
        }
        for (path, how) in index.again.iter().filter(|(p, _)| within(p, &o.only)).take(200) {
            emit(out, json!({"event": "again", "path": path, "how": how}));
        }
        emit(out, json!({"event": "summary", "dry_run": true, "files": count, "bytes": bytes, "chats": chats, "already_there": there, "histories": histories.len(), "deleted_left_out": deleted, "refused": refused,
            "message": format!("{count} files would be restored into {}; nothing was written. Run again with --yes.", to.display())}));
        return Ok(true);
    }
    // the passphrase comes first: without it nothing is written at all
    let needs_key = all().any(|f| !f.parts.is_empty()) || histories.iter().any(|h| !h.parts.is_empty());
    let k = if needs_key { Some(unlock(out, c, &s, &index.recipient)?) } else { None };
    fs::create_dir_all(&to)?;
    to = fs::canonicalize(&to)?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
    let work = c.data.join(format!("files-restore-{}", vault::random_name()?));
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let done = (|| -> Result<bool> {
        let (mut restored, mut failed) = (0u64, 0u64);
        let mut fail = |out: &mut dyn Write, path: &str, why: &str| {
            failed += 1;
            emit(out, json!({"event": "failed", "path": path, "message": format!("{path} was not restored: {why}.")}));
        };
        // the bundle of one history, downloaded, opened and checked
        let bundle_of = |out: &mut dyn Write, h: &HistoryEntry, name: &str| -> Result<Option<PathBuf>> {
            let Some(k) = k.as_ref().filter(|_| !h.parts.is_empty()) else { return Ok(None) };
            let bundle = work.join(name);
            fs::File::create(&bundle)?;
            if let Some(why) = assemble(&s, index, k, &work, &[h.parts.as_slice()], std::slice::from_ref(&bundle), out).pop().flatten() {
                bail!(why);
            }
            if vault::file_sha256(&bundle)? != h.sha256 {
                bail!("what came back is not what was saved");
            }
            Ok(Some(bundle))
        };

        // repositories are cloned first, so their changes have somewhere to go
        for (n, (root, h)) in cloned.iter().enumerate() {
            let bundle = match bundle_of(out, h, &format!("{n}.bundle")) {
                Ok(b) => b,
                Err(e) => {
                    fail(out, root, &format!("its unsent commits: {e:#}"));
                    None
                }
            };
            let files = changes.remove(root).unwrap_or_default();
            let dir = to.join(root);
            if vacant(&to, root) {
                let back = folder_of(&to, &format!("{root}/x")).and_then(|_| rebuild(c, &dir, h, bundle.as_deref()));
                match back {
                    Ok(left) => {
                        delete(&dir, h);
                        wanted.extend(files.iter().filter_map(|f| Some(Wanted { f, dest: destination(f)?, replace: true })));
                        match left {
                            None => emit(out, json!({"event": "history", "path": root, "message": format!("{root} was cloned again, with what had not been sent.")})),
                            Some(why) => {
                                if let Some(b) = &bundle {
                                    let kept = format!("{root}.unsent.bundle");
                                    if !taken(&to, &kept) {
                                        fs::copy(b, to.join(&kept))?;
                                    }
                                }
                                fail(out, root, &format!("{why}; what was saved of it is in {root}.unsent.bundle beside it"));
                            }
                        }
                        continue;
                    }
                    Err(e) => {
                        let _ = fs::remove_dir(&dir); // only what a clone that failed left empty
                        fail(out, root, &format!("{e:#}; its saved changes are in {root}.saved-changes"));
                    }
                }
            }
            // there already (or not clonable): nothing in it is touched
            let matches = |f: &FileEntry| destination(f).is_some_and(|d| vault::file_sha256(&to.join(d)).is_ok_and(|x| x == f.sha256));
            let differing: Vec<&FileEntry> = files.iter().copied().filter(|f| !matches(f)).collect();
            there += (files.len() - differing.len()) as u64;
            let complete = holds(&dir, h, bundle.as_deref());
            if differing.is_empty() && complete && h.deleted.iter().all(|d| !dir.join(d).exists()) {
                emit(out, json!({"event": "history", "path": root, "message": format!("{root} is already there with everything that was saved of it.")}));
                continue;
            }
            for f in differing {
                let dest = format!("{root}.saved-changes{}", &f.path[root.len()..]);
                match taken(&to, &dest) {
                    true => there += 1,
                    false => wanted.push(Wanted { f, dest, replace: false }),
                }
            }
            let kept = format!("{root}.unsent.bundle");
            if let Some(b) = bundle.as_deref().filter(|_| !complete && !taken(&to, &kept)) {
                folder_of(&to, &kept)?;
                fs::copy(b, to.join(&kept))?;
            }
            let gone = if h.deleted.is_empty() { String::new() } else { format!(" Deleted when it was saved: {}.", h.deleted.join(", ")) };
            emit(out, json!({"event": "history", "path": root, "message": format!("{root} was left as it is. Saved changes it does not have are in {root}.saved-changes, and unsent commits in {kept}.{gone}")}));
        }

        let mut finish = |out: &mut dyn Write, w: &Wanted, part: &Path| -> Option<String> {
            if vault::file_sha256(part).ok().as_deref() != Some(w.f.sha256.as_str()) {
                let _ = fs::remove_file(part);
                return Some("what came back is not what was saved".into());
            }
            match place(part, &to, &w.dest, w.f, w.replace) {
                Ok(true) => restored += 1,
                Ok(false) => emit(out, json!({"event": "kept", "path": w.dest, "message": format!("{} is already there and was left as it is.", w.dest)})),
                Err(e) => return Some(format!("{e:#}")),
            }
            None
        };

        // the plain files come straight from the repository
        for w in wanted.iter().filter(|w| w.f.parts.is_empty()) {
            let made = (|| -> Result<PathBuf> {
                let data = plain_bytes(&s, w.f)?;
                if sha256(&data) != w.f.sha256 {
                    bail!("the repository's copy is not what was saved");
                }
                let part = part_file(&to, &w.dest)?;
                fs::write(&part, data)?;
                Ok(part)
            })();
            match made {
                Ok(part) => {
                    if let Some(why) = finish(out, w, &part) {
                        fail(out, &w.dest, &why);
                    }
                }
                Err(e) => fail(out, &w.dest, &format!("{e:#}")),
            }
        }

        if let Some(k) = &k {
            let (mut files, mut into) = (Vec::new(), Vec::new());
            for w in wanted.iter().filter(|w| !w.f.parts.is_empty()) {
                match part_file(&to, &w.dest) {
                    Ok(p) => {
                        files.push(w);
                        into.push(p);
                    }
                    Err(e) => fail(out, &w.dest, &format!("{e:#}")),
                }
            }
            let things: Vec<&[Part]> = files.iter().map(|w| w.f.parts.as_slice()).collect();
            for ((w, part), bad) in files.iter().zip(&into).zip(assemble(&s, index, k, &work, &things, &into, out)) {
                match bad {
                    Some(why) => {
                        let _ = fs::remove_file(part);
                        fail(out, &w.dest, &why);
                    }
                    None => {
                        if let Some(why) = finish(out, w, part) {
                            fail(out, &w.dest, &why);
                        }
                    }
                }
            }
        }
        // repositories saved whole get their history beside the files
        for h in histories.iter().filter(|h| h.clone.is_none() && !h.parts.is_empty()) {
            let back = bundle_of(out, h, "history.bundle").and_then(|b| b.context("there is nothing to open it with")).and_then(|b| history(&to, h, &b));
            match back {
                Ok(message) => emit(out, json!({"event": "history", "path": h.path, "message": message})),
                Err(e) => fail(out, &h.path, &format!("its history: {e:#}")),
            }
            let _ = fs::remove_file(work.join("history.bundle"));
        }
        for (path, how) in index.again.iter().filter(|(p, _)| within(p, &o.only)).take(200) {
            emit(out, json!({"event": "again", "path": path, "how": how}));
        }
        let apart = if chats > 0 { format!(" AI chats are in {}.", worth::CHATS_DIR) } else { String::new() };
        emit(out, json!({"event": "summary", "restored": restored, "already_there": there, "failed": failed, "refused": refused, "deleted_left_out": deleted,
            "message": format!("Restored {restored} files into {}; {there} were already there and were left as they are.{apart}", to.display())}));
        Ok(failed == 0)
    })();
    let _ = fs::remove_dir_all(&work);
    done
}

/// Check that what the lists name is on GitHub. `full` downloads every piece and checks every file in it.
pub fn verify(out: &mut dyn Write, c: &Ctx, home: &Path, full: bool) -> bool {
    match verify_all(out, c, home, full) {
        Ok(ok) => ok,
        Err(e) => {
            emit(out, json!({"event": "failed", "message": format!("Could not check: {e:#}.").replace(c.token, "***")}));
            false
        }
    }
}

fn verify_all(out: &mut dyn Write, c: &Ctx, home: &Path, full: bool) -> Result<bool> {
    let s = open(c, home)?;
    let (mut files, mut pieces) = (0u64, 0u64);
    let mut opened: Option<(String, Key)> = None;
    let mut bad: Vec<Value> = Vec::new();
    let mut wrong = |path: &str, why: String| bad.push(json!({"event": "failed", "path": path, "message": format!("{path}: {why}.")}));
    for index in s.indexes.values() {
        // what each thing is: (name, size, sha256, parts)
        let sealed: Vec<(&str, u64, &str, &[Part])> = index.files.values().filter(|f| !f.parts.is_empty()).map(|f| (f.path.as_str(), f.size, f.sha256.as_str(), f.parts.as_slice()))
            .chain(index.history.values().filter(|h| !h.parts.is_empty()).map(|h| (h.path.as_str(), h.size, h.sha256.as_str(), h.parts.as_slice())))
            .collect();
        for f in index.files.values().filter(|f| f.parts.is_empty()) {
            files += 1;
            match plain_bytes(&s, f) {
                Ok(data) if sha256(&data) == f.sha256 => {}
                _ => wrong(&f.path, "the repository does not hold what was saved".into()),
            }
        }
        for (name, size, _, parts) in &sealed {
            files += 1;
            if parts.iter().map(|p| p.len).sum::<u64>() != *size || parts.iter().any(|p| !index.pieces.contains_key(&p.piece)) {
                wrong(name, "the list of its pieces is incomplete".into());
            }
        }
        let used: BTreeSet<&str> = sealed.iter().flat_map(|t| t.3.iter().map(|p| p.piece.as_str())).collect();
        for p in index.pieces.values().filter(|p| used.contains(p.id.as_str())) {
            pieces += 1;
            if s.hub.asset_size(p.asset)? != Some(p.size) {
                wrong(&p.id, "this piece is missing or cut short on GitHub".into());
            }
        }
        if !full || sealed.is_empty() {
            continue;
        }
        if opened.as_ref().is_none_or(|(r, _)| *r != index.recipient) {
            opened = Some((index.recipient.clone(), unlock(out, c, &s, &index.recipient)?));
        }
        let Some((_, k)) = &opened else { continue };
        fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
        let work = c.data.join(format!("files-restore-{}", vault::random_name()?));
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        let things: Vec<&[Part]> = sealed.iter().map(|t| t.3).collect();
        let mut hashes: HashMap<usize, (Sha256, u64)> = HashMap::new();
        for id in in_order(things.iter().copied()) {
            let read = fetch(&s, index, &id, &work).and_then(|path| {
                let mut plain = vault::open_piece(&path, k)?;
                read_piece(&mut plain, &id, &things, &mut |i, offset, bytes| {
                    let (h, done) = hashes.entry(i).or_default();
                    if *done != offset {
                        bail!("an earlier part is missing");
                    }
                    h.update(bytes);
                    *done += bytes.len() as u64;
                    Ok(())
                })
            });
            let _ = fs::remove_file(work.join("piece.age"));
            match read {
                Ok(()) => emit(out, json!({"event": "checked", "piece": id})),
                Err(e) => wrong(&id, format!("{e:#}")),
            }
        }
        let _ = fs::remove_dir_all(&work);
        for (i, (name, _, sha, _)) in sealed.iter().enumerate() {
            let got = hashes.remove(&i).map(|(h, _)| hex(&h.finalize()));
            if got.as_deref() != Some(*sha) {
                wrong(name, "what is on GitHub does not open to what was saved".into());
            }
        }
    }
    let n = bad.len();
    bad.into_iter().take(200).for_each(|v| emit(out, v));
    let message = match n {
        0 if full => "Every saved file was downloaded, opened and matches.".to_string(),
        0 => "Every saved file is where the list says. (`--full` also downloads and opens each one.)".to_string(),
        n => format!("{n} problems."),
    };
    emit(out, json!({"event": "summary", "files": files, "pieces": pieces, "problems": n, "full": full, "message": message}));
    Ok(n == 0)
}
