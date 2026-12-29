//! Uninstalling an application (#334): the one place Hestia removes something, and only because the person asked.
//!
//! `plan` is read-only and says everything that would go. `remove` plans again and acts only if the new plan's digest is
//! the one the person was shown. The removal itself is the system's own tool (apt through pkexec, snap through pkexec,
//! flatpak, Steam's own confirmation); Hestia never sees a password and never deletes game files.
//!
//!  * apt: simulated first, and simulated again with the exact names that will be run. Refused if anything beyond the
//!    app and the dependencies it leaves unused would go, or anything essential, the desktop, the display stack, the
//!    package manager or Hestia.
//!  * The person's data stays unless `full`, and even then only folders that are certainly this app's (`appdata`).
//!  * Every command goes through `Env::run`, so tests never run one.
//!
//! Journal: `<stream>/apps.jsonl`, one JSON object per line: `app_removed`, `app_uninstall_asked` (handed to Steam),
//! `app_trash_emptied`.

use crate::appdata::{self, Trashed, World};
use crate::steam::Refused;
use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const JOURNAL: &str = "apps.jsonl";

/// What a finished command said.
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
}

/// Runs one command (program first) and waits for it. The only way this module starts anything.
pub type Run<'a> = &'a dyn Fn(&[&str]) -> std::io::Result<Ran>;

/// The real runner. It refuses to exist inside the engine's own tests.
pub fn system_run(argv: &[&str]) -> std::io::Result<Ran> {
    #[cfg(test)]
    panic!("a test tried to run a real command: {argv:?}");
    #[cfg(not(test))]
    {
        use std::process::{Command, Stdio};
        // `gio open` starts Steam, which would keep our pipes open for as long as it runs: it gets none
        if argv[0] == "gio" {
            let s = Command::new(argv[0]).args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
            return Ok(Ran { code: s.code(), ..Default::default() });
        }
        let o = Command::new(argv[0]).args(&argv[1..]).env("LC_ALL", "C").env("LANGUAGE", "C").stdin(Stdio::null()).output()?;
        Ok(Ran { code: o.status.code(), out: String::from_utf8_lossy(&o.stdout).into_owned(), err: String::from_utf8_lossy(&o.stderr).into_owned() })
    }
}

/// Which kind of menu folder an entry was found in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Home,
    FlatpakUser,
    FlatpakSystem,
    Snap,
    System,
}

/// The menu folders, in the order the app lists them (`ui/src/launcher.rs`): the first visible entry of an id wins.
pub fn standard_dirs(home: &Path) -> Vec<(PathBuf, Dir)> {
    vec![
        (home.join(".local/share/applications"), Dir::Home),
        (home.join(".local/share/flatpak/exports/share/applications"), Dir::FlatpakUser),
        ("/var/lib/flatpak/exports/share/applications".into(), Dir::FlatpakSystem),
        ("/var/lib/snapd/desktop/applications".into(), Dir::Snap),
        ("/usr/local/share/applications".into(), Dir::System),
        ("/usr/share/applications".into(), Dir::System),
    ]
}

/// Everything planning and removing need from the world, so tests can use a fake one.
pub struct Env<'a> {
    pub home: &'a Path,
    pub data_home: &'a Path,
    /// Hestia's stream folder, where the journal lives
    pub stream: &'a Path,
    pub dirs: &'a [(PathBuf, Dir)],
    pub home_repo: Option<&'a Path>,
    pub mounts: &'a [PathBuf],
    pub run: Run<'a>,
    pub now: DateTime<Utc>,
}

impl Env<'_> {
    fn world(&self) -> World<'_> {
        World { home: self.home, data_home: self.data_home, home_repo: self.home_repo, mounts: self.mounts }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Package {
    pub name: String,
    pub version: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Folder {
    /// `~/...`
    pub path: String,
    /// config | data | cache | state | sandbox
    pub kind: &'static str,
    pub bytes: u64,
    /// false: it could not all be looked through, so `bytes` is a lower bound
    pub size_complete: bool,
    /// the "also remove its settings, data and cache" choice removes this one
    pub ticked: bool,
    /// what THIS plan does with it: keep | trash | delete
    pub fate: &'static str,
    pub why: &'static str,
    /// saved games were seen in it
    pub saves: bool,
    #[serde(skip)]
    abs: PathBuf,
    #[serde(skip)]
    identity: (u64, u64),
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct Plan {
    pub id: String,
    pub name: String,
    /// apt | snap | flatpak | steam | steam_shortcut | local_entry | unknown
    pub source: &'static str,
    pub full: bool,
    pub removable: bool,
    pub refusal: Option<String>,
    /// apt package, snap name, flatpak application id or Steam app id
    pub target: Option<String>,
    /// apt_remove | apt_purge | snap_remove | flatpak_uninstall | steam_handover | trash_launcher | none
    pub action: &'static str,
    pub packages: Vec<Package>,
    pub data: Vec<Folder>,
    /// the launcher file that goes to the Trash (local_entry)
    pub launcher: Option<String>,
    /// the address that hands the removal to Steam
    pub handover: Option<String>,
    pub asks_password: bool,
    pub reinstall: String,
    pub warnings: Vec<String>,
    /// give this to `remove`; empty when not removable
    pub digest: String,
    #[serde(skip)]
    command: Vec<String>,
    #[serde(skip)]
    launcher_at: Option<PathBuf>,
    #[serde(skip)]
    launcher_hash: String,
}

/// A removal that did not happen (or did not finish), in plain words.
#[derive(Debug)]
pub struct Failed {
    /// changed | cancelled | other
    pub kind: &'static str,
    pub message: String,
}
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Failed {}

fn refuse<T>(msg: impl Into<String>) -> Result<T> {
    Err(Refused(msg.into()).into())
}

fn fail<T>(kind: &'static str, message: impl Into<String>) -> Result<T> {
    Err(Failed { kind, message: message.into() }.into())
}

// ---- menu entries -----------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Entry {
    path: PathBuf,
    name: String,
    exec: String,
    categories: String,
    flatpak: Option<String>,
    snap: Option<String>,
    visible: bool,
}

/// Printable text only, no direction-changing characters, bounded.
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')).take(120).collect()
}

