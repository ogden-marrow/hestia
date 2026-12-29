//! The feed: one read-only, time-ordered list of what happened and who decided it. It is the one reader the
//! Stream screen uses. Sources: the move journal (`<stream>/moves.jsonl`, with `actor` and `reason` on each line),
//! the log of undos (`<stream>/undone.jsonl`), the record of uninstalls (`<stream>/apps.jsonl`), the answers log (`<stream>/answers.jsonl`, questions asked and answered)
//! and the watcher's run history (`<share>/hestia/watch-history.jsonl`).
//! Every source is a file on disk, so every line is untrusted: a line that does not parse, or names a path that is not a
//! plain visible path inside the home folder, is skipped, never fatal and never printed. Nothing is moved, changed or
//! deleted, and no file contents are read, only relative paths the journal already holds.
//!
//! Not emitted yet, because nothing records it: `scan` (a scan leaves no log). The kind is reserved in the contract.
//!
//! When asked (`--filter documents|all`) the same list also holds the person's documents as they arrived, from the stream
//! records (`feed/documents.rs`), and can be paged back with a cursor.

mod documents;
pub use documents::{Doc, BULK};

use crate::substreams::{self, Saved};
use crate::{tree, By};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Largest slice of each source file that is read (its newest end).
const READ_CAP: u64 = 4 * 1024 * 1024;
/// Paths listed per item (the item's `count` still says how many there were).
const PATHS_CAP: usize = 5;
pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_LIMIT: usize = 1000;
/// The whole output never exceeds this many bytes.
const OUTPUT_CAP: usize = 512 * 1024;
const TEXT_CAP: usize = 160;
const PATH_LEN_CAP: usize = 240;

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Item {
    /// stable per event; not a hash
    pub id: String,
    /// RFC3339, UTC
    pub at: String,
    /// filed | moved | renamed | folder_created | steam_added | app_removed | app_uninstall_asked | undone | backup_saved | backup_failed | question_asked | question_answered | hestia_updated
    /// (reserved: scan)
    pub kind: &'static str,
    /// hestia_rule | model | you | watcher | unknown
    pub actor: &'static str,
    pub reason: String,
    pub summary: String,
    pub count: usize,
    /// relative to the home folder, at most 5
    pub paths: Vec<String>,
    pub undoable: bool,
    /// the id `lifestream file --undo --batch ID` takes; null when nothing moved
    pub batch: Option<String>,
    #[serde(skip)]
    when: DateTime<Utc>,
}

pub struct Opts {
    pub since: Option<DateTime<Utc>>,
    pub limit: usize,
}

/// What the list holds.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Show {
    /// what Hestia did (the feed as it always was)
    #[default]
    Actions,
    /// the person's documents as they arrived
    Documents,
    /// both, by time
    All,
}

impl std::str::FromStr for Show {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Show, String> {
        match s {
            "actions" => Ok(Show::Actions),
            "documents" => Ok(Show::Documents),
            "all" => Ok(Show::All),
            _ => Err("use documents, actions or all".into()),
        }
    }
}

/// Where a page starts: after the item with this cursor, or before a time.
#[derive(Debug, Clone, PartialEq)]
pub struct Before {
    at: DateTime<Utc>,
    id: Option<String>,
}

impl Before {
    /// An item's `cursor` (`TIME,ID`), or anything `--since` takes (items strictly older than it).
    pub fn parse(s: &str, now: DateTime<Utc>) -> Result<Before> {
        if let Some((at, id)) = s.split_once(',') {
            if let Ok(at) = DateTime::parse_from_rfc3339(at) {
                return Ok(Before { at: at.with_timezone(&Utc), id: Some(id.to_string()) });
            }
        }
        Ok(Before { at: parse_since(s, now)?, id: None })
    }

    fn admits(&self, when: DateTime<Utc>, id: &str) -> bool {
        when < self.at || (when == self.at && self.id.as_deref().is_some_and(|last| id < last))
    }
}

