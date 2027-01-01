//! Saved games and game settings, wherever they are kept. Read-only.
//!
//!  * **In hidden folders** ([`hidden`]): Steam libraries (Proton prefixes, `userdata`, saves beside games), other Wine
//!    prefixes, and native, Flatpak and snap games under `.local/share`, `.config`, `.var/app` and their like. Only what
//!    looks like a save or a game's settings is taken.
//!  * **In a Wine or Proton prefix, anywhere** ([`in_prefix`]): the users' folders, without the Windows files, programs,
//!    shader caches, logs and crash dumps around them.
//!  * **Never** ([`sign_in`], [`holds_sign_in`]): sign-in files and tokens, of launchers, stores and games alike.

use crate::worth;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::OnceLock;

/// Where `restore` puts saves that came out of hidden folders, which it never writes into.
pub(crate) const GAMES_DIR: &str = "Restored game saves";

/// Extensions that mean a saved game wherever they are met.
const SAVE_EXT: &[&str] = &["sav", "save", "sl2", "ess", "fos", "rpgsave", "rvdata2", "srm", "savegame", "gci", "mcr", "mcd", "ps2", "dsv", "sgm"];
/// Folders named for what they hold.
pub(crate) const SAVE_DIRS: &[&str] = &["save", "saves", "saved", "saved games", "savegames", "save games", "savegame", "savedata", "save_data", "savedgames", "memcards", "savestates", "sstates"];
/// Settings beside a save folder.
const SETTINGS_EXT: &[&str] = &["ini", "cfg", "conf", "json", "xml", "toml", "txt", "settings"];

/// Whole folders known to hold games' own data, as they lie under the home folder of a program that is not sandboxed.
/// `*` stands for one folder.
const KNOWN: &[&str] = &[
    ".config/unity3d/*/*", ".local/share/godot/app_userdata/*", ".config/godot/app_userdata/*", ".config/epic/*/saved", ".local/share/love/*",
    ".renpy/*", ".factorio/saves", ".minecraft/saves", ".minecraft/screenshots", ".local/share/terraria", ".config/stardewvalley", ".klei/*",
    ".local/share/feral-interactive/*", ".local/share/aspyr-media/*", ".local/share/paradox interactive/*", ".paradoxinteractive/*",
    ".local/share/dolphin-emu/gc", ".local/share/dolphin-emu/wii", ".local/share/dolphin-emu/statesaves", ".config/retroarch/saves",
    ".config/retroarch/states", ".config/pcsx2/memcards", ".config/pcsx2/sstates", ".config/pcsx2/inis", ".config/ppsspp/psp/savedata",
    ".config/ppsspp/psp/ppsspp_state", ".config/ppsspp/psp/system", ".local/share/duckstation/memcards", ".local/share/duckstation/savestates",
    ".config/ryujinx/bis/user/save", ".local/share/yuzu/nand/user/save", ".config/rpcs3/dev_hdd0/home", ".local/share/cemu/mlc01/usr/save",
    ".local/share/scummvm/saves", ".config/scummvm",
];
/// Single files of games that are neither.
const KNOWN_FILES: &[&str] = &[".minecraft/options.txt", ".minecraft/servers.dat", ".factorio/blueprint-storage.dat", ".factorio/achievements.dat"];

/// Hidden folders of the home folder that hold no games and are large, or are private.
const NOT_SEARCHED: &[&str] = &[
    ".cache", ".npm", ".nvm", ".rustup", ".cargo", ".gradle", ".m2", ".vscode", ".vscode-server", ".ssh", ".gnupg", ".mozilla", ".thunderbird", ".docker",
    ".ollama", ".conda", ".pyenv", ".gem", ".bun", ".deno", ".yarn", ".pnpm-store", ".android", ".dotnet", ".nuget", ".claude", ".codex", ".gemini",
    ".cursor", ".dbus", ".gvfs", ".pki", ".cert", ".aws", ".azure", ".kube", ".espressif", ".platformio", ".arduino15", ".julia", ".jdks",
    ".sdkman", ".rbenv", ".virtualenvs", ".terraform.d", ".password-store",
];
/// Folders under `.local/share` and `.config` that hold no games.
const NOT_GAMES: &[&str] = &[
    "trash", "flatpak", "containers", "docker", "hestia", "keyrings", "baloo", "zeitgeist", "gvfs-metadata", "virtualenvs", "pnpm", "jetbrains", "code",
    "vscodium", "code - oss", "code-server", "nvim", "uv", "icons", "fonts", "themes", "sounds",
];

