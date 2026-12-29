//! Saved views (#335, substreams) end to end: `views save|saved|remove` and `feed --view`, on synthetic records in a
//! scratch HOME. Every run has HOME, XDG_DATA_HOME and the working directory inside the system temp folder; the real
//! home is never read or written.

use lifestream::{By, Record};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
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
    let home = std::env::temp_dir().join(format!("ls-views-{tag}-{}", std::process::id()));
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

fn rec(rel: &str, kind: &str, at: &str) -> Record {
    Record {
        id: format!("id-{rel}"),
        first_seen: at.into(),
        mtime: at.into(),
        kind: kind.into(),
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

fn run(s: &Scratch, args: &[&str]) -> (bool, Vec<Value>, String) {
    assert!(s.home.starts_with(std::env::temp_dir()));
    let out = Command::new(env!("CARGO_BIN_EXE_lifestream"))
        .args(args)
        .arg("--out")
        .arg(&s.stream)
        .env("HOME", &s.home)
        .env("XDG_DATA_HOME", s.home.join(".local/share"))
        .current_dir(&s.home)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let items = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    (out.status.success(), items, text + &String::from_utf8_lossy(&out.stderr))
}

fn ok(s: &Scratch, args: &[&str]) -> Vec<Value> {
    let (done, items, text) = run(s, args);
    assert!(done, "{args:?}: {text}");
    items
}

fn refused(s: &Scratch, args: &[&str]) -> String {
    let (done, _, text) = run(s, args);
    assert!(!done, "{args:?} should be refused: {text}");
    text
}

fn paths(items: &[Value]) -> Vec<&str> {
    items.iter().map(|i| i["document"]["path"].as_str().unwrap()).collect()
}

/// Every file under the home with its bytes and modification time.
fn snapshot(dir: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, i64, i64)>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            snapshot(&p, out);
        } else {
            let m = fs::symlink_metadata(&p).unwrap();
            out.insert(p.clone(), (fs::read(&p).unwrap_or_default(), m.mtime(), m.mtime_nsec()));
        }
    }
}

const MARCH: &str = "2026-03-10T12:00:00Z";
const APRIL: &str = "2026-04-10T12:00:00Z";
const MAY: &str = "2026-05-10T12:00:00Z";

fn some(s: &Scratch) {
    save(
        s,
        &[
            rec("Documents/invoice-march.pdf", "document/pdf", MARCH),
            rec("Documents/invoice-april.pdf", "document/pdf", APRIL),
            rec("Downloads/Invoice-scan.jpg", "image", MAY),
            rec("Documents/letter.pdf", "document/pdf", MAY),
        ],
    );
}

#[test]
fn views_are_saved_listed_replaced_and_removed_in_one_private_file() {
    let s = scratch("crud");
    some(&s);
    fs::create_dir_all(s.home.join("Documents")).unwrap();
    fs::write(s.home.join("Documents/letter.pdf"), "mine").unwrap();
    assert!(ok(&s, &["views", "saved"]).is_empty());
    let mut before = BTreeMap::new();
    snapshot(&s.home, &mut before);

    let kept = ok(&s, &["views", "save", "Invoices", "  invoice ", "pdf", "--kind", "document"]);
    assert_eq!(kept, [json!({"name": "Invoices", "words": "invoice pdf", "kind": "document", "since": null, "before": null})]);
    ok(&s, &["views", "save", "Letters 2", "letter", "--since", "90d"]);
    let listed = ok(&s, &["views", "saved"]);
    assert_eq!(listed.iter().map(|v| v["name"].as_str().unwrap()).collect::<Vec<_>>(), ["Invoices", "Letters 2"]);
    assert_eq!(listed[1]["since"], "90d", "a relative time stays relative, so the view stays live");
    assert_eq!(fs::metadata(s.stream.join("views.json")).unwrap().permissions().mode() & 0o777, 0o600);

    assert!(refused(&s, &["views", "save", "invoices", "other"]).contains("already"), "names differ by more than case");
    ok(&s, &["views", "save", "invoices", "scan", "--replace"]);
    let listed = ok(&s, &["views", "saved"]);
    assert_eq!((listed.len(), listed[0]["name"].as_str(), listed[0]["words"].as_str()), (2, Some("invoices"), Some("scan")));
    assert_eq!(ok(&s, &["views", "remove", "LETTERS 2"]), [json!({"removed": "Letters 2"})]);
    assert!(refused(&s, &["views", "remove", "Letters 2"]).contains("no saved view"));
    ok(&s, &["feed", "--view", "invoices"]);

    // the views file is the only thing that was written; nothing else was touched
    let mut after = BTreeMap::new();
    snapshot(&s.home, &mut after);
    assert!(after.remove(&s.stream.join("views.json")).is_some());
    assert_eq!(after, before);
}