#[derive(Debug, Default, Clone)]
pub struct View {
    pub show: Show,
    pub before: Option<Before>,
    /// a sensitive-path list to honour besides the home repository's own
    pub manifest: Option<PathBuf>,
    /// a saved view (`substreams.rs`): only the documents it matches, whatever `show` says
    pub saved: Option<Saved>,
}

/// One line of a page: the feed's item, the document it is about (document items only) and where the next page starts.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Entry {
    #[serde(flatten)]
    pub item: Item,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<Doc>,
    pub cursor: String,
}

/// `90s`, `30m`, `2h`, `7d`, `1w`, or an RFC3339 timestamp.
pub fn parse_since(s: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    let bad = || format!("not a time: {s} (use 30m, 2h, 7d or a timestamp like 2026-11-18T09:00:00Z)");
    let (n, unit) = s.split_at(s.char_indices().next_back().map_or(0, |(i, _)| i));
    let n: i64 = n.parse().ok().filter(|n| (0..=100_000).contains(n)).with_context(bad)?;
    let d = match unit {
        "s" => Duration::seconds(n),
        "m" => Duration::minutes(n),
        "h" => Duration::hours(n),
        "d" => Duration::days(n),
        "w" => Duration::weeks(n),
        _ => bail!(bad()),
    };
    Ok(now - d)
}

/// Who decided a filing, and why in one plain sentence, from the record that was filed.
pub fn actor_reason(by: &By, kind: &str) -> (&'static str, String) {
    let label = kind.rsplit('/').next().unwrap_or(kind);
    match by.tier.as_str() {
        "human" => ("you", format!("you answered: {label}")),
        "rule" => ("hestia_rule", format!("rule: {}", by.name.replace(['-', '_'], " "))),
        "model" => ("model", format!("both models agreed: {label}")),
        _ => ("unknown", String::new()),
    }
}

fn actor_name(s: &str) -> &'static str {
    match s {
        "hestia_rule" => "hestia_rule",
        "model" => "model",
        "you" => "you",
        "watcher" => "watcher",
        _ => "unknown",
    }
}

/// Printable text only, no direction-changing characters, bounded.
fn clean(s: &str) -> String {
    plain(s).take(TEXT_CAP).collect()
}

fn plain(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
}

/// A path as listed: left out (not cut short) if it has odd characters or is very long.
fn path_ok(p: &str) -> Option<String> {
    (p.chars().count() <= PATH_LEN_CAP && plain(p).count() == p.chars().count()).then(|| p.to_string())
}

/// The newest `READ_CAP` bytes of a file as lines (a first line cut in half is dropped). Missing file: no lines.
fn tail_lines(p: &Path) -> Vec<String> {
    let Ok(mut f) = fs::File::open(p) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let cut = len > READ_CAP;
    if cut && f.seek(SeekFrom::Start(len - READ_CAP)).is_err() {
        return vec![];
    }
    let mut buf = Vec::new();
    if f.take(READ_CAP).read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let text = String::from_utf8_lossy(&buf);
    text.lines().skip(usize::from(cut)).map(String::from).collect()
}

fn rfc(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_time(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|t| t.with_timezone(&Utc))
}

fn name_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn parent_of(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(p, _)| p)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {many}") }
}

fn nice(folder: &str) -> &str {
    if folder.is_empty() { "your home folder" } else { folder }
}

/// One journal line that passed every check. Paths are relative to home.
struct Line {
    batch: String,
    when: DateTime<Utc>,
    kind: &'static str,
    actor: &'static str,
    reason: String,
    from: String,
    to: String,
    /// a folder moved (a `dir` line), not a file
    folder: bool,
}