fn ext(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, e)| e)
}

pub(crate) fn save_file(name: &str) -> bool {
    SAVE_EXT.contains(&ext(&name.to_ascii_lowercase()))
}

/// A folder of programs' leavings: caches, logs, crash dumps, web engines and their browsing history.
fn junk_dir(name: &str) -> bool {
    // anything named for a cache, unless it says it holds saves too
    (name.ends_with("cache") && !name.contains("save")) || name.starts_with("webcache") || matches!(
        name,
        "temp" | "tmp" | "cache" | "caches" | ".cache" | "code cache" | "gpucache" | "grshadercache" | "shadercache" | "shader cache" | "d3dscache" | "dxcache" | "glcache"
            | "nv_cache" | "inetcache" | "temporary internet files" | "crashdumps" | "crashes" | "crashreports" | "crash reports" | "crashpad" | "logs" | "log" | "webcache"
            | "cef" | "cefcache" | "htmlcache" | "service worker" | "blob_storage" | "local storage" | "session storage" | "package cache" | "dxvk" | "vkd3d"
            | "analytics" | "archivedevents" | "thumbnails" | "node_modules" | ".git" | "wine_gecko" | "ebwebview" | "webview2" | "qtwebengine" | "cefsharp"
    )
}

/// A file that is no save and no setting: programs, logs, dumps, caches, shortcuts.
fn junk_file(name: &str) -> bool {
    matches!(
        ext(name),
        "log" | "dmp" | "mdmp" | "tmp" | "etl" | "dll" | "exe" | "so" | "msi" | "cab" | "sys" | "pdb" | "ocx" | "drv" | "cpl" | "cache" | "foz" | "dxvk-cache"
            | "shader" | "upipelinecache" | "ushadercache" | "pak" | "asar" | "node" | "lnk" | "url" | "desktop" | "ico" | "pyc"
    ) || matches!(name, "desktop.ini" | "thumbs.db" | "output_log.txt" | ".update-timestamp")
        || name.contains(".so.")
}

/// Is `path` (lower case) a saved sign-in: a launcher's or store's own data, or a file named for a token?
pub(crate) fn sign_in(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let (name, dirs) = match parts.split_last() {
        Some((n, d)) => (*n, d),
        None => return false,
    };
    let in_store = dirs.iter().enumerate().any(|(i, d)| {
        let up = if i > 0 { dirs[i - 1] } else { "" };
        let app_data = matches!(up, "local" | "locallow" | "roaming" | "programdata");
        matches!(*d, "epicgameslauncher" | "battle.net" | "eadesktop" | "ea desktop" | "social club" | "discord")
            || (app_data && matches!(*d, "origin" | "google" | "mozilla" | "chromium" | "bravesoftware" | "steam"))
            || (up == "rockstar games" && *d == "launcher")
            || (app_data && *d == "ubisoft game launcher")
            || (up == "galaxy" && *d == "storage")
            || (dirs[..i].contains(&"microsoft") && matches!(*d, "credentials" | "protect" | "vault" | "crypto" | "systemcertificates"))
    });
    if in_store {
        return true;
    }
    if save_file(name) {
        return false;
    }
    let named = matches!(name, "loginusers.vdf" | "config.vdf" | "localconfig.vdf" | "accounts.json" | "launcher_accounts.json" | "launcher_profiles.json" | "launcher_msa_credentials.bin" | "cookies" | "login data")
        || name.starts_with("ssfn")
        || matches!(ext(name), "key" | "pem");
    named || name.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "token" | "tokens" | "auth" | "oauth" | "credential" | "credentials" | "cookie" | "cookies" | "password" | "passwords" | "login"))
}

