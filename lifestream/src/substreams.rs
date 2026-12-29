//! Saved views over the Stream (#335, #14): substreams, live searches that take the place of folders. A view is a name
//! and a query (words, kind, a time range), nothing else: it holds no file list and no copy, and saving, listing, using or
//! removing one moves, deletes and changes none of the person's files. Matching is `query.rs`, the listing is the feed's
//! documents (`feed.rs`), so the deny-list and the sensitive paths apply exactly as there.
//!
//! The views are kept in one small file, `<stream>/views.json`. It is read as untrusted: a link, a large file, an unknown
//! field or a value that would be refused at saving is an error, and a file that cannot be read is never written over.

use crate::feed::{self, parse_since, Entry, Opts};
use crate::query::Query;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub const FILE: &str = "views.json";
pub const MAX_VIEWS: usize = 100;
const FILE_CAP: u64 = 128 * 1024;
const NAME_CAP: usize = 40;
const WORDS_CAP: usize = 200;
const WORD_COUNT_CAP: usize = 12;
const KIND_CAP: usize = 60;
const TIME_CAP: usize = 40;

/// From (included) and until (not included); either may be open.
pub(crate) type Bounds = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

/// One saved view. At least one of the four parts of the query is set.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    /// letters, digits, single spaces, `-` and `_`; unique without regard to case
    pub name: String,
    /// every word must appear in the path, kind or tags
    pub words: Option<String>,
    /// the kind starts with this (`document`, `document/pdf`)
    pub kind: Option<String>,
    /// from this time on; `7d` and the like are measured from the moment the view is opened
    pub since: Option<String>,
    /// strictly older than this time
    pub before: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    views: Vec<Saved>,
}

impl Saved {
    /// The words and kind as the one search takes them.
    pub(crate) fn query(&self) -> Query {
        Query { text: self.words.clone(), kind_prefix: self.kind.clone(), ..Default::default() }
    }

    /// The time range at `now`.
    pub(crate) fn bounds(&self, now: DateTime<Utc>) -> Result<Bounds> {
        let at = |t: &Option<String>| t.as_deref().map(|t| parse_since(t, now)).transpose();
        Ok((at(&self.since)?, at(&self.before)?))
    }

    fn check(&self) -> Result<()> {
        check_name(&self.name)?;
        if self.words.is_none() && self.kind.is_none() && self.since.is_none() && self.before.is_none() {
            bail!("a view needs words, a kind or a time to look for");
        }
        if let Some(w) = &self.words {
            let odd = |c: char| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
            if w.trim().is_empty() || w.chars().count() > WORDS_CAP || w.split_whitespace().count() > WORD_COUNT_CAP || w.chars().any(odd) {
                bail!("words: 1 to {WORD_COUNT_CAP} plain words, at most {WORDS_CAP} characters");
            }
        }
        if let Some(k) = &self.kind {
            if k.is_empty() || k.len() > KIND_CAP || !k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '/' | '-' | '_' | '.' | '+')) {
                bail!("kind: lower-case letters, digits and / - _ . + (like document/pdf)");
            }
        }
        if [&self.since, &self.before].into_iter().flatten().any(|t| t.len() > TIME_CAP || t.trim() != t) {
            bail!("a time is 30m, 2h, 7d or like 2026-11-18T09:00:00Z");
        }
        self.bounds(Utc::now())?;
        Ok(())
    }
}

fn check_name(name: &str) -> Result<()> {
    let plain = name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
    let starts = name.chars().next().is_some_and(char::is_alphanumeric);
    if !plain || !starts || name.ends_with(' ') || name.contains("  ") || name.chars().count() > NAME_CAP {
        bail!("name: 1 to {NAME_CAP} letters, digits, single spaces, - or _, starting with a letter or digit");
    }
    Ok(())
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The saved views, in the order they were first saved. No file yet: none.
pub fn list(stream: &Path) -> Result<Vec<Saved>> {
    let path = stream.join(FILE);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if !meta.is_file() || meta.len() > FILE_CAP {
        bail!("{}: not a plain small file, so it is not read", path.display());
    }
    let mut text = String::new();
    fs::File::open(&path)?.take(FILE_CAP).read_to_string(&mut text).with_context(|| format!("reading {}", path.display()))?;
    let stored: Stored = serde_json::from_str(&text).with_context(|| format!("{}: not a list of views", path.display()))?;
    if stored.views.len() > MAX_VIEWS {
        bail!("{}: more than {MAX_VIEWS} views", path.display());
    }
    for (i, v) in stored.views.iter().enumerate() {
        v.check().with_context(|| format!("{}: view {}", path.display(), i + 1))?;
        if stored.views[..i].iter().any(|o| same(&o.name, &v.name)) {
            bail!("{}: two views with one name", path.display());
        }
    }
    Ok(stored.views)
}

/// The view of this name (case does not matter).
pub fn get(stream: &Path, name: &str) -> Result<Saved> {
    check_name(name)?;
    list(stream)?.into_iter().find(|v| same(&v.name, name)).with_context(|| format!("no saved view called {name}"))
}

/// Written beside and renamed over, readable by this person only.
fn store(stream: &Path, views: Vec<Saved>) -> Result<()> {
    let text = serde_json::to_string_pretty(&Stored { views })? + "\n";
    if text.len() as u64 > FILE_CAP {
        bail!("too many views to keep: remove one first");
    }
    fs::create_dir_all(stream)?;
    let tmp = stream.join(format!("{FILE}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);
    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?.write_all(text.as_bytes())?;
    fs::rename(&tmp, stream.join(FILE))?;
    Ok(())
}

/// Keep a view; returns it as stored (words single-spaced). A view of that name is only written over with `replace`.
pub fn save(stream: &Path, mut view: Saved, replace: bool) -> Result<Saved> {
    // control characters are left in place for `check` to refuse
    view.words = view.words.map(|w| if w.chars().any(char::is_control) { w } else { w.split_whitespace().collect::<Vec<_>>().join(" ") });
    view.check()?;
    if let (Some(from), Some(until)) = view.bounds(Utc::now())? {
        if from >= until {
            bail!("nothing can be both from `since` and older than `before`: swap them");
        }
    }
    let mut views = list(stream)?;
    match views.iter().position(|v| same(&v.name, &view.name)) {
        Some(_) if !replace => bail!("there is already a view called {}: use --replace, or another name", view.name),
        Some(i) => views[i] = view.clone(),
        None if views.len() >= MAX_VIEWS => bail!("{MAX_VIEWS} views are saved already: remove one first"),
        None => views.push(view.clone()),
    }
    store(stream, views)?;
    Ok(view)
}

/// Forget a view; returns the name it had.
pub fn remove(stream: &Path, name: &str) -> Result<String> {
    check_name(name)?;
    let mut views = list(stream)?;
    let i = views.iter().position(|v| same(&v.name, name)).with_context(|| format!("no saved view called {name}"))?;
    let gone = views.remove(i);
    store(stream, views)?;
    Ok(gone.name)
}

/// One page of the saved view `name`: its documents, newest first, paged as `feed::page` pages (`view.before` is the
/// cursor; `view.show` does not matter). This is what a screen calls.
pub fn page(home: &Path, stream: &Path, history: &Path, name: &str, opts: &Opts, view: &feed::View) -> Result<Vec<Entry>> {
    let view = feed::View { saved: Some(get(stream, name)?), ..view.clone() };
    feed::page(home, stream, history, opts, &view)
}