#[test]
fn a_view_is_the_documents_feed_narrowed_by_words_kind_and_time() {
    let s = scratch("narrow");
    some(&s);
    // what Hestia did is never part of a view
    fs::write(s.stream.join("moves.jsonl"), format!("{}\n", json!({"batch": MAY, "id": "x", "from": "~/Downloads/invoice.pdf", "to": "~/Documents/invoice.pdf", "actor": "you", "reason": "invoice"}))).unwrap();
    let view = |name: &str, args: &[&str]| {
        let mut a = vec!["views", "save", name];
        a.extend(args);
        ok(&s, &a);
        ok(&s, &["feed", "--view", name])
    };
    let words = view("words", &["INVOICE"]);
    assert_eq!(paths(&words), ["Downloads/Invoice-scan.jpg", "Documents/invoice-april.pdf", "Documents/invoice-march.pdf"]);
    assert!(words.iter().all(|i| i["kind"] == "document" && i["cursor"].is_string()));
    assert_eq!(paths(&view("kind", &["invoice", "--kind", "document/"])), ["Documents/invoice-april.pdf", "Documents/invoice-march.pdf"]);
    assert_eq!(paths(&view("from", &["--since", APRIL, "--kind", "document"])), ["Documents/letter.pdf", "Documents/invoice-april.pdf"], "since includes its moment");
    assert_eq!(paths(&view("range", &["--since", MARCH, "--before", MAY])), ["Documents/invoice-april.pdf", "Documents/invoice-march.pdf"], "before does not");
    assert!(view("recent", &["--since", "1s"]).is_empty());
    // --since on the feed narrows a view further and never widens it
    assert_eq!(paths(&ok(&s, &["feed", "--view", "range", "--since", APRIL])), ["Documents/invoice-april.pdf"]);
    assert_eq!(paths(&ok(&s, &["feed", "--view", "from", "--since", "2020-01-01T00:00:00Z"])).len(), 2);
    // live: a new arrival shows up without saving again
    let mut recs = lifestream::load_all(&s.stream).unwrap();
    recs.push(rec("Documents/invoice-june.pdf", "document/pdf", "2026-06-01T00:00:00Z"));
    save(&s, &recs);
    assert_eq!(paths(&ok(&s, &["feed", "--view", "words", "--limit", "1"])), ["Documents/invoice-june.pdf"]);

    // one search: the view's words and `find`'s words pick the same files
    let (done, _, found) = run(&s, &["find", "invoice", "documents"]);
    assert!(done);
    let in_view = paths_of(&view("both", &["invoice", "documents"]));
    assert_eq!(in_view.len(), 3);
    for p in &in_view {
        assert!(found.contains(&format!("~/{p}")), "{p}: {found}");
    }
    assert!(found.contains("-- 3 match(es)"), "{found}");

    assert!(refused(&s, &["feed", "--view", "nothing"]).contains("no saved view"));
    refused(&s, &["feed", "--view", "words", "--filter", "all"]);
}

fn paths_of(items: &[Value]) -> Vec<String> {
    paths(items).into_iter().map(String::from).collect()
}

#[test]
fn a_view_pages_as_the_feed_does_and_counts_only_what_matches_in_a_bulk_arrival() {
    let s = scratch("page");
    let mut recs: Vec<Record> = (0..11).map(|n| rec(&format!("Downloads/keep{n:02}.pdf"), "document/pdf", &format!("2026-03-{:02}T00:00:00Z", n + 1))).collect();
    recs.extend((0..25).map(|n| rec(&format!("Downloads/app/keep{n}.txt"), "document/text", APRIL)));
    recs.extend((0..25).map(|n| rec(&format!("Downloads/app/other{n}.txt"), "document/text", APRIL)));
    save(&s, &recs);
    ok(&s, &["views", "save", "keep", "keep"]);
    let whole = ok(&s, &["feed", "--view", "keep", "--limit", "1000"]);
    assert_eq!(whole.len(), 12);
    assert_eq!((whole[0]["kind"].as_str(), whole[0]["count"].as_u64()), (Some("documents"), Some(25)));
    let mut walked: Vec<Value> = Vec::new();
    loop {
        let cursor = walked.last().map(|i| i["cursor"].as_str().unwrap().to_string());
        let mut args = vec!["feed", "--view", "keep", "--limit", "5"];
        if let Some(c) = &cursor {
            args.extend(["--before", c.as_str()]);
        }
        let page = ok(&s, &args);
        if page.is_empty() {
            break;
        }
        walked.extend(page);
        assert!(walked.len() <= 12, "the cursor must move forward");
    }
    assert_eq!(walked, whole);
}