fn journal_items(home: &Path, stream: &Path, out: &mut Vec<Item>) {
    let raw: Vec<Value> = tail_lines(&stream.join("moves.jsonl")).iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
    // lines written before actors were recorded: a file's actor is read from the record that was filed
    let legacy = raw.iter().any(|v| v["actor"].is_null() && !matches!(v["kind"].as_str(), Some("dir" | "mkdir")));
    let recs = if legacy { crate::load_all(stream).unwrap_or_default() } else { Vec::new() };
    let mut lines = Vec::new();
    for v in &raw {
        let (Some(batch), Some(when)) = (v["batch"].as_str(), parse_time(&v["batch"])) else { continue };
        let jkind = v["kind"].as_str().unwrap_or("file");
        let Some(to_s) = v["to"].as_str() else { continue };
        // the same test undo uses: a plain, visible path inside the home folder, or the line is not listed at all
        if tree::under_home(home, to_s).is_none() {
            continue;
        }
        let from_s = v["from"].as_str().unwrap_or("");
        if jkind != "mkdir" && tree::under_home(home, from_s).is_none() {
            continue;
        }
        let to = to_s[2..].to_string();
        let from = if jkind == "mkdir" { String::new() } else { from_s[2..].to_string() };
        let kind = match jkind {
            "file" => "filed",
            "mkdir" => "folder_created",
            "dir" if parent_of(&from) == parent_of(&to) => "renamed",
            "dir" | "move" => "moved",
            _ => continue,
        };
        let (actor, reason) = match v["actor"].as_str() {
            Some(a) => (actor_name(a), clean(v["reason"].as_str().unwrap_or(""))),
            None if jkind == "mkdir" => ("you", "you made a new folder".to_string()),
            None if jkind == "dir" => ("you", "you changed your folders".to_string()),
            None => match v["id"].as_str().and_then(|id| recs.iter().find(|r| r.id == id)) {
                Some(r) => actor_reason(&r.by, &r.kind),
                None => ("unknown", String::new()),
            },
        };
        let reason = if actor == "unknown" && reason.is_empty() { "recorded before Hestia kept track of who decided".to_string() } else { reason };
        lines.push(Line { batch: batch.to_string(), when, kind, actor, reason, from, to, folder: jkind == "dir" });
    }
    // one item per batch, kind, actor and reason: a batch can hold several decisions
    let mut groups: BTreeMap<(String, &str, &str, String), Vec<&Line>> = BTreeMap::new();
    for l in &lines {
        groups.entry((l.batch.clone(), l.kind, l.actor, l.reason.clone())).or_default().push(l);
    }
    let mut ordinal: BTreeMap<String, usize> = BTreeMap::new();
    for ((batch, kind, actor, reason), ls) in groups {
        let n = ordinal.entry(batch.clone()).or_default();
        let id = format!("{batch}:{n}");
        *n += 1;
        let count = ls.len();
        let first = ls[0];
        let parents: BTreeSet<&str> = ls.iter().map(|l| parent_of(&l.to)).collect();
        let summary = match kind {
            "filed" if count == 1 => format!("Filed {} into {}", name_of(&first.to), nice(parent_of(&first.to))),
            "filed" if parents.len() == 1 => format!("Filed {} into {}", plural(count, "file", "files"), nice(parent_of(&first.to))),
            "filed" => format!("Filed {} into {}", plural(count, "file", "files"), plural(parents.len(), "folder", "folders")),
            "renamed" => format!("Renamed the folder {} to {}", name_of(&first.from), name_of(&first.to)),
            "moved" if count == 1 && first.folder => format!("Moved the folder {} into {}", name_of(&first.from), nice(parent_of(&first.to))),
            "moved" if count == 1 => format!("Moved {} into {}", name_of(&first.from), nice(parent_of(&first.to))),
            // a group move (`move_many`): files and folders the person chose, one batch
            "moved" if parents.len() == 1 => format!("Moved {} into {}", plural(count, "item", "items"), nice(parent_of(&first.to))),
            "moved" => format!("Moved {} into {}", plural(count, "item", "items"), plural(parents.len(), "folder", "folders")),
            _ => format!("Made a new folder {}", nice(&first.to)),
        };
        out.push(Item {
            id,
            at: rfc(first.when),
            kind,
            actor,
            reason,
            summary: clean(&summary),
            count,
            paths: ls.iter().filter_map(|l| path_ok(&l.to)).take(PATHS_CAP).collect(),
            undoable: true,
            batch: Some(batch),
            when: first.when,
        });
    }
}

