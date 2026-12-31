//! `files push` against a temporary home, a pretend GitHub on this computer and local bare repositories as remotes.

use super::*;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Default)]
struct Hub {
    /// full name to (private, owner)
    repos: HashMap<String, (bool, String)>,
    requests: Vec<String>,
    /// what a new repository comes out as (normally private and the signed-in person's)
    created_public: bool,
    created_owner: Option<String>,
    /// a pre-receive hook for new repositories
    hook: Option<&'static str>,
    signed_out: bool,
}

struct World {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    hub: Arc<Mutex<Hub>>,
    ep: Endpoints,
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn world(tag: &str) -> World {
    let root = std::env::temp_dir().join(format!("hestia-push-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("git")).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
    let hub = Arc::new(Mutex::new(Hub::default()));
    let (shared, git_root) = (hub.clone(), root.join("git"));
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { break };
            let (mut data, mut chunk) = (Vec::new(), [0u8; 4096]);
            loop {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&data);
                if let Some(h) = text.find("\r\n\r\n") {
                    let want = text[..h].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok())).unwrap_or(0);
                    if data.len() >= h + 4 + want {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&data).into_owned();
            let mut words = req.split_whitespace();
            let (method, path) = (words.next().unwrap_or("").to_string(), words.next().unwrap_or("").to_string());
            let mut hub = shared.lock().unwrap();
            hub.requests.push(req.clone());
            let (code, body) = match (method.as_str(), path.as_str()) {
                ("GET", "/user") if hub.signed_out => (401, "{}".to_string()),
                ("GET", "/user") => (200, json!({"login": "ada"}).to_string()),
                ("POST", "/user/repos") => {
                    let v: Value = serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or("")).unwrap();
                    let name = v["name"].as_str().unwrap().to_string();
                    let bare = git_root.join(format!("ada/{name}.git"));
                    fs::create_dir_all(&bare).unwrap();
                    git(&bare, &["init", "-q", "--bare"]);
                    if let Some(h) = hub.hook {
                        let p = bare.join("hooks/pre-receive");
                        fs::create_dir_all(p.parent().unwrap()).unwrap();
                        fs::write(&p, h).unwrap();
                        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
                    }
                    let owner = hub.created_owner.clone().unwrap_or_else(|| "ada".into());
                    let private = !hub.created_public;
                    hub.repos.insert(format!("ada/{name}"), (private, owner));
                    (201, "{}".to_string())
                }
                ("GET", p) => match p.strip_prefix("/repos/").and_then(|f| hub.repos.get(f)) {
                    Some((private, owner)) => (200, json!({"private": private, "owner": {"login": owner}}).to_string()),
                    None => (404, "{}".to_string()),
                },
                _ => (404, "{}".to_string()),
            };
            drop(hub);
            let _ = write!(s, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    World { home: root.join("home"), data: root.join("share/hestia"), root, hub, ep: Endpoints { web: base.clone(), api: base } }
}

fn token() -> String {
    format!("{}_{}", "gho", "FAKE0123".repeat(5))
}

/// Something the scanner takes for a GitHub token, put together here so this file holds none.
fn secret() -> String {
    format!("{}_{}", "ghp", "a1B2c3D4e5".repeat(4))
}

impl World {
    /// (every one was saved, the events)
    fn push(&self) -> (bool, Vec<Value>) {
        let (token, base) = (token(), format!("file://{}", self.root.join("git").display()));
        let ctx = Ctx { token: &token, ep: &self.ep, git_base: &base, exe: Path::new("/usr/bin/true"), data: &self.data };
        let mut out = Vec::new();
        let ok = push(&mut out, &ctx, &self.home);
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains(&token) && !text.contains(&secret()), "{text}");
        (ok, text.lines().map(|l| serde_json::from_str(l).unwrap()).collect())
    }
    fn bare(&self, event: &Value) -> PathBuf {
        self.root.join(format!("git/{}.git", event["repo"].as_str().unwrap()))
    }
    fn bares(&self) -> Vec<PathBuf> {
        fs::read_dir(self.root.join("git/ada")).map(|r| r.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }
    fn put(&self, rel: &str, text: &str) {
        let p = self.home.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn repo(&self, rel: &str) -> PathBuf {
        let d = self.home.join(rel);
        fs::create_dir_all(&d).unwrap();
        git(&d, &["init", "-q", "-b", "main"]);
        d
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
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

/// Every file, folder and link under `dir` with its bytes, time and mode: any write at all shows.
fn fingerprint(dir: &Path) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime, u32)> {
    fn walk(p: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, SystemTime, u32)>) {
        let m = fs::symlink_metadata(p).unwrap();
        let bytes = if m.is_symlink() {
            fs::read_link(p).unwrap().as_os_str().as_bytes().to_vec()
        } else if m.is_file() {
            fs::read(p).unwrap()
        } else {
            Vec::new()
        };
        out.insert(p.to_path_buf(), (bytes, m.modified().unwrap(), m.mode()));
        if m.is_dir() {
            fs::read_dir(p).unwrap().for_each(|e| walk(&e.unwrap().path(), out));
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, &mut out);
    out
}

/// Every byte of every object and every ref name the remote holds, reachable or not.
fn everything_in(bare: &Path) -> String {
    let o = Command::new("git").arg("-C").arg(bare).args(["cat-file", "--batch", "--batch-all-objects"]).output().unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned() + &git(bare, &["for-each-ref"])
}

fn event<'a>(events: &'a [Value], path: &str) -> &'a Value {
    events.iter().find(|e| e["path"] == path).unwrap_or_else(|| panic!("no event for {path}: {events:?}"))
}

fn branch(e: &Value) -> String {
    e["restore"].as_str().unwrap().split(' ').nth(3).unwrap().to_string()
}

/// Clone the way the restore note says.
fn restore(w: &World, e: &Value, tag: &str) -> PathBuf {
    let to = w.root.join(tag);
    let url = format!("file://{}", w.bare(e).display());
    git(&w.root, &["clone", "-q", "-b", &branch(e), &url, to.to_str().unwrap()]);
    to
}

#[test]
fn saves_unsaved_work_and_leaves_the_folder_exactly_as_it_was() {
    let w = world("whole");
    // their own remote, which nothing may ever be pushed to
    let theirs = w.root.join("public.git");
    fs::create_dir_all(&theirs).unwrap();
    git(&theirs, &["init", "-q", "--bare"]);

    let app = w.repo("code/app");
    w.put("code/app/.gitignore", "target/\n");
    w.put("code/app/a.txt", "one\n");
    w.put("code/app/gone.txt", "deleted later\n");
    commit(&app, "first");
    git(&app, &["remote", "add", "origin", theirs.to_str().unwrap()]);
    git(&app, &["tag", "-a", "v1", "-m", "first release"]);
    git(&app, &["branch", "idea"]);
    for n in ["stash one", "stash two"] {
        w.put("code/app/a.txt", &format!("{n}\n"));
        git(&app, &["stash", "push", "-q", "-m", n]);
    }
    w.put("code/app/a.txt", "staged\n");
    git(&app, &["add", "a.txt"]);
    w.put("code/app/a.txt", "on disk\r\n");
    w.put("code/app/new file.txt", "untracked\n");
    fs::remove_file(app.join("gone.txt")).unwrap();
    std::os::unix::fs::symlink("a.txt", app.join("link")).unwrap();
    w.put("code/app/target/out.bin", "built");
    w.put("code/app/node_modules/dep/index.js", "fetched");
    // a repository inside it is a folder of its own
    w.repo("code/app/nested");
    w.put("code/app/nested/n.txt", "nested\n");
    commit(&app.join("nested"), "nested");

    w.put("code/loose/main.py", "print(1)\n");
    w.put("code/loose/.gitignore", "scratch/\n");
    w.put("code/loose/scratch/tmp.txt", "ignored");
    w.put("code/loose/__pycache__/main.pyc", "cache");

    // hooks and fsmonitor of theirs that would leave a mark
    let mark = w.root.join("ran");
    let script = format!("#!/bin/sh\ntouch {}\n", mark.display());
    for hook in ["pre-push", "post-index-change", "reference-transaction", "fsmonitor-watch"] {
        let p = app.join(".git/hooks").join(hook);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, &script).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(&app, &["config", "core.fsmonitor", app.join(".git/hooks/fsmonitor-watch").to_str().unwrap()]);
    let _ = fs::remove_file(&mark);

    let before = fingerprint(&w.home);
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    assert_eq!(fingerprint(&w.home), before, "nothing in the person's folder changed");
    assert!(!mark.exists(), "none of their hooks ran");
    assert_eq!(git(&theirs, &["for-each-ref"]), "", "their own remote got nothing");
    assert!(!w.data.join("files-work").exists(), "the throwaway repository is gone");

    let e = event(&events, "code/app");
    assert_eq!((e["history"].as_bool(), e["left_out_count"].as_u64()), (Some(true), Some(0)), "{e}");
    let bare = w.bare(e);
    let refs = git(&bare, &["for-each-ref", "--format=%(refname)"]);
    for want in ["refs/heads/main", "refs/heads/idea", "refs/tags/v1"] {
        assert!(refs.lines().any(|r| r == want), "{want} in {refs}");
    }
    assert_eq!(refs.matches("hestia-saved/stash-").count(), 2, "{refs}");
    let back = restore(&w, e, "back-app");
    assert_eq!(fs::read(back.join("a.txt")).unwrap(), b"on disk\r\n");
    assert_eq!(fs::read_to_string(back.join("new file.txt")).unwrap(), "untracked\n");
    assert_eq!(fs::read_link(back.join("link")).unwrap(), Path::new("a.txt"));
    for gone in ["gone.txt", "target", "node_modules", "nested"] {
        assert!(!back.join(gone).exists(), "{gone}");
    }

    let loose = event(&events, "code/loose");
    let back = restore(&w, loose, "back-loose");
    assert_eq!(fs::read_to_string(back.join("main.py")).unwrap(), "print(1)\n");
    assert!(!back.join("scratch").exists() && !back.join("__pycache__").exists());

    // again with nothing new: the same names, nothing added
    let all = git(&bare, &["for-each-ref"]);
    let (ok, again) = w.push();
    assert!(ok, "{again:?}");
    assert_eq!(event(&again, "code/app")["repo"], e["repo"]);
    assert_eq!(git(&bare, &["for-each-ref"]), all);
    assert_eq!(fingerprint(&w.home), before);
    assert_eq!(w.hub.lock().unwrap().repos.len(), w.bares().len());

    // a rewritten branch is sent beside the copy already there, never over it
    let old = git(&bare, &["rev-parse", "main"]);
    git(&app, &["commit", "-q", "--amend", "-m", "rewritten"]);
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    assert_eq!(git(&bare, &["rev-parse", "main"]), old);
    let refs = git(&bare, &["for-each-ref", "--format=%(objectname) %(refname)"]);
    assert!(refs.contains(&format!("{} refs/heads/hestia-saved/later/main-", git(&app, &["rev-parse", "main"]))), "{refs}");
}

#[test]
fn secrets_private_places_and_transcripts_never_reach_the_remote() {
    let w = world("secrets");
    let session = format!("{{\"parentUuid\":null,\"sessionId\":\"s\",\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{}\"}}}}\n", "PRIVATE-CHAT");
    let app = w.repo("code/app");
    w.put("code/app/good.txt", "keep me\n");
    w.put("code/app/old.cfg", &format!("GITHUB_TOKEN={}\n", secret()));
    w.put("code/app/claude-ai/2026/chat.txt", "PRIVATE-CHAT\n");
    w.put("code/app/deep/er/renamed-session.log", &session);
    w.put("code/app/linked/f.txt", "public\n");
    commit(&app, "with a secret");
    fs::remove_file(app.join("old.cfg")).unwrap();
    fs::remove_dir_all(app.join("claude-ai")).unwrap();
    fs::remove_dir_all(app.join("deep")).unwrap();
    commit(&app, &format!("removed {}", secret()));
    git(&app, &["checkout", "-qb", "side"]);
    w.put("code/app/side.txt", "side work\n");
    w.put("code/app/side.env", "PRIVATE-ENV=1\n");
    commit(&app, "side");
    git(&app, &["checkout", "-q", "main"]);
    w.put("code/app/good.txt", "stashed work\n");
    w.put("code/app/stash-new.txt", "stashed new file\n");
    git(&app, &["stash", "push", "-q", "-u"]);
    w.put("code/app/.env", "PRIVATE-ENV=1\n");
    w.put("code/app/sub/.aws/credentials", "PRIVATE-ENV=1\n");
    w.put("code/app/.claude/projects/p/a.jsonl", &session);
    w.put("code/app/notes.jsonl", &session);
    w.put("code/app/fresh.txt", &format!("GITHUB_TOKEN={}\n", secret()));
    w.put("code/app/.dockerignore", "target\n"); // not a private place, however it starts
    w.put("code/app/.aider.chat.history.md", "PRIVATE-CHAT\n");
    w.put(&format!("code/app/{}.txt", secret()), "the name is the secret\n");
    // a folder that became a link to somewhere else: what is there is not this project's
    fs::create_dir_all(w.root.join("outside")).unwrap();
    fs::write(w.root.join("outside/f.txt"), "PRIVATE-ENV outside\n").unwrap();
    fs::remove_dir_all(app.join("linked")).unwrap();
    std::os::unix::fs::symlink(w.root.join("outside"), app.join("linked")).unwrap();

    w.put("code/loose/main.py", "print(1)\n");
    w.put("code/loose/claude-ai/x.txt", "PRIVATE-CHAT\n");
    w.put("code/loose/0f8fad5b-d9cb-469f-a165-70867728950e.jsonl", "PRIVATE-CHAT\n");
    w.put("code/loose/key.txt", &format!("{}\n", secret()));

    let before = fingerprint(&w.home);
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    assert_eq!(fingerprint(&w.home), before);
    for bare in w.bares() {
        let all = everything_in(&bare);
        for never in [secret().as_str(), "PRIVATE-CHAT", "PRIVATE-ENV", "claude-ai", "renamed-session", "old.cfg"] {
            assert!(!all.contains(never), "{never} reached {}", bare.display());
        }
        assert_eq!(git(&bare, &["rev-list", "--all", "--min-parents=1"]), "", "no history at all");
    }
    let e = event(&events, "code/app");
    assert_eq!(e["history"].as_bool(), Some(false), "{e}");
    assert!(e["message"].as_str().unwrap().contains("without its history"), "{e}");
    let left: Vec<&str> = e["left_out"].as_array().unwrap().iter().map(|l| l["path"].as_str().unwrap()).collect();
    for named in ["old.cfg", "claude-ai/2026/chat.txt", "deep/er/renamed-session.log", "side.env", ".env", "sub/.aws/credentials", ".claude/projects/p/a.jsonl", "notes.jsonl", "fresh.txt"] {
        assert!(left.contains(&named), "{named} in {left:?}");
    }
    let back = restore(&w, e, "back");
    assert_eq!(fs::read_to_string(back.join("good.txt")).unwrap(), "keep me\n");
    assert!(back.join(".dockerignore").exists());
    // other branches and stashes are kept too, as files without history
    let refs = git(&w.bare(e), &["for-each-ref", "--format=%(refname)"]);
    let found = |prefix: &str, file: &str| {
        let r = refs.lines().find(|r| r.starts_with(prefix)).unwrap_or_else(|| panic!("{prefix} in {refs}"));
        git(&w.bare(e), &["show", &format!("{r}:{file}")])
    };
    assert_eq!(found("refs/heads/hestia-saved/branch/side-", "side.txt"), "side work");
    assert_eq!(found("refs/heads/hestia-saved/stash-", "good.txt"), "stashed work");
    assert_eq!(found("refs/heads/hestia-saved/stash-new-files-", "stash-new.txt"), "stashed new file");
    let back = restore(&w, event(&events, "code/loose"), "back-loose");
    assert!(back.join("main.py").exists() && !back.join("key.txt").exists());
}

#[test]
fn a_secret_only_in_a_new_file_keeps_the_history() {
    let w = world("newsecret");
    let app = w.repo("code/app");
    w.put("code/app/a.txt", "one\n");
    commit(&app, "first");
    w.put("code/app/fresh.txt", &format!("GITHUB_TOKEN={}\n", secret()));
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    let e = event(&events, "code/app");
    assert_eq!((e["history"].as_bool(), e["left_out"][0]["path"].as_str()), (Some(true), Some("fresh.txt")), "{e}");
    assert!(!everything_in(&w.bare(e)).contains(&secret()));
    assert_eq!(git(&w.bare(e), &["rev-parse", "main"]), git(&app, &["rev-parse", "main"]));
}

#[test]
fn files_over_95_mb_are_named_and_never_sent() {
    let w = world("big");
    let app = w.repo("code/app");
    w.put("code/app/a.txt", "one\n");
    fs::File::create(app.join("was-big.dat")).unwrap().set_len(MAX_FILE + 1).unwrap();
    commit(&app, "big");
    git(&app, &["rm", "-q", "was-big.dat"]);
    git(&app, &["commit", "-qm", "not any more"]);
    fs::File::create(app.join("big.dat")).unwrap().set_len(MAX_FILE + 1).unwrap();
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    let e = event(&events, "code/app");
    assert_eq!(e["history"].as_bool(), Some(false), "{e}");
    let left = e["left_out"].to_string();
    assert!(left.contains("big.dat") && left.contains("was-big.dat") && left.contains("over 95 MB"), "{left}");
    let sizes = Command::new("git").arg("-C").arg(w.bare(e)).args(["cat-file", "--batch-check", "--batch-all-objects"]).output().unwrap();
    assert!(String::from_utf8_lossy(&sizes.stdout).lines().all(|l| l.rsplit(' ').next().unwrap().parse::<u64>().unwrap() < 10_000));
}

#[test]
fn a_dry_run_creates_and_sends_nothing() {
    let w = world("dry");
    w.put("code/loose/main.py", "print(1)\n");
    let before = fingerprint(&w.root);
    let mut out = Vec::new();
    dry_run(&mut out, &w.home, &w.data, Some("ada")).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains(r#""event":"would_push""#) && text.contains("code/loose") && text.contains("Nothing was sent"), "{text}");
    assert_eq!(fingerprint(&w.root), before);
    assert!(w.hub.lock().unwrap().requests.is_empty());
}

#[test]
fn a_public_or_foreign_repository_is_refused_and_one_failure_does_not_stop_the_rest() {
    let w = world("refuse");
    w.put("code/aaa/main.py", "print(1)\n");
    w.put("code/bbb/main.py", "print(2)\n");
    let nothing_sent = |w: &World| w.bares().iter().all(|b| git(b, &["for-each-ref"]).is_empty());

    w.hub.lock().unwrap().created_public = true;
    let (ok, events) = w.push();
    assert!(!ok && event(&events, "code/aaa")["message"].as_str().unwrap().contains("public"), "{events:?}");
    assert!(nothing_sent(&w));
    assert_eq!(events.last().unwrap()["failed"].as_u64(), Some(2));

    // made private since: the remembered names are used, and saved
    w.hub.lock().unwrap().repos.values_mut().for_each(|r| *r = (true, "mallory".into()));
    let (ok, events) = w.push();
    assert!(!ok && event(&events, "code/bbb")["message"].as_str().unwrap().contains("your own"), "{events:?}");
    assert!(nothing_sent(&w));

    // a remembered name under another account is never even asked about
    let mut record = load(&w.data).unwrap();
    record.get_mut("code/aaa").unwrap().repo = "mallory/saved-aaa".into();
    store(&w.data, &record).unwrap();
    w.hub.lock().unwrap().repos.values_mut().for_each(|r| *r = (true, "ada".into()));
    w.hub.lock().unwrap().requests.clear();
    let (ok, events) = w.push();
    assert!(!ok && event(&events, "code/aaa")["event"] == "failed", "{events:?}");
    assert_eq!(event(&events, "code/bbb")["event"], "pushed", "the other folder is still saved");
    assert!(!w.hub.lock().unwrap().requests.iter().any(|r| r.contains("mallory")));
    assert_eq!(w.bares().iter().filter(|b| !git(b, &["for-each-ref"]).is_empty()).count(), 1);

    w.hub.lock().unwrap().signed_out = true;
    let (ok, events) = w.push();
    assert!(!ok && events.len() == 1 && events[0]["message"].as_str().unwrap().contains("not signed in"), "{events:?}");
}

#[test]
fn a_push_github_refuses_is_a_failure_and_workflow_files_are_left_out() {
    let w = world("hooks");
    let app = w.repo("code/app");
    w.put("code/app/a.txt", "one\n");
    w.put("code/app/.github/workflows/ci.yml", "on: push\n");
    commit(&app, "first");

    w.hub.lock().unwrap().hook = Some("#!/bin/sh\necho no >&2\nexit 1\n");
    let (ok, events) = w.push();
    assert!(!ok && event(&events, "code/app")["event"] == "failed", "{events:?}");
    assert_eq!(events.last().unwrap()["pushed"].as_u64(), Some(0));

    // GitHub's own refusal of workflow files for a sign-in without that permission
    for bare in w.bares() {
        fs::write(
            bare.join("hooks/pre-receive"),
            "#!/bin/sh\nwhile read old new ref; do if git ls-tree -r --name-only $new | grep -q '^.github/workflows/'; then echo 'refusing to allow an OAuth App to create or update workflow' >&2; exit 1; fi; done\n",
        )
        .unwrap();
    }
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    let e = event(&events, "code/app");
    assert_eq!((e["history"].as_bool(), e["left_out"][0]["path"].as_str()), (Some(false), Some(".github/workflows/ci.yml")), "{e}");
}

#[test]
fn worktrees_submodules_empty_and_incomplete_repositories() {
    let w = world("kinds");
    let main = w.repo("code/main");
    w.put("code/main/a.txt", "one\n");
    commit(&main, "first");
    commit_more(&w, &main);
    git(&main, &["worktree", "add", "-q", w.home.join("code/tree").to_str().unwrap(), "-b", "tree"]);
    w.put("code/tree/wt.txt", "from the worktree\n");
    git(&main, &["-c", "protocol.file.allow=always", "submodule", "--quiet", "add", main.to_str().unwrap(), "sub"]);
    w.put("code/main/sub/inside.txt", "inside the submodule\n");
    w.repo("code/empty");
    w.repo("code/unborn");
    w.put("code/unborn/a.txt", "never committed\n");
    let shallow = w.home.join("code/shallow");
    git(&w.home, &["clone", "-q", "--depth", "1", &format!("file://{}", main.display()), shallow.to_str().unwrap()]);
    w.put("code/shallow/mine.txt", "mine\n");

    let before = fingerprint(&w.home);
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    assert_eq!(fingerprint(&w.home), before);
    assert_eq!(event(&events, "code/empty")["event"], "nothing");
    let back = restore(&w, event(&events, "code/tree"), "back-tree");
    assert_eq!(fs::read_to_string(back.join("wt.txt")).unwrap(), "from the worktree\n");
    let back = restore(&w, event(&events, "code/unborn"), "back-unborn");
    assert_eq!(fs::read_to_string(back.join("a.txt")).unwrap(), "never committed\n");
    // the submodule is remembered as the commit it points to; its own new file is saved as its own folder
    let e = event(&events, "code/main");
    assert!(git(&w.bare(e), &["ls-tree", &branch(e), "sub"]).starts_with("160000 commit"));
    let back = restore(&w, event(&events, "code/main/sub"), "back-sub");
    assert_eq!(fs::read_to_string(back.join("inside.txt")).unwrap(), "inside the submodule\n");
    let e = event(&events, "code/shallow");
    assert_eq!(e["history"].as_bool(), Some(false), "{e}");
    assert_eq!(fs::read_to_string(restore(&w, e, "back-shallow").join("mine.txt")).unwrap(), "mine\n");
}

fn commit_more(w: &World, dir: &Path) {
    w.put("code/main/b.txt", "two\n");
    commit(dir, "second");
}

#[test]
fn what_looks_like_a_transcript() {
    for p in ["claude-ai/a.txt", "x/Claude-AI/b", "p/.claude/projects/a/b.jsonl", ".claude/history.jsonl", "-home-x-code/notes.md", "a/agent-1f.jsonl", "a/transcript-2.jsonl", "x/0f8fad5b-d9cb-469f-a165-70867728950e.jsonl", "export/conversations.json"] {
        assert!(transcript_path(p), "{p}");
    }
    for p in [".claude/settings.json", ".claude/agents/review.md", "CLAUDE.md", "data/measurements.jsonl", "src/transcript.rs"] {
        assert!(!transcript_path(p), "{p}");
    }
    assert!(transcript_content(true, br#"{"role":"user","content":"hi"}"#));
    assert!(transcript_content(false, br#"[{"sender":"human","chat_messages":[]}]"#));
    assert!(!transcript_content(true, br#"{"t":1,"value":2}"#));
    assert!(!transcript_content(false, br#"{"role":"user"}"#));
}

#[test]
fn what_the_person_marked_private_is_never_pushed() {
    let w = world("own-rules");
    w.put("Home/manifest/rules.toml", "[[rule]]\nsensitive = true\npath = \"code/app/private\"\n\n[[rule]]\nsensitive = true\npath = \"code/loose/diary.txt\"\n");
    let app = w.repo("code/app");
    w.put("code/app/a.txt", "one\n");
    w.put("code/app/private/notes.txt", "MARK-history\n");
    commit(&app, "first");
    w.put("code/loose/main.py", "print(1)\n");
    w.put("code/loose/diary.txt", "MARK-folder\n");
    let (ok, events) = w.push();
    assert!(ok, "{events:?}");
    assert_eq!(w.bares().len(), 2, "{events:?}");
    for bare in w.bares() {
        assert!(!everything_in(&bare).contains("MARK-"), "{events:?}");
    }
    assert_eq!(event(&events, "code/app")["history"].as_bool(), Some(false), "the history holds it, so none is sent");

    // rules that cannot be read: nothing is sent, rather than guessing that nothing is private
    w.put("Home/manifest/rules.toml", "[[rule");
    w.put("code/loose/main.py", "print(2)\n");
    let (ok, events) = w.push();
    assert!(!ok && events.iter().any(|e| e["message"].as_str().is_some_and(|m| m.contains("could not be read"))), "{events:?}");
}
