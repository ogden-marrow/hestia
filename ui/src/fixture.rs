//! Synthetic data for snapshots. `HESTIA_FIXTURE=1 hestia --snap out.png --scene today` renders
//! a believable, generic home (no real names, paths or counts), so snapshot boards can live in the
//! repository and look the same on every machine. Panes that read the live machine (Files, History,
//! Machine, System, Ask) show their empty state in fixture mode, which is itself worth a snapshot.

use super::State;
use lifestream::{By, Record};

fn rec(i: usize, kind: &str, path: &str, hours_ago: i64, status: &str, size: u64) -> Record {
    let seen = chrono::Utc::now() - chrono::Duration::hours(hours_ago);
    Record {
        id: format!("fixture-{i:04}"),
        first_seen: seen.to_rfc3339(),
        mtime: seen.to_rfc3339(),
        kind: kind.to_string(),
        size,
        sources: vec![path.to_string()],
        was: vec![],
        tags: vec![],
        summary: None,
        by: By { tier: "rule".into(), name: "fixture".into(), confidence: 0.9 },
        status: status.to_string(),
        store: None,
        future_at: None,
    }
}

/// The fixture records: filed, waiting and gone, spread over the last few days.
pub fn records(pending_folders: bool) -> Vec<Record> {
    let mut v = Vec::new();
    let mut n = 0;
    let mut add = |kind: &str, path: String, hours: i64, status: &str, size: u64| {
        v.push(rec(n, kind, &path, hours, status, size));
        n += 1;
    };
    for i in 0..48 {
        let (kind, dir, ext) = match i % 4 {
            0 => ("document/finance", "Documents/Taxes", "pdf"),
            1 => ("picture/photo", "Pictures/Camera", "jpg"),
            2 => ("document/manual", "Documents/Manuals", "pdf"),
            _ => ("audio/music", "Music/Albums", "mp3"),
        };
        add(kind, format!("/home/you/{dir}/item-{i}.{ext}"), (i as i64 * 5) % 70, "filed", 120_000 + i as u64 * 3_000);
    }
    for i in 0..5 {
        add("document/finance", format!("/home/you/Documents/Old/gone-{i}.pdf"), 30 + i as i64, "gone", 80_000);
    }
    if pending_folders {
        for i in 0..6 {
            add("unknown/pdf", format!("/home/you/Downloads/Scans/scan-{i}.pdf"), 3, "pending", 410_000);
        }
        for i in 0..4 {
            add("unknown/image", format!("/home/you/Pictures/Trip/IMG_{i:03}.jpg"), 6, "pending", 2_400_000);
        }
        for i in 0..3 {
            add("unknown/doc", format!("/home/you/Desktop/Notes/draft-{i}.txt"), 9, "pending", 12_000);
        }
    }
    v
}

/// A backed-up computer: everything matches the backup except one settings file changed since.
pub fn machine() -> Vec<crate::machine::Cat> {
    use crate::machine::{Cat, Cond, Item};
    let item = |name: &str, cond: Cond| Item { name: name.into(), cond, path: None, diff: vec![] };
    vec![
        Cat { name: "Settings files", items: vec![item("~/.config/terminal/settings.toml", Cond::Changed), item("~/.bashrc", Cond::Same), item("~/.gitconfig", Cond::Same)] },
        Cat { name: "Installed programs", items: vec![item("firefox", Cond::Same), item("gimp", Cond::Same)] },
        Cat { name: "Desktop settings", items: vec![item("Keyboard shortcuts", Cond::Same)] },
    ]
}

/// Synthetic events for snapshots: no real paths or names.
pub fn feed() -> Vec<crate::feedview::Row> {
    use crate::feedview::Row;
    use chrono::{Duration, Local};
    let now = Local::now();
    let row = |ago: i64, kind: &str, actor: &str, summary: &str, reason: &str, count: usize, undo: bool| Row {
        id: format!("e{ago}"), at: now - Duration::minutes(ago), kind: kind.into(), actor: actor.into(), summary: summary.into(), reason: reason.into(), count, undoable: undo, batch: undo.then(|| format!("b{ago}")), doc: None, cursor: String::new(),
    };
    let doc = |ago: i64, name: &str, reason: &str, size: u64, exists: bool| Row {
        id: format!("doc:{name}"), at: now - Duration::minutes(ago), kind: "document".into(), actor: "none".into(), summary: name.into(), reason: reason.into(), count: 1, undoable: false, batch: None,
        doc: Some(crate::feedview::Doc { path: format!("Downloads/{name}"), name: name.into(), size, filed: None, exists }), cursor: String::new(),
    };
    vec![
        doc(3, "lease-renewal.pdf", "arrived in Downloads", 48_213, true),
        doc(9, "boarding-pass.pdf", "filed into Documents/Travel", 120_400, true),
        doc(40, "old-draft.docx", "no longer there", 9_800, false),
        row(12, "backup_saved", "watcher", "Saved 2 changes from this computer", "Settings of Terminal and Desktop changed.", 2, false),
        row(95, "filed", "hestia_rule", "Filed 3 screenshots to Pictures/Screenshots", "Matched your rule: Screenshots go to Pictures/Screenshots.", 3, true),
        row(160, "filed", "model", "Filed lease-renewal.pdf to Documents/Housing", "Both on-device models agreed it is a housing document.", 1, true),
        row(60 * 26, "moved", "you", "You moved notes.txt to Documents", "Moved from the Folders screen.", 1, true),
        row(60 * 27, "backup_failed", "watcher", "The last backup failed: git commit: no identity", "Set your name and email for git, then back up again.", 0, false),
    ]
}

