//! The `survey` command, run against a temporary home folder only.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn survey_prints_json_lines_and_keeps_the_result_inside_the_given_home() {
    let home = std::env::temp_dir().join(format!("ls-survey-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(home.join("Documents")).unwrap();
    fs::write(home.join("Documents/a"), "SENTINEL-CONTENTS").unwrap();
    fs::write(home.join(".zshrc"), "x").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lifestream"))
        .args(["survey", "--limit", "10", "--home"])
        .arg(&home)
        .env("HOME", &home)
        .env_remove("XDG_DATA_HOME")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("SENTINEL"));
    let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let summary = lines.last().unwrap();
    assert_eq!((summary["event"].as_str(), summary["partial"].as_bool()), (Some("summary"), Some(false)));
    for a in &lines[..lines.len() - 1] {
        let keys: Vec<&str> = a.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["bytes", "class", "path", "suggest", "why"], "{a}");
    }
    let kept = home.join(".local/share/hestia/survey.json");
    assert_eq!(fs::metadata(&kept).unwrap().permissions().mode() & 0o777, 0o600);
    fs::remove_dir_all(&home).unwrap();
}
