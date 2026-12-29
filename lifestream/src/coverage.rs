//! Backup coverage (#228): what matters on THIS computer and is not in the capture list. The one reader
//! (`lifestream coverage`); `backup-state` counts the same list as `coverage.missing`.
//!
//! Read-only. It reads the current capture list (`capture-paths.txt` of this machine's folder in the home repository),
//! looks at which well-known places exist on this computer (file names, folder listings and sizes: never a file's
//! contents), and says which are not captured. It never writes the list: adding stays the existing add-path flow.
//!
//! What it may suggest is decided here, in ONE table (`TABLE`, below) plus the deny-list: a place the deny-list refuses
//! (`deny::capture_refused`) is never named, so a key, token, browser profile or credential file can not appear. A listed
//! folder that holds a file the deny-list refuses is still shown, with `safe:false`: add it only after looking inside.
//! Everything read is capped (entries, depth, bytes), nothing is followed out of the home folder, and an unreadable
//! folder is skipped, as if it did not exist.

use anyhow::Result;
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

/// What a suggestion is about; the app groups by it.
#[derive(Serialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Shell,
    Git,
    AppConfig,
    Desktop,
    Packages,
    Games,
}

/// One line of the output: something that matters, is on this computer, and is not captured.
#[derive(Serialize, Debug, PartialEq)]
pub struct Item {
    /// relative to the home folder
    pub path: String,
    /// one plain sentence
    pub why: String,
    pub kind: Kind,
    /// false when the deny-list refuses something inside it: look before adding
    pub safe: bool,
    /// always false here (only what is missing is listed); present so a line reads on its own
    pub covered: bool,
}

pub struct Report {
    pub items: Vec<Item>,
    pub covered: usize,
}

