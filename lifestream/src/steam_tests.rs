//! Tests for `steam.rs`: a fake Steam tree in a temporary folder and binary VDF fixtures built here. The real Steam
//! folders and the real home folder are never touched (every function takes the home folder as an argument).

use super::*;
use std::cell::Cell;
use std::os::unix::fs::symlink;

fn s(key: &str, v: &[u8]) -> Vec<u8> {
    [&[1u8][..], key.as_bytes(), &[0], v, &[0]].concat()
}
fn i(key: &str, v: u32) -> Vec<u8> {
    [&[2u8][..], key.as_bytes(), &[0], &v.to_le_bytes()].concat()
}
fn raw(t: u8, key: &str, payload: &[u8]) -> Vec<u8> {
    [&[t][..], key.as_bytes(), &[0], payload].concat()
}
fn obj(key: &str, kids: &[Vec<u8>]) -> Vec<u8> {
    [&[0u8][..], key.as_bytes(), &[0], &kids.concat(), &[8]].concat()
}
fn doc(top: &[Vec<u8>]) -> Vec<u8> {
    [top.concat(), vec![8]].concat()
}
/// An entry as Steam writes it.
fn entry(idx: &str, appid: u32, name: &str, exe: &str) -> Vec<u8> {
    obj(idx, &[i("appid", appid), s("AppName", name.as_bytes()), s("Exe", format!("\"{exe}\"").as_bytes()), s("StartDir", b"\"/x\""), i("IsHidden", 0), obj("tags", &[s("0", b"favorite")])])
}
/// Several entries with odd content: an unknown key, a float, 64-bit numbers, a non-UTF-8 string, a duplicate key,
/// lower-case keys, a gap in the numbering, and a second top-level list.
fn odd() -> Vec<u8> {
    let e0 = obj("0", &[i("appid", 0x8000_0001), s("AppName", "Gäme One".as_bytes()), s("Exe", b"\"/opt/one\""), i("Zebra", 7), raw(3, "ratio", &[0, 0, 0x80, 0x3f]), raw(10, "big", &[1, 2, 3, 4, 5, 6, 7, 8]), raw(7, "bigu", &[9; 8]), s("blob", &[0xff, 0xfe, 0x41]), s("dup", b"a"), s("dup", b"b")]);
    let e1 = obj("1", &[i("appid", 5), s("appname", b"Lower"), s("exe", b"\"/opt/two\""), obj("nested", &[obj("deeper", &[i("n", 1)])])]);
    let e7 = entry("7", 0x8000_0007, "Seven", "/opt/seven");
    doc(&[obj("shortcuts", &[e0, e1, e7]), obj("other", &[s("k", b"v")])])
}
fn obj_ent(k: &str) -> Ent {
    Ent { key: k.as_bytes().to_vec(), val: Val::Obj(vec![], 0) }
}

