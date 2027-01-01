//! `files save`, `restore` and `verify` against a temporary home, a pretend GitHub on this computer (releases and their
//! assets included) and a local bare repository as the home repository's copy.

use super::*;
use crate::auth::Endpoints;
use crate::restore::{restore, verify, Options};
use age::secrecy::SecretString;
use std::collections::VecDeque;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// The passphrase the pretend person chooses.
const PASS: &str = "kettle-orbit-nine-wool";

#[derive(Default)]
struct Hub {
    private: bool,
    owner: String,
    releases: BTreeMap<String, u64>,
    /// asset id to its bytes
    assets: BTreeMap<u64, Vec<u8>>,
    /// every request's first line
    requests: Vec<String>,
    /// every byte GitHub was sent
    received: Vec<u8>,
    /// a signed download link was asked for with the sign-in attached
    leaked_token: bool,
    /// GitHub stops taking uploads
    broken_uploads: bool,
    next: u64,
}

/// The person at the terminal: what they type, in order, and what they were asked.
#[derive(Default)]
struct Person {
    types: Mutex<VecDeque<String>>,
    asked: Mutex<Vec<String>>,
}

impl Ask for Person {
    fn ask(&self, prompt: &str) -> Result<SecretString> {
        self.asked.lock().unwrap().push(prompt.to_string());
        self.types.lock().unwrap().pop_front().map(SecretString::from).context(passphrase::NO_TERMINAL)
    }
}

