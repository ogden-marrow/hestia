//! Tree: the folders of `tree.toml`, nested, each with the rule that fills it in plain words and how
//! many files it holds now, and above them the inboxes with what is not filed yet. A view only: rules are
//! changed on the Rules screen. Files are counted (names only, nothing is opened) on a background thread.

use super::{style, Pane, State};
use crate::design::{Design, Surface};
use crate::files::home;
use crate::questions::{button, heading};
use crate::today::count;
use lifestream::tree::{Folder, Tree};
use rune::tok::{self, type_};
use rune::{col, row, text, El, ScrollSpec, Tx};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// What an inbox holds right now: loose files (waiting to be filed) and folders (kept whole).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loose {
    pub files: usize,
    pub folders: usize,
}

#[derive(Default, Debug, PartialEq)]
pub struct Counts {
    /// folder of the tree -> files in it and below; `None` when it can't be read; no entry when it is not there
    pub folders: HashMap<String, Option<usize>>,
    /// the same three answers for each inbox
    pub inboxes: HashMap<String, Option<Loose>>,
}

#[derive(Default)]
pub struct View {
    /// the view's own copy, read from disk each time, so looking never touches what Rules is editing
    pub tree: Tree,
    /// why `tree.toml` could not be read
    pub problem: Option<String>,
    pub closed: HashSet<String>,
    pub counts: Option<Counts>,
    slot: Arc<Mutex<Option<Counts>>>,
    busy: bool,
    again: bool,
}

/// A folder to draw: its path, how deep it sits and whether it has folders under it.
#[derive(Debug, PartialEq)]
pub struct Node {
    pub path: String,
    pub depth: usize,
    pub parent: bool,
}

/// Every folder of the tree, parents before children, A to Z, leaving out what sits in a closed folder.
pub fn nodes(tree: &Tree, closed: &HashSet<String>) -> Vec<Node> {
    let mut dirs = tree.dirs();
    dirs.sort_by_cached_key(|p| p.split('/').map(|c| (c.to_lowercase(), c.to_string())).collect::<Vec<_>>());
    let parents: HashSet<&str> = dirs.iter().filter_map(|p| p.rsplit_once('/').map(|x| x.0)).collect();
    dirs.iter()
        .filter(|p| !p.match_indices('/').any(|(i, _)| closed.contains(&p[..i])))
        .map(|p| Node { path: p.clone(), depth: p.matches('/').count(), parent: parents.contains(p.as_str()) })
        .collect()
}

fn either(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// One alternative of a name pattern that is only plain letters: (pinned to the start, to the end, the letters).
fn literal(part: &str) -> Option<(bool, bool, String)> {
    let (start, part) = part.strip_prefix('^').map_or((false, part), |p| (true, p));
    let (end, part) = part.strip_suffix('$').filter(|p| !p.ends_with('\\')).map_or((false, part), |p| (true, p));
    let mut out = String::new();
    let mut chars = part.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next().filter(char::is_ascii_punctuation)?),
            '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' => return None,
            _ => out.push(c),
        }
    }
    (!out.is_empty()).then_some((start, end, out))
}

/// A file-name pattern as words: "(?i)invoice|receipt" -> "names with “invoice” or “receipt”". A pattern
/// that is more than words is shown as it is written rather than guessed at.
pub fn name_words(pattern: &str) -> String {
    let body = pattern.strip_prefix("(?i)").unwrap_or(pattern);
    let body = body.strip_prefix('(').and_then(|x| x.strip_suffix(')')).filter(|x| !x.contains(['(', ')'])).unwrap_or(body);
    let Some(parts) = body.split('|').map(literal).collect::<Option<Vec<_>>>() else {
        return format!("names matching the pattern “{pattern}”");
    };
    let mut groups: Vec<(&str, Vec<String>)> = Vec::new();
    for (start, end, word) in parts {
        let how = match (start, end) {
            (false, false) => "with",
            (true, false) => "starting with",
            (false, true) => "ending in",
            (true, true) => "exactly",
        };
        match groups.iter_mut().find(|g| g.0 == how) {
            Some(g) => g.1.push(format!("“{word}”")),
            None => groups.push((how, vec![format!("“{word}”")])),
        }
    }
    let said: Vec<String> = groups.iter().map(|(how, w)| format!("{how} {}", either(w))).collect();
    format!("names {}", either(&said))
}

