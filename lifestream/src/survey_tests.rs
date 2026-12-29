//! `survey`, in temporary home folders only.

use super::*;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::{Command, Stdio};

/// In every file's contents: it must never appear in any output.
const SENTINEL: &str = "SENTINEL-CONTENTS-7f3a";

fn fresh() -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("ls-survey-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn put(home: &Path, rel: &str, text: &str) {
    let p = home.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, format!("{text}{SENTINEL}")).unwrap();
}

fn big(home: &Path, rel: &str, len: u64) {
    let p = home.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::File::create(p).unwrap().set_len(len).unwrap();
}

/// A fake computer: an empty temp home, and system folders in another temp folder.
fn computer() -> Computer {
    let (home, sys) = (fresh(), fresh());
    for d in ["apps", "bin", "dpkg", "snap", "flatpak"] {
        fs::create_dir_all(sys.join(d)).unwrap();
    }
    let at = Where { home, os: ("ubuntu".into(), "26.10".into()), app_dirs: vec![sys.join("apps")], bin_dirs: vec![sys.join("bin")] };
    Computer { at, dpkg_info: sys.join("dpkg"), snap_dir: sys.join("snap"), flatpak_dirs: vec![sys.join("flatpak")] }
}

fn run(c: &Computer) -> Report {
    survey(c, &c.at.home.join(".local/share"), Budget::default()).unwrap()
}

fn get<'a>(r: &'a Report, rel: &str) -> &'a Area {
    r.areas.iter().find(|a| a.rel == rel).unwrap_or_else(|| panic!("no area {rel}: {:?}", r.areas.iter().map(|a| &a.rel).collect::<Vec<_>>()))
}

fn has(r: &Report, rel: &str) -> bool {
    r.areas.iter().any(|a| a.rel == rel)
}

fn list(home: &Path, lines: &str) {
    let p = home.join("Home/applications/linux/ubuntu/26.10/capture-paths.txt");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, lines).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@t.t", "-c", "user.name=t", "-c", "commit.gpgsign=false"]).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
    assert!(ok, "git {args:?}");
}

#[test]
fn every_class_is_told_apart_with_a_plain_sentence() {
    let c = computer();
    let h = &c.at.home;
    put(h, ".bashrc", "alias l=ls\n");
    put(h, ".zshrc", "x\n");
    put(h, ".ssh/id_ed25519", "k");
    put(h, ".config/gh/hosts.yml", "t");
    put(h, ".config/htop/htoprc", "h");
    put(h, ".config/mpv/mpv.conf", "vo=gpu\n");
    put(h, "Videos/a.mkv", "v");
    put(h, ".local/share/Steam/steamapps/common/game/data.pak", "g");
    put(h, "snap/steam/common/x", "g");
    put(h, ".cache/thumb/1", "c");
    put(h, "Documents/letter.odt", "l");
    put(h, "notes.txt", "n");
    put(h, ".local/share/hestia/skipped.jsonl", "");
    fs::write(h.join(".local/share/hestia/skipped.jsonl"), "{\"why\":\"too_large\",\"path\":\".config/mpv/huge.bin\",\"since\":1,\"bytes\":99000000,\"limit\":52428800}\n{\"why\":\"private_by_rule\",\"path\":\".config/mpv/api_token\",\"since\":1}\n{\"why\":\"private_by_rule\",\"path\":\".ssh/config\",\"since\":1}\n").unwrap();
    list(h, "~/.bashrc\n~/.config/mpv\n~/.ssh\n~/.config\n");
    let r = run(&c);
    let class = |p: &str| get(&r, p).class;
    assert_eq!(class(".bashrc"), Class::BackedUp);
    assert_eq!(class(".config/mpv"), Class::BackedUp);
    assert_eq!(class(".zshrc"), Class::Uncovered);
    assert_eq!(class(".config/htop"), Class::Uncovered);
    assert_eq!(class(".ssh"), Class::Private, "a listed private path covers nothing");
    assert_eq!(class(".config/gh"), Class::Private);
    assert_eq!(class(".local/share/hestia"), Class::Private);
    for p in ["Videos", ".local/share/Steam", "snap/steam", ".cache"] {
        assert_eq!(class(p), Class::Bulk, "{p}");
        assert!(get(&r, p).bytes.unwrap() > 0 && !get(&r, p).suggest, "{p}: sized, never suggested");
    }
    assert_eq!(class("Documents"), Class::Uncovered);
    assert_eq!(class(".config/mpv/huge.bin"), Class::LeftOut);
    assert_eq!(get(&r, ".config/mpv/huge.bin").why, "94 MB is over the 50 MB limit");
    assert_eq!(class(".config/mpv/api_token"), Class::Private);
    assert!(!has(&r, ".ssh/config"), "nothing more is said about what is inside a private folder");
    assert!(!has(&r, ".config") && !has(&r, ".local"), "folders that only hold things are opened, not listed");
    assert!(get(&r, ".zshrc").suggest && get(&r, ".config/htop").suggest);
    for a in &r.areas {
        assert!(!a.why.is_empty() && !a.why.ends_with('.'), "{a:?}");
        assert!(!a.suggest || a.class == Class::Uncovered, "{a:?}");
        assert!(a.class != Class::Private || a.bytes.is_none(), "{a:?}");
    }
    assert!(!get(&r, "Documents").suggest && !get(&r, "notes.txt").suggest, "documents are the person's call, not a setting");
    assert!(!r.partial);
    let s = r.summary();
    assert_eq!(s["totals"]["private"]["areas"], 4);
    assert_eq!(s["totals"]["bulk"]["areas"], 4);
    assert_eq!(s["suggested"], 2);
    assert_eq!(render(&r, 3).lines().count(), 4, "at most limit areas, then the summary of everything");
    assert_eq!(serde_json::from_str::<Value>(render(&r, 1).lines().last().unwrap()).unwrap()["totals"], s["totals"]);
}

