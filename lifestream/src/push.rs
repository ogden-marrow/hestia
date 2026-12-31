//! "Your files" (#362, slice 2): `lifestream files push` saves each `project` folder of the plan to a private GitHub
//! repository of its own. A dry run unless `--yes`.
//!
//! Rules enforced here:
//!  * The person's folder is only read. Everything git writes (objects, index, commits) goes into a throwaway repository
//!    in Hestia's data folder; their repository is only asked for its file list, its refs and a pack of its objects.
//!    No hook or fsmonitor of theirs runs, no remote is added, and their own remotes are never pushed to.
//!  * Only a private repository that the signed-in person owns is pushed to, checked before every push.
//!  * Never forced: a rewritten branch is sent beside the older copy, under `hestia-saved/later/`.
//!  * What is scanned is what is sent: every object reachable from what is about to be pushed. A secret, a private place
//!    (deny.rs, or a `sensitive = true` rule of the person's own), an AI chat transcript or a file over 95 MB is never
//!    sent; if history holds one, copies without history go.

use crate::auth::{classify, emit, whoami, Endpoints};
use crate::files::{self, Item, Kind};
use crate::{deny, secrets};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_FILE: u64 = 95 * 1024 * 1024;
const BIG: &str = "over 95 MB";
pub(crate) const TRANSCRIPT: &str = "an AI chat transcript";
const PRIVATE: &str = "a private place (keys, sign-ins or passwords)";
const OWN: &str = "private by your own rule";
pub(crate) const SECRET: &str = "it looks like it holds a secret";
const WORKFLOW: &str = "a workflow file, which GitHub does not let Hestia's sign-in send";
/// Every branch Hestia adds starts with this.
const NS: &str = "hestia-saved";

/// Where GitHub and git are, who may use them, and Hestia's data folder (`<share>/hestia`).
pub struct Ctx<'a> {
    pub token: &'a str,
    pub ep: &'a Endpoints,
    pub git_base: &'a str,
    /// the program git asks for the token
    pub exe: &'a Path,
    pub data: &'a Path,
}

/// What is remembered about one folder.
#[derive(Serialize, Deserialize, Default, Clone)]
pub(crate) struct Saved {
    /// `owner/name`
    pub(crate) repo: String,
    #[serde(default)]
    snapshot: String,
    /// when what is saved there was first saved (epoch seconds)
    #[serde(default)]
    pub(crate) date: i64,
    /// empty until a save has finished
    #[serde(default)]
    pub(crate) restore: String,
}

type Record = BTreeMap<String, Saved>;

fn record_path(data: &Path) -> PathBuf {
    data.join("files-push.json")
}

/// A record that cannot be read is an error, never an empty one: forgetting the names would make second repositories.
pub(crate) fn load(data: &Path) -> Result<Record> {
    match fs::read(record_path(data)) {
        Ok(b) => serde_json::from_slice(&b).with_context(|| format!("{} is damaged", record_path(data).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Record::new()),
        Err(e) => Err(e).context("cannot read the list of saved folders"),
    }
}

fn store(data: &Path, r: &Record) -> Result<()> {
    let tmp = data.join("files-push.json.tmp");
    // it holds folder names: only for the person
    let mut file = fs::File::options().create(true).truncate(true).write(true).mode(0o600).open(&tmp)?;
    file.write_all(&serde_json::to_vec_pretty(r)?)?;
    fs::rename(&tmp, record_path(data))?;
    Ok(())
}

fn projects(home: &Path, me: Option<&str>) -> Result<Vec<Item>> {
    Ok(files::plan(home, me)?.into_iter().filter(|i| i.kind == Kind::Project).collect())
}

/// What `--yes` would save. Reads only: nothing is created, here or on GitHub.
pub fn dry_run(out: &mut dyn Write, home: &Path, data: &Path, me: Option<&str>) -> Result<()> {
    let record = load(data)?;
    let items = projects(home, me)?;
    for i in &items {
        let repo = record.get(&i.path).map(|s| s.repo.clone());
        let to = repo.clone().unwrap_or_else(|| "a new private repository on GitHub".into());
        emit(out, json!({"event": "would_push", "path": i.path, "bytes": i.bytes, "why": i.why, "repo": repo, "message": format!("{} would be saved to {to}.", i.path)}));
    }
    emit(out, json!({"event": "summary", "dry_run": true, "count": items.len(), "message": format!("Nothing was sent; run again with --yes to save what is listed ({} in all).", items.len())}));
    Ok(())
}

/// Save every project folder. True only when every one of them was saved.
pub fn push(out: &mut dyn Write, c: &Ctx, home: &Path) -> bool {
    match push_all(out, c, home) {
        Ok(ok) => ok,
        Err(e) => {
            emit(out, json!({"event": "failed", "message": format!("Nothing was saved: {e:#}.")}));
            false
        }
    }
}

fn push_all(out: &mut dyn Write, c: &Ctx, home: &Path) -> Result<bool> {
    let user = whoami(c.ep, c.token).map_err(http)?.ok_or_else(|| anyhow!("you are not signed in to GitHub"))?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(c.data)?;
    let lock = fs::File::options().create(true).truncate(false).write(true).open(c.data.join("files-push.lock"))?;
    if lock.try_lock().is_err() {
        bail!("another save is already running");
    }
    let work = c.data.join("files-work");
    let _ = fs::remove_dir_all(&work); // ours alone: what an interrupted run left
    let mut record = load(c.data)?;
    let dev = fs::metadata(home)?.dev();
    let mine = files::own_rules(home)?;
    let (mut pushed, mut failed) = (0, 0);
    for item in projects(home, Some(&user))? {
        let mut done = save(c, &user, home, &mine, dev, &item.path, &work.join("repo"), &mut record, false);
        // GitHub only says so when asked: send the rest without the workflow files
        if done.as_ref().is_err_and(|e| workflow_refused(&e.to_string())) {
            done = save(c, &user, home, &mine, dev, &item.path, &work.join("repo"), &mut record, true);
        }
        let _ = fs::remove_dir_all(&work);
        match done {
            Ok(Some(event)) => {
                pushed += 1;
                emit(out, event);
            }
            Ok(None) => emit(out, json!({"event": "nothing", "path": item.path, "message": format!("{} has no files to save.", item.path)})),
            Err(e) => {
                failed += 1;
                let e = format!("{e:#}").replace(c.token, "***");
                emit(out, json!({"event": "failed", "path": item.path, "message": format!("{} was not saved: {e}.", item.path)}));
            }
        }
    }
    let message = match failed {
        0 => format!("Every folder with files in it is saved to a private repository ({pushed} in all)."),
        n => format!("Saved: {pushed}; not saved: {n}."),
    };
    emit(out, json!({"event": "summary", "pushed": pushed, "failed": failed, "message": message}));
    Ok(failed == 0)
}

fn workflow_refused(e: &str) -> bool {
    e.contains("create or update workflow")
}

// ---- git ---------------------------------------------------------------------------------------------------------

/// git that takes nothing from the surrounding environment, writes no lock and runs no hook or fsmonitor.
fn git() -> Command {
    let mut c = Command::new("git");
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_NAMESPACE",
              "GIT_CONFIG", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_ASKPASS", "SSH_ASKPASS"] {
        c.env_remove(v);
    }
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").env("GIT_NO_LAZY_FETCH", "1").env("GIT_NO_REPLACE_OBJECTS", "1");
    c.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"]);
    c
}