/// `<stream>/steam-shortcuts.jsonl`: games Hestia added to Steam, and their undos. Only the name is shown (never Steam's
/// folders). An add is undoable (`file --undo --batch ID`) until its undo line is in the journal.
fn steam_items(stream: &Path, out: &mut Vec<Item>) {
    let raw: Vec<Value> = tail_lines(&stream.join(crate::steam::JOURNAL)).iter().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let removed: BTreeSet<&str> = raw.iter().filter(|v| v["kind"] == "steam_removed").filter_map(|v| v["of"].as_str()).collect();
    for v in &raw {
        let (Some(batch), Some(when)) = (v["batch"].as_str(), parse_time(&v["batch"])) else { continue };
        let name = clean(v["name"].as_str().unwrap_or(""));
        if name.is_empty() {
            continue;
        }
        match v["kind"].as_str() {
            Some("steam_shortcut") => out.push(Item {
                id: format!("{batch}:steam"),
                at: rfc(when),
                kind: "steam_added",
                actor: "you",
                reason: "you added it from Hestia".into(),
                summary: clean(&format!("Added {name} to Steam")),
                count: 1,
                paths: vec![],
                undoable: !removed.contains(batch),
                batch: Some(batch.to_string()),
                when,
            }),
            Some("steam_removed") => out.push(Item {
                id: format!("undone:{}:steam", rfc(when)),
                at: rfc(when),
                kind: "undone",
                actor: "you",
                reason: "you pressed Undo".into(),
                summary: clean(&format!("Took {name} back out of Steam")),
                count: 1,
                paths: vec![],
                undoable: false,
                batch: None,
                when,
            }),
            _ => {}
        }
    }
}

/// `<stream>/apps.jsonl`: applications uninstalled from Hestia (`apps.rs`), with how to get each one back. Never a batch:
/// `file --undo` cannot reinstall.
fn app_items(stream: &Path, out: &mut Vec<Item>) {
    for l in tail_lines(&stream.join(crate::apps::JOURNAL)) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let (Some(batch), Some(when)) = (v["batch"].as_str(), parse_time(&v["batch"])) else { continue };
        let (name, back) = (clean(v["name"].as_str().unwrap_or("")), clean(v["reinstall"].as_str().unwrap_or("")));
        let (kind, summary, reason) = match v["kind"].as_str() {
            Some("app_removed") => ("app_removed", format!("Uninstalled {name}"), format!("you asked. To get it back: {back}")),
            Some("app_uninstall_asked") => ("app_uninstall_asked", format!("Asked Steam to uninstall {name}"), format!("you asked. To get it back: {back}")),
            _ => continue,
        };
        if name.is_empty() || batch.len() > 40 {
            continue;
        }
        out.push(Item {
            id: format!("{batch}:app"),
            at: rfc(when),
            kind,
            actor: "you",
            reason: clean(&reason),
            summary: clean(&summary),
            count: 1,
            paths: vec![],
            undoable: false,
            batch: None,
            when,
        });
    }
}

/// `<stream>/undone.jsonl`: one line per undo that put something back, written by `tree::undo_batch`.
fn undone_items(home: &Path, stream: &Path, out: &mut Vec<Item>) {
    for l in tail_lines(&stream.join("undone.jsonl")) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let Some(when) = parse_time(&v["at"]) else { continue };
        let num = |k: &str| v[k].as_u64().unwrap_or(0).min(1_000_000) as usize;
        let (files, folders, removed) = (num("files"), num("folders"), num("removed"));
        let count = files + folders + removed;
        if count == 0 {
            continue;
        }
        let paths: Vec<String> = v["paths"]
            .as_array()
            .map(|a| a.iter().filter_map(|p| p.as_str()).filter(|p| tree::under_home(home, p).is_some()).filter_map(|p| path_ok(&p[2..])).take(PATHS_CAP).collect())
            .unwrap_or_default();
        let mut parts = Vec::new();
        if files > 0 {
            parts.push(format!("Put back {}", plural(files, "file", "files")));
        }
        if folders > 0 {
            parts.push(format!("put back {}", plural(folders, "folder", "folders")));
        }
        if removed > 0 {
            parts.push(format!("took away {}", plural(removed, "new folder", "new folders")));
        }
        let mut summary = parts.join(" and ");
        if files == 0 {
            summary = summary[..1].to_uppercase() + &summary[1..];
        }
        out.push(Item {
            id: format!("undone:{}", rfc(when)),
            at: rfc(when),
            kind: "undone",
            actor: "you",
            reason: "you pressed Undo".into(),
            summary,
            count,
            paths,
            undoable: false,
            batch: None,
            when,
        });
    }
}

