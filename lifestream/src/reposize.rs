//! How big is the private home repository, and how close to its space budget (#229)? Offline, read-only, advice only:
//! nothing here rewrites history or deletes a file. Used by `lifestream backup-state` (the `repo` key and the 80% / 90%
//! advice) and `lifestream repo-size`.
//!
//! The size is git's own count (`git count-objects -v`: loose objects plus packs, one cheap call). The largest files in the
//! history come from `git rev-list --objects --all | git cat-file --batch-check`, capped in time and in lines; a repository too
//! big to scan in time simply reports none. Only relative paths and byte counts are ever printed, never contents.
//! The budget is `repo_budget_mb=` in `~/.config/hestia/settings` (the one settings parser), default 1 GiB.

use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const DEFAULT_BUDGET_MB: u64 = 1024;
/// Largest budget honoured (a typo like 99999999999 must not overflow).
const MAX_BUDGET_MB: u64 = 1024 * 1024;
/// From this share of the budget the reason says so (advice only).
pub const WARN_PERCENT: u64 = 80;
/// From this share of the budget the one notification is raised.
pub const NOTIFY_PERCENT: u64 = 90;
pub const LARGEST_MAX: usize = 5;
/// The scan of the history gives up after this long (no list is better than a slow one).
pub const SCAN_TIME: Duration = Duration::from_secs(4);
/// ... or after this many objects.
const SCAN_LINES: usize = 3_000_000;

#[derive(Debug, PartialEq, Clone)]
pub struct RepoSize {
    pub bytes: u64,
    pub budget_bytes: u64,
    pub percent: u64,
    /// at most five (relative path, bytes), biggest first; empty when not scanned or the scan ran out of time
    pub largest: Vec<(String, u64)>,
}

impl RepoSize {
    pub fn to_json(&self) -> Value {
        json!({"bytes": self.bytes, "budget_bytes": self.budget_bytes, "percent": self.percent,
               "largest": self.largest.iter().map(|(p, b)| json!({"path": p, "bytes": b})).collect::<Vec<_>>()})
    }
}

/// The budget in bytes from the settings text: `repo_budget_mb=N` (a whole number above 0), else 1 GiB.
pub fn budget_bytes_in(text: &str) -> u64 {
    let mb = crate::setting_in(text, "repo_budget_mb").and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0).unwrap_or(DEFAULT_BUDGET_MB);
    mb.min(MAX_BUDGET_MB) * 1024 * 1024
}

pub fn budget_bytes() -> u64 {
    let text = std::env::var_os("HOME").and_then(|h| fs::read_to_string(Path::new(&h).join(".config/hestia/settings")).ok()).unwrap_or_default();
    budget_bytes_in(&text)
}

/// The size of the repository's objects in bytes, from `git count-objects -v`; None when git cannot say.
fn objects_bytes(repo: &Path) -> Option<u64> {
    let out = crate::backup::git(repo, &["count-objects", "-v"])?;
    let get = |key: &str| out.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':')?.trim().parse::<u64>().ok());
    // both numbers are KiB; a repository without them is not one git understands
    get("size")?.checked_add(get("size-pack")?)?.checked_mul(1024)
}

/// The size and budget of the repository at `repo`, without the largest-files scan. None: no repository, or git cannot read it.
pub fn measure(repo: &Path, budget_bytes: u64) -> Option<RepoSize> {
    if !repo.join(".git").exists() || budget_bytes == 0 {
        return None;
    }
    let bytes = objects_bytes(repo)?;
    let percent = (u128::from(bytes) * 100 / u128::from(budget_bytes)).min(u128::from(u64::MAX)) as u64;
    Some(RepoSize { bytes, budget_bytes, percent, largest: Vec::new() })
}

fn list_json(l: &[(String, u64)]) -> Value {
    json!(l.iter().map(|(p, b)| json!({"path": p, "bytes": b})).collect::<Vec<_>>())
}

/// `measure` plus the largest files in the history (cached next to the watcher's files while the size has not changed).
/// The cache is an untrusted file: every path in it is checked again.
pub fn measure_full(repo: &Path, budget_bytes: u64, dir: &Path) -> Option<RepoSize> {
    let mut s = measure(repo, budget_bytes)?;
    let cache = dir.join("repo-largest.json");
    let cached = fs::read_to_string(&cache).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(|v| v["bytes"].as_u64() == Some(s.bytes));
    s.largest = match cached {
        Some(v) => v["largest"]
            .as_array()
            .map(|a| a.iter().filter_map(|e| Some((crate::leftout::shown(e["path"].as_str()?)?, e["bytes"].as_u64()?))).take(LARGEST_MAX).collect())
            .unwrap_or_default(),
        None => {
            let l = largest(repo, SCAN_TIME);
            if !l.is_empty() {
                let tmp = dir.join("repo-largest.json.tmp");
                let body = json!({"bytes": s.bytes, "largest": list_json(&l)}).to_string() + "\n";
                if fs::create_dir_all(dir).is_ok() && fs::write(&tmp, body).is_ok() {
                    let _ = fs::rename(&tmp, &cache);
                }
            }
            l
        }
    };
    Some(s)
}

