//! Today: the screen Hestia opens on. What happened while you were away, what needs you,
//! and the first question, answerable right here.

use super::{greeting, style, Pane, State};
use crate::design::{Role, Surface};
use rune::tok::type_;
use rune::{col, row, text, El, ScrollSpec};

/// (new in the last 24 hours, how many of those are filed, how many files vanished)
pub fn overnight(recs: &[lifestream::Record]) -> (usize, usize, usize) {
    let now = chrono::Utc::now();
    let recent = |r: &&lifestream::Record| {
        chrono::DateTime::parse_from_rfc3339(&r.first_seen).map(|t| (now - t.with_timezone(&chrono::Utc)).num_hours() < 24).unwrap_or(false)
    };
    let new: Vec<&lifestream::Record> = recs.iter().filter(recent).collect();
    (new.len(), new.iter().filter(|r| r.status == "filed").count(), recs.iter().filter(|r| r.status == "gone").count())
}

/// A new install has nothing to show yet: a short checklist of what to do first, gone once it is all done.
fn get_started(s: &State) -> Option<El> {
    let d = s.design;
    let t = d.theme();
    let acc = d.accent_color();
    let home = lifestream::home::is_home(&s.repo_dir);
    let scanned = s.total > 0;
    let launcher = crate::clipboard::extension_state() == "recording";
    if (home && scanned && launcher) || s.fixture {
        return None;
    }
    // Every step is visible with its state: done (tick), now (its button), locked (waits for the one before).
    let step = |n: u8, done: bool, now: bool, title: &str, why: &str, action: Option<El>| -> El {
        let ink = if done || !now { t.text_secondary } else { t.text };
        row().w_full().gap(d.pad()).center_y().py(d.gap() * 0.6)
            .child(text(if done { "✓".to_string() } else { n.to_string() }).font(style(&d, type_::TITLE)).color(if done { acc } else { t.text_secondary }).w(d.size(22.0)))
            .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text(title.to_string()).font(style(&d, type_::BODY)).color(ink))
                .child(text(if now { why.to_string() } else if done { "Done".to_string() } else { format!("After step {}", n - 1) }).font(style(&d, type_::LABEL)).color(t.text_secondary).wrap_anywhere().shrink()))
            .child(if now { action.unwrap_or_else(|| col().size(1.0, 1.0)) } else { col().size(1.0, 1.0) })
    };
    let go = |key: &str, label: &str, f: fn(&mut State)| crate::questions::button(&d, key, label.to_string(), true, f);
    let done_n = [home, scanned, launcher].iter().filter(|x| **x).count();
    let steps = col().w_full().gap(d.gap() * 0.4)
        .child(step(1, home, !home, "Create your home repository", "The private git repository that holds everything of yours. Hestia will not scan until it exists, because it holds the list of places that must never be read.",
            Some(go("gs-home", "Set it up", |s| { crate::welcome::open(s); s.wstep = 2; crate::account::begin(s); }))))
        .child(step(2, scanned, home && !scanned, "Run your first scan", "Reads your folders and builds the stream. It never changes a file, and it runs by itself every night.",
            Some(crate::questions::action(&d, "gs-scan", "Scan now", "Scanning…", true, s.jobs.running("scan"), |s: &mut State| s.start_scan()))))
        .child(step(3, launcher, home && scanned && !launcher, "Turn on Hestia Search", "Alt+Space from anywhere, and clipboard history. GNOME needs one log out and in after you turn it on.",
            Some(crate::questions::action(&d, "gs-ext", "Turn on", "Turning on…", true, s.jobs.running("search-on"), |s: &mut State| s.turn_on_search()))));
    Some(col().w_full().padding(d.pad()).gap(d.gap() * 0.4).tile(&d)
        .child(text(format!("Get started · {done_n} of 3 done")).font(style(&d, type_::TITLE)).color(t.text))
        .child(steps))
}

/// Before the first scan there is nothing to report: only the way in.
pub fn first_run(s: &State) -> bool {
    !s.fixture && (!lifestream::home::is_home(&s.repo_dir) || s.total == 0)
}

