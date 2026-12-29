//! The Stream: what happened, newest first, grouped by day, in plain words. Each row says what was done, why,
//! and who did it (Hestia, you, the backup), and offers Undo where the engine can reverse it. Read from the
//! engine's own feed (`lifestream::feed`); nothing is invented here.

use super::{style, State};
use chrono::{DateTime, Local, NaiveDate};
use rune::tok::type_;
use rune::{col, row, text, El};

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub at: DateTime<Local>,
    pub kind: String,
    pub actor: String,
    pub reason: String,
    pub summary: String,
    pub count: usize,
    pub undoable: bool,
    pub batch: Option<String>,
    /// the person's document this line is about (document lines only)
    pub doc: Option<Doc>,
    pub cursor: String,
}

/// The document of a document line: where it is (relative to home), how big, where Hestia filed it, whether it is still there.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub filed: Option<String>,
    pub exists: bool,
}

impl Row {
    pub(crate) fn from_entry(e: &lifestream::feed::Entry) -> Option<Row> {
        let i = &e.item;
        let at = DateTime::parse_from_rfc3339(&i.at).ok()?.with_timezone(&Local);
        let doc = e.document.as_ref().map(|d| Doc { path: d.path.clone(), name: d.name.clone(), size: d.size, filed: d.filed.clone(), exists: d.exists });
        Some(Row { id: i.id.clone(), at, kind: i.kind.into(), actor: i.actor.into(), reason: i.reason.clone(), summary: i.summary.clone(), count: i.count, undoable: i.undoable, batch: i.batch.clone(), doc, cursor: e.cursor.clone() })
    }

    pub fn is_document(&self) -> bool {
        self.kind == "document" || self.kind == "documents"
    }

    pub fn failed(&self) -> bool {
        self.kind == "backup_failed"
    }
}

/// The newest `limit` lines, documents and Hestia's actions together, newest first. When the documents cannot be
/// listed (the engine refuses if the sensitive-path list is unreadable) the actions still show and the reason is returned.
pub fn load(stream: &std::path::Path, limit: usize) -> (Vec<Row>, Option<String>) {
    use lifestream::feed::{page, Opts, Show, View};
    let Ok(home) = lifestream::home() else { return (vec![], None) };
    let history = lifestream::feed::history_path().unwrap_or_default();
    let opts = Opts { since: None, limit };
    let rows = |show| page(&home, stream, &history, &opts, &View { show, ..Default::default() });
    match rows(Show::All) {
        Ok(v) => (v.iter().filter_map(Row::from_entry).collect(), None),
        Err(e) => (rows(Show::Actions).map(|v| v.iter().filter_map(Row::from_entry).collect()).unwrap_or_default(), Some(format!("Your documents can't be listed right now: {e}"))),
    }
}

/// The Stream's switch: everything, only the person's documents, or only what Hestia did.
pub const VIEWS: [&str; 3] = ["All", "Documents", "Activity"];

pub fn in_view(view: usize, r: &Row) -> bool {
    match view {
        1 => r.is_document(),
        2 => !r.is_document(),
        _ => true,
    }
}

fn open_path(p: &std::path::Path) {
    let _ = crate::launcher::run_detached(std::process::Command::new("xdg-open").arg(p));
}

/// Who did it, as a person would say: Hestia (its rules and models), You, or Backup (the watcher).
pub fn who(actor: &str) -> &'static str {
    match actor {
        "hestia_rule" | "model" => "Hestia",
        "you" => "You",
        "watcher" => "Backup",
        _ => "",
    }
}

/// "Today", "Yesterday", or "Mon, Nov 9".
pub fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    let n = (today - day).num_days();
    match n {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => day.format("%a, %b %-d").to_string(),
    }
}

/// The filter chips: everything, files (filed, moved, renamed, new folders, undone), questions asked and answered, backup, and what you did yourself.
pub const FILTERS: [&str; 5] = ["Everything", "Files", "Questions", "Backup", "Yours"];
const PAGE: usize = 20;

pub fn matches(filter: usize, r: &Row) -> bool {
    match filter {
        1 => matches!(r.kind.as_str(), "filed" | "moved" | "renamed" | "folder_created" | "undone"),
        2 => r.kind.starts_with("question_"),
        3 => r.kind.starts_with("backup_"),
        4 => r.actor == "you",
        _ => true,
    }
}