fn read_entry(path: &Path) -> Option<Entry> {
    let text = fs::read_to_string(path).ok()?;
    let mut e = Entry { path: path.to_path_buf(), ..Default::default() };
    let (mut hidden, mut is_app, mut in_main) = (false, false, false);
    for l in text.lines().map(str::trim) {
        if l.starts_with('[') {
            in_main = l == "[Desktop Entry]";
            continue;
        }
        let Some((k, v)) = l.split_once('=').filter(|_| in_main) else { continue };
        match k {
            "Name" => e.name = clean(v),
            "Exec" => e.exec = v.into(),
            "Categories" => e.categories = v.into(),
            "X-Flatpak" => e.flatpak = Some(v.into()),
            "X-SnapInstanceName" => e.snap = Some(v.into()),
            "NoDisplay" | "Hidden" => hidden |= v.eq_ignore_ascii_case("true"),
            "Type" => is_app = v == "Application",
            _ => {}
        }
    }
    e.visible = is_app && !hidden && !e.name.is_empty();
    Some(e)
}

/// Every `.desktop` file in every menu folder, hidden ones too.
fn all_entries(env: &Env) -> Vec<(String, Dir, Entry)> {
    let mut out = Vec::new();
    for (dir, kind) in env.dirs {
        for f in fs::read_dir(dir).into_iter().flatten().flatten() {
            let id = f.file_name().to_string_lossy().into_owned();
            if id.ends_with(".desktop") {
                out.extend(read_entry(&f.path()).map(|e| (id, *kind, e)));
            }
        }
    }
    out
}

