//! `files push` without `--yes`, run against a temporary home folder only.

use std::fs;
use std::process::Command;

#[test]
fn without_yes_nothing_is_created_or_sent() {
    let home = std::env::temp_dir().join(format!("ls-files-push-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(home.join("code/loose")).unwrap();
    fs::write(home.join("code/loose/main.py"), "x").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lifestream")).args(["files", "push"]).env("HOME", &home).env_remove("XDG_DATA_HOME").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let lines: Vec<serde_json::Value> = String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!((lines[0]["event"].as_str(), lines[0]["path"].as_str()), (Some("would_push"), Some("code/loose")));
    assert_eq!(lines.last().unwrap()["dry_run"].as_bool(), Some(true));
    assert!(!home.join(".local").exists(), "no data folder, no record");
    fs::remove_dir_all(&home).unwrap();
}