/// When a table entry applies.
#[derive(Clone, Copy, PartialEq)]
enum Needs {
    /// whenever it exists
    Nothing,
    /// only when this program is installed (a desktop entry or a program of this name)
    App(&'static str),
}

struct Entry {
    path: &'static str,
    why: &'static str,
    kind: Kind,
    needs: Needs,
}

const fn e(path: &'static str, why: &'static str, kind: Kind, needs: Needs) -> Entry {
    Entry { path, why, kind, needs }
}

use Kind::*;
use Needs::{App, Nothing};

/// THE table of well-known places that matter. New places are added here and nowhere else.
const TABLE: &[Entry] = &[
    e(".bashrc", "your shell settings", Shell, Nothing),
    e(".bash_aliases", "your shell shortcuts", Shell, Nothing),
    e(".profile", "your sign-in shell settings", Shell, Nothing),
    e(".zshrc", "your zsh shell settings", Shell, App("zsh")),
    e(".zprofile", "your zsh sign-in settings", Shell, App("zsh")),
    e(".zshenv", "your zsh environment settings", Shell, App("zsh")),
    e(".gitconfig", "your git name, email and shortcuts", Git, Nothing),
    e(".config/git", "your git settings and global ignore list", Git, Nothing),
    e(".config/mpv", "your mpv video player settings", AppConfig, App("mpv")),
    e(".config/nvim", "your Neovim settings", AppConfig, App("nvim")),
    e(".config/kitty", "your kitty terminal settings", AppConfig, App("kitty")),
    e(".config/alacritty", "your Alacritty terminal settings", AppConfig, App("alacritty")),
    e(".config/wezterm", "your WezTerm terminal settings", AppConfig, App("wezterm")),
    e(".tmux.conf", "your tmux settings", AppConfig, App("tmux")),
    e(".config/tmux", "your tmux settings", AppConfig, App("tmux")),
    e(".config/fish", "your fish shell settings", AppConfig, App("fish")),
    e(".config/htop", "your htop settings", AppConfig, App("htop")),
    e(".config/btop", "your btop settings", AppConfig, App("btop")),
    e(".config/helix", "your Helix editor settings", AppConfig, App("hx")),
    e(".config/zathura", "your zathura document viewer settings", AppConfig, App("zathura")),
    e(".config/rofi", "your rofi launcher settings", AppConfig, App("rofi")),
    e(".config/ranger", "your ranger file manager settings", AppConfig, App("ranger")),
    e(".local/share/fonts", "the fonts you installed yourself", Desktop, Nothing),
    e(".fonts", "the fonts you installed yourself", Desktop, Nothing),
    e(".themes", "the desktop themes you installed yourself", Desktop, Nothing),
    e(".local/share/themes", "the desktop themes you installed yourself", Desktop, Nothing),
    e(".icons", "the icon themes you installed yourself", Desktop, Nothing),
    e(".local/share/icons", "the icon themes you installed yourself", Desktop, Nothing),
    e(".local/share/Steam/steamapps/libraryfolders.vdf", "the list of your Steam game libraries", Games, Nothing),
    e(".steam/steam/steamapps/libraryfolders.vdf", "the list of your Steam game libraries", Games, Nothing),
    e("snap/steam/common/.local/share/Steam/steamapps/libraryfolders.vdf", "the list of your Steam game libraries", Games, Nothing),
];

/// Captured by `capture.sh` itself on every run, whatever the list says (not home paths): counted as covered when this
/// computer has a program that makes them (GNOME settings via dconf, the installed package list via apt/dpkg or dnf).
const ALWAYS: &[(&[&str], Kind)] = &[(&["dconf"], Desktop), (&["dpkg", "dnf"], Packages)];

/// (a place, the place it duplicates): the first that exists is the one looked at.
const SAME_AS_ABOVE: &[(&str, &str)] = &[
    (".fonts", ".local/share/fonts"),
    (".themes", ".local/share/themes"),
    (".icons", ".local/share/icons"),
    (".steam/steam/steamapps/libraryfolders.vdf", ".local/share/Steam/steamapps/libraryfolders.vdf"),
    ("snap/steam/common/.local/share/Steam/steamapps/libraryfolders.vdf", ".local/share/Steam/steamapps/libraryfolders.vdf"),
];

const LIST_CAP: u64 = 1024 * 1024;
const WALK_ENTRIES: usize = 2000;
const WALK_DEPTH: usize = 4;
/// A folder bigger than this is not suggested (the repository is not a place for a font collection).
const SUGGEST_BYTES: u64 = 50 * 1024 * 1024;
const DESKTOP_CAP: usize = 20_000;

/// Where this computer is: its home folder, which OS folder of the home repository it captures into, and how programs are found.
pub struct Where {
    pub home: PathBuf,
    /// `ID` and `VERSION_ID` of /etc/os-release
    pub os: (String, String),
    /// folders of `.desktop` entries
    pub app_dirs: Vec<PathBuf>,
    /// folders of programs (PATH)
    pub bin_dirs: Vec<PathBuf>,
}

impl Where {
    pub fn this_computer(home: PathBuf) -> Where {
        let (id, ver) = crate::machine::os_release(&fs::read_to_string("/etc/os-release").unwrap_or_default());
        let mut app_dirs: Vec<PathBuf> =
            ["/usr/share/applications", "/usr/local/share/applications", "/var/lib/snapd/desktop/applications", "/var/lib/flatpak/exports/share/applications"].map(PathBuf::from).into();
        app_dirs.extend([home.join(".local/share/applications"), home.join(".local/share/flatpak/exports/share/applications")]);
        let mut bin_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).filter(|d| d.is_absolute()).collect()).unwrap_or_default();
        bin_dirs.extend([home.join(".cargo/bin"), home.join(".local/bin")]);
        Where { home, os: (id, ver), app_dirs, bin_dirs }
    }
}

/// The home repository of this home folder: `home=` in its settings file, else `Home` in it.
pub(crate) fn repo_of(w: &Where) -> PathBuf {
    let settings = fs::read_to_string(w.home.join(".config/hestia/settings")).ok();
    settings.and_then(|t| crate::parse_settings_home(&t, &w.home)).unwrap_or_else(|| w.home.join("Home"))
}