struct World {
    root: PathBuf,
    home: PathBuf,
    hub: Arc<Mutex<Hub>>,
    ep: Endpoints,
    person: Person,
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
            hub.received.extend_from_slice(head.as_bytes());
            hub.received.extend_from_slice(&body);
            let (code, extra, body) = answer(&mut hub, &at, &method, &path, &head, body);
            drop(hub);
            let _ = write!(s, "HTTP/1.1 {code} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(&body);
        }
    });
    let w = World { home: root.join("home"), root, hub, ep: Endpoints { web: base.clone(), api: base }, person: Person::default() };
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
        // other tests set these for the whole process: who commits is said here
        .env_remove("GIT_AUTHOR_NAME").env_remove("GIT_AUTHOR_EMAIL").env_remove("GIT_COMMITTER_NAME").env_remove("GIT_COMMITTER_EMAIL")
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
        let ctx = Ctx { token: &token, ep: &self.ep, git_base: &base, exe: Path::new("/usr/bin/true"), data: &data, ask: &self.person, work_factor: 2, machine: "testbox", piece: 4096, lock: &lock };
        run(&ctx)
    }

    /// Nothing printed ever holds the sign-in, a secret, the passphrase or the recovery key.
    fn checked(&self, out: Vec<u8>) -> Vec<Value> {
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(!text.contains(&token()) && !text.contains(&secret()), "{text}");
        assert!(!text.contains(PASS) && !text.contains("AGE-SECRET-KEY"), "{text}");
        events(out)
    }

    fn types(&self, lines: &[&str]) {
        *self.person.types.lock().unwrap() = lines.iter().map(|l| l.to_string()).collect();
    }

    fn asked(&self) -> usize {
        self.person.asked.lock().unwrap().len()
    }

    fn set_up(&self) -> (bool, Vec<Value>) {
        let mut out = Vec::new();
        let ok = self.with("share/hestia", |c| setup(&mut out, c, &self.home));
        (ok, self.checked(out))
    }

    /// Set up as a person would, typing the passphrase twice.
    fn ready(&self) {
        self.types(&[PASS, PASS]);
        let (ok, e) = self.set_up();
        assert!(ok, "{e:?}");
    }

    /// Saving asks the person nothing.
    fn save(&self) -> (bool, Vec<Value>) {
        let before = self.asked();
        let mut out = Vec::new();
        let ok = self.with("share/hestia", |c| save(&mut out, c, &self.home));
        assert_eq!(self.asked(), before, "saving asked for something");
        (ok, self.checked(out))
    }

    fn restore(&self, to: &str, yes: bool, skip_deleted: bool) -> (bool, Vec<Value>) {
        self.types(&[PASS]);
        self.restore_typing(to, yes, skip_deleted)
    }

    fn restore_typing(&self, to: &str, yes: bool, skip_deleted: bool) -> (bool, Vec<Value>) {
        let o = Options { to: self.root.join(to), only: None, from: None, skip_deleted, yes };
        let mut out = Vec::new();
        let ok = self.with("restore-data", |c| restore(&mut out, c, &self.home, &o));
        (ok, self.checked(out))
    }

    fn verify(&self, full: bool) -> (bool, Vec<Value>) {
        self.types(&[PASS]);
        let mut out = Vec::new();
        let ok = self.with("restore-data", |c| verify(&mut out, c, &self.home, full));
        (ok, self.checked(out))
    }

    fn uploads(&self) -> usize {
        self.hub.lock().unwrap().assets.len()
    }

    /// Every byte of every object the home repository's copy holds, and its file names.
    fn pushed(&self) -> Vec<u8> {
        let o = Command::new("git").arg("-C").arg(self.bare()).args(["cat-file", "--batch", "--batch-all-objects"]).output().unwrap();
        let mut all = o.stdout;
        all.extend(git(&self.bare(), &["ls-tree", "-r", "--full-tree", "--name-only", "main"]).into_bytes());
        all
    }

    /// The recovery key, got out of the repository with the passphrase.
    fn key(&self) -> String {
        let locked = Repo(self.home.join("Home")).committed(KEY_FILE).unwrap().unwrap();
        passphrase::unlock(&locked, &SecretString::from(PASS.to_string())).unwrap().unwrap().expose_secret().to_string()
    }

    /// Every uploaded piece, opened with the recovery key.
    fn opened(&self) -> Vec<u8> {
        let key = Key::parse(&self.key()).unwrap();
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

/// A home with what is never sent, what only goes encrypted, chats, and what is not worth sending. Each holds a mark
/// that is looked for in everything sent.
fn private_things(w: &World) {
    // never sent, encrypted or not
    w.put("Documents/diary/today.txt", b"MARK-never-own-rule\n");
    w.put("Documents/diary/photo.raw", &binary("MARK-never-own-rule-binary", 9000));
    w.put(".ssh/id_ed25519", b"MARK-never-ssh\n");
    w.put("code-notes/.ssh/key", b"MARK-never-nested-ssh\n");
    w.put("Documents/old profile/logins.json", b"MARK-never-logins\n");
    w.put(".claude/.credentials.json", b"{\"t\":\"MARK-never-claude-sign-in\"}\n");
    w.put(".claude/settings.json", b"{\"env\":\"MARK-never-claude-settings\"}\n");
    w.put(".codex/auth.json", b"{\"t\":\"MARK-never-codex\"}\n");
    w.put(".gemini/oauth_creds.json", b"{\"t\":\"MARK-never-gemini\"}\n");
    w.put("Documents/diary-chat/.aider.chat.history.md", b"MARK-kept-aider chat\n");
    // only encrypted
    w.put("Documents/passwords.txt", b"MARK-sealed-passwords\n");
    w.put("Documents/keys.txt", format!("MARK-sealed-token {}\n", secret()).as_bytes());
    let mut blob = binary("MARK-sealed-token-in-binary", 9000);
    blob.extend_from_slice(format!("\ntoken={}\n", secret()).as_bytes());
    w.put("Documents/tool.bin", &blob);
    w.put("Documents/tax/return.txt", b"MARK-sealed-private-folder\n");
    w.put("Documents/wifi.txt", b"MARK-sealed-says: the password is hunter2\n");
    // chats
    w.put("Documents/chat.jsonl", CHAT);
    w.put(".claude/projects/-x-code-proj/0f0f0f0f-1111-2222-3333-444444444444.jsonl", b"{\"type\":\"user\",\"text\":\"MARK-chat-claude\"}\n");
    w.put(".claude/history.jsonl", b"{\"display\":\"MARK-chat-claude-history\"}\n");
    w.put(".codex/sessions/2026/01/02/rollout-1.jsonl", b"{\"text\":\"MARK-chat-codex\"}\n");
    w.put(".gemini/tmp/abc/chats/session-1.json", b"{\"text\":\"MARK-chat-gemini\"}\n");
    // not worth sending
    w.put("loose/scratch.txt", b"MARK-skipped-loose-ignored\n");
    w.put("Downloads/installer-1.2.deb", &binary("MARK-skipped-download", 5000));
}

const CHAT: &[u8] = b"{\"type\":\"user\",\"sessionId\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"MARK-chat-loose\"}}\n{\"type\":\"assistant\",\"sessionId\":\"1\",\"message\":{\"role\":\"assistant\",\"content\":\"yes\"}}\n";

const NEVER: &[&str] = &["MARK-never-own-rule", "MARK-never-own-rule-binary", "MARK-never-ssh", "MARK-never-nested-ssh", "MARK-never-logins", "MARK-never-claude-sign-in", "MARK-never-claude-settings", "MARK-never-codex", "MARK-never-gemini", "MARK-skipped-loose-ignored", "MARK-skipped-download"];
const SEALED: &[&str] = &["MARK-sealed-passwords", "MARK-sealed-token", "MARK-sealed-token-in-binary", "MARK-sealed-private-folder", "MARK-sealed-says", "MARK-chat-loose", "MARK-chat-claude", "MARK-chat-claude-history", "MARK-chat-codex", "MARK-chat-gemini", "MARK-kept-aider"];

#[test]
fn a_dry_run_asks_nothing_and_creates_nothing() {
    let w = world("dry");
    fill_home(&w);
    project(&w);
    private_things(&w);
    w.put("Downloads/bigger.iso", &binary("MARK-skipped-iso", 20_000));
    let before = fingerprint(&w.root);
    let mut out = Vec::new();
    dry_run(&mut out, &w.home, Some("ada"), None).unwrap();
    let e = w.checked(out);
    assert_eq!(fingerprint(&w.root), before, "a dry run wrote something");
    assert!(w.hub.lock().unwrap().requests.is_empty() && w.asked() == 0);
    let s = summary(&e);
    assert!(s["dry_run"] == true && s["set_up"] == false && s["repository"].as_u64().unwrap() >= 7 && s["encrypted"].as_u64().unwrap() >= 7 && s["chats"].as_u64().unwrap() >= 6 && s["histories"] == 1, "{s}");
    assert!(s["message"].as_str().unwrap().contains("lifestream files setup") && s["message"].as_str().unwrap().contains("keep = true"), "{s}");
    // what is left out as downloadable is listed biggest first, with sizes
    let left: Vec<(&str, u64)> = e.iter().filter(|x| x["event"] == "again").map(|x| (x["path"].as_str().unwrap(), x["bytes"].as_u64().unwrap())).collect();
    assert_eq!(left, [("Downloads/bigger.iso", 20_000), ("Downloads/installer-1.2.deb", 5000)], "{e:?}");
    assert!(said(&e, "Downloads/bigger.iso (20 KB) is not saved"), "{e:?}");
    assert!(said(&e, "Documents/diary is not sent") || said(&e, "Documents/diary/today.txt is not sent"), "{e:?}");
    let text = serde_json::to_string(&e).unwrap();
    assert!(!text.contains("MARK-"), "contents were printed: {text}");
}

#[test]
fn setup_asks_twice_refuses_weak_ones_and_keeps_only_a_locked_key() {
    let w = world("setup");
    fill_home(&w);
    let head = git(&w.bare(), &["rev-parse", "main"]);
    // before it, a save sends nothing and says what to run
    let (ok, e) = w.save();
    assert!(!ok && w.uploads() == 0 && said(&e, "lifestream files setup"), "{e:?}");
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head);
    // no terminal, weak ones and a mistyped one set nothing
    for typed in [&[][..], &["password1234", "short", "aaaaaaaaaaaaaaaa"], &[PASS, "kettle-orbit-nine-woo", PASS, "x", PASS, "y"]] {
        w.types(typed);
        let (ok, e) = w.set_up();
        assert!(!ok, "{typed:?}: {e:?}");
        assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head, "{typed:?}");
        assert!(!w.home.join("Home/manifest/files").exists());
    }
    // a weak one, then a good one typed twice
    w.types(&["123456789012", PASS, PASS]);
    let (ok, e) = w.set_up();
    assert!(ok && said(&e, "too easy to guess") && said(&e, "Without the passphrase your encrypted files cannot be opened"), "{e:?}");
    let locked = Repo(w.home.join("Home")).committed(KEY_FILE).unwrap().unwrap();
    assert!(locked.starts_with(b"age-encryption.org/v1\n") && !has(&locked, "AGE-SECRET-KEY"));
    assert!(w.key().starts_with("AGE-SECRET-KEY-PQ-1"));
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), git(&w.home.join("Home"), &["rev-parse", "main"]));
    assert_eq!(git(&w.home.join("Home"), &["status", "--porcelain"]), "?? notes-not-added.md");

    // again changes nothing and asks nothing
    let (head, asked) = (git(&w.bare(), &["rev-parse", "main"]), w.asked());
    let (ok, e) = w.set_up();
    assert!(ok && said(&e, "already has a recovery key") && w.asked() == asked, "{e:?}");
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head);

    // saving runs unattended, and neither the passphrase nor the open key is anywhere
    let (ok, e) = w.save();
    assert!(ok && w.uploads() > 0, "{e:?}");
    let key = w.key();
    for (what, bytes) in [("the repository", w.pushed()), ("the pieces", w.opened()), ("what GitHub was sent", w.hub.lock().unwrap().received.clone())] {
        assert!(!has(&bytes, PASS) && !has(&bytes, &key), "found in {what}");
    }
    for (path, (bytes, _, _)) in fingerprint(&w.root) {
        assert!(!has(&bytes, PASS) && !has(&bytes, &key), "found in {}", path.display());
    }

    // a key swapped in the repository is not used
    let other = Key::generate().recipient();
    fs::write(w.home.join("Home/manifest/files/recovery-key.pub"), format!("{other}\n")).unwrap();
    commit(&w.home.join("Home"), "swapped");
    w.put("Pictures/new.raw", &binary("NEWPLAINTEXT", 500));
    let before = w.uploads();
    let (ok, e) = w.save();
    assert!(!ok && w.uploads() == before && said(&e, "not the one"), "{e:?}");
}