fn steam_id_in(exec: &str) -> Option<u64> {
    exec.split("steam://rungameid/").nth(1)?.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// The name of an installed Steam game, from Steam's own manifests.
fn steam_game(home: &Path, appid: u64) -> Option<String> {
    let value = |line: &str| {
        let mut parts = line.split('"').skip(1).step_by(2);
        Some((parts.next()?.to_string(), parts.next()?.to_string()))
    };
    for root in crate::steam::STEAM_ROOTS.iter().map(|r| home.join(r).join("steamapps")) {
        let mut libs = vec![root.clone()];
        let list = fs::read_to_string(root.join("libraryfolders.vdf")).unwrap_or_default();
        libs.extend(list.lines().filter_map(value).filter(|(k, _)| k == "path").map(|(_, v)| PathBuf::from(v).join("steamapps")));
        for lib in libs {
            if let Ok(text) = fs::read_to_string(lib.join(format!("appmanifest_{appid}.acf"))) {
                return Some(text.lines().filter_map(value).find(|(k, _)| k == "name").map_or_else(|| format!("Steam game {appid}"), |(_, v)| clean(&v)));
            }
        }
    }
    None
}

/// Programs that start other things: their name says nothing about whose folder is whose.
const GENERIC_PROGRAMS: &[&str] = &[
    "bash", "dash", "electron", "env", "flatpak", "gio", "gnome-terminal", "gtk-launch", "java", "node", "perl", "pkexec", "python",
    "python3", "ruby", "sh", "snap", "steam", "sudo", "wine", "wine64", "x-terminal-emulator", "xdg-open",
];

/// The program an `Exec=` line starts, unless it is only a starter of other things.
fn program(exec: &str) -> Option<String> {
    let word = exec.split_whitespace().map(|w| w.trim_matches('"')).find(|w| *w != "env" && !w.ends_with("/env") && !w.contains('='))?;
    let name = Path::new(word).file_name()?.to_string_lossy().into_owned();
    (!GENERIC_PROGRAMS.contains(&name.as_str())).then_some(name)
}

fn stem(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

/// The names (lower case) a folder of this application might carry.
fn claims(id: &str, e: &Entry) -> BTreeSet<String> {
    let s = stem(id);
    let mut out = vec![s.to_string(), e.name.clone(), e.name.replace(' ', ""), e.name.replace(' ', "-")];
    if s.matches('.').count() >= 2 {
        out.extend(s.rsplit('.').next().map(str::to_string));
    }
    out.extend(program(&e.exec));
    out.extend(e.flatpak.clone());
    out.extend(e.snap.clone());
    out.into_iter().filter(|n| n.len() > 1).map(|n| n.to_lowercase()).collect()
}

// ---- what may never go ------------------------------------------------------------------------------------------------

const PROTECTED_PACKAGES: &[&str] = &[
    "apt", "aptdaemon", "bash", "budgie-desktop", "cinnamon", "cinnamon-desktop-environment", "cinnamon-session", "coreutils",
    "cosmic-comp", "cosmic-session", "dash", "dbus", "dpkg", "flatpak", "gdm3", "gnome", "gnome-control-center", "gnome-core",
    "gnome-session", "gnome-session-bin", "gnome-session-common", "gnome-settings-daemon", "gnome-shell", "gnome-shell-common",
    "gnome-software", "grub-common", "grub-pc", "grub2-common", "hestia", "initramfs-tools", "kde-plasma-desktop", "kde-standard",
    "libc6", "libstdc++6", "lightdm", "mate-desktop-environment", "mate-session-manager", "mutter", "network-manager",
    "packagekit", "pkexec", "plasma-desktop", "plasma-workspace", "policykit-1", "polkitd", "pop-desktop", "python3",
    "python3-minimal", "sddm", "shim-signed", "snapd", "sudo", "sudo-rs", "systemd", "udev", "util-linux", "xfce4",
    "xfce4-session",
];
const PROTECTED_PREFIXES: &[&str] = &[
    "apt-", "dbus-", "dpkg-", "edubuntu-", "flatpak-", "grub-efi", "hestia-", "kubuntu-", "kwin", "libapt", "libdrm", "libegl",
    "libflatpak", "libgbm", "libgl1", "libglx", "libmutter", "libnvidia", "libpolkit", "libsystemd", "libwayland", "linux-",
    "lubuntu-", "mesa-", "nvidia-", "packagekit-", "plymouth", "snapd-", "systemd-", "ubuntu-", "xorg", "xserver", "xubuntu-",
    "xwayland",
];

fn base_name(pkg: &str) -> &str {
    pkg.split(':').next().unwrap_or(pkg)
}

fn protected_package(pkg: &str) -> bool {
    let n = base_name(pkg);
    PROTECTED_PACKAGES.contains(&n) || PROTECTED_PREFIXES.iter().any(|p| n.starts_with(p))
}

/// Snaps the system stands on: the daemon, the store, and the runtimes other snaps run on.
fn protected_snap(name: &str) -> bool {
    let numbered = |p: &str| name.strip_prefix(p).is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    ["bare", "core", "desktop-security-center", "firmware-updater", "gtk-common-themes", "gtk2-common-themes", "pc", "pc-kernel", "prompting-client", "snap-store", "snapd", "snapd-desktop-integration"].contains(&name)
        || numbered("core")
        || numbered("gnome-")
        || ["kde-frameworks-", "kf5-", "kf6-", "mesa-", "ubuntu-"].iter().any(|p| name.starts_with(p))
}

fn is_hestia(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("app.hestia") || n == "hestia" || n.starts_with("hestia-") || n == "lifestream"
}

const HESTIA: &str = "This is Hestia itself. Use its uninstall.sh if you want it gone";

// ---- planning ---------------------------------------------------------------------------------------------------------

fn run(env: &Env, argv: &[&str]) -> Result<Ran> {
    (env.run)(argv).with_context(|| format!("could not run {}", argv[0]))
}

/// The output of a read-only query that must succeed.
fn query(env: &Env, argv: &[&str], why: &str) -> Result<String> {
    let r = run(env, argv)?;
    if r.code != Some(0) {
        return refuse(why.to_string());
    }
    Ok(r.out)
}

fn package_ok(n: &str) -> bool {
    let (name, arch) = n.split_once(':').unwrap_or((n, "any"));
    name.len() > 1
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c))
        && !arch.is_empty()
        && arch.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

const APT_UNREADABLE: &str = "Hestia could not be sure what apt would remove, so it will not remove anything";

/// Every package `apt-get -s` says it would remove. Refused if it would install something, if a line cannot be read, or if
/// the count in apt's own summary differs from the lines read.
fn parse_simulation(out: &str) -> Result<BTreeMap<String, String>> {
    let mut gone = BTreeMap::new();
    let mut said: Option<usize> = None;
    for l in out.lines() {
        let mut w = l.split_whitespace();
        match w.next() {
            Some("Inst" | "Conf") => return refuse("Removing it would also install other software, so Hestia leaves it to the system's software tool"),
            Some("Remv" | "Purg") => {
                let Some(name) = w.next().filter(|n| package_ok(n)) else { return refuse(APT_UNREADABLE) };
                let version = w.next().filter(|v| v.starts_with('[')).map(|v| v.trim_matches(['[', ']']).to_string()).unwrap_or_default();
                gone.insert(name.to_string(), clean(&version));
            }
            _ => {}
        }
        // apt 2: "0 upgraded, 0 newly installed, 2 to remove and 0 not upgraded."; apt 3: "  Upgrading: 0, ..., Removing: 2, ..."
        if let Some(n) = l.split(" to remove").next().filter(|_| l.contains(" to remove and ")).and_then(|s| s.rsplit(' ').next()?.parse().ok()) {
            said = Some(n);
        }
        if let Some(n) = l.split("Removing: ").nth(1).filter(|_| l.contains("Upgrading: ")).and_then(|s| s.split(',').next()?.trim().parse().ok()) {
            said = Some(n);
        }
    }
    if said != Some(gone.len()) {
        return refuse(APT_UNREADABLE);
    }
    Ok(gone)
}

fn simulate(env: &Env, opts: &[&str], tail: &[&str]) -> Result<BTreeMap<String, String>> {
    let argv: Vec<&str> = [&["apt-get"], opts, &["-s"], tail].concat();
    parse_simulation(&query(env, &argv, APT_UNREADABLE)?)
}

fn packages(m: &BTreeMap<String, String>) -> Vec<Package> {
    m.iter().map(|(name, version)| Package { name: name.clone(), version: version.clone() }).collect()
}

fn some_names<'a>(names: impl Iterator<Item = &'a String>) -> String {
    let all: Vec<&str> = names.map(String::as_str).collect();
    match all.len() {
        0..=6 => all.join(", "),
        n => format!("{} and {} more", all[..6].join(", "), n - 6),
    }
}

/// The one package that owns the menu entry.
fn owner_of(env: &Env, path: &Path) -> Result<String> {
    const UNKNOWN: &str = "Hestia cannot tell how this was installed, so it will not remove it";
    let p = path.to_str().filter(|p| !p.contains(['*', '?', '[', '\\'])).map_or_else(|| refuse(UNKNOWN), Ok)?;
    let out = query(env, &["dpkg", "-S", p], UNKNOWN)?;
    let mut owners = BTreeSet::new();
    for l in out.lines().filter(|l| !l.starts_with("diversion ")) {
        if let Some((names, file)) = l.split_once(": /") {
            if file == p.trim_start_matches('/') {
                owners.extend(names.split(", ").map(str::to_string));
            }
        }
    }
    match owners.into_iter().collect::<Vec<_>>().as_slice() {
        [one] if package_ok(one) => Ok(one.clone()),
        _ => refuse(UNKNOWN),
    }
}