impl State {
    pub(crate) fn reload_feed(&mut self) {
        self.reload_views();
        if self.fixture { return; } // snapshots and tests keep the synthetic lines they were given
        (self.feed, self.feed_err) = match &self.stream {
            Some(p) => load(p, self.feed_limit),
            None => (vec![], None),
        };
    }

    /// Press a document line: the first press selects it, pressing the selected one (or Return on it) opens the file.
    pub(crate) fn feed_press(&mut self, id: &str, path: Option<std::path::PathBuf>) {
        if self.feed_sel.as_deref() == Some(id) {
            if let Some(p) = path.filter(|p| p.exists()) { open_path(&p); }
        } else {
            self.feed_sel = Some(id.to_string());
        }
    }

    /// Undo one event through the engine's journal, then refresh everything that shows files.
    pub(crate) fn undo_event(&mut self, batch: String) {
        let Some(stream) = self.stream.clone() else { return };
        self.msg = "Putting it back…".into();
        self.jobs.start("undo-event", Some(|s: &mut State| {
            if let Some(stream) = s.stream.clone() {
                s.recs = lifestream::load_all(&stream).unwrap_or_default();
            }
            s.refresh_derived();
            s.refresh_plan();
            s.reload_feed();
            s.reload_tree();
        }), move || {
            let home = lifestream::home().map_err(|e| e.to_string())?;
            let r = lifestream::tree::undo_batch(&stream, &home, Some(&batch)).map_err(|e| format!("Couldn't undo it: {e}"))?;
            Ok(if r.restored == 0 && !r.skipped.is_empty() { format!("Nothing was put back: {}", r.skipped[0].1) } else { format!("Put back {}", crate::today::count(r.restored, "item", "items")) })
        });
    }
}

/// A document: its name large, where it came from small, size at the right; gray when it is gone. Opens on a second press.
fn document(s: &State, r: &Row) -> El {
    let d = s.design;
    let t = d.theme();
    let gone = r.doc.as_ref().is_some_and(|x| !x.exists);
    let time = r.at.format("%-I:%M %p").to_string().to_lowercase();
    let path = r.doc.as_ref().filter(|_| r.count == 1).map(|x| super::files::home().join(&x.path));
    let on = s.feed_sel.as_deref() == Some(r.id.as_str());
    let main = if gone { t.text_secondary } else { t.text };
    let mut line = row().key(format!("doc-{}", r.id)).w_full().gap(d.pad()).py(d.gap()).px(d.gap()).center_y().radius(d.r(rune::tok::radius::SM))
        .fill(if on { d.select() } else { rune::Color::TRANSPARENT })
        .label(format!("{}, {}", r.summary, r.reason)).focusable(true)
        .on_press({ let (id, p) = (r.id.clone(), path.clone()); move |s: &mut State| s.feed_press(&id, p.clone()) })
        .child(text(time).font(style(&d, type_::LABEL)).color(t.text_secondary).w(d.size(64.0)))
        .child(rune::icon(if r.count > 1 { &crate::icons::FOLDER } else { &crate::icons::DOC }, d.size(18.0)).color(if gone { t.text_secondary } else { d.accent_color() }))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
            .child(text(r.summary.clone()).font(style(&d, type_::BODY)).color(main).wrap_anywhere().shrink())
            .child(text(if gone { "No longer there".to_string() } else { r.reason.clone() }).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()));
    if let Some(doc) = &r.doc {
        line = line.child(text(lifestream::human(doc.size)).font(style(&d, type_::LABEL)).color(t.text_secondary));
        if on && !gone {
            let (a, b) = (path.clone(), path.clone());
            if let Some(a) = a { line = line.child(crate::questions::button(&d, &format!("doc-open-{}", r.id), "Open".into(), true, move |_: &mut State| open_path(&a))); }
            let folder = b.and_then(|p| p.parent().map(|x| x.to_path_buf())).or_else(|| Some(super::files::home().join(&doc.path)));
            if let Some(f) = folder { line = line.child(crate::questions::button(&d, &format!("doc-show-{}", r.id), "Show in folder".into(), false, move |_: &mut State| open_path(&f))); }
        }
    }
    line.border_sides([0.0, 0.0, 1.0, 0.0], t.card_border)
}

