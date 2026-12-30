//! The machine: your whole system's configuration as Hestia captured it (dotfiles, config, packages,
//! GNOME settings), and how it differs from the machine right now. The captured copy lives in
//! `applications/linux/ubuntu/26.10/` of the repo, so every change is also a commit you can open in History.

use super::{style, State};
use crate::design::Surface;
use crate::repo::{DiffLine, Kind};
use rune::tok::{self, type_};
use rune::{col, row, text, El, ScrollSpec, Tx};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cond {
    Same,
    Changed,
    /// captured, but not on this machine now
    Missing,
    /// on this machine, not captured yet
    New,
}

pub struct Item {
    pub name: String,
    pub cond: Cond,
    /// the capture-paths line (config and dotfiles only), so it can be removed
    pub path: Option<String>,
    pub diff: Vec<DiffLine>,
}

pub struct Cat {
    pub name: &'static str,
    pub items: Vec<Item>,
}

impl Cat {
    pub fn drift(&self) -> usize {
        self.items.iter().filter(|i| i.cond != Cond::Same).count()
    }
}

pub fn dir(repo: &Path) -> PathBuf {
    repo.join("applications/linux/ubuntu/26.10")
}

pub fn read_paths(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("capture-paths.txt")).unwrap_or_default().lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().to_string()).filter(|l| !l.is_empty()).collect()
}

/// Where capture.sh stores a path: ~/.config/X in config/X, other files in dotfiles/.
pub fn dest_of(rel: &str) -> String {
    match rel.strip_prefix(".config/") {
        Some(r) => format!("config/{r}"),
        None => format!("dotfiles/{rel}"),
    }
}

/// Paths that must never be captured, however they are added. The list lives in one place: `lifestream::deny`.
pub fn secret_path(rel: &str) -> bool {
    lifestream::deny::capture_refused(rel)
}

/// "~/.vimrc", ".vimrc" or "/home/you/.vimrc" -> ".vimrc", if it is something we may capture.
pub fn normalize(input: &str, home: &Path) -> Result<String, String> {
    let t = input.trim().trim_end_matches('/');
    let rel = t.strip_prefix("~/").map(String::from)
        .or_else(|| Path::new(t).strip_prefix(home).ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| t.trim_start_matches('/').to_string());
    if rel.is_empty() {
        return Err("type a path under your home folder, like ~/.vimrc".into());
    }
    if secret_path(&rel) {
        return Err(format!("~/{rel} is, or contains, something private, so it is never captured. Add the specific file you want instead"));
    }
    if !home.join(&rel).exists() {
        return Err(format!("~/{rel} does not exist"));
    }
    Ok(rel)
}

pub fn add_path(dir: &Path, rel: &str) -> std::io::Result<()> {
    let mut text = std::fs::read_to_string(dir.join("capture-paths.txt")).unwrap_or_default();
    if !text.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&format!("~/{rel}\n"));
    std::fs::write(dir.join("capture-paths.txt"), text)
}

pub fn remove_path(dir: &Path, line: &str) -> std::io::Result<()> {
    let text = std::fs::read_to_string(dir.join("capture-paths.txt"))?;
    let kept: Vec<&str> = text.lines().filter(|l| l.split('#').next().unwrap_or("").trim() != line).collect();
    std::fs::write(dir.join("capture-paths.txt"), kept.join("\n") + "\n")
}

fn out(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd).args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

