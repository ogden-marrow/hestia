//! `lifestream files restore` and `verify`: what `files save` sent (#362, slice 3), brought back or checked.
//!
//! Rules enforced here:
//!  * Nothing is ever overwritten: a file that is already there is left as it is, and no link is written through.
//!  * The list of saved files comes from GitHub and is not trusted: only plain paths under the destination, none in a
//!    hidden folder of it (where programs start things by themselves) or in a private place.
//!  * A file is put in place only when its bytes match what was recorded.

use crate::auth::{emit, whoami};
use crate::save::Ctx;
use crate::vault::{self, hex, http, sha256, FileEntry, HistoryEntry, Hub, Index, Key, Part, Repo};
use crate::{files, push};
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

fn key(c: &Ctx, given: Option<&str>, recipient: &str) -> Result<Key> {
    let text = match given {
        Some(k) => k.to_string(),
        None => c.key.get().ok().flatten().context("the recovery key is not in the keyring; give it with `lifestream files key use`")?,
    };
    let key = Key::parse(&text)?;
    if key.recipient() != recipient {
        bail!("that recovery key is not the one these files are locked with");
    }
    Ok(key)
}

/// A path the list may name: plain parts, nothing hidden at the top, nothing private.
fn safe(rel: &str) -> bool {
    let parts: Vec<Component> = Path::new(rel).components().collect();
    !parts.is_empty()
        && parts.iter().all(|c| matches!(c, Component::Normal(n) if !n.eq_ignore_ascii_case(".git")))
        && !rel.starts_with('.')
        && !rel.starts_with('/')
        && push::never(rel, &[]).is_none()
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

/// Give the finished file its name, only if nothing has it. The temporary name goes either way.
fn place(part: &Path, to: &Path, rel: &str, f: &FileEntry) -> Result<bool> {
    fs::set_permissions(part, fs::Permissions::from_mode(if f.exec { 0o755 } else { 0o644 }))?;
    if let Ok(nanos) = u64::try_from(f.mtime) {
        fs::File::options().write(true).open(part)?.set_modified(UNIX_EPOCH + Duration::from_nanos(nanos))?;
    }
    let target = to.join(rel);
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

/// Bring back what was saved. A dry run unless `yes`. `given` is a recovery key to use instead of the keyring's.
pub fn restore(out: &mut dyn Write, c: &Ctx, home: &Path, o: &Options, given: Option<&str>) -> bool {
    match restore_all(out, c, home, o, given) {
        Ok(ok) => ok,
        Err(e) => {
            emit(out, json!({"event": "failed", "message": format!("Nothing more was restored: {e:#}.").replace(c.token, "***")}));
            false
        }
    }
}

fn restore_all(out: &mut dyn Write, c: &Ctx, home: &Path, o: &Options, given: Option<&str>) -> Result<bool> {
    let s = open(c, home)?;
    let index = choose(&s, o.from.as_deref(), c.machine)?;
    let mut to = o.to.clone();
    if o.yes {
        fs::create_dir_all(&to)?;
        to = fs::canonicalize(&to)?;
    }
    let (mut there, mut deleted, mut refused) = (0u64, 0u64, 0u64);
    let mut wanted: Vec<&FileEntry> = Vec::new();
    for f in index.files.values().filter(|f| within(&f.path, &o.only)) {
        if o.skip_deleted && f.gone.is_some() {
            deleted += 1;
        } else if !safe(&f.path) {
            refused += 1;
        } else if taken(&to, &f.path) {
            there += 1;
        } else {
            wanted.push(f);
        }
    }
    let histories: Vec<&HistoryEntry> = index.history.values().filter(|h| within(&h.path, &o.only) && safe(&h.path) && !(o.skip_deleted && h.gone.is_some())).collect();
    let bytes: u64 = wanted.iter().map(|f| f.size).sum();
    if !o.yes {
        for (path, how) in index.again.iter().filter(|(p, _)| within(p, &o.only)).take(200) {
            emit(out, json!({"event": "again", "path": path, "how": how}));
        }
        emit(out, json!({"event": "summary", "dry_run": true, "files": wanted.len(), "bytes": bytes, "already_there": there, "histories": histories.len(), "deleted_left_out": deleted, "refused": refused,
            "message": format!("{} files would be restored into {}; nothing was written. Run again with --yes.", wanted.len(), to.display())}));
        return Ok(true);
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
    let work = c.data.join(format!("files-restore-{}", vault::random_name()?));
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let needs_key = wanted.iter().any(|f| !f.parts.is_empty()) || !histories.is_empty();
    let done = (|| -> Result<bool> {
        let k = if needs_key { Some(key(c, given, &index.recipient)?) } else { None };
        let (mut restored, mut failed) = (0u64, 0u64);
        let mut fail = |out: &mut dyn Write, path: &str, why: &str| {
            failed += 1;
            emit(out, json!({"event": "failed", "path": path, "message": format!("{path} was not restored: {why}.")}));
        };
        let mut finish = |out: &mut dyn Write, f: &FileEntry, part: &Path| -> Option<String> {
            if vault::file_sha256(part).ok().as_deref() != Some(f.sha256.as_str()) {
                let _ = fs::remove_file(part);
                return Some("what came back is not what was saved".into());
            }
            match place(part, &to, &f.path, f) {
                Ok(true) => restored += 1,
                Ok(false) => emit(out, json!({"event": "kept", "path": f.path, "message": format!("{} is already there and was left as it is.", f.path)})),
                Err(e) => return Some(format!("{e:#}")),
            }
            None
        };

        // the plain files come straight from the repository
        for f in wanted.iter().filter(|f| f.parts.is_empty()) {
            let made = (|| -> Result<PathBuf> {
                let data = plain_bytes(&s, f)?;
                if sha256(&data) != f.sha256 {
                    bail!("the repository's copy is not what was saved");
                }
                let part = part_file(&to, &f.path)?;
                fs::write(&part, data)?;
                Ok(part)
            })();
            match made {
                Ok(part) => {
                    if let Some(why) = finish(out, f, &part) {
                        fail(out, &f.path, &why);
                    }
                }
                Err(e) => fail(out, &f.path, &format!("{e:#}")),
            }
        }

        if let Some(k) = &k {
            let (mut files, mut into) = (Vec::new(), Vec::new());
            for f in wanted.iter().filter(|f| !f.parts.is_empty()) {
                match part_file(&to, &f.path) {
                    Ok(p) => {
                        files.push(*f);
                        into.push(p);
                    }
                    Err(e) => fail(out, &f.path, &format!("{e:#}")),
                }
            }
            let things: Vec<&[Part]> = files.iter().map(|f| f.parts.as_slice()).collect();
            for ((f, part), bad) in files.iter().zip(&into).zip(assemble(&s, index, k, &work, &things, &into, out)) {
                match bad {
                    Some(why) => {
                        let _ = fs::remove_file(part);
                        fail(out, &f.path, &why);
                    }
                    None => {
                        if let Some(why) = finish(out, f, part) {
                            fail(out, &f.path, &why);
                        }
                    }
                }
            }
            for h in &histories {
                let bundle = work.join("history.bundle");
                fs::File::create(&bundle)?;
                let bad = assemble(&s, index, k, &work, &[h.parts.as_slice()], std::slice::from_ref(&bundle), out).pop().flatten();
                let back = match bad {
                    Some(why) => Err(anyhow!(why)),
                    None if vault::file_sha256(&bundle)? != h.sha256 => Err(anyhow!("what came back is not what was saved")),
                    None => history(&to, h, &bundle),
                };
                match back {
                    Ok(message) => emit(out, json!({"event": "history", "path": h.path, "message": message})),
                    Err(e) => fail(out, &h.path, &format!("its history: {e:#}")),
                }
                let _ = fs::remove_file(&bundle);
            }
        }
        for (path, how) in index.again.iter().filter(|(p, _)| within(p, &o.only)).take(200) {
            emit(out, json!({"event": "again", "path": path, "how": how}));
        }
        emit(out, json!({"event": "summary", "restored": restored, "already_there": there, "failed": failed, "refused": refused, "deleted_left_out": deleted,
            "message": format!("Restored {restored} files into {}; {there} were already there and were left as they are.", to.display())}));
        Ok(failed == 0)
    })();
    let _ = fs::remove_dir_all(&work);
    done
}

/// Check that what the lists name is on GitHub. `full` downloads every piece and checks every file in it.
pub fn verify(out: &mut dyn Write, c: &Ctx, home: &Path, full: bool, given: Option<&str>) -> bool {
    match verify_all(out, c, home, full, given) {
        Ok(ok) => ok,
        Err(e) => {
            emit(out, json!({"event": "failed", "message": format!("Could not check: {e:#}.").replace(c.token, "***")}));
            false
        }
    }
}

fn verify_all(out: &mut dyn Write, c: &Ctx, home: &Path, full: bool, given: Option<&str>) -> Result<bool> {
    let s = open(c, home)?;
    let (mut files, mut pieces) = (0u64, 0u64);
    let mut bad: Vec<Value> = Vec::new();
    let mut wrong = |path: &str, why: String| bad.push(json!({"event": "failed", "path": path, "message": format!("{path}: {why}.")}));
    for index in s.indexes.values() {
        // what each thing is: (name, size, sha256, parts)
        let sealed: Vec<(&str, u64, &str, &[Part])> = index.files.values().filter(|f| !f.parts.is_empty()).map(|f| (f.path.as_str(), f.size, f.sha256.as_str(), f.parts.as_slice()))
            .chain(index.history.values().map(|h| (h.path.as_str(), h.size, h.sha256.as_str(), h.parts.as_slice())))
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
        let k = key(c, given, &index.recipient)?;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
        let work = c.data.join(format!("files-restore-{}", vault::random_name()?));
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        let things: Vec<&[Part]> = sealed.iter().map(|t| t.3).collect();
        let mut hashes: HashMap<usize, (Sha256, u64)> = HashMap::new();
        for id in in_order(things.iter().copied()) {
            let read = fetch(&s, index, &id, &work).and_then(|path| {
                let mut plain = vault::open_piece(&path, &k)?;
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