#[test]
fn private_places_are_never_entered_or_measured() {
    let c = computer();
    let h = &c.at.home;
    for i in 0..50 {
        put(h, &format!(".ssh/inside-ssh-{i}"), "k");
    }
    put(h, "Work/ok.txt", "x");
    big(h, "Work/passwords/inside-passwords.bin", 1 << 20);
    big(h, "Work/inside-vault.kdbx", 1 << 20);
    put(h, "Taxes/inside-taxes.pdf", "t");
    put(h, "Home/manifest/rules.toml", "");
    fs::write(h.join("Home/manifest/rules.toml"), "[[rule]]\nsensitive = true\npath = \"Taxes\"\n").unwrap();
    let r = run(&c);
    assert_eq!(get(&r, "Taxes").class, Class::Private, "the person's own never-read path");
    assert_eq!(get(&r, ".ssh").class, Class::Private);
    let work = get(&r, "Work");
    assert_eq!(work.bytes, Some(1 + SENTINEL.len() as u64), "private things inside are not counted");
    assert!(!work.suggest);
    // ok.txt, passwords, inside-vault.kdbx in Work, and the few names outside the private folders: not the 50 in .ssh
    assert!(r.entries < 20, "{}", r.entries);
    let out = render(&r, MAX_LIMIT);
    for n in ["inside-ssh", "inside-passwords", "inside-vault", "inside-taxes"] {
        assert!(!out.contains(n), "{n}: {out}");
    }
    // the sentinel check: folders that cannot be opened; trying to would be noticed
    let locked = ["Work/passwords", ".ssh", "Taxes"];
    for p in locked {
        fs::set_permissions(h.join(p), fs::Permissions::from_mode(0o000)).unwrap();
    }
    let mut walk = Walk { deadline: Instant::now() + Duration::from_secs(60), left: 1000, seen: 0, per_area: 1000, dev: fs::metadata(h).unwrap().dev(), partial: false, mine: vec!["Taxes".into()] };
    let inside_work = walk.measure(&h.join("Work"), "Work").unwrap();
    let whole = walk.measure(h, "x").unwrap(); // as `x/...`: only names decide, so .ssh is private below x too
    let again = run(&c);
    for p in locked {
        fs::set_permissions(h.join(p), fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(inside_work.private_inside && !inside_work.unreadable_inside, "a private folder was opened");
    assert!(whole.entries > 0);
    assert!(again.areas.iter().all(|a| !a.why.contains("cannot open")));
}

#[test]
fn links_are_never_followed_and_loops_end() {
    let c = computer();
    let h = &c.at.home;
    let outside = fresh();
    big(&outside, "huge.bin", 1 << 30);
    put(&outside, "outside-name", "o");
    put(h, "Documents/a", "");
    symlink(h, h.join("Documents/loop")).unwrap();
    symlink(".", h.join("Documents/self")).unwrap();
    symlink("..", h.join("up")).unwrap();
    symlink(&outside, h.join("elsewhere")).unwrap();
    symlink(&outside, h.join("Documents/elsewhere")).unwrap();
    let r = run(&c);
    assert_eq!(get(&r, "Documents").bytes, Some(SENTINEL.len() as u64));
    for p in ["up", "elsewhere"] {
        let a = get(&r, p);
        assert_eq!((a.class, a.bytes, a.suggest), (Class::Uncovered, None, false), "{p}");
    }
    assert!(!render(&r, MAX_LIMIT).contains("outside-name") && !r.partial);
}

#[test]
fn another_filesystem_is_not_entered() {
    let c = computer();
    put(&c.at.home, "Documents/a", "x");
    let dev = fs::metadata(&c.at.home).unwrap().dev();
    let r = survey_on(&c, &c.at.home.join(".local/share"), Budget::default(), dev.wrapping_add(1)).unwrap();
    let a = get(&r, "Documents");
    assert_eq!(a.bytes, None);
    assert!(a.why.starts_with("Another drive"));
}

#[test]
fn a_used_up_budget_says_partial_and_never_guesses_a_size() {
    let c = computer();
    for i in 0..40 {
        put(&c.at.home, &format!("Documents/f{i}"), "x");
        put(&c.at.home, &format!(".local/share/Steam/steamapps/f{i}"), "x");
    }
    put(&c.at.home, ".zshrc", "x");
    let share = c.at.home.join(".local/share");
    let r = survey(&c, &share, Budget { entries: 20, ..Budget::default() }).unwrap();
    assert!(r.partial && r.entries <= 20, "{}", r.entries);
    assert_eq!(get(&r, "Documents").bytes, None);
    assert_eq!(r.summary()["partial"], true);
    let r = survey(&c, &share, Budget { time: Duration::ZERO, ..Budget::default() }).unwrap();
    assert!(r.partial && r.entries == 0);
    // one enormous area does not use up the others
    let r = survey(&c, &share, Budget { per_area: 10, ..Budget::default() }).unwrap();
    assert!(r.partial);
    assert_eq!(get(&r, ".local/share/Steam").bytes, None);
    assert!(get(&r, ".local/share/Steam").why.ends_with("too big to measure in one go"));
    assert_eq!(get(&r, "Documents").bytes, None);
    assert!(get(&r, ".zshrc").bytes.is_some() && get(&r, ".zshrc").suggest);
}

#[test]
fn large_data_is_measured_last() {
    let c = computer();
    for i in 0..30 {
        put(&c.at.home, &format!(".cache/f{i}"), "x");
    }
    put(&c.at.home, "zz/a", "x");
    let r = survey(&c, &c.at.home.join(".local/share"), Budget { entries: 10, ..Budget::default() }).unwrap();
    assert!(get(&r, "zz").bytes.is_some(), "what a person can act on is measured before caches");
    assert_eq!(get(&r, ".cache").bytes, None);
}

#[test]
fn hostile_names_are_null_and_every_line_is_json() {
    let c = computer();
    let h = &c.at.home;
    for n in [&b"new\nline"[..], b"esc\x1b[31m", "rtl\u{202e}gpj".as_bytes(), b"back\\slash", b"bad\xff\xfeutf8", b"quote\"d"] {
        fs::write(h.join(std::ffi::OsStr::from_bytes(n)), "x").unwrap();
    }
    fs::write(h.join("a".repeat(250)), "x").unwrap();
    let r = run(&c);
    assert_eq!(r.areas.len(), 7);
    assert_eq!(r.areas.iter().filter(|a| a.path.is_none()).count(), 6, "{:?}", r.areas);
    assert!(r.areas.iter().all(|a| a.path.is_some() || !a.suggest));
    let out = render(&r, MAX_LIMIT);
    assert_eq!(out.lines().count(), 8);
    for l in out.lines() {
        serde_json::from_str::<Value>(l).unwrap();
        assert!(!l.chars().any(|c| c.is_control() || c == '\u{202e}'), "{l:?}");
    }
}

#[test]
fn no_file_contents_are_printed_or_cached_and_the_cache_is_private() {
    let c = computer();
    let h = &c.at.home;
    for p in [".bashrc", ".zshrc", ".env", "Documents/a.txt", ".config/app/settings.ini", ".ssh/id_rsa"] {
        put(h, p, "ghp_0123456789");
    }
    list(h, "~/.bashrc\n");
    let share = h.join(".local/share");
    let r = run(&c);
    cache(&share, &h.join("Home"), &r).unwrap();
    cache(&share, &h.join("Home"), &r).unwrap(); // written again over the old one
    let f = share.join("hestia/survey.json");
    assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
    let kept = fs::read_to_string(&f).unwrap();
    for text in [render(&r, MAX_LIMIT), kept.clone()] {
        assert!(!text.contains(SENTINEL) && !text.contains("ghp_"), "{text}");
    }
    let v: Value = serde_json::from_str(&kept).unwrap();
    assert!(v["at"].is_string() && v["areas"].as_array().unwrap().len() == r.areas.len() && v["summary"]["totals"].is_object());
    assert_eq!(fs::read_dir(share.join("hestia")).unwrap().count(), 1, "no temporary file is left");
    // never inside the home repository
    fs::create_dir_all(h.join("Home")).unwrap();
    assert!(cache(&h.join("Home/share"), &h.join("Home"), &r).is_err());
    assert!(!h.join("Home/share").exists());
    assert!(deny::capture_refused(".local/share/hestia/survey.json") && deny::capture_refused(".local/share/hestia"));
}

#[test]
fn only_small_settings_without_sign_ins_are_suggested() {
    let c = computer();
    let h = &c.at.home;
    put(h, ".config/good/app.conf", "a");
    put(h, ".config/browsery/Cookies", "c");
    put(h, ".config/dbapp/state.sqlite", "d");
    put(h, ".config/hub", "h");
    put(h, ".config/dconf/user", "d");
    put(h, ".config/mailer/passwd", "m");
    put(h, ".config/obs-studio/basic.ini", "o");
    put(h, ".config/withkey/client.pem", "p");
    put(h, ".config/withkey/a.conf", "p");
    big(h, ".config/large/blob", SUGGEST_BYTES + 1);
    for i in 0..=SUGGEST_ENTRIES {
        big(h, &format!(".config/many/f{i}"), 1);
    }
    put(h, ".config/deep/1/2/3/4/f", "d");
    fs::create_dir_all(h.join(".config/empty")).unwrap();
    put(h, ".local/share/recently-used.xbel", "r");
    put(h, ".local/share/fonts/a.ttf", "f");
    put(h, "project/.git/HEAD", "ref");
    let r = run(&c);
    let suggested: Vec<&str> = r.areas.iter().filter(|a| a.suggest).map(|a| a.rel.as_str()).collect();
    assert_eq!(suggested.len(), 2, "{suggested:?}");
    assert!(get(&r, ".config/good").suggest && get(&r, ".local/share/fonts").suggest);
    assert!(get(&r, "project").why.starts_with("A code project"));
    assert!(get(&r, ".config/browsery").why.contains("sign-ins"));
    assert!(get(&r, ".config/large").why.contains("too big"));
}

#[test]
fn the_home_repository_says_what_it_has_committed() {
    let c = computer();
    let h = &c.at.home;
    let repo = h.join("Home");
    put(h, "Home/documents/a.txt", "a");
    put(h, "Home/mixed/a.txt", "a");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "x"]);
    put(h, "Home/mixed/new.txt", "n");
    put(h, "Home/loose.txt", "n");
    let r = run(&c);
    assert_eq!(get(&r, "Home/documents").class, Class::BackedUp);
    for p in ["Home/mixed", "Home/loose.txt"] {
        assert_eq!((get(&r, p).class, get(&r, p).why.as_str()), (Class::Uncovered, WHY_REPO_NOT), "{p}");
    }
    assert!(!has(&r, "Home") && !has(&r, "Home/.git"));
}

