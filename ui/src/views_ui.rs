//! Saved views in the Stream: search your documents, keep a search by name, open or remove it later.
//! A view is a search, never a copy: the engine (`lifestream::substreams`) keeps only the query.

use super::{field, style, State};
use crate::feedview::Row;
use lifestream::substreams::{self, Saved};
use rune::tok::type_;
use rune::{col, row, text, El, Tx};

pub const KEPT: &str = "A saved view is only a search. Your files stay where they are.";

fn rows(s: &State, q: Saved) -> Result<Vec<Row>, String> {
    let (Some(stream), Ok(home)) = (s.stream.as_ref(), lifestream::home()) else { return Ok(vec![]) };
    rows_in(&home, stream, q)
}

fn rows_in(home: &std::path::Path, stream: &std::path::Path, q: Saved) -> Result<Vec<Row>, String> {
    let history = lifestream::feed::history_path().unwrap_or_default();
    let view = lifestream::feed::View { saved: Some(q), ..Default::default() };
    lifestream::feed::page(home, stream, &history, &lifestream::feed::Opts { since: None, limit: 100 }, &view)
        .map(|v| v.iter().filter_map(Row::from_entry).collect()).map_err(|e| e.to_string())
}

pub fn words_query(words: &str) -> Saved {
    Saved { name: "search".into(), words: Some(words.split_whitespace().collect::<Vec<_>>().join(" ")), ..Default::default() }
}

impl State {
    pub(crate) fn reload_views(&mut self) {
        if self.fixture { return; }
        self.views = self.stream.as_deref().and_then(|p| substreams::list(p).ok()).unwrap_or_default();
    }

    /// Search the documents for the words in the box (nothing typed: back to the plain Stream).
    pub(crate) fn run_search(&mut self) {
        self.view_open = None;
        self.view_msg.clear();
        let w = self.view_q.text.trim().to_string();
        if w.is_empty() { self.view_on = false; self.view_rows.clear(); return; }
        self.view_on = true;
        match rows(self, words_query(&w)) {
            Ok(r) => self.view_rows = r,
            Err(e) => { self.view_rows.clear(); self.view_msg = e; }
        }
    }

    pub(crate) fn open_view(&mut self, name: &str) {
        let Some(v) = self.views.iter().find(|v| v.name == name).cloned() else { return };
        self.view_q.clear();
        self.view_msg.clear();
        self.view_on = true;
        match rows(self, v) {
            Ok(r) => { self.view_rows = r; self.view_open = Some(name.to_string()); }
            Err(e) => { self.view_rows.clear(); self.view_open = Some(name.to_string()); self.view_msg = e; }
        }
    }

    pub(crate) fn close_view(&mut self) {
        self.view_on = false;
        self.view_open = None;
        self.view_rows.clear();
        self.view_msg.clear();
        self.view_q.clear();
    }

    pub(crate) fn save_search(&mut self) {
        let words = self.view_q.text.trim().to_string();
        let name = self.view_name.text.trim().to_string();
        if words.is_empty() { self.view_msg = "Search for something first, then save it.".into(); return; }
        if name.is_empty() { self.view_msg = "Give the search a name.".into(); return; }
        let Some(stream) = self.stream.clone() else { return };
        let saved = Saved { name: name.clone(), ..words_query(&words) };
        match substreams::save(&stream, saved, false) {
            Ok(v) => {
                self.view_name.clear();
                self.reload_views();
                self.open_view(&v.name);
                self.view_msg = format!("Saved “{}”. {KEPT}", v.name);
            }
            Err(e) => self.view_msg = e.to_string(),
        }
    }

    pub(crate) fn remove_view(&mut self, name: &str) {
        let Some(stream) = self.stream.clone() else { return };
        match substreams::remove(&stream, name) {
            Ok(_) => { self.close_view(); self.reload_views(); self.view_msg = format!("Removed “{name}”. No file was touched."); }
            Err(e) => self.view_msg = e.to_string(),
        }
    }
}

/// The search box, the saved views, and what to do with the one on screen.
pub fn bar(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let mut c = col().w_full().gap(d.gap()).pb(d.gap())
        .child(row().w_full().gap(d.gap()).center_y()
            .child(field(&d, "feed-q", &s.view_q, "Search your documents", |s: &mut State| &mut s.view_q).on_submit(|s: &mut State, _: &mut Tx| s.run_search()).grow(1.0))
            .child(crate::questions::button(&d, "feed-search", "Search".into(), false, |s: &mut State| s.run_search())));
    if !s.views.is_empty() {
        let mut r = row().w_full().gap(d.gap()).wrap();
        r = r.child(text("Saved".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary));
        for v in &s.views {
            let name = v.name.clone();
            let on = s.view_open.as_deref() == Some(v.name.as_str());
            r = r.child(crate::questions::button(&d, &format!("view-{}", v.name), v.name.clone(), on, move |s: &mut State| s.open_view(&name)));
        }
        c = c.child(r);
    }
    if let Some(name) = &s.view_open {
        let n = name.clone();
        c = c.child(row().w_full().gap(d.gap()).center_y()
            .child(text(KEPT.to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink().grow(1.0))
            .child(crate::questions::button(&d, "view-close", "Done".into(), false, |s: &mut State| s.close_view()))
            .child(crate::questions::button(&d, "view-remove", "Remove this view".into(), false, move |s: &mut State| s.remove_view(&n))));
    } else if s.view_on && !s.view_q.text.trim().is_empty() {
        c = c.child(row().w_full().gap(d.gap()).center_y()
            .child(field(&d, "view-name", &s.view_name, "Name this search to keep it", |s: &mut State| &mut s.view_name).on_submit(|s: &mut State, _: &mut Tx| s.save_search()).grow(1.0))
            .child(crate::questions::button(&d, "view-save", "Save this search".into(), false, |s: &mut State| s.save_search())));
    }
    if !s.view_msg.is_empty() {
        c = c.child(text(s.view_msg.clone()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_is_saved_listed_and_removed_without_touching_files() {
        let dir = std::env::temp_dir().join(format!("hestia-views-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (home, stream) = (dir.join("home"), dir.join("home/.stream"));
        std::fs::create_dir_all(&stream).unwrap();
        std::fs::write(home.join("invoice.pdf"), "x").unwrap();
        let mut s = State::with(vec![], Some(stream.clone()));
        s.view_q = rune::TextEdit::new("  invoice   pdf ");
        s.view_name = rune::TextEdit::new("Invoices");
        s.save_search();
        assert_eq!(s.views.len(), 1, "{}", s.view_msg);
        assert_eq!(s.views[0].words.as_deref(), Some("invoice pdf"));
        assert!(s.view_msg.contains("only a search"), "{}", s.view_msg);
        assert!(rows_in(&home, &stream, words_query("invoice")).unwrap().is_empty());
        s.remove_view("Invoices");
        assert!(s.views.is_empty() && s.view_msg.contains("No file was touched"));
        assert!(home.join("invoice.pdf").exists(), "a view never touches a file");
        s.view_q = rune::TextEdit::new("x");
        s.view_name = rune::TextEdit::new("");
        s.save_search();
        assert!(s.views.is_empty() && s.view_msg.contains("name"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