#[test]
fn a_wrong_passphrase_fails_cleanly() {
    let w = world("wrong");
    fill_home(&w);
    w.ready();
    assert!(w.save().0);
    w.types(&["not-the-passphrase-1", "not-the-passphrase-2", "not-the-passphrase-3", PASS]);
    let (ok, e) = w.restore_typing("back", true, false);
    assert!(!ok && said(&e, "that is not the passphrase"), "{e:?}");
    assert!(!w.root.join("back").exists(), "something was written");
    assert!(!w.root.join("restore-data").exists() || fs::read_dir(w.root.join("restore-data")).unwrap().next().is_none());
    // nothing to type on: the same
    w.types(&[]);
    let (ok, e) = w.restore_typing("back", true, false);
    assert!(!ok && said(&e, "terminal") && !w.root.join("back").exists(), "{e:?}");
    // the right one on the second try
    w.types(&["not-the-passphrase-1", PASS]);
    let (ok, e) = w.restore_typing("back", true, false);
    assert!(ok && w.root.join("back/Pictures/photo.raw").is_file(), "{e:?}");
}

#[test]
fn what_is_saved_comes_back_byte_for_byte_and_nothing_private_lies_readable() {
    let w = world("round");
    let wanted = fill_home(&w);
    let proj = project(&w);
    private_things(&w);
    w.ready();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");

    // what must not leave is in no git object and no opened piece; secrets and chats only in the pieces
    let (pushed, opened) = (w.pushed(), w.opened());
    for mark in NEVER.iter().copied().chain(["MARK-ignored", "MARK-rebuilt"]) {
        assert!(!has(&pushed, mark), "{mark} is in the repository");
        assert!(!has(&opened, mark), "{mark} is in a piece");
    }
    for mark in SEALED.iter().copied().chain([secret().as_str()]) {
        assert!(!has(&pushed, mark), "{mark} lies readable in the repository");
        assert!(has(&opened, mark), "{mark} was not saved");
    }
    for asset in w.hub.lock().unwrap().assets.values() {
        assert!(asset.starts_with(b"age-encryption.org/v1\n"));
        for plain in ["PHOTOPLAINTEXT", "SMALLPLAINTEXT", "a long line of text", "Pictures/", "MARK-"] {
            assert!(!has(asset, plain), "{plain} left unencrypted");
        }
    }
    let index = w.index();
    let names: String = index.files.keys().chain(index.again.keys()).map(|k| format!("{k}\n")).collect();
    for name in ["diary/", ".ssh", "scratch", "ignored.txt", "node_modules", "credentials", "settings.json", "auth.json", "oauth", "logins"] {
        assert!(!names.contains(name), "{name} is listed: {names}");
    }
    assert!(index.again.contains_key("Downloads/installer-1.2.deb") && !index.files.contains_key("Downloads/installer-1.2.deb"), "{names}");
    for f in index.files.values().filter(|f| f.chat) {
        assert!(f.git.is_none() && !f.parts.is_empty(), "{f:?}");
    }
    assert_eq!(index.files.values().filter(|f| f.chat).count(), 6, "{names}");

    // text is in the repository as it is; the rest is nowhere in it
    assert_eq!(git(&w.bare(), &["show", "main:files/Documents/notes.txt"]).as_bytes(), wanted[0].1);
    assert!(!git(&w.bare(), &["ls-tree", "-r", "--name-only", "main"]).contains("Pictures"));
    assert!(!has(&pushed, "PHOTOPLAINTEXT") && !has(&pushed, "SMALLPLAINTEXT"));
    assert!(has(&opened, "PHOTOPLAINTEXT") && has(&opened, "SMALLPLAINTEXT"));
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

    // a dry restore writes nothing and asks nothing
    let asked = w.asked();
    let (ok, e) = w.restore("back", false, false);
    assert!(ok && !w.root.join("back").exists() && summary(&e)["files"].as_u64().unwrap() >= wanted.len() as u64 && w.asked() == asked, "{e:?}");

    // one file already there is left exactly as it is
    w.put("../back/toplevel.txt", b"mine, not to be overwritten\n");
    w.put("../back/Restored AI chats/claude/history.jsonl", b"mine too\n");
    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    let back = w.root.join("back");
    for (rel, data) in &wanted {
        let expect: &[u8] = if *rel == "toplevel.txt" { b"mine, not to be overwritten\n" } else { data };
        assert_eq!(&fs::read(back.join(rel)).unwrap_or_else(|x| panic!("{rel}: {x}: {e:?}")), expect, "{rel}");
    }
    assert_eq!(fs::metadata(back.join("Documents/run.sh")).unwrap().mode() & 0o111, 0o111);
    assert_eq!(fs::metadata(back.join("Pictures/photo.raw")).unwrap().modified().unwrap(), fs::metadata(w.home.join("Pictures/photo.raw")).unwrap().modified().unwrap());
    for rel in ["Documents/passwords.txt", "Documents/keys.txt", "Documents/tool.bin", "Documents/tax/return.txt", "Documents/wifi.txt"] {
        assert_eq!(fs::read(back.join(rel)).unwrap_or_else(|x| panic!("{rel}: {x}")), fs::read(w.home.join(rel)).unwrap(), "{rel}");
    }
    // chats are apart, byte for byte, and nothing hidden was made
    let chats = back.join("Restored AI chats");
    for (there, here) in [
        ("Documents/chat.jsonl", "Documents/chat.jsonl"),
        ("claude/projects/-x-code-proj/0f0f0f0f-1111-2222-3333-444444444444.jsonl", ".claude/projects/-x-code-proj/0f0f0f0f-1111-2222-3333-444444444444.jsonl"),
        ("codex/sessions/2026/01/02/rollout-1.jsonl", ".codex/sessions/2026/01/02/rollout-1.jsonl"),
        ("gemini/tmp/abc/chats/session-1.json", ".gemini/tmp/abc/chats/session-1.json"),
        ("Documents/diary-chat/aider.chat.history.md", "Documents/diary-chat/.aider.chat.history.md"),
    ] {
        assert_eq!(fs::read(chats.join(there)).unwrap_or_else(|x| panic!("{there}: {x}: {e:?}")), fs::read(w.home.join(here)).unwrap(), "{there}");
    }
    assert_eq!(fs::read(chats.join("claude/history.jsonl")).unwrap(), b"mine too\n");
    for never in ["Documents/diary", "Documents/chat.jsonl", ".ssh", ".claude", ".codex", ".gemini", "loose/scratch.txt", "code/proj/ignored.txt", "Downloads"] {
        assert!(!back.join(never).exists(), "{never} came back");
    }
    // the repository without a remote has its history, stash and changes again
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

/// A clone at `code/<name>` of a repository on the pretend GitHub, which the clone knows as `https://github.com/ada/<name>.git`.
fn cloned(w: &World, name: &str, files: &[(&str, &[u8])]) -> PathBuf {
    let bare = w.root.join(format!("git/ada/{name}.git"));
    fs::create_dir_all(&bare).unwrap();
    git(&bare, &["init", "-q", "--bare", "-b", "main"]);
    let dir = w.home.join("code").join(name);
    for (rel, data) in files {
        w.put(&format!("code/{name}/{rel}"), data);
    }
    git(&dir, &["init", "-q", "-b", "main"]);
    commit(&dir, "first");
    git(&dir, &["remote", "add", "origin", &format!("file://{}", bare.display())]);
    git(&dir, &["push", "-q", "-u", "origin", "main"]);
    git(&dir, &["remote", "set-url", "origin", &format!("https://github.com/ada/{name}.git")]);
    dir
}

/// What a push would have left behind: the remote and this clone's idea of it move up to `rev`.
fn sent(w: &World, dir: &Path, name: &str, rev: &str) {
    let bare = format!("file://{}", w.root.join(format!("git/ada/{name}.git")).display());
    git(dir, &["push", "-q", &bare, &format!("{rev}:refs/heads/main")]);
    git(dir, &["update-ref", "refs/remotes/origin/main", rev]);
}

/// The files of a working folder, without git's own data.
fn working(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fingerprint(dir).into_iter().filter(|(p, v)| v.2 & 0o170000 == 0o100000 && !p.components().any(|c| c.as_os_str() == ".git"))
        .map(|(p, v)| (p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(), v.0)).collect()
}

#[test]
fn a_repository_with_a_remote_is_saved_as_what_the_remote_lacks_and_rebuilt_from_a_clone() {
    let w = world("remote");
    let big = "MARK-on-the-remote, one of many lines\n".repeat(200).into_bytes();
    let app = cloned(&w, "app", &[
        ("README.md", b"# app\n"), ("big.txt", &big), ("src/main.rs", b"fn main() {}\n"), ("gone.txt", b"to be deleted\n"),
        ("endings.txt", b"one\ntwo\n"), ("run.sh", b"#!/bin/sh\n"), (".gitignore", b"*.log\n.env\nbuilt/\n"),
    ]);
    // squash-merged: the branch's commits are not on the remote, what they hold is
    git(&app, &["checkout", "-q", "-b", "merged-already"]);
    w.put("code/app/feature.txt", b"MARK-squashed feature\n");
    commit(&app, "feature, step one");
    w.put("code/app/feature.txt", b"MARK-squashed feature\nfinished\n");
    commit(&app, "feature, step two");
    git(&app, &["checkout", "-q", "main"]);
    git(&app, &["merge", "-q", "--squash", "merged-already"]);
    git(&app, &["commit", "-qm", "feature, squashed"]);
    sent(&w, &app, "app", "main");
    // real work: a branch, a stash, a commit and changes the remote does not have
    git(&app, &["checkout", "-q", "-b", "wip"]);
    w.put("code/app/wip.txt", b"MARK-unsent branch\n");
    commit(&app, "work in progress");
    git(&app, &["checkout", "-q", "main"]);
    w.put("code/app/src/main.rs", b"fn main() { /* MARK-stashed */ }\n");
    git(&app, &["stash", "push", "-q"]);
    w.put("code/app/local.txt", b"MARK-unpushed commit\n");
    commit(&app, "not pushed");
    w.put("code/app/src/main.rs", b"fn main() { /* MARK-changed */ }\r\n");
    w.put("code/app/staged.txt", b"MARK-staged\n");
    git(&app, &["add", "staged.txt"]);
    w.put("code/app/new dir/untracked.bin", &binary("MARK-untracked", 6000));
    w.put("code/app/.env", format!("TOKEN={}\nMARK-env\n", secret()).as_bytes());
    w.put("code/app/built/deep/prod.env", b"KEY=MARK-env-in-ignored-folder\n");
    fs::remove_file(app.join("gone.txt")).unwrap();
    git(&app, &["worktree", "add", "-q", "-b", "side", w.home.join("code/app-side").to_str().unwrap(), "origin/main"]);
    w.put("code/app-side/side.txt", b"MARK-worktree change\n");
    // none of these is work
    w.put("code/app/endings.txt", b"one\r\ntwo\r\n");
    fs::set_permissions(app.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    w.put("code/app/trace.log", b"MARK-ignored log\n");
    w.put("code/app/built/out.bin", b"MARK-ignored build\n");
    w.put("code/app/.claude/notes.txt", b"MARK-scratch\n");
    w.put("code/app/.file.swp", b"MARK-swap\n");
    // a clone with nothing of its own, and one with only line endings and a squashed branch
    cloned(&w, "clean", &[("a.txt", b"MARK-clean\n")]);
    let noise = cloned(&w, "noise", &[("a.txt", b"MARK-noise\nsecond\n")]);
    w.put("code/noise/a.txt", b"MARK-noise\r\nsecond\r\n");
    fs::set_permissions(noise.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();

    w.ready();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    let index = w.index();
    let saved: Vec<&str> = index.files.keys().map(String::as_str).filter(|k| k.starts_with("code/app/")).collect();
    assert_eq!(saved, ["code/app/.env", "code/app/built/deep/prod.env", "code/app/new dir/untracked.bin", "code/app/src/main.rs", "code/app/staged.txt"], "{e:?}");
    assert!(!has(&w.pushed(), "MARK-env-in-ignored-folder"));
    assert_eq!(index.history.keys().collect::<Vec<_>>(), ["code/app", "code/app-side"], "{e:?}");
    let h = &index.history["code/app"];
    assert_eq!((h.clone.as_deref(), h.head.as_deref(), h.deleted.clone()), (Some("https://github.com/ada/app.git"), Some("main"), vec!["gone.txt".to_string()]));
    for name in ["code/clean", "code/noise"] {
        assert_eq!(index.again[name], format!("git clone https://github.com/ada/{}.git", &name[5..]));
    }
    let (pushed, opened) = (w.pushed(), w.opened());
    for mark in ["MARK-on-the-remote", "MARK-squashed", "MARK-ignored", "MARK-scratch", "MARK-swap", "MARK-clean", "MARK-noise"] {
        assert!(!has(&pushed, mark) && !has(&opened, mark), "{mark} was sent");
    }
    assert!(!has(&pushed, "MARK-env") && !has(&pushed, &secret()) && has(&opened, "MARK-env"));
    let (ok, e) = w.verify(true);
    assert!(ok, "{e:?}");
    // nothing new the next time
    let uploads = w.uploads();
    let (ok, e) = w.save();
    assert!(ok && w.uploads() == uploads, "{e:?}");

    // the dry run of a restore clones nothing
    let (ok, e) = w.restore("back", false, false);
    assert!(ok && !w.root.join("back").exists() && said(&e, "would be cloned from https://github.com/ada/app.git"), "{e:?}");
    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    let back = w.root.join("back/code/app");
    let (mut here, mut there) = (working(&app), working(&back));
    // what is not work: ignored files, scratch, and line endings alone
    here.retain(|k, _| !["trace.log", "built/out.bin", ".claude/notes.txt", ".file.swp"].contains(&k.as_str()));
    assert_eq!(here.remove("endings.txt").unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(there.remove("endings.txt").unwrap(), b"one\ntwo\n");
    assert_eq!(there, here, "{e:?}");
    for args in [&["log", "--format=%H %s", "main"][..], &["log", "--format=%H %s", "wip"], &["symbolic-ref", "HEAD"], &["remote", "get-url", "origin"]] {
        assert_eq!(git(&back, args), git(&app, args), "{args:?}: {e:?}");
    }
    assert_eq!(git(&back, &["status", "--porcelain", "--", "gone.txt"]), "D gone.txt");
    let refs = git(&back, &["for-each-ref", "--format=%(refname) %(objectname)"]);
    assert!(refs.contains(&format!("refs/heads/hestia-saved/stash-{}", &git(&app, &["rev-parse", "stash@{0}"])[..12])) && !refs.contains("merged-already"), "{refs}");
    assert!(!w.root.join("back/code/clean").exists());
    let side = w.root.join("back/code/app-side");
    assert_eq!(working(&side)["side.txt"], b"MARK-worktree change\n");
    assert_eq!(git(&side, &["symbolic-ref", "--short", "HEAD"]), "side");

    // restoring again finds it all there and changes nothing
    let before = working(&w.root.join("back"));
    let (ok, e) = w.restore("back", true, false);
    assert!(ok && said(&e, "already there with everything") && summary(&e)["restored"] == 0, "{e:?}");
    assert_eq!(working(&w.root.join("back")), before);

    // a folder that is already there is never written over: what differs goes beside it
    let other = w.root.join("other/code/app");
    fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    w.put("../other/code/app/src/main.rs", b"my own version\n");
    let (ok, e) = w.restore("other", true, false);
    assert!(ok, "{e:?}");
    assert_eq!(fs::read(other.join("src/main.rs")).unwrap(), b"my own version\n");
    assert_eq!(fs::read(w.root.join("other/code/app.saved-changes/src/main.rs")).unwrap(), fs::read(app.join("src/main.rs")).unwrap());
    assert!(w.root.join("other/code/app.unsent.bundle").is_file() && !other.join(".env").exists(), "{e:?}");
    let before = working(&w.root.join("other"));
    let (ok, e) = w.restore("other", true, false);
    assert!(ok, "{e:?}");
    assert_eq!(working(&w.root.join("other")), before);

    // once the work is pushed and committed there is nothing left to keep
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "-qm", "all of it"]);
    git(&app, &["stash", "drop", "-q"]);
    fs::remove_file(w.home.join("code/app-side/side.txt")).unwrap();
    git(&app, &["branch", "-q", "-D", "wip", "merged-already"]);
    sent(&w, &app, "app", "main");
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    // the ignored secrets file is still nowhere else: it stays, with the address to clone first
    let index = w.index();
    assert_eq!(index.files.keys().filter(|k| k.starts_with("code/")).collect::<Vec<_>>(), ["code/app/.env", "code/app/built/deep/prod.env"]);
    assert_eq!(index.again["code/app-side"], "git clone https://github.com/ada/app.git");
    assert!(index.history["code/app"].parts.is_empty() && index.history["code/app"].deleted.is_empty(), "{:?}", index.history["code/app"]);
    let (ok, e) = w.restore("later", true, false);
    assert!(ok, "{e:?}");
    assert_eq!(working(&w.root.join("later/code/app"))["src/main.rs"], fs::read(app.join("src/main.rs")).unwrap());
    assert_eq!(fs::read(w.root.join("later/code/app/.env")).unwrap(), fs::read(app.join(".env")).unwrap());
    fs::remove_file(app.join(".env")).unwrap();
    fs::remove_file(app.join("built/deep/prod.env")).unwrap();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    let index = w.index();
    assert!(index.history.is_empty() && index.files.keys().all(|k| !k.starts_with("code/")), "{:?} {:?}", index.history.keys(), index.files.keys());
    assert_eq!(index.again["code/app"], "git clone https://github.com/ada/app.git");
}

#[test]
fn what_can_be_downloaded_again_is_listed_and_what_only_the_person_has_is_kept() {
    let w = world("downloads");
    // a game, unpacked wherever it was
    let game = "Games/Somewhere/Deep/Blaster";
    w.put(&format!("{game}/Blaster.exe"), &binary("MARK-program", 4000));
    w.put(&format!("{game}/engine.dll"), &binary("MARK-program", 3000));
    w.put(&format!("{game}/data/world.pak"), &binary("MARK-gamedata", 30_000));
    w.put(&format!("{game}/SaveGames/slot1.dat"), &binary("KEPT-save-folder", 200));
    w.put(&format!("{game}/quick.sav"), &binary("KEPT-save-file", 200));
    w.put(&format!("{game}/screenshots/a.png"), &binary("KEPT-screenshot", 200));
    // mods, and a downloaded Windows installer
    w.put("Games/mods/better-sky.pak", &binary("MARK-mod", 8000));
    w.put("Downloads/ToolSetup.exe", &binary("MARK-installer", 2000));
    // the person's own: photos beside a stray program, their project with its build, a design
    w.put("Pictures/holiday/IMG_0001.jpg", &binary("KEPT-photo", 9000));
    w.put("Pictures/holiday/viewer.exe", &binary("KEPT-viewer", 100));
    w.put("Pictures/holiday/viewer.dll", &binary("KEPT-viewer-dll", 100));
    w.put("code-old/app/app.sln", b"KEPT-solution\n");
    w.put("code-old/app/bin/app.exe", &binary("KEPT-own-build", 4000));
    w.put("code-old/app/bin/app.dll", &binary("KEPT-own-build", 4000));
    w.put("Downloads/holiday-video.mp4", &binary("KEPT-video", 3000));
    w.put("Downloads/part.step", &binary("KEPT-cad", 3000));
    // a small program of the person's with no build file beyond its sources
    w.put("code-old/tool/tool.c", b"KEPT-own-source\n");
    w.put("code-old/tool/libtool.so", &binary("KEPT-own-library", 9000));
    w.put("code-old/tool/tool", b"\x7fELF KEPT-own-binary");
    fs::set_permissions(w.home.join("code-old/tool/tool"), fs::Permissions::from_mode(0o755)).unwrap();
    // a virtual environment made where their script lies
    w.put("code-old/script/pyvenv.cfg", b"home = /usr/bin\n");
    w.put("code-old/script/mine.py", b"KEPT-own-script\n");
    w.put("code-old/script/lib/python3/site.py", b"MARK-environment\n");
    // a downloaded archive, unpacked beside itself; one file added and one changed since
    w.put("Downloads/kit/one.txt", b"MARK-unpacked one\n");
    w.put("Downloads/kit/two.txt", b"MARK-unpacked two\n");
    let packed = Command::new("tar").args(["-czf", "kit.tar.gz", "kit"]).current_dir(w.home.join("Downloads")).status().unwrap();
    assert!(packed.success());
    let path = std::ffi::CString::new(w.home.join("Downloads/kit.tar.gz").to_str().unwrap()).unwrap();
    let url = b"https://example.invalid/kit.tar.gz";
    // SAFETY: the names end in a zero byte and the value's true length is given
    assert_eq!(unsafe { libc::setxattr(path.as_ptr(), c"user.xdg.origin.url".as_ptr(), url.as_ptr().cast(), url.len(), 0) }, 0, "no extended attributes here");
    w.put("Downloads/kit/two.txt", b"KEPT-changed since it was unpacked\n");
    w.put("Downloads/kit/my notes.txt", b"KEPT-added beside them\n");
    // Windows programs under Wine, and a save among them
    w.put("Games/prefix/drive_c/Program Files/Thing/thing.dll", &binary("MARK-wine", 3000));
    w.put("Games/prefix/drive_c/Program Files/Thing/slot.sav", &binary("KEPT-wine-save", 100));
    w.put("Games/prefix/drive_c/users/me/AppData/Local/Game/progress.json", b"KEPT-wine-appdata\n");
    // kept by the person's own rule
    w.put("Games/Old/Old.exe", &binary("KEPT-by-rule", 3000));
    w.put("Games/Old/old.dll", &binary("KEPT-by-rule", 3000));
    fs::write(w.home.join("Home/manifest/rules.toml"), "[[rule]]\nsensitive = true\npath = \"Documents/diary\"\n[[rule]]\nkeep = true\npath = \"Games/Old\"\n").unwrap();
    commit(&w.home.join("Home"), "rules");
    git(&w.home.join("Home"), &["push", "-q", "origin", "main"]);

    w.ready();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    let index = w.index();
    let (pushed, opened) = (w.pushed(), w.opened());
    let all = [pushed, opened].concat();
    for mark in ["KEPT-save-folder", "KEPT-save-file", "KEPT-screenshot", "KEPT-photo", "KEPT-viewer", "KEPT-solution", "KEPT-own-build", "KEPT-video", "KEPT-cad", "KEPT-by-rule", "KEPT-own-source", "KEPT-own-library", "KEPT-own-binary", "KEPT-own-script", "KEPT-changed", "KEPT-added", "KEPT-wine-save", "KEPT-wine-appdata"] {
        assert!(has(&all, mark), "{mark} was dropped: {:?}", index.again);
    }
    for mark in ["MARK-program", "MARK-gamedata", "MARK-mod", "MARK-installer", "MARK-environment", "MARK-unpacked", "MARK-wine"] {
        assert!(!has(&all, mark), "{mark} was sent: {:?}", index.files.keys());
    }
    assert!(index.again.contains_key(game) && index.again.contains_key("Games/mods") && index.again.contains_key("Downloads/ToolSetup.exe"), "{:?}", index.again);
    assert!(!index.again.keys().any(|k| k.starts_with("Games/Old") || k.starts_with("Pictures")), "{:?}", index.again);
    assert_eq!(index.again["Downloads/kit.tar.gz"], "Download it again from https://example.invalid/kit.tar.gz");
    assert!(index.again.contains_key("Downloads/kit"), "{:?}", index.again);
    let listed = git(&w.bare(), &["show", "main:manifest/files/testbox-again.md"]);
    assert!(listed.find(game).unwrap() < listed.find("Games/mods").unwrap() && listed.find("Games/mods").unwrap() < listed.find("ToolSetup").unwrap(), "{listed}");
}

#[test]
fn unchanged_files_are_not_sent_again_and_deleted_ones_are_kept() {
    let w = world("again");
    fill_home(&w);
    project(&w);
    w.ready();
    assert!(w.save().0);
    let (first, head) = (w.uploads(), git(&w.bare(), &["rev-parse", "main"]));

    let (ok, e) = w.save();
    assert!(ok && w.uploads() == first && summary(&e)["pieces"] == 0, "{e:?}");
    assert_eq!(git(&w.bare(), &["rev-parse", "main"]), head, "nothing changed, so nothing was committed");

    w.put("Documents/notes.txt", b"changed\n");
    w.put("Pictures/new.raw", &binary("NEWPLAINTEXT", 500));
    fs::remove_file(w.home.join("Pictures/small.raw")).unwrap();
    fs::remove_file(w.home.join("toplevel.txt")).unwrap();
    // a file that outgrew the repository goes encrypted, and its old plain copy goes with it
    w.put("Documents/empty.txt", "no longer small\n".repeat(70_000).as_bytes());
    // a file that now holds a secret goes encrypted, and its plain copy leaves the folder
    w.put("Documents/run.sh", format!("TOKEN={}\n", secret()).as_bytes());
    let (ok, e) = w.save();
    assert!(ok && w.uploads() > first, "{e:?}");
    let listed = git(&w.bare(), &["ls-tree", "-r", "--name-only", "main"]);
    assert!(listed.contains("files/toplevel.txt") && !listed.contains("files/Documents/run.sh") && !listed.contains("files/Documents/empty.txt"), "{listed}");
    assert_eq!(git(&w.bare(), &["show", "main:files/Documents/notes.txt"]), "changed");
    assert!(!has(&w.pushed(), &secret()) && has(&w.opened(), &secret()));
    let index = w.index();
    assert!(index.files["toplevel.txt"].gone.is_some() && index.files["Pictures/small.raw"].gone.is_some() && index.files["Documents/run.sh"].git.is_none());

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
    w.ready();
    assert!(w.save().0);
    w.put("Home/files/Documents/notes.txt", b"edited inside the repository\n");
    w.put("Documents/notes.txt", b"two\n");
    let (ok, e) = w.save();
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
    let repo = w.home.join("Home");
    let nothing = |words: &str| {
        let (head, sent) = (git(&repo, &["rev-parse", "main"]), git(&w.bare(), &["rev-parse", "main"]));
        for set_up in [true, false] {
            w.types(&[PASS, PASS]);
            let (ok, e) = if set_up { w.set_up() } else { w.save() };
            assert!(!ok && said(&e, words), "{words}: {e:?}");
            assert_eq!(w.uploads(), 0);
            assert_eq!(git(&w.bare(), &["rev-parse", "main"]), sent);
            assert_eq!(git(&repo, &["rev-parse", "main"]), head, "nothing was committed either");
        }
    };
    let refusals = |nothing: &dyn Fn(&str)| {
        w.hub.lock().unwrap().private = false;
        nothing("is public");
        w.hub.lock().unwrap().private = true;
        w.hub.lock().unwrap().owner = "someone-else".into();
        nothing("your own private repository");
        w.hub.lock().unwrap().owner = "ada".into();
        let url = git(&repo, &["remote", "get-url", "origin"]);
        git(&repo, &["config", "remote.origin.pushurl", "https://example.invalid/ada/home.git"]);
        nothing("not on GitHub");
        git(&repo, &["config", "--unset", "remote.origin.pushurl"]);
        git(&repo, &["remote", "set-url", "origin", &format!("file://{}", w.root.join("git/eve/home.git").display())]);
        nothing("not a repository of the GitHub account");
        git(&repo, &["remote", "set-url", "origin", &url]);
    };
    refusals(&nothing);
    // and the same once it is set up
    w.ready();
    refusals(&nothing);
}

#[test]
fn a_repository_made_public_midway_gets_no_more_and_a_failed_upload_is_tried_again() {
    let w = world("broken");
    fill_home(&w);
    w.ready();
    w.hub.lock().unwrap().broken_uploads = true;
    let (ok, e) = w.save();
    assert!(!ok && w.uploads() == 0, "{e:?}");
    // the list never names what did not arrive
    let index = w.index();
    assert!(index.pieces.is_empty() && index.files.values().all(|f| f.parts.is_empty()));
    assert!(!w.root.join("share/hestia/files-save-work").exists());
    w.hub.lock().unwrap().broken_uploads = false;
    let (ok, e) = w.save();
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
    let (ok, e) = w.save();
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
    w.ready();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    let index = w.index();
    assert!(index.files["Documents/token_reader.py"].git.is_some(), "code named for what it handles is saved as it is");
    fs::set_permissions(w.home.join("Documents/shut"), fs::Permissions::from_mode(0o000)).unwrap();
    let config = fs::read(proj.join(".git/config")).unwrap();
    fs::write(proj.join(".git/config"), "[broken").unwrap();
    // code in a file with a space in its name is read as code by the push gate too
    w.put("Documents/my file.py", b"password = defaults_for_login_second\n");
    let (ok, e) = w.save();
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
    w.ready();
    assert!(w.save().0);
    let repo = w.home.join("Home");
    let at = repo.join("manifest/files/testbox.jsonl");
    let mut text = fs::read_to_string(&at).unwrap();
    let line = text.lines().find(|l| l.contains("\"path\":\"Documents/notes.txt\"")).unwrap().to_string();
    for evil in ["../escaped.txt", ".bashrc", "/abs.txt", "Documents/.git/hooks/pre-commit", "linked/escaped.txt"] {
        text.push_str(&format!("{}\n", line.replace("Documents/notes.txt", evil)));
    }
    // the same, called a chat
    for evil in ["../escaped-chat.txt", "/abs-chat.txt", ".ssh/authorized_keys"] {
        text.push_str(&format!("{}\n", line.replace("Documents/notes.txt", evil).replace("\"exec\":false", "\"exec\":false,\"chat\":true")));
    }
    // and a repository to clone from somewhere that runs commands
    text.push_str("{\"type\":\"history\",\"path\":\"made\",\"key\":\"\",\"size\":0,\"sha256\":\"\",\"parts\":[],\"head\":null,\"origin\":null,\"whole\":true,\"clone\":\"ext::sh -c touch% /tmp/hestia-never\"}\n");
    fs::write(&at, text).unwrap();
    commit(&repo, "tampered");
    fs::create_dir_all(w.root.join("back")).unwrap();
    fs::create_dir_all(w.root.join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(w.root.join("elsewhere"), w.root.join("back/linked")).unwrap();
    let (ok, e) = w.restore("back", true, false);
    assert!(!ok && said(&e, "not one that is cloned from"), "{e:?}");
    assert!(w.root.join("back/Documents/notes.txt").is_file());
    for none in ["escaped.txt", "escaped-chat.txt", "back/.bashrc", "back/abs.txt", "back/abs-chat.txt", "back/.ssh", "back/Restored AI chats/ssh", "back/Documents/.git", "elsewhere/escaped.txt", "back/made/.git"] {
        assert!(!w.root.join(none).exists(), "{none}");
    }
}

/// The history lines of a dry run's list, by repository.
fn histories(w: &World) -> BTreeMap<String, Vec<String>> {
    let list = w.root.join("list.txt");
    let _ = fs::remove_file(&list);
    dry_run(&mut Vec::new(), &w.home, Some("ada"), Some(&list)).unwrap();
    fs::read_to_string(list).unwrap().lines().filter(|l| l.starts_with("history")).map(|l| {
        let mut f = l.split('\t').skip(2);
        let path = f.next().unwrap().to_string();
        (path, f.next().unwrap_or("").split_whitespace().map(str::to_string).collect())
    }).collect()
}

#[test]
fn what_came_from_the_remote_or_was_merged_there_is_not_unsent_work() {
    let w = world("fetched");
    let lines = |marks: &[(usize, &str)]| -> Vec<u8> {
        let mut all: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
        marks.iter().for_each(|(i, m)| all[*i] = m.to_string());
        (all.join("\n") + "\n").into_bytes()
    };
    let app = cloned(&w, "app", &[("one.txt", &lines(&[])), ("two.txt", &lines(&[]))]);
    let bare = format!("file://{}", w.root.join("git/ada/app.git").display());

    // their tags, on commits no branch of the remote holds
    let upstream = w.root.join("upstream");
    git(&w.root, &["clone", "-q", &bare, upstream.to_str().unwrap()]);
    let them = ["-c", "user.name=them", "-c", "user.email=them@example.invalid"];
    let theirs = |args: &[&str]| git(&upstream, &[&them[..], args].concat());
    theirs(&["checkout", "-q", "-b", "release"]);
    fs::write(upstream.join("release.txt"), "their release\n").unwrap();
    theirs(&["add", "-A"]);
    theirs(&["commit", "-qm", "release"]);
    theirs(&["tag", "v0.9"]);
    theirs(&["tag", "-a", "-m", "one", "v1.0"]);
    theirs(&["push", "-q", "origin", "v0.9", "v1.0"]);
    git(&app, &["fetch", "-q", &bare, "refs/tags/*:refs/tags/*"]);

    // squash-merged, and the same lines rewritten on the remote afterwards
    git(&app, &["checkout", "-q", "-b", "done"]);
    w.put("code/app/one.txt", &lines(&[(5, "feature")]));
    commit(&app, "step");
    w.put("code/app/one.txt", &lines(&[(5, "feature"), (6, "finished")]));
    commit(&app, "step two");
    git(&app, &["checkout", "-q", "main"]);
    git(&app, &["merge", "-q", "--squash", "done"]);
    git(&app, &["commit", "-qm", "done, squashed"]);
    w.put("code/app/one.txt", &lines(&[(5, "rewritten"), (6, "again")]));
    commit(&app, "later");
    sent(&w, &app, "app", "main");
    // squash-merged onto a file that had already moved on elsewhere, then rewritten
    git(&app, &["checkout", "-q", "-b", "done-too", "main"]);
    w.put("code/app/two.txt", &lines(&[(30, "another feature")]));
    commit(&app, "feature two");
    git(&app, &["checkout", "-q", "main"]);
    w.put("code/app/two.txt", &lines(&[(2, "moved on")]));
    commit(&app, "unrelated");
    git(&app, &["merge", "-q", "--squash", "done-too"]);
    git(&app, &["commit", "-qm", "two, squashed"]);
    w.put("code/app/two.txt", &lines(&[(2, "moved on"), (30, "rewritten since")]));
    commit(&app, "later still");
    sent(&w, &app, "app", "main");
    assert_eq!(histories(&w), BTreeMap::new(), "nothing here is unsent");

    // the person's own note on a commit of theirs
    git(&app, &["tag", "-a", "-m", "why", "noted", "v0.9"]);
    assert_eq!(histories(&w), BTreeMap::from([("code/app".to_string(), vec!["noted".to_string()])]));
    git(&app, &["tag", "-d", "noted"]);

    // a branch that has one thing more than what was merged, and a tag on work of one's own
    git(&app, &["checkout", "-q", "-b", "more", "done"]);
    w.put("code/app/extra.txt", b"only here\n");
    commit(&app, "not merged");
    git(&app, &["tag", "mine"]);
    // their commit with one of the person's under it is the person's work too
    git(&app, &["checkout", "-q", "-b", "both", "main"]);
    w.put("code/app/mine.txt", b"mine\n");
    commit(&app, "mine");
    git(&app, &["checkout", "-q", "main"]);
    theirs(&["fetch", "-q", app.to_str().unwrap(), "both"]);
    theirs(&["checkout", "-q", "-B", "both", "FETCH_HEAD"]);
    fs::write(upstream.join("theirs.txt"), "theirs\n").unwrap();
    theirs(&["add", "-A"]);
    theirs(&["commit", "-qm", "on top"]);
    git(&app, &["fetch", "-q", upstream.to_str().unwrap(), "+both:both"]);
    assert_eq!(histories(&w), BTreeMap::from([("code/app".to_string(), vec!["both".to_string(), "more".to_string(), "mine".to_string()])]));
}

#[test]
fn game_saves_are_saved_encrypted_and_mods_and_windows_files_are_left() {
    let w = world("games");
    let prefix = "SteamLibrary/steamapps/compatdata/7/pfx";
    let hidden = ".local/share/Steam/steamapps/compatdata/9/pfx";
    let saves: Vec<(String, Vec<u8>)> = vec![
        (format!("{prefix}/drive_c/users/steamuser/AppData/Roaming/Game/slot.sl2"), binary("MARK-save-visible", 5000)),
        (format!("{prefix}/drive_c/users/steamuser/Documents/Game/settings.ini"), b"MARK-save-settings=1\n".to_vec()),
        (format!("{hidden}/drive_c/users/steamuser/AppData/LocalLow/Maker/Game/progress.json"), b"{\"MARK-save-hidden\":3}\n".to_vec()),
        (".local/share/Steam/userdata/1/9/remote/a.bin".to_string(), binary("MARK-save-cloud", 300)),
        (".config/unity3d/Maker/Game/prefs".to_string(), b"MARK-save-native\n".to_vec()),
        ("Downloads/BigMod/saves/quick.sav".to_string(), b"MARK-save-in-mod\n".to_vec()),
    ];
    for (rel, data) in &saves {
        w.put(rel, data);
    }
    for p in [prefix, hidden] {
        w.put(&format!("{p}/system.reg"), b"MARK-gone-registry\n");
        w.put(&format!("{p}/drive_c/windows/system32/a.dll"), &binary("MARK-gone-windows", 9000));
        w.put(&format!("{p}/drive_c/users/steamuser/AppData/Local/Game/d3d.log"), b"MARK-gone-log\n");
        w.put(&format!("{p}/drive_c/users/steamuser/AppData/Local/EpicGamesLauncher/Saved/Config/x.ini"), b"MARK-gone-launcher\n");
    }
    w.put("SteamLibrary/steamapps/compatdata/7/version", b"MARK-gone-version\n");
    w.put(".local/share/Steam/config/loginusers.vdf", b"MARK-gone-users\n");
    w.put(".local/share/Steam/userdata/1/config/localconfig.vdf", b"MARK-gone-localconfig\n");
    w.put(".config/unity3d/Maker/Game/session.json", b"{\"refresh_token\": \"MARK-gone-token-in-file\"}\n");
    // an unpacked mod
    for (rel, n) in [("msg/menu.dcx", 40_000), ("sound/a.fsb", 30_000), ("sound/b.fsb", 20_000)] {
        w.put(&format!("Downloads/BigMod/{rel}"), &binary("MARK-gone-mod", n));
    }
    w.put("Downloads/BigMod/loader.dll", &binary("MARK-gone-mod-dll", 900));
    w.put("Downloads/BigMod/readme.txt", b"MARK-gone-readme\n");
    // an installed game's own design files, soundtracks, and a tool's release kept in a download folder
    let installed = SystemTime::now() - std::time::Duration::from_secs(90 * 24 * 60 * 60);
    for i in 0..60 {
        let rel = format!("SteamLibrary/steamapps/common/Racer/tracks/t{i}/fast_lane.ai");
        w.put(&rel, b"MARK-gone-track\n");
        fs::File::options().write(true).open(w.home.join(rel)).unwrap().set_modified(installed).unwrap();
    }
    w.put("SteamLibrary/steamapps/music/Title/01.mp3", &binary("MARK-gone-soundtrack", 700));
    w.put("dl/ffdec_26.3.0.zip", &binary("MARK-gone-tool", 800));
    // the person's own game-looking work is kept
    for rel in ["a.dds", "b.dds", "c.dds", "art.psd"] {
        w.put(&format!("Downloads/skin/{rel}"), &binary("MARK-skin", 500));
    }

    let list = w.root.join("list.txt");
    let mut out = Vec::new();
    dry_run(&mut out, &w.home, Some("ada"), Some(&list)).unwrap();
    let e = w.checked(out);
    let games = e.iter().find(|x| x["event"] == "would_save" && x["path"] == GAMES).unwrap();
    assert!(games["encrypted"] == 3 && games["repository"] == 0 && games["message"].as_str().unwrap().contains("3 files (3"), "{games}");
    assert!(said(&e, "Every file is listed in"), "{e:?}");
    let listed = fs::read_to_string(&list).unwrap();
    for (rel, data) in &saves {
        assert!(listed.lines().any(|l| l == format!("encrypted\t{}\t{rel}", data.len())), "{rel}\n{listed}");
    }
    assert!(listed.contains("never sent\t0\t.config/unity3d/Maker/Game/session.json\tit holds a sign-in"), "{listed}");
    assert!(listed.lines().any(|l| l.starts_with("not saved\t") && l.contains("\tDownloads/BigMod\t")), "{listed}");
    assert!(!listed.contains("MARK-"), "{listed}");
    // the list never writes over a file
    let err = dry_run(&mut Vec::new(), &w.home, Some("ada"), Some(&list)).unwrap_err();
    assert!(format!("{err:#}").contains("not written over"), "{err:#}");

    fill_home(&w);
    w.ready();
    let (ok, e) = w.save();
    assert!(ok, "{e:?}");
    let (pushed, opened) = (w.pushed(), w.opened());
    let index = w.index();
    for (rel, data) in &saves {
        assert!(index.files[rel].git.is_none(), "{rel} lies readable");
        let mark = String::from_utf8_lossy(data).split(['"', '=', '\n']).find(|p| p.starts_with("MARK-save")).map(str::to_string);
        if let Some(mark) = mark {
            assert!(!has(&pushed, &mark), "{mark} lies readable");
        }
    }
    for gone in ["MARK-gone-registry", "MARK-gone-windows", "MARK-gone-log", "MARK-gone-launcher", "MARK-gone-version", "MARK-gone-users", "MARK-gone-localconfig", "MARK-gone-token-in-file", "MARK-gone-mod", "MARK-gone-readme", "MARK-gone-track", "MARK-gone-soundtrack", "MARK-gone-tool"] {
        assert!(!has(&pushed, gone) && !has(&opened, gone), "{gone} was sent");
    }

    let (ok, e) = w.restore("back", true, false);
    assert!(ok, "{e:?}");
    let back = w.root.join("back");
    for (rel, data) in &saves {
        // what came out of a hidden folder goes in plain sight, never back into one
        let at = match rel.strip_prefix('.') {
            Some(rest) => back.join("Restored game saves").join(rest),
            None => back.join(rel),
        };
        assert_eq!(&fs::read(&at).unwrap(), data, "{rel}");
    }
    assert!(!back.join(".local").exists() && !back.join(".config/unity3d").exists());
}
