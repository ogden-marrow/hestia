//! The question queue. One folder at a time, with every reason Hestia has for a label:
//! what the two models think, how you filed neighbouring folders, and how the same kinds of
//! files are filed elsewhere. One click files the folder (and, if you like, its similar neighbours).

use super::{kv, style, Pane, State};
use crate::design::{Design, Surface};
use lifestream::bundle::{Bundle, KINDS};
use lifestream::human;
use rune::tok::{self, type_};
use rune::{col, row, text, El, ScrollSpec, TextStyle};

pub struct Choice {
    pub kind: String,
    pub reasons: Vec<String>,
}

/// The project a folder belongs to: its first three path parts (`~/Downloads/Tachyons a0840`).
pub fn project_of(root: &str) -> String {
    root.split('/').take(3).collect::<Vec<_>>().join("/")
}

/// Other queued folders in the same project, which an answer can cover too.
pub fn siblings(bundles: &[Bundle], i: usize) -> Vec<usize> {
    let Some(b) = bundles.get(i) else { return vec![] };
    let project = project_of(&b.root);
    if project.matches('/').count() < 2 {
        return vec![]; // a top-level folder has no "project" around it
    }
    bundles.iter().enumerate().filter(|(j, o)| *j != i && project_of(&o.root) == project).map(|(j, _)| j).collect()
}

fn add(out: &mut Vec<Choice>, kind: &str, reason: String) {
    match out.iter_mut().find(|c| c.kind == kind) {
        Some(c) => c.reasons.push(reason),
        None => out.push(Choice { kind: kind.to_string(), reasons: vec![reason] }),
    }
}

/// Every label worth offering, best-supported first.
pub fn choices(s: &State, b: &Bundle) -> Vec<Choice> {
    let mut out: Vec<Choice> = Vec::new();
    if let Some(c) = s.suggestions.get(&b.root) {
        for (n, g) in c.suggestions.iter().enumerate() {
            if g.kind != "unsure" {
                add(&mut out, &g.kind, format!("Model {}: {}", if n == 0 { "A" } else { "B" }, g.what));
            }
        }
    }
    let project = project_of(&b.root);
    let mut nearby: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for r in s.recs.iter().filter(|r| r.by.tier == "human" && r.status != "gone") {
        if r.sources.first().is_some_and(|p| p.starts_with(&project)) {
            *nearby.entry(r.kind.as_str()).or_default() += 1;
        }
    }
    let mut nearby: Vec<_> = nearby.into_iter().collect();
    nearby.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    for (kind, n) in nearby.into_iter().take(2) {
        add(&mut out, kind, format!("You filed {n} files in this project as this"));
    }
    for (ext, _) in b.exts.iter().take(3) {
        if let Some((kind, n)) = s.ext_kinds.get(ext) {
            add(&mut out, kind, format!("Other {ext} files are filed as this ({n} of them)"));
        }
    }
    out.sort_by(|a, b| b.reasons.len().cmp(&a.reasons.len()).then_with(|| a.kind.cmp(&b.kind)));
    out
}

/// Three file names and "and 3 more", not a run-on list.
pub fn sample_line(samples: &[String], total: usize) -> String {
    let shown: Vec<&str> = samples.iter().take(3).map(String::as_str).collect();
    let more = total.saturating_sub(shown.len());
    match (shown.is_empty(), more) {
        (true, _) => String::new(),
        (false, 0) => shown.join(", "),
        (false, n) => format!("{} and {n} more", shown.join(", ")),
    }
}

pub fn chip(d: &Design, label: String, strong: bool) -> El {
    let t = d.theme();
    let acc = d.accent_color();
    row().h(d.size(22.0)).px(d.gap()).center_y().radius(99.0)
        .fill(if strong { acc.alpha(0.18) } else { t.control_track })
        .child(text(label).font(style(d, type_::LABEL)).color(if strong { acc } else { t.text_secondary }))
}

pub fn button<F: Fn(&mut State) + 'static>(d: &Design, key: &str, label: String, primary: bool, press: F) -> El {
    let t = d.theme();
    row().key(key.to_string()).h(d.row_h()).px(d.pad()).center_y().radius(d.r(tok::radius::SM))
        .fill(if primary { d.accent_color() } else { rune::Color::TRANSPARENT })
        .border(1.0, if primary { d.accent_color() } else { t.card_border })
        .on_press(press).label(label.clone())
        .child(text(label).font(style(d, type_::LABEL)).color(if primary { d.on_accent() } else { t.text }))
}

