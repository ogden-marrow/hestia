//! Stand-ins the end-to-end tests share: a model server on a loopback port the OS chose, and an `nvidia-smi` script.
//! With both, a run of the engine reads no real graphics card and reaches no real model server.

use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A stand-in `nvidia-smi` in `bin` (put it first on the PATH) that answers "free MB, utilisation %".
pub fn fake_nvidia(bin: &Path, line: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(bin).unwrap();
    let p = bin.join("nvidia-smi");
    fs::write(&p, format!("#!/bin/sh\necho '{line}'\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A loopback stand-in for a model server; remembers every path it was asked for.
pub fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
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
                "/api/chat" => serde_json::json!({"message": {"content": r#"{"kind":"unsure","what":"some files"}"#}}).to_string(),
                "/api/pull" => "{\"status\":\"pulling manifest\"}\n{\"status\":\"downloading\",\"completed\":5,\"total\":10}\n{\"status\":\"success\"}\n".into(),
                _ => "{}".into(),
            };
            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
        }
    });
    (host, seen)
}