/// The person's repository, for read-only questions. Named outright, so git never wanders to a repository above it.
pub(crate) fn theirs(dir: &Path) -> Command {
    let mut c = git();
    // no signature checks either: those would run whatever program their config names
    c.args(["-c", "log.showSignature=false"]).arg("-C").arg(dir).arg("--git-dir").arg(dir.join(".git")).arg("--work-tree").arg(dir);
    c
}

fn run(mut c: Command, input: &[u8]) -> Result<Vec<u8>> {
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("git is not installed")?;
    let mut stdin = child.stdin.take().context("no input to git")?;
    let input = input.to_vec();
    let feed = std::thread::spawn(move || stdin.write_all(&input));
    let o = child.wait_with_output()?;
    let _ = feed.join();
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        if err.contains("Could not resolve host") || err.contains("unable to access") {
            bail!("GitHub could not be reached");
        }
        if workflow_refused(&err) {
            bail!("GitHub refused to create or update workflow files");
        }
        let line = err.lines().find(|l| l.contains("rejected") || l.starts_with("fatal") || l.starts_with("error")).or_else(|| err.lines().next());
        bail!("git said: {}", line.unwrap_or("it failed").trim());
    }
    Ok(o.stdout)
}

fn text(c: Command) -> Result<String> {
    Ok(String::from_utf8_lossy(&run(c, b"")?).trim().to_string())
}

fn split0(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split(|x| *x == 0).filter(|p| !p.is_empty())
}

/// The throwaway repository, and the folder it takes a copy of.
pub(crate) struct Work<'a> {
    repo: &'a Path,
    dir: &'a Path,
    /// the folder, relative to home
    rel: &'a str,
    /// the person's own private places, relative to home
    mine: &'a [String],
    /// files over 95 MB may go (encrypted, never as git files on GitHub): they are read as a stream instead of refused
    big_ok: bool,
    no_workflows: bool,
    /// contents already looked at and found fine (object, read as .jsonl): not read a second time
    fine: RefCell<HashSet<(String, bool, bool)>>,
}

// ---- what must never be sent -------------------------------------------------------------------------------------

pub(crate) fn transcript_path(path: &str) -> bool {
    let p = path.to_lowercase();
    let parts: Vec<&str> = p.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    let assistant = parts.iter().position(|c| matches!(*c, ".claude" | ".codex" | ".gemini")).is_some_and(|i| {
        parts[i + 1..].iter().any(|c| matches!(*c, "projects" | "sessions" | "transcripts" | "history.jsonl" | "todos" | "shell-snapshots" | "paste-cache" | "file-history"))
    });
    let session = name.strip_suffix(".jsonl").is_some_and(|s| {
        s.starts_with("agent-") || s.contains("transcript") || (s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }))
    });
    let aider = name.starts_with(".aider") && name.contains("history");
    // `-home-…` is how Claude Code names the folder of a project's transcripts
    assistant || session || aider || name == "conversations.json" || parts.iter().any(|c| *c == "claude-ai" || c.starts_with("-home-"))
}

