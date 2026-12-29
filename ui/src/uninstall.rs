//! Uninstalling an application, from Applications. The engine plans (`lifestream app plan`) and removes
//! (`lifestream app remove --plan DIGEST`); this shows the whole plan first, with Cancel as the default, and only
//! removes when the person presses the red button. The plan it removes is the one that was shown (the engine
//! refuses with `changed` if anything moved, and the plan is then shown again).

use super::{style, State};
use crate::design::{Design, Surface};
use rune::tok::type_;
use rune::{col, row, text, El};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub struct Data { pub path: String, pub kind: String, pub bytes: u64, pub complete: bool, pub fate: String, pub why: String, pub saves: bool }

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Plan {
    pub name: String,
    pub source: String,
    pub removable: bool,
    pub refusal: Option<String>,
    pub action: String,
    pub packages: Vec<(String, String)>,
    pub data: Vec<Data>,
    pub launcher: Option<String>,
    pub needs_admin: bool,
    pub reinstall: String,
    pub warnings: Vec<String>,
    pub digest: String,
}

pub fn parse_plan(line: &str) -> Option<Plan> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let s = |x: &Value, k: &str| x.get(k).and_then(|y| y.as_str()).unwrap_or("").to_string();
    let o = |k: &str| v.get(k).and_then(|y| y.as_str()).filter(|y| !y.is_empty()).map(String::from);
    v.get("removable")?;
    Some(Plan {
        name: s(&v, "name"), source: s(&v, "source"), removable: v["removable"].as_bool().unwrap_or(false), refusal: o("refusal"), action: s(&v, "action"),
        packages: v["packages"].as_array().map(|a| a.iter().map(|p| (s(p, "name"), s(p, "version"))).collect()).unwrap_or_default(),
        data: v["data"].as_array().map(|a| a.iter().map(|d| Data { path: s(d, "path"), kind: s(d, "kind"), bytes: d["bytes"].as_u64().unwrap_or(0), complete: d["size_complete"].as_bool().unwrap_or(true), fate: s(d, "fate"), why: s(d, "why"), saves: d["saves"].as_bool().unwrap_or(false) }).collect()).unwrap_or_default(),
        launcher: o("launcher"), needs_admin: v["needs_admin"].as_bool().unwrap_or(false), reinstall: s(&v, "reinstall"),
        warnings: v["warnings"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect()).unwrap_or_default(),
        digest: s(&v, "digest"),
    })
}

/// How an uninstall ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Removed { batch: String, trashed: Vec<(String, u64)>, deleted: Vec<(String, u64)>, problems: Vec<String>, reinstall: String },
    Handover,
    Failed { kind: String, message: String },
    Emptied(usize),
}

pub fn parse_event(line: &str) -> Option<Outcome> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let list = |k: &str| v[k].as_array().map(|a| a.iter().map(|p| (p["path"].as_str().unwrap_or("").to_string(), p["bytes"].as_u64().unwrap_or(0))).collect()).unwrap_or_default();
    match v["event"].as_str()? {
        "removed" => Some(Outcome::Removed { batch: v["batch"].as_str().unwrap_or("").into(), trashed: list("trashed"), deleted: list("deleted"),
            problems: v["problems"].as_array().map(|a| a.iter().filter_map(|p| p.as_str().map(String::from)).collect()).unwrap_or_default(), reinstall: v["reinstall"].as_str().unwrap_or("").into() }),
        "handover" => Some(Outcome::Handover),
        "failed" => Some(Outcome::Failed { kind: v["kind"].as_str().unwrap_or("other").into(), message: v["message"].as_str().unwrap_or("The uninstall did not finish. Nothing was removed.").into() }),
        "emptied" => Some(Outcome::Emptied(v["count"].as_u64().unwrap_or(0) as usize)),
        _ => None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Un {
    pub id: String,
    pub full: bool,
    pub plan: Option<Plan>,
    pub busy: Option<&'static str>,
    pub error: Option<String>,
    pub outcome: Option<Outcome>,
}

pub type Shared = Arc<Mutex<Option<Un>>>;

fn engine(args: Vec<String>) -> Vec<String> {
    let Ok(mut c) = Command::new(crate::engine::bin()).args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return vec![] };
    let lines = c.stdout.take().map(|o| BufReader::new(o).lines().map_while(Result::ok).collect()).unwrap_or_default();
    let _ = c.wait();
    lines
}