/// Refuse if any of these is essential, required, important, protected, or part of what the computer stands on. Returns
/// each installed copy under a name `dpkg` cannot mistake (a library may be installed for two architectures).
fn check_protected(env: &Env, names: &[&str]) -> Result<Vec<String>> {
    let named: Vec<String> = names.iter().filter(|n| protected_package(n)).map(|n| n.to_string()).collect();
    if !named.is_empty() {
        return refuse(format!("Removing it would take away part of your system ({}), so Hestia will not", some_names(named.iter())));
    }
    let argv: Vec<&str> = [&["dpkg-query", "-W", "-f=${Package}\\t${Architecture}\\t${Essential}\\t${Priority}\\t${Protected}\\t${Important}\\n"], names].concat();
    let out = query(env, &argv, APT_UNREADABLE)?;
    let rows: Vec<Vec<&str>> = out.lines().map(|l| l.split('\t').collect()).collect();
    let mut exact = Vec::new();
    for n in names {
        let copies = rows.iter().filter(|r| r.len() == 6 && r[0] == base_name(n)).count();
        let (name, arch) = n.split_once(':').map_or((*n, None), |(a, b)| (a, Some(b)));
        let mut found = false;
        for r in rows.iter().filter(|r| r.len() == 6 && r[0] == name && arch.is_none_or(|a| a == r[1])) {
            found = true;
            exact.push(if copies > 1 { format!("{name}:{}", r[1]) } else { n.to_string() });
            if r[2] == "yes" || matches!(r[3], "required" | "important") || r[4] == "yes" || r[5] == "yes" {
                return refuse(format!("The system marks {name} as something it needs, so Hestia will not remove it"));
            }
        }
        if !found {
            return refuse(APT_UNREADABLE);
        }
    }
    Ok(exact)
}

/// The visible applications these packages put in the menu, other than the one asked about.
fn other_apps(env: &Env, names: &[&str], me: &Path) -> Result<(BTreeSet<PathBuf>, Vec<String>)> {
    let argv: Vec<&str> = [&["dpkg", "-L"], names].concat();
    let out = query(env, &argv, APT_UNREADABLE)?;
    let files: BTreeSet<PathBuf> = out.lines().filter(|l| l.ends_with(".desktop")).map(PathBuf::from).collect();
    let others: BTreeSet<String> = all_entries(env).into_iter().filter(|(_, _, e)| e.visible && e.path != me && files.contains(&e.path)).map(|(_, _, e)| e.name).collect();
    Ok((files, others.into_iter().collect()))
}

fn apt_options(full: bool) -> Vec<&'static str> {
    let mut o = vec!["-o", "APT::Get::AutomaticRemove=false"];
    if !full {
        o.extend(["-o", "APT::Get::Purge=false"]);
    }
    o
}

fn plan_apt(env: &Env, p: &mut Plan, e: &Entry) -> Result<()> {
    let owner = owner_of(env, &e.path)?;
    p.source = "apt";
    p.target = Some(base_name(&owner).to_string());
    p.reinstall = format!("sudo apt install {}", base_name(&owner));
    if is_hestia(base_name(&owner)) {
        return refuse(HESTIA);
    }
    let (verb, opts) = (if p.full { "purge" } else { "remove" }, apt_options(p.full));
    // the app alone: anything else in this answer depends on it
    let alone = simulate(env, &opts, &[verb, &owner])?;
    p.packages = packages(&alone);
    let Some(owner) = alone.keys().find(|n| base_name(n) == base_name(&owner)).cloned() else { return refuse(APT_UNREADABLE) };
    if alone.len() > 1 {
        check_protected(env, &alone.keys().map(String::as_str).collect::<Vec<_>>())?;
        return refuse(format!("Removing it would also remove {}, which need it. Use the system's software tool if you want that", some_names(alone.keys().filter(|n| **n != owner))));
    }
    // the dependencies this leaves unused: not the ones that were already unused before
    let already = simulate(env, &opts, &["autoremove"])?;
    let without: Vec<&str> = opts.iter().copied().skip(2).collect();
    let with_deps = simulate(env, &without, &["--autoremove", verb, &owner])?;
    let mut names: Vec<&str> = vec![&owner];
    names.extend(with_deps.keys().filter(|n| **n != owner && !already.contains_key(*n)).map(String::as_str));
    // ask again with exactly the names that will be run
    let exact = simulate(env, &opts, &[&[verb], names.as_slice()].concat())?;
    p.packages = packages(&exact);
    if exact.keys().map(String::as_str).collect::<BTreeSet<_>>() != names.iter().copied().collect() {
        return refuse("Removing it would take more than the app and what only it used, so Hestia will not");
    }
    let installed = check_protected(env, &names)?;
    let (files, others) = other_apps(env, &installed.iter().map(String::as_str).collect::<Vec<_>>(), &e.path)?;
    if !others.is_empty() {
        p.warnings.push(format!("This also removes these applications: {}", some_names(others.iter())));
    }
    p.action = if p.full { "apt_purge" } else { "apt_remove" };
    p.command = [&["pkexec", "/usr/bin/apt-get"], opts.as_slice(), &[verb, "-y"], names.as_slice()].concat().iter().map(|s| s.to_string()).collect();
    p.asks_password = true;
    if p.full {
        p.warnings.push("Its system-wide settings are removed for good (apt purge), which may include data it keeps outside your home folder".into());
    }
    // the folders
    let removed: BTreeSet<PathBuf> = files.into_iter().chain([e.path.clone()]).collect();
    let (mut mine, mut others) = (claims(&p.id, e), BTreeSet::new());
    mine.insert(base_name(&owner).to_lowercase());
    for (id, _, other) in all_entries(env) {
        if !removed.contains(&other.path) {
            others.extend(claims(&id, &other));
        }
    }
    let (s, pkg, prog) = (stem(&p.id).to_string(), base_name(&owner).to_string(), program(&e.exec));
    let certain = move |name: &str| (name == s && s.matches('.').count() >= 2) || (name == pkg && (pkg == s || prog.as_deref() == Some(pkg.as_str())));
    p.data = named_folders(env, p.full, &mine, &others, &certain);
    Ok(())
}