/// A chat transcript whatever it is called: Claude Code's session lines, chat messages in a .jsonl, a claude.ai export.
pub(crate) fn transcript_content(jsonl: bool, data: &[u8]) -> bool {
    if !matches!(data.iter().find(|b| !b.is_ascii_whitespace()), Some(b'{' | b'[')) {
        return false;
    }
    let has = |w: &[u8]| data.windows(w.len()).any(|x| x == w);
    if has(b"\"chat_messages\"") && has(b"\"sender\"") {
        return true;
    }
    let chat = |m: &Value| matches!(m["role"].as_str(), Some("user" | "assistant"));
    data.split(|b| *b == b'\n').take(200).filter_map(|l| serde_json::from_slice::<Value>(l).ok()).any(|v| {
        (v.get("sessionId").is_some() && (v.get("parentUuid").is_some() || v.get("message").is_some()))
            || (jsonl && (chat(&v) || chat(&v["message"]) || v["messages"].as_array().is_some_and(|m| m.iter().any(chat))))
    })
}

/// Why a file is never sent, judged by its names alone: `full` is relative to home, `inner` to the folder being saved.
fn refused_at(full: &str, inner: &str, mine: &[String]) -> Option<&'static str> {
    if transcript_path(full) {
        return Some(TRANSCRIPT);
    }
    if crate::coverage::covered_by(mine, full) {
        return Some(OWN);
    }
    let parts: Vec<&str> = inner.split('/').collect();
    // a private folder counts wherever it sits in the project, not only at the top of the home folder
    // a source file may be named for what it handles (`tokenizer.rs`): for code only the private folders count, and its contents are read
    let private = if secrets::is_code(inner) { deny::kind_of(full).is_some() } else { deny::private_place(full) };
    if private || (0..parts.len()).any(|i| deny::kind_of(&parts[i..].join("/")).is_some()) {
        return Some(PRIVATE);
    }
    // names are sent too
    (!secrets::scan(inner.as_bytes()).is_empty()).then_some(SECRET)
}

/// The same for a file named from the home folder.
pub(crate) fn never(rel: &str, mine: &[String]) -> Option<&'static str> {
    refused_at(rel, rel, mine)
}