impl State {
    /// Look at what removing this app would do. Read-only.
    pub(crate) fn un_plan(&mut self, id: String, full: bool) {
        *self.un.lock().unwrap() = Some(Un { id: id.clone(), full, busy: Some("Looking at what it would remove…"), ..Default::default() });
        self.un_pick = false;
        self.un_run(id, full, None);
    }

    fn un_run(&mut self, id: String, full: bool, replan_note: Option<String>) {
        let (sh, wake) = (self.un.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let mut args = vec!["app".to_string(), "plan".into(), id.clone()];
            if full { args.push("--full".into()); }
            let plan = engine(args).iter().find_map(|l| parse_plan(l));
            if let Some(u) = sh.lock().unwrap().as_mut().filter(|u| u.id == id) {
                u.busy = None;
                u.full = full;
                u.error = if plan.is_none() { Some("Couldn't work out what removing it would do, so nothing was changed.".into()) } else { replan_note };
                u.plan = plan;
            }
            if let Some(w) = wake { w(); }
        });
    }

    /// Remove exactly the plan that is on screen.
    pub(crate) fn un_remove(&mut self) {
        let Some((id, full, digest)) = self.un.lock().unwrap().as_ref().and_then(|u| u.plan.as_ref().filter(|p| p.removable && !p.digest.is_empty()).map(|p| (u.id.clone(), u.full, p.digest.clone()))) else { return };
        if let Some(u) = self.un.lock().unwrap().as_mut() { u.busy = Some("Uninstalling…"); u.error = None; }
        let (sh, wake) = (self.un.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let mut args = vec!["app".to_string(), "remove".into(), id.clone(), "--plan".into(), digest];
            if full { args.push("--full".into()); }
            let outcome = engine(args).iter().rev().find_map(|l| parse_event(l)).unwrap_or(Outcome::Failed { kind: "other".into(), message: "The uninstall stopped before it finished. Check Applications to see what is still installed.".into() });
            let changed = matches!(&outcome, Outcome::Failed { kind, .. } if kind == "changed");
            if let Some(u) = sh.lock().unwrap().as_mut() {
                u.busy = None;
                if !changed { u.outcome = Some(outcome.clone()); }
            }
            if changed {
                // what would go changed since it was shown: show the new plan, remove nothing
                let mut args = vec!["app".to_string(), "plan".into(), id.clone()];
                if full { args.push("--full".into()); }
                let plan = engine(args).iter().find_map(|l| parse_plan(l));
                if let Some(u) = sh.lock().unwrap().as_mut() {
                    u.plan = plan;
                    u.error = Some("What would be removed changed since you looked, so nothing was removed. Look at the list again.".into());
                }
            }
            if let Some(w) = wake { w(); }
        });
    }

    /// "Empty now": delete for good what this uninstall put in the Trash.
    pub(crate) fn un_empty_trash(&mut self, batch: String) {
        let (sh, wake) = (self.un.clone(), self.jobs.waker());
        std::thread::spawn(move || {
            let o = engine(vec!["app".into(), "empty-trash".into(), "--batch".into(), batch]).iter().find_map(|l| parse_event(l));
            if let (Some(o), Some(u)) = (o, sh.lock().unwrap().as_mut()) { u.outcome = Some(o); }
            if let Some(w) = wake { w(); }
        });
    }

    pub(crate) fn un_close(&mut self) {
        let removed = matches!(self.un.lock().unwrap().as_ref().and_then(|u| u.outcome.as_ref()), Some(Outcome::Removed { .. }) | Some(Outcome::Emptied(_)));
        *self.un.lock().unwrap() = None;
        self.un_pick = false;
        if removed { self.library = crate::apps::load(&crate::launcher::dirs(), std::path::Path::new(&std::env::var("HOME").unwrap_or_default())); }
    }
}