/// Does a text file in a game's data hold a sign-in?
pub(crate) fn holds_sign_in(text: &[u8]) -> bool {
    static RULE: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let rule = RULE.get_or_init(|| {
        regex::bytes::Regex::new(r#"(?i)(?:(?:refresh|access|auth|session|bearer|id)[_ -]?token|client[_ -]?secret|passw(?:or)?d)["']?\s*[:=]\s*["']?[A-Za-z0-9_+/=.\-]{8,}|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}"#).expect("the rule compiles")
    });
    rule.is_match(text)
}

/// A Wine registry is taken only when a game keeps its progress there (Unity's `PlayerPrefs`) and it names no sign-in.
fn registry_is_save(file: &Path) -> bool {
    static PREFS: OnceLock<regex::bytes::Regex> = OnceLock::new();
    static SIGN_IN: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let prefs = PREFS.get_or_init(|| regex::bytes::Regex::new(r#"_h[0-9]{6,}"="#).expect("the rule compiles"));
    let sign_in = SIGN_IN.get_or_init(|| regex::bytes::Regex::new(r#"(?im)^"[^"\n]*(?:token|password|passwd|secret|ticket|cookie)[^"\n]*"="#).expect("the rule compiles"));
    let mut text = Vec::new();
    let read = fs::File::open(file).and_then(|f| f.take(16 << 20).read_to_end(&mut text));
    read.is_ok() && prefs.is_match(&text) && !sign_in.is_match(&text) && !holds_sign_in(&text)
}

/// Where a prefix begins in this path: (the folder that holds `drive_c`, the rest from there).
pub(crate) fn prefix_of(rel: &str) -> Option<(&str, &str)> {
    let lower = rel.to_ascii_lowercase();
    let at = if lower.starts_with("drive_c/") { 0 } else { lower.find("/drive_c/")? + 1 };
    Some((rel[..at].trim_end_matches('/'), &rel[at..]))
}

/// Is `inside` (from the folder that holds `drive_c`) a user's data: kept, unless it is programs' leavings or a sign-in.
pub(crate) fn in_prefix(inside: &str) -> bool {
    let lower = inside.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let Some((name, dirs)) = parts.split_last() else { return false };
    if !lower.starts_with("drive_c/users/") || junk_file(name) || sign_in(&lower) {
        return false;
    }
    // Windows' own browsing history and cookies, right in a user's folder
    if dirs.get(3).is_some_and(|d| matches!(*d, "history" | "cookies")) {
        return false;
    }
    let mut saved = false;
    !dirs.iter().enumerate().any(|(i, d)| {
        saved |= *d == "saved games";
        let app_data = i > 0 && matches!(dirs[i - 1], "local" | "locallow" | "roaming");
        // a game saved under a maker's name among the saved games is still a save
        !saved && (junk_dir(d) || (app_data && matches!(*d, "microsoft" | "nvidia" | "nvidia corporation" | "amd" | "intel" | "programs" | "unrealenginelauncher")))
    })
}

/// A folder or file as a program that is not sandboxed would name it: without Flatpak's or snap's folders around it.
fn native(rel: &str) -> String {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    match parts.as_slice() {
        [".var", "app", _, "config", rest @ ..] => format!(".config/{}", rest.join("/")),
        [".var", "app", _, "data", rest @ ..] => format!(".local/share/{}", rest.join("/")),
        [".var", "app", _, rest @ ..] => rest.join("/"),
        ["snap", _, _, rest @ ..] => rest.join("/"),
        _ => lower.clone(),
    }
}

fn matches(pattern: &str, path: &str) -> bool {
    let (p, x): (Vec<&str>, Vec<&str>) = (pattern.split('/').collect(), path.split('/').collect());
    p.len() == x.len() && p.iter().zip(&x).all(|(p, x)| *p == "*" || p == x)
}

#[derive(Clone)]
enum Mode {
    /// looking for saves
    Search,
    /// a game's own folder: all of it but the leavings and sign-ins
    All,
    /// inside a prefix: the folder that holds `drive_c`
    Prefix(String),
    /// Steam's `userdata`
    Userdata(String),
}

struct Walk<'a> {
    home: &'a Path,
    dev: u64,
    mine: &'a [String],
    found: BTreeSet<String>,
    unread: BTreeSet<String>,
}

impl Walk<'_> {
    fn take(&mut self, rel: String) {
        if worth::never(&rel, self.mine).is_none() {
            self.found.insert(rel);
        }
    }

    fn file(&mut self, rel: String, name: &str, mode: &Mode, settings: bool, size: u64) {
        let lower = name.to_ascii_lowercase();
        let wanted = match mode {
            Mode::Prefix(root) => {
                let inside = rel[root.len()..].trim_start_matches('/');
                let l = inside.to_ascii_lowercase();
                in_prefix(inside)
                    || (l == "user.reg" && registry_is_save(&self.home.join(&rel)))
                    || (l.starts_with("drive_c/") && !l.starts_with("drive_c/windows/") && !sign_in(&l) && (save_file(name) || l.split('/').rev().skip(1).any(|d| SAVE_DIRS.contains(&d)) && !junk_file(&lower) && !l.split('/').rev().skip(1).any(junk_dir)))
            }
            Mode::Userdata(root) => {
                // <account>/<game>/…, and of <account>/config only the shortcuts the person added and their pictures
                let inside = rel[root.len()..].trim_start_matches('/').to_ascii_lowercase();
                let parts: Vec<&str> = inside.split('/').collect();
                let game = parts.len() > 2 && !parts[1].is_empty() && parts[1].bytes().all(|b| b.is_ascii_digit());
                let shortcuts = parts.get(1) == Some(&"config") && (parts.get(2) == Some(&"grid") || parts.get(2) == Some(&"shortcuts.vdf"));
                (game || shortcuts) && !junk_file(&lower) && !sign_in(&inside)
            }
            Mode::All => !junk_file(&lower) && !sign_in(&rel.to_ascii_lowercase()),
            Mode::Search => {
                let n = native(&rel);
                (save_file(name) || KNOWN_FILES.contains(&n.as_str()) || (settings && size <= 1 << 20 && SETTINGS_EXT.contains(&ext(&lower)))) && !sign_in(&n)
            }
        };
        if wanted {
            self.take(rel);
        }
    }

    fn walk(&mut self, start: String, mode: Mode) {
        let mut stack = vec![(start, mode, 0)];
        while let Some((rel, mode, depth)) = stack.pop() {
            if depth > 40 || crate::coverage::covered_by(self.mine, &rel) {
                continue;
            }
            let read = match fs::read_dir(self.home.join(&rel)) {
                Ok(r) => r,
                Err(e) => {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        self.unread.insert(rel);
                    }
                    continue;
                }
            };
            let mut entries: Vec<(String, fs::Metadata)> = read.flatten().filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?))).collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            // links are not followed, nor other drives entered
            entries.retain(|(_, m)| !m.is_symlink() && m.dev() == self.dev);
            let dir = |n: &str| entries.iter().any(|(x, m)| m.is_dir() && x.eq_ignore_ascii_case(n));
            let mode = match mode {
                Mode::Search | Mode::All if dir("drive_c") => Mode::Prefix(rel.clone()),
                m => m,
            };
            // a Steam library, or Steam's own folder: only the games' part of it and the users' data
            let steam = rel.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case("steam"));
            let library = matches!(mode, Mode::Search) && (dir("steamapps") || steam && dir("userdata"));
            // settings lie beside the saves
            let settings = matches!(mode, Mode::Search) && entries.iter().any(|(n, m)| m.is_dir() && SAVE_DIRS.contains(&n.to_ascii_lowercase().as_str()));
            for (name, meta) in &entries {
                let child = format!("{rel}/{name}");
                let lower = name.to_ascii_lowercase();
                if meta.is_file() {
                    if !library {
                        self.file(child, name, &mode, settings, meta.len());
                    }
                    continue;
                }
                if !meta.is_dir() {
                    continue;
                }
                let next = match &mode {
                    Mode::Prefix(_) => {
                        if lower == "windows" && rel.to_ascii_lowercase().ends_with("drive_c") || lower == "dosdevices" {
                            continue;
                        }
                        mode.clone()
                    }
                    Mode::Userdata(_) | Mode::All => {
                        if junk_dir(&lower) {
                            continue;
                        }
                        mode.clone()
                    }
                    Mode::Search if library => match lower.as_str() {
                        "steamapps" => {
                            for part in ["compatdata", "common"] {
                                stack.push((format!("{child}/{part}"), Mode::Search, depth + 2));
                            }
                            continue;
                        }
                        "userdata" => Mode::Userdata(child.clone()),
                        _ => continue,
                    },
                    Mode::Search => {
                        let n = native(&child);
                        let top = n.strip_prefix(".local/share/").or_else(|| n.strip_prefix(".config/"));
                        if junk_dir(&lower) || top.is_some_and(|t| NOT_GAMES.contains(&t)) || child.to_ascii_lowercase().split('/').collect::<Vec<_>>().ends_with(&["bottles", "runners"]) {
                            continue;
                        }
                        if SAVE_DIRS.contains(&lower.as_str()) || KNOWN.iter().any(|p| matches(p, &n)) {
                            Mode::All
                        } else {
                            Mode::Search
                        }
                    }
                };
                stack.push((child, next, depth + 1));
            }
        }
    }
}

