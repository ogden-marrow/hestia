//! Hestia, drawn with Rune. `hestia` opens the window;
//! `hestia --snap out.png --scene dark-pink --size 1280x760` renders headless.

mod account;
mod apps;
mod appview;
mod nav;
mod treeview;
mod models_ui;
mod picker;
mod views_ui;
mod survey_ui;
mod uninstall;
mod types_ui;
mod update;
mod backup;
mod clipboard;
mod engine;
mod design;
mod domains_ui;
mod files;
mod fixture;
mod feedview;
mod folders;
mod history;
mod icons;
mod kinds;
mod jobs;
mod launcher;
mod machine;
mod prefs;
mod questions;
mod repo;
mod ruletree;
mod schedule;
mod settings;
mod sidebar;
mod today;
mod timeview;
mod setup;
mod welcome;

use design::{Design, Surface};
use settings::{Scheme, Settings};
use lifestream::bundle::{self, Bundle, Cached};
use repo::{Change, Commit, DiffLine};
use lifestream::semantic;
use lifestream::query::Query;
use lifestream::{load_all, stream_dir, Record};
use rune::tok::{self, type_, TextStyle};
use rune::{AppSpec, Color, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, oklch, row, text, text_input};
use lifestream::system::{self, Status};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Pane {
    Today,
    Apps,
    Folders,
    Tree,
    Questions,
    System,
    Survey,
    Ask,
    History,
    Files,
    Time,
    Machine,
    Settings,
    Welcome,
}

/// What the background thread hands to the screen.
struct Fresh {
    status: Option<(Status, (bool, Color))>, // gathered every other tick
    repo: String,
}

struct State {
    design: Design,
    recs: Vec<Record>,
    total: usize, // live files in the stream
    auth: Option<account::Auth>, // the sign-in flow (#110); None until the person reaches it
    auth_inbox: Arc<Mutex<Vec<account::Event>>>, // lines from the engine, drained in poll
    account_user: Option<String>, // who is signed in, as the engine last said
    flow_return: Option<Pane>, // where the sign-in flow goes back to when opened from Settings
    auth_pid: Arc<Mutex<Option<u32>>>, // the running engine command, so it can be cancelled
    dom_sel: usize,
    dom_edit: lifestream::domains::Domain,
    d_name: TextEdit,
    d_desc: TextEdit,
    d_kinds: TextEdit,
    d_folder: TextEdit,
    d_new: TextEdit,
    domains: Vec<lifestream::domains::Domain>,
    stream: Option<PathBuf>, // None in tests: nothing is written
    ask: TextEdit,
    library: Vec<apps::Item>,
    /// a synthetic, self-consistent world for snapshots and tests: nothing is read from this machine
    fixture: bool,
    update: Arc<Mutex<update::Status>>,
    pulls: models_ui::Pulls,
    tform: types_ui::Shared,
    un: uninstall::Shared,
    sv: survey_ui::Shared,
    pick_inbox: Arc<Mutex<Option<std::path::PathBuf>>>,
    sv_all: std::collections::HashSet<String>,
    un_pick: bool,
    ts_ext: TextEdit,
    ts_name: TextEdit,
    ts_what: TextEdit,
    ts_kind: TextEdit,
    model_ed: TextEdit,
    embed_ed: TextEdit,
    feed: Vec<feedview::Row>,
    feed_filter: usize,
    feed_view: usize,
    views: Vec<lifestream::substreams::Saved>,
    view_open: Option<String>,
    view_on: bool,
    view_rows: Vec<feedview::Row>,
    view_q: TextEdit,
    view_name: TextEdit,
    view_msg: String,
    feed_limit: usize,
    feed_err: Option<String>,
    feed_sel: Option<String>,
    feed_shown: usize,
    tree_rows: Vec<treeview::Row>,
    tree_open: std::collections::HashSet<PathBuf>,
    tree_sel: Option<PathBuf>,
    tree_moving: Option<PathBuf>,
    tree_rename: TextEdit,
    tree_new: TextEdit,
    tree_kind: TextEdit,
    tree_undoable: bool,
    tree_hover: Option<PathBuf>,
    tree_inline: Option<PathBuf>,
    tree_multi: Option<Vec<PathBuf>>,
    tree_moving_many: Option<Vec<PathBuf>>,
    app_q: TextEdit,
    /// "Add a game…": open, the name and the program to add to Steam
    add_open: bool,
    add_name: TextEdit,
    add_exe: TextEdit,
    app_show: usize,
    app_sort: usize,
    teach: TextEdit,
    kinds_open: bool,
    ask_hits: Vec<usize>, // record indexes: word matches and meaning matches together
    asel: usize,
    msg: String,
    jobs: jobs::Jobs,
    pane: Pane,
    status: Status,
    fresh: Arc<Mutex<Option<Fresh>>>, // written by the background thread, taken by poll
    repo_dir: PathBuf,
    repo_status: String,
    repo_stamp: String,
    backup: backup::Verdict,
    restore_check: Option<(String, bool)>,
    left_out: Vec<backup::Left>,
    /// places that matter on this computer and are not in the backup yet (`lifestream coverage`)
    uncovered: Vec<lifestream::coverage::Item>,
    /// how full the private backup repository is against its budget
    repo_size: Option<lifestream::reposize::RepoSize>,
    backup_stamp: String,
    watch_seen: Option<String>,
    commits: Vec<Commit>,
    csel: usize,
    changes: Vec<Change>,
    fsel: usize,
    diff: Vec<DiffLine>,
    kinds: HashMap<String, String>,
    days: Vec<timeview::Day>,
    cum: Vec<usize>,
    dsel: usize,
    compare: bool,
    overnight: (usize, usize, usize),
    asked: String,
    apps: Vec<launcher::App>,
    icons: rune::ImageCache, // app icons for the launcher
    clips: Vec<clipboard::Entry>,
    launches: HashMap<String, u32>,
    copy_text: Option<String>, // set by a click, written to the clipboard by poll
    wstep: usize, // welcome tour step
    headless: bool, // the `hestia --serve` engine behind the Shell launcher: no window; screen hits start the app
    bundles: Vec<Bundle>,
    suggestions: HashMap<String, Cached>,
    qsel: usize,
    settings: Settings,
    desktop: (bool, Color),
    stab: usize,
    ext_kinds: HashMap<String, (String, usize)>,
    skipped: Vec<String>,
    tree: lifestream::tree::Tree,
    tree_path: PathBuf,
    ruletree: ruletree::View,
    tsel: usize,
    tplan: Option<lifestream::tree::Plan>,
    confirm_move: bool,
    last_filed: usize, // files moved by the latest 'File them now', so Undo is offered right after
    undo_lines: Vec<String>, // what could not be put back, one calm line each
    undo_inbox: Arc<Mutex<Vec<String>>>,
    f_path: TextEdit,
    f_kind: TextEdit,
    f_tag: TextEdit,
    f_name: TextEdit,
    f_year: bool,
    f_new: TextEdit,
    r_kind: TextEdit,
    f_inbox: TextEdit,
    f_root: TextEdit,
    f_cap: TextEdit,
    mach: Vec<machine::Cat>,
    mcat: usize,
    mit: usize,
}

impl Default for State {
    fn default() -> Self {
        let stream = stream_dir(None).ok();
        let recs = stream.as_deref().and_then(|d| load_all(d).ok()).unwrap_or_default();
        let mut s = State::with(recs, stream);
        s.settings = Settings::load();
        s.model_ed = TextEdit::new(&s.settings.model);
        s.embed_ed = TextEdit::new(&s.settings.embed_model);
        s.desktop = desktop();
        s.restyle();
        if !s.settings.welcomed { s.pane = Pane::Welcome; }
        let args = rune::extra_args();
        if let Some(key) = args.iter().find_map(|a| a.strip_prefix("--pane="))
            && let Some(p) = launcher::pane_of(key) {
                s.pane = p;
            }
        if args.iter().any(|a| a == "--questions") {
            s.pane = Pane::Questions;
        }
        s
    }
}

/// Where your home repository lives: the `home` setting (the one place; the watcher and restore script read the same
/// line), else `~/Home` (the app is launched from the app grid, so cwd means nothing).
fn home_repo() -> PathBuf {
    if !cfg!(test) {
        let chosen = Settings::load().home;
        if !chosen.is_empty() {
            return files::home().join(chosen);
        }
    }
    let guess = files::home().join("Home");
    if guess.join("manifest/rules.toml").exists() { guess } else { std::env::current_dir().unwrap_or(guess) }
}