fn lines(s: &str) -> BTreeSet<String> {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// `diff -u` text as numbered-free lines (file headers become hunk lines), capped.
pub fn parse_unified(text: &str, cap: usize) -> Vec<DiffLine> {
    text.lines().take(cap).map(|l| {
        let (kind, body) = if l.starts_with("+++") || l.starts_with("---") || l.starts_with("@@") || l.starts_with("diff ") || l.starts_with("Only in") {
            (Kind::Hunk, l)
        } else if let Some(r) = l.strip_prefix('+') {
            (Kind::Add, r)
        } else if let Some(r) = l.strip_prefix('-') {
            (Kind::Del, r)
        } else {
            (Kind::Ctx, l.strip_prefix(' ').unwrap_or(l))
        };
        DiffLine { kind, old: None, new: None, text: body.to_string() }
    }).collect()
}

fn compare_set(name: &'static str, captured: BTreeSet<String>, live: BTreeSet<String>, show_new: bool) -> Cat {
    let mut items: Vec<Item> = Vec::new();
    for n in live.difference(&captured).filter(|_| show_new) {
        items.push(Item { name: n.clone(), cond: Cond::New, path: None, diff: vec![] });
    }
    for n in captured.difference(&live) {
        items.push(Item { name: n.clone(), cond: Cond::Missing, path: None, diff: vec![] });
    }
    for n in captured.intersection(&live) {
        items.push(Item { name: n.clone(), cond: Cond::Same, path: None, diff: vec![] });
    }
    Cat { name, items }
}

/// Compare the captured copy with the live machine. Read-only.
pub fn scan(dir: &Path, home: &Path) -> Vec<Cat> {
    let mut files = Cat { name: "Settings files", items: vec![] };
    for p in read_paths(dir) {
        let Some(rel) = p.strip_prefix("~/") else { continue };
        let (captured, live) = (dir.join(dest_of(rel)), home.join(rel));
        let (cond, diff) = if !live.exists() {
            (Cond::Missing, vec![])
        } else if !captured.exists() {
            (Cond::New, vec![])
        } else {
            let d = out("diff", &["-ru", &captured.to_string_lossy(), &live.to_string_lossy()]);
            if d.is_empty() { (Cond::Same, vec![]) } else { (Cond::Changed, parse_unified(&d, 400)) }
        };
        files.items.push(Item { name: p.clone(), cond, path: Some(p), diff });
    }
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    let first = |s: &str| lines(&s.lines().map(|l| l.split_whitespace().next().unwrap_or("").to_string()).collect::<Vec<_>>().join("\n"));
    let packages = compare_set("Installed programs", lines(&read("apt-manual.txt")), lines(&out("apt-mark", &["showmanual"])), true);
    let snaps = compare_set("Programs from Snap Store", first(&read("snap.txt")), first(&out("snap", &["list"]).lines().skip(1).collect::<Vec<_>>().join("\n")), false);
    let flatpaks = compare_set("Programs from Flathub", first(&read("flatpak.txt")), lines(&out("flatpak", &["list", "--app", "--columns=application"])), true);
    let live_dconf = out("dconf", &["dump", "/"]);
    let captured_dconf = read("dconf.ini");
    let gnome_diff = if live_dconf == captured_dconf { String::new() } else {
        let tmp = std::env::temp_dir().join(format!("hestia-dconf-{}", std::process::id()));
        let _ = std::fs::write(&tmp, &live_dconf);
        let d = out("diff", &["-u", &dir.join("dconf.ini").to_string_lossy(), &tmp.to_string_lossy()]);
        let _ = std::fs::remove_file(&tmp);
        d
    };
    let gnome = Cat { name: "Desktop settings", items: vec![Item {
        name: "Desktop settings (dconf)".into(),
        cond: if gnome_diff.is_empty() { Cond::Same } else { Cond::Changed },
        path: None, diff: parse_unified(&gnome_diff, 400),
    }] };
    let mut cats = vec![files, packages, snaps, flatpaks, gnome];
    for c in &mut cats {
        c.items.sort_by_key(|i| (i.cond == Cond::Same, i.name.clone()));
    }
    cats
}

fn say(c: Cond) -> &'static str {
    match c {
        Cond::Same => "matches your last backup",
        Cond::Changed => "changed since your last backup",
        Cond::Missing => "in your backup, not on this computer now",
        Cond::New => "on this computer, not in your backup yet",
    }
}

/// The watcher's script beside this program. The program path is the resolved one, so an installed copy is in
/// `<prefix>/lib/hestia/builds/<build>/bin` with its scripts in `<build>/libexec`; a flat prefix keeps them in `libexec/hestia`.
fn watch_script(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let root = exe.parent()?.parent()?;
    ["libexec/watch.sh", "libexec/hestia/watch.sh"].iter().map(|p| root.join(p)).find(|p| p.is_file())
}