impl<'a> Work<'a> {
    /// A fresh throwaway repository at `repo` for the folder `dir`.
    pub(crate) fn new(repo: &'a Path, dir: &'a Path, rel: &'a str, mine: &'a [String], big_ok: bool, no_workflows: bool) -> Result<Work<'a>> {
        let _ = fs::remove_dir_all(repo);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(repo)?;
        let w = Work { repo, dir, rel, mine, big_ok, no_workflows, fine: RefCell::default() };
        let mut init = w.ours();
        init.args(["init", "-q", "--bare", "--template="]);
        run(init, b"")?;
        Ok(w)
    }

    /// Why this path (inside the folder) is never sent, judged by its name alone.
    fn refused(&self, inner: &str) -> Option<&'static str> {
        if let Some(why) = refused_at(&format!("{}/{inner}", self.rel), inner, self.mine) {
            return Some(why);
        }
        (self.no_workflows && inner.starts_with(".github/workflows/")).then_some(WORKFLOW)
    }

    /// The throwaway repository, blind to the person's git settings: no address rewriting, no filters.
    pub(crate) fn ours(&self) -> Command {
        let mut c = git();
        c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        c.arg("--git-dir").arg(self.repo);
        c
    }

    /// The same, looking at the person's files.
    fn ours_at(&self) -> Command {
        let mut c = git();
        c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
        c.arg("-C").arg(self.dir).arg("--git-dir").arg(self.repo).arg("--work-tree").arg(self.dir).args(["-c", "core.bare=false"]);
        c
    }

    fn write_tree(&self, records: &[u8]) -> Result<String> {
        let index = self.repo.join("hestia-index");
        let _ = fs::remove_file(&index);
        let mut c = self.ours();
        c.env("GIT_INDEX_FILE", &index).args(["update-index", "-z", "--index-info"]);
        run(c, records)?;
        let mut c = self.ours();
        c.env("GIT_INDEX_FILE", &index).args(["write-tree", "--missing-ok"]);
        text(c)
    }

    /// The same tree, parents, message and date give the same commit, so saving twice sends nothing new.
    fn commit(&self, tree: &str, parent: Option<&str>, date: i64, message: &str) -> Result<String> {
        let mut c = self.ours();
        for who in ["AUTHOR", "COMMITTER"] {
            c.env(format!("GIT_{who}_NAME"), "Hestia").env(format!("GIT_{who}_EMAIL"), "noreply@hestia.app").env(format!("GIT_{who}_DATE"), format!("@{date} +0000"));
        }
        c.args(["commit-tree", tree]);
        if let Some(p) = parent {
            c.args(["-p", p]);
        }
        Ok(String::from_utf8_lossy(&run(c, message.as_bytes())?).trim().to_string())
    }

    /// A tree's entries without what must not be sent.
    fn filtered(&self, tree_ish: &str, found: &Scan) -> Result<String> {
        let mut c = self.ours();
        c.args(["ls-tree", "-r", "-z", "--full-tree", tree_ish]);
        let mut keep = Vec::new();
        for rec in split0(&run(c, b"")?) {
            let Some(tab) = rec.iter().position(|b| *b == b'\t') else { continue };
            let sha = String::from_utf8_lossy(&rec[..tab]).split(' ').nth(2).unwrap_or("").to_string();
            if self.refused(&String::from_utf8_lossy(&rec[tab + 1..])).is_none() && !found.blobs.contains(&sha) {
                keep.extend_from_slice(rec);
                keep.push(0);
            }
        }
        self.write_tree(&keep)
    }

    /// Look at every object reachable from `tips`, and every path any of their commits ever had.
    pub(crate) fn scan(&self, tips: &[String]) -> Result<Scan> {
        let mut found = Scan::default();
        if tips.is_empty() {
            return Ok(found);
        }
        let input = tips.join("\n") + "\n";
        let mut c = self.ours();
        c.args(["log", "--stdin", "--raw", "-z", "--no-abbrev", "--no-renames", "-m", "--root", "--format="]);
        let log = run(c, input.as_bytes())?;
        let mut paths: HashMap<String, BTreeSet<String>> = HashMap::new();
        let mut tokens = split0(&log);
        while let Some(t) = tokens.next() {
            let meta = String::from_utf8_lossy(t);
            let Some(meta) = meta.trim_start_matches('\n').strip_prefix(':') else { continue };
            let path = String::from_utf8_lossy(tokens.next().unwrap_or_default()).into_owned();
            let f: Vec<&str> = meta.split(' ').collect();
            if f.len() < 4 || matches!(f[1], "000000" | "160000") {
                continue;
            }
            if let Some(why) = self.refused(&path) {
                found.paths.insert(path.clone(), why.into());
            }
            paths.entry(f[3].to_string()).or_default().insert(path);
        }
        let mut c = self.ours();
        c.args(["rev-list", "--objects", "--stdin"]);
        let objects: Vec<String> = String::from_utf8_lossy(&run(c, input.as_bytes())?).lines().filter_map(|l| l.split(' ').next().map(str::to_string)).collect();

        let jsonl = |sha: &str| paths.get(sha).is_some_and(|p| p.iter().any(|p| p.to_lowercase().ends_with(".jsonl")));
        // read as source code only when every name it goes by is one
        let code = |sha: &str| paths.get(sha).is_some_and(|p| p.iter().all(|p| secrets::is_code(p)));
        let objects: Vec<String> = objects.into_iter().filter(|sha| !self.fine.borrow().contains(&(sha.clone(), jsonl(sha), code(sha)))).collect();

        let mut c = self.ours();
        let mut child = c.args(["cat-file", "--batch"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut stdin = child.stdin.take().context("no input to git")?;
        let ask = objects.join("\n") + "\n";
        let feed = std::thread::spawn(move || stdin.write_all(ask.as_bytes()));
        let mut read = BufReader::new(child.stdout.take().context("no output from git")?);
        for _ in &objects {
            let mut head = String::new();
            read.read_line(&mut head)?;
            let f: Vec<&str> = head.split_whitespace().collect();
            let [sha, kind, size] = f[..] else { bail!("part of this repository is missing or damaged") };
            let size: u64 = size.parse()?;
            let mut data = Vec::new();
            if kind == "blob" && size > MAX_FILE {
                let mut body = (&mut read).take(size);
                if self.big_ok {
                    // the start is looked at for a chat transcript, and all of it for secrets, a piece at a time
                    (&mut body).take(1 << 20).read_to_end(&mut data)?;
                    let name = paths.get(sha).and_then(|p| p.iter().next()).map_or("", String::as_str);
                    if transcript_content(jsonl(sha), &data) {
                        found.flag(sha, TRANSCRIPT.into(), &paths);
                    }
                    if let Some(f) = secrets::scan_reader_named(name, BufReader::new(std::io::Cursor::new(&data).chain(&mut body)))?.first() {
                        found.flag(sha, format!("{SECRET} ({})", f.rule), &paths);
                    }
                } else {
                    found.flag(sha, BIG.into(), &paths);
                }
                std::io::copy(&mut body, &mut std::io::sink())?;
            } else {
                (&mut read).take(size).read_to_end(&mut data)?;
            }
            read.read_exact(&mut [0])?;
            match kind {
                "blob" if size <= MAX_FILE => {
                    let name = paths.get(sha).and_then(|p| p.iter().find(|p| secrets::is_code(p) == code(sha))).map_or("", String::as_str);
                    if let Some(f) = secrets::scan_file(name, &data).first() {
                        found.flag(sha, format!("{SECRET} ({})", f.rule), &paths);
                    } else if transcript_content(jsonl(sha), &data) {
                        found.flag(sha, TRANSCRIPT.into(), &paths);
                    }
                }
                "commit" | "tag" => found.message |= !secrets::scan(&data).is_empty(),
                _ => {}
            }
            let bad = found.blobs.contains(sha) || (matches!(kind, "commit" | "tag") && found.message);
            if !bad {
                self.fine.borrow_mut().insert((sha.to_string(), jsonl(sha), code(sha)));
            }
        }
        let _ = feed.join();
        child.wait()?;
        Ok(found)
    }
}

/// What a scan found that must not be sent.
#[derive(Default)]
pub(crate) struct Scan {
    /// path to the reason, for the person
    pub(crate) paths: BTreeMap<String, String>,
    blobs: HashSet<String>,
    /// a commit or tag message holds what looks like a secret
    message: bool,
}

impl Scan {
    fn flag(&mut self, sha: &str, why: String, paths: &HashMap<String, BTreeSet<String>>) {
        self.blobs.insert(sha.to_string());
        for p in paths.get(sha).into_iter().flatten() {
            self.paths.entry(p.clone()).or_insert_with(|| why.clone());
        }
    }
    pub(crate) fn clean(&self) -> bool {
        self.paths.is_empty() && self.blobs.is_empty() && !self.message
    }
}

// ---- reading the person's folder ---------------------------------------------------------------------------------

pub(crate) struct History {
    /// (name, commit)
    branches: Vec<(String, String)>,
    /// (name, tag or commit)
    tags: Vec<(String, String)>,
    stashes: Vec<String>,
    pub(crate) head: Option<String>,
    pub(crate) shallow: bool,
}

impl History {
    pub(crate) fn tips(&self) -> Vec<String> {
        self.branches.iter().chain(&self.tags).map(|(_, s)| s).chain(&self.stashes).chain(&self.head).cloned().collect()
    }
}

/// Refs, stashes and HEAD of their repository, with every object behind them copied into ours.
pub(crate) fn history(w: &Work) -> Result<History> {
    let mut h = History { branches: vec![], tags: vec![], stashes: vec![], head: None, shallow: false };
    if !w.dir.join(".git").exists() {
        return Ok(h);
    }
    let ask = |args: &[&str]| {
        let mut c = theirs(w.dir);
        c.args(args);
        text(c)
    };
    let refs = ask(&["for-each-ref", "--format=%(objectname) %(objecttype) %(*objecttype) %(refname)", "refs/heads", "refs/tags"]).context("git cannot read this repository")?;
    for line in refs.lines() {
        let f: Vec<&str> = line.split(' ').collect();
        let [sha, kind, peeled, name] = f[..] else { continue };
        if kind != "commit" && peeled != "commit" {
            continue; // a tag of a file or a folder: rare, and not work of anyone's
        }
        if let Some(n) = name.strip_prefix("refs/heads/") {
            h.branches.push((n.into(), sha.into()));
        } else if let Some(n) = name.strip_prefix("refs/tags/") {
            h.tags.push((n.into(), sha.into()));
        }
    }
    h.head = ask(&["rev-parse", "-q", "--verify", "HEAD"]).ok();
    if ask(&["rev-parse", "-q", "--verify", "refs/stash"]).is_ok() {
        h.stashes = ask(&["log", "-g", "--no-show-signature", "--format=%H", "refs/stash"])?.lines().map(str::to_string).collect();
        if h.stashes.is_empty() {
            h.stashes = vec![ask(&["rev-parse", "refs/stash"])?]; // no reflog: the newest one is still there
        }
    }
    let shallow = ask(&["rev-parse", "--path-format=absolute", "--git-path", "shallow"])?;
    if Path::new(&shallow).is_file() {
        h.shallow = true;
        fs::copy(&shallow, w.repo.join("shallow"))?;
    }
    let tips = h.tips();
    if !tips.is_empty() {
        let mut pack = theirs(w.dir);
        let mut pack = pack.args(["pack-objects", "--revs", "--stdout", "-q"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let mut stdin = pack.stdin.take().context("no input to git")?;
        let ask = tips.join("\n") + "\n";
        let feed = std::thread::spawn(move || stdin.write_all(ask.as_bytes()));
        let out = pack.stdout.take().context("no output from git")?;
        let indexed = w.ours().args(["index-pack", "--stdin"]).stdin(out).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
        let _ = feed.join();
        if !pack.wait()?.success() || !indexed.success() {
            bail!("its history could not be read (part of it may be missing)");
        }
    }
    Ok(h)
}

/// A tree of the files as they are now, stored byte for byte. What is left out by name is added to `left`.
fn working_tree(w: &Work, dev: u64, left: &mut BTreeMap<String, String>) -> Result<String> {
    let git_repo = w.dir.join(".git").exists();
    let list = |args: &[&str]| {
        let mut c = if git_repo { theirs(w.dir) } else { w.ours_at() };
        c.args(args);
        run(c, b"")
    };
    let mut index = Vec::new();
    let entry = |index: &mut Vec<u8>, mode: &str, sha: &str, path: &[u8]| {
        index.extend_from_slice(format!("{mode} {sha}\t").as_bytes());
        index.extend_from_slice(path);
        index.push(0);
    };
    let mut files: BTreeMap<Vec<u8>, bool> = BTreeMap::new(); // path to "git already tracks it"
    if git_repo {
        for rec in split0(&list(&["ls-files", "-z", "-s", "-t"])?) {
            let Some(tab) = rec.iter().position(|b| *b == b'\t') else { continue };
            let (meta, path) = (String::from_utf8_lossy(&rec[..tab]).into_owned(), &rec[tab + 1..]);
            let f: Vec<&str> = meta.split(' ').collect();
            if f.len() < 3 {
                continue;
            }
            // a submodule is recorded as the commit it points to; its own files are a folder of their own
            if f[1] == "160000" {
                entry(&mut index, f[1], f[2], path);
            } else if f[0] == "S" && fs::symlink_metadata(w.dir.join(OsStr::from_bytes(path))).is_err() && w.refused(&String::from_utf8_lossy(path)).is_none() {
                entry(&mut index, f[1], f[2], path); // left out of a sparse checkout, not deleted
            } else {
                files.insert(path.to_vec(), true);
            }
        }
    }
    for p in split0(&list(&["ls-files", "-z", "--others", "--exclude-standard"])?) {
        files.entry(p.to_vec()).or_insert(false);
    }

    let root = fs::canonicalize(w.dir)?;
    let mut plain: Vec<(&'static str, Vec<u8>)> = Vec::new();
    for (path, tracked) in &files {
        let shown = String::from_utf8_lossy(path).into_owned();
        let full = w.dir.join(OsStr::from_bytes(path));
        // gone since, or a repository inside this one (listed as a folder): not ours to send
        let Ok(meta) = fs::symlink_metadata(&full) else { continue };
        // no link is followed: a folder that became a link would otherwise bring in files from somewhere else
        let real = full.parent().and_then(|p| fs::canonicalize(p).ok());
        if meta.is_dir() || meta.dev() != dev || real != Path::new(OsStr::from_bytes(path)).parent().map(|p| root.join(p).components().collect()) {
            continue;
        }
        if let Some(why) = w.refused(&shown) {
            left.insert(shown, why.into());
            continue;
        }
        let name = shown.rsplit('/').next().unwrap_or(&shown);
        if !tracked {
            let built = full.ancestors().skip(1).take_while(|d| *d != w.dir).any(files::build_output);
            if built || shown.split('/').any(|c| c == ".claude" || files::REBUILT.contains(&c)) {
                continue;
            }
            if files::downloaded(name).is_some() {
                left.insert(shown, "it can be downloaded again".into());
                continue;
            }
        }
        if meta.is_symlink() {
            let target = fs::read_link(&full)?;
            let mut c = w.ours();
            c.args(["hash-object", "-w", "--stdin"]);
            let sha = String::from_utf8_lossy(&run(c, target.as_os_str().as_bytes())?).trim().to_string();
            entry(&mut index, "120000", &sha, path);
        } else if meta.len() > MAX_FILE {
            left.insert(shown, BIG.into());
        } else if !meta.is_file() || path.contains(&b'\n') || path.starts_with(b"\"") || fs::File::open(&full).is_err() {
            left.insert(shown, "it could not be read".into());
        } else {
            plain.push((if meta.mode() & 0o111 != 0 { "100755" } else { "100644" }, path.clone()));
        }
    }
    if !plain.is_empty() {
        let mut c = w.ours_at();
        c.args(["hash-object", "-w", "--no-filters", "--stdin-paths"]);
        let ask: Vec<u8> = plain.iter().flat_map(|(_, p)| p.iter().chain(b"\n").copied()).collect();
        let shas = String::from_utf8(run(c, &ask)?)?;
        if shas.lines().count() != plain.len() {
            bail!("the files changed while they were being read");
        }
        for ((mode, path), sha) in plain.iter().zip(shas.lines()) {
            entry(&mut index, mode, sha, path);
        }
    }
    w.write_tree(&index)
}

// ---- GitHub ------------------------------------------------------------------------------------------------------

fn http(e: ureq::Error) -> anyhow::Error {
    match classify(e) {
        ("offline", _) => anyhow!("GitHub could not be reached"),
        ("sso", _) => anyhow!("your organisation needs you to approve Hestia (SSO) on GitHub"),
        (_, m) => anyhow!("{}", m.map(|(_, v)| v).unwrap_or_else(|| "GitHub could not be asked".into())),
    }
}

/// `full` must be a private repository of `user`'s own; it is created if there is none. Anything less than a clear yes
/// from GitHub refuses (a redirect from a renamed or transferred repository is never followed).
fn private_target(c: &Ctx, user: &str, full: &str, about: &str) -> Result<()> {
    if !crate::ghrepo::valid_full_name(full) || !full.split('/').next().is_some_and(|o| o.eq_ignore_ascii_case(user)) {
        bail!("{full} is not a repository of the GitHub account you are signed in to");
    }
    let name = full.split('/').nth(1).unwrap_or_default();
    let auth = format!("Bearer {}", c.token);
    for created in [false, true] {
        match crate::auth::agent().get(&format!("{}/repos/{full}", c.ep.api)).set("Authorization", &auth).set("Accept", "application/vnd.github+json").call() {
            Ok(r) => {
                let v: Value = if r.status() == 200 { r.into_json().unwrap_or(Value::Null) } else { Value::Null };
                if v["private"].as_bool() == Some(false) {
                    bail!("{full} is public, and nothing is sent to a public repository");
                }
                if v["private"].as_bool() == Some(true) && v["owner"]["login"].as_str().is_some_and(|o| o.eq_ignore_ascii_case(user)) {
                    return Ok(());
                }
                bail!("GitHub did not confirm that {full} is your own private repository");
            }
            Err(ureq::Error::Status(404, _)) if !created => {
                let body = json!({"name": name, "private": true, "description": about, "has_issues": false, "has_wiki": false, "has_projects": false});
                crate::auth::agent().post(&format!("{}/user/repos", c.ep.api)).set("Authorization", &auth).set("Accept", "application/vnd.github+json").send_json(body).map_err(http)?;
            }
            Err(e) => return Err(http(e)),
        }
    }
    bail!("GitHub did not show {full} after creating it")
}

/// `saved-<folder name>-<8 random hex digits>`: readable, and no two folders or computers collide.
fn new_name(rel: &str) -> Result<String> {
    let last = rel.rsplit('/').next().unwrap_or(rel).to_lowercase();
    let slug: String = last.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-").chars().take(40).collect();
    let mut r = [0u8; 4];
    fs::File::open("/dev/urandom")?.read_exact(&mut r)?;
    Ok(format!("saved-{}-{:08x}", if slug.is_empty() { "folder" } else { &slug }, u32::from_ne_bytes(r)))
}

/// Send `wanted` (ref, object) to the repository at `url`, never forcing: what would overwrite goes beside it.
/// Returns where each ended up.
fn send(c: &Ctx, w: &Work, url: &str, wanted: &[(String, String)]) -> Result<Vec<String>> {
    let exe = c.exe.to_string_lossy();
    if exe.contains('\'') {
        bail!("the Hestia program path has a quote in it");
    }
    let net = || {
        let mut g = w.ours();
        g.args(["-c", "credential.helper=", "-c"]).arg(format!("credential.helper=!'{exe}' auth git-credential"));
        g.args(["-c", "http.lowSpeedLimit=1000", "-c", "http.lowSpeedTime=60"]);
        g
    };
    let mut g = net();
    g.args(["ls-remote", "--refs", url]);
    let there: HashMap<String, String> = text(g)?.lines().filter_map(|l| l.split_once('\t').map(|(s, r)| (r.to_string(), s.to_string()))).collect();
    let (mut ends, mut specs) = (Vec::new(), Vec::new());
    for (dest, sha) in wanted {
        let fits = match there.get(dest) {
            Some(old) if old == sha => true,
            Some(old) => dest.starts_with("refs/heads/") && {
                let mut g = w.ours();
                g.args(["merge-base", "--is-ancestor", old, sha]);
                run(g, b"").is_ok()
            },
            // git cannot hold both `a` and `a/b`
            None => !there.keys().any(|r| r.starts_with(&format!("{dest}/")) || dest.starts_with(&format!("{r}/"))),
        };
        let end = if fits {
            dest.clone()
        } else {
            let short = &sha[..12];
            match dest.strip_prefix("refs/tags/") {
                Some(tag) => format!("refs/tags/{tag}-{short}"),
                None => format!("refs/heads/{NS}/later/{}-{short}", dest.trim_start_matches("refs/heads/")),
            }
        };
        if there.get(&end) != Some(sha) {
            specs.push(format!("{sha}:{end}"));
        }
        ends.push(end);
    }
    if !specs.is_empty() {
        let mut g = net();
        g.args(["push", "--quiet", "--no-verify", url]).args(&specs);
        run(g, b"")?;
    }
    Ok(ends)
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub(crate) fn shown(path: &str) -> &str {
    if secrets::scan(path.as_bytes()).is_empty() { path } else { "(a name that looks like a secret)" }
}

/// The refs to send for a repository's past: all of its branches, tags and stashes when the history is complete and holds
/// nothing that is never sent, else the files of each branch and stash without history and without what must not go.
pub(crate) fn history_refs(w: &Work, h: &History, found: &Scan, full_history: bool) -> Result<Vec<(String, String)>> {
    let mut wanted: Vec<(String, String)> = Vec::new();
    if full_history {
        for (name, sha) in &h.branches {
            let safe = if secrets::scan(name.as_bytes()).is_empty() { name.clone() } else { format!("{NS}/branch-{}", &sha[..12]) };
            wanted.push((format!("refs/heads/{safe}"), sha.clone()));
        }
        wanted.extend(h.tags.iter().filter(|(n, _)| secrets::scan(n.as_bytes()).is_empty()).map(|(n, s)| (format!("refs/tags/{n}"), s.clone())));
        wanted.extend(h.stashes.iter().map(|s| (format!("refs/heads/{NS}/stash-{}", &s[..12]), s.clone())));
        return Ok(wanted);
    }
    // no history: the files of each branch and stash as they are at its tip, without what must not be sent
    let empty = w.write_tree(b"")?;
    let mut tips: Vec<(String, String)> = h.branches.iter().map(|(n, s)| (format!("branch/{}", if secrets::scan(n.as_bytes()).is_empty() { n } else { "unnamed" }), s.clone())).collect();
    for s in &h.stashes {
        tips.push(("stash".into(), s.clone()));
        let mut g = w.ours();
        g.args(["rev-parse", "-q", "--verify", &format!("{s}^3")]);
        if let Ok(untracked) = text(g) {
            tips.push(("stash-new-files".into(), untracked));
        }
    }
    for (name, sha) in tips {
        let t = w.filtered(&sha, found)?;
        if t == empty {
            continue;
        }
        let mut g = w.ours();
        g.args(["show", "-s", "--format=%ct", &sha]);
        let commit = w.commit(&t, None, text(g)?.parse().unwrap_or(0), "Saved by Hestia: files only, without history")?;
        wanted.push((format!("refs/heads/{NS}/{name}-{}", &commit[..12]), commit));
    }
    Ok(wanted)
}

/// Save one folder. `Ok(None)` means there was nothing in it.
#[allow(clippy::too_many_arguments)]
fn save(c: &Ctx, user: &str, home: &Path, mine: &[String], dev: u64, rel: &str, repo: &Path, record: &mut Record, no_workflows: bool) -> Result<Option<Value>> {
    let dir = home.join(rel);
    let w = Work::new(repo, &dir, rel, mine, false, no_workflows)?;

    let h = history(&w)?;
    let mut left = BTreeMap::new();
    let draft = working_tree(&w, dev, &mut left)?;
    let draft = w.commit(&draft, None, 0, "draft")?;
    let now_found = w.scan(std::slice::from_ref(&draft))?;
    let old_found = w.scan(&h.tips())?;
    let tree = w.filtered(&draft, &now_found)?;
    let empty = w.write_tree(b"")?;
    let full_history = !h.shallow && old_found.clean();
    left.extend(now_found.paths);
    left.extend(old_found.paths.clone());

    let saved = record.get(rel).cloned();
    let full = match &saved {
        Some(s) => s.repo.clone(),
        None => format!("{user}/{}", new_name(rel)?),
    };
    let url = format!("{}/{full}.git", c.git_base);
    let parent = h.head.as_deref().filter(|_| full_history);
    // the date of the last save, if nothing has changed since
    let key = format!("{tree} {}", parent.unwrap_or("-"));
    let date = saved.as_ref().filter(|s| s.snapshot == key).map(|s| s.date).unwrap_or_else(|| chrono::Utc::now().timestamp());

    let mut wanted = history_refs(&w, &h, &old_found, full_history)?;
    let history_sent = full_history && (h.head.is_some() || !wanted.is_empty());
    if tree == empty && wanted.is_empty() {
        if left.is_empty() {
            return Ok(None);
        }
        bail!("none of its {} files can be sent", left.len());
    }
    // two stashes of the same files at the same second make the same commit: send it once
    let mut seen = HashSet::new();
    wanted.retain(|w| seen.insert(w.clone()));
    let message = format!("Saved by Hestia: the files of {} as they were.\n\nTo get them back, clone this branch: git clone -b <this branch> <this repository> <folder>\n", shown(rel));
    let snapshot = w.commit(&tree, parent, date, &message)?;
    wanted.push((format!("refs/heads/{NS}/snapshot-{}", &snapshot[..12]), snapshot.clone()));

    // the gate: what is about to be sent, looked at once more
    let tips: Vec<String> = wanted.iter().map(|(_, s)| s.clone()).collect();
    if !w.scan(&tips)?.clean() {
        bail!("something that must never be sent was still in what would be sent");
    }

    // remember the name before creating it, so a run that stops half way does not make a second one
    record.entry(rel.to_string()).or_default().repo = full.clone();
    store(c.data, record)?;
    let about: String = format!("Saved by Hestia from the folder {}", shown(rel)).chars().take(300).collect();
    private_target(c, user, &full, &about)?;
    let ends = send(c, &w, &url, &wanted)?;
    let branch = ends.last().map(|r| r.trim_start_matches("refs/heads/").to_string()).unwrap_or_default();
    let others = if ends.len() > 1 { "   # your other branches and stashes are there too: git branch -a" } else { "" };
    let restore = format!("git clone -b {branch} {url} {}{others}", quoted(rel));
    record.insert(rel.to_string(), Saved { repo: full.clone(), snapshot: key, date, restore: restore.clone() });
    store(c.data, record)?;

    let names: Vec<String> = left.iter().take(3).map(|(p, why)| format!("{} ({why})", shown(p))).collect();
    let mut sentence = format!("{rel} is saved to {full}");
    if !full_history {
        let why = if h.shallow { "it is incomplete on this computer" } else { "it holds something that is never sent" };
        sentence += &format!(", without its history because {why}");
    }
    if !left.is_empty() {
        sentence += &format!("; {} left out: {}{}", left.len(), names.join(", "), if left.len() > 3 { " and more" } else { "" });
    }
    let list: Vec<Value> = left.iter().take(50).map(|(p, why)| json!({"path": shown(p), "why": why})).collect();
    Ok(Some(json!({"event": "pushed", "path": rel, "repo": full, "history": history_sent, "left_out": list, "left_out_count": left.len(), "restore": restore, "message": sentence + "."})))
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
