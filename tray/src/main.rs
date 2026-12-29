//! Menu bar icon: how many files need you, a click to open the screen, a scan-now item. When the backup needs you
//! (`lifestream backup-state`: failing or stale) the flame turns warm orange and the tooltip says why in plain words.
//! Refreshes every minute from the stream and the watcher's files. It is also the always-on backup check (#252): every minute
//! it asks the engine's one notifier (`lifestream::backup::check`), so a stopped or dead watcher timer still raises its one
//! notification; the engine's lock and `notified.json` keep the tray and the watcher from both telling the same problem.

use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem};
use lifestream::{load_all, stream_dir};
use std::process::Command;
use std::time::Duration;

struct Tray {
    needs: usize,
    folders: usize,
    total: usize,
    backup: Option<String>, // the plain sentence when the backup needs you, else None
}

/// Background services have no ~/.local/bin on PATH, so name our own programs by full path.
fn spawn(bin: &str, args: &[&str]) {
    let home = std::env::var("HOME").unwrap_or_default();
    let installed = format!("{home}/.local/bin/{bin}");
    let program = if std::path::Path::new(&installed).exists() { installed } else { bin.to_string() };
    let _ = Command::new(program).args(args).spawn();
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "hestia".into()
    }
    /// The icon drawn into the tray itself, so it shows even when the desktop's icon cache is stale.
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        // a one-colour pixel flame at 1x, 2x and 3x (the shell picks the closest). It never animates: each new
        // picture is decoded on GNOME Shell's one thread, and a steady stream of them stalled the whole desktop.
        macro_rules! flame {
            ($n:literal) => {
                ksni::Icon { width: $n, height: $n, data: include_bytes!(concat!("../icons/flame-", $n, ".argb")).to_vec() }
            };
        }
        let icons = vec![flame!(16), flame!(32), flame!(48)];
        if self.backup.is_some() { icons.into_iter().map(warm).collect() } else { icons }
    }
    fn title(&self) -> String {
        match self.backup {
            Some(_) => "Hestia: your backup needs you".into(),
            None => format!("Hestia: {} need you", self.needs),
        }
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: self.title(), description: self.backup.clone().unwrap_or_default(), ..Default::default() }
    }
    fn icon_name(&self) -> String {
        String::new() // the picture below is drawn into the item, so no theme lookup is involved
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        spawn("hestia", &[]);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: String, f: fn(&mut Self)| -> MenuItem<Self> {
            StandardItem { label, activate: Box::new(f), ..Default::default() }.into()
        };
        let mut menu: Vec<MenuItem<Self>> = vec![];
        if let Some(why) = &self.backup {
            menu.push(StandardItem { label: "Your backup needs you".into(), enabled: false, ..Default::default() }.into());
            menu.push(StandardItem { label: why.clone(), enabled: false, ..Default::default() }.into());
            menu.push(MenuItem::Separator);
        }
        menu.extend([
            StandardItem { label: format!("{} need you · {} files", self.needs, self.total), enabled: false, ..Default::default() }.into(),
            MenuItem::Separator,
            item("Search…".into(), |_| spawn("gdbus", &["call", "--session", "--dest", "org.gnome.Shell", "--object-path", "/app/hestia/Launcher", "--method", "app.hestia.Launcher.Toggle"])),
            item(format!("Answer the questions ({})", self.folders), |_| spawn("hestia", &["--questions"])),
            item("Open Hestia".into(), |_| spawn("hestia", &[])),
            item("Scan now".into(), |_| spawn("systemctl", &["--user", "start", "lifestream-nightly.service"])),
            MenuItem::Separator,
            item("Quit".into(), |_| std::process::exit(0)),
        ]);
        menu
    }
}

/// The flame in the one warm colour that means "this needs you" (every drawn pixel keeps its alpha).
fn warm(mut icon: ksni::Icon) -> ksni::Icon {
    for px in icon.data.as_chunks_mut::<4>().0 {
        if px[0] != 0 {
            *px = [px[0], 0xF0, 0x6A, 0x3C];
        }
    }
    icon
}

fn counts() -> (usize, usize, usize) {
    let recs = stream_dir(None).and_then(|d| load_all(&d)).unwrap_or_default();
    let live = recs.iter().filter(|r| r.status != "gone");
    (recs.iter().filter(|r| r.status == "pending").count(), lifestream::bundle::bundles(&recs).len(), live.count())
}

/// How often the counts and the backup state are read again.
const REFRESH: Duration = Duration::from_secs(60);

fn main() {
    let (needs, folders, total) = counts();
    // the backup check (and its one notification, if due) runs before the bus is reached: a missing bus must not stop it (#252)
    let mut backup = lifestream::backup::check();
    // No tray host (the AppIndicator extension is off, or the shell is still starting) is not an error: stay on the bus
    // and the icon appears when a host does (#354). Only a bus that cannot be used exits non-zero, for systemd to retry.
    let handle = Tray { needs, folders, total, backup: backup.clone() }.assume_sni_available(true).spawn().unwrap_or_else(|e| {
        eprintln!("hestia-tray: cannot show the icon: {e}");
        std::process::exit(1)
    });
    let mut stats = (needs, folders, total);
    loop {
        std::thread::sleep(REFRESH);
        let (new_stats, new_backup) = (counts(), lifestream::backup::check());
        // the shell redraws the item on every update, so only send one when something shown has changed
        if new_stats == stats && new_backup == backup {
            continue;
        }
        (stats, backup) = (new_stats, new_backup);
        if handle.update(|t| { t.needs = stats.0; t.folders = stats.1; t.total = stats.2; t.backup = backup.clone(); }).is_none() {
            std::process::exit(1); // the tray service went away: exit non-zero so systemd restarts us
        }
    }
}