/// What the Tree screen would count in the fixture's folders.
pub fn tree_counts() -> crate::ruletree::Counts {
    let folders = [("Documents", 214), ("Documents/Finance", 96), ("Documents/Finance/Archive", 40), ("Documents/Housing", 12), ("Pictures", 3180), ("Pictures/Screenshots", 57), ("Videos", 0)];
    crate::ruletree::Counts {
        folders: folders.into_iter().map(|(p, n)| (p.to_string(), Some(n))).collect(),
        inboxes: [("Downloads".to_string(), Some(crate::ruletree::Loose { files: 23, folders: 2 }))].into(),
    }
}

/// Synthetic applications for snapshots: no icons from this machine, no real names.
pub fn apps() -> Vec<crate::apps::Item> {
    use crate::apps::{Item, Open, Source};
    let mk = |name: &str, about: &str, group: &'static str, game: bool, source: Source| Item {
        id: name.to_lowercase(), name: name.into(), about: about.into(), group, game, source, open: Open::Steam(1), icon: None, keywords: String::new(), last_played: None,
    };
    vec![
        mk("Calculator", "Do arithmetic", "Utilities", false, Source::Native), mk("Files", "Browse your files", "Utilities", false, Source::Native),
        mk("Firefox", "Browse the web", "Internet", false, Source::Snap), mk("Image Editor", "Edit pictures", "Graphics", false, Source::Flatpak),
        mk("Music Player", "Play your music", "Media", false, Source::Flatpak), mk("Text Editor", "Edit text files", "Office", false, Source::Native),
        mk("Terminal", "Use the command line", "Development", false, Source::Native), mk("Lantern Keep", "Steam game", "Games", true, Source::Steam),
        mk("Orbit Garden", "Steam game", "Games", true, Source::Steam), mk("Chess", "Play chess", "Games", true, Source::Native),
    ]
}

/// Replace everything the live machine would supply with the fixture.
pub fn apply(s: &mut State, pending_folders: bool) {
    s.settings = crate::settings::Settings::default();
    s.settings.welcomed = true;
    s.recs = records(pending_folders);
    s.suggestions.clear();
    s.clips.clear();
    s.apps.clear();
    s.skipped.clear();
    s.repo_dir = std::path::PathBuf::from("/nonexistent/fixture-home"); // never show this machine's repository
    s.account_user = None;
    s.feed = feed();
    s.fixture = true;
    s.backup = crate::backup::Verdict::Safe { when: "12 minutes ago".into() };
    s.restore_check = Some(("Last restore check: passed 3 days ago.".into(), false));
    s.mach = machine();
    // the rules the feed's events speak of, so every screen tells one story
    let folder = |path: &str, kind: &[&str]| lifestream::tree::Folder { path: path.into(), kind: kind.iter().map(|k| k.to_string()).collect(), ..Default::default() };
    // the narrow folders come first: the engine files by the first folder that accepts
    s.tree = lifestream::tree::Tree { inbox: vec!["Downloads".into()], folders: vec![
        folder("Documents/Housing", &["document/housing"]),
        lifestream::tree::Folder { name: Some("(?i)invoice|receipt".into()), by_year: true, ..folder("Documents/Finance", &["document/finance", "document/pdf"]) },
        folder("Documents/Finance/Archive", &[]),
        folder("Documents", &["document"]),
        folder("Pictures/Screenshots", &["image/screenshot"]),
        folder("Pictures", &["image", "picture/photo"]),
        folder("Videos/Screen Recordings", &["video/screen-recording"]),
    ] };
    let left = |p: &str, why: &str, detail: &str, can: bool| crate::backup::Left { path: Some(p.into()), why: why.into(), detail: detail.into(), can_include: can };
    s.left_out = vec![
        left("Videos/holiday.mkv", "too_large", "It is 4.2 GB; the backup keeps files under 100 MB.", true),
        left(".config/app/state.db", "unreadable", "Your user can't read it.", true),
        left(".ssh", "private_by_rule", "Your rules say this place is private.", false),
        left(".config/tool/settings.toml", "withheld_secret_lines", "2 lines looked like a password and were left out; the rest is backed up.", false),
    ];
    s.repo_size = Some(lifestream::reposize::RepoSize { bytes: 440 * 1024 * 1024, budget_bytes: 1024 * 1024 * 1024, percent: 43, largest: vec![] });
    s.uncovered = vec![
        lifestream::coverage::Item { path: ".config/kitty".into(), why: "Your terminal's settings".into(), kind: lifestream::coverage::Kind::AppConfig, safe: true, covered: false },
        lifestream::coverage::Item { path: ".local/share/notes".into(), why: "Notes an app keeps; look inside before adding".into(), kind: lifestream::coverage::Kind::AppConfig, safe: false, covered: false },
    ];
    s.refresh_derived();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_has_no_personal_paths_and_covers_every_status() {
        let r = records(true);
        assert!(r.iter().all(|x| x.sources.iter().all(|p| p.starts_with("/home/you/"))));
        for st in ["filed", "pending", "gone"] {
            assert!(r.iter().any(|x| x.status == st), "{st}");
        }
        assert!(records(false).iter().all(|x| x.status != "pending"));
    }
}