/// The current capture list of this machine: its lines under `~`, as home-relative paths. Missing or unreadable: empty.
pub(crate) fn capture_list(w: &Where) -> Vec<String> {
    let repo = repo_of(w);
    let osdir = repo.join("applications/linux").join(&w.os.0);
    let mut cands = vec![osdir.join(&w.os.1)];
    // like watch.sh: a new OS version starts from the nearest other version's list (newest first here)
    let mut others: Vec<String> = fs::read_dir(&osdir).into_iter().flatten().flatten().filter_map(|d| d.file_name().into_string().ok()).filter(|v| *v != w.os.1).collect();
    others.sort_by_key(|v| v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>());
    cands.extend(others.iter().rev().map(|v| osdir.join(v)));
    for dir in cands {
        let p = dir.join("capture-paths.txt");
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        if !m.file_type().is_file() {
            continue;
        }
        let mut buf = Vec::new();
        if fs::File::open(&p).and_then(|f| f.take(LIST_CAP).read_to_end(&mut buf)).is_err() {
            continue;
        }
        return String::from_utf8_lossy(&buf)
            .lines()
            .filter_map(|l| {
                // a # starts a comment only at the start of a line or after a space, like capture.sh
                let l = l.find(" #").map_or(l, |i| &l[..i]).trim();
                let rel = l.strip_prefix("~/")?.trim_end_matches('/');
                (!rel.is_empty()).then(|| rel.to_string())
            })
            .collect();
    }
    vec![]
}

/// Is `rel` captured: listed itself, or inside a listed folder?
pub(crate) fn covered_by(list: &[String], rel: &str) -> bool {
    list.iter().any(|l| rel == l || rel.strip_prefix(l.as_str()).is_some_and(|r| r.starts_with('/')))
}

/// Is this program installed: a program of that name, or a desktop entry named for it (`mpv.desktop`, `io.mpv.Mpv.desktop`)?
fn installed(w: &Where, name: &str) -> bool {
    if w.bin_dirs.iter().any(|d| fs::metadata(d.join(name)).is_ok_and(|m| m.is_file())) {
        return true;
    }
    let dot = format!(".{name}");
    w.app_dirs.iter().any(|d| {
        fs::read_dir(d).into_iter().flatten().flatten().take(DESKTOP_CAP).any(|f| {
            let n = f.file_name().to_string_lossy().to_lowercase();
            n.strip_suffix(".desktop").is_some_and(|s| s == name || s.ends_with(&dot))
        })
    })
}

/// What a place holds, looked at without opening a file.
struct Look {
    /// the deny-list refuses something inside
    refused_inside: bool,
    /// too big, too deep or too many to judge
    too_much: bool,
}