struct Fx {
    root: PathBuf,
    home: PathBuf,
    stream: PathBuf,
    steam: PathBuf,
    config: PathBuf,
}
impl Fx {
    fn new(tag: &str, vdf: Option<&[u8]>) -> Fx {
        let root = std::env::temp_dir().join(format!("ls-steam-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let steam = home.join(".local/share/Steam");
        let config = steam.join("userdata/1234/config");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(home.join("Games")).unwrap();
        if let Some(b) = vdf {
            fs::write(config.join("shortcuts.vdf"), b).unwrap();
            fs::set_permissions(config.join("shortcuts.vdf"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        Fx { stream: root.join("stream"), root, home, steam, config }
    }
    fn game(&self, name: &str) -> PathBuf {
        let p = self.home.join("Games").join(name);
        fs::write(&p, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
    fn vdf(&self) -> PathBuf {
        self.config.join("shortcuts.vdf")
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.vdf()).unwrap()
    }
    fn backups(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(self.config.join(BACKUP_DIR)).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        v.sort();
        v
    }
    fn env<'a>(&'a self, running: &'a dyn Fn() -> bool, secs: i64) -> Env<'a> {
        Env { home: &self.home, stream: &self.stream, steam_dir: None, running, now: DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap(), before_swap: None }
    }
    fn add_at(&self, name: &str, exe: &Path, secs: i64, running: &dyn Fn() -> bool) -> Result<Added> {
        add_shortcut(&self.env(running, secs), &Shortcut { name, exe, start_dir: None, launch_options: None })
    }
    fn add(&self, name: &str, exe: &Path) -> Result<Added> {
        self.add_at(name, exe, 0, &|| false)
    }
    fn undo(&self, batch: &str, running: &dyn Fn() -> bool) -> UndoReport {
        undo(&self.stream, batch, running, Utc::now()).unwrap().unwrap()
    }
}
impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn refusal(r: Result<Added>) -> String {
    match r {
        Err(e) => e.downcast_ref::<Refused>().map(|r| r.0.clone()).unwrap_or_else(|| panic!("not a refusal: {e:#}")),
        Ok(_) => panic!("should have been refused"),
    }
}

#[test]
fn steam_reader_round_trips_every_byte_and_rejects_the_unreadable() {
    let b = odd();
    let d = read_doc(&b).unwrap();
    assert_eq!(write_doc(&d.root), b);
    assert_eq!(d.list().len(), 3);
    assert_eq!(b[d.close], 8);
    assert!(read_doc(&write_doc(&[obj_ent("shortcuts")])).is_ok(), "the empty list Steam starts with");
    let deep = {
        let mut v = Vec::new();
        for _ in 0..20 {
            v.extend([0u8, b'a', 0]);
        }
        v.extend(vec![8; 22]);
        v
    };
    let bad: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("truncated", b[..b.len() - 1].to_vec()),
        ("trailing bytes", [b.clone(), vec![0]].concat()),
        ("unknown type", doc(&[raw(5, "k", b"x\0")])),
        ("no shortcuts list", doc(&[obj("other", &[])])),
        ("two shortcuts lists", doc(&[obj("shortcuts", &[]), obj("Shortcuts", &[])])),
        ("string without end", [vec![0u8], b"shortcuts\0".to_vec(), vec![1], b"k\0v".to_vec()].concat()),
        ("short int", [vec![0u8], b"shortcuts\0".to_vec(), vec![2], b"k\0".to_vec(), vec![1, 2]].concat()),
        ("garbage", b"this is not vdf at all".to_vec()),
        ("too deep", deep),
    ];
    for (why, b) in bad {
        assert!(read_doc(&b).is_err(), "{why} must be refused");
    }
}

#[test]
fn steam_appid_scheme() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    let a = appid_for("\"/g/run.sh\"", "Game");
    assert!(a & 0x8000_0000 != 0);
    assert_eq!(a, crc32(b"\"/g/run.sh\"Game") | 0x8000_0000);
    assert_eq!(game_id(a), ((a as u64) << 32) | 0x0200_0000);
}

#[test]
fn steam_existing_entries_stay_byte_identical_when_one_is_added() {
    let before = odd();
    let fx = Fx::new("append", Some(&before));
    let exe = fx.game("run.sh");
    let a = fx.add("New Game", &exe).unwrap();
    let after = fx.bytes();
    let d = read_doc(&before).unwrap();
    // the old file is a prefix up to the end of the list and a suffix after it, with exactly the new entry between
    assert_eq!(&after[..d.close], &before[..d.close]);
    assert_eq!(&after[after.len() - (before.len() - d.close)..], &before[d.close..]);
    let nd = read_doc(&after).unwrap();
    assert_eq!(nd.list().len(), 4);
    let Val::Obj(f, _) = &nd.list()[3].val else { panic!() };
    assert_eq!(nd.list()[3].key, b"8"); // after the highest number, 7
    assert_eq!(text(f, "AppName").as_deref(), Some("New Game"));
    assert_eq!(text(f, "Exe").unwrap(), format!("\"{}\"", exe.display()));
    assert_eq!(field(f, "appid"), Some(&Val::Int(a.appid)));
    assert_eq!(a.appid, appid_for(&format!("\"{}\"", exe.display()), "New Game"));
    assert_eq!(fs::metadata(fx.vdf()).unwrap().permissions().mode() & 0o777, 0o600, "the file's mode is kept");
    // a second game goes after the first, again leaving everything before it alone
    fx.add_at("Two", &fx.game("two.sh"), 1, &|| false).unwrap();
    let after2 = fx.bytes();
    assert_eq!(&after2[..nd.close], &after[..nd.close]);
    assert_eq!(read_doc(&after2).unwrap().list().len(), 5);
}

#[test]
fn steam_add_to_a_user_with_no_file_makes_one() {
    let fx = Fx::new("nofile", None);
    fx.add("First", &fx.game("g.sh")).unwrap();
    assert_eq!(read_doc(&fx.bytes()).unwrap().list().len(), 1);
    assert!(fx.backups().is_empty(), "there was nothing to back up");
}

#[test]
fn steam_duplicate_is_refused_and_nothing_is_written() {
    let fx = Fx::new("dup", Some(&odd()));
    let exe = fx.game("run.sh");
    fx.add("Dup", &exe).unwrap();
    let (bytes, backups) = (fx.bytes(), fx.backups());
    assert_eq!(refusal(fx.add_at("Dup", &exe, 5, &|| false)), "Dup is already in Steam");
    assert_eq!((fx.bytes(), fx.backups()), (bytes, backups));
    fx.add_at("Dup 2", &exe, 6, &|| false).unwrap(); // the same program under another name is another shortcut
    // an entry of Steam's own (its Exe is quoted) counts too
    let fx2 = Fx::new("dup2", None);
    let exe = fx2.game("x.sh");
    fs::write(fx2.vdf(), doc(&[obj("shortcuts", &[entry("0", 9, "Theirs", exe.to_str().unwrap())])])).unwrap();
    assert_eq!(refusal(fx2.add("Theirs", &exe)), "Theirs is already in Steam");
}

#[test]
fn steam_running_is_refused_before_and_during() {
    let before = odd();
    let fx = Fx::new("running", Some(&before));
    let exe = fx.game("run.sh");
    assert_eq!(refusal(fx.add_at("G", &exe, 0, &|| true)), "Close Steam first, then add the game");
    assert_eq!(fx.bytes(), before);
    assert!(fx.backups().is_empty() && !fx.stream.join(JOURNAL).exists());
    // Steam starts while the backup is being made: asked again right before the swap
    let calls = Cell::new(0);
    let late = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };
    assert_eq!(refusal(fx.add_at("G", &exe, 1, &late)), "Close Steam first, then add the game");
    assert_eq!(fx.bytes(), before);
    assert!(!fx.stream.join(JOURNAL).exists());
}

#[test]
fn steam_backup_is_made_and_only_the_newest_five_are_kept() {
    let fx = Fx::new("backup", Some(&odd()));
    let mut was = Vec::new();
    for n in 0..7 {
        let exe = fx.game(&format!("g{n}.sh"));
        let w = fx.bytes();
        fx.add_at(&format!("Game {n}"), &exe, n, &|| false).unwrap();
        let b = fx.backups();
        let newest = fs::read(fx.config.join(BACKUP_DIR).join(b.last().unwrap())).unwrap();
        assert_eq!(newest, w, "the newest backup is the file as it was before this add");
        was.push(w);
    }
    let kept: Vec<Vec<u8>> = fx.backups().iter().map(|n| fs::read(fx.config.join(BACKUP_DIR).join(n)).unwrap()).collect();
    assert_eq!(kept.len(), KEEP_BACKUPS);
    assert_eq!(kept, was[2..7].to_vec(), "the five most recent are the ones kept");
    // a file in that folder that is not a backup is never pruned
    fs::write(fx.config.join(BACKUP_DIR).join("notes.txt"), b"mine").unwrap();
    fx.add_at("Late", &fx.game("late.sh"), 99, &|| false).unwrap();
    assert!(fx.config.join(BACKUP_DIR).join("notes.txt").exists());
}

#[test]
fn steam_write_is_atomic() {
    let before = odd();
    let fx = Fx::new("atomic", Some(&before));
    let exe = fx.game("run.sh");
    let seen = Cell::new(false);
    let hook = |tmp: &Path| {
        // the real file is still the whole old one while the new one sits fully written beside it
        assert_eq!(fs::read(fx.vdf()).unwrap(), before);
        assert!(read_doc(&fs::read(tmp).unwrap()).is_ok());
        assert_eq!(tmp.parent(), fx.vdf().parent());
        seen.set(true);
    };
    let mut env = fx.env(&|| false, 0);
    env.before_swap = Some(&hook);
    add_shortcut(&env, &Shortcut { name: "A", exe: &exe, start_dir: None, launch_options: Some("-fullscreen") }).unwrap();
    assert!(seen.get());
    assert_ne!(fx.bytes(), before);
    let left: Vec<_> = fs::read_dir(&fx.config).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(left.iter().all(|n| n == "shortcuts.vdf" || n == BACKUP_DIR), "no temporary file is left: {left:?}");
}

#[test]
fn steam_undo_restores_only_when_the_file_is_what_hestia_wrote() {
    let before = odd();
    let fx = Fx::new("undo", Some(&before));
    let exe = fx.game("run.sh");
    let a = fx.add("Undo Me", &exe).unwrap();
    let written = fx.bytes();
    // Steam is running: nothing happens
    let r = fx.undo(&a.batch, &|| true);
    assert_eq!((r.restored, fx.bytes()), (0, written));
    assert!(r.skipped[0].1.contains("Close Steam first"));
    // unchanged: put back exactly
    assert_eq!(fx.undo(&a.batch, &|| false).restored, 1);
    assert_eq!(fx.bytes(), before);
    assert_eq!(fx.undo(&a.batch, &|| false).restored, 0, "a second undo does nothing");
    // Steam rewrote the file since (any change at all): hands off
    let b = fx.add_at("Again", &exe, 3, &|| false).unwrap();
    let mut d = read_doc(&fx.bytes()).unwrap();
    d.root.push(obj_ent("added_by_steam"));
    let rewritten = write_doc(&d.root);
    fs::write(fx.vdf(), &rewritten).unwrap();
    let r = fx.undo(&b.batch, &|| false);
    assert_eq!(r.restored, 0);
    assert!(r.skipped[0].1.contains("Steam has changed"));
    assert_eq!(fx.bytes(), rewritten);
    // the saved copy was altered: refuse, do not write it
    let fx = Fx::new("undo2", Some(&before));
    let a = fx.add("X", &fx.game("run.sh")).unwrap();
    let written = fx.bytes();
    fs::write(fx.config.join(BACKUP_DIR).join(fx.backups().remove(0)), b"tampered").unwrap();
    assert_eq!(fx.undo(&a.batch, &|| false).restored, 0);
    assert_eq!(fx.bytes(), written);
    // a first-ever add is undone by removing the file Hestia made
    let fx = Fx::new("undo3", None);
    let a = fx.add("Only", &fx.game("run.sh")).unwrap();
    assert_eq!(fx.undo(&a.batch, &|| false).restored, 1);
    assert!(!fx.vdf().exists());
    // not a Steam batch: not ours
    assert!(undo(&fx.stream, "2000-01-01T00:00:00Z", &|| false, Utc::now()).unwrap().is_none());
}

#[test]
fn steam_undo_does_not_trust_the_journal() {
    let fx = Fx::new("journal", Some(&odd()));
    let a = fx.add("Z", &fx.game("run.sh")).unwrap();
    let victim = fx.root.join("victim.txt");
    fs::write(&victim, b"keep me").unwrap();
    let text = fs::read_to_string(fx.stream.join(JOURNAL)).unwrap();
    for evil in [victim.to_str().unwrap().to_string(), format!("{}/userdata/1234/config/../config/shortcuts.vdf", fx.steam.display()), "relative/userdata/1/config/shortcuts.vdf".to_string()] {
        let mut line: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        line["file"] = json!(evil);
        fs::write(fx.stream.join(JOURNAL), format!("{line}\n")).unwrap();
        assert_eq!(fx.undo(&a.batch, &|| false).restored, 0, "{evil}");
    }
    assert_eq!(fs::read(&victim).unwrap(), b"keep me");
    assert!(!is_backup_name("../../victim.vdf") && !is_backup_name("shortcuts-../x.vdf") && is_backup_name("shortcuts-20261210T101010000000000.vdf"));
}

#[test]
fn steam_unreadable_file_refuses_and_writes_nothing() {
    for (tag, garbage) in [("g1", b"not vdf".to_vec()), ("g2", vec![]), ("g3", odd()[..40].to_vec()), ("g4", doc(&[raw(5, "k", b"\0")]))] {
        let fx = Fx::new(tag, Some(&garbage));
        let m = refusal(fx.add("G", &fx.game("run.sh")));
        assert!(m.contains("does not recognise"), "{m}");
        assert_eq!(fx.bytes(), garbage);
        assert!(fx.backups().is_empty() && !fx.stream.join(JOURNAL).exists());
    }
    // Steam's file is a link: never written through
    let fx = Fx::new("link", None);
    let elsewhere = fx.root.join("elsewhere.vdf");
    fs::write(&elsewhere, odd()).unwrap();
    symlink(&elsewhere, fx.vdf()).unwrap();
    assert!(refusal(fx.add("L", &fx.game("run.sh"))).contains("not a plain file"));
    assert_eq!(fs::read(&elsewhere).unwrap(), odd());
}

#[test]
fn steam_ambiguous_or_missing_steam_is_refused() {
    let fx = Fx::new("two-users", Some(&odd()));
    fs::create_dir_all(fx.steam.join("userdata/5678/config")).unwrap();
    assert!(refusal(fx.add("A", &fx.game("run.sh"))).contains("more than one Steam account"));
    assert_eq!(fx.bytes(), odd());
    assert!(fx.backups().is_empty() && !fx.stream.join(JOURNAL).exists());
    // two Steams (native and snap) ...
    let fx = Fx::new("two-roots", Some(&odd()));
    fs::create_dir_all(fx.home.join("snap/steam/common/.local/share/Steam/userdata/99/config")).unwrap();
    let exe = fx.game("run.sh");
    assert!(refusal(fx.add("A", &exe)).contains("more than one Steam"));
    // ... unless the person says which
    let mut env = fx.env(&|| false, 0);
    env.steam_dir = Some(&fx.steam);
    add_shortcut(&env, &Shortcut { name: "A", exe: &exe, start_dir: None, launch_options: None }).unwrap();
    // the usual ~/.steam/steam link to the same folder is one Steam, not two
    let fx = Fx::new("link-root", Some(&odd()));
    fs::create_dir_all(fx.home.join(".steam")).unwrap();
    symlink(&fx.steam, fx.home.join(".steam/steam")).unwrap();
    fx.add("A", &fx.game("run.sh")).unwrap();
    // no Steam at all, or no account
    let fx = Fx::new("none", None);
    fs::remove_dir_all(fx.steam.join("userdata")).unwrap();
    assert!(refusal(fx.add("A", &fx.game("run.sh"))).contains("could not find Steam"));
    let fx = Fx::new("no-user", None);
    fs::remove_dir_all(fx.steam.join("userdata/1234")).unwrap();
    assert!(refusal(fx.add("A", &fx.game("run.sh"))).contains("signed-in Steam account"));
}

#[test]
fn steam_program_and_text_checks() {
    let fx = Fx::new("exe", Some(&odd()));
    let ok = fx.game("ok.sh");
    assert!(refusal(fx.add("A", &fx.home.join("Games/missing"))).contains("does not exist"));
    assert!(refusal(fx.add("A", &fx.home.join("Games"))).contains("not a regular file"));
    assert!(refusal(fx.add("A", Path::new("Games/ok.sh"))).contains("full path"));
    let plain = fx.home.join("Games/readme.txt");
    fs::write(&plain, b"hi").unwrap();
    assert!(refusal(fx.add("A", &plain)).contains("cannot be run"));
    let exe = fx.home.join("Games/setup.EXE");
    fs::write(&exe, b"MZ").unwrap();
    fx.add_at("Windows game", &exe, 1, &|| false).unwrap();
    for bad in ["", "bad\nname", &"x".repeat(201)] {
        assert!(refusal(fx.add(bad, &ok)).contains("name"), "{bad:?}");
    }
    let env = fx.env(&|| false, 0);
    let r = add_shortcut(&env, &Shortcut { name: "A", exe: &ok, start_dir: None, launch_options: Some("a\nb") });
    assert!(refusal(r).contains("launch options"));
    let nowhere = fx.home.join("nowhere");
    let r = add_shortcut(&env, &Shortcut { name: "A", exe: &ok, start_dir: Some(&nowhere), launch_options: None });
    assert!(refusal(r).contains("start folder"));
    // a link inside home to a place outside home is not followed; one that stays inside is
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let far = outside.join("far.sh");
    fs::write(&far, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&far, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&far, fx.home.join("Games/link.sh")).unwrap();
    symlink(&outside, fx.home.join("Games/dir")).unwrap();
    assert!(refusal(fx.add("A", &fx.home.join("Games/link.sh"))).contains("outside your home"));
    assert!(refusal(fx.add("A", &fx.home.join("Games/dir/far.sh"))).contains("outside your home"));
    symlink(&ok, fx.home.join("Games/inside.sh")).unwrap();
    fx.add_at("Inside", &fx.home.join("Games/inside.sh"), 2, &|| false).unwrap();
    fx.add_at("Far", &far, 3, &|| false).unwrap(); // outside home but not reached through a link
}

#[test]
fn steam_add_and_undo_show_in_the_feed() {
    let fx = Fx::new("feed", Some(&odd()));
    let a = fx.add("Feed Game", &fx.game("run.sh")).unwrap();
    let opts = crate::feed::Opts { since: None, limit: 50 };
    let history = fx.root.join("none.jsonl");
    let items = crate::feed::feed(&fx.home, &fx.stream, &history, &opts);
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].kind, items[0].summary.as_str(), items[0].undoable, items[0].batch.as_deref()), ("steam_added", "Added Feed Game to Steam", true, Some(a.batch.as_str())));
    fx.undo(&a.batch, &|| false);
    let items = crate::feed::feed(&fx.home, &fx.stream, &history, &opts);
    assert_eq!(items.len(), 2);
    assert!(items.iter().any(|i| i.kind == "steam_added" && !i.undoable));
    assert!(items.iter().any(|i| i.kind == "undone" && i.summary == "Took Feed Game back out of Steam"));
}

#[test]
fn steam_undo_is_reachable_through_the_one_undo_path() {
    if steam_running() {
        return; // the real process list says Steam is open on this computer
    }
    let fx = Fx::new("route", Some(&odd()));
    let a = fx.add("Routed", &fx.game("run.sh")).unwrap();
    let r = crate::tree::undo_batch(&fx.stream, &fx.home, Some(&a.batch)).unwrap();
    assert_eq!(r.restored, 1);
    assert_eq!(fx.bytes(), odd());
}