fn folder(env: &Env, full: bool, abs: PathBuf, kind: &'static str, certain: bool, unsure: &'static str) -> Folder {
    let l = appdata::look(&env.world(), &abs);
    let ticked = certain && l.keep.is_none();
    let why = l.keep.unwrap_or(if certain { "the app's own folder" } else { unsure });
    let fate = match (full && ticked, kind) {
        (false, _) => "keep",
        (true, "cache") => "delete",
        (true, _) => "trash",
    };
    Folder { path: crate::tilde(&abs, env.home), kind, bytes: l.bytes, size_complete: l.complete, ticked, fate, why, saves: l.saves, abs, identity: l.identity }
}

/// The settings, data, cache and state folders that carry one of the app's names. A folder is ticked only when the name is
/// certainly this app's and no other installed application could mean it.
fn named_folders(env: &Env, full: bool, mine: &BTreeSet<String>, others: &BTreeSet<String>, certain: &dyn Fn(&str) -> bool) -> Vec<Folder> {
    let mut out = Vec::new();
    for (base, kind) in [(".config", "config"), (".local/share", "data"), (".cache", "cache"), (".local/state", "state")] {
        let mut found: Vec<(String, PathBuf)> = fs::read_dir(env.home.join(base))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|f| f.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
            .map(|f| (f.file_name().to_string_lossy().into_owned(), f.path()))
            .filter(|(n, _)| mine.contains(&n.to_lowercase()))
            .collect();
        found.sort();
        for (name, abs) in found {
            let shared = others.contains(&name.to_lowercase());
            let unsure = if shared { "another installed application may use it too" } else { "only the name matches, so it may not be this app's" };
            out.push(folder(env, full, abs, kind, certain(&name) && !shared, unsure));
        }
    }
    out
}

fn plan_flatpak(env: &Env, p: &mut Plan, e: &Entry, user: bool) -> Result<()> {
    p.source = "flatpak";
    let app = e.flatpak.clone().unwrap_or_else(|| stem(&p.id).to_string());
    // flatpak names every exported entry after its application: an entry that names another one is not believed
    let named_after = |s: &str, app: &str| s.strip_prefix(app).is_some_and(|r| r.is_empty() || r.starts_with('.'));
    const ODD: &str = "Hestia cannot tell which Flatpak application this is, so it will not remove it";
    if !(named_after(stem(&p.id), &app) && app.matches('.').count() >= 2 && app.starts_with(|c: char| c.is_ascii_alphabetic()) && app.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))) {
        return refuse(ODD);
    }
    p.target = Some(app.clone());
    if is_hestia(&app) {
        return refuse(HESTIA);
    }
    if app == "org.gnome.Software" {
        return refuse("This is your software store, so Hestia will not remove it");
    }
    let scope = if user { "--user" } else { "--system" };
    let shown = query(env, &["flatpak", "info", scope, "--show-ref", &app], ODD)?;
    let parts: Vec<&str> = shown.trim().split('/').collect();
    let ["app", name, _, branch] = parts.as_slice() else { return refuse(ODD) };
    if *name != app {
        return refuse(ODD);
    }
    p.packages = vec![Package { name: app.clone(), version: clean(branch) }];
    let origin = query(env, &["flatpak", "info", scope, "--show-origin", &app], ODD)?;
    let origin = origin.trim();
    p.reinstall = if !origin.is_empty() && !origin.starts_with('-') && origin.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        format!("flatpak install {scope} {origin} {app}")
    } else {
        format!("flatpak install {scope} {app}")
    };
    p.action = "flatpak_uninstall";
    p.command = ["flatpak", "uninstall", scope, "-y", "--noninteractive", &app].map(String::from).to_vec();
    p.asks_password = !user;
    let data = env.home.join(".var/app").join(&app);
    if fs::symlink_metadata(&data).is_ok() {
        // the same application installed both for everyone and for this person shares one data folder
        let twice = all_entries(env).iter().any(|(id, kind, _)| *kind == if user { Dir::FlatpakSystem } else { Dir::FlatpakUser } && named_after(stem(id), &app));
        p.data.push(folder(env, p.full, data, "sandbox", !twice, "another installed copy of it uses this too"));
    }
    Ok(())
}

/// Where snap keeps one person's data, and where Hestia sets it aside while snap removes the program.
fn snap_data(home: &Path, name: &str) -> [(PathBuf, PathBuf); 2] {
    ["snap", ".snap/data"].map(|b| (home.join(b).join(name), home.join(b).join(format!(".{name}.hestia-kept"))))
}