/// `<share>/hestia/watch-history.jsonl`: `{"at":epoch,"result":"ok: ... | FAILED: ...","commits":N}`, one per watcher run.
/// Runs that changed nothing, and the routine "waiting for a quieter moment" runs, are not events. A failure that repeats
/// run after run with the same words is one item (at its first run, with how many runs it covers).
fn watch_items(home: &Path, history: &Path, out: &mut Vec<Item>) {
    let mut runs: Vec<(i64, String, u64)> = tail_lines(history)
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| Some((v["at"].as_i64()?, v["result"].as_str()?.to_string(), v["commits"].as_u64().unwrap_or(0))))
        .collect();
    runs.sort_by_key(|r| r.0);
    let home_s = home.to_string_lossy();
    let mut last_failed: Option<usize> = None; // index in `out` of the failure the previous runs began
    let mut last_text = String::new();
    for (at, result, commits) in runs {
        let Some(when) = DateTime::from_timestamp(at, 0) else { continue };
        if let Some(text) = result.strip_prefix("FAILED") {
            let text = clean(&text.trim_start_matches(':').trim().replace(home_s.as_ref(), "~"));
            if let (Some(i), true) = (last_failed, text == last_text) {
                out[i].count += 1;
                continue;
            }
            last_failed = Some(out.len());
            last_text = text.clone();
            out.push(Item {
                id: format!("backup:{at}"),
                at: rfc(when),
                kind: "backup_failed",
                actor: "watcher",
                reason: "the backup ran by itself and could not finish".into(),
                summary: clean(&format!("Backup could not finish: {text}")),
                count: 1,
                paths: vec![],
                undoable: false,
                batch: None,
                when,
            });
            continue;
        }
        if result.starts_with("busy") || result.starts_with("battery") || result.starts_with("git is busy") {
            continue; // routine waiting does not end a run of failures
        }
        last_failed = None;
        if result.starts_with("ok") && commits > 0 {
            let n = commits.min(1_000_000) as usize;
            out.push(Item {
                id: format!("backup:{at}"),
                at: rfc(when),
                kind: "backup_saved",
                actor: "watcher",
                reason: "the backup ran by itself when the computer was quiet".into(),
                summary: format!("Backup saved {}", plural(n, "change", "changes")),
                count: n,
                paths: vec![],
                undoable: false,
                batch: None,
                when,
            });
        }
    }
}

/// `<share>/hestia/auto-updates.jsonl`, one line each time Hestia updated itself (`autoupdate.rs`). Only the time is used.
fn update_items(history: &Path, out: &mut Vec<Item>) {
    for l in tail_lines(history) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let Some(when) = parse_time(&v["at"]) else { continue };
        out.push(Item {
            id: format!("update:{}", rfc(when)),
            at: rfc(when),
            kind: "hestia_updated",
            actor: "hestia_rule",
            reason: "automatic updates are on".into(),
            summary: "Hestia updated itself".into(),
            count: 1,
            paths: vec![],
            undoable: false,
            batch: None,
            when,
        });
    }
}

