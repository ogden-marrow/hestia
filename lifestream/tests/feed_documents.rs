//! `lifestream feed --filter documents|all` end to end (#335), on synthetic records in a scratch HOME.
//! Every test runs with HOME, XDG_DATA_HOME and the working directory inside the system temp folder; the real home is
//! never read or written.

use lifestream::{By, Record};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

struct Scratch {
    home: PathBuf,
    stream: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

/// A home with a home repository whose manifest closes `Documents/Closed`.
fn scratch(tag: &str) -> Scratch {
    let home = std::env::temp_dir().join(format!("ls-docs-{tag}-{}", std::process::id()));
    assert!(home.starts_with(std::env::temp_dir()), "the test home must be under the temp folder");
    let _ = fs::remove_dir_all(&home);
    let stream = home.join("stream");
    fs::create_dir_all(&stream).unwrap();
    fs::create_dir_all(home.join(".config/hestia")).unwrap();
    fs::create_dir_all(home.join("repo/manifest")).unwrap();
    fs::write(home.join(".config/hestia/settings"), "home=repo\n").unwrap();
    fs::write(home.join("repo/manifest/rules.toml"), "[[rule]]\nsensitive = true\npath = \"Documents/Closed\"\n").unwrap();
    Scratch { home, stream }
}

fn rec(rel: &str, seen: &str, mtime: &str) -> Record {
    Record {
        id: format!("id-{rel}-{seen}"),
        first_seen: seen.into(),
        mtime: mtime.into(),
        kind: "document/pdf".into(),
        size: 10,
        sources: vec![format!("~/{rel}")],
        was: vec![],
        tags: vec![],
        summary: None,
        by: By { tier: "rule".into(), name: "n".into(), confidence: 1.0 },
        status: "filed".into(),
        store: None,
        future_at: None,
    }
}

fn save(s: &Scratch, recs: &[Record]) {
    lifestream::write_all(&s.stream, recs).unwrap();
}

/// Make the file on disk (under the scratch home).
fn touch(s: &Scratch, rel: &str, body: &str) {
    let p = s.home.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn run(s: &Scratch, args: &[&str]) -> (bool, Vec<Value>, String) {
    assert!(s.home.starts_with(std::env::temp_dir()));
    let out = Command::new(env!("CARGO_BIN_EXE_lifestream"))
        .arg("feed")
        .args(args)
        .arg("--out")
        .arg(&s.stream)
        .env("HOME", &s.home)
        .env("XDG_DATA_HOME", s.home.join(".local/share"))
        .current_dir(&s.home)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let items = text.lines().map(|l| serde_json::from_str(l).expect("every output line is JSON")).collect();
    (out.status.success(), items, text)
}

fn docs(s: &Scratch) -> Vec<Value> {
    let (ok, items, _) = run(s, &["--filter", "documents", "--limit", "1000"]);
    assert!(ok);
    items
}

fn paths(items: &[Value]) -> Vec<&str> {
    items.iter().map(|i| i["document"]["path"].as_str().unwrap()).collect()
}

const FIRST: &str = "2026-03-01T03:00:00Z";
const SECOND: &str = "2026-03-02T03:00:00Z";
const THIRD: &str = "2026-03-03T03:00:00Z";

#[test]
fn documents_are_listed_newest_first_by_arrival_with_their_fields() {
    let s = scratch("list");
    touch(&s, "Downloads/new.pdf", "12345");
    touch(&s, "Documents/Finance/filed.pdf", "123");
    save(
        &s,
        &[
            // the first scan: what was already there sits at its own date
            rec("Documents/old.pdf", FIRST, "2019-05-05T10:00:00Z"),
            // downloaded between two scans: the time it was written
            rec("Downloads/new.pdf", SECOND, "2026-03-01T15:00:00Z"),
            // unpacked with an old date: the time Hestia first saw it
            rec("Downloads/unpacked.pdf", THIRD, "2011-01-01T00:00:00Z"),
            rec("Documents/Finance/filed.pdf", SECOND, "2026-03-01T12:00:00Z"),
        ],
    );
    // Hestia moved it there
    fs::write(s.stream.join("moves.jsonl"), format!("{}\n", json!({"batch": "2026-03-02T04:00:00Z", "id": "x", "from": "~/Downloads/filed.pdf", "to": "~/Documents/Finance/filed.pdf", "actor": "you", "reason": "r"}))).unwrap();
    let items = docs(&s);
    assert_eq!(paths(&items), ["Downloads/unpacked.pdf", "Downloads/new.pdf", "Documents/Finance/filed.pdf", "Documents/old.pdf"]);
    let ats: Vec<&str> = items.iter().map(|i| i["at"].as_str().unwrap()).collect();
    assert_eq!(ats, [THIRD, "2026-03-01T15:00:00Z", "2026-03-01T12:00:00Z", "2019-05-05T10:00:00Z"]);
    let new = &items[1];
    assert_eq!((new["kind"].as_str(), new["actor"].as_str(), new["count"].as_u64(), new["undoable"].as_bool()), (Some("document"), Some("none"), Some(1), Some(false)));
    assert_eq!(new["summary"], "new.pdf");
    assert_eq!(new["reason"], "arrived in Downloads");
    assert_eq!(new["document"], json!({"path": "Downloads/new.pdf", "name": "new.pdf", "kind": "document/pdf", "size": 5, "filed": null, "exists": true}), "the size is what is on disk");
    assert_eq!(items[2]["document"]["filed"], "Documents/Finance");
    assert_eq!(items[2]["reason"], "filed into Documents/Finance");
    assert_eq!((items[0]["document"]["exists"].as_bool(), items[0]["document"]["size"].as_u64()), (Some(false), Some(10)));
    assert_eq!(items[0]["reason"], "no longer there");
    assert!(items.iter().all(|i| i["cursor"].is_string() && i["batch"].is_null()));
}

#[test]
fn a_filed_folder_rename_and_a_later_move_keep_filed_honest() {
    let s = scratch("filed");
    save(&s, &[rec("Documents/Money/a.pdf", FIRST, FIRST), rec("Desktop/b.pdf", FIRST, FIRST)]);
    let line = |batch: &str, kind: &str, from: &str, to: &str| json!({"batch": batch, "kind": kind, "from": from, "to": to, "actor": "you", "reason": "r"}).to_string() + "\n";
    fs::write(
        s.stream.join("moves.jsonl"),
        line("2026-03-02T01:00:00Z", "file", "~/Downloads/a.pdf", "~/Documents/Finance/a.pdf")
            + &line("2026-03-02T02:00:00Z", "file", "~/Downloads/b.pdf", "~/Documents/Finance/b.pdf")
            + &line("2026-03-02T03:00:00Z", "move", "~/Documents/Finance/b.pdf", "~/Desktop/c.pdf")
            + &line("2026-03-02T04:00:00Z", "dir", "~/Documents/Finance", "~/Documents/Money"),
    )
    .unwrap();
    let items = docs(&s);
    let filed = |p: &str| items.iter().find(|i| i["document"]["path"] == p).unwrap()["document"]["filed"].clone();
    assert_eq!(filed("Documents/Money/a.pdf"), "Documents/Money", "the rename carried it along");
    assert_eq!(filed("Desktop/b.pdf"), Value::Null, "nothing says Hestia put a file of this name here");
}

#[test]
fn one_path_is_one_document_and_a_vanished_one_says_so() {
    let s = scratch("once");
    touch(&s, "Documents/report.txt", "v2");
    let old = rec("Documents/report.txt", FIRST, "2026-02-01T00:00:00Z"); // the stale record still names the path
    let new = rec("Documents/report.txt", SECOND, "2026-03-01T09:00:00Z");
    let mut gone = rec("Documents/deleted.txt", FIRST, "2026-02-02T00:00:00Z");
    gone.sources = vec![];
    gone.was = vec!["~/Downloads/deleted.txt".into(), "~/Documents/deleted.txt".into()];
    gone.status = "gone".into();
    let mut replaced = rec("Documents/report.txt", FIRST, "2026-02-03T00:00:00Z");
    replaced.id = "older".into();
    replaced.sources = vec![];
    replaced.was = vec!["~/Documents/report.txt".into()];
    replaced.status = "gone".into();
    save(&s, &[old, new, gone, replaced]);
    let items = docs(&s);
    assert_eq!(paths(&items), ["Documents/report.txt", "Documents/deleted.txt"]);
    assert_eq!(items[0]["at"], "2026-03-01T09:00:00Z");
    assert_eq!((items[1]["document"]["exists"].as_bool(), items[1]["reason"].as_str()), (Some(false), Some("no longer there")));
}

#[test]
fn the_default_is_the_feed_as_it_was_and_all_interleaves_by_time() {
    let s = scratch("mix");
    save(&s, &[rec("Downloads/a.pdf", FIRST, "2026-02-01T00:00:00Z"), rec("Downloads/b.pdf", THIRD, "2026-03-02T12:00:00Z")]);
    fs::write(s.stream.join("moves.jsonl"), format!("{}\n", json!({"batch": "2026-03-01T00:00:00.5Z", "id": "x", "from": "~/Downloads/z.pdf", "to": "~/Documents/z.pdf", "actor": "you", "reason": "r"}))).unwrap();
    let (ok, items, text) = run(&s, &[]);
    assert!(ok);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["kind"], "filed");
    assert!(!text.contains("cursor") && !text.contains("\"document\""), "no new fields unless asked: {text}");
    let (_, actions, _) = run(&s, &["--filter", "actions"]);
    assert_eq!((actions.len(), actions[0]["id"].clone(), actions[0]["cursor"].is_string()), (1, items[0]["id"].clone(), true));
    let (ok, all, _) = run(&s, &["--filter", "all"]);
    assert!(ok);
    let kinds: Vec<&str> = all.iter().map(|i| i["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["document", "filed", "document"]);
    let (_, since, _) = run(&s, &["--filter", "all", "--since", "2026-03-01T00:00:00Z"]);
    assert_eq!(since.len(), 2);
    let (ok, _, _) = run(&s, &["--filter", "everything"]);
    assert!(!ok, "an unknown filter is an error");
}

#[test]
fn pages_follow_the_cursor_with_nothing_twice_or_missing_even_at_the_same_second() {
    let s = scratch("page");
    let mut recs: Vec<Record> = (0..15).map(|n| rec(&format!("Downloads/same{n:02}.pdf"), SECOND, "2011-01-01T00:00:00Z")).collect();
    recs.extend((0..10).map(|n| rec(&format!("Documents/d, {n}.pdf"), FIRST, &format!("2026-01-{:02}T00:00:00Z", n + 1))));
    save(&s, &recs);
    let lines: String = (0..5).map(|n| json!({"batch": SECOND, "id": "x", "kind": "mkdir", "to": format!("~/Documents/n{n}"), "actor": "you", "reason": format!("r{n}")}).to_string() + "\n").collect();
    fs::write(s.stream.join("moves.jsonl"), lines).unwrap();
    let (_, whole, _) = run(&s, &["--filter", "all", "--limit", "1000"]);
    assert_eq!(whole.len(), 30);
    let mut walked = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = vec!["--filter", "all", "--limit", "4"];
        if let Some(c) = &cursor {
            args.extend(["--before", c.as_str()]);
        }
        let (ok, page, _) = run(&s, &args);
        assert!(ok);
        if page.is_empty() {
            break;
        }
        cursor = page.last().unwrap()["cursor"].as_str().map(String::from);
        walked.extend(page);
        assert!(walked.len() <= 30, "the cursor must move forward");
    }
    assert_eq!(walked, whole);
    let (_, older, _) = run(&s, &["--filter", "all", "--before", SECOND]);
    assert_eq!(older.len(), 10, "a time means strictly older");
    let (ok, _, _) = run(&s, &["--filter", "all", "--before", "last week"]);
    assert!(!ok);
}

#[test]
fn private_and_sensitive_paths_never_appear_or_get_counted() {
    let s = scratch("deny");
    // built from pieces so no scanner reads this file as holding anything
    let word = ["pass", "word"].concat();
    let bad: Vec<String> = vec![
        ".ssh/id_x".into(),
        ".config/gh/hosts.yml".into(),
        format!("Documents/my-{word}-list.txt"),
        format!("Documents/{}S/list.txt", word.to_uppercase()),
        "Downloads/server.pem".into(),
        "Downloads/.hidden/file.txt".into(),
        ["Downloads/id_", "rsa"].concat(),
        "Downloads/prod.env/readme.txt".into(),
        "Documents/Closed/diary.txt".into(),
        "Documents/bad\u{202E}fdp.exe".into(),
        "Documents/two\nlines.txt".into(),
        "../outside.txt".into(),
    ];
    let mut recs: Vec<Record> = bad.iter().map(|p| rec(p, FIRST, FIRST)).collect();
    let mut outside = rec("x", FIRST, FIRST);
    outside.sources = vec!["/etc/hosts".into()];
    recs.push(outside);
    // the same content in a closed place and an open one: only the open one shows
    let mut both = rec("Documents/Closed/copy.txt", FIRST, FIRST);
    both.sources.push("~/Documents/open.txt".into());
    recs.push(both);
    // a vanished file that was last in a closed place does not fall back to an earlier one
    let mut gone = rec("x", FIRST, FIRST);
    gone.id = "gone".into();
    gone.sources = vec![];
    gone.was = vec!["~/Downloads/earlier.txt".into(), "~/Documents/Closed/later.txt".into()];
    recs.push(gone);
    // a bulk folder with private files in it: they are not counted
    recs.extend((0..25).map(|n| rec(&format!("Downloads/app/f{n}.txt"), FIRST, FIRST)));
    recs.push(rec("Downloads/app/key.pem", FIRST, FIRST));
    save(&s, &recs);
    let (ok, items, text) = run(&s, &["--filter", "all", "--limit", "1000"]);
    assert!(ok);
    assert_eq!(items.len(), 2, "{items:?}");
    let group = items.iter().find(|i| i["kind"] == "documents").unwrap();
    assert_eq!(group["count"], 25);
    assert!(items.iter().any(|i| i["document"]["path"] == "Documents/open.txt"));
    let lower = text.to_lowercase();
    for leak in [".ssh", "hosts", word.as_str(), ".pem", "hidden", "id_", "prod.env", "closed", "diary", "fdp", "lines", "outside", "etc/", "earlier"] {
        assert!(!lower.contains(leak), "{leak} leaked: {text}");
    }
}

#[test]
fn without_a_readable_sensitive_list_no_documents_are_listed() {
    let s = scratch("nolist");
    save(&s, &[rec("Downloads/a.pdf", FIRST, FIRST)]);
    let manifest = s.home.join("repo/manifest/rules.toml");
    fs::write(&manifest, "this is not toml [").unwrap();
    for filter in ["documents", "all"] {
        let (ok, items, _) = run(&s, &["--filter", filter]);
        assert!(!ok && items.is_empty(), "{filter}");
    }
    fs::remove_file(&manifest).unwrap();
    let (ok, items, _) = run(&s, &["--filter", "documents"]);
    assert!(!ok && items.is_empty(), "no list at all");
    let (ok, _, _) = run(&s, &["--filter", "actions"]);
    assert!(ok, "what Hestia did does not need the list");
    // a list named on the command line counts, and adds to the home repository's
    fs::write(s.home.join("other.toml"), "[[rule]]\nsensitive = true\npath = \"Downloads\"\n").unwrap();
    let (ok, items, _) = run(&s, &["--filter", "documents", "--manifest", "other.toml"]);
    assert!(ok && items.is_empty());
    fs::write(&manifest, "[[rule]]\nsensitive = true\npath = \"Documents\"\n").unwrap();
    fs::write(s.home.join("other.toml"), "").unwrap();
    let (ok, items, _) = run(&s, &["--filter", "documents", "--manifest", "other.toml"]);
    assert!(ok && items.len() == 1);
}

#[test]
fn links_are_never_followed() {
    let s = scratch("links");
    let outside = s.home.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("real.txt"), "1234567").unwrap();
    fs::create_dir_all(s.home.join("Documents")).unwrap();
    std::os::unix::fs::symlink(outside.join("real.txt"), s.home.join("Documents/file-link.txt")).unwrap();
    std::os::unix::fs::symlink(&outside, s.home.join("Documents/dir-link")).unwrap();
    save(&s, &[rec("Documents/file-link.txt", FIRST, FIRST), rec("Documents/dir-link/real.txt", FIRST, FIRST)]);
    // a shard that is a link is not read
    let shard = outside.join("shard.jsonl");
    fs::write(&shard, serde_json::to_string(&rec("Documents/planted.txt", FIRST, FIRST)).unwrap()).unwrap();
    fs::create_dir_all(s.stream.join("2027")).unwrap();
    std::os::unix::fs::symlink(&shard, s.stream.join("2027/01.jsonl")).unwrap();
    let items = docs(&s);
    assert_eq!(items.len(), 2, "{items:?}");
    for i in &items {
        assert_eq!((i["document"]["exists"].as_bool(), i["document"]["size"].as_u64()), (Some(false), Some(10)), "{i}");
    }
}

#[test]
fn a_bulk_arrival_is_one_item_with_a_count() {
    let s = scratch("bulk");
    let mut recs = vec![rec("Downloads/before.pdf", FIRST, "2026-02-01T00:00:00Z")];
    // an unpacked folder: thousands of files, nested, with the dates the archive carried
    recs.extend((0..3000).map(|n| rec(&format!("Downloads/app-1.0/src/m{}/f{n}.rs", n % 30), SECOND, &format!("20{:02}-01-01T00:00:00Z", 10 + n % 9))));
    // a day of downloads, hours apart, found by one scan: each is its own document
    recs.extend((0..22).map(|n| rec(&format!("Downloads/day{n}.pdf"), THIRD, &format!("2026-03-02T{n:02}:00:00Z"))));
    // a camera dump, loose, within minutes: one item
    recs.extend((0..40).map(|n| rec(&format!("Pictures/IMG_{n:03}.jpg"), THIRD, &format!("2026-03-02T10:{n:02}:00Z"))));
    // a few files in a new folder stay separate
    recs.extend((0..3).map(|n| rec(&format!("Documents/trip/t{n}.pdf"), THIRD, "2026-03-02T11:00:00Z")));
    for r in recs.iter_mut().filter(|r| r.sources[0].starts_with("~/Pictures")) {
        r.kind = "image".into();
    }
    save(&s, &recs);
    touch(&s, "Downloads/app-1.0/src/m0/f0.rs", "x");
    let items = docs(&s);
    let groups: Vec<&Value> = items.iter().filter(|i| i["kind"] == "documents").collect();
    assert_eq!(groups.len(), 2, "{groups:?}");
    assert_eq!(items.len(), 2 + 22 + 3 + 1);
    let app = groups.iter().find(|i| i["document"]["path"] == "Downloads/app-1.0").unwrap();
    assert_eq!((app["count"].as_u64(), app["at"].as_str(), app["paths"].as_array().unwrap().len()), (Some(3000), Some(SECOND), 5));
    assert_eq!(app["summary"], "3000 files in Downloads/app-1.0");
    assert_eq!(app["document"], json!({"path": "Downloads/app-1.0", "name": "app-1.0", "kind": "document/pdf", "size": 30000, "filed": null, "exists": true}));
    let photos = groups.iter().find(|i| i["document"]["path"] == "Pictures").unwrap();
    assert_eq!((photos["count"].as_u64(), photos["at"].as_str(), photos["document"]["kind"].as_str()), (Some(40), Some("2026-03-02T10:39:00Z"), Some("image")));
    // a group counts as one towards the limit, and the cursor steps over the whole of it
    let at = items.iter().position(|i| i["count"] == 40).unwrap();
    let (_, next, _) = run(&s, &["--filter", "documents", "--limit", "1", "--before", items[at]["cursor"].as_str().unwrap()]);
    assert_eq!(next, items[at + 1..at + 2]);
}

#[test]
fn fifteen_thousand_records_page_quickly() {
    let s = scratch("many");
    let recs: Vec<Record> = (0..16_000)
        .map(|n| rec(&format!("Documents/d{}/s{}/file{n}.pdf", n % 40, n % 7), FIRST, &format!("20{:02}-{:02}-{:02}T{:02}:00:00Z", 10 + n % 15, 1 + n % 12, 1 + n % 28, n % 24)))
        .collect();
    save(&s, &recs);
    let t = std::time::Instant::now();
    let (ok, items, _) = run(&s, &["--filter", "all"]);
    let took = t.elapsed();
    assert!(ok);
    assert_eq!(items.len(), 40, "forty folders, one item each");
    let total: BTreeSet<u64> = items.iter().map(|i| i["count"].as_u64().unwrap()).collect();
    assert_eq!(total, BTreeSet::from([400]));
    // generous: this is an unoptimised build on a busy runner (a release build takes well under a second)
    assert!(took < std::time::Duration::from_secs(15), "{took:?}");
    eprintln!("16000 records: {took:?}");
}