fn plan_snap(env: &Env, p: &mut Plan, e: &Entry) -> Result<()> {
    p.source = "snap";
    let name = e.snap.clone().unwrap_or_else(|| stem(&p.id).split('_').next().unwrap_or("").to_string());
    const ODD: &str = "Hestia cannot tell which snap this is, so it will not remove it";
    // snapd names every entry after its snap: an entry that names another one is not believed
    let file = stem(&p.id).split(['_', '+']).next();
    if !(file == name.split('_').next() && name.len() > 1 && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit()) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')) {
        return refuse(ODD);
    }
    p.target = Some(name.clone());
    if is_hestia(&name) {
        return refuse(HESTIA);
    }
    if protected_snap(&name) {
        return refuse("Other software, or the system, runs on this snap, so Hestia will not remove it");
    }
    let out = query(env, &["snap", "list", &name], ODD)?;
    let Some(row) = out.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).find(|r| r.first() == Some(&name.as_str())) else { return refuse(ODD) };
    let notes: Vec<&str> = row.get(5).map_or_else(Vec::new, |n| n.split(',').collect());
    if notes.iter().any(|n| ["base", "core", "gadget", "kernel", "os", "snapd"].contains(n)) {
        return refuse("Other software, or the system, runs on this snap, so Hestia will not remove it");
    }
    p.packages = vec![Package { name: name.clone(), version: clean(row.get(1).unwrap_or(&"")) }];
    p.reinstall = format!("sudo snap install {name}{}", if notes.contains(&"classic") { " --classic" } else { "" });
    if let Some((_, aside)) = snap_data(env.home, &name).iter().find(|(_, a)| fs::symlink_metadata(a).is_ok()) {
        return refuse(format!("An earlier uninstall left your data at {}. Move it back first", crate::tilde(aside, env.home)));
    }
    p.action = "snap_remove";
    let purge: &[&str] = if p.full { &["--purge"] } else { &[] };
    p.command = [&["pkexec", "/usr/bin/snap", "remove"], purge, &[name.as_str()]].concat().iter().map(|s| s.to_string()).collect();
    p.asks_password = true;
    p.warnings.push(if p.full {
        "Its system-wide data is deleted for good".into()
    } else {
        "Snap keeps a copy of its system-wide data for a while; your own data stays where it is".into()
    });
    for (data, _) in snap_data(env.home, &name) {
        if fs::symlink_metadata(&data).is_ok() {
            p.data.push(folder(env, p.full, data, "sandbox", true, ""));
        }
    }
    Ok(())
}

fn plan_steam(p: &mut Plan, appid: u64) {
    p.source = "steam";
    p.target = Some(appid.to_string());
    p.action = "steam_handover";
    p.handover = Some(format!("steam://uninstall/{appid}"));
    p.reinstall = "install it again from your Steam library".into();
    p.warnings.push("Steam asks you to confirm and removes the game itself; Hestia deletes no game files".into());
    p.warnings.push("Saved games: check that Steam Cloud has them, or copy them, before you confirm in Steam".into());
}

fn plan_local(env: &Env, p: &mut Plan, e: &Entry) -> Result<()> {
    p.source = "local_entry";
    if program(&e.exec).is_some_and(|x| is_hestia(&x)) {
        return refuse(HESTIA);
    }
    let meta = fs::symlink_metadata(&e.path)?;
    if !e.path.starts_with(env.home) || e.path.parent().is_none_or(|d| appdata::through_a_link(env.home, d)) || meta.dev() != fs::metadata(env.data_home)?.dev() {
        return refuse("This launcher is in a folder Hestia will not move things out of (a link, or another disk)");
    }
    p.action = "trash_launcher";
    p.launcher = Some(crate::tilde(&e.path, env.home));
    p.launcher_at = Some(e.path.clone());
    p.launcher_hash = sha(fs::read(&e.path)?.as_slice());
    p.reinstall = "restore it from the Trash".into();
    p.warnings.push("Only the launcher goes to the Trash. The program it starts stays where it is".into());
    let entries = all_entries(env);
    if entries.iter().any(|(id, kind, _)| *id == p.id && *kind != Dir::Home) {
        p.warnings.push("This is your own copy of a launcher: the installed application stays, and shows in the list again".into());
    }
    // nothing is certain for a hand-made launcher, so every folder is listed and none is ticked
    let others: BTreeSet<String> = entries.iter().filter(|(_, _, o)| o.path != e.path).flat_map(|(id, _, o)| claims(id, o)).collect();
    p.data = named_folders(env, p.full, &claims(&p.id, e), &others, &|_| false);
    for f in &mut p.data {
        if f.why.starts_with("only the name") {
            f.why = "the program this launcher starts stays installed";
        }
    }
    Ok(())
}

