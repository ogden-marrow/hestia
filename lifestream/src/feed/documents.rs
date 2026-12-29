//! The documents half of the feed (#335, the Lifestreams model): the person's own files in the order they arrived, newest
//! first, interleaved with what Hestia did. One item per file, or ONE item for a bulk arrival (an unpacked folder, a
//! camera dump). Read from the stream records and the move journal; a file is only ever looked at with `lstat` (is it
//! still there, how big), never opened, and no link is followed. A path that is hidden, odd, on the never-capture list
//! (`deny.rs`) or under a sensitive path of the person's manifest is never listed or counted.
//!
//! When did a file arrive? A record knows when a scan first saw it (`first_seen`, shared by everything one scan found).
//! Its own modification time is used instead when it falls between the scan before and that one (then it is the better
//! answer; for the very first scan, any time up to it), so a download lands at the time it was downloaded, while an
//! archive unpacked with old dates lands when Hestia saw it.

use super::{clean, name_of, nice, parent_of, path_ok, plural, rfc, tail_lines, Item};
use crate::query::{Fields, Query};
use crate::{deny, leftout, looks_secret, tree};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// This many files arriving together in one folder are one item.
pub const BULK: usize = 20;
/// Loose files of a top folder (and of the home folder) arrived "together" when no more than this lies between them.
const BULK_GAP_MINUTES: i64 = 60;
/// Stream shards read, in bytes, in all (newest month first).
const STREAM_CAP: u64 = 256 * 1024 * 1024;

/// What a document item is about. For a bulk item `path` is the folder the files are in.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Doc {
    /// relative to the home folder; where it is now (or was last)
    pub path: String,
    pub name: String,
    /// the record's kind (`document/pdf`); null for a bulk item of mixed kinds
    pub kind: Option<String>,
    /// bytes; for a bulk item the sum
    pub size: u64,
    /// the folder Hestia moved it into, when the move journal says so
    pub filed: Option<String>,
    /// still there, as a plain file (a folder for a git project), reached without a link
    pub exists: bool,
}

/// Only the fields the feed needs; anything else in a record is ignored.
#[derive(Deserialize)]
struct Rec {
    first_seen: String,
    mtime: String,
    kind: String,
    size: u64,
    sources: Vec<String>,
    #[serde(default)]
    was: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    status: String,
}

/// One file, once: `rec` is the record that speaks for this path.
struct File {
    rel: String,
    kind: String,
    size: u64,
    mtime: String,
    tags: Vec<String>,
    status: String,
    at: DateTime<Utc>,
    /// the scan that first saw it
    seen: String,
}

/// An item-to-be: one file, or a bulk arrival (newest first). Looked at on disk only if it makes the page.
pub(super) struct Found {
    pub when: DateTime<Utc>,
    pub id: String,
    /// the folder, for a bulk arrival
    folder: Option<String>,
    files: Vec<usize>,
}

pub(super) struct Documents {
    files: Vec<File>,
    filed: BTreeSet<String>,
}

fn time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s).ok().map(|t| t.with_timezone(&Utc))
}

/// A regular file in the stream, never through a link.
fn read_shard(p: &Path, left: &mut u64) -> Option<String> {
    let m = fs::symlink_metadata(p).ok()?;
    if !m.file_type().is_file() || m.len() > *left {
        return None;
    }
    *left -= m.len();
    let mut buf = Vec::new();
    fs::File::open(p).ok()?.take(m.len()).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Every record of the stream (`<stream>/<year>/<month>.jsonl`). A line that does not parse is skipped.
fn records(stream: &Path) -> Vec<Rec> {
    let entries = |d: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(d).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default();
        v.sort_by(|a, b| b.cmp(a));
        v
    };
    let mut left = STREAM_CAP;
    let mut out = Vec::new();
    for year in entries(stream) {
        if !fs::symlink_metadata(&year).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for shard in entries(&year).iter().filter(|p| p.extension().is_some_and(|e| e == "jsonl")) {
            let Some(text) = read_shard(shard, &mut left) else { continue };
            out.extend(text.lines().filter_map(|l| serde_json::from_str::<Rec>(l).ok()));
        }
    }
    out
}

/// The person's sensitive paths, from every manifest that applies: the one named, the home repository's, and the one
/// found from the working directory. Together, so none of them can widen what another one closes. No manifest at all, or
/// one that cannot be read, means no documents: a scan refuses without the list, so the feed does too.
fn sensitive(home: &Path, named: Option<&Path>) -> Result<Vec<PathBuf>> {
    let repo = crate::settings_home().map(|h| h.join("manifest/rules.toml")).filter(|p| p.is_file());
    let manifests: BTreeSet<PathBuf> = named.map(Path::to_path_buf).into_iter().chain(repo).chain(crate::find_manifest()).collect();
    if manifests.is_empty() {
        bail!("cannot find manifest/rules.toml (sensitive-path list); refusing to list documents without it");
    }
    let mut out = Vec::new();
    for m in manifests {
        let paths = crate::sensitive_paths(&m, home).context("cannot read the sensitive-path list; refusing to list documents without it")?;
        out.extend(paths.iter().filter_map(|p| p.strip_prefix(home).ok().map(Path::to_path_buf)));
    }
    Ok(out)
}