fn sentence(f: &Folder) -> Option<String> {
    if !criteria(f) {
        return None;
    }
    let mut v = vec![if f.kind.is_empty() {
        "Takes any kind of file".to_string()
    } else {
        format!("Takes: {}", f.kind.iter().map(|k| crate::kinds::label(k)).collect::<Vec<_>>().join(", "))
    }];
    if !f.tag.is_empty() {
        v.push(format!("only labeled {}", f.tag.iter().map(|t| format!("“{t}”")).collect::<Vec<_>>().join(" and ")));
    }
    if let Some(n) = &f.name {
        v.push(format!("only {}", name_words(n)));
    }
    if f.by_year {
        v.push("a folder for each year".into());
    }
    Some(v.join("  ·  "))
}

fn criteria(f: &Folder) -> bool {
    !(f.kind.is_empty() && f.tag.is_empty() && f.name.is_none())
}

/// An earlier folder that takes everything this rule would. The engine files by the first folder in the
/// plan that accepts a file, so nothing ever reaches such a rule.
fn taken_first(tree: &Tree, i: usize) -> Option<&str> {
    let f = &tree.folders[i];
    let within = |k: &String, e: &Folder| e.kind.iter().any(|x| k == x || k.strip_prefix(x.as_str()).is_some_and(|r| r.starts_with('/')));
    tree.folders[..i].iter().find(|e| {
        e.path != f.path && criteria(e)
            && (e.kind.is_empty() || (!f.kind.is_empty() && f.kind.iter().all(|k| within(k, e))))
            && e.tag.iter().all(|t| f.tag.contains(t))
            && (e.name.is_none() || e.name == f.name)
    }).map(|e| e.path.as_str())
}

/// What fills this folder, in words.
pub fn rule(tree: &Tree, path: &str) -> String {
    let said: Vec<String> = tree.folders.iter().enumerate().filter(|(_, f)| f.path == path).filter_map(|(i, f)| {
        let mut said = sentence(f)?;
        if let Some(first) = taken_first(tree, i) {
            said.push_str(&format!("  ·  but nothing reaches it: {first} comes first in the plan and takes these"));
        }
        Some(said)
    }).collect();
    if !said.is_empty() {
        return said.join("  Or: ");
    }
    let parent = tree.folders.iter().any(|f| f.path.strip_prefix(path).is_some_and(|r| r.starts_with('/')));
    if parent { "No rule of its own. It holds the folders below." } else { "No rule: nothing is filed here automatically." }.into()
}

fn hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

/// Files in `dir` and below, noting the total of each folder in `wanted` on the way. Hidden names are left
/// out and links are not followed, except a folder the tree itself names (its files count there only).
fn walk(dir: &Path, rel: &str, wanted: &HashSet<String>, out: &mut HashMap<String, Option<usize>>) -> usize {
    let listed = wanted.contains(rel);
    let Ok(entries) = std::fs::read_dir(dir) else {
        // not there (or not a folder) is no entry at all; a folder that is there and can't be opened says so
        if listed && dir.is_dir() {
            out.insert(rel.to_string(), None);
        }
        return 0;
    };
    let mut total = 0;
    for e in entries.flatten() {
        if hidden(&e.file_name()) {
            continue;
        }
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_file() {
            total += 1;
        } else if kind.is_dir() {
            total += walk(&e.path(), &format!("{rel}/{}", e.file_name().to_string_lossy()), wanted, out);
        } else if kind.is_symlink() {
            let child = format!("{rel}/{}", e.file_name().to_string_lossy());
            if wanted.contains(&child) {
                walk(&e.path(), &child, wanted, out);
            }
        }
    }
    if listed {
        out.insert(rel.to_string(), Some(total));
    }
    total
}

/// The direct, visible contents of an inbox; `None` inside when it can't be read.
fn loose(dir: &Path) -> Option<Loose> {
    let mut l = Loose::default();
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        match e.file_type() {
            Ok(t) if !hidden(&e.file_name()) && t.is_file() => l.files += 1,
            Ok(t) if !hidden(&e.file_name()) && t.is_dir() => l.folders += 1,
            _ => {}
        }
    }
    Some(l)
}