/// Saved games and game settings in the hidden folders of the home folder: (paths from it, folders that could not be
/// read). `mine` is what the person marked sensitive.
pub(crate) fn hidden(home: &Path, mine: &[String]) -> (Vec<String>, Vec<String>) {
    let dev = fs::metadata(home).map(|m| m.dev()).unwrap_or(0);
    let mut w = Walk { home, dev, mine, found: BTreeSet::new(), unread: BTreeSet::new() };
    let folders = |rel: &str| -> Vec<String> {
        let read = fs::read_dir(if rel.is_empty() { home.to_path_buf() } else { home.join(rel) });
        // not through a link: what it points at is found where it is
        read.into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).filter_map(|e| e.file_name().into_string().ok()).collect()
    };
    let real = |rel: &str| fs::symlink_metadata(home.join(rel)).is_ok_and(|m| m.is_dir() && m.dev() == dev);
    for name in folders("") {
        if name.starts_with('.') && !NOT_SEARCHED.contains(&name.as_str()) && real(&name) {
            w.walk(name, Mode::Search);
        }
    }
    // what snap games saved in the hidden folders of their own home: the folder kept across versions, and the current one
    for app in folders("snap") {
        let current = fs::read_link(home.join(format!("snap/{app}/current"))).ok().and_then(|p| p.to_str().map(str::to_string)).filter(|c| !c.contains('/'));
        for version in std::iter::once("common".to_string()).chain(current) {
            for name in folders(&format!("snap/{app}/{version}")) {
                let rel = format!("snap/{app}/{version}/{name}");
                if name.starts_with('.') && !NOT_SEARCHED.contains(&name.as_str()) && real(&rel) {
                    w.walk(rel, Mode::Search);
                }
            }
        }
    }
    (w.found.into_iter().collect(), w.unread.into_iter().collect())
}