/// `~/a/b` -> `a/b`, only for a path that may be listed.
fn listable(source: &str, excluded: &[PathBuf]) -> Option<String> {
    let rel = source.strip_prefix("~/")?;
    let ok = tree::rel_ok(rel)
        && path_ok(rel).is_some()
        && leftout::shown(rel).is_some()
        && !deny::private_place(rel)
        && !rel.split('/').any(looks_secret)
        && !excluded.iter().any(|e| Path::new(rel).starts_with(e));
    ok.then(|| rel.to_string())
}

/// The paths Hestia's move journal put files at and that are still the last word: a later move takes a path out, a
/// later folder rename carries it along.
fn filed_paths(home: &Path, stream: &Path) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let rel = |v: &Value| v.as_str().filter(|s| tree::under_home(home, s).is_some()).map(|s| s[2..].to_string());
    for l in tail_lines(&stream.join("moves.jsonl")) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let (Some(from), Some(to)) = (rel(&v["from"]), rel(&v["to"])) else { continue };
        match v["kind"].as_str().unwrap_or("file") {
            "file" | "move" => {
                out.remove(&from);
                out.insert(to);
            }
            "dir" => {
                let under = format!("{from}/");
                let carried: Vec<String> = out.range(under.clone()..).take_while(|p| p.starts_with(&under)).cloned().collect();
                for p in carried {
                    out.remove(&p);
                    out.insert(format!("{to}/{}", &p[under.len()..]));
                }
            }
            _ => {}
        }
    }
    out
}

/// One file per listable path. A path more than one record names (a document saved again, a new file under an old name)
/// is spoken for by a record that still has it, then the latest modification, then the latest scan. A record with no path
/// left is listed at the last place it was, unless something else is there now.
fn files(recs: Vec<Rec>, excluded: &[PathBuf]) -> Vec<File> {
    let scans: BTreeSet<DateTime<Utc>> = recs.iter().filter_map(|r| time(&r.first_seen)).collect();
    let mut best: HashMap<String, (bool, String, File)> = HashMap::new();
    for r in recs {
        let seen = time(&r.first_seen);
        let modified = time(&r.mtime);
        let at = match (seen, modified) {
            (Some(s), Some(m)) if m <= s && scans.range(..s).next_back().is_none_or(|prev| m > *prev) => m,
            (Some(s), _) => s,
            (None, Some(m)) => m,
            (None, None) => continue,
        };
        let live = !r.sources.is_empty();
        let paths: &[String] = if live { &r.sources } else { r.was.last().map(std::slice::from_ref).unwrap_or_default() };
        for rel in paths.iter().filter_map(|p| listable(p, excluded)) {
            if best.get(&rel).is_some_and(|(l, m, f)| (*l, m, &f.seen) >= (live, &r.mtime, &r.first_seen)) {
                continue;
            }
            let file = File { rel: rel.clone(), kind: clean(&r.kind), size: r.size, mtime: r.mtime.clone(), tags: r.tags.clone(), status: r.status.clone(), at, seen: r.first_seen.clone() };
            best.insert(rel, (live, r.mtime.clone(), file));
        }
    }
    best.into_values().map(|(_, _, f)| f).collect()
}

/// The folder a file is grouped by: the folder inside a top folder that holds it, however deep (`Downloads/app` for
/// `Downloads/app/src/a.rs`), else the folder it is loose in (`Downloads`, or `""` for the home folder).
fn group_folder(rel: &str) -> &str {
    match rel.match_indices('/').nth(1) {
        Some((i, _)) => &rel[..i],
        None => parent_of(rel),
    }
}

impl Documents {
    pub(super) fn load(home: &Path, stream: &Path, manifest: Option<&Path>) -> Result<Documents> {
        let recs = records(stream);
        if recs.is_empty() {
            return Ok(Documents { files: vec![], filed: BTreeSet::new() });
        }
        let excluded = sensitive(home, manifest)?;
        Ok(Documents { files: files(recs, &excluded), filed: filed_paths(home, stream) })
    }

    /// Keep only the files a search matches (a saved view). It sees the listed path and nothing else of the record: the
    /// other places a record names may be closed ones, and a word must not find them. So the `in:FOLDER` tag is the one
    /// of this path.
    pub(super) fn narrow(&mut self, query: &Query) {
        self.files.retain(|f| {
            let mut tags: Vec<String> = f.tags.iter().filter(|t| !t.starts_with("in:")).cloned().collect();
            tags.extend(f.rel.split('/').next().map(|top| format!("in:{top}")));
            let place = [format!("~/{}", f.rel)];
            query.matches_fields(&Fields { status: &f.status, kind: &f.kind, mtime: &f.mtime, size: f.size, tags: &tags, sources: &place, was: &[] })
        });
    }