fn one(s: &State, r: &Row) -> El {
    if r.is_document() { return document(s, r); }
    let d = s.design;
    let t = d.theme();
    let bad = r.failed();
    let time = r.at.format("%-I:%M %p").to_string().to_lowercase();
    let chip = crate::questions::chip(&d, who(&r.actor).to_string(), false);
    // between documents Hestia's actions are small lines; on the Activity view they get their full size
    let small = s.feed_view != 2;
    let mut line = row().w_full().gap(d.pad()).py(d.gap()).center_y()
        .child(text(time).font(style(&d, type_::LABEL)).color(t.text_secondary).w(d.size(64.0)))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
            .child(text(r.summary.clone()).font(style(&d, if small { type_::LABEL } else { type_::BODY })).color(if bad { d.danger() } else if small { t.text_secondary } else { t.text }).wrap_anywhere().shrink())
            .children((!small).then(|| text(r.reason.clone()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink())));
    if !who(&r.actor).is_empty() {
        line = line.child(chip);
    }
    if let (true, Some(b)) = (r.undoable, r.batch.clone()) {
        line = line.child(crate::questions::button(&d, &format!("undo-{}", r.id), "Undo".into(), false, move |s: &mut State| s.undo_event(b.clone())));
    } else if bad {
        line = line.child(crate::questions::button(&d, &format!("fix-{}", r.id), "See why".into(), false, |s: &mut State| s.go_pane(super::Pane::Machine)));
    }
    line.border_sides([0.0, 0.0, 1.0, 0.0], t.card_border)
}