/// The desktop's light/dark setting and accent color (GNOME settings, read-only).
fn desktop() -> (bool, Color) {
    let read = |key: &str| -> String {
        if cfg!(test) {
            return String::new();
        }
        std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string()).unwrap_or_default()
    };
    let dark = read("color-scheme") != "prefer-light" && read("color-scheme") != "default";
    let accent = match read("accent-color").as_str() {
        "blue" => oklch(0.68, 0.16, 255.0),
        "teal" => oklch(0.72, 0.11, 190.0),
        "green" => oklch(0.72, 0.16, 150.0),
        "yellow" => oklch(0.82, 0.15, 95.0),
        "orange" => oklch(0.74, 0.16, 55.0),
        "red" => oklch(0.66, 0.2, 25.0),
        "purple" => oklch(0.66, 0.17, 305.0),
        "slate" => oklch(0.66, 0.03, 250.0),
        _ => oklch(0.7, 0.19, 5.0), // pink, and the fallback
    };
    (dark, accent)
}

pub fn greeting() -> &'static str {
    use chrono::Timelike;
    match chrono::Local::now().hour() {
        0..=4 => "Good night",
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

fn open_folder(src: &str) {
    let home = std::env::var("HOME").unwrap_or_default();
    let p = match src.strip_prefix("~/") {
        Some(rest) => PathBuf::from(&home).join(rest),
        None => PathBuf::from(src),
    };
    let dir = if p.is_dir() { p } else { p.parent().map(|d| d.to_path_buf()).unwrap_or(p) };
    if dir.exists() {
        let _ = std::process::Command::new("xdg-open").arg(&dir)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
    }
}

impl State {
    fn with(recs: Vec<Record>, stream: Option<PathBuf>) -> State {
        let stream_path = stream.clone().unwrap_or_default();
        let dir = stream.as_deref().and_then(|d| d.parent()).map(|p| p.to_path_buf()).unwrap_or_default();
        let suggestions = bundle::load_cache(&dir);
        let mut s = State {
            design: Design::default(), recs, total: 0, auth: None, auth_inbox: Default::default(), auth_pid: Default::default(), flow_return: None, account_user: None, dom_sel: 0, dom_edit: Default::default(), d_name: TextEdit::new(""), d_desc: TextEdit::new(""), d_kinds: TextEdit::new(""), d_folder: TextEdit::new(""), d_new: TextEdit::new(""), domains: lifestream::domains::load(Some(&home_repo().join("domains"))).unwrap_or_else(|_| lifestream::domains::defaults()), stream,
            ask: TextEdit::new(""), library: vec![], fixture: false, update: update::new_status(), pulls: Default::default(), tform: types_ui::new_form(), un: Default::default(), sv: Default::default(), pick_inbox: Default::default(), sv_all: Default::default(), un_pick: false, ts_ext: TextEdit::new(""), ts_name: TextEdit::new(""), ts_what: TextEdit::new(""), ts_kind: TextEdit::new(""), model_ed: TextEdit::new(""), embed_ed: TextEdit::new(""), feed: vec![], feed_filter: 0, feed_view: 0, views: vec![], view_open: None, view_on: false, view_rows: vec![], view_q: TextEdit::new(""), view_name: TextEdit::new(""), view_msg: String::new(), feed_limit: 150, feed_err: None, feed_sel: None, feed_shown: 20, tree_rows: vec![], tree_open: Default::default(), tree_sel: None, tree_moving: None, tree_rename: TextEdit::new(""), tree_new: TextEdit::new(""), tree_kind: TextEdit::new(""), tree_undoable: false, tree_hover: None, tree_inline: None, tree_multi: None, tree_moving_many: None, app_q: TextEdit::new(""), add_open: false, add_name: TextEdit::new(""), add_exe: TextEdit::new(""), app_show: 0, app_sort: 0, teach: TextEdit::new(""), kinds_open: false, ask_hits: vec![], asel: 0, msg: String::new(), jobs: jobs::Jobs::default(),
            pane: Pane::Today, status: Status::default(), fresh: Arc::new(Mutex::new(None)), asked: String::new(), apps: launcher::load_apps(), icons: rune::ImageCache::new(Arc::new(|| {})), clips: clipboard::load(), launches: launcher::load_launches(), copy_text: None, wstep: 0, headless: false, repo_dir: home_repo(), repo_status: String::new(), repo_stamp: String::new(), backup: backup::Verdict::Unknown, restore_check: None, left_out: vec![], uncovered: vec![], repo_size: None, backup_stamp: String::new(), watch_seen: None, commits: vec![], csel: 0, changes: vec![], fsel: 0, diff: vec![], kinds: HashMap::new(), days: vec![], cum: vec![], dsel: 0, compare: false, overnight: (0, 0, 0), bundles: vec![], suggestions, qsel: 0, settings: Settings::default(), desktop: (true, oklch(0.7, 0.19, 5.0)), stab: 0, ext_kinds: HashMap::new(), skipped: vec![],
            tree: lifestream::tree::Tree::default(), tree_path: PathBuf::new(), ruletree: Default::default(), tsel: 0, tplan: None, confirm_move: false, last_filed: 0, undo_lines: vec![], undo_inbox: Default::default(),
            f_path: TextEdit::new(""), f_kind: TextEdit::new(""), f_tag: TextEdit::new(""), f_name: TextEdit::new(""), f_year: false, f_new: TextEdit::new(""), r_kind: TextEdit::new(""), f_inbox: TextEdit::new(""), f_root: TextEdit::new(""), f_cap: TextEdit::new(""), mach: vec![], mcat: 0, mit: 0,
        };
        let _ = stream_path;
        s.tree_path = home_repo().join("tree.toml");
        s.tree = lifestream::tree::Tree::load(&s.tree_path).unwrap_or_default();
        s.select_folder(0);
        s.refresh_derived();
        s.commits = repo::log(&s.repo_dir, 1); // just the newest, for the Today tile; History loads the rest
        s.reload_backup();
        s.reload_feed();
        s.library = apps::load(&launcher::dirs(), std::path::Path::new(&std::env::var("HOME").unwrap_or_default()));
        s
    }
    /// Everything computed from the records. Run when the records change, not on every keystroke.
    fn refresh_derived(&mut self) {
        self.kinds = files::kinds(&self.recs);
        let mut by_ext: HashMap<String, HashMap<String, usize>> = HashMap::new();
        for r in self.recs.iter().filter(|r| r.status == "filed" && !r.kind.starts_with("unknown/") && !r.tags.iter().any(|t| t == "derived")) {
            if let Some((_, e)) = r.sources.first().and_then(|p| p.rsplit('/').next()).and_then(|n| n.rsplit_once('.')) {
                *by_ext.entry(format!(".{}", e.to_lowercase())).or_default().entry(r.kind.clone()).or_default() += 1;
            }
        }
        self.ext_kinds = by_ext.into_iter()
            .filter_map(|(e, k)| k.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).filter(|x| x.1 >= 3).map(|best| (e, best)))
            .collect();
        let live = |r: &Record| r.status != "gone";
        self.total = self.recs.iter().filter(|r| live(r)).count();
        self.bundles = bundle::bundles(&self.recs);
        self.order_bundles();
        self.overnight = today::overnight(&self.recs);
        self.days = timeview::days(&self.recs);
        self.cum = timeview::cumulative(&self.days);
    }
    /// Skipped folders go to the back of the queue.
    fn order_bundles(&mut self) {
        let skipped = self.skipped.clone();
        self.bundles.sort_by_key(|b| skipped.contains(&b.root));
        self.qsel = self.qsel.min(self.bundles.len().saturating_sub(1));
    }
    fn restyle(&mut self) {
        self.design = Design::build(&self.settings, self.desktop);
    }
    fn change_settings(&mut self, f: impl FnOnce(&mut Settings)) {
        f(&mut self.settings);
        self.settings.save();
        self.restyle();
        self.reload_tree(); // "show hidden files" and the like take effect at once
    }
    /// A setting that changes the system's schedule: save it, then apply it.
    fn change_schedule(&mut self, f: impl FnOnce(&mut Settings)) {
        self.change_settings(f);
        self.msg = schedule::apply(&self.settings);
    }
    /// Answer the selected folder (and, if enabled, its similar neighbours): every file in them
    /// gets this kind, as a human decision.
    fn answer(&mut self, kind: &str, tags: &[String]) {
        let Some(b) = self.bundles.get(self.qsel) else { return };
        let Some(stream) = self.stream.clone() else { self.msg = "no stream to write to".into(); return };
        let mut ids = b.ids.clone();
        let mut folders = 1;
        if self.settings.siblings {
            for j in questions::siblings(&self.bundles, self.qsel) {
                ids.extend(self.bundles[j].ids.iter().cloned());
                folders += 1;
            }
        }
        let home = files::home();
        let excluded = lifestream::tree::excluded(&self.repo_dir).unwrap_or_default();
        let into = lifestream::FileInto { home: &home, tree: &self.tree, excluded: &excluded };
        match lifestream::teach_and_file(&stream, &ids, kind, tags, &into) {
            Ok(a) => {
                self.recs = a.recs;
                self.refresh_derived();
                self.reload_feed();
                self.teach.clear();
                let n = format!("{} files in {} folder{} → {}", ids.len(), folders, if folders == 1 { "" } else { "s" }, kind.to_lowercase());
                self.msg = match (a.moved, a.failed.len()) {
                    (0, 0) => n,
                    (m, 0) => format!("{n}; filed {m}. Undo is in What happened"),
                    (m, f) => format!("{n}; filed {m}, {f} stayed where they were"),
                };
            }
            Err(e) => self.msg = format!("not saved: {e}"),
        }
    }
    /// Ask: files whose names, kinds or tags match your words, and files closest in meaning, together.
    /// Files that match both come first.
    fn do_ask(&mut self) {
        let q = self.ask.text.trim().to_string();
        self.asel = 0;
        if q.is_empty() {
            self.ask_hits.clear();
            self.msg.clear();
            return;
        }
        let words = Query { text: Some(q.clone()), ..Default::default() };
        let mut lexical: Vec<usize> = (0..self.recs.len()).filter(|&i| self.recs[i].status != "gone" && words.matches(&self.recs[i])).collect();
        lexical.sort_by(|&a, &b| self.recs[b].mtime.cmp(&self.recs[a].mtime));
        let dir = self.stream.as_deref().and_then(|d| d.parent()).map(|p| p.to_path_buf()).unwrap_or_default();
        let index: HashMap<&str, usize> = self.recs.iter().enumerate().map(|(i, r)| (r.id.as_str(), i)).collect();
        let (semantic, note): (Vec<usize>, String) = match lifestream::semantic::search(&self.recs, &dir, lifestream::semantic::DEFAULT_HOST, lifestream::semantic::DEFAULT_MODEL, &q) {
            Ok(h) => (h.into_iter().take(60).filter_map(|(_, id)| index.get(id.as_str()).copied()).collect(), format!("words and meaning together for “{q}”")),
            Err(_) => (vec![], format!("word matches for “{q}” (the local model is off, so meaning search is unavailable)")),
        };
        let both: Vec<usize> = semantic.iter().copied().filter(|i| lexical.contains(i)).collect();
        let mut hits = both.clone();
        hits.extend(lexical.iter().copied().filter(|i| !both.contains(i)).take(100));
        let extra: Vec<usize> = semantic.iter().copied().filter(|i| !hits.contains(i)).collect();
        hits.extend(extra);
        hits.truncate(200);
        self.ask_hits = hits;
        self.msg = note;
    }
    /// Move through time: +1 = an earlier day, -1 = a later one.
    fn step_time(&mut self, back: i32) {
        let last = self.days.len().saturating_sub(1) as i32;
        self.dsel = (self.dsel as i32 + back).clamp(0, last) as usize;
    }
    /// Open the application at this position in the library, saying so (or why not) in the status strip.
    fn open_item(&mut self, i: usize) {
        let Some(it) = self.library.get(i).cloned() else { return };
        self.msg = match apps::open(&it, &mut self.launches) {
            Ok(()) => format!("Opening {}…", it.name),
            Err(why) => why,
        };
    }
    fn reload_backup(&mut self) {
        self.backup_stamp = repo::stamp(&self.repo_dir);
        (self.backup, self.restore_check) = backup::current(&self.repo_dir);
        self.left_out = backup::left_out();
        if !self.fixture { self.uncovered = backup::uncovered(); self.repo_size = backup::repo_size(&self.repo_dir); }
    }
    fn reload_repo(&mut self) {
        self.repo_status = repo::status_line(&self.repo_dir);
        self.repo_stamp = repo::stamp(&self.repo_dir);
        let mut commits = repo::log(&self.repo_dir, 150);
        if repo::dirty(&self.repo_dir) {
            commits.insert(0, Commit { hash: repo::WORKTREE.into(), short: "now".into(), subject: "Uncommitted changes".into(), when: String::new(), author: String::new() });
        }
        self.commits = commits;
        self.select_commit(self.csel.min(self.commits.len().saturating_sub(1)));
    }
    fn select_commit(&mut self, i: usize) {
        self.csel = i;
        self.fsel = 0;
        self.changes = self.commits.get(i).map(|c| repo::changes(&self.repo_dir, &c.hash)).unwrap_or_default();
        self.load_diff();
    }
    fn load_diff(&mut self) {
        self.diff = match (self.commits.get(self.csel), self.changes.get(self.fsel)) {
            (Some(c), Some(ch)) => repo::diff(&self.repo_dir, &c.hash, &ch.path, 800),
            _ => vec![],
        };
    }
    /// Open the Files screen: the plan for tonight, and the folder you were last in.
    /// The engine made or cloned the home repository and wrote the home setting: start using it.
    fn adopted(&mut self) {
        self.settings.home = Settings::load().home;
        self.repo_dir = home_repo();
        self.tree_path = self.repo_dir.join("tree.toml");
        self.tree = lifestream::tree::Tree::load(&self.tree_path).unwrap_or_default();
        self.reload_domains();
        self.msg = "your home repository is ready".into();
    }
    /// Add a program to Steam as a non-Steam game (`lifestream steam add-shortcut`); Steam is never closed for it.
    fn add_game(&mut self) {
        let (name, exe) = (self.add_name.text.trim().to_string(), self.add_exe.text.trim().to_string());
        if name.is_empty() || exe.is_empty() {
            self.msg = "Couldn't add the game: give it a name and choose its program".into();
            return;
        }
        self.msg = format!("adding {name} to Steam…");
        self.jobs.start("steam-add", Some(|s: &mut State| { s.add_open = false; s.add_name.clear(); s.add_exe.clear(); }), move || {
            let o = std::process::Command::new(engine::bin()).args(["steam", "add-shortcut", "--name", &name, "--exe", &exe]).stdin(std::process::Stdio::null()).output()
                .map_err(|e| format!("Couldn't add the game: {e}"))?;
            apps::parse_added(&String::from_utf8_lossy(&o.stdout))
        });
    }
    fn turn_on_search(&mut self) {
        self.msg = "turning on Hestia Search…".into();
        self.jobs.start("search-on", None, || Ok(setup::enable_extension()));
    }
    fn start_scan(&mut self) {
        self.msg = "scanning your folders: this can take a few minutes".into();
        self.jobs.start("scan", Some(|s: &mut State| { if let Some(p) = &s.stream { s.recs = lifestream::load_all(p).unwrap_or_default(); s.refresh_derived(); s.total = s.recs.len(); } }),
            || jobs::run(std::process::Command::new("systemctl").args(["--user", "start", "lifestream-nightly.service"]), "the scan").map(|_| "the scan finished".to_string()));
    }
    fn open_files(&mut self) {
        self.refresh_plan();
    }
}