impl State {
    pub(crate) fn reload_machine(&mut self) {
        self.mach = if self.fixture { crate::fixture::machine() } else { scan(&dir(&self.repo_dir), &super::files::home()) };
        self.mcat = self.mcat.min(self.mach.len()); // the last place is Left out
        self.mit = self.mit.min(self.mach.get(self.mcat).map(|c| c.items.len().saturating_sub(1)).unwrap_or(0));
    }
    /// "Capture now" is the same thing the watcher does, started by hand: capture, then commit each kind of change.
    fn capture_now(&mut self) {
        let Some(script) = std::env::current_exe().ok().and_then(|e| watch_script(&e)) else {
            self.msg = "the capture script is not installed: run Hestia's install.sh again".into();
            return;
        };
        let repo = self.repo_dir.clone();
        self.msg = "capturing this machine…".into();
        self.jobs.start("capture", Some(|s: &mut State| s.reload_machine()),
            move || super::jobs::run(Command::new("bash").arg(&script).arg(&repo).env("HESTIA_NOW", "1"), "the capture").map(|_| "captured. Saves shows what changed".to_string()));
    }
    /// Add a suggested place through the same add-path flow as typing it.
    pub(crate) fn add_covered(&mut self, rel: &str) {
        let d = dir(&self.repo_dir);
        match add_path(&d, rel) {
            Ok(()) => {
                self.uncovered.retain(|i| i.path != rel);
                self.msg = format!("~/{rel} added. Back up now to copy it.");
                self.reload_machine();
            }
            Err(e) => self.msg = format!("Couldn't add ~/{rel}: {e}"),
        }
    }
    fn add_capture(&mut self) {
        let d = dir(&self.repo_dir);
        match normalize(&self.f_cap.text, &super::files::home()) {
            Ok(rel) if read_paths(&d).contains(&format!("~/{rel}")) => self.msg = format!("~/{rel} is already captured"),
            Ok(rel) => match add_path(&d, &rel) {
                Ok(()) => {
                    self.f_cap.clear();
                    self.msg = format!("~/{rel} added. Run Capture now to copy it.");
                    self.reload_machine();
                }
                Err(e) => self.msg = format!("could not save: {e}"),
            },
            Err(e) => self.msg = e,
        }
    }
    fn remove_capture(&mut self, line: String) {
        let _ = remove_path(&dir(&self.repo_dir), &line);
        self.msg = format!("{line} will no longer be captured");
        self.reload_machine();
    }
}

/// "3 things on this computer have changed since your last backup (Settings files: 2, ...). Nothing is wrong: Back up now saves them."
pub fn differs_line(drifting: &[(&str, usize)]) -> String {
    let total: usize = drifting.iter().map(|(_, n)| n).sum();
    if total == 0 {
        return "Everything on this computer is saved. Nothing differs from your last backup.".to_string();
    }
    format!("{} changed since your last backup. Back up now saves {}.", crate::today::count(total, "thing has", "things have"), if total == 1 { "it" } else { "them" })
}