/// One line saying what happens to a folder.
pub fn fate_words(fate: &str, kind: &str) -> &'static str {
    match (fate, kind) {
        ("trash", _) => "goes to the Trash (you can restore it)",
        ("delete", _) => "deleted for good",
        _ => "stays",
    }
}

fn size(d: &Data) -> String { format!("{}{}", if d.complete { "" } else { "at least " }, lifestream::human(d.bytes)) }

pub fn panel(s: &State, d: &Design) -> Option<El> {
    let t = d.theme();
    let u = s.un.lock().unwrap().clone()?;
    let line = |x: String, c: rune::Color| text(x).font(style(d, type_::LABEL)).color(c).wrap_anywhere().shrink();
    let name = u.plan.as_ref().map(|p| p.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| "this app".into());
    let mut c = col().w_full().padding(d.pad()).gap(d.gap()).tile(d)
        .child(text(format!("Uninstall {name}")).font(style(d, type_::TITLE)).color(t.text));
    let close = |label: &str| super::questions::button(d, "un-cancel", label.to_string(), true, |s: &mut State| s.un_close());
    if let Some(b) = u.busy {
        return Some(c.child(line(b.into(), t.text_secondary)));
    }
    if let Some(e) = &u.error { c = c.child(line(e.clone(), d.danger())); }
    // after it ran
    match &u.outcome {
        Some(Outcome::Removed { batch, trashed, deleted, problems, reinstall }) => {
            c = c.child(line(format!("{name} is uninstalled."), t.text));
            for (p, b) in trashed { c = c.child(line(format!("{p}  ·  {}  ·  in the Trash", lifestream::human(*b)), t.text_secondary)); }
            for (p, b) in deleted { c = c.child(line(format!("{p}  ·  {}  ·  deleted", lifestream::human(*b)), t.text_secondary)); }
            for p in problems { c = c.child(line(p.clone(), d.danger())); }
            if !reinstall.is_empty() { c = c.child(line(format!("To get it back: {reinstall}"), t.text_secondary)); }
            let b = batch.clone();
            let mut r = row().gap(d.gap()).child(close("Done"));
            if !trashed.is_empty() { r = r.child(super::questions::button(d, "un-empty", "Empty the Trash for these now".into(), false, move |s: &mut State| s.un_empty_trash(b.clone()))); }
            return Some(c.child(r));
        }
        Some(Outcome::Emptied(n)) => return Some(c.child(line(format!("Deleted {n} items from the Trash for good."), t.text)).child(row().child(close("Done")))),
        Some(Outcome::Handover) => return Some(c.child(line("Steam is asking you to confirm. Hestia touches no game file.".into(), t.text)).child(row().child(close("Done")))),
        Some(Outcome::Failed { kind, message }) => {
            let m = if kind == "cancelled" { "You closed the password prompt, so nothing was removed.".to_string() } else { message.clone() };
            return Some(c.child(line(m, d.danger())).child(row().child(close("Close"))));
        }
        None => {}
    }
    let Some(p) = &u.plan else { return Some(c.child(row().child(close("Close")))) };
    if !p.removable {
        let why = p.refusal.clone().unwrap_or_else(|| "Hestia can't remove this one.".into());
        return Some(c.child(line(why, t.text)).child(row().child(close("Close"))));
    }
    // what goes
    if !p.packages.is_empty() {
        c = c.child(line(if p.packages.len() == 1 { "This program is removed:".into() } else { "These programs are removed:".to_string() }, t.text_secondary));
        for (n, v) in &p.packages { c = c.child(line(format!("{n}  {v}"), t.text)); }
    }
    if let Some(l) = &p.launcher { c = c.child(line(format!("{l} goes to the Trash. The program it starts stays."), t.text)); }
    if p.action == "steam_handover" { c = c.child(line("Steam will ask you to confirm and removes the game itself.".into(), t.text)); }
    if !p.data.is_empty() {
        c = c.child(line("Its folders:".into(), t.text_secondary));
        for x in &p.data {
            let col_ = if x.fate == "keep" { t.text_secondary } else { t.text };
            c = c.child(line(format!("{}  ·  {}  ·  {}{}", x.path, size(x), fate_words(&x.fate, &x.kind), if x.saves { "  ·  may hold saved games" } else { "" }), col_));
        }
    }
    for w in &p.warnings { c = c.child(line(w.clone(), t.text_secondary)); }
    if p.needs_admin { c = c.child(line("Your computer will ask for your administrator password.".into(), t.text_secondary)); }
    if !p.reinstall.is_empty() { c = c.child(line(format!("To get it back: {}", p.reinstall), t.text_secondary)); }
    let id = u.id.clone();
    c = c.child(row().w_full().gap(d.pad()).center_y()
        .child(text("Also remove settings, data and cache".to_string()).font(style(d, type_::BODY)).color(t.text).grow(1.0).shrink().min_w(0.0))
        .child(crate::prefs::on_off(d, "un-full", u.full, move |s: &mut State, on| s.un_plan(id.clone(), on))));
    // Cancel first and primary: it is what Return does. Removing is the red button.
    Some(c.child(row().gap(d.gap())
        .child(close("Cancel"))
        .child(super::questions::danger_button(d, "un-go", format!("Uninstall {name}"), |s: &mut State| s.un_remove()))))
}