fn style(d: &Design, base: TextStyle) -> TextStyle {
    d.font(base)
}


fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.web_focus(); // every pressable control is a Tab stop and Return presses it
    let d = s.design;
    let t = d.theme();
    let acc = d.accent_color();
    let pad = d.pad();

    // ---- header: the morning briefing
    let title = match nav::place_of(s.pane) {
        nav::Place::Stream => "Stream", nav::Place::Library => "Library", nav::Place::Computer => "Computer",
        nav::Place::Settings => if s.pane == Pane::Welcome { "Welcome" } else { "Settings" },
    };
    let (status_text, dot) = match &s.backup {
        backup::Verdict::Safe { when } => (format!("Backed up {when}"), Some(d.ok())),
        backup::Verdict::NeedsYou { .. } => ("Backup needs you".to_string(), Some(d.danger())),
        _ => (String::new(), None),
    };
    let header = row().w_full().h(d.size(28.0)).px(pad).center_y().fill(t.card)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.card_border)
        .child(row().w(d.size(200.0)).gap(d.gap()).center_y()
            .child(rune::icon(&icons::FLAME, d.size(16.0)).color(acc))
            .child(text("Hestia").font(style(&d, type_::LABEL)).color(t.text_secondary)))
        .child(text(title).font(style(&d, type_::TITLE)).color(t.text).grow(1.0))
        .child(row().key("need-you").gap(d.gap()).center_y().on_press(|s: &mut State| s.go_pane(Pane::Machine))
            .child(match dot { Some(c) => el().size(8.0, 8.0).radius(4.0).fill(c), None => el().size(0.0, 0.0) })
            .child(text(status_text).font(style(&d, type_::LABEL)).color(if matches!(s.backup, backup::Verdict::NeedsYou { .. }) { d.danger() } else { t.text_secondary })));

    // The status strip is only for what is happening or what just happened (press to dismiss); at rest there is none.
    // A failure looks like one (danger colour, a mark, wraps to be read whole) and stays until you dismiss it.
    let bad = !s.jobs.any() && is_error(&s.msg);
    let footer = (s.jobs.any() || !s.msg.is_empty()).then(|| row().w_full().min_h(d.size(24.0)).px(pad).py(if bad { d.gap() } else { 0.0 }).gap(d.gap()).center_y().fill(t.card)
        .border_sides([1.0, 0.0, 0.0, 0.0], if bad { d.danger() } else { t.card_border })
        .child(text(format!("{}{}", if s.jobs.any() { "●  " } else if bad { "⚠  " } else { "" }, s.msg)).key("status").font(style(&d, type_::LABEL)).color(if bad { d.danger() } else { acc }).grow(1.0).shrink().min_w(0.0)
            .wrap_anywhere().on_press(|s: &mut State| if !s.jobs.any() { s.msg.clear() }))
        .children(bad.then(|| text("Dismiss".to_string()).key("status-dismiss").font(style(&d, type_::LABEL)).color(t.text_secondary).on_press(|s: &mut State| s.msg.clear()))));

    let views = sidebar::panel(s);

    if s.pane == Pane::Welcome {
        return welcome::screen(s);
    }
    let panes: Vec<El> = match s.pane {
        Pane::Questions => questions::panels(s),
        Pane::System => vec![system_panel(s)],
        Pane::Survey => vec![survey_ui::panel(s)],
        Pane::Today => vec![today::panel(s)],
        Pane::Settings => prefs::panels(s),
        Pane::Machine => machine::panels(s),
        Pane::Apps => vec![appview::panel(s)],
        Pane::Folders => vec![treeview::panel(s)],
        Pane::Tree => vec![ruletree::panel(s)],
        Pane::Ask => vec![launcher::panel(s)],
        Pane::History => history::panels(s),
        Pane::Files => folders::panels(s),
        Pane::Time => vec![timeview::panel(s)],
        Pane::Welcome => vec![],
    };
    let mut screens = row().w_full().grow(1.0).gap(0.0).min_h(0.0);
    for p in panes {
        screens = screens.child(p);
    }
    let mut shown = col().grow(1.0).shrink().min_w(0.0).gap(0.0);
    if let Some(tabs) = nav::tab_bar(s, &d) {
        shown = shown.child(tabs);
    }
    let body = row().w_full().grow(1.0).gap(0.0).min_h(0.0).child(views).child(shown.child(screens));
    col().w_full().h_full().padding(0.0).gap(0.0).backdrop(&d)
        .child(header)
        .child(body)
        .children(footer)
}