/// The biggest files in the whole history: at most five, biggest first, each path once, only plain relative paths. Gives up
/// (returns nothing) after `limit` of time. Only names and sizes are read, never a file's contents.
pub fn largest(repo: &Path, limit: Duration) -> Vec<(String, u64)> {
    let git = |args: &[&str]| {
        let mut c = Command::new("git");
        c.arg("-C").arg(repo).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").stderr(Stdio::null());
        c
    };
    let Ok(mut walk) = git(&["rev-list", "--objects", "--all"]).stdin(Stdio::null()).stdout(Stdio::piped()).spawn() else { return Vec::new() };
    let Some(walk_out) = walk.stdout.take() else { return Vec::new() };
    let Ok(mut sizes) = git(&["cat-file", "--batch-check=%(objecttype) %(objectsize) %(rest)"]).stdin(Stdio::from(walk_out)).stdout(Stdio::piped()).spawn() else {
        let _ = walk.kill();
        let _ = walk.wait();
        return Vec::new();
    };
    let Some(out) = sizes.stdout.take() else { return Vec::new() };
    let (tx, rx) = mpsc::channel::<String>();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok).take(SCAN_LINES) {
            if line.starts_with("blob ") && tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + limit;
    let mut best: Vec<(String, u64)> = Vec::new();
    let finished = loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else { break false };
        match rx.recv_timeout(left) {
            Ok(line) => {
                let mut it = line.splitn(3, ' ');
                let (_, Some(size), Some(path)) = (it.next(), it.next().and_then(|s| s.parse::<u64>().ok()), it.next()) else { continue };
                let Some(path) = crate::leftout::shown(path) else { continue };
                match best.iter_mut().find(|b| b.0 == path) {
                    Some(b) => b.1 = b.1.max(size),
                    None => best.push((path, size)),
                }
                best.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                best.truncate(LARGEST_MAX);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break true,
            Err(mpsc::RecvTimeoutError::Timeout) => break false,
        }
    };
    let _ = walk.kill();
    let _ = sizes.kill();
    let _ = walk.wait();
    let _ = sizes.wait();
    let _ = reader.join();
    if finished { best } else { Vec::new() }
}

/// The advice sentence. Fixed: nothing is copied from git or the files.
pub fn advice(percent: u64) -> String {
    format!("Your private backup is getting big ({percent}% of its space). Hestia leaves large files out; see what is taking space.")
}
/// What a size rejection by GitHub is called, whatever GitHub's own words were.
pub const REFUSED_SIZE: &str = "GitHub refused a file because it is too big.";