/// Count everything the view shows. One walk of each top folder, however deep the tree goes.
pub fn tally(home: &Path, tree: &Tree) -> Counts {
    let wanted: HashSet<String> = tree.dirs().into_iter().collect();
    let mut c = Counts::default();
    for top in wanted.iter().filter(|p| !p.contains('/')) {
        walk(&home.join(top), top, &wanted, &mut c.folders);
    }
    for i in &tree.inbox {
        let dir = home.join(i);
        if dir.is_dir() {
            c.inboxes.insert(i.clone(), loose(&dir));
        }
    }
    c
}

impl State {
    /// Read `tree.toml` again and start counting.
    pub(crate) fn ruletree_load(&mut self) {
        let (tree, problem) = if self.fixture {
            (self.tree.clone(), None)
        } else if !self.tree_path.exists() {
            (Tree::default(), None)
        } else {
            match Tree::load(&self.tree_path) {
                Ok(t) => (t, None),
                Err(e) => (Tree::default(), Some(format!("{e:#}"))),
            }
        };
        self.ruletree.tree = tree;
        self.ruletree.problem = problem;
        if !self.fixture {
            self.ruletree_count();
        }
    }

    fn ruletree_count(&mut self) {
        if self.ruletree.busy {
            self.ruletree.again = true;
            return;
        }
        self.ruletree.busy = true;
        let (slot, wake, tree, home) = (self.ruletree.slot.clone(), self.jobs.waker(), self.ruletree.tree.clone(), home());
        std::thread::spawn(move || {
            let c = tally(&home, &tree);
            *slot.lock().unwrap() = Some(c);
            if let Some(w) = wake {
                w();
            }
        });
    }

    /// Take a finished count, if there is one. Until then the last one stays on screen.
    pub(crate) fn ruletree_drain(&mut self) -> bool {
        let Some(c) = self.ruletree.slot.lock().unwrap().take() else { return false };
        self.ruletree.counts = Some(c);
        self.ruletree.busy = false;
        if std::mem::take(&mut self.ruletree.again) {
            self.ruletree_count();
        }
        true
    }

    pub(crate) fn ruletree_toggle(&mut self, path: &str) {
        if !self.ruletree.closed.remove(path) {
            self.ruletree.closed.insert(path.to_string());
        }
    }

    /// Show this folder on the Folders screen: opened, selected and in view.
    pub(crate) fn ruletree_open(&mut self, rel: &str, tx: &mut Tx) {
        let mut at = home();
        for part in rel.split('/') {
            at.push(part);
            self.tree_open.insert(at.clone());
        }
        self.tree_inline = None;
        self.tree_multi = None;
        self.tree_select(at.clone());
        self.go_pane(Pane::Folders);
        tx.scroll_center(format!("tr-{}", at.display())); // in the middle, so what is inside shows below
    }
}

/// The number beside a folder. `None` for the whole count means it has not come in yet.
fn files_said(counts: Option<&Counts>, path: &str) -> String {
    match counts.map(|c| c.folders.get(path)) {
        None => "counting…".into(),
        Some(None) => "not made yet".into(),
        Some(Some(None)) => "can't be read".into(),
        Some(Some(Some(0))) => "no files".into(),
        Some(Some(Some(n))) => count(*n, "file", "files"),
    }
}

fn there(counts: Option<&Counts>, path: &str) -> bool {
    counts.is_some_and(|c| c.folders.contains_key(path) || c.inboxes.contains_key(path))
}

/// One line of the view: twist, folder, name over its explanation, the number, and Open.
#[allow(clippy::too_many_arguments)]
fn line(d: &Design, key: &str, path: &str, depth: usize, twist: Option<bool>, name: &str, about: String, number: String, open: bool) -> El {
    let t = d.theme();
    let mark = d.size(16.0);
    let mut r = row().key(key.to_string()).w_full().py(d.gap() * 0.5).pl(d.item_px() + depth as f32 * d.size(18.0)).pr(d.item_px()).gap(d.gap()).center_y().radius(d.r(tok::radius::SM))
        .child(match twist {
            Some(closed) => text(if closed { "▸" } else { "▾" }.to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).w(mark),
            None => col().size(mark, mark),
        })
        .child(rune::icon(&crate::icons::FOLDER, mark).color(d.accent_color()))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(1.0)
            .child(text(name.to_string()).font(style(d, type_::BODY)).color(t.text).truncate())
            .child(text(about).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()))
        .child(row().w(d.size(96.0)).justify_end().child(text(number).key(format!("{key}-n")).font(style(d, type_::LABEL)).color(t.text_secondary)))
        .child(row().w(d.size(68.0)).justify_end().children(open.then(|| {
            let path = path.to_string();
            row().key(format!("{key}-open")).h(d.row_h()).px(d.item_px()).center_y().radius(d.r(tok::radius::SM)).border(1.0, t.card_border)
                .on_press_tx(move |s: &mut State, tx: &mut Tx| s.ruletree_open(&path, tx)).label(format!("Open {name}"))
                .child(text("Open").font(style(d, type_::LABEL)).color(t.text))
        })));
    if twist.is_some() {
        let path = path.to_string();
        r = r.on_press(move |s: &mut State| s.ruletree_toggle(&path));
    }
    r
}