/// Everything that is running: timers and services, models, GPU, pipeline progress.
fn system_panel(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let acc = d.accent_color();
    let st = &s.status;
    let bad = d.danger();
    let card = |title: &str| col().w_full().padding(d.pad()).gap(d.gap()).tile(&d)
        .child(text(title.to_string()).font(style(&d, type_::SECTION)).color(t.text_secondary));
    let cell = |txt: String, w: f32, c: rune::Color| text(txt).font(style(&d, type_::LABEL)).color(c).w(d.size(w));

    let scan_now = row().w_full().gap(d.gap()).center_y().tile(&d).padding(d.pad())
        .child(col().grow(1.0).gap(2.0)
            .child(text("Overnight scan").font(style(&d, type_::BODY)).color(t.text))
            .child(text("Reads your folders and updates the stream. The schedule is in Settings.").font(style(&d, type_::LABEL)).color(t.text_secondary)))
        .child(questions::action(&d, "scan-now", "Scan now", "Scanning…", true, s.jobs.running("scan"), |s: &mut State| s.start_scan()));
    let mut timers = card("Background jobs");
    if st.units.is_empty() {
        timers = timers.child(text("No background jobs found. Turn them on in Settings, General.").font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    } else {
        timers = timers.child(
            row().gap(d.pad()).child(cell("".into(), 14.0, t.text_secondary)).child(cell("Name".into(), 230.0, t.text_secondary))
                .child(cell("State".into(), 130.0, t.text_secondary)).child(cell("Next run".into(), 150.0, t.text_secondary)).child(cell("Last run".into(), 150.0, t.text_secondary)),
        );
    }
    for u in &st.units {
        let ok = (u.active.starts_with("active") || u.active == "idle") && (u.result.is_empty() || u.result == "success");
        timers = timers.child(
            row().h(d.row_h()).gap(d.pad()).center_y()
                .child(el().size(8.0, 8.0).radius(4.0).fill(if ok { acc } else { bad }))
                .child(text(u.what.clone()).font(style(&d, type_::BODY)).color(t.text).w(d.size(230.0)))
                .child(cell(u.active.clone(), 130.0, if ok { t.text_secondary } else { bad }))
                .child(cell(u.next.clone(), 150.0, t.text_secondary))
                .child(cell(u.last.clone(), 150.0, t.text_secondary)),
        );
    }

    let role = |m: &str| -> &'static str {
        if m.starts_with(bundle::MODELS[0].split(':').next().unwrap_or("")) && m.contains("instruct") { "folder suggestions (A)" }
        else if m.starts_with("qwen3.5") { "folder suggestions (B)" }
        else if m.starts_with(semantic::DEFAULT_MODEL) { "search by meaning" }
        else { "installed" }
    };
    let mut models = card("Models");
    // what the engine says about Hestia's own runtime, in its own plain sentences
    if let Some(w) = &st.waiting_for_gpu {
        models = models.child(text(format!("Waiting for the graphics card… {w}")).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    }
    if let Some(m) = &st.models_missing {
        models = models.child(text(m.clone()).font(style(&d, type_::LABEL)).color(d.danger()).wrap_anywhere().shrink());
    } else if st.models_on_demand && st.loaded.is_empty() {
        models = models.child(text("Models start when needed.".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary));
    }
    models = models.child(models_ui::section(s, &d));
    for (name, gb) in &st.installed {
        let live = st.loaded.iter().find(|l| &l.name == name);
        models = models.child(
            row().h(d.row_h()).gap(d.pad()).center_y()
                .child(el().size(8.0, 8.0).radius(4.0).fill(if live.is_some() { acc } else { t.control_off }))
                .child(text(name.clone()).font(style(&d, type_::BODY)).color(t.text).w(d.size(280.0)))
                .child(cell(role(name).to_string(), 170.0, t.text_secondary))
                .child(cell(format!("{gb:.1} GB"), 70.0, t.text_secondary))
                .child(cell(match live { Some(l) => format!("in GPU memory {} MB · until {}", l.vram_mb, l.expires), None => "not loaded".into() }, 260.0, if live.is_some() { acc } else { t.text_secondary })),
        );
    }

    let mut hw = card("Graphics");
    if let Some(g) = &st.gpu {
        {
            let frac = g.used_mb as f32 / g.total_mb.max(1) as f32;
            hw = hw
                .child(text(format!("memory {} / {} MB · busy {}% · {}°C", g.used_mb, g.total_mb, g.util, g.temp)).font(style(&d, type_::BODY)).color(t.text))
                .child(el().key("gpu-track").w_full().h(8.0).radius(4.0).fill(t.control_off)
                    .child(el().key("gpu-bar").w(560.0 * frac).h(8.0).radius(4.0).fill(if frac > 0.9 { bad } else { acc })));
        }
    }

    // the same numbers Today shows, from the same records: one truth on every screen
    let newest = s.recs.iter().filter_map(|r| chrono::DateTime::parse_from_rfc3339(&r.first_seen).ok()).max();
    let updated = newest.map(|t| backup::ago(chrono::Utc::now().timestamp() - t.timestamp())).unwrap_or_else(|| "Never".into());
    let waiting = s.bundles.len();
    let pipe = card("Progress")
        .child(kv(&d, "Newest file in your stream", &updated))
        .child(kv(&d, "Folders waiting for an answer", &if waiting == 0 { "None".to_string() } else { waiting.to_string() }))
        .child(kv(&d, "Folders Hestia has suggestions for", &if st.folders == 0 { "None yet".to_string() } else { format!("{} of {}", st.suggested, st.folders) }));

    let inner = col().w_full().gap(d.pad()).child(scan_now).child(timers).child(models).child(if st.gpu.is_some() { row().w_full().gap(d.pad()).child(pipe.grow(1.0)).child(hw.grow(1.0)) } else { row().w_full().child(pipe.grow(1.0)) });
    col().grow(1.0).shrink().min_w(0.0).padding(d.pad()).gap(d.pad()).panel(&d)
        .child(design::page(&d, design::READING, col().w_full().h_full().scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).child(inner)))
}