/// The kind label as plain words: `finance/tax_returns` -> `tax returns`.
fn label_of(choice: &str) -> String {
    name_of(choice).replace(['-', '_'], " ")
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// `<stream>/answers.jsonl` (`answers.rs`): questions asked (grouped per run and top folder) and answers given. An
/// answer that moved files carries its journal batch, and is undoable while the journal still holds it (`batches`).
fn answer_items(stream: &Path, batches: &BTreeSet<String>, out: &mut Vec<Item>) {
    let choice_ok = |s: &str| s.len() <= 80 && !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | ':' | '.'));
    let id_ok = |s: &str| s.len() <= 64 && !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    // (at, actor, top folder) -> folders asked about
    let mut asked: BTreeMap<(DateTime<Utc>, &'static str, String), BTreeSet<String>> = BTreeMap::new();
    for l in tail_lines(&stream.join(crate::answers::FILE)) {
        let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
        let (Some(when), Some(id), Some(folder)) = (parse_time(&v["at"]), v["id"].as_str().filter(|s| id_ok(s)), v["folder"].as_str()) else { continue };
        // the home folder itself, or a plain, visible path inside it; nothing else is ever listed
        if !(folder.is_empty() || tree::rel_ok(folder) && path_ok(folder).is_some()) {
            continue;
        }
        let actor = match v["actor"].as_str() {
            Some("you") => "you",
            Some("model") => "model",
            _ => continue,
        };
        match v["kind"].as_str() {
            Some("asked") => {
                let top = folder.split('/').next().unwrap_or("").to_string();
                asked.entry((when, actor, top)).or_default().insert(folder.to_string());
            }
            Some("answered") => {
                let Some(choice) = v["choice"].as_str().filter(|s| choice_ok(s)) else { continue };
                let label = label_of(choice);
                let batch = v["batch"].as_str().filter(|b| batches.contains(*b)).map(String::from);
                let (who, reason) = if actor == "you" { ("You", format!("you answered: {label}")) } else { ("The models", format!("both models agreed: {label}")) };
                out.push(Item {
                    id: format!("answered:{id}:{}", rfc(when)),
                    at: rfc(when),
                    kind: "question_answered",
                    actor,
                    reason: clean(&reason),
                    summary: clean(&format!("{who} answered: {} for {}", capital(&label), nice(folder))),
                    count: 1,
                    paths: (!folder.is_empty()).then(|| folder.to_string()).into_iter().collect(),
                    undoable: batch.is_some(),
                    batch,
                    when,
                });
            }
            _ => continue,
        }
    }
    let mut ordinal: BTreeMap<DateTime<Utc>, usize> = BTreeMap::new();
    for ((when, actor, top), folders) in asked {
        let n = ordinal.entry(when).or_default();
        let id = format!("asked:{}:{n}", rfc(when));
        *n += 1;
        let count = folders.len();
        let summary = match folders.iter().next() {
            Some(only) if count == 1 => format!("Hestia has a question about {}", nice(only)),
            _ => format!("Hestia has {} about {}", plural(count, "question", "questions"), nice(&top)),
        };
        out.push(Item {
            id,
            at: rfc(when),
            kind: "question_asked",
            actor,
            reason: "no rule knew what these files are, so the models had a look".into(),
            summary: clean(&summary),
            count,
            paths: folders.into_iter().filter(|f| !f.is_empty()).take(PATHS_CAP).collect(),
            undoable: false,
            batch: None,
            when,
        });
    }
}

/// Everything Hestia did, in no particular order.
fn actions(home: &Path, stream: &Path, history: &Path) -> Vec<Item> {
    let mut items = Vec::new();
    journal_items(home, stream, &mut items);
    let batches: BTreeSet<String> = items.iter().filter_map(|i| i.batch.clone()).collect();
    answer_items(stream, &batches, &mut items);
    undone_items(home, stream, &mut items);
    steam_items(stream, &mut items);
    app_items(stream, &mut items);
    watch_items(home, history, &mut items);
    update_items(&history.with_file_name(crate::autoupdate::HISTORY), &mut items);
    items
}

/// Newest first; the id settles items of the same moment.
fn order(a: (DateTime<Utc>, &str), b: (DateTime<Utc>, &str)) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| b.1.cmp(a.1))
}

/// The feed, newest first.
pub fn feed(home: &Path, stream: &Path, history: &Path, opts: &Opts) -> Vec<Item> {
    let mut items = actions(home, stream, history);
    if let Some(since) = opts.since {
        items.retain(|i| i.when >= since);
    }
    items.sort_by(|a, b| order((a.when, &a.id), (b.when, &b.id)));
    items.truncate(opts.limit.clamp(1, MAX_LIMIT));
    items
}

