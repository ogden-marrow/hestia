//! `files save`, `restore` and `verify` against a temporary home, a pretend GitHub on this computer (releases and their
//! assets included) and a local bare repository as the home repository's copy.

use super::*;
use crate::auth::Endpoints;
use crate::restore::{restore, verify, Options};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Default)]
struct Hub {
    private: bool,
    owner: String,
    releases: BTreeMap<String, u64>,
    /// asset id to its bytes
    assets: BTreeMap<u64, Vec<u8>>,
    /// every request's first line
    requests: Vec<String>,
    /// a signed download link was asked for with the sign-in attached
    leaked_token: bool,
    /// GitHub stops taking uploads
    broken_uploads: bool,
    next: u64,
}

/// A keyring in memory.
#[derive(Default)]
struct Ring(Mutex<Option<String>>);

impl Store for Ring {
    fn get(&self) -> std::result::Result<Option<String>, StoreErr> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn set(&self, v: &str) -> std::result::Result<(), StoreErr> {
        *self.0.lock().unwrap() = Some(v.to_string());
        Ok(())
    }
    fn delete(&self) -> std::result::Result<(), StoreErr> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

struct World {
    root: PathBuf,
    home: PathBuf,
    hub: Arc<Mutex<Hub>>,
    ep: Endpoints,
    ring: Ring,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn answer(hub: &mut Hub, base: &str, method: &str, path: &str, head: &str, body: Vec<u8>) -> (u16, String, Vec<u8>) {
    let j = |code: u16, v: Value| (code, String::new(), v.to_string().into_bytes());
    let repo = "/repos/ada/home";
    let asked_bytes = head.to_ascii_lowercase().contains("accept: application/octet-stream");
    match (method, path) {
        ("GET", "/user") => j(200, json!({"login": "ada"})),
        ("GET", p) if p == repo => j(200, json!({"private": hub.private, "owner": {"login": hub.owner}})),
        ("GET", p) if p.starts_with("/signed/") => {
            hub.leaked_token |= head.to_ascii_lowercase().contains("authorization:");
            let id: u64 = p[8..].parse().unwrap();
            hub.assets.get(&id).map_or_else(|| j(404, json!({})), |b| (200, String::new(), b.clone()))
        }
        ("GET", p) => {
            let rest = p.strip_prefix(repo).unwrap_or("");
            if let Some(tag) = rest.strip_prefix("/releases/tags/") {
                hub.releases.get(tag).map_or_else(|| j(404, json!({})), |id| j(200, json!({"id": id})))
            } else if let Some(id) = rest.strip_prefix("/releases/assets/").and_then(|i| i.parse::<u64>().ok()) {
                match hub.assets.get(&id) {
                    Some(_) if asked_bytes => (302, format!("Location: {base}/signed/{id}\r\n"), Vec::new()),
                    Some(b) => j(200, json!({"size": b.len(), "state": "uploaded"})),
                    None => j(404, json!({})),
                }
            } else {
                j(404, json!({}))
            }
        }
        ("POST", p) if p == format!("{repo}/releases") => {
            let v: Value = serde_json::from_slice(&body).unwrap();
            hub.next += 1;
            let id = hub.next;
            hub.releases.insert(v["tag_name"].as_str().unwrap().to_string(), id);
            j(201, json!({"id": id}))
        }
        ("POST", p) if p.starts_with(&format!("{repo}/releases/")) && p.contains("/assets?name=") => {
            if hub.broken_uploads {
                return j(500, json!({"message": "no"}));
            }
            hub.next += 1;
            let (id, size) = (hub.next, body.len());
            hub.assets.insert(id, body);
            j(201, json!({"id": id, "size": size}))
        }
        _ => j(404, json!({})),
    }
}

fn world(tag: &str) -> World {
    let root = std::env::temp_dir().join(format!("hestia-save-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("git/ada")).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let hub = Arc::new(Mutex::new(Hub { private: true, owner: "ada".into(), ..Default::default() }));
    let (shared, at) = (hub.clone(), base.clone());
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            let (mut data, mut chunk) = (Vec::new(), [0u8; 8192]);
            let split = loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                data.extend_from_slice(&chunk[..n]);
                if let Some(h) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(h);
                }
            };
            let Some(h) = split else { continue };
            let head = String::from_utf8_lossy(&data[..h]).into_owned();
            let want = head.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
            let mut body = data.split_off(h + 4);
            while body.len() < want {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&chunk[..n]);
            }
            let mut words = head.split_whitespace();
            let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
            let mut hub = shared.lock().unwrap();
            hub.requests.push(format!("{method} {path}"));
            let (code, extra, body) = answer(&mut hub, &at, &method, &path, &head, body);
            drop(hub);
            let _ = write!(s, "HTTP/1.1 {code} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        }
    });
    let w = World { home: root.join("home"), root, hub, ep: Endpoints { web: base.clone(), api: base }, ring: Ring::default() };
    // the home repository, with its copy on the pretend GitHub
    let bare = w.bare();
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    w.put("Home/tree.toml", b"version = 1\n");
    w.put("Home/manifest/rules.toml", b"[[rule]]\nsensitive = true\npath = \"Documents/diary\"\n");
    let repo = w.home.join("Home");
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(&repo, "start");
    git(&repo, &["remote", "add", "origin", &format!("file://{}", bare.display())]);
    git(&repo, &["push", "-q", "origin", "main"]);
    w
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

fn token() -> String {
    format!("{}_{}", "gho", "FAKE0123".repeat(5))
}

/// Something the scanner takes for a GitHub token, put together here so this file holds none.
fn secret() -> String {
    format!("{}_{}", "ghp", "a1B2c3D4e5".repeat(4))
}

/// Bytes that are not text and do not compress to nothing, with `mark` readable in them.
fn binary(mark: &str, len: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9u32 ^ mark.len() as u32;
    let mut out: Vec<u8> = (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 24) as u8
        })
        .collect();
    out[..mark.len()].copy_from_slice(mark.as_bytes());
    out[mark.len()] = 0;
    out
}