fn sha(b: &[u8]) -> String {
    Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

/// Everything that decides what `remove` does. Sizes are left out: a cache grows while the person reads the list.
fn digest(p: &Plan) -> String {
    let data: Vec<Value> = p.data.iter().map(|f| json!([f.path, f.kind, f.ticked, f.fate, f.identity])).collect();
    let v = json!([p.id, p.name, p.source, p.full, p.target, p.action, p.command, p.packages, data, p.launcher, p.launcher_hash, p.handover, p.warnings]);
    sha(v.to_string().as_bytes())
}

/// What the id stands for, and the name to show.
enum Kind {
    Steam(u64),
    Shortcut,
    Entry(Box<Entry>, Dir),
}

const SHORTCUT: &str = "Steam deletes a non-Steam game's Proton folder, with its saved games, when it is removed, so Hestia does not offer it. You can remove it in Steam";

fn resolve(env: &Env, id: &str) -> Result<(String, Kind)> {
    const NONE: &str = "There is no application with that id";
    if let Some(n) = id.strip_prefix("steam-shortcut:") {
        n.parse::<u32>().ok().map_or_else(|| refuse(NONE), Ok)?;
        return Ok(("A non-Steam game".into(), Kind::Shortcut));
    }
    if let Some(n) = id.strip_prefix("steam:") {
        let appid: u64 = n.parse().ok().map_or_else(|| refuse(NONE), Ok)?;
        let name = steam_game(env.home, appid).map_or_else(|| refuse("That Steam game is not installed"), Ok)?;
        return Ok((name, Kind::Steam(appid)));
    }
    if !id.ends_with(".desktop") || id.starts_with('.') || id.contains('/') || id.chars().any(char::is_control) {
        return refuse(NONE);
    }
    for (dir, kind) in env.dirs {
        let Some(e) = read_entry(&dir.join(id)).filter(|e| e.visible) else { continue };
        return Ok(match steam_id_in(&e.exec) {
            Some(n) if n > u32::MAX as u64 => (e.name, Kind::Shortcut),
            Some(n) if steam_game(env.home, n).is_some() => (e.name, Kind::Steam(n)),
            _ => (e.name.clone(), Kind::Entry(Box::new(e), *kind)),
        });
    }
    refuse(NONE)
}

/// Say where an application came from and everything that removing it would take. Read-only. A refusal about a real
/// application is part of the plan (`removable: false`); an id that names nothing is an error.
pub fn plan(env: &Env, id: &str, full: bool) -> Result<Plan> {
    let (name, kind) = resolve(env, id)?;
    let mut p = Plan { id: id.to_string(), name, source: "unknown", full, action: "none", ..Default::default() };
    let game = matches!(&kind, Kind::Entry(e, _) if e.categories.split(';').any(|c| c == "Game"));
    let filled = match kind {
        Kind::Shortcut => {
            p.source = "steam_shortcut";
            refuse(SHORTCUT)
        }
        Kind::Steam(appid) => {
            plan_steam(&mut p, appid);
            Ok(())
        }
        Kind::Entry(_, _) if is_hestia(stem(id)) => refuse(HESTIA),
        Kind::Entry(e, dir) => match dir {
            Dir::FlatpakUser => plan_flatpak(env, &mut p, &e, true),
            Dir::FlatpakSystem => plan_flatpak(env, &mut p, &e, false),
            Dir::Snap => plan_snap(env, &mut p, &e),
            Dir::System => plan_apt(env, &mut p, &e),
            Dir::Home => plan_local(env, &mut p, &e),
        },
    };
    match filled {
        Ok(()) => {
            if p.data.iter().any(|f| f.saves) || (game && !p.data.is_empty()) {
                let at: Vec<String> = p.data.iter().filter(|f| f.saves).map(|f| f.path.clone()).collect();
                p.warnings.push(if at.is_empty() { "This is a game: its saved games may be in the folders listed".into() } else { format!("Saved games are in {}", some_names(at.iter())) });
            }
            if p.data.iter().any(|f| f.fate == "trash") {
                p.warnings.push("Close it first. Things you made with it (notes, projects) may be in these folders: they go to the Trash, where you can get them back".into());
            }
            p.removable = true;
            p.digest = digest(&p);
        }
        Err(e) => {
            let Some(r) = e.downcast_ref::<Refused>() else { return Err(e) };
            p.refusal = Some(r.0.clone());
            p.action = "none";
            p.command.clear();
            p.data.clear();
        }
    }
    Ok(p)
}

// ---- removing ---------------------------------------------------------------------------------------------------------

fn journal(env: &Env) -> Result<fs::File> {
    fs::create_dir_all(env.stream)?;
    fs::OpenOptions::new().create(true).append(true).open(env.stream.join(JOURNAL)).context("the record of uninstalls could not be written, so nothing was removed")
}

fn last_line(s: &str) -> String {
    clean(s.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("it did not say why"))
}

/// Run the plan's own command. pkexec answers 126 or 127 when the password prompt is closed or refused.
fn run_command(env: &Env, p: &Plan) -> Result<()> {
    let argv: Vec<&str> = p.command.iter().map(String::as_str).collect();
    let r = run(env, &argv)?;
    match r.code {
        Some(0) => Ok(()),
        Some(126 | 127) if argv[0] == "pkexec" => fail("cancelled", "The password prompt was closed or refused, so nothing was removed"),
        _ => fail("other", format!("The system could not remove it, and your data was not touched: {}", last_line(&r.err))),
    }
}

/// snap deletes a person's data along with the program, so it is moved aside first and put back after, whatever happens.
fn run_snap(env: &Env, p: &Plan, problems: &mut Vec<String>) -> Result<()> {
    let name = p.target.clone().unwrap_or_default();
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut result = Ok(());
    for (data, aside) in snap_data(env.home, &name) {
        if fs::symlink_metadata(&data).is_err() {
            continue;
        }
        if fs::symlink_metadata(&aside).is_ok() || fs::rename(&data, &aside).is_err() {
            result = fail("other", "Your data for it could not be set aside first, so nothing was removed");
            break;
        }
        moved.push((data, aside));
    }
    if result.is_ok() {
        result = run_command(env, p);
    }
    for (data, aside) in moved {
        // never over something that appeared in the meantime
        if fs::symlink_metadata(&data).is_ok() || fs::rename(&aside, &data).is_err() {
            problems.push(format!("Your data is safe at {}: move it back to {} yourself", crate::tilde(&aside, env.home), crate::tilde(&data, env.home)));
        }
    }
    if let (Err(e), false) = (&result, problems.is_empty()) {
        return fail("other", format!("{e}. {}", problems.join(". ")));
    }
    result
}

/// Plan again and, only if it is the plan the person saw (`digest`), do it. Writes JSON events to `out`.
pub fn remove(env: &Env, id: &str, digest: &str, full: bool, out: &mut dyn Write) -> Result<()> {
    let p = plan(env, id, full)?;
    if !p.removable {
        return refuse(p.refusal.clone().unwrap_or_default());
    }
    if p.digest != digest {
        return fail("changed", "What would be removed has changed since you looked, so nothing was removed. Look at the list again");
    }
    let mut record = journal(env)?;
    let batch = env.now.to_rfc3339_opts(SecondsFormat::Nanos, true);
    crate::auth::emit(out, json!({"event": "removing", "name": p.name, "asks_password": p.asks_password}));
    let mut line = json!({"batch": batch, "kind": "app_removed", "name": p.name, "source": p.source, "target": p.target, "packages": p.packages, "full": p.full, "reinstall": p.reinstall, "actor": "you"});

    if let Some(url) = &p.handover {
        if run(env, &["gio", "open", url])?.code != Some(0) {
            return fail("other", "Steam could not be opened. Open Steam and uninstall the game there");
        }
        line["kind"] = "app_uninstall_asked".into();
        writeln!(record, "{line}")?;
        crate::auth::emit(out, json!({"event": "handover", "name": p.name, "url": url, "batch": batch}));
        return Ok(());
    }

    let (mut trashed, mut problems) = (Vec::<Trashed>::new(), Vec::<String>::new());
    let (mut in_trash, mut deleted, mut kept) = (Vec::new(), Vec::new(), Vec::new());
    match p.action {
        "trash_launcher" => {
            let at = p.launcher_at.clone().context("no launcher")?;
            trashed.push(appdata::trash(env.data_home, &at, &at, env.now)?);
            in_trash.push(json!({"path": p.launcher, "bytes": 0}));
        }
        "snap_remove" => run_snap(env, &p, &mut problems)?,
        _ => run_command(env, &p)?,
    }
    for f in &p.data {
        if f.fate == "keep" {
            kept.push(f.path.clone());
            continue;
        }
        // the removal took a while (the password prompt waits for the person): look again before touching anything
        let now = appdata::look(&env.world(), &f.abs);
        if now.keep.is_some() || now.identity != f.identity {
            if fs::symlink_metadata(&f.abs).is_ok() {
                problems.push(format!("{} changed while this ran, so it was left alone", f.path));
                kept.push(f.path.clone());
            }
            continue;
        }
        let entry = json!({"path": f.path, "bytes": now.bytes});
        let done = if f.fate == "delete" {
            fs::remove_dir_all(&f.abs).map(|()| deleted.push(entry)).map_err(anyhow::Error::from)
        } else {
            appdata::trash(env.data_home, &f.abs, &f.abs, env.now).map(|t| {
                trashed.push(t);
                in_trash.push(entry);
            })
        };
        if let Err(e) = done {
            problems.push(format!("{} could not be removed: {e:#}", f.path));
        }
    }
    line["trashed"] = serde_json::to_value(&trashed)?;
    line["deleted"] = deleted.iter().map(|d| d["path"].clone()).collect::<Vec<_>>().into();
    writeln!(record, "{line}")?;
    crate::auth::emit(out, json!({"event": "removed", "name": p.name, "batch": batch, "trashed": in_trash, "deleted": deleted, "kept": kept, "problems": problems, "reinstall": p.reinstall}));
    Ok(())
}

/// "Empty now": delete for good what one uninstall put in the Trash, and nothing else there.
pub fn empty_trash(env: &Env, batch: &str, out: &mut dyn Write) -> Result<()> {
    let text = fs::read_to_string(env.stream.join(JOURNAL)).unwrap_or_default();
    let line = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["kind"] == "app_removed" && v["batch"].as_str() == Some(batch));
    let Some(line) = line else { return refuse("Hestia has no record of that uninstall") };
    let trashed: Vec<Trashed> = serde_json::from_value(line["trashed"].clone()).unwrap_or_default();
    let mut record = journal(env)?;
    let (mut count, mut skipped) = (0usize, Vec::new());
    for t in &trashed {
        match appdata::empty_one(&env.world(), t) {
            Ok(()) => count += 1,
            Err(e) => skipped.push(json!({"path": crate::tilde(Path::new(&t.original), env.home), "why": format!("{e:#}")})),
        }
    }
    writeln!(record, "{}", json!({"batch": env.now.to_rfc3339_opts(SecondsFormat::Nanos, true), "kind": "app_trash_emptied", "of": batch, "count": count}))?;
    crate::auth::emit(out, json!({"event": "emptied", "count": count, "skipped": skipped}));
    Ok(())
}