/// Ctrl+, opens Settings and Ctrl+F opens Search, from anywhere; arrow keys move through time on the time view.
/// Whether a status message reports a failure: those are red and stay until dismissed.
pub(crate) fn is_error(msg: &str) -> bool {
    let m = msg.to_lowercase();
    ["couldn't", "could not", "can't", "cannot", "not saved", "failed", "does not exist", "no stream", "isn't", "is not", "didn't", "nothing was put back", "refused", "unable"]
        .iter().any(|w| m.contains(w))
}

fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Esc backs out of a confirmation before anything else
    if matches!(ev.key, Key::Escape) && (s.un_pick || s.un.lock().unwrap().as_ref().is_some_and(|u| u.busy.is_none())) {
        s.un_close(); // leaving the uninstall review is always safe
        return true;
    }
    if matches!(ev.key, Key::Escape) && s.confirm_move {
        s.confirm_move = false;
        return true;
    }
    if ev.is_command(',') {
        s.go_pane(Pane::Settings);
        return true;
    }
    if ev.is_command('f') {
        s.go_pane_focused(Pane::Ask, tx); // the search box gets the focus, so typing and Enter work at once
        return true;
    }
    if s.pane == Pane::Questions && !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt {
        // keys typed into the "own kind" field stay the field's; these are what is left
        if let Key::Text(t) = &ev.key {
            match t.as_str() {
                "1" | "2" | "3" => {
                    if let Some(kind) = questions::kind_for_key(s, t.parse().unwrap_or(0)) { s.answer(&kind, &[]); }
                    return true;
                }
                "s" | "S" => { s.skip_question(); return true; }
                _ => {}
            }
        }
    }
    if s.pane != Pane::Time {
        return false;
    }
    match ev.key {
        Key::Up | Key::Left => s.step_time(1),
        Key::Down | Key::Right => s.step_time(-1),
        _ => return false,
    }
    true
}

