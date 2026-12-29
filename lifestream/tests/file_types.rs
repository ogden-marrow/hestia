//! The list of file types through the real program (#336): a scan files what the list knows, and `types` prints only
//! what it should.

use std::path::Path;
use std::process::Command;

fn run(home: &Path, args: &[&str]) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_lifestream")).args(args).env("HOME", home).env_remove("XDG_DATA_HOME").current_dir(home).output().unwrap();
    (o.status.success(), String::from_utf8(o.stdout).unwrap())
}

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ls-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn a_scan_files_what_the_list_knows_and_leaves_the_rest_to_ask_about() {
    let home = scratch("types-scan");
    let loose = home.join("loose");
    std::fs::create_dir_all(&loose).unwrap();
    std::fs::write(home.join("rules.toml"), "").unwrap(); // an empty sensitive-path list
    std::fs::write(loose.join("art.psd"), b"8BPS\0\x01").unwrap();
    std::fs::write(loose.join("lying.psd"), b"plain words").unwrap();
    std::fs::write(loose.join("part.stl"), b"solid part").unwrap();
    std::fs::write(loose.join("song.aiff"), b"FORM....AIFF").unwrap();
    let out = home.join("stream");
    let (ok, _) = run(&home, &["scan", "loose", "--manifest", "rules.toml", "--out", out.to_str().unwrap()]);
    assert!(ok);
    let recs = lifestream::load_all(&out).unwrap();
    let got = |name: &str| {
        let r = recs.iter().find(|r| r.sources[0].ends_with(name)).unwrap();
        (r.kind.clone(), r.status.clone(), r.by.name.clone())
    };
    let s = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(got("art.psd"), s("image", "filed", "file-type"));
    assert_eq!(got("song.aiff"), s("audio", "filed", "file-type"));
    assert_eq!(got("lying.psd"), s("unknown/psd", "pending", "none"));
    assert_eq!(got("part.stl"), s("unknown/stl", "pending", "none"));
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn types_list_and_suggest_print_json_and_refuse_file_names() {
    let home = scratch("types-cli");
    let (ok, out) = run(&home, &["types", "list", "--ext", ".DNG"]);
    let lines: Vec<serde_json::Value> = out.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert!(ok && lines.len() == 2, "{out}");
    assert_eq!((lines[0]["ext"].as_str(), lines[0]["kind"].as_str()), (Some("dng"), Some("image/raw")));
    assert_eq!(lines[1]["count"], 1);
    let (ok, out) = run(&home, &["types", "list"]);
    assert!(ok && out.lines().count() > 250);

    let suggest = |name: &str| run(&home, &["types", "suggest", "--ext", "xyz", "--name", name, "--what", "A shape from a CAD program", "--kind", "none"]);
    let (ok, out) = suggest("Example model");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert!(ok, "{out}");
    assert_eq!(v["event"], "suggestion");
    let mut sent: Vec<&str> = v["sends"].as_object().unwrap().keys().map(String::as_str).collect();
    sent.sort();
    assert_eq!(sent, ["ext", "kind", "name", "what"]);
    let url = v["url"].as_str().unwrap();
    assert!(url.starts_with("https://github.com/ogden-marrow/hestia/issues/new?"), "{url}");
    assert!(!url.contains("types-cli") && !url.contains("%2Ftmp"), "no path of this computer: {url}");

    let (ok, out) = suggest("holiday-plans.docx");
    assert!(!ok);
    assert!(out.contains(r#""kind":"refused""#) && !out.contains("holiday") && !out.contains("url"), "{out}");
    std::fs::remove_dir_all(home).unwrap();
}