/// The feed as a section of the Stream: day headings, then rows. A quiet empty state when nothing has happened.
pub fn section(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let mut c = col().w_full().gap(0.0).role("list").focus_group().child(text("Your Stream".to_string()).font(style(&d, type_::TITLE)).color(t.text).pb(d.gap()));
    if let Some(e) = &s.feed_err {
        c = c.child(text(e.clone()).font(style(&d, type_::LABEL)).color(d.danger()).wrap_anywhere().shrink().pb(d.gap()));
    }
    c = c.child(crate::views_ui::bar(s));
    if s.view_on {
        if s.view_rows.is_empty() {
            return c.child(text("Nothing matches.".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary));
        }
        return days(s, c, s.view_rows.iter().collect());
    }
    if !s.feed.is_empty() {
        let mut bar = col().gap(d.gap()).child(row().child(super::prefs::segmented(&d, "feed-view", &VIEWS, s.feed_view, |s, i| { s.feed_view = i; s.feed_shown = PAGE })));
        if s.feed_view == 2 {
            bar = bar.child(row().child(super::prefs::segmented(&d, "feed-filter", &FILTERS, s.feed_filter, |s, i| { s.feed_filter = i; s.feed_shown = PAGE })));
        }
        c = c.child(bar.pb(d.gap()));
    }
    let shown: Vec<&Row> = s.feed.iter().filter(|r| in_view(s.feed_view, r) && (r.is_document() || s.feed_view != 2 || matches(s.feed_filter, r))).collect();
    if shown.is_empty() && !s.feed.is_empty() {
        return c.child(text("Nothing of that kind yet.".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary));
    }
    if s.feed.is_empty() {
        return c.child(text("Nothing yet. When Hestia files a file, saves your computer, or you move something, it shows up here with a way to undo it.".to_string())
            .font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    }
    days(s, c, shown)
}

/// Rows under their day headings, with the "show more" / "load older" buttons.
fn days(s: &State, mut c: El, shown: Vec<&Row>) -> El {
    let d = s.design;
    let t = d.theme();
    let today = Local::now().date_naive();
    let mut last: Option<NaiveDate> = None;
    let total = shown.len();
    for r in shown.into_iter().take(s.feed_shown.max(PAGE)) {
        let day = r.at.date_naive();
        if last != Some(day) {
            c = c.child(text(day_label(day, today)).font(style(&d, type_::SECTION)).color(t.text_secondary).pt(d.pad()).pb(d.gap() * 0.5));
            last = Some(day);
        }
        c = c.child(one(s, r));
    }
    if total > s.feed_shown.max(PAGE) {
        c = c.child(row().pt(d.pad()).child(crate::questions::button(&d, "feed-more", format!("Show {} more", total - s.feed_shown.max(PAGE)), false, |s: &mut State| s.feed_shown += 40)));
    } else if s.feed.len() >= s.feed_limit {
        // everything loaded is shown: ask the engine for older lines
        c = c.child(row().pt(d.pad()).child(crate::questions::button(&d, "feed-older", "Load older".into(), false, |s: &mut State| { s.feed_limit += 150; s.feed_shown += 150; s.reload_feed(); })));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_read_like_a_person_says_them() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        assert_eq!(day_label(today, today), "Today");
        assert_eq!(day_label(today.pred_opt().unwrap(), today), "Yesterday");
        assert_eq!(day_label(NaiveDate::from_ymd_opt(2026, 11, 9).unwrap(), today), "Mon, Nov 9");
    }

    #[test]
    fn filters_pick_files_backup_and_what_you_did() {
        let row = |kind: &str, actor: &str| Row { id: "x".into(), at: Local::now(), kind: kind.into(), actor: actor.into(), reason: String::new(), summary: String::new(), count: 1, undoable: false, batch: None, doc: None, cursor: String::new() };
        let (filed, saved, moved) = (row("filed", "hestia_rule"), row("backup_saved", "watcher"), row("moved", "you"));
        assert!([&filed, &saved, &moved].iter().all(|r| matches(0, r)));
        assert!(matches(1, &filed) && matches(1, &moved) && !matches(1, &saved));
        assert!(matches(3, &saved) && !matches(3, &filed));
        assert!(matches(4, &moved) && !matches(4, &filed));
    }

    #[test]
    fn questions_have_their_own_filter() {
        let row = |kind: &str, actor: &str| Row { id: "x".into(), at: Local::now(), kind: kind.into(), actor: actor.into(), reason: String::new(), summary: String::new(), count: 1, undoable: false, batch: None, doc: None, cursor: String::new() };
        let q = FILTERS.iter().position(|f| *f == "Questions").unwrap();
        assert!(matches(q, &row("question_asked", "model")) && matches(q, &row("question_answered", "you")));
        assert!(!matches(q, &row("filed", "hestia_rule")));
        assert!(!matches(1, &row("question_asked", "model")), "a question is not a file event");
        assert!(matches(0, &row("question_answered", "you")));
    }

    #[test]
    fn the_switch_separates_documents_from_activity() {
        let row = |kind: &str| Row { id: "x".into(), at: Local::now(), kind: kind.into(), actor: String::new(), reason: String::new(), summary: String::new(), count: 1, undoable: false, batch: None, doc: None, cursor: String::new() };
        let (doc, bulk, act) = (row("document"), row("documents"), row("filed"));
        assert!([&doc, &bulk, &act].iter().all(|r| in_view(0, r)));
        assert!(in_view(1, &doc) && in_view(1, &bulk) && !in_view(1, &act));
        assert!(!in_view(2, &doc) && in_view(2, &act));
    }

    #[test]
    fn who_is_hestia_you_or_backup() {
        assert_eq!((who("hestia_rule"), who("model"), who("you"), who("watcher"), who("unknown")), ("Hestia", "Hestia", "You", "Backup", ""));
    }

    /// The whole path: a real move through the engine shows up in the feed, undoable, and Undo puts it back.
    #[test]
    fn a_real_move_appears_in_the_feed_and_can_be_undone() {
        let home = std::env::temp_dir().join(format!("hestia-feed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let stream = home.join(".stream");
        std::fs::create_dir_all(home.join("dir")).unwrap();
        std::fs::write(home.join("a.txt"), "x").unwrap();
        let plan = lifestream::tree::Plan { moves: vec![lifestream::tree::Move { id: String::new(), from: home.join("a.txt"), to: home.join("dir/a.txt"), size: 1 }], skipped: vec![] };
        lifestream::tree::apply(&plan, &stream, &home).unwrap();
        let items = lifestream::feed::page(&home, &stream, std::path::Path::new("/nonexistent/history"), &lifestream::feed::Opts { since: None, limit: 10 }, &lifestream::feed::View::default()).unwrap();
        let rows: Vec<Row> = items.iter().filter_map(Row::from_entry).collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].undoable && rows[0].batch.is_some());
        lifestream::tree::undo_batch(&stream, &home, rows[0].batch.as_deref()).unwrap();
        assert!(home.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&home);
    }
}