/// `lifestream repo-size [--repo DIR]`: one JSON line `{"repo":{bytes,budget_bytes,percent,largest}}`, `{"repo":null}` when unknown.
pub fn cmd(repo: Option<PathBuf>, share: Option<PathBuf>) -> anyhow::Result<()> {
    let repo = repo.or_else(crate::settings_home).or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join("Home")));
    let dir = crate::backup::dir_of(share)?;
    let v = repo.and_then(|r| measure_full(&r, budget_bytes(), &dir)).map(|s| s.to_json());
    println!("{}", json!({"repo": v}));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(repo: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["-c", "user.email=t@t.t", "-c", "user.name=t", "-c", "commit.gpgsign=false"])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
    fn fresh(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ls-reposize-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        sh(&d, &["init", "-q", "-b", "main"]);
        d
    }

    #[test]
    fn budget_default_override_and_garbage() {
        assert_eq!(budget_bytes_in(""), 1 << 30);
        assert_eq!(budget_bytes_in("scheme=dark\nrepo_budget_mb=200\n"), 200 << 20);
        for bad in ["repo_budget_mb=0", "repo_budget_mb=abc", "repo_budget_mb=-5", "repo_budget_mb="] {
            assert_eq!(budget_bytes_in(bad), 1 << 30, "{bad}");
        }
        assert_eq!(budget_bytes_in("repo_budget_mb=18446744073709551615"), MAX_BUDGET_MB << 20, "capped, never overflows");
    }

    #[test]
    fn size_of_a_synthetic_repository_and_its_percent() {
        let d = fresh("size");
        let mut x = 12345u32;
        let blob: Vec<u8> = (0..300_000u32).map(|_| { x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223); (x >> 24) as u8 }).collect();
        fs::write(d.join("big.bin"), &blob).unwrap();
        fs::write(d.join("small.txt"), "hi").unwrap();
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-q", "-m", "x"]);
        let s = measure(&d, 1 << 20).unwrap();
        assert!(s.bytes >= 100_000 && s.bytes < 600_000, "{}", s.bytes);
        assert_eq!(s.budget_bytes, 1 << 20);
        assert_eq!(s.percent, s.bytes * 100 / (1 << 20));
        assert_eq!(measure(&d, 100 << 20).unwrap().percent, 0, "a smaller share of a bigger budget");
        let l = largest(&d, Duration::from_secs(20));
        assert_eq!(l[0], ("big.bin".to_string(), 300_000));
        assert_eq!(l[1].0, "small.txt");
        // the full measure caches by size and reads it back
        let share = d.join("share");
        let a = measure_full(&d, 1 << 20, &share).unwrap();
        assert_eq!(a.largest.len(), 2);
        assert_eq!(measure_full(&d, 1 << 20, &share).unwrap().largest, a.largest);
    }

    #[test]
    fn largest_is_capped_to_five_and_each_path_once() {
        let d = fresh("cap");
        for i in 0..8u8 {
            fs::write(d.join(format!("f{i}.bin")), vec![i; 1000 * (i as usize + 1)]).unwrap();
        }
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-q", "-m", "x"]);
        fs::write(d.join("f0.bin"), vec![9u8; 50_000]).unwrap();
        sh(&d, &["commit", "-qam", "y"]);
        let l = largest(&d, Duration::from_secs(20));
        assert_eq!(l.len(), 5);
        assert_eq!(l[0], ("f0.bin".to_string(), 50_000));
        assert_eq!(l.iter().filter(|p| p.0 == "f0.bin").count(), 1);
        assert!(l.windows(2).all(|w| w[0].1 >= w[1].1));
    }

    #[test]
    fn largest_never_lists_unsafe_paths() {
        let d = fresh("unsafe");
        fs::write(d.join("ok.bin"), vec![1u8; 2000]).unwrap();
        fs::write(d.join("evil\u{1b}[31m.bin"), vec![2u8; 9000]).unwrap();
        fs::write(d.join("rtl\u{202e}gpj.bin"), vec![3u8; 8000]).unwrap();
        fs::write(d.join("back\\slash.bin"), vec![4u8; 7000]).unwrap();
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-q", "-m", "x"]);
        let l = largest(&d, Duration::from_secs(20));
        assert_eq!(l.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), vec!["ok.bin"]);
        // a hostile cache file is not believed either
        let share = d.join("share");
        fs::create_dir_all(&share).unwrap();
        let s = measure(&d, 1 << 20).unwrap();
        let hostile = json!({"bytes": s.bytes, "largest": [{"path": "/etc/passwd", "bytes": 1}, {"path": "../x", "bytes": 2}, {"path": "a\u{7}b", "bytes": 3}, {"path": "fine/x", "bytes": 4}]});
        fs::write(share.join("repo-largest.json"), hostile.to_string()).unwrap();
        assert_eq!(measure_full(&d, 1 << 20, &share).unwrap().largest, vec![("fine/x".to_string(), 4)]);
    }

    #[test]
    fn a_scan_out_of_time_reports_nothing() {
        let d = fresh("slow");
        fs::write(d.join("a"), "x").unwrap();
        sh(&d, &["add", "-A"]);
        sh(&d, &["commit", "-q", "-m", "x"]);
        assert!(largest(&d, Duration::ZERO).is_empty());
    }

    #[test]
    fn garbage_is_unknown_and_never_panics() {
        let d = std::env::temp_dir().join(format!("ls-reposize-{}-garbage", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".git/objects")).unwrap();
        fs::write(d.join(".git/HEAD"), "\u{0}\u{1}garbage").unwrap();
        assert_eq!(measure(&d, 1 << 20), None);
        assert!(largest(&d, Duration::from_secs(5)).is_empty());
        assert_eq!(measure(&d.join("nope"), 1 << 20), None);
        assert_eq!(measure(&d, 0), None);
        assert_eq!(measure_full(&d, 1 << 20, &d.join("share")), None);
    }

    #[test]
    fn the_sentence_is_fixed() {
        assert_eq!(advice(83), "Your private backup is getting big (83% of its space). Hestia leaves large files out; see what is taking space.");
    }
}
