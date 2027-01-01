//! What `files save`, `restore` and `verify` (#362) share: the recovery key, the index kept in the home repository, the
//! encrypted pieces, and the release assets of that repository that hold them.
//!
//! The recovery key is an `age` identity. It lives in the home repository locked with the person's passphrase
//! (`passphrase.rs`); its public half lies beside it, which is all saving needs.
//!
//! Rules enforced here:
//!  * Encryption is the `age` crate's post-quantum recipient, so the recovery key also opens a downloaded piece with the
//!    `age` tool (1.3 or newer).
//!  * Every release or upload first asks GitHub whether the repository is private and the signed-in person's own.
//!  * The sign-in goes to GitHub's own addresses only; the signed link a download answers with is followed without it.

use crate::auth::{agent, classify, Endpoints};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the indexes are in the home repository: one file per computer.
pub(crate) const INDEX_DIR: &str = "manifest/files";
/// Where the plain copies are.
pub(crate) const COPIES: &str = "files";
/// The recovery key, locked with the passphrase.
pub(crate) const KEY_FILE: &str = "manifest/files/recovery-key.age";
/// Its public half: what files are locked to.
pub(crate) const PUBLIC_FILE: &str = "manifest/files/recovery-key.pub";
/// Plaintext per piece: a release asset must stay under 2 GB, and this is also the temporary disk a run needs.
pub const PIECE: u64 = 1024 * 1024 * 1024;
/// A release takes 1000 assets; a new one is started well before that.
const PER_RELEASE: usize = 900;

pub(crate) fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn sha256(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub(crate) fn random_name() -> Result<String> {
    let mut r = [0u8; 12];
    fs::File::open("/dev/urandom")?.read_exact(&mut r)?;
    Ok(hex(&r))
}

// ---- the recovery key --------------------------------------------------------------------------------------------

pub struct Key(age::pq::Identity);

impl Key {
    pub fn generate() -> Key {
        Key(age::pq::Identity::generate())
    }
    /// The key as it is written down (only ever stored locked).
    pub fn parse(text: &str) -> Result<Key> {
        text.trim().parse::<age::pq::Identity>().map(Key).map_err(|_| anyhow!("that is not a recovery key"))
    }
    pub fn secret(&self) -> age::secrecy::SecretString {
        self.0.to_string()
    }
    /// The public half: what files are locked to. Not a secret.
    pub fn recipient(&self) -> String {
        self.0.to_public().to_string()
    }
}

// ---- the index ---------------------------------------------------------------------------------------------------

/// A run of one file's bytes inside one piece.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub(crate) struct Part {
    pub piece: String,
    pub at: u64,
    pub len: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct FileEntry {
    /// relative to the home folder
    pub path: String,
    pub size: u64,
    pub sha256: String,
    /// nanoseconds; with the size, how an unchanged file is known without reading it
    pub mtime: i64,
    #[serde(default)]
    pub exec: bool,
    /// kept as it is in the home repository: the git object
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<String>,
    /// kept encrypted: where its bytes are, in order
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
    /// when it was first found deleted (epoch seconds); what was saved is kept
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<i64>,
    /// an AI chat transcript: restored apart from the folder it was in
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat: bool,
    /// a change in a repository that is otherwise cloned again: the repository's folder
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct PieceEntry {
    pub id: String,
    pub release: String,
    pub asset: u64,
    /// of the encrypted asset
    pub size: u64,
    pub sha256: String,
}

/// What a repository has that its remote lacks: an encrypted git bundle, and how to rebuild the folder around it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct HistoryEntry {
    pub path: String,
    /// of the refs in the bundle: the same refs are not sent again
    pub key: String,
    pub size: u64,
    pub sha256: String,
    pub parts: Vec<Part>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// false: only the files of each branch and stash, because the history holds something that is never sent
    pub whole: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<i64>,
    /// only the changes are saved: clone this first. None: the folder is saved whole
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone: Option<String>,
    /// the commit that was checked out (`head` is its branch)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// files deleted and not committed
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deleted: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Header { version: u32, recipient: String },
    Piece(PieceEntry),
    File(FileEntry),
    History(HistoryEntry),
    /// not saved, because it can be got again
    Again { path: String, how: String },
}

#[derive(Default, Clone, Debug)]
pub(crate) struct Index {
    pub recipient: String,
    pub pieces: BTreeMap<String, PieceEntry>,
    pub files: BTreeMap<String, FileEntry>,
    pub history: BTreeMap<String, HistoryEntry>,
    pub again: BTreeMap<String, String>,
}

impl Index {
    /// One JSON object per line, so a change is a few changed lines. A line that cannot be read is an error.
    pub fn parse(text: &str) -> Result<Index> {
        let mut index = Index::default();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match serde_json::from_str(line).context("the list of saved files is damaged, or from a newer Hestia")? {
                Line::Header { version: 1, recipient } => index.recipient = recipient,
                Line::Header { .. } => bail!("the list of saved files is from a newer Hestia; update Hestia"),
                Line::Piece(p) => {
                    index.pieces.insert(p.id.clone(), p);
                }
                Line::File(f) => {
                    index.files.insert(f.path.clone(), f);
                }
                Line::History(h) => {
                    index.history.insert(h.path.clone(), h);
                }
                Line::Again { path, how } => {
                    index.again.insert(path, how);
                }
            }
        }
        Ok(index)
    }

    pub fn render(&self) -> String {
        let mut lines = vec![Line::Header { version: 1, recipient: self.recipient.clone() }];
        lines.extend(self.pieces.values().cloned().map(Line::Piece));
        lines.extend(self.files.values().cloned().map(Line::File));
        lines.extend(self.history.values().cloned().map(Line::History));
        lines.extend(self.again.iter().map(|(p, h)| Line::Again { path: p.clone(), how: h.clone() }));
        lines.iter().filter_map(|l| serde_json::to_string(l).ok()).map(|l| l + "\n").collect()
    }

    /// The release the next piece goes into.
    pub fn next_release(&self, machine: &str) -> String {
        for n in 1.. {
            let tag = if n == 1 { format!("hestia-files-{machine}") } else { format!("hestia-files-{machine}-{n}") };
            if self.pieces.values().filter(|p| p.release == tag).count() < PER_RELEASE {
                return tag;
            }
        }
        unreachable!("there is always a next number")
    }
}