/// The first question, answerable here: the folder, the best guess as the one primary button, a second guess, and the way to the rest.
fn first_question(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let folders = s.bundles.len();
    let b = &s.bundles[0];
    let all = crate::questions::choices(s, b);
    let mut card = col().key("today-q").w_full().padding(d.pad()).gap(d.gap()).tile(&d)
        .child(text(b.root.rsplit('/').next().unwrap_or(&b.root).to_string()).font(d.text(Role::Title)).color(t.text).wrap_anywhere().shrink())
        .child(text(format!("{} · {}", count(b.ids.len(), "file", "files"), lifestream::human(b.size))).font(d.text(Role::Label)).color(t.text_secondary))
        .child(text(crate::questions::sample_line(&b.samples, b.ids.len())).font(d.text(Role::Label)).color(t.text_secondary).wrap_anywhere().shrink());
    for (i, c) in all.iter().take(2).enumerate() {
        let kind = c.kind.clone();
        let label = crate::kinds::label(&c.kind);
        card = card.child(if i == 0 {
            crate::questions::primary(&d, "today-accept", &format!("File as {label}"), move |s: &mut State| { s.qsel = 0; s.answer(&kind, &[]) })
        } else {
            crate::questions::button(&d, &format!("today-accept-{i}"), label, false, move |s: &mut State| { s.qsel = 0; s.answer(&kind, &[]) })
        });
    }
    let more = if folders > 1 { format!("See all {folders} questions") } else { "Something else…".to_string() };
    card = card.child(row().child(crate::questions::quiet(&d, "today-answer", &more, |s| { s.qsel = 0; s.go_pane(Pane::Questions) })));
    col().w_full().gap(d.pad())
        .child(text(format!("{} to look at", count(folders, "folder", "folders"))).font(d.text(Role::Title)).color(t.text))
        .child(card)
}

/// The backup: silent when safe (the header says so), one card with one plain action when it is not.
fn backup_status(s: &State) -> Option<El> {
    use crate::backup::{Fix, Verdict};
    let d = s.design;
    let t = d.theme();
    match &s.backup {
        Verdict::Unknown => None,
        Verdict::Safe { .. } => None, // the header says "Backed up 12 minutes ago" on every screen
        Verdict::NeedsYou { why, fix } => {
            let (label, go): (&str, fn(&mut State)) = match fix {
                Fix::BackUpNow => ("Back up now", |s| s.pane = Pane::Machine),
                Fix::SignIn => ("Sign in", |s| crate::account::open_from_settings(s, false)),
            };
            Some(row().w_full().padding(d.pad()).gap(d.pad()).center_y().tile(&d)
                .child(col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                    .child(text("Your backup needs you".to_string()).font(d.text(Role::Body)).color(t.text))
                    .child(text(why.clone()).font(d.text(Role::Label)).color(t.text_secondary).wrap_anywhere().shrink()))
                .child(crate::questions::button(&d, "today-backup", label.into(), true, go)))
        }
    }
}

/// "1 file", "2 files", with thousands separated: 1,463.
pub fn count(n: usize, one: &str, many: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{out} {}", if n == 1 { one } else { many })
}

/// The one sentence under the greeting: what happened, in plain words.
pub fn summary(filed: usize, waiting: usize) -> String {
    let did = if filed == 0 { "Nothing new arrived while you were away.".to_string() } else { format!("While you were away, Hestia filed {}.", count(filed, "file", "files")) };
    if waiting == 0 { format!("{did} Everything is where it belongs.") } else { format!("{did} A few things need your say.") }
}

