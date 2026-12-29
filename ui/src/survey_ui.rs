//! Computer > Everything: what the backup covers across the whole home folder, from `lifestream survey`.
//! It only reads (names and sizes). What is not covered comes first, biggest first, with the engine's own
//! words; nothing is added unless the person presses "Add to backup" on a suggestion.

use super::{style, State};
use crate::design::{Design, Surface};
use chrono::{DateTime, Utc};
use rune::tok::type_;
use rune::{col, row, text, El, ScrollSpec};
use serde_json::Value;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub struct Area { pub path: Option<String>, pub class: String, pub bytes: Option<u64>, pub why: String, pub suggest: bool }

#[derive(Clone, Debug, Default)]
pub struct Sv {
    pub areas: Vec<Area>,
    pub at: Option<DateTime<Utc>>,
    pub partial: bool,
    pub installed: String,
    pub running: bool,
    pub error: Option<String>,
}

pub type Shared = Arc<Mutex<Sv>>;

fn area(v: &Value) -> Option<Area> {
    Some(Area { path: v["path"].as_str().map(String::from), class: v["class"].as_str()?.into(), bytes: v["bytes"].as_u64(), why: v["why"].as_str().unwrap_or("").into(), suggest: v["suggest"].as_bool().unwrap_or(false) })
}

fn installed_line(v: &Value) -> String {
    let n = |k: &str| v[k].as_u64();
    let mut p = vec![];
    for (k, one, many) in [("packages", "program", "programs"), ("snaps", "snap", "snaps"), ("flatpaks", "flatpak", "flatpaks")] {
        if let Some(c) = n(k) { p.push(format!("{c} {}", if c == 1 { one } else { many })); }
    }
    if p.is_empty() { String::new() } else { format!("Installed here: {}.", p.join(", ")) }
}

/// Read the engine's cache (`<share>/hestia/survey.json`).
pub fn parse_cache(text: &str) -> Option<Sv> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(Sv {
        areas: v["areas"].as_array()?.iter().filter_map(area).collect(),
        at: v["at"].as_str().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|t| t.with_timezone(&Utc)),
        partial: v["summary"]["partial"].as_bool().unwrap_or(false),
        installed: installed_line(&v["summary"]["installed"]),
        ..Default::default()
    })
}

fn cache_path() -> Option<std::path::PathBuf> {
    let share = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")))?;
    Some(share.join("hestia/survey.json"))
}

impl State {
    pub(crate) fn survey_load(&mut self) {
        let loaded = cache_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse_cache(&t));
        let mut g = self.sv.lock().unwrap();
        if let Some(l) = loaded { let running = g.running; *g = l; g.running = running; }
    }

    /// Look at the whole home folder (read-only), then show the engine's cache.
    pub(crate) fn survey_run(&mut self) {
        if self.sv.lock().unwrap().running { return; }
        { let mut g = self.sv.lock().unwrap(); g.running = true; g.error = None; }
        let (sh, wake) = (self.sv.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let ok = std::process::Command::new(crate::engine::bin()).args(["survey", "--seconds", "60"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .status().map(|s| s.success()).unwrap_or(false);
            let loaded = cache_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse_cache(&t));
            let mut g = sh.lock().unwrap();
            match (ok, loaded) {
                (true, Some(l)) => *g = l,
                _ => g.error = Some("Couldn't look over your computer right now. Nothing was changed.".into()),
            }
            g.running = false;
            drop(g);
            if let Some(w) = wake { w(); }
        });
    }
}

const ORDER: [(&str, &str); 5] = [
    ("uncovered", "Not backed up"), ("left_out", "Left out on purpose"), ("bulk", "Large and replaceable"), ("private", "Private: never opened"), ("backed_up", "Backed up"),
];

fn shown(a: &Area) -> String { a.path.as_ref().map(|p| format!("~/{p}")).unwrap_or_else(|| "A place that can't be shown safely".into()) }

pub fn size(b: Option<u64>) -> String { b.map(lifestream::human).unwrap_or_else(|| "not measured".into()) }

/// The one-paragraph answer.
pub fn summary(areas: &[Area]) -> String {
    let un: Vec<&Area> = areas.iter().filter(|a| a.class == "uncovered").collect();
    if un.is_empty() { return "Everything Hestia looked at is either backed up or left out on purpose.".into(); }
    let bytes: u64 = un.iter().filter_map(|a| a.bytes).sum();
    let sug = un.iter().filter(|a| a.suggest).count();
    format!("{} {} not backed up ({}). {}", un.len(), if un.len() == 1 { "place is" } else { "places are" }, lifestream::human(bytes),
        if sug == 0 { "None is a small settings folder Hestia would suggest adding.".to_string() } else { format!("{sug} small settings {} Hestia suggests adding.", if sug == 1 { "folder" } else { "folders" }) })
}

