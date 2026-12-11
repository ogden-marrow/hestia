//! Hestia's own model runtime (#295), end to end through the `lifestream` program in a scratch HOME.
//! Nothing here touches the real home, and nothing connects to a system Ollama: every "model server" is a stub on a loopback
//! port the OS chose, and `nvidia-smi` is a stub script on a scratch PATH.

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

struct Scratch {
    home: PathBuf,
    bin: PathBuf,
    stream: PathBuf,
}

fn scratch(tag: &str) -> Scratch {
    let home = std::env::temp_dir().join(format!("ls-models-{tag}-{}", std::process::id()));
    assert!(home.starts_with(std::env::temp_dir()));
    let _ = fs::remove_dir_all(&home);
    let (bin, stream) = (home.join("bin"), home.join("stream"));
    fs::create_dir_all(home.join(".config/hestia")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    // a stream with one record to embed
    let docs = home.join("docs");
    fs::create_dir_all(&docs).unwrap();
    fs::write(docs.join("tax-return-2024.pdf"), b"%PDF-1.4 test").unwrap();
    let manifest = home.join("rules.toml");
    fs::write(&manifest, "").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_lifestream")).args(["scan"]).arg(&docs).arg("--out").arg(&stream).arg("--manifest").arg(&manifest).env("HOME", &home).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    Scratch { home, bin, stream }
}

impl Scratch {
    fn settings(&self, text: &str) { fs::write(self.home.join(".config/hestia/settings"), text).unwrap(); }
    /// a stand-in `nvidia-smi` that answers "free MB, utilisation %"
    fn nvidia(&self, line: &str) {
        let p = self.bin.join("nvidia-smi");
        fs::write(&p, format!("#!/bin/sh\necho '{line}'\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_lifestream")).args(args).env("HOME", &self.home).env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display())).output().unwrap()
    }
}

/// A loopback stand-in for a model server; remembers every path it was asked for.
fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let (head_end, len) = loop {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 { break (buf.len(), 0); }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    let len = head.lines().find_map(|l| l.strip_prefix("content-length: ")).and_then(|v| v.trim().parse().ok()).unwrap_or(0usize);
                    break (i + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 { break; }
                buf.extend_from_slice(&tmp[..n]);
            }
            let text = String::from_utf8_lossy(&buf).to_string();
            let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
            s2.lock().unwrap().push(path.clone());
            let body: String = match path.as_str() {
                "/api/ps" => r#"{"models":[]}"#.into(),
                "/api/embed" => {
                    let n = serde_json::from_slice::<Value>(&buf[head_end..]).ok().and_then(|v| v["input"].as_array().map(|a| a.len())).unwrap_or(1);
                    serde_json::json!({"embeddings": vec![vec![0.5, 0.5]; n]}).to_string()
                }
                "/api/pull" => "{\"status\":\"pulling manifest\"}\n{\"status\":\"downloading\",\"completed\":5,\"total\":10}\n{\"status\":\"success\"}\n".into(),
                _ => "{}".into(),
            };
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        }
    });
    (host, seen)
}

fn json_of(o: &Output) -> Value { serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&o.stdout))) }

#[test]
fn by_default_hestia_talks_to_its_own_runtime_not_the_system_one() {
    let s = scratch("default");
    let st = json_of(&s.run(&["models", "status", "--out", s.stream.to_str().unwrap()]));
    assert_eq!(st["host"], "http://127.0.0.1:11436");
    assert_eq!(st["private"], true);
    assert_eq!(st["starts_when_needed"], true);
    assert!(!st.to_string().contains("11434"));
}