// ---- the home repository, read -----------------------------------------------------------------------------------

/// git that takes nothing from the environment or the person's settings and runs no hook or fsmonitor.
const INDEX_WAIT: Duration = Duration::from_secs(60);

pub(crate) fn plain_git() -> Command {
    let mut c = Command::new("git");
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR", "GIT_NAMESPACE",
              "GIT_CONFIG", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_ASKPASS", "SSH_ASKPASS"] {
        c.env_remove(v);
    }
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").env("GIT_NO_REPLACE_OBJECTS", "1");
    c.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    c.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "core.quotepath=off"]);
    c
}

/// Run git and return what it printed. Another program reading the repository (a shell prompt, an editor, the
/// app's own status check) holds `index.lock` for a moment, so that one failure is waited out, not reported.
pub(crate) fn run(mut c: Command, input: &[u8]) -> Result<Vec<u8>> {
    let until = Instant::now() + INDEX_WAIT;
    let o = loop {
        let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("git is not installed")?;
        let mut stdin = child.stdin.take().context("no input to git")?;
        let input = input.to_vec();
        let feed = std::thread::spawn(move || stdin.write_all(&input));
        let o = child.wait_with_output()?;
        let _ = feed.join();
        let locked = !o.status.success() && String::from_utf8_lossy(&o.stderr).contains("index.lock': File exists");
        if !locked || Instant::now() >= until {
            break o;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        if err.contains("Could not resolve host") || err.contains("unable to access") {
            bail!("GitHub could not be reached");
        }
        let line = err.lines().find(|l| l.contains("rejected") || l.starts_with("fatal") || l.starts_with("error")).or_else(|| err.lines().next());
        bail!("git said: {}", line.unwrap_or("it failed").trim());
    }
    Ok(o.stdout)
}

/// A repository asked through [`plain_git`].
pub(crate) struct Repo(pub PathBuf);

impl Repo {
    pub fn git(&self) -> Command {
        let mut c = plain_git();
        c.arg("-C").arg(&self.0);
        c
    }

    pub fn text(&self, args: &[&str]) -> Result<String> {
        let mut c = self.git();
        c.args(args);
        Ok(String::from_utf8_lossy(&run(c, b"")?).trim().to_string())
    }

    pub fn blob(&self, sha: &str) -> Result<Vec<u8>> {
        if sha.len() < 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("the list of saved files names something that is not a git object");
        }
        let mut c = self.git();
        c.args(["cat-file", "blob", sha]);
        run(c, b"")
    }

    /// The file at `path` as last committed, or None when there is none.
    pub fn committed(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let at = format!("HEAD:{path}");
        if self.text(&["rev-parse", "-q", "--verify", &at]).is_err() {
            return Ok(None);
        }
        let mut c = self.git();
        c.args(["cat-file", "blob", &at]);
        run(c, b"").map(Some)
    }

    /// Every computer's index as last committed, by computer name.
    pub fn indexes(&self) -> Result<BTreeMap<String, Index>> {
        let mut out = BTreeMap::new();
        if self.text(&["rev-parse", "-q", "--verify", "HEAD"]).is_err() {
            return Ok(out);
        }
        for name in self.text(&["ls-tree", "--name-only", "HEAD", &format!("{INDEX_DIR}/")])?.lines() {
            let Some(machine) = name.strip_prefix(&format!("{INDEX_DIR}/")).and_then(|n| n.strip_suffix(".jsonl")) else { continue };
            let mut c = self.git();
            c.args(["cat-file", "blob", &format!("HEAD:{name}")]);
            out.insert(machine.to_string(), Index::parse(&String::from_utf8_lossy(&run(c, b"")?))?);
        }
        Ok(out)
    }
}