#[test]
fn a_view_never_shows_or_searches_private_and_sensitive_places() {
    let s = scratch("deny");
    // built from pieces so no scanner reads this file as holding anything
    let word = ["pass", "word"].concat();
    let mut recs: Vec<Record> = [".ssh/diary".to_string(), format!("Documents/diary-{word}.txt"), "Documents/Closed/diary.txt".into(), "Downloads/.x/diary.txt".into()]
        .iter()
        .map(|p| rec(p, "document/text", MARCH))
        .collect();
    // the same content in a closed place and an open one: the closed name must not find the open one
    let mut both = rec("Documents/Closed/diary-two.txt", "document/text", MARCH);
    both.sources.push("~/Documents/open.txt".into());
    both.tags = vec!["in:Closed".into(), "year:2026".into()];
    recs.push(both);
    save(&s, &recs);
    ok(&s, &["views", "save", "diary", "diary"]);
    let (done, items, text) = run(&s, &["feed", "--view", "diary"]);
    assert!(done && items.is_empty() && text.is_empty(), "{text}");
    ok(&s, &["views", "save", "closed", "closed"]);
    assert!(ok(&s, &["feed", "--view", "closed"]).is_empty(), "neither the path nor a tag of the closed place");
    ok(&s, &["views", "save", "all", "--kind", "document"]);
    assert_eq!(paths(&ok(&s, &["feed", "--view", "all"])), ["Documents/open.txt"]);
    ok(&s, &["views", "save", "top", "in:Documents", "year:2026"]);
    assert_eq!(paths(&ok(&s, &["feed", "--view", "top"])), ["Documents/open.txt"]);

    // a list named on the command line counts, and without a readable list there is nothing to show
    fs::write(s.home.join("other.toml"), "[[rule]]\nsensitive = true\npath = \"Documents\"\n").unwrap();
    assert!(ok(&s, &["feed", "--view", "all", "--manifest", "other.toml"]).is_empty());
    fs::write(s.home.join("repo/manifest/rules.toml"), "this is not toml [").unwrap();
    let (done, items, _) = run(&s, &["feed", "--view", "all"]);
    assert!(!done && items.is_empty());
}

#[test]
fn odd_names_and_queries_are_refused_and_nothing_is_written() {
    let s = scratch("odd");
    let long = "n".repeat(41);
    let many = ["w"; 13];
    for name in ["", " a", "a ", "a  b", "../a", "a/b", ".a", "_a", "a\nb", "a\u{202E}b", "a;b", long.as_str()] {
        refused(&s, &["views", "save", name, "word"]);
    }
    refused(&s, &["views", "save", "empty"]);
    refused(&s, &["views", "save", "v", " "]);
    refused(&s, &["views", "save", "v", "a\tb"]);
    refused(&s, &["views", "save", "v", "a\u{202E}b"]);
    refused(&s, &["views", "save", "v", &"w".repeat(201)]);
    let mut args = vec!["views", "save", "v"];
    args.extend(many);
    refused(&s, &args);
    for kind in ["", "Document", "document pdf", "a\"b", &"k".repeat(61)] {
        refused(&s, &["views", "save", "v", "--kind", kind]);
    }
    for time in ["", "soon", "7y", " 7d", "-1d", "5é", "é", "2026-01-01"] {
        refused(&s, &["views", "save", "v", &format!("--since={time}")]);
        refused(&s, &["views", "save", "v", &format!("--before={time}")]);
    }
    refused(&s, &["views", "save", "v", "--since", MAY, "--before", MARCH]);
    refused(&s, &["views", "save", "v", "--since", "1d", "--before", "7d"]);
    assert!(!s.stream.join("views.json").exists());
    assert!(ok(&s, &["views", "saved"]).is_empty());
}

#[test]
fn a_views_file_that_cannot_be_trusted_is_refused_and_never_written_over() {
    let s = scratch("file");
    some(&s);
    let file = s.stream.join("views.json");
    let view = |name: &str, extra: &str| format!("{{\"name\":\"{name}\",\"words\":\"a\"{extra}}}");
    let many: Vec<String> = (0..101).map(|n| view(&format!("v{n}"), "")).collect();
    for body in [
        "not json".to_string(),
        format!("{{\"views\":[{}]}}", view("a", ",\"path\":\"/etc\"")),
        format!("{{\"views\":[{}]}}", view("../a", "")),
        format!("{{\"views\":[{},{}]}}", view("a", ""), view("A", "")),
        format!("{{\"views\":[{}]}}", view("a", ",\"since\":\"soon\"")),
        format!("{{\"views\":[{}]}}", many.join(",")),
        format!("{{\"views\":[]}}{}", " ".repeat(200_000)),
    ] {
        fs::write(&file, &body).unwrap();
        refused(&s, &["views", "saved"]);
        refused(&s, &["feed", "--view", "a"]);
        refused(&s, &["views", "save", "new", "word"]);
        refused(&s, &["views", "remove", "a"]);
        assert_eq!(fs::read_to_string(&file).unwrap(), body, "left as it was");
    }
    // a link is not followed, to read or to write
    fs::remove_file(&file).unwrap();
    let elsewhere = s.home.join("elsewhere.json");
    fs::write(&elsewhere, "{\"views\":[]}").unwrap();
    std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
    refused(&s, &["views", "saved"]);
    refused(&s, &["views", "save", "new", "word"]);
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "{\"views\":[]}");
}
