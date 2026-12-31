//! What a git repository has that its remote does not, for `files save`. Their repository is only asked questions; what
//! git has to write to answer them goes into a throwaway repository that borrows its objects. Their remote is not
//! contacted: what it has is what was last fetched or pushed.
//!
//!  * No remote (or one on this computer, or one never sent to): saved whole.
//!  * Else only: branches, tags and stashes whose content the remote lacks (a squash-merged branch counts as there),
//!    changed and new files (not for line endings or permissions alone, and no tool's scratch), and what was deleted.

use crate::push::{self, History, Work};
use crate::vault::{self, sha256};
use crate::{files, secrets, worth};
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// What `files save` has to keep of one repository. Paths are inside it.
#[derive(Default)]
pub(crate) struct Unsaved {
    /// where to clone it from again; None: it is saved whole
    pub url: Option<String>,
    /// the branch checked out, and the commit it was on
    pub branch: Option<String>,
    pub commit: Option<String>,
    /// whole: every file; else the changed and new ones
    pub files: Vec<String>,
    /// chat transcripts git does not track: kept apart
    pub chats: Vec<String>,
    pub deleted: Vec<String>,
    /// what goes in the bundle: everything when whole, else what the remote lacks
    pub refs: History,
    /// what the remote has, left out of the bundle
    pub remote: Vec<String>,
    /// new files that can be got again: (path, size, how)
    pub again: Vec<(String, u64, String)>,
    pub unreadable_names: u64,
}

pub(crate) enum Look {
    /// the remote has all of it; chats git does not track are saved all the same
    Clean { url: String, again: Vec<(String, u64, String)>, chats: Vec<String> },
    Save(Box<Unsaved>),
}

fn theirs(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut c = push::theirs(dir);
    c.args(args);
    vault::run(c, b"")
}

fn line(dir: &Path, args: &[&str]) -> Option<String> {
    theirs(dir, args).ok().map(|b| String::from_utf8_lossy(&b).trim().to_string()).filter(|s| !s.is_empty())
}

/// NUL-separated names; those that are not text are counted and left.
fn names(b: &[u8], unreadable: &mut u64) -> Vec<String> {
    b.split(|x| *x == 0).filter(|p| !p.is_empty()).filter_map(|p| match std::str::from_utf8(p) {
        Ok(s) => Some(s.to_string()),
        Err(_) => {
            *unreadable += 1;
            None
        }
    }).collect()
}

/// Let the throwaway repository read their objects, without copying them.
pub(crate) fn borrow(scratch: &Path, dir: &Path) -> Result<()> {
    let common = line(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).context("git cannot read it")?;
    fs::create_dir_all(scratch.join("objects/info"))?;
    fs::write(scratch.join("objects/info/alternates"), format!("{common}/objects\n"))?;
    let shallow = Path::new(&common).join("shallow");
    if shallow.is_file() {
        fs::copy(shallow, scratch.join("shallow"))?;
    }
    Ok(())
}

/// A tool's own litter, or what building makes again.
fn litter(dir: &Path, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let scratch = matches!(name.as_str(), ".ds_store" | "thumbs.db") || name.starts_with(".~lock.") || [".swp", ".swo", ".lck", "~"].iter().any(|e| name.ends_with(e));
    let full = dir.join(path);
    scratch || path.split('/').any(|c| c == ".claude" || files::REBUILT.contains(&c)) || full.ancestors().skip(1).take_while(|d| *d != dir).any(files::build_output)
}

/// The files git neither tracks nor ignores, sorted into what to keep, chats, and what can be got again. Ignored files
/// are left, except those that hold secrets or chats, in ignored folders too: nothing else has them.
pub(crate) struct Untracked {
    pub files: Vec<String>,
    pub chats: Vec<String>,
    pub again: Vec<(String, u64, String)>,
}