// ---- pieces ------------------------------------------------------------------------------------------------------

pub(crate) struct Hashing {
    file: fs::File,
    hash: Sha256,
    bytes: u64,
}

impl Write for Hashing {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.file.write(b)?;
        self.hash.update(&b[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// One piece being written: encrypted as it goes, into a temporary file only the person can read.
pub(crate) struct PieceWriter {
    pub id: String,
    pub plain: u64,
    path: PathBuf,
    out: age::stream::StreamWriter<Hashing>,
}

impl PieceWriter {
    pub fn new(dir: &Path, recipient: &str) -> Result<PieceWriter> {
        let to: age::pq::Recipient = recipient.parse().map_err(|_| anyhow!("the recovery key's public half is damaged"))?;
        let id = format!("hestia-{}", random_name()?);
        let path = dir.join(format!("{id}.age"));
        let file = fs::File::options().write(true).create_new(true).mode(0o600).open(&path)?;
        let enc = age::Encryptor::with_recipients(std::iter::once(&to as &dyn age::Recipient)).map_err(|e| anyhow!("cannot encrypt: {e}"))?;
        let out = enc.wrap_output(Hashing { file, hash: Sha256::new(), bytes: 0 })?;
        Ok(PieceWriter { id, plain: 0, path, out })
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.out.write_all(data).context("cannot write the temporary encrypted piece (is the disk full?)")?;
        self.plain += data.len() as u64;
        Ok(())
    }

    /// (the temporary file, its size, its sha256)
    pub fn finish(self) -> Result<(PathBuf, u64, String)> {
        let done = self.out.finish()?;
        Ok((self.path, done.bytes, hex(&done.hash.finalize())))
    }
}

/// The plaintext of a downloaded piece, as a stream.
pub(crate) fn open_piece(path: &Path, key: &Key) -> Result<impl Read> {
    let input = BufReader::new(fs::File::open(path)?);
    let d = age::Decryptor::new_buffered(input).map_err(|_| anyhow!("a piece on GitHub is not an encrypted file"))?;
    d.decrypt(std::iter::once(&key.0 as &dyn age::Identity)).map_err(|_| anyhow!("these files are not locked with your recovery key"))
}

pub(crate) fn file_sha256(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h)?;
    Ok(hex(&h.finalize()))
}

// ---- GitHub ------------------------------------------------------------------------------------------------------

pub(crate) fn http(e: ureq::Error) -> anyhow::Error {
    match classify(e) {
        ("offline", _) => anyhow!("GitHub could not be reached"),
        ("sso", _) => anyhow!("your organisation needs you to approve Hestia (SSO) on GitHub"),
        (_, m) => anyhow!("{}", m.map(|(_, v)| v).unwrap_or_else(|| "GitHub could not be asked".into())),
    }
}

/// The home repository on GitHub.
pub(crate) struct Hub<'a> {
    pub token: &'a str,
    pub ep: &'a Endpoints,
    /// `owner/name`
    pub full: String,
    pub user: String,
}

/// No limit on the whole transfer (a piece takes as long as it takes), only on standing still.
fn transfer() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(30)).timeout_read(Duration::from_secs(300)).timeout_write(Duration::from_secs(300)).redirects(0).user_agent("Hestia").build()
}