pub fn panels(s: &State) -> Vec<El> {
    let d = s.design;
    let t = d.theme();
    let acc = d.accent_color();
    let scroll = || ScrollSpec { stick_bottom: false };

    let mut cats = col().w_full().gap(2.0).role("list").focus_group();
    for (i, c) in s.mach.iter().enumerate() {
        let on = i == s.mcat;
        let drift = c.drift();
        cats = cats.child(
            row().key(format!("mcat-{i}")).label(c.name.to_string()).focusable(true).h(d.row_h()).px(d.item_px()).gap(d.gap()).center_y().radius(d.r(tok::radius::SM))
                .fill(if on { d.select() } else { rune::Color::TRANSPARENT })
                .on_press(move |s: &mut State| { s.mcat = i; s.mit = 0 })
                .child(text(c.name.to_string()).font(style(&d, type_::LABEL)).color(t.text).grow(1.0).shrink().min_w(0.0).truncate())
                .child(text(if drift > 0 { format!("{drift} changed") } else { "Up to date".into() }).font(style(&d, type_::LABEL)).color(t.text_secondary)),
        );
    }
    // what was left out is its own place in the list, not a section under whichever category is chosen
    let out_idx = s.mach.len();
    let on_out = s.mcat == out_idx;
    cats = cats.child(
        row().key("mcat-left-out").label("Left out").focusable(true).h(d.row_h()).px(d.item_px()).gap(d.gap()).center_y().radius(d.r(tok::radius::SM))
            .fill(if on_out { d.select() } else { rune::Color::TRANSPARENT })
            .on_press(move |s: &mut State| { s.mcat = out_idx; s.mit = 0 })
            .child(text("Left out".to_string()).font(style(&d, type_::LABEL)).color(t.text).grow(1.0).shrink().min_w(0.0).truncate())
            .child(text(if s.left_out.len() + s.uncovered.len() == 0 { "None".to_string() } else { (s.left_out.len() + s.uncovered.len()).to_string() }).font(style(&d, type_::LABEL)).color(t.text_secondary)),
    );
    let left = col().w(d.size(240.0)).padding(d.gap()).gap(d.gap()).side(&d)
        // no title here: the tab above already says Backup
        .child(cats);

    let cat = s.mach.get(s.mcat);
    let mut list = col().w_full().gap(1.0).role("list").focus_group();
    if let Some(c) = cat {
        for (i, it) in c.items.iter().enumerate() {
            let on = i == s.mit;
            list = list.child(
                row().key(format!("mitem-{i}")).label(it.name.clone()).focusable(true).h(d.row_h()).px(d.item_px()).gap(d.pad()).center_y().radius(d.r(tok::radius::SM))
                    .fill(if on { d.select() } else { rune::Color::TRANSPARENT })
                    .on_press(move |s: &mut State| { s.mit = i; s.msg.clear() })
                    .child(text(it.name.clone()).font(style(&d, type_::BODY)).color(t.text).grow(1.0).shrink().min_w(0.0).truncate())
                    .child(text(match it.cond { Cond::Same => "", Cond::Changed => "changed", Cond::Missing => "missing", Cond::New => "new" }.to_string())
                        .font(style(&d, type_::LABEL)).color(t.text_secondary)),
            );
        }
    }
    if cat.map(|c| c.items.is_empty()).unwrap_or(true) && s.mcat != s.mach.len() {
        list = list.child(text("Nothing here yet. Add a file or folder below, or back up now.").font(style(&d, type_::LABEL)).color(t.text_secondary).px(d.item_px()).py(d.gap()).wrap_anywhere().shrink());
    }
    // what "differs" means, in words: how this computer has moved on since the last backup, and the one button that fixes it
    let drifting: Vec<(&str, usize)> = s.mach.iter().map(|c| (c.name, c.drift())).filter(|(_, n)| *n > 0).collect();
    let says = if !s.msg.is_empty() { s.msg.clone() } else if on_out {
        "What the backup skipped, and why. Nothing here is lost by accident: each item says what to do, if anything.".to_string()
    } else {
        differs_line(&drifting)
    };
    let mut middle = col().grow(1.0).shrink().min_w(d.size(270.0)).padding(d.gap()).gap(d.gap()).panel(&d)
;
    if !on_out {
        // the one place to back up: primary only when something has changed
        middle = middle.child(row().w_full().gap(d.gap()).center_y().px(d.item_px())
            .child(super::questions::action(&d, "m-capture", "Back up now", "Backing up…", !drifting.is_empty(), s.jobs.running("capture"), |s: &mut State| s.capture_now()))
            .child(super::questions::quiet(&d, "m-refresh", "Check again", |s: &mut State| s.reload_machine())));
    }
    let middle = middle
        .children(s.restore_check.as_ref().map(|(line, bad)| text(line.clone()).font(style(&d, type_::LABEL)).color(if *bad { d.danger() } else { t.text_secondary }).px(d.item_px()).wrap_anywhere().shrink()))
        .children(s.repo_size.as_ref().filter(|_| !on_out).map(|r| text(crate::backup::size_line(r)).font(style(&d, type_::LABEL)).color(if r.percent >= 80 { d.danger() } else { t.text_secondary }).px(d.item_px()).wrap_anywhere().shrink()))
        .children(s.repo_size.as_ref().filter(|r| !on_out && r.percent >= 80).map(|r| {
            let mut big = col().w_full().gap(2.0).px(d.item_px()).child(text("The biggest files in it:".to_string()).font(style(&d, type_::LABEL)).color(t.text_secondary));
            for (path, bytes) in r.largest.iter().take(5) {
                big = big.child(text(format!("~/{path}  ·  {}", lifestream::human(*bytes))).font(style(&d, type_::MONO_CAPTION)).color(t.text).wrap_anywhere().shrink());
            }
            big
        }))
        .child(text(says).font(style(&d, type_::LABEL)).color(t.text_secondary).px(d.item_px()).wrap_anywhere().shrink());

    let mut body = col().w_full().shrink().min_w(0.0).gap(d.pad()).px(d.item_px());
    if let Some(it) = cat.and_then(|c| c.items.get(s.mit)) {
        body = body.child(col().w_full().gap(4.0)
            .child(text(it.name.clone()).font(style(&d, type_::TITLE)).color(t.text).wrap_anywhere().shrink())
            .child(text(say(it.cond)).font(style(&d, type_::LABEL)).color(if it.cond == Cond::Same { t.text_secondary } else { acc })));
        if !it.diff.is_empty() {
            let (add_bg, del_bg) = (rune::oklcha(0.72, 0.15, 150.0, 0.17), rune::oklcha(0.62, 0.2, 25.0, 0.17));
            let mut lines = col().w_full();
            for l in &it.diff {
                let (bg, fg) = match l.kind { Kind::Add => (add_bg, t.text), Kind::Del => (del_bg, t.text), Kind::Hunk => (t.control_track, acc), Kind::Ctx => (rune::Color::TRANSPARENT, t.text_secondary) };
                lines = lines.child(row().w_full().px(d.gap()).fill(bg)
                    .child(text(l.text.clone()).font(style(&d, type_::MONO_CAPTION)).color(fg).grow(1.0).shrink().min_w(0.0).wrap_anywhere()));
            }
            body = body.child(col().w_full().gap(d.gap()).child(text("What changed since your backup").font(style(&d, type_::SECTION)).color(t.text_secondary)).child(lines));
        }
        if let Some(p) = it.path.clone() {
            body = body.child(super::questions::danger_button(&d, "m-remove", "Stop backing this up".into(), move |s: &mut State| s.remove_capture(p.clone())));
        }
    }
    if s.mcat == 0 {
        body = body.child(col().w_full().gap(d.gap())
            .child(text("Add to your backup").font(style(&d, type_::SECTION)).color(t.text_secondary).wrap_anywhere().shrink())
            .child(super::field(&d, "f-cap", &s.f_cap, "A path, like ~/.config/kitty", |s: &mut State| &mut s.f_cap).on_submit(|s: &mut State, _: &mut Tx| s.add_capture()))
            .child(text("For your safety, Hestia never copies anything that looks like a password, a key, or private browser or mail data.").font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()));
    }
    // what the backup left out, and why: read-only, with what to do only where it can be included
    let mut outside = col().w_full().gap(d.gap());
    if s.left_out.is_empty() {
        outside = outside.child(heading_line(&d, "Nothing was left out of the backup.".to_string()));
    }
    let mut grouped: Vec<&str> = vec![];
    for (title, whys) in crate::backup::GROUPS {
        let these: Vec<&crate::backup::Left> = s.left_out.iter().filter(|l| whys.contains(&l.why.as_str())).collect();
        grouped.extend(whys.iter().copied());
        if these.is_empty() { continue }
        outside = outside.child(text(format!("{title} ({})", these.len())).font(style(&d, type_::SECTION)).color(t.text_secondary).pt(d.gap()));
        for l in these.into_iter().take(20) {
            let mut item = col().w_full().gap(2.0)
                .child(text(l.path.clone().map(|p| format!("~/{p}")).unwrap_or_else(|| "A file that can't be shown safely".into())).font(style(&d, type_::BODY)).color(t.text).wrap_anywhere().shrink())
                .child(text(l.detail.clone()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
            if let Some(fix) = crate::backup::fix_for(l) {
                item = item.child(text(fix.to_string()).font(style(&d, type_::LABEL)).color(t.text).wrap_anywhere().shrink());
            }
            outside = outside.child(item);
        }
    }
    for l in s.left_out.iter().filter(|l| !grouped.contains(&l.why.as_str())).take(20) {
        outside = outside.child(text(l.detail.clone()).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink());
    }
    // what matters on this computer and is not in the backup yet; one click adds it, only where the engine says it is safe
    let mut missing = col().w_full().gap(d.gap());
    if !s.uncovered.is_empty() {
        missing = missing.child(heading_line(&d, format!("Not backed up yet: {}", crate::today::count(s.uncovered.len(), "place", "places"))));
        for (i, it) in s.uncovered.iter().take(30).enumerate() {
            let rel = it.path.clone();
            let mut line = row().w_full().gap(d.pad()).center_y()
                .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                    .child(text(format!("~/{}", it.path)).font(style(&d, type_::BODY)).color(t.text).wrap_anywhere().shrink())
                    .child(text(if it.safe { it.why.clone() } else { format!("{} Look inside before adding.", it.why) }).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()));
            if it.safe {
                line = line.child(super::questions::button(&d, &format!("cov-add-{i}"), "Add".into(), false, move |s: &mut State| s.add_covered(&rel)));
            }
            missing = missing.child(line);
        }
    }
    let body = if on_out { col().w_full().gap(d.pad()).px(d.item_px()).child(missing).child(outside) } else { body };

    // two panes: the categories, and one column with the list, what changed in the chosen item, and the add box
    let right = middle.child(col().w_full().scroll(scroll()).shrink().min_h(0.0).grow(1.0).gap(d.pad()).child(list).child(body));
    vec![left, right]
}

fn heading_line(d: &crate::design::Design, s: String) -> El {
    text(s).font(style(d, type_::TITLE)).color(d.theme().text).pt(d.pad())
}

#[cfg(test)]
mod differs_tests {
    use super::*;

    #[test]
    fn differs_says_what_it_means() {
        assert!(differs_line(&[]).contains("Nothing differs"));
        let l = differs_line(&[("Settings files", 2), ("Desktop settings", 1)]);
        assert!(l.starts_with("3 things have changed since your last backup. Back up now saves them"), "{l}");
        assert!(differs_line(&[("Settings files", 1)]).starts_with("1 thing has changed"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_refused_and_paths_normalised() {
        let home = Path::new("/home/u");
        for bad in [".ssh/id_rsa", ".gnupg", ".config/gh/hosts.yml", "notes/my password.txt", ".config/Claude/x", "a/../b"] {
            assert!(secret_path(bad), "{bad}");
        }
        assert!(!secret_path(".vimrc") && !secret_path(".config/kitty"));
        assert_eq!(dest_of(".config/htop"), "config/htop");
        assert_eq!(dest_of(".bashrc"), "dotfiles/.bashrc");
        assert!(normalize("~/.ssh", home).is_err());
        assert!(normalize("", home).is_err());
        // parents that would carry secrets along are refused too (#170): the one list is lifestream::deny
        for parent in ["~/.config", "~/.docker", "~/.local/share", "~/"] {
            assert!(normalize(parent, home).is_err(), "{parent}");
        }
    }

    #[test]
    fn unified_diffs_are_coloured_by_kind() {
        let d = parse_unified("--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n same\n", 50);
        let kinds: Vec<Kind> = d.iter().map(|l| l.kind).collect();
        assert_eq!(kinds, vec![Kind::Hunk, Kind::Hunk, Kind::Hunk, Kind::Del, Kind::Add, Kind::Ctx]);
    }

    #[test]
    fn sets_compare_into_new_missing_and_same() {
        let a: BTreeSet<String> = ["x", "y"].map(String::from).into();
        let b: BTreeSet<String> = ["y", "z"].map(String::from).into();
        let c = compare_set("t", a, b, true);
        let conds: Vec<(String, Cond)> = c.items.iter().map(|i| (i.name.clone(), i.cond)).collect();
        assert_eq!(conds, vec![("z".into(), Cond::New), ("x".into(), Cond::Missing), ("y".into(), Cond::Same)]);
    }
}


#[cfg(test)]
mod script_tests {
    #[test]
    fn the_watcher_script_is_found_in_an_installed_build_and_in_a_flat_prefix() {
        let t = std::env::temp_dir().join(format!("hestia-watch-script-{}", std::process::id()));
        for (bin, script) in [("lib/hestia/builds/b1/bin/hestia", "lib/hestia/builds/b1/libexec/watch.sh"), ("flat/bin/hestia", "flat/libexec/hestia/watch.sh")] {
            assert_eq!(super::watch_script(&t.join(bin)), None);
            std::fs::create_dir_all(t.join(script).parent().unwrap()).unwrap();
            std::fs::write(t.join(script), "").unwrap();
            assert_eq!(super::watch_script(&t.join(bin)), Some(t.join(script)));
        }
        std::fs::remove_dir_all(&t).unwrap();
    }
}