fn setup(s: &mut State, wake: rune::Waker) {
    // Windowed runs only (headless snapshots gather once, at startup).
    if std::env::args().any(|a| matches!(a.as_str(), "--snap" | "--trace" | "--tree" | "--frames" | "--script" | "--list-scenes")) { return; }
    s.icons = rune::ImageCache::new(wake.clone());
    s.jobs.set_waker(wake.clone());
    let (slot, stream, repo_dir) = (s.fresh.clone(), s.stream.clone().unwrap_or_default(), s.repo_dir.clone());
    std::thread::spawn(move || {
        let mut tick = 0u64;
        loop {
            let status = tick.is_multiple_of(2).then(|| (system::gather(&load_all(&stream).unwrap_or_default(), &stream), desktop()));
            *slot.lock().unwrap() = Some(Fresh { status, repo: repo::stamp(&repo_dir) });
            wake();
            tick += 1;
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

fn poll(s: &mut State, _t: f64, tx: &mut Tx) -> bool {
    if let Some(text) = s.copy_text.take() {
        tx.copy_rich(rune::ClipboardContent::new(text));
    }
    let heard = engine::drain(&s.auth_inbox);
    let mut any = !heard.is_empty();
    for e in heard {
        account::apply(s, e);
    }
    let finished = s.jobs.take_finished();
    any |= !finished.is_empty();
    for j in finished {
        match j.result {
            Ok(m) => { s.msg = m; if let Some(f) = j.then { f(s); } }
            Err(e) => s.msg = e,
        }
    }
    any |= s.ruletree_drain();
    let Some(f) = s.fresh.lock().unwrap().take() else { return any };
    if s.pane == Pane::Ask {
        s.clips = clipboard::load();
    }
    let mut changed = false;
    if let Some((st, (dark, accent))) = f.status {
        s.status = st;
        let before = (s.desktop.0, s.desktop.1.r.to_bits());
        s.desktop = (dark, accent);
        if before != (dark, accent.r.to_bits()) {
            s.restyle();
            changed = true;
        }
        changed |= s.pane == Pane::System;
    }
    let watch = backup::stamp();
    if f.repo != s.backup_stamp || watch != s.watch_seen {
        s.watch_seen = watch;
        s.reload_backup();
        s.reload_feed();
        if s.pane == Pane::Tree {
            s.ruletree_load(); // tree.toml lives in that repository
        }
        changed = true;
    }
    if f.repo != s.repo_stamp && s.pane == Pane::History {
        s.reload_repo();
        changed = true;
    }
    changed || any
}

fn field(d: &Design, key: &str, edit: &TextEdit, hint: &str, get: fn(&mut State) -> &mut TextEdit) -> El {
    let t = d.theme();
    text_input(edit, style(d, type_::BODY)).key(key).single_line().w_full().h(d.row_h()).px(d.item_px()).py((d.row_h() - d.size(13.0) * 1.25) / 2.0).radius(d.r(tok::radius::SM))
        .fill(t.control_track).border(1.0, d.hairline()).focus_within_ring(1.0, -1.0, d.accent_color()).color(t.text).placeholder(hint, t.text_secondary)
        .on_edit(get)
}

fn kv(d: &Design, k: &str, v: &str) -> El {
    let t = d.theme();
    col().gap(2.0)
        .child(text(k.to_string()).font(style(d, type_::SECTION)).color(t.text_secondary))
        .child(text(v.to_string()).font(style(d, type_::BODY)).color(t.text).wrap_anywhere().shrink())
}

/// A headless scene: a look and a pane, with whatever data that pane shows.
/// `HESTIA_LOOK=dark,orange,1.25,airy` styles a snapshot without touching saved settings, so one
/// scene name covers the whole look matrix (`ui/scripts/snap-matrix.sh`).
/// Directories under `root`, `depth` levels down (scenes only).
fn walkdir_dirs(root: &std::path::Path, depth: usize) -> Vec<PathBuf> {
    let mut out = vec![];
    if depth == 0 { return out }
    for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() && !e.file_name().to_string_lossy().starts_with('.') {
            out.extend(walkdir_dirs(&p, depth - 1));
            out.push(p);
        }
    }
    out
}

fn apply_look(settings: &mut Settings, look: &str) {
    use settings::Accent as A;
    for w in look.split(',').map(str::trim) {
        match w {
            "auto" => settings.scheme = Scheme::Auto,
            "light" => settings.scheme = Scheme::Light,
            "dark" => settings.scheme = Scheme::Dark,
            "compact" => settings.density = design::Density::Compact,
            "cozy" => settings.density = design::Density::Cozy,
            "airy" => settings.density = design::Density::Airy,
            "blue" => settings.accent = A::Blue,
            "teal" => settings.accent = A::Teal,
            "green" => settings.accent = A::Green,
            "orange" => settings.accent = A::Orange,
            "purple" => settings.accent = A::Purple,
            "pink" => settings.accent = A::Pink,
            "graphite" => settings.accent = A::Graphite,
            n => if let Ok(t) = n.parse::<f32>() { settings.text = t.clamp(0.8, 1.4) },
        }
    }
}

/// Snapshots draw one frame, so let the first screenful of icons finish decoding first.
fn wait_icons(s: &State) {
    for it in s.library.iter().take(120) {
        if let Some(p) = &it.icon {
            let _ = s.icons.app_icon(p, 32.0).wait();
            let _ = s.icons.app_icon(p, 128.0).wait();
        }
    }
}

fn scene(s: &mut State, pane: Pane) {
    // HESTIA_FIXTURE=1: generic data, folders waiting. HESTIA_FIXTURE=calm: nothing waiting.
    let fixture = std::env::var("HESTIA_FIXTURE").ok();
    if let Some(f) = &fixture {
        fixture::apply(s, f != "calm");
        s.backup_stamp = repo::stamp(&s.repo_dir);
        s.backup = match std::env::var("HESTIA_BACKUP").as_deref() {
            Ok("failed") => backup::Verdict::NeedsYou { why: "The last backup failed: git commit: no identity.".into(), fix: backup::Fix::BackUpNow },
            Ok("needs") => backup::Verdict::NeedsYou { why: "Your backup is only on this computer. Sign in to keep a private copy on GitHub.".into(), fix: backup::Fix::SignIn },
            _ => backup::Verdict::Safe { when: "12 minutes ago".into() },
        };
    }
    if let Ok(look) = std::env::var("HESTIA_LOOK") {
        apply_look(&mut s.settings, &look);
    }
    // HESTIA_AUTH=waiting shows one state of the sign-in flow (see account::ALL).
    if let Some(a) = std::env::var("HESTIA_AUTH").ok().and_then(|n| account::canned(&n)) {
        s.auth = Some(a);
        s.wstep = 2;
        s.restyle();
        s.pane = Pane::Welcome;
        return;
    }
    s.restyle();
    s.pane = pane;
    if fixture.is_some() {
        return; // the panes that read this machine stay empty rather than show someone's files
    }
    match pane {
        Pane::System | Pane::Settings => s.status = system::gather(&s.recs, s.stream.as_deref().unwrap_or(std::path::Path::new(""))),
        Pane::History => s.reload_repo(),
        Pane::Files => s.open_files(),
        Pane::Tree => { s.ruletree_load(); s.ruletree.counts = Some(ruletree::tally(&files::home(), &s.ruletree.tree)); } // one frame: count now
        Pane::Machine => s.reload_machine(),
        Pane::Survey => s.survey_load(),
        Pane::Ask => { s.ask.text = "fi".into(); for a in s.apps.iter().take(40) { let _ = s.icons.app_icon(&a.path, 30.0).wait(); } }
        _ => {}
    }
}

fn main() {
    if std::env::args().any(|a| a == "--serve") {
        launcher::serve();
        return;
    }
    // The window's identity: GNOME matches it to hestia.desktop for the taskbar name and icon.
    rune::set_app_id("app.hestia.Hestia");
    let spec = AppSpec::<State> {
        scenes: &[
            ("today", |s| scene(s, Pane::Today)),
            ("folders", |s| { let h = files::home(); s.tree_open.insert(h.join("Documents")); s.tree_open.insert(h.join("Documents/Taxes")); s.reload_tree(); s.tree_select(h.join("Documents/notes.txt")); scene(s, Pane::Folders) }),
            ("folders-dir", |s| { let h = files::home(); s.tree_open.insert(h.join("Documents")); s.tree_open.insert(h.join("Documents/Taxes")); s.reload_tree(); s.tree_select(h.join("Documents/Taxes")); s.tree_undoable = true; s.msg = "Moved ~/Documents/receipts to ~/Documents/Taxes.".into(); scene(s, Pane::Folders) }),
            // every folder open: the worst case for a long tree (measure with a HOME holding thousands of files)
            ("folders-all-open", |s| { let h = files::home(); for d in walkdir_dirs(&h, 3) { s.tree_open.insert(d); } s.reload_tree(); scene(s, Pane::Folders) }),
            ("folders-file", |s| { let h = files::home(); s.refresh_plan(); s.reload_tree(); s.tree_select(h.join("Downloads")); scene(s, Pane::Folders) }),
            ("folders-select", |s| { let h = files::home(); s.tree_open.insert(h.join("Documents")); s.tree_open.insert(h.join("Documents/Taxes")); s.reload_tree(); s.tree_multi = Some(vec![h.join("Documents/notes.txt"), h.join("Documents/lease-renewal.pdf")]); scene(s, Pane::Folders) }),
            ("tree", |s| { scene(s, Pane::Tree); if std::env::var("HESTIA_FIXTURE").is_ok() { s.ruletree_load(); s.ruletree.counts = Some(fixture::tree_counts()); } }),
            ("apps", |s| { if std::env::var("HESTIA_FIXTURE").is_ok() { s.library = fixture::apps(); } wait_icons(s); scene(s, Pane::Apps) }),
            ("apps-uninstall", |s| { if std::env::var("HESTIA_FIXTURE").is_ok() { s.library = fixture::apps(); *s.un.lock().unwrap() = Some(uninstall::Un { id: "gimp.desktop".into(), full: true, plan: uninstall::parse_plan(r#"{"name":"Image Editor","source":"apt","removable":true,"refusal":null,"action":"apt_purge","packages":[{"name":"gimp","version":"3.0.2-1"},{"name":"gimp-data","version":"3.0.2-1"}],"data":[{"path":"~/.config/GIMP","kind":"config","bytes":1048576,"size_complete":true,"fate":"trash","why":"the app's own folder","saves":false},{"path":"~/.cache/gimp","kind":"cache","bytes":73400320,"size_complete":true,"fate":"delete","why":"the app's own folder","saves":false},{"path":"~/Pictures/Gimp","kind":"data","bytes":5242880,"size_complete":true,"fate":"keep","why":"one of your own folders","saves":false}],"needs_admin":true,"reinstall":"sudo apt install gimp","warnings":["Close it first. Things you made with it (notes, projects) may be in these folders: they go to the Trash, where you can get them back"],"digest":"d"}"#), ..Default::default() }); } wait_icons(s); scene(s, Pane::Apps) }),
            ("survey", |s| { if std::env::var("HESTIA_FIXTURE").is_ok() { *s.sv.lock().unwrap() = survey_ui::parse_cache(r#"{"at":"2026-12-29T10:00:00Z","areas":[{"path":"Projects","class":"uncovered","bytes":9000000000,"why":"Not on any list, and too big to add as settings","suggest":false},{"path":".config/htop","class":"uncovered","bytes":1204,"why":"Settings that are not backed up yet, small enough to add","suggest":true},{"path":".local/share/Steam","class":"bulk","bytes":712000000000,"why":"Games: large data that is not backed up; only its size is looked at","suggest":false},{"path":".ssh","class":"private","bytes":null,"why":"Private: it can hold keys, sign-ins or passwords, so Hestia never opens or backs it up","suggest":false},{"path":".bashrc","class":"backed_up","bytes":3100,"why":"On the backup list","suggest":false}],"summary":{"partial":false,"installed":{"packages":2100,"snaps":14,"flatpaks":3}}}"#).unwrap(); } scene(s, Pane::Survey) }),
            ("apps-games", |s| { if std::env::var("HESTIA_FIXTURE").is_ok() { s.library = fixture::apps(); } s.app_show = 1; wait_icons(s); scene(s, Pane::Apps) }),
            ("questions", |s| scene(s, Pane::Questions)),
            ("time", |s| scene(s, Pane::Time)),
            ("files", |s| scene(s, Pane::Files)),
            ("history", |s| scene(s, Pane::History)),
            ("system", |s| scene(s, Pane::System)),
            ("ask", |s| scene(s, Pane::Ask)),
            ("ask-empty", |s| { scene(s, Pane::Ask); s.ask.text.clear(); }),
            ("machine", |s| { scene(s, Pane::Machine); s.reload_machine() }),
            ("machine-left-out", |s| { scene(s, Pane::Machine); s.reload_machine(); s.mcat = s.mach.len() }),
            ("welcome", |s| scene(s, Pane::Welcome)),
            ("welcome-key", |s| { s.wstep = 3; scene(s, Pane::Welcome) }),
            ("settings", |s| scene(s, Pane::Settings)),
            ("settings-scanning", |s| { s.stab = 2; scene(s, Pane::Settings) }),
            ("settings-files", |s| { s.stab = 5; if std::env::var("HESTIA_FIXTURE").is_ok() { s.ts_ext = TextEdit::new(".flac"); s.ts_name = TextEdit::new("FLAC audio"); s.ts_what = TextEdit::new("Lossless music files"); s.tform.lock().unwrap().result = types_ui::parse(r#"{"event":"suggestion","sends":{"ext":".flac","name":"FLAC audio","what":"Lossless music files","kind":"none"},"url":"https://github.com/ogden-marrow/hestia/issues/new","listed":null}"#); } scene(s, Pane::Settings) }),
            ("settings-general", |s| { s.stab = 1; scene(s, Pane::Settings) }),
            ("settings-account", |s| { s.stab = 7; s.account_user = std::env::var("HESTIA_ACCOUNT_USER").ok(); scene(s, Pane::Settings) }),
            ("settings-about", |s| { s.stab = 9; if std::env::var("HESTIA_FIXTURE").is_ok() { let now = chrono::Utc::now(); let mut u = s.update.lock().unwrap(); u.auto = Some(update::Auto { enabled: true, last_check: Some(now - chrono::Duration::hours(5)), last_result: Some("deferred".into()), last_updated: Some(now - chrono::Duration::days(2)), reason: Some("Waiting until your computer is plugged in.".into()) }); u.relogin = true; } scene(s, Pane::Settings) }),
            ("settings-domains", |s| { s.stab = 6; s.select_domain(0); scene(s, Pane::Settings) }),
            ("time-compare", |s| { s.dsel = 40; s.compare = true; scene(s, Pane::Time) }),
        ],
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some((960.0, 620.0)),
        ..AppSpec::new("Hestia", (1280.0, 760.0), State::default, view)
    };
    rune::run(spec);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lifestream::By;
    use rune::{Env, Runtime};

    fn rec(id: &str, src: &str) -> Record {
        Record {
            id: id.into(), first_seen: "n".into(), mtime: "2025-05-01T00:00:00Z".into(), kind: "unknown/dat".into(), size: 10,
            sources: vec![src.into()], tags: vec![], summary: None,
            by: By { tier: "rule".into(), name: "none".into(), confidence: 0.0 }, status: "pending".into(), store: None, future_at: None, was: vec![],
        }
    }

    #[test]
    fn answering_a_folder_files_every_file_in_it_and_empties_the_queue() {
        let d = std::env::temp_dir().join(format!("ls-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let stream = d.join("stream");
        let recs = vec![rec("a", "~/Downloads/App/x/1.dat"), rec("b", "~/Downloads/App/x/2.dat"), rec("c", "~/Other/y/3.dat")];
        lifestream::write_all(&stream, &recs).unwrap();
        let mut s = State::with(recs, Some(stream.clone()));
        assert_eq!(s.bundles.len(), 2);
        s.pane = Pane::Questions;
        s.answer("software/app-bundle", &[]); // the biggest folder is selected first
        assert_eq!(s.bundles.len(), 1, "the answered folder leaves the queue");
        let back = load_all(&stream).unwrap();
        let human_filed = back.iter().filter(|r| r.by.tier == "human" && r.kind == "software/app-bundle").count();
        assert_eq!(human_filed, 2, "both files in the folder are filed");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// One spelling (American) in everything a person reads.
    #[test]
    fn copy_uses_american_spelling() {
        let banned = ["colour", "behaviour", "organis", "authoris", "favourite", "centre", "customis"];
        for e in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_none_or(|x| x != "rs") { continue }
            let src = std::fs::read_to_string(&p).unwrap();
            for (n, line) in src.lines().enumerate() {
                if line.contains("banned =") || line.trim_start().starts_with("//") || line.contains("fn ") { continue }
                let l = line.to_lowercase();
                assert!(!banned.iter().any(|w| l.contains(w)), "{}:{}: {line}", p.display(), n + 1);
            }
        }
    }

    fn agreeing(s: &mut State, root: &str, kind: &str) {
        use lifestream::bundle::{Cached, Suggestion};
        let g = |m: &str| Suggestion { model: m.into(), kind: kind.into(), what: String::new() };
        s.suggestions.insert(root.to_string(), Cached { fingerprint: "f".into(), kinds: String::new(), contents: String::new(), suggestions: vec![g("a"), g("b")] });
    }

    #[test]
    fn number_keys_answer_and_s_skips_and_confirm_all_files_what_both_models_agree_on() {
        use rune::{KeyEvent, Mods};
        let d = std::env::temp_dir().join(format!("ls-ui-q-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let stream = d.join("stream");
        let recs = vec![rec("a", "~/Downloads/A/x/1.dat"), rec("b", "~/Other/B/y/2.dat"), rec("c", "~/More/C/z/3.dat")];
        lifestream::write_all(&stream, &recs).unwrap();
        let mut s = State::with(recs, Some(stream.clone()));
        s.settings.siblings = false;
        for r in ["~/Downloads/A/x", "~/Other/B/y", "~/More/C/z"] { agreeing(&mut s, r, "software/app-bundle"); }
        let mut rt = Runtime::new(s, view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.on_key = Some(on_key);
        rt.state.pane = Pane::Questions;
        rt.frame(0.0);
        assert!(rt.find("confirm-agreed").is_some(), "three folders agree: one button confirms them all");
        let key = |rt: &mut Runtime<State>, k: &str| { rt.key(KeyEvent { key: Key::Text(k.into()), mods: Mods::default() }); rt.frame(0.1); };
        key(&mut rt, "s");
        assert_eq!(rt.state.skipped.len(), 1, "S skips the question");
        assert_eq!(rt.state.bundles.len(), 3, "a skipped folder stays in the queue, at the back");
        key(&mut rt, "1");
        assert_eq!(rt.state.bundles.len(), 2, "1 files the folder as the best guess");
        rt.state.confirm_agreed();
        assert!(rt.state.bundles.iter().all(|b| rt.state.skipped.contains(&b.root)) || rt.state.bundles.is_empty(), "everything left was skipped");
        let filed = load_all(&stream).unwrap().iter().filter(|r| r.by.tier == "human").count();
        assert!(filed >= 2, "{filed}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_first_question_is_answered_on_today() {
        let recs = vec![rec("a", "~/Downloads/A/x/1.dat")];
        let mut st = State::with(recs, None);
        st.fixture = true;
        st.total = 5;
        let mut rt = Runtime::new(st, view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        assert!(rt.find("today-q").is_some(), "the first question sits on Today");
        assert!(rt.find("today-answer").is_some(), "with the way to the rest");
    }

    #[test]
    fn uncovered_places_show_with_add_only_when_safe() {
        let mut st = State::with(vec![], None);
        st.fixture = true;
        fixture::apply(&mut st, false);
        st.pane = Pane::Machine;
        st.mcat = st.mach.len();
        let mut rt = Runtime::new(st, view, (1280.0, 900.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        assert!(rt.find("cov-add-0").is_some(), "a safe place has its Add");
        assert!(rt.find("cov-add-1").is_none(), "one with something refused inside does not");
    }

    /// Keyboard and screen reader: buttons are Tab stops, Return presses them, and they have names.
    #[test]
    fn buttons_are_reachable_by_keyboard_and_named() {
        use rune::{KeyEvent, Mods};
        let recs = vec![rec("a", "~/Downloads/App/x/1.dat")];
        let mut rt = Runtime::new(State::with(recs, None), view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.state.pane = Pane::Questions;
        rt.frame(0.0);
        let skip = rt.elements().into_iter().find(|e| e.key.as_deref().is_some_and(|k| k.starts_with("skip-"))).expect("Skip is there");
        assert!(skip.focusable, "Skip is a Tab stop");
        assert!(skip.label.as_deref().is_some_and(|l| l.starts_with("Skip")), "and has a name: {:?}", skip.label);
        let mut hit = false;
        for _ in 0..40 {
            rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
            rt.frame(0.1);
            if rt.elements().iter().any(|e| e.focused && e.key.as_deref().is_some_and(|k| k.starts_with("skip-"))) { hit = true; break; }
        }
        assert!(hit, "Tab reaches Skip");
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(0.1);
        assert_eq!(rt.state.skipped.len(), 1, "Return pressed it");
    }

    #[test]
    fn arrow_keys_move_between_rows_of_a_list() {
        use rune::{KeyEvent, Mods};
        let mut s = State::with(vec![], None);
        s.fixture = true;
        s.pane = Pane::Machine;
        s.mach = fixture::machine();
        let mut rt = Runtime::new(s, view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        let (x, y) = rt.find("mcat-0").expect("the first place");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        let focused = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        assert_eq!(focused(&rt).as_deref(), Some("mcat-0"), "pressing a row focuses it");
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(0.1);
        assert_eq!(focused(&rt).as_deref(), Some("mcat-1"), "Down moves to the next place");
    }

    #[test]
    fn arrow_keys_walk_the_stream_documents_and_the_apps_grid() {
        use rune::{KeyEvent, Mods};
        let focused = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        let mut s = State::with(vec![], None);
        s.fixture = true;
        s.feed = fixture::feed();
        let ids: Vec<String> = s.feed.iter().filter(|r| r.is_document()).map(|r| format!("doc-{}", r.id)).collect();
        let mut rt = Runtime::new(s, view, (1280.0, 900.0), Env { system_dark: true, scale: 1.0 });
        rt.state.pane = Pane::Today;
        rt.frame(0.0);
        let (x, y) = rt.find(&ids[0]).expect("first document row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(focused(&rt).as_deref(), Some(ids[0].as_str()));
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        rt.frame(0.1);
        assert_eq!(focused(&rt).as_deref(), Some(ids[1].as_str()), "Down goes to the next document");
        rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
        rt.frame(0.1);
        assert_eq!(focused(&rt).as_deref(), Some(ids[0].as_str()), "Up comes back");
        // the applications grid
        let mut s = State::with(vec![], None);
        s.fixture = true;
        s.library = fixture::apps();
        let mut rt = Runtime::new(s, view, (1280.0, 900.0), Env { system_dark: true, scale: 1.0 });
        rt.state.pane = Pane::Apps;
        rt.frame(0.0);
        let cards: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("app-") && !k.starts_with("app-s")).collect();
        assert!(cards.len() > 2);
        let (x, y) = rt.find(&cards[0]).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(0.1);
        assert_eq!(focused(&rt).as_deref(), Some(cards[1].as_str()), "Right moves to the next app");
    }

    #[test]
    fn settings_has_a_models_tab_apart_from_about() {
        assert!(prefs::TABS.contains(&"Models") && prefs::TABS.last() == Some(&"About"));
    }

    #[test]
    fn the_questions_row_opens_the_queue() {
        let recs = vec![rec("a", "~/Downloads/App/x/1.dat")];
        let mut rt = Runtime::new(State::with(recs, None), view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        let (x, y) = rt.find("tab-Questions").expect("Questions is a tab of the Stream");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(rt.state.pane, Pane::Questions);
        assert!(rt.find("bundle-0").is_some(), "the folder shows as the current question");
    }
}


#[cfg(test)]
mod look_tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn choosing_an_accent_in_settings_restyles_the_whole_app() {
        let mut rt = Runtime::new(State::with(vec![], None), view, (1280.0, 760.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        let before = rt.state.design.accent.r.to_bits();
        let click = |rt: &mut Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.1);
        };
        click(&mut rt, "nav-settings");
        assert_eq!(rt.state.pane, Pane::Settings);
        click(&mut rt, "accent-orange");
        assert_ne!(rt.state.design.accent.r.to_bits(), before, "choosing an accent restyles the app");
    }
}

/// Developer vocabulary the owner must never read on a primary screen (#90). Checks the exact
/// strings this sweep replaced, so they cannot creep back; Advanced/Details may still use them.
#[cfg(test)]
mod calm_words {
    #[test]
    fn replaced_strings_do_not_return() {
        let banned = [
            "\"git\".into()", "main…origin/main", "Remove from tree", "(regex)", "\"Top Hit\"", "Config and dotfiles",
            "Packages (apt)", "\"Flatpaks\"", "\"Snaps\"", "differences from the capture", "need you\"", "inboxes · ", "Keep the capture current",
        ];
        for (file, src) in [
            ("main.rs", include_str!("main.rs")), ("history.rs", include_str!("history.rs")), ("machine.rs", include_str!("machine.rs")),
            ("folders.rs", include_str!("folders.rs")), ("sidebar.rs", include_str!("sidebar.rs")), ("prefs.rs", include_str!("prefs.rs")),
            ("launcher.rs", include_str!("launcher.rs")), ("questions.rs", include_str!("questions.rs")),
        ] {
            let code = src.split("mod calm_words").next().unwrap_or(src);
            for b in banned {
                assert!(!code.contains(b), "{file} brings back {b:?}");
            }
        }
    }
}

#[cfg(test)]
mod today_tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn it_opens_on_today_and_the_places_lead_somewhere() {
        let mut rt = Runtime::new(State::with(vec![], None), view, (1280.0, 800.0), Env { system_dark: true, scale: 1.0 });
        rt.frame(0.0);
        assert_eq!(rt.state.pane, Pane::Today);
        let (x, y) = rt.find("nav-library").expect("Library is in the sidebar");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(rt.state.pane, Pane::Apps, "Library opens on its first tab");
        let (x, y) = rt.find("tab-Time").expect("Time is a tab of the Library");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(rt.state.pane, Pane::Time);
    }
}

#[cfg(test)]
mod perf {
    use super::*;

    /// Run with: cargo test --release perf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_data_timings() {
        let t = std::time::Instant::now();
        let mut s = State::default();
        eprintln!("State::default            {:>6.1} ms ({} records)", t.elapsed().as_secs_f64() * 1e3, s.recs.len());
        let t = std::time::Instant::now();
        for _ in 0..5 { s.order_bundles(); }
        eprintln!("recompute (x1)            {:>6.1} ms", t.elapsed().as_secs_f64() * 1e3 / 5.0);
        let t = std::time::Instant::now();
        s.reload_repo();
        eprintln!("reload_repo (git)         {:>6.1} ms", t.elapsed().as_secs_f64() * 1e3);
        let t = std::time::Instant::now();
        let _ = system::gather(&s.recs, s.stream.as_deref().unwrap());
        eprintln!("system::gather            {:>6.1} ms", t.elapsed().as_secs_f64() * 1e3);
        let t = std::time::Instant::now();
        let _ = bundle::bundles(&s.recs);
        eprintln!("bundles                   {:>6.1} ms", t.elapsed().as_secs_f64() * 1e3);
        let t = std::time::Instant::now();
        let _ = timeview::days(&s.recs);
        eprintln!("timeview::days            {:>6.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
}

#[cfg(test)]
mod coherence {
    use super::*;
    use rune::{Env, Runtime};

    fn texts(rt: &Runtime<State>) -> Vec<String> {
        rt.elements().into_iter().filter_map(|e| e.text).collect()
    }

    /// One number, one source: the folders waiting for an answer read the same on every screen that shows them,
    /// and the backup never says "safe" on one screen and "needs you" on another.
    #[test]
    fn every_screen_tells_the_same_story() {
        let mut s = State::with(vec![], None);
        fixture::apply(&mut s, true);
        let n = s.bundles.len();
        assert!(n > 0, "the fixture has questions");
        let mut rt = Runtime::new(s, view, (1440.0, 900.0), Env { system_dark: false, scale: 1.0 });
        let mut seen = vec![];
        // move the way a person does, by clicking, so each screen is really drawn
        let click = |rt: &mut Runtime<State>, key: &str, t: f64| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(t);
        };
        rt.frame(0.0);
        seen.push((Pane::Today, texts(&rt)));
        click(&mut rt, "tab-Questions", 0.1);
        seen.push((Pane::Questions, texts(&rt)));
        click(&mut rt, "nav-computer", 0.2);
        click(&mut rt, "tab-Helpers", 0.3);
        seen.push((Pane::System, texts(&rt)));
        click(&mut rt, "tab-Backup", 0.4);
        seen.push((Pane::Machine, texts(&rt)));
        let has = |t: &Vec<String>, want: &str| t.iter().any(|x| x.contains(want));
        for (p, t) in &seen {
            assert!(t.iter().any(|x| x.trim() == n.to_string()), "{p:?}: the Stream badge says {n}");
        }
        assert!(has(&seen[0].1, &format!("{n} folders to look at")), "Today says {n} folders");
        assert!(has(&seen[1].1, &format!("Questions  {n}")), "the Questions tab says {n}");
        assert!(has(&seen[2].1, "Folders waiting for an answer"), "Helpers shows the same count: {:?}", seen[2].1);
        // the backup reads the same everywhere: safe in the header means no "needs you" anywhere
        for (p, t) in &seen {
            assert!(!t.iter().any(|x| x.contains("needs you")), "{p:?} contradicts the header's backed-up chip");
        }
        // nothing on any screen claims the stream was never updated while files are listed
        for (p, t) in &seen {
            assert!(!t.iter().any(|x| x == "Never"), "{p:?} says Never");
        }
    }
}