/// A destructive or outward action: danger colour, never the accent, so it cannot pass for an ordinary primary.
pub fn danger_button<F: Fn(&mut State) + 'static>(d: &Design, key: &str, label: String, press: F) -> El {
    row().key(key.to_string()).h(d.row_h()).px(d.pad()).center_y().radius(d.r(tok::radius::SM))
        .fill(d.danger().alpha(0.14)).border(1.0, d.danger())
        .on_press(press).label(label.clone())
        .child(text(label).font(style(d, type_::LABEL)).color(d.danger()))
}

/// The screen's one primary action: accent fill, the tall hit target.
pub fn primary<F: Fn(&mut State) + 'static>(d: &Design, key: &str, label: &str, press: F) -> El {
    row().key(key.to_string()).h(crate::design::hit::PRIMARY).px(d.pad() + crate::design::space::XS).center_y().radius(d.r(tok::radius::SM))
        .fill(d.accent_color()).on_press(press).label(label)
        .child(text(label.to_string()).font(d.text(crate::design::Role::Body)).color(d.on_accent()))
}

/// A secondary action that stays out of the way: text only, no rule.
pub fn quiet<F: Fn(&mut State) + 'static>(d: &Design, key: &str, label: &str, press: F) -> El {
    row().key(key.to_string()).h(crate::design::hit::PRIMARY).px(d.pad()).center_y().radius(d.r(tok::radius::SM))
        .on_press(press).label(label)
        .child(text(label.to_string()).font(d.text(crate::design::Role::Body)).color(d.theme().text_secondary))
}

/// A button for something that takes time: while it runs it is dimmed, cannot be pressed, and says what it is doing.
pub fn action<F: Fn(&mut State) + 'static>(d: &Design, key: &str, label: &str, busy_label: &str, primary: bool, busy: bool, press: F) -> El {
    let t = d.theme();
    let b = row().key(key.to_string()).h(d.row_h()).px(d.pad()).center_y().radius(d.r(tok::radius::SM))
        .fill(if busy { t.control_track } else if primary { d.accent_color() } else { rune::Color::TRANSPARENT })
        .border(1.0, if busy { t.card_border } else if primary { d.accent_color() } else { t.card_border })
        .child(text(if busy { busy_label } else { label }.to_string()).font(style(d, type_::LABEL)).color(if busy { t.text_secondary } else if primary { d.on_accent() } else { t.text }));
    let b = b.label(if busy { busy_label } else { label });
    if busy { b.focusable(false) } else { b.on_press(press) }
}