pub fn panel(s: &State) -> El {
    let d: Design = s.design;
    let t = d.theme();
    let sv = s.sv.lock().unwrap().clone();
    let line = |x: String, c: rune::Color| text(x).font(style(&d, type_::LABEL)).color(c).wrap_anywhere().shrink();
    let when = match (sv.running, sv.at) {
        (true, _) => "Looking over your computer… this can take up to a minute.".to_string(),
        (_, Some(t)) => format!("Last looked {}.", crate::backup::ago((Utc::now() - t).num_seconds().max(0))),
        _ => "Hestia hasn't looked yet.".into(),
    };
    let mut c = col().w_full().gap(d.gap())
        .child(text("Your whole computer".to_string()).font(style(&d, type_::TITLE)).color(t.text))
        .child(line("Hestia looks at every folder in your home folder (names and sizes only, never what is inside) and says what the backup covers. It changes nothing.".into(), t.text_secondary))
        .child(row().w_full().gap(d.pad()).center_y()
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(line(when, if sv.running { d.accent_color() } else { t.text_secondary })))
            .child(super::questions::action(&d, "sv-run", "Look now", "Looking…", sv.areas.is_empty(), sv.running, |s: &mut State| s.survey_run())));
    if let Some(e) = &sv.error { c = c.child(line(e.clone(), d.danger())); }
    if !sv.areas.is_empty() {
        c = c.child(text(summary(&sv.areas)).font(style(&d, type_::BODY)).color(t.text).wrap_anywhere().shrink());
        if sv.partial { c = c.child(line("Some places were too big to finish in the time allowed, so their sizes are partial.".into(), t.text_secondary)); }
        if !sv.installed.is_empty() { c = c.child(line(sv.installed.clone(), t.text_secondary)); }
    }
    for (class, title) in ORDER {
        let list: Vec<&Area> = sv.areas.iter().filter(|a| a.class == class).collect();
        if list.is_empty() { continue; }
        let all = s.sv_all.contains(class);
        let cap = if all { usize::MAX } else if class == "uncovered" { 12 } else { 5 };
        c = c.child(text(format!("{title}  ·  {}", list.len())).font(style(&d, type_::SECTION)).color(t.text_secondary).pt(d.pad()));
        for (i, a) in list.iter().take(cap).enumerate() {
            let mut r = row().w_full().gap(d.pad()).py(d.gap() * 0.6).center_y().border_sides([0.0, 0.0, 1.0, 0.0], t.card_border)
                .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                    .child(text(shown(a)).font(style(&d, type_::BODY)).color(t.text).wrap_anywhere().shrink())
                    .child(line(a.why.clone(), t.text_secondary)))
                .child(line(size(a.bytes), t.text_secondary));
            if let (true, Some(p)) = (a.suggest, a.path.clone()) {
                r = r.child(super::questions::button(&d, &format!("sv-add-{class}-{i}"), "Add to backup".into(), false, move |s: &mut State| s.add_covered(&p)));
            }
            c = c.child(r);
        }
        if list.len() > cap {
            let k = class.to_string();
            c = c.child(row().child(super::questions::quiet(&d, &format!("sv-all-{class}"), &format!("Show all {}", list.len()), move |s: &mut State| { s.sv_all.insert(k.clone()); })));
        }
    }
    col().grow(1.0).shrink().min_w(0.0).padding(d.pad() * 1.3).panel(&d)
        .child(col().w_full().scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).grow(1.0).child(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    const CACHE: &str = r#"{"at":"2026-12-29T10:00:00Z","areas":[{"path":".config/htop","class":"uncovered","bytes":1204,"why":"Settings that are not backed up yet, small enough to add","suggest":true},{"path":"Projects","class":"uncovered","bytes":9000000000,"why":"Not on any list","suggest":false},{"path":null,"class":"private","bytes":null,"why":"Private","suggest":false}],"summary":{"partial":true,"installed":{"packages":2100,"snaps":14,"flatpaks":null}}}"#;
    #[test]
    fn the_cache_is_read_and_said_in_words() {
        let s = parse_cache(CACHE).unwrap();
        assert_eq!(s.areas.len(), 3);
        assert!(s.partial && s.at.is_some());
        assert_eq!(s.installed, "Installed here: 2100 programs, 14 snaps.");
        assert_eq!(summary(&s.areas), "2 places are not backed up (8.4 GB). 1 small settings folder Hestia suggests adding.");
        assert_eq!(shown(&s.areas[2]), "A place that can't be shown safely");
        assert_eq!(size(None), "not measured");
        assert!(parse_cache("nope").is_none());
    }
    #[test]
    fn nothing_uncovered_is_good_news() {
        assert!(summary(&[]).starts_with("Everything"));
    }
}