/// One page of the feed as `view` asks for it: actions, documents or both, newest first. An error only when documents
/// are asked for and the person's sensitive paths cannot be known.
pub fn page(home: &Path, stream: &Path, history: &Path, opts: &Opts, view: &View) -> Result<Vec<Entry>> {
    enum Next {
        Action(Item),
        Document(documents::Found),
    }
    let show = if view.saved.is_some() { Show::Documents } else { view.show };
    let (from, until) = view.saved.as_ref().map(|s| s.bounds(Utc::now())).transpose()?.unwrap_or_default();
    let since = opts.since.max(from);
    let mut docs = match show {
        Show::Actions => None,
        _ => Some(documents::Documents::load(home, stream, view.manifest.as_deref())?),
    };
    if let (Some(d), Some(saved)) = (docs.as_mut(), &view.saved) {
        d.narrow(&saved.query());
    }
    let wanted = |when: DateTime<Utc>, id: &str| {
        since.is_none_or(|s| when >= s) && until.is_none_or(|u| when < u) && view.before.as_ref().is_none_or(|b| b.admits(when, id))
    };
    let mut all: Vec<(DateTime<Utc>, String, Next)> = Vec::new();
    if show != Show::Documents {
        all.extend(actions(home, stream, history).into_iter().filter(|i| wanted(i.when, &i.id)).map(|i| (i.when, i.id.clone(), Next::Action(i))));
    }
    if let Some(d) = &docs {
        all.extend(d.found().into_iter().filter(|f| wanted(f.when, &f.id)).map(|f| (f.when, f.id.clone(), Next::Document(f))));
    }
    all.sort_by(|a, b| order((a.0, &a.1), (b.0, &b.1)));
    all.truncate(opts.limit.clamp(1, MAX_LIMIT));
    let mut dirs = Default::default();
    Ok(all
        .into_iter()
        .filter_map(|(when, id, next)| {
            let cursor = format!("{},{id}", when.to_rfc3339_opts(SecondsFormat::Nanos, true));
            let (item, document) = match next {
                Next::Action(item) => (item, None),
                Next::Document(found) => {
                    let (item, doc) = docs.as_ref()?.item(home, &found, &mut dirs);
                    (item, Some(doc))
                }
            };
            Some(Entry { item, document, cursor })
        })
        .collect())
}

/// JSON lines, stopping before the output would pass `OUTPUT_CAP` bytes.
pub fn render<T: Serialize>(items: &[T]) -> String {
    let mut out = String::new();
    for i in items {
        let Ok(line) = serde_json::to_string(i) else { continue };
        if out.len() + line.len() + 1 > OUTPUT_CAP {
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Where the watcher keeps its run history.
pub fn history_path() -> Option<PathBuf> {
    Some(crate::share_dir()?.join("hestia/watch-history.jsonl"))
}

/// With none of `--filter`, `--before` and `--view` the output is the plain feed; with any, each line also has a `cursor`.
pub fn cmd_feed(since: Option<String>, before: Option<String>, filter: Option<Show>, saved: Option<String>, limit: usize, manifest: Option<PathBuf>, stream: &Path) -> Result<()> {
    let home = crate::home()?;
    let since = since.map(|s| parse_since(&s, Utc::now())).transpose()?;
    let history = history_path().unwrap_or_default();
    let opts = Opts { since, limit };
    if before.is_none() && filter.is_none() && saved.is_none() {
        print!("{}", render(&feed(&home, stream, &history, &opts)));
        return Ok(());
    }
    let before = before.map(|b| Before::parse(&b, Utc::now())).transpose()?;
    let view = View { show: filter.unwrap_or_default(), before, manifest, saved: None };
    let entries = match saved {
        Some(name) => substreams::page(&home, stream, &history, &name, &opts, &view)?,
        None => page(&home, stream, &history, &opts, &view)?,
    };
    print!("{}", render(&entries));
    Ok(())
}