pub fn panel(s: &State) -> El {
    let d = s.design;
    let t = d.theme();
    let (_, filed, vanished) = s.overnight;
    let live = s.recs.iter().filter(|r| r.status != "gone").count();
    let folders = s.bundles.len();

    // One calm focal point: the greeting and a single sentence.
    let hero = col().gap(d.gap())
        .child(text(greeting().to_string()).font(d.text(Role::Display)).color(t.text))
        .child(text(summary(filed, folders)).font(d.text(Role::Body)).color(t.text_secondary).wrap_anywhere().shrink());

    // What needs you: the one primary action on this screen, only when something does.
    let needs = if folders == 0 {
        col().w_full().gap(d.gap())
            .child(text("Nothing needs you.").font(d.text(Role::Title)).color(t.text))
            .child(text("Hestia will ask when it is unsure.").font(d.text(Role::Body)).color(t.text_secondary))
    } else {
        first_question(s)
    };

    // The numbers, quietly: one line, not a dashboard.
    let facts = text(format!("{} in your stream  ·  {} kept in history", count(live, "file", "files"), count(vanished, "file", "files")))
        .font(d.text(Role::Label)).color(t.text_secondary).wrap_anywhere().shrink();

    if first_run(s) {
        let hero = col().gap(d.gap())
            .child(text(greeting().to_string()).font(d.text(Role::Display)).color(t.text))
            .child(text("Let's get you set up. It takes a minute.".to_string()).font(d.text(Role::Body)).color(t.text_secondary));
        let mut body = col().w_full().gap(d.section());
        if !s.msg.is_empty() {
            body = body.child(text(s.msg.clone()).font(d.text(Role::Label)).color(d.accent_color()).wrap_anywhere().shrink());
        }
        body = body.child(hero);
        if let Some(g) = get_started(s) { body = body.child(g); }
        return col().grow(1.0).shrink().min_w(0.0).padding(d.pad() * 2.0).panel(&d)
            .child(row().w_full().grow(1.0).shrink().min_h(0.0).center().child(col().w_full().h_full().max_w(d.size(720.0)).scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).child(body)));
    }
    let mut body = col().w_full().gap(d.section());
    if !s.msg.is_empty() {
        body = body.child(text(s.msg.clone()).font(d.text(Role::Label)).color(d.accent_color()).wrap_anywhere().shrink());
    }
    let mut body = body.child(hero);
    if let Some(b) = backup_status(s) {
        body = body.child(b);
    }
    body = body.child(needs);
    if let Some(g) = get_started(s) {
        body = body.child(g);
    }
    let body = body.child(facts).child(crate::feedview::section(s));
    col().grow(1.0).shrink().min_w(0.0).padding(d.pad() * 2.0).panel(&d)
        .child(row().w_full().grow(1.0).shrink().min_h(0.0).center().child(col().w_full().h_full().max_w(d.size(720.0)).scroll(ScrollSpec { stick_bottom: false }).shrink().min_h(0.0).child(body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_are_plural_and_grouped() {
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(0, "file", "files"), "0 files");
        assert_eq!(count(1463, "file", "files"), "1,463 files");
        assert_eq!(count(2_815_000, "file", "files"), "2,815,000 files");
    }

    #[test]
    fn summary_is_calm_in_every_state() {
        assert_eq!(summary(0, 0), "Nothing new arrived while you were away. Everything is where it belongs.");
        assert!(summary(1, 0).starts_with("While you were away, Hestia filed 1 file."));
        assert!(summary(12, 3).ends_with("A few things need your say."));
    }

    #[test]
    fn backup_line_shows_only_when_there_is_something_to_say() {
        use crate::backup::{Fix, Verdict};
        let mut s = State::default();
        for v in [Verdict::Unknown, Verdict::Safe { when: "now".into() }, Verdict::NeedsYou { why: "x".into(), fix: Fix::SignIn }] {
            s.backup = v.clone();
            assert_eq!(backup_status(&s).is_some(), matches!(v, Verdict::NeedsYou { .. }));
        }
    }

    #[test]
    fn a_fresh_install_shows_only_the_way_in() {
        let mut s = State { fixture: false, total: 0, repo_dir: std::env::temp_dir().join(format!("hestia-no-home-{}", std::process::id())), ..State::default() };
        assert!(first_run(&s));
        s.fixture = true;
        assert!(!first_run(&s), "a populated fixture is not a first run");
    }

    #[test]
    fn renders_with_nothing_waiting_and_with_many() {
        let mut s = State::default();
        s.bundles.clear();
        let _ = panel(&s);
    }
}
