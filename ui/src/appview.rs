//! The Applications screen: everything installed that can be opened, with its icon, searchable,
//! filterable (All, Games, Apps), grouped and sortable. Click to open.

use super::{style, State};
use crate::apps::{self, Item};
use crate::design::Surface;
use rune::tok::{self, type_};
use rune::{col, row, text, El, ScrollSpec};

fn today_count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

const SHOW: [&str; 3] = ["All", "Games", "Apps"];
const SORT: [&str; 4] = ["Name", "Most used", "By kind", "By source"];

/// The shelf an item sits on for a sort: kind and source group the list, name and most-used do not.
fn shelf(it: &Item, sort: usize) -> &'static str {
    match sort { 2 => it.group, 3 => it.source.label(), _ => "" }
}

/// A muted hue per app, so two apps with the same first letter still look different.
fn tint(name: &str) -> rune::Color {
    let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    rune::oklch(0.62, 0.07, h as f32)
}

fn icon(s: &State, it: &Item, pt: f32) -> El {
    let d = s.design;
    let size = d.size(pt);
    let img = it.icon.as_ref().map(|p| s.icons.app_icon(p, pt));
    match img.filter(|i| i.error().is_none()) {
        Some(i) => col().size(size, size).pixels(i.pixels()),
        None => col().size(size, size).center().radius(d.r(tok::radius::MD)).fill(tint(&it.name))
            .child(text(it.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()).font(style(&d, type_::TITLE)).color(d.on_accent())),
    }
}

/// A game as a cover: Steam's library art when there is some, else its icon on a tinted tile.
fn cover(s: &State, it: &Item, i: usize) -> El {
    let d = s.design;
    let t = d.theme();
    let (w, h) = (d.size(128.0), d.size(192.0));
    let img = it.icon.as_ref().map(|p| s.icons.app_icon(p, 128.0)).filter(|i| i.error().is_none());
    let art = match img {
        Some(i) if it.source == crate::apps::Source::Steam => col().size(w, h).radius(d.r(tok::radius::MD)).pixels(i.pixels()),
        Some(i) => col().size(w, h).center().radius(d.r(tok::radius::MD)).fill(tint(&it.name)).child(col().size(d.size(64.0), d.size(64.0)).pixels(i.pixels())),
        None => col().size(w, h).center().radius(d.r(tok::radius::MD)).fill(tint(&it.name))
            .child(text(it.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()).font(style(&d, type_::TITLE)).color(d.on_accent())),
    };
    col().key(format!("cover-{}", it.id)).label(it.name.clone()).focusable(true).w(w).gap(d.gap() * 0.5).on_press(move |s: &mut State| if s.un_pick { let id = s.library[i].id.clone(); s.un_plan(id, false) } else { s.open_item(i) })
        .child(art)
        .child(text(it.name.clone()).font(style(&d, type_::LABEL)).color(t.text).truncate())
}