    /// Every item-to-be, in no order. In a folder inside a top folder, `BULK` or more files of one scan are one item,
    /// whatever their dates (an unpacked folder). Loose files of a top folder are one item only when `BULK` or more
    /// arrived with no more than an hour between them, so a day's downloads stay separate documents.
    pub(super) fn found(&self) -> Vec<Found> {
        let mut groups: BTreeMap<(&str, &str), Vec<usize>> = BTreeMap::new();
        for (i, f) in self.files.iter().enumerate() {
            groups.entry((&f.seen, group_folder(&f.rel))).or_default().push(i);
        }
        let mut out = Vec::new();
        for ((seen, folder), mut ids) in groups {
            ids.sort_by(|a, b| self.files[*b].at.cmp(&self.files[*a].at).then_with(|| self.files[*a].rel.cmp(&self.files[*b].rel)));
            let loose = !folder.contains('/');
            let gap = Duration::minutes(BULK_GAP_MINUTES);
            for run in ids.chunk_by(|a, b| !loose || self.files[*a].at - self.files[*b].at <= gap) {
                if run.len() >= BULK {
                    let when = self.files[run[0]].at;
                    out.push(Found { when, id: format!("docs:{seen}:{}:{folder}", rfc(when)), folder: Some(folder.to_string()), files: run.to_vec() });
                } else {
                    out.extend(run.iter().map(|&i| Found { when: self.files[i].at, id: format!("doc:{}", self.files[i].rel), folder: None, files: vec![i] }));
                }
            }
        }
        out
    }

    /// The item itself, looking at the disk (`lstat` only) for what it needs.
    pub(super) fn item(&self, home: &Path, found: &Found, dirs: &mut HashMap<String, bool>) -> (Item, Doc) {
        let members = found.files.iter().map(|&i| &self.files[i]);
        let first = &self.files[found.files[0]];
        let count = found.files.len();
        let filed_in = |rel: &str| self.filed.contains(rel).then(|| parent_of(rel).to_string());
        let (doc, summary, reason) = match &found.folder {
            None => {
                let on_disk = look(home, &first.rel, first.kind == "project/git", dirs);
                let doc = Doc {
                    path: first.rel.clone(),
                    name: name_of(&first.rel).to_string(),
                    kind: Some(first.kind.clone()),
                    size: on_disk.filter(|_| first.kind != "project/git").unwrap_or(first.size),
                    filed: filed_in(&first.rel),
                    exists: on_disk.is_some(),
                };
                let reason = match (&doc.filed, doc.exists) {
                    (_, false) => "no longer there".to_string(),
                    (Some(folder), true) => format!("filed into {}", nice(folder)),
                    (None, true) => format!("arrived in {}", nice(parent_of(&first.rel))),
                };
                let summary = doc.name.clone();
                (doc, summary, reason)
            }
            Some(folder) => {
                let filed = filed_in(&first.rel).filter(|to| members.clone().all(|f| filed_in(&f.rel).as_ref() == Some(to)));
                let exists = members.clone().any(|f| look(home, &f.rel, f.kind == "project/git", dirs).is_some());
                let doc = Doc {
                    path: folder.clone(),
                    name: nice(name_of(folder)).to_string(),
                    kind: members.clone().all(|f| f.kind == first.kind).then(|| first.kind.clone()),
                    size: members.clone().map(|f| f.size).fold(0, u64::saturating_add),
                    filed,
                    exists,
                };
                let summary = format!("{} in {}", plural(count, "file", "files"), nice(folder));
                (doc, summary, format!("{} arrived together", plural(count, "file", "files")))
            }
        };
        let item = Item {
            id: found.id.clone(),
            at: rfc(found.when),
            kind: if found.folder.is_some() { "documents" } else { "document" },
            actor: "none",
            reason: clean(&reason),
            summary: clean(&summary),
            count,
            paths: members.filter_map(|f| path_ok(&f.rel)).take(super::PATHS_CAP).collect(),
            undoable: false,
            batch: None,
            when: found.when,
        };
        (item, doc)
    }
}

/// The size of the plain file (or 0 for a folder, when a folder is meant) at this place, reached through real folders
/// only; None when it is not there or anything on the way is a link. `dirs` remembers the folders already looked at.
fn look(home: &Path, rel: &str, folder: bool, dirs: &mut HashMap<String, bool>) -> Option<u64> {
    for (i, _) in rel.match_indices('/') {
        let dir = &rel[..i];
        let real = match dirs.get(dir) {
            Some(r) => *r,
            None => {
                let r = fs::symlink_metadata(home.join(dir)).is_ok_and(|m| m.is_dir());
                dirs.insert(dir.to_string(), r);
                r
            }
        };
        if !real {
            return None;
        }
    }
    let m = fs::symlink_metadata(home.join(rel)).ok()?;
    match folder {
        true => m.is_dir().then_some(0),
        false => m.is_file().then_some(m.len()),
    }
}