#[test]
fn settings_choose_the_host_and_it_is_used() {
    let s = scratch("override");
    let (host, seen) = stub();
    s.settings(&format!("model_host={host}\n"));
    let st = json_of(&s.run(&["models", "status", "--out", s.stream.to_str().unwrap()]));
    assert_eq!(st["host"], host.as_str());
    assert_eq!(st["private"], false);
    assert_eq!(st["up"], true);
    assert!(seen.lock().unwrap().iter().any(|p| p == "/api/ps"), "the stub was asked");
    // and the embedding job goes to that host (no graphics card stub on PATH reads as "nothing to wait for" only if there is no GPU tool)
    s.nvidia("8000, 3");
    let o = s.run(&["embed", "--out", s.stream.to_str().unwrap()]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(seen.lock().unwrap().iter().any(|p| p == "/api/embed"));
}

#[test]
fn a_host_that_is_not_this_computer_is_refused_and_never_contacted() {
    let s = scratch("remote");
    s.settings("model_host=http://203.0.113.7:11434\n");
    let out = s.stream.to_str().unwrap();
    for args in [vec!["embed", "--out", out], vec!["models", "pull", "nomic-embed-text"]] {
        let o = s.run(&args);
        assert!(!o.status.success(), "{args:?} should be refused");
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains("refusing non-local model host"), "{args:?}: {err}");
    }
}

#[test]
fn a_busy_graphics_card_defers_the_job_without_loading_anything() {
    let s = scratch("gpu");
    let (host, seen) = stub();
    s.settings(&format!("model_host={host}\n"));
    s.nvidia("500, 5"); // 500 MB free: not enough
    let o = s.run(&["embed", "--out", s.stream.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(75), "deferred, not failed: {}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stderr).contains("Waiting for the graphics card"));
    assert!(!seen.lock().unwrap().iter().any(|p| p == "/api/embed"), "nothing was sent to a model while the card was busy");
    // the status says so in plain words, additively
    let st = json_of(&s.run(&["models", "status", "--out", s.stream.to_str().unwrap()]));
    assert!(st["waiting"].as_str().unwrap().contains("Waiting for the graphics card"), "{st}");
    // busy by utilisation alone also defers
    s.nvidia("8000, 90");
    assert_eq!(s.run(&["embed", "--out", s.stream.to_str().unwrap()]).status.code(), Some(75));
    // once it is free the job runs and the waiting note goes away
    s.nvidia("8000, 4");
    assert!(s.run(&["embed", "--out", s.stream.to_str().unwrap()]).status.success());
    let st = json_of(&s.run(&["models", "status", "--out", s.stream.to_str().unwrap()]));
    assert!(st["waiting"].is_null(), "{st}");
}

#[test]
fn pull_goes_only_to_the_private_runtime_and_only_for_listed_models() {
    let s = scratch("pull");
    let (host, seen) = stub();
    s.settings(&format!("model_host={host}\n"));
    let o = s.run(&["models", "pull", "llama3.3:70b"]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("not on Hestia's list"));
    assert!(seen.lock().unwrap().is_empty(), "an unknown model must not even reach the server");
    let o = s.run(&["models", "pull", "nomic-embed-text"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let lines: Vec<Value> = String::from_utf8_lossy(&o.stdout).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.last().unwrap()["event"], "done");
    assert!(lines.iter().any(|l| l["event"] == "progress" && l["completed"] == 5 && l["total"] == 10));
    assert_eq!(seen.lock().unwrap().as_slice(), ["/api/pull"], "pull never lists, removes or touches other models");
    // the model chosen in the settings is allowed too
    s.settings(&format!("model_host={host}\nmodel=mine:7b\n"));
    assert!(s.run(&["models", "pull", "mine:7b"]).status.success());
    // the system Ollama's usual port is refused outright
    s.settings("model_host=http://127.0.0.1:11434\n");
    let o = s.run(&["models", "pull", "nomic-embed-text"]);
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("own runtime"));
}

#[test]
fn the_allowlist_file_is_in_the_repository_and_names_the_defaults() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../packaging/models-allowlist.txt");
    let t = fs::read_to_string(p).unwrap();
    for m in ["nomic-embed-text", "qwen3:4b-instruct-2507-q4_K_M", "qwen3.5:4b"] { assert!(t.lines().any(|l| l == m), "{m}"); }
}