/// "Add a game…": a non-Steam program into Steam's library. Steam must be closed; the engine says so if it is not.
fn add_game(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    if !s.add_open {
        return row().child(super::questions::quiet(&d, "add-game", "Add a game…", |s: &mut State| s.add_open = true));
    }
    col().w_full().padding(d.pad()).gap(d.gap()).tile(&d)
        .child(text("Add a game to Steam".to_string()).font(style(&d, type_::TITLE)).color(t.text))
        .child(text("Name".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary))
        .child(super::field(&d, "add-name", &s.add_name, "What Steam should call it", |s: &mut State| &mut s.add_name))
        .child(text("Program".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary))
        .child(row().w_full().gap(d.gap()).center_y()
            .child(super::field(&d, "add-exe", &s.add_exe, "Full path, like /home/you/Games/game.sh", |s: &mut State| &mut s.add_exe).grow(1.0))
            .child(super::questions::action(&d, "add-choose", "Choose…", "Choosing…", false, s.jobs.running("pick-exe"), |s: &mut State| s.pick_program())))
        .child(text("Close Steam first; Hestia never closes it for you. You can undo this from What happened.".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink())
        .child(row().gap(d.gap())
            .child(super::questions::action(&d, "add-go", "Add to Steam", "Adding…", true, s.jobs.running("steam-add"), |s: &mut State| s.add_game()))
            .child(super::questions::button(&d, "add-cancel", "Cancel".into(), false, |s: &mut State| s.add_open = false)))
}

pub fn panel(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let idx = apps::visible(&s.library, &s.app_q.text, s.app_show, s.app_sort, &s.launches);
    let games = s.library.iter().filter(|a| a.game).count();

    let controls = row().w_full().gap(d.pad()).center_y().flex_wrap()
        .child(super::prefs::segmented(&d, "app-show", &SHOW, s.app_show, |s, i| s.app_show = i))
        .child(super::prefs::segmented(&d, "app-sort", &SORT, s.app_sort, |s, i| s.app_sort = i))
        .child(super::questions::button(&d, "un-pick", if s.un_pick { "Press the app to uninstall (Esc to stop)".to_string() } else { "Uninstall an app".to_string() }, s.un_pick, |s: &mut State| s.un_pick = !s.un_pick));

    // Games are a shelf of covers; everything else is a list
    if s.app_show == 1 && !idx.is_empty() {
        let mut shelf = row().w_full().gaps(d.pad(), d.pad()).flex_wrap().role("grid").focus_group();
        for &i in &idx {
            shelf = shelf.child(cover(s, &s.library[i], i));
        }
        return col().grow(1.0).shrink().min_w(0.0).padding(d.pad()).gap(d.pad()).panel(&d)
            .child(text(format!("{} installed: {} and {}.", s.library.len(), today_count(s.library.len() - games, "app", "apps"), today_count(games, "game", "games"))).font(style(&d, type_::LABEL)).color(t.text_secondary))
            .child(super::field(&d, "app-search", &s.app_q, "Find an app or game", |s: &mut State| &mut s.app_q))
            .child(controls)
            .child(add_game(s))
            .children(crate::uninstall::panel(s, &d))
            .child(col().w_full().scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).grow(1.0).child(shelf));
    }
    // cards that wrap: one column when narrow, as many as fit when wide
    let mut list = row().w_full().gaps(d.gap(), d.gap()).flex_wrap().role("grid").focus_group();
    let mut last = "";
    for &i in &idx {
        let it = &s.library[i];
        let head = shelf(it, s.app_sort);
        if s.app_sort >= 2 && head != last {
            list = list.child(text(head.to_string()).font(style(&d, type_::SECTION)).color(t.text_secondary).w_full().pt(d.pad()).pb(d.gap() * 0.5));
            last = head;
        }
        let sub = match (it.about.as_str(), it.source) { ("", crate::apps::Source::Native) => it.group.to_string(), ("", src) => src.label().to_string(), (a, crate::apps::Source::Native) => a.to_string(), (a, src) if a == "Steam game" && src == crate::apps::Source::Steam => "Steam".to_string(), (a, src) => format!("{a} · {}", src.label()) };
        list = list.child(
            row().key(format!("app-{}", it.id)).label(it.name.clone()).focusable(true).w(d.size(280.0)).min_h(d.size(64.0)).px(d.item_px()).py(d.gap()).gap(d.pad()).center_y().radius(d.r(tok::radius::MD)).fill(t.control_track)
                .on_press(move |s: &mut State| if s.un_pick { let id = s.library[i].id.clone(); s.un_plan(id, false) } else { s.open_item(i) })
                .child(icon(s, it, 40.0))
                .child(col().grow(1.0).shrink().min_w(0.0).gap(1.0)
                    .child(text(it.name.clone()).font(style(&d, type_::BODY)).color(t.text).truncate())
                    .child(text(sub).font(style(&d, type_::LABEL)).color(t.text_secondary).truncate())),
        );
    }
    if idx.is_empty() {
        list = list.child(text(if s.library.is_empty() { "No applications found." } else { "Nothing matches. Try fewer letters, or choose All." }.to_string())
            .font(style(&d, type_::LABEL)).color(t.text_secondary).w_full().py(d.pad()));
    }

    col().grow(1.0).shrink().min_w(0.0).padding(d.pad()).gap(d.pad()).panel(&d)
        .child(text(format!("{} installed: {} and {}.", s.library.len(), today_count(s.library.len() - games, "app", "apps"), today_count(games, "game", "games"))).font(style(&d, type_::LABEL)).color(t.text_secondary))
        .child(super::field(&d, "app-search", &s.app_q, "Find an app or game", |s: &mut State| &mut s.app_q))
        .child(controls)
        .child(add_game(s))
        .children(crate::uninstall::panel(s, &d))
        .child(col().w_full().scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).grow(1.0).child(list))
}
