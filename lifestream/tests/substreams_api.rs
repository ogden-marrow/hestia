//! The library call a screen makes for a saved view (#335). It runs in this process, so this file holds ONE test, which
//! moves HOME, XDG_DATA_HOME and the working directory into a scratch folder before it calls anything.

use lifestream::feed::{Before, Opts, View};
use lifestream::substreams::{self, Saved};
use std::fs;

#[test]
fn a_screen_pages_a_view_with_one_call() {
    let home = std::env::temp_dir().join(format!("ls-views-api-{}", std::process::id()));
    assert!(home.starts_with(std::env::temp_dir()), "the test home must be under the temp folder");
    let _ = fs::remove_dir_all(&home);
    let stream = home.join("stream");
    fs::create_dir_all(stream.join("2026")).unwrap();
    fs::create_dir_all(home.join("manifest")).unwrap();
    fs::write(home.join("manifest/rules.toml"), "").unwrap();
    // SAFETY: the only test in this binary, so no other thread reads the environment meanwhile
    unsafe {
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
    }
    std::env::set_current_dir(&home).unwrap();
    let records: String = (1..=3)
        .map(|n| format!("{{\"first_seen\":\"2026-03-0{n}T00:00:00Z\",\"mtime\":\"2026-03-0{n}T00:00:00Z\",\"kind\":\"document/pdf\",\"size\":1,\"sources\":[\"~/Documents/{n}.pdf\"]}}\n"))
        .collect();
    fs::write(stream.join("2026/03.jsonl"), records).unwrap();

    let kept = substreams::save(&stream, Saved { name: "pdf".into(), kind: Some("document".into()), ..Default::default() }, false).unwrap();
    assert_eq!(substreams::list(&stream).unwrap(), [kept]);
    let opts = Opts { since: None, limit: 2 };
    let history = home.join("none");
    let first = substreams::page(&home, &stream, &history, "PDF", &opts, &View::default()).unwrap();
    let names: Vec<&str> = first.iter().map(|e| e.document.as_ref().unwrap().name.as_str()).collect();
    assert_eq!(names, ["3.pdf", "2.pdf"]);
    let before = Before::parse(&first[1].cursor, chrono::Utc::now()).unwrap();
    let next = substreams::page(&home, &stream, &history, "pdf", &opts, &View { before: Some(before), ..Default::default() }).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(substreams::remove(&stream, "pdf").unwrap(), "pdf");
    fs::remove_dir_all(&home).unwrap();
}