/// An empty screen that says what it is for and what to do: a glyph, one line, one sentence, and up to three actions.
pub fn empty(d: &Design, glyph: &'static rune::Icon, title: &str, line: &str, actions: Vec<El>) -> El {
    let t = d.theme();
    let mut c = col().w_full().grow(1.0).center().gap(d.gap())
        .child(rune::icon(glyph, d.size(36.0)).color(t.text_secondary))
        .child(text(title.to_string()).font(style(d, type_::TITLE)).color(t.text))
        .child(text(line.to_string()).font(style(d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink().max_w(d.size(420.0)));
    if !actions.is_empty() {
        let mut r = row().gap(d.gap()).flex_wrap().center();
        for a in actions {
            r = r.child(a);
        }
        c = c.child(r);
    }
    c
}

pub fn heading(d: &Design, label: &str) -> El {
    text(label.to_string()).font(style(d, type_::SECTION)).color(d.theme().text_secondary)
}

/// Folders both models agree on (not skipped), with the kind they agree on.
pub fn agreed(s: &State) -> Vec<(usize, String)> {
    s.bundles.iter().enumerate()
        .filter(|(_, b)| !s.skipped.contains(&b.root))
        .filter_map(|(i, b)| s.suggestions.get(&b.root).filter(|c| c.agree()).map(|c| (i, c.suggestions[0].kind.clone())))
        .collect()
}

/// The kind the number key `n` (1-based) files the current folder as: the best guess, then the next ones.
pub fn kind_for_key(s: &State, n: usize) -> Option<String> {
    let b = s.bundles.get(s.qsel)?;
    choices(s, b).into_iter().nth(n.checked_sub(1)?).map(|c| c.kind)
}

impl State {
    /// File every folder both models agree on, each as that kind.
    pub(crate) fn confirm_agreed(&mut self) {
        let mut done = 0;
        for _ in 0..self.bundles.len() {
            let Some((i, kind)) = agreed(self).into_iter().next() else { break };
            let before = self.bundles.len();
            self.qsel = i;
            self.answer(&kind, &[]);
            if self.bundles.len() >= before { break; } // it did not save: stop rather than loop
            done += 1;
        }
        self.qsel = self.qsel.min(self.bundles.len().saturating_sub(1));
        if done > 0 {
            self.msg = format!("Filed {}. Undo is in What happened", crate::today::count(done, "folder", "folders"));
        }
    }
    /// Put the current folder at the back of the queue.
    pub(crate) fn skip_question(&mut self) {
        if let Some(b) = self.bundles.get(self.qsel) {
            self.skipped.push(b.root.clone());
            self.order_bundles();
            self.kinds_open = false;
            self.msg.clear();
        }
    }
}

/// One question at a time: the folder, what is in it, the best guess as the one primary action,
/// the next guesses on number keys, and Skip pinned below.
pub fn panels(s: &State) -> Vec<El> {
    let d = s.design;
    let t = d.theme();
    let n = s.bundles.len();
    let scroll = || ScrollSpec { stick_bottom: false };

    let Some(b) = s.bundles.get(s.qsel) else {
        return vec![col().grow(1.0).shrink().min_w(0.0).panel(&d).child(empty(&d, &crate::icons::ASK, "Nothing to answer", "Hestia has no questions for you right now. New ones show up here as it finds folders it isn't sure about.", vec![]))];
    };
    let sibs = siblings(&s.bundles, s.qsel);
    let all = choices(s, b);
    let skipped = s.skipped.contains(&b.root);

    let mut body = col().w_full().gap(d.pad()).py(d.pad());
    // where you are, and the shortcut for the folders both models agree on
    body = body.child(row().w_full().gap(d.gap()).center_y()
        .child(text(format!("Question {} of {}", s.qsel + 1, n)).font(style(&d, type_::SECTION)).color(t.text_secondary).grow(1.0))
        .child(if skipped { chip(&d, "skipped earlier".into(), false) } else { col().size(0.0, 0.0) }));
    let agree = agreed(s);
    if agree.len() >= 2 {
        body = body.child(row().w_full().gap(d.pad()).center_y().padding(d.item_px()).tile(&d)
            .child(text(format!("Both models agree on {} folders.", agree.len())).font(style(&d, type_::BODY)).color(t.text).grow(1.0).shrink().min_w(0.0))
            .child(button(&d, "confirm-agreed", format!("Confirm all {}", agree.len()), false, |s: &mut State| s.confirm_agreed())));
    }

    // the folder
    let mut exts = row().w_full().shrink().min_w(0.0).gaps(d.gap(), d.gap() * 0.5).flex_wrap();
    for (e, c) in b.exts.iter().take(6) {
        exts = exts.child(chip(&d, format!("{e} ×{c}"), false));
    }
    let mut card = col().key(format!("bundle-{}", s.qsel)).w_full().padding(d.pad()).gap(d.pad()).tile(&d)
        .child(col().w_full().gap(4.0)
            .child(text(b.root.rsplit('/').next().unwrap_or(&b.root).to_string()).font(TextStyle { size: d.size(20.0), ..style(&d, type_::TITLE) }).color(t.text).wrap_anywhere().shrink())
            .child(text(b.root.clone()).font(style(&d, type_::MONO_CAPTION)).color(t.text_secondary).wrap_anywhere().shrink())
            .child(text(format!("{} files · {}", b.ids.len(), human(b.size))).font(style(&d, type_::LABEL)).color(t.text_secondary)))
        .child(exts)
        .child(text(sample_line(&b.samples, b.ids.len())).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());

    // the answer: the best guess is the one primary button; the rest sit quietly beside a number
    let together = if sibs.is_empty() || !s.settings.siblings { String::new() } else { format!(" (and {} similar)", crate::today::count(sibs.len(), "folder", "folders")) };
    if all.is_empty() {
        card = card.child(text("Nothing to go on yet. Pick a kind below.").font(style(&d, type_::LABEL)).color(t.text_secondary));
    }
    for (i, c) in all.iter().take(3).enumerate() {
        let kind = c.kind.clone();
        let label = crate::kinds::label(&c.kind);
        let mut one = col().w_full().gap(d.gap() * 0.5);
        one = one.child(if i == 0 {
            primary(&d, &format!("accept-{}-{i}", b.root), &format!("1   File as {label}{together}"), move |s: &mut State| s.answer(&kind, &[]))
        } else {
            button(&d, &format!("accept-{}-{i}", b.root), format!("{}   {label}", i + 1), false, move |s: &mut State| s.answer(&kind, &[]))
        });
        if i == 0 {
            for r in c.reasons.iter().take(3) {
                one = one.child(text(format!("•  {r}")).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink().px(d.item_px()));
            }
        }
        card = card.child(one);
    }

    // something else, only on demand
    if s.kinds_open {
        let mut kinds = row().w_full().shrink().min_w(0.0).gaps(d.gap(), d.gap()).flex_wrap();
        for (i, k) in KINDS.iter().enumerate() {
            let k = k.to_string();
            kinds = kinds.child(
                row().key(format!("kind-{}-{i}", b.root)).h(d.size(26.0)).px(d.gap()).center_y().radius(99.0).fill(t.control_off)
                    .on_press({ let k = k.clone(); move |s: &mut State| s.answer(&k, &[]) })
                    .child(text(k).font(style(&d, type_::LABEL)).color(t.text)),
            );
        }
        card = card.child(kinds);
    } else {
        card = card.child(row().child(quiet(&d, "kinds-more", "Something else…", |s: &mut State| s.kinds_open = true)));
    }
    card = card.child(super::field(&d, "teach", &s.teach, "or type your own kind ↵", |s: &mut State| &mut s.teach).on_submit(|s: &mut State, _: &mut rune::Tx| {
        let text = s.teach.text.trim().to_string();
        let mut p = text.split_whitespace();
        if let Some(kind) = p.next() {
            let tags: Vec<String> = p.map(String::from).collect();
            s.answer(kind, &tags);
        }
    }));
    body = body.child(card);

    // Skip stays in view whatever the card's length
    let footer = row().w_full().gap(d.pad()).center_y().py(d.gap()).px(d.pad()).border_sides([1.0, 0.0, 0.0, 0.0], t.card_border)
        .child(text("Keys: 1 2 3 file · S skip".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary).grow(1.0))
        .child(button(&d, &format!("skip-{}", b.root), "Skip for now  S".into(), false, |s: &mut State| s.skip_question()));
    let page = col().w_full().h_full().shrink().min_h(0.0)
        .child(col().w_full().scroll(scroll()).shrink().min_h(0.0).grow(1.0).px(d.pad()).child(body))
        .child(footer);
    let _ = (kv, Pane::Questions);
    vec![col().grow(1.0).shrink().min_w(0.0).panel(&d).child(crate::design::page(&d, 640.0, page))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(root: &str) -> Bundle {
        Bundle { root: root.into(), ids: vec!["x".into()], size: 1, exts: vec![], samples: vec![] }
    }

    #[test]
    fn folders_in_the_same_project_are_siblings() {
        let bs = vec![b("~/Downloads/Tachyons a0840/server"), b("~/Downloads/Tachyons a0840/client"), b("~/Downloads/Other/x"), b("~/Saab")];
        assert_eq!(project_of(&bs[0].root), "~/Downloads/Tachyons a0840");
        assert_eq!(siblings(&bs, 0), vec![1]);
        assert!(siblings(&bs, 2).is_empty(), "a project of one has no siblings");
        assert!(siblings(&bs, 3).is_empty(), "a top-level folder has no project around it");
    }
}

#[cfg(test)]
mod sample_tests {
    use super::sample_line;

    #[test]
    fn a_short_list_of_names_not_a_run_on() {
        let s: Vec<String> = ["a.pdf", "b.pdf", "c.pdf", "d.pdf"].iter().map(|x| x.to_string()).collect();
        assert_eq!(sample_line(&s, 6), "a.pdf, b.pdf, c.pdf and 3 more");
        assert_eq!(sample_line(&s[..2], 2), "a.pdf, b.pdf");
        assert_eq!(sample_line(&[], 0), "");
    }
}