impl Hub<'_> {
    fn api(&self, req: ureq::Request) -> ureq::Request {
        req.set("Authorization", &format!("Bearer {}", self.token)).set("Accept", "application/vnd.github+json")
    }

    fn url(&self, rest: &str) -> String {
        format!("{}/repos/{}{rest}", self.ep.api, self.full)
    }

    /// The repository is private and the signed-in person's own. Anything less than a clear yes refuses.
    pub fn check(&self) -> Result<()> {
        let full = &self.full;
        if !crate::ghrepo::valid_full_name(full) || !full.split('/').next().is_some_and(|o| o.eq_ignore_ascii_case(&self.user)) {
            bail!("{full} is not a repository of the GitHub account you are signed in to");
        }
        let r = self.api(agent().get(&self.url(""))).call().map_err(http)?;
        let v: Value = if r.status() == 200 { r.into_json().unwrap_or(Value::Null) } else { Value::Null };
        if v["private"].as_bool() == Some(false) {
            bail!("{full} is public, and nothing is sent to a public repository");
        }
        if v["private"].as_bool() != Some(true) || !v["owner"]["login"].as_str().is_some_and(|o| o.eq_ignore_ascii_case(&self.user)) {
            bail!("GitHub did not confirm that {full} is your own private repository");
        }
        Ok(())
    }

    /// The id of the release with this tag, made if there is none.
    pub fn release(&self, tag: &str) -> Result<u64> {
        self.check()?;
        let found = match self.api(agent().get(&self.url(&format!("/releases/tags/{tag}")))).call() {
            Ok(r) if r.status() == 200 => r.into_json::<Value>()?,
            Ok(r) => bail!("GitHub answered {} when asked for the release", r.status()),
            Err(ureq::Error::Status(404, _)) => {
                let body = json!({"tag_name": tag, "name": "Hestia: your files, encrypted", "body": "Encrypted on your computer by Hestia. Do not delete: `lifestream files restore` needs these."});
                self.api(agent().post(&self.url("/releases"))).send_json(body).map_err(http)?.into_json::<Value>()?
            }
            Err(e) => return Err(http(e)),
        };
        found["id"].as_u64().context("GitHub did not say which release that is")
    }

    /// Upload one encrypted piece; its asset id.
    pub fn upload(&self, release: u64, name: &str, file: &Path) -> Result<u64> {
        self.check()?;
        // GitHub takes uploads at its own address; a test's pretend GitHub takes them where it takes everything
        let base = if self.ep.api == "https://api.github.com" { "https://uploads.github.com" } else { &self.ep.api };
        let size = fs::metadata(file)?.len();
        let url = format!("{base}/repos/{}/releases/{release}/assets?name={name}", self.full);
        let r = self
            .api(transfer().post(&url))
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &size.to_string())
            .send(fs::File::open(file)?)
            .map_err(http)?;
        let v: Value = r.into_json()?;
        if v["size"].as_u64() != Some(size) {
            bail!("GitHub did not receive the whole piece");
        }
        v["id"].as_u64().context("GitHub did not say what it received")
    }

    /// The size of an asset that finished uploading; None when it is not there.
    pub fn asset_size(&self, id: u64) -> Result<Option<u64>> {
        match self.api(agent().get(&self.url(&format!("/releases/assets/{id}")))).call() {
            Ok(r) if r.status() == 200 => {
                let v: Value = r.into_json()?;
                Ok(v["size"].as_u64().filter(|_| v["state"].as_str().is_none_or(|s| s == "uploaded")))
            }
            Ok(r) => bail!("GitHub answered {} when asked for a piece", r.status()),
            Err(ureq::Error::Status(404, _)) => Ok(None),
            Err(e) => Err(http(e)),
        }
    }

    pub fn download(&self, id: u64, to: &Path) -> Result<()> {
        let req = transfer().get(&self.url(&format!("/releases/assets/{id}")));
        let mut r = req.set("Authorization", &format!("Bearer {}", self.token)).set("Accept", "application/octet-stream").call().map_err(http)?;
        if matches!(r.status(), 301 | 302 | 303 | 307 | 308) {
            let link = r.header("location").context("GitHub did not say where the piece is")?.to_string();
            if !link.starts_with("https://") && !link.starts_with(&format!("{}/", self.ep.api)) {
                bail!("GitHub answered with a link that is not safe to follow");
            }
            // the link is signed: the sign-in is not sent along
            r = transfer().get(&link).call().map_err(|_| anyhow!("the piece could not be downloaded"))?;
        }
        if r.status() != 200 {
            bail!("a piece could not be downloaded (GitHub answered {})", r.status());
        }
        let mut out = fs::File::options().write(true).create(true).truncate(true).mode(0o600).open(to)?;
        std::io::copy(&mut r.into_reader(), &mut out)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_briefly_held_index_lock_is_waited_out() {
        let dir = std::env::temp_dir().join(format!("hestia-index-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let repo = Repo(dir.clone());
        repo.text(&["init", "-q"]).unwrap();
        fs::write(dir.join("a"), "a").unwrap();
        let lock = dir.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let other = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            fs::remove_file(lock).unwrap();
        });
        repo.text(&["add", "a"]).unwrap();
        other.join().unwrap();
        assert_eq!(repo.text(&["ls-files"]).unwrap(), "a");
        fs::remove_dir_all(dir).unwrap();
    }
}