/// A readable, non-empty file or folder inside the home folder (a link must resolve to one). None: skip it.
fn look(w: &Where, rel: &str) -> Option<Look> {
    let real = fs::canonicalize(w.home.join(rel)).ok()?;
    if !real.starts_with(fs::canonicalize(&w.home).ok()?) {
        return None;
    }
    let m = fs::metadata(&real).ok()?;
    if m.is_file() {
        return (m.len() > 0).then_some(Look { refused_inside: false, too_much: m.len() > SUGGEST_BYTES });
    }
    if !m.is_dir() {
        return None;
    }
    fs::read_dir(&real).ok()?; // an unreadable folder is skipped
    let mut l = Look { refused_inside: false, too_much: false };
    let (mut seen, mut bytes) = (0usize, 0u64);
    let mut stack = vec![(real, rel.to_string(), 0usize)];
    while let Some((dir, drel, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for f in rd.flatten() {
            seen += 1;
            if seen > WALK_ENTRIES {
                l.too_much = true;
                return Some(l);
            }
            let frel = format!("{drel}/{}", f.file_name().to_string_lossy());
            if crate::deny::capture_refused(&frel) {
                l.refused_inside = true;
            }
            let Ok(t) = f.file_type() else { continue };
            if t.is_file() {
                bytes += f.metadata().map(|m| m.len()).unwrap_or(0);
            } else if t.is_dir() {
                if depth + 1 >= WALK_DEPTH {
                    l.too_much = true;
                } else {
                    stack.push((f.path(), frel, depth + 1));
                }
            }
        }
        if bytes > SUGGEST_BYTES {
            l.too_much = true;
            return Some(l);
        }
    }
    (seen > 0).then_some(l)
}

/// The comparison, against the table in this file.
pub fn scan(w: &Where) -> Report {
    scan_table(w, TABLE, &capture_list(w))
}

fn scan_table(w: &Where, table: &[Entry], list: &[String]) -> Report {
    let mut r = Report { items: vec![], covered: 0 };
    let mut found: Vec<&str> = vec![];
    for en in table {
        // never name what the deny-list refuses, and only what exists, is readable and has something in it
        if crate::deny::capture_refused(en.path) || SAME_AS_ABOVE.iter().any(|(dup, first)| *dup == en.path && found.contains(first)) {
            continue;
        }
        if let App(name) = en.needs {
            if !installed(w, name) {
                continue;
            }
        }
        let Some(l) = look(w, en.path) else { continue };
        found.push(en.path);
        if covered_by(list, en.path) {
            r.covered += 1;
        } else if !l.too_much {
            r.items.push(Item { path: en.path.into(), why: en.why.into(), kind: en.kind, safe: !l.refused_inside, covered: false });
        }
    }
    r.covered += ALWAYS.iter().filter(|(progs, _)| progs.iter().any(|p| installed(w, p))).count();
    r
}

/// JSON lines: each missing item, then `{"event":"summary","covered":N,"missing":M}`.
pub fn render(r: &Report) -> String {
    let mut out = String::new();
    for i in &r.items {
        if let Ok(line) = serde_json::to_string(i) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push_str(&json!({"event": "summary", "covered": r.covered, "missing": r.items.len()}).to_string());
    out.push('\n');
    out
}

pub fn cmd(home: Option<PathBuf>) -> Result<()> {
    let home = match home {
        Some(h) => h,
        None => crate::home()?,
    };
    print!("{}", render(&scan(&Where::this_computer(home))));
    Ok(())
}

/// For `backup-state`: how many suggestions there are right now (0 when the home folder is unknown).
pub fn missing_count() -> usize {
    crate::home().map(|h| scan(&Where::this_computer(h)).items.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fresh() -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("ls-coverage-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn put(p: &Path, text: &str) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// A fake computer: a temp home, a stub desktop-entry folder, an empty program folder, ubuntu 26.10.
    fn computer() -> Where {
        let home = fresh();
        fs::create_dir_all(home.join("stub-apps")).unwrap();
        fs::create_dir_all(home.join("stub-bin")).unwrap();
        Where { os: ("ubuntu".into(), "26.10".into()), app_dirs: vec![home.join("stub-apps")], bin_dirs: vec![home.join("stub-bin")], home }
    }

    fn capture_list_is(w: &Where, lines: &str) {
        put(&w.home.join("Home/applications/linux/ubuntu/26.10/capture-paths.txt"), lines);
    }

    fn paths(r: &Report) -> Vec<&str> {
        r.items.iter().map(|i| i.path.as_str()).collect()
    }

    #[test]
    fn covered_and_missing_are_told_apart_and_counted() {
        let w = computer();
        put(&w.home.join(".bashrc"), "alias l=ls\n");
        put(&w.home.join(".profile"), "# p\n");
        put(&w.home.join(".gitconfig"), "[user]\n");
        capture_list_is(&w, "# list\n~/.bashrc\n~/.profile  # my profile\n");
        let r = scan(&w);
        assert_eq!(paths(&r), [".gitconfig"]);
        assert_eq!((r.covered, r.items.len()), (2, 1));
        let i = &r.items[0];
        assert_eq!((i.kind, i.safe, i.covered, i.why.as_str()), (Git, true, false, "your git name, email and shortcuts"));
        let out = render(&r);
        assert!(out.ends_with("{\"covered\":2,\"event\":\"summary\",\"missing\":1}\n"), "{out}");
        assert!(out.starts_with(r#"{"path":".gitconfig","why":"#), "{out}");
    }

    #[test]
    fn a_listed_folder_covers_what_is_inside_it() {
        assert!(covered_by(&[".config".into()], ".config/mpv"));
        assert!(covered_by(&[".config/mpv".into()], ".config/mpv"));
        assert!(!covered_by(&[".config/mp".into()], ".config/mpv"));
        assert!(!covered_by(&[], ".bashrc"));
    }

    #[test]
    fn an_app_config_is_suggested_only_when_the_app_is_installed() {
        let w = computer();
        put(&w.home.join(".config/mpv/mpv.conf"), "vo=gpu\n");
        put(&w.home.join(".config/kitty/kitty.conf"), "font_size 12\n");
        put(&w.home.join(".config/nvim/init.lua"), "-- hi\n");
        capture_list_is(&w, "");
        assert!(scan(&w).items.is_empty(), "no app installed: nothing is suggested");
        put(&w.home.join("stub-apps/mpv.desktop"), "[Desktop Entry]\n"); // a desktop entry
        fs::write(w.home.join("stub-bin/nvim"), "").unwrap(); // a program
        let r = scan(&w);
        assert_eq!(paths(&r), [".config/mpv", ".config/nvim"], "kitty is not installed");
        assert!(r.items.iter().all(|i| i.kind == AppConfig && i.safe));
        put(&w.home.join("stub-apps/net.kovidgoyal.Kitty.desktop"), "[Desktop Entry]\n"); // a flatpak-style id
        assert_eq!(scan(&w).items.len(), 3);
    }

    #[test]
    fn denied_and_credential_places_are_never_suggested() {
        let w = computer();
        for p in [".ssh/id_ed25519", ".config/gh/hosts.yml", ".mozilla/firefox/p/logins.json", ".aws/credentials"] {
            put(&w.home.join(p), "secret\n");
        }
        put(&w.home.join(".bashrc"), "x\n");
        let table = [
            e(".ssh", "your keys", Shell, Nothing),
            e(".ssh/id_ed25519", "your key", Shell, Nothing),
            e(".config/gh", "gh", AppConfig, Nothing),
            e(".mozilla", "browser", AppConfig, Nothing),
            e(".aws/credentials", "cloud", AppConfig, Nothing),
            e(".bashrc", "your shell settings", Shell, Nothing),
        ];
        let r = scan_table(&w, &table, &[]);
        assert_eq!(paths(&r), [".bashrc"]);
        // and the real table never names a denied path
        let denied: Vec<_> = TABLE.iter().filter(|en| crate::deny::capture_refused(en.path)).map(|en| en.path).collect();
        assert!(denied.is_empty(), "the table names a denied path: {denied:?}");
    }

    #[test]
    fn a_folder_holding_a_credential_file_is_shown_unsafe() {
        let w = computer();
        put(&w.home.join(".config/git/config"), "[core]\n");
        put(&w.home.join(".config/git/api_token"), "t\n");
        capture_list_is(&w, "");
        let r = scan(&w);
        assert_eq!(paths(&r), [".config/git"]);
        assert!(!r.items[0].safe, "a token file inside: not one-click safe");
    }

    #[test]
    fn nothing_is_suggested_that_does_not_exist_or_is_empty() {
        let w = computer();
        fs::create_dir_all(w.home.join(".config/git")).unwrap(); // empty folder
        put(&w.home.join(".bashrc"), ""); // empty file
        capture_list_is(&w, "");
        assert!(scan(&w).items.is_empty());
        // a table entry for a place that is not there is never suggested
        let table = [e(".no_such_rc", "your shell settings", Shell, Nothing)];
        assert!(scan_table(&w, &table, &[]).items.is_empty());
    }

    #[test]
    fn an_unreadable_folder_is_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let w = computer();
        put(&w.home.join(".config/git/config"), "[core]\n");
        put(&w.home.join(".bashrc"), "x\n");
        capture_list_is(&w, "");
        fs::set_permissions(w.home.join(".config/git"), fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read_dir(w.home.join(".config/git")).is_err(); // root can read anything
        let r = scan(&w);
        fs::set_permissions(w.home.join(".config/git"), fs::Permissions::from_mode(0o755)).unwrap();
        if unreadable {
            assert_eq!(paths(&r), [".bashrc"]);
        }
    }

    #[test]
    fn a_link_out_of_the_home_folder_is_not_suggested() {
        let w = computer();
        let outside = fresh();
        put(&outside.join("rc"), "x\n");
        std::os::unix::fs::symlink(outside.join("rc"), w.home.join(".bashrc")).unwrap();
        put(&w.home.join("real_profile"), "p\n");
        std::os::unix::fs::symlink(w.home.join("real_profile"), w.home.join(".profile")).unwrap();
        capture_list_is(&w, "");
        assert_eq!(paths(&scan(&w)), [".profile"]);
    }

    #[test]
    fn fonts_steam_and_the_always_captured_are_counted() {
        let w = computer();
        put(&w.home.join(".local/share/fonts/a.ttf"), "f");
        put(&w.home.join(".fonts/b.ttf"), "f"); // the same thing under an old name: one place
        put(&w.home.join(".local/share/Steam/steamapps/libraryfolders.vdf"), "\"libraryfolders\"{}\n");
        fs::write(w.home.join("stub-bin/dconf"), "").unwrap();
        fs::write(w.home.join("stub-bin/dpkg"), "").unwrap();
        capture_list_is(&w, "~/.local/share/fonts\n");
        let r = scan(&w);
        assert_eq!(paths(&r), [".local/share/Steam/steamapps/libraryfolders.vdf"]);
        assert_eq!(r.items[0].kind, Games);
        assert_eq!(r.covered, 1 + 2, "fonts, dconf and the package list");
        // a dnf computer's list counts too, and a computer with both still has one package list
        fs::write(w.home.join("stub-bin/dnf"), "").unwrap();
        assert_eq!(scan(&w).covered, 1 + 2);
        fs::remove_file(w.home.join("stub-bin/dpkg")).unwrap();
        assert_eq!(scan(&w).covered, 1 + 2);
    }

    #[test]
    fn a_huge_folder_is_not_suggested_and_a_new_os_version_uses_the_nearest_list() {
        let w = computer();
        put(&w.home.join(".local/share/fonts/small.ttf"), "x");
        put(&w.home.join(".bashrc"), "x\n");
        put(&w.home.join("Home/applications/linux/ubuntu/26.04/capture-paths.txt"), "~/.bashrc\n");
        put(&w.home.join("Home/applications/linux/ubuntu/24.04/capture-paths.txt"), "# nothing\n");
        let r = scan(&w);
        assert_eq!(paths(&r), [".local/share/fonts"]);
        assert_eq!(r.covered, 1, "26.04 is the nearest list below 26.10");
        let f = fs::File::create(w.home.join(".local/share/fonts/huge.bin")).unwrap();
        f.set_len(SUGGEST_BYTES + 1).unwrap();
        assert!(scan(&w).items.is_empty(), "too big to suggest");
    }

    #[test]
    fn the_settings_file_names_the_home_repository() {
        let w = computer();
        put(&w.home.join(".bashrc"), "x\n");
        put(&w.home.join(".config/hestia/settings"), "home=~/elsewhere\n");
        put(&w.home.join("elsewhere/applications/linux/ubuntu/26.10/capture-paths.txt"), "~/.bashrc\n");
        assert_eq!(scan(&w).covered, 1);
    }
}