#[cfg(test)]
mod tests {
    use super::*;
    const PLAN: &str = r#"{"id":"org.gnome.gedit.desktop","name":"gedit","source":"apt","full":false,"removable":true,"refusal":null,"target":"gedit","action":"apt_remove","packages":[{"name":"gedit","version":"48.1"},{"name":"gedit-common","version":"48.1"}],"data":[{"path":"~/.config/gedit","kind":"config","bytes":102,"size_complete":true,"ticked":true,"fate":"keep","why":"the app's own folder","saves":false}],"launcher":null,"handover":null,"needs_admin":true,"reinstall":"sudo apt install gedit","warnings":[],"digest":"abc"}"#;

    #[test]
    fn a_plan_is_read_whole() {
        let p = parse_plan(PLAN).unwrap();
        assert!(p.removable && p.needs_admin && p.packages.len() == 2 && p.digest == "abc");
        assert_eq!(fate_words(&p.data[0].fate, &p.data[0].kind), "stays");
        let r = parse_plan(r#"{"name":"Files","removable":false,"refusal":"Removing it would take away part of your system","packages":[],"data":[],"warnings":[],"digest":""}"#).unwrap();
        assert!(!r.removable && r.refusal.is_some());
        assert!(parse_plan("nope").is_none());
    }

    #[test]
    fn results_are_read_and_trash_is_never_called_deleted() {
        let r = parse_event(r#"{"event":"removed","name":"Paint","batch":"b1","trashed":[{"path":"~/.config/x","bytes":5}],"deleted":[{"path":"~/.cache/x","bytes":1}],"kept":[],"problems":[],"reinstall":"sudo apt install paint"}"#).unwrap();
        assert!(matches!(&r, Outcome::Removed { trashed, deleted, .. } if trashed.len() == 1 && deleted.len() == 1));
        assert_eq!(fate_words("trash", "config"), "goes to the Trash (you can restore it)");
        assert_eq!(fate_words("delete", "cache"), "deleted for good");
        assert!(matches!(parse_event(r#"{"event":"failed","kind":"changed","message":"m"}"#), Some(Outcome::Failed { kind, .. }) if kind == "changed"));
        assert_eq!(parse_event(r#"{"event":"emptied","count":2,"skipped":[]}"#), Some(Outcome::Emptied(2)));
        assert_eq!(parse_event(r#"{"event":"removing","name":"x"}"#), None);
    }

    #[test]
    fn nothing_removes_without_a_removable_plan_with_a_digest() {
        // un_remove only reads a plan that is removable and has a digest; a refusal has an empty digest
        let r = parse_plan(r#"{"name":"Files","removable":false,"refusal":"no","packages":[],"data":[],"warnings":[],"digest":""}"#).unwrap();
        assert!(!(r.removable && !r.digest.is_empty()));
    }
}