pub(crate) fn untracked(home: &Path, rel: &str, unreadable: &mut u64) -> Result<Untracked> {
    let dir = home.join(rel);
    let others = names(&theirs(&dir, &["ls-files", "-z", "--others", "--exclude-standard"])?, unreadable);
    let ignored = names(&theirs(&dir, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"])?, unreadable);
    let mut u = Untracked { files: vec![], chats: vec![], again: vec![] };
    let size = |p: &str| fs::symlink_metadata(dir.join(p)).map(|m| m.len()).unwrap_or(0);
    let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let mut candidates = Vec::new();
    // a name ending in `/` is a repository inside this one, saved on its own
    for p in others.into_iter().filter(|p| !p.ends_with('/') && !litter(&dir, p)) {
        if worth::is_chat(&format!("{rel}/{p}"), &[]) {
            u.chats.push(p);
        } else if let Some(what) = files::downloaded(&name(&p)) {
            u.again.push((p.clone(), size(&p), format!("Download the {what} {} again", name(&p))));
        } else {
            candidates.push(format!("{rel}/{p}"));
        }
    }
    let addresses = worth::source_addresses(home, &candidates.iter().map(String::as_str).collect::<Vec<_>>());
    for full in candidates {
        let p = full[rel.len() + 1..].to_string();
        match addresses.get(&full).filter(|url| worth::fetched(&full, url)) {
            Some(url) => u.again.push((p.clone(), size(&p), format!("Download it again from {url}"))),
            None => u.files.push(p),
        }
    }
    let ignored = ignored.into_iter().flat_map(|p| match p.strip_suffix('/') {
        // inside an ignored folder, unless building makes it
        Some(folder) if !litter(&dir, &format!("{folder}/x")) && !dir.join(folder).join(".git").exists() => {
            worth::files_under(home, &format!("{rel}/{folder}"), &[]).into_iter().map(|f| f[rel.len() + 1..].to_string()).collect()
        }
        Some(_) => Vec::new(),
        None => vec![p],
    });
    for p in ignored.filter(|p| !litter(&dir, p)) {
        if worth::is_chat(&format!("{rel}/{p}"), &[]) {
            u.chats.push(p);
        } else if crate::looks_secret(&name(&p)) {
            u.files.push(p);
        }
    }
    Ok(u)
}

/// Line endings taken out of text; other bytes as they are.
fn same_but_line_endings(a: &[u8], b: &[u8]) -> bool {
    let plain = |x: &[u8]| -> Vec<u8> { x.iter().enumerate().filter(|(i, c)| !(**c == b'\r' && x.get(i + 1) == Some(&b'\n'))).map(|(_, c)| *c).collect() };
    !a.contains(&0) && !b.contains(&0) && plain(a) == plain(b)
}

/// Is `file` what this blob stands for? Either the same but for line endings, or what a Git LFS pointer names.
fn stands_for(dir: &Path, blob: &str, file: &Path) -> bool {
    let Ok(held) = theirs(dir, &["cat-file", "blob", blob]) else { return false };
    if held.starts_with(b"version https://git-lfs.github.com/spec/v1") {
        let text = String::from_utf8_lossy(&held);
        return text.lines().find_map(|l| l.strip_prefix("oid sha256:")).is_some_and(|oid| vault::file_sha256(file).is_ok_and(|s| s == oid));
    }
    let small = fs::metadata(file).is_ok_and(|m| m.len() <= 64 << 20);
    small && fs::read(file).is_ok_and(|now| same_but_line_endings(&held, &now))
}

/// Tracked files that differ from HEAD in more than line endings and permissions, and those that are gone.
fn changes(dir: &Path, head: bool, unreadable: &mut u64) -> Result<(Vec<String>, Vec<String>)> {
    let mut at_head: BTreeMap<String, (String, String)> = BTreeMap::new();
    if head {
        for rec in names(&theirs(dir, &["ls-tree", "-r", "-z", "--full-tree", "HEAD"])?, unreadable) {
            let Some((meta, path)) = rec.split_once('\t') else { continue };
            let f: Vec<&str> = meta.split(' ').collect();
            at_head.insert(path.to_string(), (f.first().unwrap_or(&"").to_string(), f.get(2).unwrap_or(&"").to_string()));
        }
    }
    // what git already takes for changed (by time and size, or staged), and what it was told not to look at
    let mut maybe: BTreeSet<String> = names(&theirs(dir, &["diff-files", "--name-only", "-z"])?, unreadable).into_iter().collect();
    match head {
        true => maybe.extend(names(&theirs(dir, &["diff-index", "--cached", "--name-only", "-z", "HEAD"])?, unreadable)),
        false => maybe.extend(names(&theirs(dir, &["ls-files", "-z"])?, unreadable)),
    }
    let mut sparse = BTreeSet::new();
    for rec in names(&theirs(dir, &["ls-files", "-v", "-z"])?, unreadable) {
        let Some((tag, path)) = rec.split_once(' ') else { continue };
        if tag == "S" {
            sparse.insert(path.to_string());
        }
        if tag == "S" || tag.starts_with(|c: char| c.is_ascii_lowercase()) {
            maybe.insert(path.to_string());
        }
    }
    let (mut changed, mut deleted, mut compare) = (Vec::new(), Vec::new(), Vec::new());
    for p in maybe {
        let was = at_head.get(&p);
        if was.is_some_and(|w| w.0 == "160000") {
            continue; // a submodule is a repository of its own
        }
        match fs::symlink_metadata(dir.join(&p)) {
            Ok(m) if m.is_file() => match was {
                Some(w) if w.0.starts_with("100") => compare.push((p, w.1.clone())),
                _ => changed.push(p),
            },
            // links are not saved; a folder where a file was means the file is gone
            Ok(m) if m.is_symlink() => {}
            _ if was.is_some() && !sparse.contains(&p) => deleted.push(p),
            _ => {}
        }
    }
    if !compare.is_empty() {
        let mut c = push::theirs(dir);
        c.args(["hash-object", "--no-filters", "--stdin-paths"]).current_dir(dir);
        let ask: Vec<u8> = compare.iter().filter(|(p, _)| !p.contains('\n')).flat_map(|(p, _)| p.as_bytes().iter().chain(b"\n").copied()).collect();
        let now = String::from_utf8_lossy(&vault::run(c, &ask)?).into_owned();
        let mut now = now.lines();
        for (p, was) in compare {
            let same = !p.contains('\n') && now.next() == Some(was.as_str());
            if !same && !stands_for(dir, &was, &dir.join(std::ffi::OsStr::from_bytes(p.as_bytes()))) {
                changed.push(p);
            }
        }
    }
    Ok((changed, deleted))
}

/// Is the commit, with all before it, among what the remote has?
fn there(w: &Work, sha: &str, remote: &[String]) -> bool {
    let mut c = w.ours();
    c.args(["rev-list", "-n1", "--stdin"]);
    let ask: String = std::iter::once(format!("{sha}\n")).chain(remote.iter().map(|r| format!("^{r}\n"))).collect();
    vault::run(c, ask.as_bytes()).is_ok_and(|o| o.is_empty())
}

/// Would taking `sha` into one of the remote's branches change nothing? Then it was merged there, squashed or rebased.
fn merged(w: &Work, sha: &str, into: &[String]) -> bool {
    let git = |args: &[&str]| {
        let mut c = w.ours();
        c.args(args);
        vault::run(c, b"").ok().and_then(|o| String::from_utf8_lossy(&o).lines().next().map(str::to_string))
    };
    into.iter().any(|r| {
        let tree = git(&["rev-parse", &format!("{r}^{{tree}}")]);
        tree.is_some() && git(&["merge-tree", "--write-tree", r, sha]) == tree
    })
}

/// The remote's branches to look in for a branch called `name`: the default ones and its namesake first.
fn likely(remote: &[(String, String)], name: &str) -> Vec<String> {
    let mut all: Vec<&(String, String)> = remote.iter().collect();
    all.sort_by_key(|(n, _)| !(n == "HEAD" || n == "main" || n == "master" || n == name));
    all.into_iter().take(30).map(|(_, sha)| sha.clone()).collect()
}

/// `scratch` is made anew for the throwaway repository. `kept` is set when a file in it is to be saved by the person's
/// own rule, so it is never taken for clean.
pub(crate) fn look(home: &Path, rel: &str, mine: &[String], scratch: &Path, kept: bool) -> Result<Look> {
    let dir = home.join(rel);
    let mut unreadable = 0;
    let remotes = String::from_utf8_lossy(&theirs(&dir, &["remote"])?).into_owned();
    let remote = remotes.lines().find(|n| *n == "origin").or_else(|| remotes.lines().next());
    let url = files::origin(&dir).filter(|u| files::elsewhere(u) && secrets::scan(u.as_bytes()).is_empty());
    let mut tips: Vec<(String, String)> = Vec::new();
    if let Some(r) = remote {
        let under = format!("refs/remotes/{r}/");
        let listed = String::from_utf8_lossy(&theirs(&dir, &["for-each-ref", "--format=%(objectname) %(refname)", &under])?).into_owned();
        tips = listed.lines().filter_map(|l| l.split_once(' ')).filter_map(|(sha, n)| Some((n.strip_prefix(&under)?.to_string(), sha.to_string()))).collect();
    }
    let url = url.filter(|_| !tips.is_empty());

    let mut refs = push::refs_of(&dir)?;
    let branch = line(&dir, &["symbolic-ref", "--short", "-q", "HEAD"]);
    let commit = refs.head.clone();
    let loose = untracked(home, rel, &mut unreadable)?;
    let mut u = Unsaved { url, branch, commit, files: loose.files, chats: loose.chats, again: loose.again, unreadable_names: unreadable, ..Unsaved::default() };

    let Some(url) = u.url.clone() else {
        u.files.extend(names(&theirs(&dir, &["ls-files", "-z"])?, &mut u.unreadable_names));
        u.refs = refs;
        return Ok(Look::Save(Box::new(u)));
    };
    let (changed, deleted) = changes(&dir, u.commit.is_some(), &mut u.unreadable_names)?;
    u.files.extend(changed);
    u.deleted = deleted;
    u.remote = tips.iter().map(|(_, s)| s.clone()).collect::<BTreeSet<_>>().into_iter().collect();

    let w = Work::new(scratch, &dir, rel, mine, true, false)?;
    borrow(scratch, &dir)?;
    // a linked worktree shares its branches and stashes with the main folder, which keeps them
    let real = |which: &str| line(&dir, &["rev-parse", "--path-format=absolute", which]).and_then(|p| fs::canonicalize(p).ok());
    if real("--git-dir") != real("--git-common-dir") {
        refs.branches.clear();
        refs.tags.clear();
        refs.stashes.clear();
    }
    let only_here = |sha: &str, name: &str| !there(&w, sha, &u.remote) && !merged(&w, sha, &likely(&tips, name));
    refs.branches.retain(|(name, sha)| only_here(sha, name));
    refs.tags.retain(|(_, sha)| only_here(sha, ""));
    // the commit the changes were made on must come back with them, even when its content is on the remote
    let based = !u.files.is_empty() || !u.deleted.is_empty();
    refs.head = refs.head.filter(|h| !there(&w, h, &u.remote) && (based || (u.branch.is_none() && !merged(&w, h, &likely(&tips, "")))));
    let nothing = refs.branches.is_empty() && refs.tags.is_empty() && refs.stashes.is_empty() && refs.head.is_none() && !based;
    u.refs = refs;
    Ok(match nothing && !kept {
        true => Look::Clean { url, again: u.again, chats: u.chats },
        false => Look::Save(Box::new(u)),
    })
}

/// The bundle of one repository, ready to be read.
pub(crate) struct Packed {
    pub command: Command,
    /// of the refs and what they build on: the same is not sent again
    pub key: String,
    /// false: only the files of each branch and stash, because the history holds something that is never sent
    pub whole: bool,
}

/// What `u.refs` holds beyond `u.remote`, as a bundle made in `w` (which [`borrow`]s their objects). None: nothing.
pub(crate) fn pack(w: &Work, u: &Unsaved) -> Result<Option<Packed>> {
    let h = &u.refs;
    let tips = h.tips();
    if tips.is_empty() {
        return Ok(None);
    }
    let without: Vec<String> = u.remote.iter().map(|r| format!("^{r}")).collect();
    let asked: Vec<String> = tips.iter().chain(&without).cloned().collect();
    let found = w.scan(&asked)?;
    let whole = found.clean() && !(u.url.is_none() && h.shallow);
    let mut refs = push::history_refs(w, h, &found, whole)?;
    if let Some(head) = h.head.as_ref().filter(|head| whole && !refs.iter().any(|(_, s)| s == *head)) {
        refs.push((format!("refs/heads/hestia-saved/head-{}", &head[..12]), head.clone()));
    }
    if refs.is_empty() {
        return Ok(None);
    }
    refs.sort();
    refs.dedup();
    for (name, sha) in &refs {
        let mut c = w.ours();
        c.args(["update-ref", name, sha]);
        vault::run(c, b"")?;
    }
    let mut boundary = w.ours();
    boundary.args(["rev-list", "--boundary", "--stdin"]);
    let ask: String = refs.iter().map(|(n, _)| format!("{n}\n")).chain(without.iter().map(|r| format!("{r}\n"))).collect();
    let mut built_on: Vec<String> = String::from_utf8_lossy(&vault::run(boundary, ask.as_bytes())?).lines().filter(|l| l.starts_with('-')).map(str::to_string).collect();
    built_on.sort();
    let listed: String = refs.iter().map(|(n, s)| format!("{s} {n}\n")).chain(built_on).collect();
    let mut command = w.ours();
    command.args(["bundle", "create", "--quiet", "-"]).args(refs.iter().map(|(n, _)| n)).args(&without).stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    Ok(Some(Packed { command, key: sha256(listed.as_bytes()), whole }))
}