fn has(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// Every file, folder and link under `dir` with its bytes, time and mode: any write at all shows.
fn fingerprint(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime, u32)> {
    fn walk(p: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, SystemTime, u32)>) {
        let m = fs::symlink_metadata(p).unwrap();
        let bytes = if m.is_file() { fs::read(p).unwrap() } else { Vec::new() };
        out.insert(p.to_path_buf(), (bytes, m.modified().unwrap(), m.mode()));
        if m.is_dir() {
            fs::read_dir(p).unwrap().for_each(|e| walk(&e.unwrap().path(), out));
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

fn events(out: Vec<u8>) -> Vec<Value> {
    String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn summary(events: &[Value]) -> &Value {
    events.iter().find(|e| e["event"] == "summary").unwrap_or_else(|| panic!("no summary: {events:?}"))
}

fn said(events: &[Value], what: &str) -> bool {
    events.iter().any(|e| e["message"].as_str().is_some_and(|m| m.contains(what)))
}

impl World {
    fn bare(&self) -> PathBuf {
        self.root.join("git/ada/home.git")
    }

    fn put(&self, rel: &str, data: &[u8]) {
        let p = self.home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn with<T>(&self, data: &str, run: impl FnOnce(&Ctx) -> T) -> T {
        let (token, base) = (token(), format!("file://{}", self.root.join("git").display()));
        let data = self.root.join(data);
        let lock = self.root.join("watch.lock");
        let ctx = Ctx { token: &token, ep: &self.ep, git_base: &base, exe: Path::new("/usr/bin/true"), data: &data, key: &self.ring, machine: "testbox", piece: 4096, lock: &lock };
        run(&ctx)
    }

    /// Nothing printed ever holds the sign-in, a secret or the recovery key.
    fn checked(&self, out: Vec<u8>) -> Vec<Value> {
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(!text.contains(&token()) && !text.contains(&secret()), "{text}");
        assert!(self.ring.get().unwrap().is_none_or(|k| !text.contains(&k)), "the recovery key was printed");
        events(out)
    }

    fn save(&self, key_saved: bool) -> (bool, Vec<Value>) {
        let mut out = Vec::new();
        let ok = self.with("share/hestia", |c| save(&mut out, c, &self.home, key_saved));
        (ok, self.checked(out))
    }

    fn restore(&self, to: &str, yes: bool, skip_deleted: bool) -> (bool, Vec<Value>) {
        let o = Options { to: self.root.join(to), only: None, from: None, skip_deleted, yes };
        let mut out = Vec::new();
        let ok = self.with("restore-data", |c| restore(&mut out, c, &self.home, &o, None));
        (ok, self.checked(out))
    }

    fn verify(&self, full: bool) -> (bool, Vec<Value>) {
        let mut out = Vec::new();
        let ok = self.with("restore-data", |c| verify(&mut out, c, &self.home, full, None));
        (ok, self.checked(out))
    }

    fn uploads(&self) -> usize {
        self.hub.lock().unwrap().assets.len()
    }

    /// Every byte of every object the home repository's copy holds, and its ref names.
    fn pushed(&self) -> Vec<u8> {
        let o = Command::new("git").arg("-C").arg(self.bare()).args(["cat-file", "--batch", "--batch-all-objects"]).output().unwrap();
        let mut all = o.stdout;
        all.extend(git(&self.bare(), &["ls-tree", "-r", "--full-tree", "--name-only", "main"]).into_bytes());
        all
    }

    /// Every uploaded piece, opened with the recovery key.
    fn opened(&self) -> Vec<u8> {
        let key = Key::parse(&self.ring.get().unwrap().unwrap()).unwrap();
        let mut all = Vec::new();
        for (id, bytes) in &self.hub.lock().unwrap().assets {
            let p = self.root.join(format!("piece-{id}"));
            fs::write(&p, bytes).unwrap();
            vault::open_piece(&p, &key).unwrap().read_to_end(&mut all).unwrap();
            fs::remove_file(p).unwrap();
        }
        all
    }

    fn index(&self) -> Index {
        Repo(self.home.join("Home")).indexes().unwrap().remove("testbox").unwrap()
    }
}

/// What must come back byte for byte.
fn fill_home(w: &World) -> Vec<(&'static str, Vec<u8>)> {
    let wanted: Vec<(&str, Vec<u8>)> = vec![
        ("Documents/notes.txt", b"plain notes\r\nwith CRLF and no last newline".to_vec()),
        ("Documents/nom accentu\u{e9} \"quoted\".txt", "unicode \u{2603}\n".into()),
        ("Documents/empty.txt", Vec::new()),
        ("Documents/run.sh", b"#!/bin/sh\necho hello\n".to_vec()),
        ("Documents/long.txt", "a long line of text\n".repeat(60_000).into_bytes()),
        ("Pictures/photo.raw", binary("PHOTOPLAINTEXT", 11_000)),
        ("Pictures/copy of photo.raw", binary("PHOTOPLAINTEXT", 11_000)),
        ("Pictures/small.raw", binary("SMALLPLAINTEXT", 300)),
        ("toplevel.txt", b"at the top\n".to_vec()),
        ("loose/kept.txt", b"kept beside a gitignore\n".to_vec()),
        ("loose/.gitignore", b"scratch.txt\n".to_vec()),
        ("Home/notes-not-added.md", b"a file the home repository does not track yet\n".to_vec()),
    ];
    for (rel, data) in &wanted {
        w.put(rel, data);
    }
    fs::set_permissions(w.home.join("Documents/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    wanted
}

/// A repository with commits, a stash, changes and new files that GitHub does not have.
fn project(w: &World) -> PathBuf {
    let dir = w.home.join("code/proj");
    w.put("code/proj/src/main.rs", b"fn main() { /* first */ }\n");
    w.put("code/proj/.gitignore", b"ignored.txt\ntarget/\n");
    git(&dir, &["init", "-q", "-b", "trunk"]);
    commit(&dir, "first commit");
    w.put("code/proj/src/main.rs", b"fn main() { /* second */ }\n");
    commit(&dir, "second commit");
    w.put("code/proj/src/main.rs", b"fn main() { /* stashed away */ }\n");
    git(&dir, &["stash", "push", "-q"]);
    w.put("code/proj/src/main.rs", b"fn main() { /* not committed */ }\n");
    w.put("code/proj/new.rs", b"// untracked\n");
    w.put("code/proj/ignored.txt", b"MARK-ignored\n");
    w.put("code/proj/node_modules/x/index.js", b"MARK-rebuilt\n");
    dir
}

/// Things that must never leave this computer; each holds a mark that is looked for in everything sent.
fn private_things(w: &World) {
    w.put("Documents/passwords.txt", b"MARK-passwords\n");
    w.put("Documents/diary/today.txt", b"MARK-own-rule\n");
    w.put("Documents/diary/photo.raw", &binary("MARK-own-rule-binary", 9000));
    w.put("Documents/keys.txt", format!("MARK-token {}\n", secret()).as_bytes());
    let mut blob = binary("MARK-token-in-binary", 9000);
    blob.extend_from_slice(format!("\ntoken={}\n", secret()).as_bytes());
    w.put("Documents/tool.bin", &blob);
    w.put("Documents/chat.jsonl", b"{\"type\":\"user\",\"sessionId\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"MARK-transcript\"}}\n{\"type\":\"assistant\",\"sessionId\":\"1\",\"message\":{\"role\":\"assistant\",\"content\":\"yes\"}}\n");
    w.put(".ssh/id_ed25519", b"MARK-ssh\n");
    w.put("loose/scratch.txt", b"MARK-loose-ignored\n");
    w.put("Downloads/installer-1.2.deb", &binary("MARK-download", 5000));
}

#[test]
fn a_dry_run_asks_nothing_and_creates_nothing() {
    let w = world("dry");
    fill_home(&w);
    project(&w);
    private_things(&w);
    let before = fingerprint(&w.root);
    let mut out = Vec::new();
    dry_run(&mut out, &w.home, Some("ada")).unwrap();
    let e = w.checked(out);
    assert_eq!(fingerprint(&w.root), before, "a dry run wrote something");
    assert!(w.hub.lock().unwrap().requests.is_empty());
    assert!(w.ring.get().unwrap().is_none());
    let s = summary(&e);
    assert!(s["dry_run"] == true && s["repository"].as_u64().unwrap() >= 7 && s["encrypted"].as_u64().unwrap() >= 4 && s["histories"] == 1, "{s}");
    for kept_back in ["Documents/keys.txt", "Documents/passwords.txt", "Documents/diary", "Documents/chat.jsonl", "Documents/tool.bin"] {
        assert!(said(&e, &format!("{kept_back} is not sent")), "{kept_back}: {e:?}");
    }
}

#[test]
fn nothing_is_sent_until_the_recovery_key_is_saved() {
    let w = world("key");
    fill_home(&w);
    let head = git(&w.bare(), &["rev-parse", "main"]);
    for flag in [true, false] {
        // the very first run only makes the key, even when told it was saved: nobody can have saved it yet
        let (ok, e) = w.save(flag);
        assert!(!ok && w.uploads() == 0, "{e:?}");
        assert!(said(&e, "Without it the encrypted files cannot be opened"), "{e:?}");
        assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head);
    }
    assert!(w.ring.get().unwrap().is_some_and(|k| k.starts_with("AGE-SECRET-KEY-PQ-1")));
    assert!(!w.hub.lock().unwrap().requests.iter().any(|r| r.starts_with("POST")));

    let (ok, e) = w.save(true);
    assert!(ok && w.uploads() > 0, "{e:?}");
    // the key is in no file of the home folder, its repository, what was sent, or the data folder
    let key = w.ring.get().unwrap().unwrap();
    assert!(!has(&w.pushed(), &key) && !has(&w.opened(), &key));
    assert!(fingerprint(&w.root).values().all(|(b, _, _)| !has(b, &key)));
    // once on record, the flag is not asked for again
    assert!(w.save(false).0);
    // a copy of the key kept among the files is never sent with them
    let mut shown = Vec::new();
    key_show(&mut shown, &w.ring).unwrap();
    w.put("Documents/my recovery.txt", &shown);
    let (ok, e) = w.save(false);
    assert!(ok && said(&e, "Documents/my recovery.txt is not sent"), "{e:?}");
    assert!(!has(&w.pushed(), &key) && !has(&w.opened(), &key));

    let mut out = Vec::new();
    key_show(&mut out, &w.ring).unwrap();
    assert!(String::from_utf8(out).unwrap().lines().last() == Some(key.as_str()));
    let other = Key::generate().secret();
    let mut sink = Vec::new();
    assert!(key_use(&mut sink, &w.ring, &other).unwrap_err().to_string().contains("it was kept"));
    assert_eq!(w.ring.get().unwrap().unwrap(), key);
    // a computer without the key is asked for it rather than given a new one
    w.ring.delete().unwrap();
    let before = w.uploads();
    let (ok, e) = w.save(true);
    assert!(!ok && w.uploads() == before && said(&e, "files key use") && w.ring.get().unwrap().is_none(), "{e:?}");
    w.ring.set(&other).unwrap();
    let (ok, e) = w.save(true);
    assert!(!ok && said(&e, "not the one these files are locked with"), "{e:?}");
    key_use(&mut sink, &Ring::default(), &format!("# a comment\n{key}\n")).unwrap();
}

#[test]
fn what_is_saved_comes_back_byte_for_byte_and_nothing_private_leaves() {
    let w = world("round");
    let wanted = fill_home(&w);
    let proj = project(&w);
    private_things(&w);
    w.save(false);
    let (ok, e) = w.save(true);
    assert!(ok, "{e:?}");

    // nothing that must not leave is in any git object or any opened piece, and no name of it in the list
    let (pushed, opened) = (w.pushed(), w.opened());
    for mark in ["MARK-passwords", "MARK-own-rule", "MARK-token", "MARK-token-in-binary", "MARK-transcript", "MARK-ssh", "MARK-loose-ignored", "MARK-ignored", "MARK-rebuilt", "MARK-download", &secret()] {
        assert!(!has(&pushed, mark), "{mark} is in the repository");
        assert!(!has(&opened, mark), "{mark} is in a piece");
    }
    let index = w.index();
    let names: String = index.files.keys().chain(index.again.keys()).map(|k| format!("{k}\n")).collect();
    for name in ["passwords", "diary", "keys.txt", "tool.bin", "chat.jsonl", ".ssh", "scratch", "ignored.txt", "node_modules", "installer"] {
        assert!(name == "installer" || !names.contains(name), "{name} is listed: {names}");
    }
    assert!(index.again.contains_key("Downloads/installer-1.2.deb") && !index.files.contains_key("Downloads/installer-1.2.deb"), "{names}");

    // text is in the repository as it is; the rest is nowhere in it, and no asset holds plaintext
    assert_eq!(git(&w.bare(), &["show", "main:files/Documents/notes.txt"]).as_bytes(), wanted[0].1);
    assert!(!git(&w.bare(), &["ls-tree", "-r", "--name-only", "main"]).contains("Pictures"));
    assert!(!has(&pushed, "PHOTOPLAINTEXT") && !has(&pushed, "SMALLPLAINTEXT"));
    assert!(has(&opened, "PHOTOPLAINTEXT") && has(&opened, "SMALLPLAINTEXT"));
    for asset in w.hub.lock().unwrap().assets.values() {
        assert!(asset.starts_with(b"age-encryption.org/v1\n"));
        for plain in ["PHOTOPLAINTEXT", "SMALLPLAINTEXT", "a long line of text", "Pictures/"] {
            assert!(!has(asset, plain), "{plain} left unencrypted");
        }
    }
    // large files are split, and the same bytes are sent once
    assert!(index.files["Pictures/photo.raw"].parts.len() >= 3);
    assert_eq!(index.files["Pictures/photo.raw"].parts, index.files["Pictures/copy of photo.raw"].parts);
    assert!(index.files["Documents/long.txt"].git.is_none());
    // the home repository's own working copy stays clean and is on GitHub as it is here
    let repo = w.home.join("Home");
    assert_eq!(git(&repo, &["rev-parse", "main"]), git(&w.bare(), &["rev-parse", "main"]));
    assert_eq!(git(&repo, &["status", "--porcelain"]), "?? notes-not-added.md");
    assert!(!w.root.join("share/hestia/files-save-work").exists(), "temporary pieces were left behind");

    let (ok, e) = w.verify(false);
    assert!(ok && summary(&e)["problems"] == 0, "{e:?}");
    let (ok, e) = w.verify(true);
    assert!(ok && summary(&e)["problems"] == 0, "{e:?}");

    // a dry restore writes nothing
    let (ok, e) = w.restore("back", false, false);
    assert!(ok && !w.root.join("back").exists() && summary(&e)["files"].as_u64().unwrap() >= wanted.len() as u64, "{e:?}");

    // one file already there is left exactly as it is
    w.put("../back/toplevel.txt", b"mine, not to be overwritten\n");
    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    let back = w.root.join("back");
    for (rel, data) in &wanted {
        let expect: &[u8] = if *rel == "toplevel.txt" { b"mine, not to be overwritten\n" } else { data };
        assert_eq!(&fs::read(back.join(rel)).unwrap_or_else(|x| panic!("{rel}: {x}: {e:?}")), expect, "{rel}");
    }
    assert_eq!(fs::metadata(back.join("Documents/run.sh")).unwrap().mode() & 0o111, 0o111);
    assert_eq!(fs::metadata(back.join("Pictures/photo.raw")).unwrap().modified().unwrap(), fs::metadata(w.home.join("Pictures/photo.raw")).unwrap().modified().unwrap());
    for never in ["Documents/passwords.txt", "Documents/diary", "Documents/keys.txt", "Documents/tool.bin", "Documents/chat.jsonl", ".ssh", "loose/scratch.txt", "code/proj/ignored.txt", "Downloads"] {
        assert!(!back.join(never).exists(), "{never} came back");
    }
    // the repository has its history, stash and changes again
    let restored = back.join("code/proj");
    for args in [&["log", "--format=%H %s", "trunk"][..], &["status", "--porcelain", "--", ".", ":!node_modules"], &["symbolic-ref", "HEAD"], &["diff"]] {
        assert_eq!(git(&restored, args), git(&proj, args), "{args:?}: {e:?}");
    }
    assert!(git(&restored, &["for-each-ref"]).contains("hestia-saved/stash-"), "{}", git(&restored, &["for-each-ref"]));
    let o = Command::new("git").arg("-C").arg(&restored).args(["cat-file", "--batch", "--batch-all-objects"]).output().unwrap();
    assert!(has(&o.stdout, "stashed away") && !has(&o.stdout, "MARK-"), "history holds what it should not");
    // restoring again changes nothing
    let before = fingerprint(&back);
    let (ok, e) = w.restore("back", true, false);
    assert!(ok && summary(&e)["restored"] == 0, "{e:?}");
    let after = fingerprint(&back);
    assert!(before.iter().filter(|(p, v)| v.2 & 0o170000 == 0o100000 && !p.starts_with(restored.join(".git"))).all(|(p, v)| after.get(p) == Some(v)), "a file was rewritten");
    assert!(!w.hub.lock().unwrap().leaked_token, "the sign-in was sent to a signed link");
}

#[test]
fn unchanged_files_are_not_sent_again_and_deleted_ones_are_kept() {
    let w = world("again");
    fill_home(&w);
    project(&w);
    w.save(false);
    assert!(w.save(true).0);
    let (first, head) = (w.uploads(), git(&w.bare(), &["rev-parse", "main"]));

    let (ok, e) = w.save(false);
    assert!(ok && w.uploads() == first && summary(&e)["pieces"] == 0, "{e:?}");
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head, "nothing changed, so nothing was committed");

    w.put("Documents/notes.txt", b"changed\n");
    w.put("Pictures/new.raw", &binary("NEWPLAINTEXT", 500));
    fs::remove_file(w.home.join("Pictures/small.raw")).unwrap();
    fs::remove_file(w.home.join("toplevel.txt")).unwrap();
    // a file that now holds a secret is no longer sent, and its copy leaves the folder
    w.put("Documents/run.sh", format!("TOKEN={}\n", secret()).as_bytes());
    let (ok, e) = w.save(false);
    assert!(ok && w.uploads() == first + 1, "{e:?}");
    let listed = git(&w.bare(), &["ls-tree", "-r", "--name-only", "main"]);
    assert!(listed.contains("files/toplevel.txt") && !listed.contains("files/Documents/run.sh"), "{listed}");
    assert_eq!(git(&w.bare(), &["show", "main:files/Documents/notes.txt"]), "changed");
    assert!(!has(&w.pushed(), &secret()));
    let index = w.index();
    assert!(index.files["toplevel.txt"].gone.is_some() && index.files["Pictures/small.raw"].gone.is_some() && !index.files.contains_key("Documents/run.sh"));

    let (ok, e) = w.restore("all", true, false);
    assert!(ok, "{e:?}");
    assert!(w.root.join("all/toplevel.txt").is_file() && w.root.join("all/Pictures/small.raw").is_file(), "{e:?}");
    let (ok, e) = w.restore("current", true, true);
    assert!(ok && !w.root.join("current/toplevel.txt").exists() && !w.root.join("current/Pictures/small.raw").exists(), "{e:?}");
    assert_eq!(fs::read(w.root.join("current/Documents/notes.txt")).unwrap(), b"changed\n");
}

#[test]
fn an_edited_copy_in_the_repository_is_never_written_over() {
    let w = world("edited");
    w.put("Documents/notes.txt", b"one\n");
    w.save(false);
    assert!(w.save(true).0);
    w.put("Home/files/Documents/notes.txt", b"edited inside the repository\n");
    w.put("Documents/notes.txt", b"two\n");
    let (ok, e) = w.save(false);
    assert!(ok, "{e:?}");
    assert_eq!(fs::read(w.home.join("Home/files/Documents/notes.txt")).unwrap(), b"edited inside the repository\n");
    assert!(w.index().files["Documents/notes.txt"].git.is_none(), "the new version goes encrypted instead");
    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    assert_eq!(fs::read(w.root.join("back/Documents/notes.txt")).unwrap(), b"two\n");
}

#[test]
fn a_public_or_foreign_repository_gets_nothing() {
    let w = world("refused");
    fill_home(&w);
    w.save(false);
    let head = git(&w.bare(), &["rev-parse", "main"]);
    let nothing = |words: &str| {
        let (ok, e) = w.save(true);
        assert!(!ok && said(&e, words), "{words}: {e:?}");
        assert_eq!(w.uploads(), 0);
        assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head);
        assert_eq!(git(&w.home.join("Home"), &["rev-parse", "main"]), head, "nothing was committed either");
    };
    w.hub.lock().unwrap().private = false;
    nothing("is public");
    w.hub.lock().unwrap().private = true;
    w.hub.lock().unwrap().owner = "someone-else".into();
    nothing("your own private repository");
    w.hub.lock().unwrap().owner = "ada".into();
    let repo = w.home.join("Home");
    git(&repo, &["config", "remote.origin.pushurl", "https://example.invalid/ada/home.git"]);
    nothing("not on GitHub");
    git(&repo, &["config", "--unset", "remote.origin.pushurl"]);
    git(&repo, &["remote", "set-url", "origin", &format!("file://{}", w.root.join("git/eve/home.git").display())]);
    nothing("not a repository of the GitHub account");
}

#[test]
fn a_repository_made_public_midway_gets_no_more_and_a_failed_upload_is_tried_again() {
    let w = world("broken");
    fill_home(&w);
    w.save(false);
    w.hub.lock().unwrap().broken_uploads = true;
    let (ok, e) = w.save(true);
    assert!(!ok && w.uploads() == 0, "{e:?}");
    // the list never names what did not arrive
    let index = w.index();
    assert!(index.pieces.is_empty() && index.files.values().all(|f| f.parts.is_empty()));
    assert!(!w.root.join("share/hestia/files-save-work").exists());
    w.hub.lock().unwrap().broken_uploads = false;
    let (ok, e) = w.save(false);
    assert!(ok, "{e:?}");
    assert!(w.verify(true).0);

    // a piece that is damaged or gone is noticed, and what it held is not put in place
    let id = w.index().pieces[&w.index().files["Pictures/photo.raw"].parts[0].piece].asset;
    let good = w.hub.lock().unwrap().assets[&id].clone();
    let mut bad = good.clone();
    let last = bad.len() - 1;
    bad[last] ^= 1;
    w.hub.lock().unwrap().assets.insert(id, bad);
    let (ok, e) = w.verify(true);
    assert!(!ok && said(&e, "Pictures/photo.raw"), "{e:?}");
    let (ok, e) = w.restore("back", true, false);
    assert!(!ok && !w.root.join("back/Pictures/photo.raw").exists(), "{e:?}");
    let left = fingerprint(&w.root.join("back"));
    assert!(left.keys().all(|p| !p.to_string_lossy().contains(".hestia-restoring-")), "{left:?}");
    w.hub.lock().unwrap().assets.remove(&id);
    assert!(!w.verify(false).0);
    // the next save notices and sends it again
    let (ok, e) = w.save(false);
    assert!(ok && said(&e, "sent again"), "{e:?}");
    assert!(w.verify(true).0);
}

#[test]
fn what_cannot_be_read_is_said_and_keeps_what_was_saved_before() {
    let w = world("unread");
    w.put("Documents/shut/inside.txt", b"kept\n");
    w.put("Documents/my file.py", b"password = defaults_for_login_first\n");
    w.put("Documents/token_reader.py", b"def read(): pass\n");
    let proj = project(&w);
    w.save(false);
    let (ok, e) = w.save(true);
    assert!(ok, "{e:?}");
    let index = w.index();
    assert!(index.files.contains_key("Documents/token_reader.py"), "code named for what it handles is saved");
    fs::set_permissions(w.home.join("Documents/shut"), fs::Permissions::from_mode(0o000)).unwrap();
    let config = fs::read(proj.join(".git/config")).unwrap();
    fs::write(proj.join(".git/config"), "[broken").unwrap();
    // code in a file with a space in its name is read as code by the push gate too
    w.put("Documents/my file.py", b"password = defaults_for_login_second\n");
    let (ok, e) = w.save(false);
    fs::set_permissions(w.home.join("Documents/shut"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(proj.join(".git/config"), config).unwrap();
    assert!(!ok && said(&e, "Documents/shut could not be read") && said(&e, "code/proj could not be read"), "{e:?}");
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), git(&w.home.join("Home"), &["rev-parse", "main"]));
    let after = w.index();
    assert!(after.files.contains_key("Documents/shut/inside.txt") && after.files.contains_key("code/proj/new.rs") && after.history.contains_key("code/proj"), "{:?}", after.files.keys());
}

#[test]
fn a_list_from_github_cannot_write_outside_or_into_hidden_places() {
    let w = world("evil");
    w.put("Documents/notes.txt", b"one\n");
    w.save(false);
    assert!(w.save(true).0);
    let repo = w.home.join("Home");
    let at = repo.join("manifest/files/testbox.jsonl");
    let mut text = fs::read_to_string(&at).unwrap();
    let line = text.lines().find(|l| l.contains("\"path\":\"Documents/notes.txt\"")).unwrap().to_string();
    for evil in ["../escaped.txt", ".bashrc", "/abs.txt", "Documents/.git/hooks/pre-commit", "linked/escaped.txt"] {
        text.push_str(&format!("{}\n", line.replace("Documents/notes.txt", evil)));
    }
    fs::write(&at, text).unwrap();
    commit(&repo, "tampered");
    fs::create_dir_all(w.root.join("back")).unwrap();
    fs::create_dir_all(w.root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(w.root.join("elsewhere"), w.root.join("back/linked")).unwrap();
    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    assert!(w.root.join("back/Documents/notes.txt").is_file());
    for none in ["escaped.txt", "back/.bashrc", "back/abs.txt", "back/Documents/.git", "elsewhere/escaped.txt"] {
        assert!(!w.root.join(none).exists(), "{none}");
    }
}