/// The same for one folder in plain sight: a prefix, Steam's `compatdata`, or its `userdata`.
pub(crate) fn under(home: &Path, rel: &str, mine: &[String]) -> (Vec<String>, Vec<String>) {
    let dev = fs::metadata(home).map(|m| m.dev()).unwrap_or(0);
    let mut w = Walk { home, dev, mine, found: BTreeSet::new(), unread: BTreeSet::new() };
    let userdata = rel.rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case("userdata"));
    w.walk(rel.to_string(), if userdata { Mode::Userdata(rel.to_string()) } else { Mode::Search });
    (w.found.into_iter().collect(), w.unread.into_iter().collect())
}

/// Is this folder a Wine or Proton prefix: a `drive_c` with Wine's own files beside it?
pub(crate) fn prefix_root(entries: &[(String, bool)]) -> bool {
    entries.iter().any(|(n, dir)| *dir && n == "drive_c") && entries.iter().any(|(n, dir)| matches!((n.as_str(), dir), ("system.reg" | "user.reg", false) | ("dosdevices", true)))
}

/// Steam libraries that Steam lists and `save` cannot reach: outside the home folder, or on another drive.
pub(crate) fn outside_libraries(home: &Path) -> Vec<String> {
    let dev = fs::metadata(home).map(|m| m.dev()).unwrap_or(0);
    let mut out = BTreeSet::new();
    for steam in [".local/share/Steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam", "snap/steam/common/.local/share/Steam"] {
        for list in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
            let Ok(text) = fs::read_to_string(home.join(steam).join(list)) else { continue };
            for line in text.lines() {
                let mut quoted = line.split('"').skip(1).step_by(2);
                let (Some("path"), Some(path)) = (quoted.next(), quoted.next()) else { continue };
                let path = path.replace("\\\\", "\\");
                let reached = fs::canonicalize(&path).is_ok_and(|p| p.starts_with(home) && fs::metadata(&p).is_ok_and(|m| m.dev() == dev));
                if !reached && Path::new(&path).join("steamapps/compatdata").is_dir() {
                    out.insert(path);
                }
            }
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(home: &Path, rel: &str, text: &str) {
        let p = home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn saves_are_found_in_hidden_folders_and_sign_ins_and_leavings_are_not() {
        let home = std::env::temp_dir().join(format!("hestia-saves-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let steam = ".local/share/Steam";
        let pfx = format!("{steam}/steamapps/compatdata/123/pfx");
        let user = format!("{pfx}/drive_c/users/steamuser");
        let prefs = "[Software\\\\Maker\\\\Game] 1\n\"level_h123456789\"=dword:00000003\n";
        let wanted = [
            format!("{user}/AppData/LocalLow/Maker/Game/progress.json"),
            format!("{user}/AppData/Roaming/EldenThing/123/ER0000.sl2"),
            format!("{user}/Documents/My Games/Title/settings.ini"),
            format!("{user}/Saved Games/Microsoft Games/Title/slot1"),
            format!("{user}/AppData/Local/Game/SaveCache/state.bin"),
            format!("{pfx}/drive_c/Program Files (x86)/Ubisoft/Ubisoft Game Launcher/savegames/a/1.save"),
            format!("{pfx}/user.reg"),
            format!("{steam}/userdata/999/123/remote/slot.bin"),
            format!("{steam}/userdata/999/760/remote/123/screenshots/shot.jpg"),
            format!("{steam}/userdata/999/config/shortcuts.vdf"),
            format!("{steam}/steamapps/common/Native Game/Saves/world.dat"),
            ".local/share/SomeGame/saves/slot1".into(),
            ".local/share/SomeGame/options.cfg".into(),
            ".config/unity3d/Maker/Game/prefs".into(),
            ".config/retroarch/states/game.state".into(),
            ".var/app/org.libretro.RetroArch/config/retroarch/saves/game.srm".into(),
            ".var/app/com.valvesoftware.Steam/.local/share/Steam/userdata/5/7/remote/a.dat".into(),
            ".wine/drive_c/users/me/AppData/Roaming/Tool/save.dat".into(),
            "snap/steam/common/.local/share/Steam/userdata/5/7/remote/b.dat".into(),
            ".minecraft/saves/World/level.dat".into(),
            ".minecraft/options.txt".into(),
        ];
        for rel in &wanted {
            put(&home, rel, if rel.ends_with("user.reg") { prefs } else { "x" });
        }
        let not = [
            format!("{pfx}/system.reg"),
            format!("{pfx}/drive_c/windows/system32/kernel32.dll"),
            format!("{pfx}/drive_c/Program Files/Game/game.exe"),
            format!("{pfx}/drive_c/Program Files/Game/data.pak"),
            format!("{user}/AppData/Local/Temp/x.dat"),
            format!("{user}/AppData/Local/Game/ShaderCache/a.bin"),
            format!("{user}/AppData/Local/Game/Saved/webcache_4430/Cookies.bin"),
            format!("{user}/AppData/Local/wine_gecko/Profiles/x/places.sqlite"),
            format!("{user}/AppData/Local/Game/EBWebView/Default/History"),
            format!("{user}/History/History.IE5/index.dat"),
            format!("{user}/AppData/Local/Microsoft/Windows/x.dat"),
            format!("{user}/AppData/Local/Game/Logs/Player.log"),
            format!("{user}/AppData/Local/Game/crash.dmp"),
            format!("{user}/AppData/Local/Game/d3d11.dll"),
            format!("{user}/AppData/Local/EpicGamesLauncher/Saved/Config/GameUserSettings.ini"),
            format!("{user}/AppData/Roaming/Launcher/auth_token.json"),
            format!("{user}/AppData/Local/Ubisoft Game Launcher/user.dat"),
            format!("{user}/AppData/Roaming/Microsoft/Credentials/abc"),
            format!("{steam}/config/config.vdf"),
            format!("{steam}/config/loginusers.vdf"),
            format!("{steam}/ssfn123456"),
            format!("{steam}/userdata/999/config/localconfig.vdf"),
            format!("{steam}/steamapps/shadercache/123/x.foz"),
            format!("{steam}/steamapps/common/Native Game/data.pak"),
            ".local/share/Trash/files/old.sav".into(),
            ".local/share/hestia/x.sav".into(),
            ".config/google-chrome/Default/x.sav".into(),
            ".minecraft/launcher_accounts.json".into(),
            ".local/share/PrismLauncher/accounts.json".into(),
            ".config/app/settings.json".into(),
            ".cache/game/x.sav".into(),
        ];
        for rel in &not {
            put(&home, rel, "x");
        }
        // a link is not followed
        std::os::unix::fs::symlink(home.join(".local"), home.join(".steam")).unwrap();
        let (found, unread) = hidden(&home, &[]);
        let mut wanted: Vec<String> = wanted.to_vec();
        wanted.sort();
        assert_eq!(found, wanted);
        assert!(unread.is_empty(), "{unread:?}");
        // a library Steam lists elsewhere is reported, one inside the home folder is not
        let elsewhere = home.with_extension("library");
        fs::create_dir_all(elsewhere.join("steamapps/compatdata")).unwrap();
        put(&home, &format!("{steam}/steamapps/libraryfolders.vdf"), &format!("\"libraryfolders\"\n{{\n \"0\"\n {{\n  \"path\"\t\t\"{}\"\n }}\n \"1\"\n {{\n  \"path\"\t\t\"{}\"\n }}\n}}\n", home.join(steam).display(), elsewhere.display()));
        let real = fs::canonicalize(&home).unwrap();
        assert_eq!(outside_libraries(&real), vec![elsewhere.to_str().unwrap().to_string()]);
        fs::remove_dir_all(&elsewhere).unwrap();
        // a registry that names a sign-in is left
        put(&home, &format!("{pfx}/user.reg"), &format!("{prefs}\"AuthToken\"=\"abc\"\n"));
        assert!(!hidden(&home, &[]).0.iter().any(|f| f.ends_with("user.reg")));
        // the person's own rule holds here too
        assert!(hidden(&home, &[".local/share/Steam".to_string()]).0.iter().all(|f| !f.starts_with(".local/share/Steam")));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn a_text_file_with_a_token_is_a_sign_in() {
        assert!(holds_sign_in(br#"{"refresh_token": "abcdefghijklmnop"}"#));
        assert!(holds_sign_in(b"Password=hunter2hunter2"));
        assert!(!holds_sign_in(b"volume=0.5\nfullscreen=1\ntokens_collected=12\n"));
    }
}