pub fn panel(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let v = &s.ruletree;
    let counts = v.counts.as_ref();
    let note = |words: String| text(words).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink();

    let all = nodes(&v.tree, &HashSet::new());
    let any_parent = all.iter().any(|n| n.parent);
    let mut head = row().w_full().gap(d.gap()).center_y()
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
            .child(text("Tree").font(style(&d, type_::TITLE)).color(t.text))
            .child(note("Your folder plan: each folder, what gets filed into it and how many files it holds now.".into())));
    if any_parent {
        let open = v.closed.is_empty();
        head = head.child(button(&d, "lt-all", if open { "Collapse all" } else { "Expand all" }.into(), false, move |s: &mut State| {
            s.ruletree.closed = if open { nodes(&s.ruletree.tree, &HashSet::new()).into_iter().filter(|n| n.parent).map(|n| n.path).collect() } else { HashSet::new() };
        }));
    }
    head = head.child(button(&d, "lt-rules", "Change rules".into(), false, |s: &mut State| s.go_pane(Pane::Files)));

    let mut body = col().w_full().shrink().min_w(0.0).gap(1.0);
    if let Some(why) = &v.problem {
        body = body.child(text(format!("Your folder plan can't be read, so nothing is shown. {why}")).font(style(&d, type_::BODY)).color(d.danger()).wrap_anywhere().shrink());
    } else if v.tree.folders.is_empty() && v.tree.inbox.is_empty() {
        body = body.child(note("No folders in your plan yet. Add a rule on the Rules screen and it shows up here.".into()));
    } else {
        body = body.child(col().w_full().px(d.item_px()).pb(d.gap() * 0.5).child(heading(&d, "Not filed yet")));
        if v.tree.inbox.is_empty() {
            body = body.child(col().w_full().px(d.item_px()).child(note("No inbox folder, so nothing is filed automatically.".into())));
        }
        for (i, p) in v.tree.inbox.iter().enumerate() {
            let (number, about) = match counts.map(|c| c.inboxes.get(p)) {
                None => ("counting…".to_string(), "Inbox: new files land here.".to_string()),
                Some(None) => ("not made yet".into(), "Inbox: new files land here.".into()),
                Some(Some(None)) => ("can't be read".into(), "Inbox: new files land here.".into()),
                Some(Some(Some(l))) => (
                    if l.files == 0 { "no files".into() } else { count(l.files, "file", "files") },
                    format!("Inbox: {}{}", if l.files == 0 { "nothing is waiting to be filed." } else { "loose files here are waiting to be filed." },
                        match l.folders { 0 => String::new(), 1 => " 1 folder here stays whole.".into(), n => format!(" {} here stay whole.", count(n, "folder", "folders")) }),
                ),
            };
            body = body.child(line(&d, &format!("lt-inbox-{i}"), p, 0, None, p, about, number, there(counts, p)));
        }
        body = body.child(col().w_full().px(d.item_px()).pt(d.pad()).pb(d.gap() * 0.5).child(heading(&d, "Your folders")));
        if all.is_empty() {
            body = body.child(col().w_full().px(d.item_px()).child(note("No folders yet. Add a rule on the Rules screen.".into())));
        }
        for n in nodes(&v.tree, &v.closed) {
            let name = n.path.rsplit('/').next().unwrap_or(&n.path);
            body = body.child(line(&d, &format!("lt-{}", n.path), &n.path, n.depth, n.parent.then(|| v.closed.contains(&n.path)), name,
                rule(&v.tree, &n.path), files_said(counts, &n.path), there(counts, &n.path)));
        }
    }

    col().grow(1.0).shrink().min_w(0.0).padding(d.pad()).gap(d.pad()).panel(&d)
        .child(crate::design::page(&d, crate::design::READING, col().w_full().h_full().gap(d.pad()).shrink().min_h(0.0)
            .child(head)
            .child(col().w_full().scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).grow(1.0).child(body))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::path::PathBuf;

    fn folder(path: &str, kind: &[&str]) -> Folder {
        Folder { path: path.into(), kind: kind.iter().map(|k| k.to_string()).collect(), ..Default::default() }
    }

    fn scratch(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("hestia-ruletree-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn put(home: &Path, rel: &str) {
        let p = home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "x").unwrap();
    }

    #[test]
    fn folders_nest_in_order_and_a_closed_one_hides_everything_below() {
        let tree = Tree { inbox: vec![], folders: vec![folder("Documents/Taxes/Old", &[]), folder("Documents Archive", &[]), folder("Documents", &["document"]), folder("Pictures/Screens", &[])] };
        let all = nodes(&tree, &HashSet::new());
        assert_eq!(all.iter().map(|n| (n.path.as_str(), n.depth, n.parent)).collect::<Vec<_>>(), [
            ("Documents", 0, true), ("Documents/Taxes", 1, true), ("Documents/Taxes/Old", 2, false),
            ("Documents Archive", 0, false), ("Pictures", 0, true), ("Pictures/Screens", 1, false),
        ]);
        let shut: HashSet<String> = ["Documents".to_string()].into();
        assert_eq!(nodes(&tree, &shut).iter().map(|n| n.path.as_str()).collect::<Vec<_>>(), ["Documents", "Documents Archive", "Pictures", "Pictures/Screens"]);
    }

    #[test]
    fn rules_are_said_in_plain_words() {
        let mut tree = Tree { inbox: vec![], folders: vec![folder("Documents/Bills", &["document/pdf", "document/finance"])] };
        tree.folders[0].name = Some("(?i)invoice|receipt".into());
        tree.folders[0].tag = vec!["home".into()];
        tree.folders[0].by_year = true;
        assert_eq!(rule(&tree, "Documents/Bills"), "Takes: PDF, Finance document  ·  only labeled “home”  ·  only names with “invoice” or “receipt”  ·  a folder for each year");
        assert_eq!(rule(&tree, "Documents"), "No rule of its own. It holds the folders below.");
        tree.folders.push(folder("Keep", &[]));
        assert_eq!(rule(&tree, "Keep"), "No rule: nothing is filed here automatically.");
    }

    #[test]
    fn a_rule_an_earlier_folder_swallows_says_nothing_reaches_it() {
        let mut tree = Tree { inbox: vec![], folders: vec![folder("Documents", &["document"]), folder("Documents/Finance", &["document/finance"]), folder("Mixed", &["document/pdf", "image"])] };
        assert!(rule(&tree, "Documents/Finance").ends_with("but nothing reaches it: Documents comes first in the plan and takes these"));
        assert!(!rule(&tree, "Documents").contains("nothing reaches"));
        assert!(!rule(&tree, "Mixed").contains("nothing reaches"), "it still gets the images");
        tree.folders.swap(0, 1);
        assert!(!rule(&tree, "Documents/Finance").contains("nothing reaches") && !rule(&tree, "Documents").contains("nothing reaches"));
        tree.folders[0].tag = vec!["home".into()];
        tree.folders.swap(0, 1);
        assert!(!rule(&tree, "Documents/Finance").is_empty() && rule(&tree, "Documents/Finance").contains("nothing reaches"), "a narrower rule after a wider one");
    }

    #[test]
    fn name_patterns_become_words_only_when_they_are_words() {
        assert_eq!(name_words("invoice"), "names with “invoice”");
        assert_eq!(name_words("^IMG_"), "names starting with “IMG_”");
        assert_eq!(name_words(r"\.iso$|\.img$"), "names ending in “.iso” or “.img”");
        assert_eq!(name_words("(?i)(a|b|c)"), "names with “a”, “b” or “c”");
        for raw in [r"\d{4}", "^(a|b)$", "scan.*final", "(a)|(b)", ""] {
            assert!(name_words(raw).starts_with("names matching the pattern"), "{raw}");
        }
    }

    #[test]
    fn counts_include_subfolders_leave_out_hidden_files_and_tell_missing_from_empty() {
        let home = scratch("count");
        for f in ["Documents/a.txt", "Documents/Taxes/b.pdf", "Documents/Taxes/2025/c.pdf", "Documents/.hidden", "Documents/.cache/d", "Downloads/one", "Downloads/two", "Downloads/.part", "Downloads/app/inner", "Elsewhere/linked"] {
            put(&home, f);
        }
        std::fs::create_dir_all(home.join("Music")).unwrap();
        // a link inside a folder is not followed; a folder of the tree that is itself a link is counted
        std::os::unix::fs::symlink(home.join("Elsewhere"), home.join("Documents/loop")).unwrap();
        std::os::unix::fs::symlink(home.join("Elsewhere"), home.join("Documents/Linked")).unwrap();
        let tree = Tree { inbox: vec!["Downloads".into(), "Scans".into()], folders: vec![
            folder("Documents", &[]), folder("Documents/Taxes", &[]), folder("Documents/Linked", &[]), folder("Music", &[]), folder("Videos/Trips", &[]),
        ] };
        let c = tally(&home, &tree);
        assert_eq!(c.folders.get("Documents"), Some(&Some(3)));
        assert_eq!(c.folders.get("Documents/Taxes"), Some(&Some(2)));
        assert_eq!(c.folders.get("Documents/Linked"), Some(&Some(1)));
        assert_eq!(c.folders.get("Music"), Some(&Some(0)));
        assert!(!c.folders.contains_key("Videos") && !c.folders.contains_key("Videos/Trips"));
        assert_eq!(c.inboxes.get("Downloads"), Some(&Some(Loose { files: 2, folders: 1 })));
        assert!(!c.inboxes.contains_key("Scans"));
        assert_eq!(files_said(Some(&c), "Music"), "no files");
        assert_eq!(files_said(Some(&c), "Videos"), "not made yet");
        assert_eq!(files_said(None, "Music"), "counting…");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn counting_happens_off_the_screen_thread_and_arrives_later() {
        let dir = scratch("thread");
        let mut s = State::with(vec![], None);
        s.tree_path = dir.join("tree.toml");
        std::fs::write(&s.tree_path, "inbox = []\n[[folder]]\npath = \"hestia-ruletree-no-such-folder\"\n").unwrap();
        s.go_pane(Pane::Tree);
        assert!(s.ruletree.counts.is_none(), "opening the screen does not wait for the count");
        let mut got = false;
        for _ in 0..500 {
            if s.ruletree_drain() { got = true; break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(got && s.ruletree.counts.is_some());
        std::fs::write(&s.tree_path, "not toml [").unwrap();
        s.go_pane(Pane::Tree);
        assert!(s.ruletree.problem.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_press_collapses_and_open_leads_to_the_folder() {
        let mut s = State::with(vec![], None);
        s.fixture = true;
        s.tree = Tree { inbox: vec!["Downloads".into()], folders: vec![folder("Documents", &["document"]), folder("Documents/Taxes", &["document/finance"])] };
        s.go_pane(Pane::Tree);
        s.ruletree.counts = Some(Counts {
            folders: [("Documents".to_string(), Some(3)), ("Documents/Taxes".to_string(), Some(1))].into(),
            inboxes: [("Downloads".to_string(), Some(Loose { files: 2, folders: 0 }))].into(),
        });
        let mut rt = Runtime::new(s, |s: &State, _: &mut rune::Cx<State>| panel(s), (1100.0, 700.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        let press = |rt: &mut Runtime<State>, key: &str, t: f64| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(t);
        };
        assert!(rt.find("lt-Documents/Taxes").is_some());
        press(&mut rt, "lt-Documents-n", 0.1);
        assert!(rt.find("lt-Documents/Taxes").is_none(), "collapsed");
        press(&mut rt, "lt-all", 1.0);
        assert!(rt.find("lt-Documents/Taxes").is_some(), "expanded again");
        press(&mut rt, "lt-Documents/Taxes-open", 2.0);
        assert_eq!(rt.state.pane, Pane::Folders);
        assert_eq!(rt.state.tree_sel, Some(home().join("Documents/Taxes")));
        assert!(rt.state.tree_open.contains(&home().join("Documents")));
    }
}