#[test]
fn a_listed_file_inside_large_data_has_its_own_line() {
    let c = computer();
    let h = &c.at.home;
    put(h, ".local/share/Steam/steamapps/libraryfolders.vdf", "v");
    put(h, ".local/share/Steam/steamapps/common/g/x", "x");
    list(h, "~/.local/share/Steam/steamapps/libraryfolders.vdf\n~/.gone\n");
    let r = run(&c);
    assert_eq!(get(&r, ".local/share/Steam").class, Class::Bulk);
    assert_eq!(get(&r, ".local/share/Steam/steamapps/libraryfolders.vdf").class, Class::BackedUp);
    assert!(!has(&r, ".gone") && !has(&r, ".local/share/Steam/steamapps/common"));
}

#[test]
fn installed_software_is_counted_from_names() {
    let c = computer();
    let sys = c.dpkg_info.parent().unwrap().to_path_buf();
    for f in ["dpkg/a.list", "dpkg/a.md5sums", "dpkg/b.list", "apps/x.desktop", "apps/mimeinfo.cache", "snap/bin", "snap/README", "snap/firefox", "flatpak/org.a.B"] {
        put(&sys, f, "");
    }
    for f in [".cargo/bin/cargo", ".cargo/bin/rustc", ".cargo/bin/rg"] {
        put(&c.at.home, f, "");
    }
    let r = run(&c);
    assert_eq!(r.installed, Installed { packages: Some(2), snaps: Some(1), flatpaks: Some(1), apps: Some(1), cargo_programs: Some(1) });
    let mut gone = computer();
    gone.dpkg_info = gone.at.home.join("nope");
    gone.flatpak_dirs = vec![];
    assert_eq!((run(&gone).installed.packages, run(&gone).installed.flatpaks), (None, None));
}