// ---- command line -----------------------------------------------------------------------------------------------------

fn with_system<T>(stream: &Path, f: impl FnOnce(&Env) -> Result<T>) -> Result<T> {
    let home = crate::home()?;
    let data_home = crate::share_dir().context("no data folder")?;
    let home_repo = crate::settings_home().unwrap_or_else(|| home.join("Home"));
    let mounts = appdata::mount_points(&fs::read_to_string("/proc/self/mountinfo").context("could not read the list of disks")?);
    let dirs = standard_dirs(&home);
    f(&Env { home: &home, data_home: &data_home, stream, dirs: &dirs, home_repo: Some(&home_repo), mounts: &mounts, run: &system_run, now: Utc::now() })
}

/// One `failed` JSON line and exit code 1.
fn report(r: Result<()>) -> Result<()> {
    let Err(e) = r else { return Ok(()) };
    let (kind, message) = match (e.downcast_ref::<Refused>(), e.downcast_ref::<Failed>()) {
        (Some(r), _) => ("refused", r.0.clone()),
        (_, Some(f)) => (f.kind, f.message.clone()),
        _ => ("other", format!("{e:#}")),
    };
    crate::auth::emit(&mut std::io::stdout(), json!({"event": "failed", "kind": kind, "message": message}));
    std::process::exit(1);
}

pub fn cmd_plan(id: &str, full: bool, stream: &Path) -> Result<()> {
    report(with_system(stream, |env| {
        println!("{}", serde_json::to_string(&plan(env, id, full)?)?);
        Ok(())
    }))
}

pub fn cmd_remove(id: &str, digest: &str, full: bool, stream: &Path) -> Result<()> {
    report(with_system(stream, |env| remove(env, id, digest, full, &mut std::io::stdout())))
}

pub fn cmd_empty_trash(batch: &str, stream: &Path) -> Result<()> {
    report(with_system(stream, |env| empty_trash(env, batch, &mut std::io::stdout())))
}

#[cfg(test)]
#[path = "apps_tests.rs"]
mod tests;
