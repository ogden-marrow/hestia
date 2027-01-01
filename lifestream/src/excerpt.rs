//! A few hundred characters from the start of a file, for the local model only: what is IN a file says how to file it.
//!
//! Every rule about opening a file for its contents is here:
//!  * Only a plain file of yours under the home folder, reached without a link, on the same filesystem, with one name.
//!  * Never a private place (`deny.rs`), your own `sensitive = true` folders, hidden files or folders, app data in `snap`,
//!    or a name that looks like it holds a key. When Hestia cannot tell what you marked private, it opens nothing.
//!  * Text files, PDFs (through the system's `pdftotext`) and office documents. Nothing else.
//!  * What the secret scanner trips on is dropped whole.
//!  * File contents are written by strangers: they are cleaned, cut short and only ever carried as JSON string values.
//!  * An excerpt is held in memory for one question. It is never written to disk, printed or logged.

use crate::{deny, secrets};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// `read_contents=off` in ~/.config/hestia/settings: the models see names only.
pub const SETTING: &str = "read_contents";
/// One file's excerpt, in bytes as written in the question.
pub const PER_FILE: usize = 300;
/// All the excerpts of one question: with the names and lists it stays well inside a small model's 4096-token window.
pub const PER_QUESTION: usize = 1800;
const FILES_PER_QUESTION: usize = 8;
/// Files tried for one folder before giving up (most of a folder may be pictures).
const TRIES: usize = 40;
/// Read from the start of a file, or taken out of a document: all of it goes past the secret scanner.
const HEAD: usize = 16 * 1024;
const TEXT_MAX: u64 = 100 << 20;
const DOC_MAX: u64 = 20 << 20;
const ZIP_DIRECTORY_MAX: usize = 1 << 20;
const ZIP_PART_MAX: usize = 256 << 10;
const UNZIPPED_MAX: u64 = 128 << 10;
const PDF_TIME: Duration = Duration::from_secs(5);
const FOLDER_TIME: Duration = Duration::from_secs(30);
/// Names that suggest keys or ways into accounts, beyond the never-capture list.
const KEY_WORDS: &[&str] = &[
    "credential", "passwd", "passphrase", "passcode", "recovery", "backup code", "backup-code", "backup_code", "wallet",
    "mnemonic", "seed phrase", "seed-phrase", "apikey", "api key", "api-key", "api_key", "private key", "private-key", "private_key",
];
/// The same, too short to match inside other words (`footprint`).
const KEY_SHORT: &[&str] = &["2fa", "otp", "pin", "pins"];

#[derive(Clone, Debug, PartialEq)]
pub struct Excerpt {
    pub name: String,
    pub text: String,
}

pub struct Reader {
    home: PathBuf,
    dev: u64,
    /// the person's own never-read paths, relative to home, lower case
    mine: Vec<String>,
    pdftotext: PathBuf,
}

impl Reader {
    /// For this computer. `None`: reading contents is turned off, or nothing says what is private.
    pub fn this_computer() -> Option<Reader> {
        Reader::open(&crate::home().ok()?, crate::find_manifest())
    }

    /// `manifest` is one more list of private places to honour besides the home repository's own.
    pub fn open(home: &Path, manifest: Option<PathBuf>) -> Option<Reader> {
        let home = fs::canonicalize(home).ok()?;
        let settings = fs::read_to_string(home.join(".config/hestia/settings")).unwrap_or_default();
        if crate::setting_in(&settings, SETTING).is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "no" | "false" | "0")) {
            return None;
        }
        let repo = crate::parse_settings_home(&settings, &home).unwrap_or_else(|| home.join("Home"));
        let lists: Vec<PathBuf> = [Some(repo.join("manifest/rules.toml")), manifest].into_iter().flatten().filter(|p| fs::symlink_metadata(p).is_ok()).collect();
        let mut mine = Vec::new();
        for list in &lists {
            for p in crate::sensitive_paths(list, &home).ok()? {
                // a link to a private folder makes the folder it points at private too
                for p in [Some(p.clone()), fs::canonicalize(&p).ok()].into_iter().flatten() {
                    let Some(rel) = p.strip_prefix(&home).ok().and_then(|r| r.to_str()) else { continue };
                    let rel = rel.trim_start_matches("~/").trim_end_matches('/').to_lowercase();
                    if rel.is_empty() || rel == "~" {
                        return None; // the whole home folder is private
                    }
                    mine.push(rel);
                }
            }
        }
        if lists.is_empty() {
            eprintln!("file contents are not read: there is no list of your private places (manifest/rules.toml) yet");
            return None;
        }
        let dev = fs::metadata(&home).ok()?.dev();
        Some(Reader { home, dev, mine, pdftotext: "pdftotext".into() })
    }

    /// May the file at `src` (`~/...`) be opened at all? Decided from its path alone.
    fn allowed<'a>(&self, src: &'a str) -> Option<&'a str> {
        let rel = src.strip_prefix("~/")?;
        let lower = rel.to_lowercase();
        let key = |c: &str| KEY_WORDS.iter().any(|w| c.contains(w)) || c.split(|x: char| !x.is_alphanumeric()).any(|w| KEY_SHORT.contains(&w));
        let ordinary = lower.split('/').all(|c| !c.is_empty() && !c.starts_with('.') && !crate::looks_secret(c) && !key(c));
        let own = self.mine.iter().any(|m| lower == *m || lower.strip_prefix(m.as_str()).is_some_and(|r| r.starts_with('/')));
        (ordinary && !own && !deny::private_place(rel) && lower.split('/').next() != Some("snap")).then_some(rel)
    }

    /// The plain file at `rel`, looked at one step at a time: no link, no other filesystem, no second name.
    fn look(&self, rel: &str) -> Option<(PathBuf, fs::Metadata)> {
        let mut path = self.home.clone();
        let mut parts = rel.split('/').peekable();
        while let Some(part) = parts.next() {
            path.push(part);
            let m = fs::symlink_metadata(&path).ok()?;
            if m.dev() != self.dev {
                return None;
            }
            if parts.peek().is_some() {
                if !m.is_dir() {
                    return None;
                }
            } else if m.is_file() && m.nlink() == 1 {
                return Some((path, m));
            }
        }
        None
    }

    /// What says a file changed, without opening it: its size and time. `None` when it would not be opened anyway.
    pub(crate) fn stamp(&self, src: &str) -> Option<String> {
        let (_, m) = self.look(self.allowed(src)?)?;
        Some(format!("{}:{}.{}", m.len(), m.mtime(), m.mtime_nsec()))
    }

    /// Are all the places this content lives in open to reading? A copy of something private is private.
    pub(crate) fn all_allowed(&self, sources: &[String]) -> bool {
        !sources.is_empty() && sources.iter().all(|s| self.allowed(s).is_some())
    }

    /// The excerpt of one file, or nothing.
    pub fn read(&self, src: &str) -> Option<String> {
        let (path, seen) = self.look(self.allowed(src)?)?;
        let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY).open(path).ok()?;
        let now = file.metadata().ok()?;
        if !now.is_file() || (now.dev(), now.ino()) != (seen.dev(), seen.ino()) {
            return None; // swapped between the look and the opening
        }
        let mut head = Vec::new();
        (&mut file).take(HEAD as u64).read_to_end(&mut head).ok()?;
        let text = if head.starts_with(b"%PDF-") {
            file.seek(SeekFrom::Start(0)).ok()?;
            (now.len() <= DOC_MAX).then(|| self.pdf(file))??
        } else if head.starts_with(b"PK\x03\x04") {
            (now.len() <= DOC_MAX).then(|| office(&mut file, now.len()))??
        } else {
            let text = (now.len() <= TEXT_MAX).then(|| plain(&head))??;
            let start = text.trim_start().to_ascii_lowercase();
            if start.starts_with("<!doctype html") || start.starts_with("<html") { html(text) } else { text.to_string() }
        };
        excerpt(&head, &text)
    }

    fn pdf(&self, file: fs::File) -> Option<String> {
        // the already opened file is its input, so no name of it ever reaches a command line
        let mut child = Command::new(&self.pdftotext)
            .args(["-q", "-l", "2", "-enc", "UTF-8", "-nopgbrk", "-", "-"])
            .stdin(file)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let out = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = out.take(HEAD as u64).read_to_end(&mut text);
            text
        });
        let until = Instant::now() + PDF_TIME;
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Some(String::from_utf8_lossy(&reader.join().ok()?).into_owned())
    }

    /// Excerpts of a few files of one folder. `files`: the sources of each of its files.
    pub(crate) fn folder(&self, files: &[&[String]]) -> Vec<Excerpt> {
        let until = Instant::now() + FOLDER_TIME;
        let (mut out, mut used) = (Vec::new(), 0);
        for src in self.candidates(files) {
            if out.len() == FILES_PER_QUESTION || PER_QUESTION - used < 40 || Instant::now() >= until {
                break;
            }
            let Some(mut text) = self.read(src) else { continue };
            cut(&mut text, PER_QUESTION - used);
            used += written(&text);
            let name = crate::bundle::clean(src.rsplit('/').next().unwrap_or(""), 60);
            out.push(Excerpt { name, text });
        }
        out
    }

    /// The files `folder` would try: allowed ones, one of each extension in turn so one kind does not crowd out the rest.
    pub(crate) fn candidates<'a>(&self, files: &[&'a [String]]) -> Vec<&'a str> {
        let mut by_ext: std::collections::BTreeMap<String, Vec<&str>> = Default::default();
        for src in files.iter().filter(|s| self.all_allowed(s)).filter_map(|s| s.first()) {
            let ext = src.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map(|x| x.1.to_lowercase()).unwrap_or_default();
            by_ext.entry(ext).or_default().push(src);
        }
        by_ext.values_mut().for_each(|v| v.sort_unstable());
        let mut out = Vec::new();
        for i in 0..TRIES {
            out.extend(by_ext.values().filter_map(|v| v.get(i)));
            if out.len() >= TRIES {
                break;
            }
        }
        out.truncate(TRIES);
        out
    }
}

/// The text of a text file, or nothing when it is not one: no zero bytes, valid UTF-8 (the last letter may be cut off),
/// hardly any control characters.
fn plain(head: &[u8]) -> Option<&str> {
    let text = match std::str::from_utf8(head) {
        Ok(t) => t,
        Err(e) if e.error_len().is_none() && head.len() == HEAD => std::str::from_utf8(&head[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    let odd = text.chars().filter(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\x0c' | '\x1b')).count();
    (!text.contains('\0') && odd * 50 <= text.len()).then(|| text.trim_start_matches('\u{FEFF}'))
}

/// Does the text give a password, recovery code or PIN in words?
pub(crate) fn says_password(text: &str) -> bool {
    static PASSWORD: OnceLock<regex::Regex> = OnceLock::new();
    let password = PASSWORD.get_or_init(|| {
        // a PIN is digits: `pin = 13` in a program is a wire, not a secret
        regex::Regex::new(r"(?i)(?:pass(?:word|wd|phrase|code)|\bpwd\b|recovery (?:code|key|phrase)s?|backup codes?|seed phrase)\s*(?:is\b|[:=])\s*\S|\bpin(?: code| number)?\s*(?:is\b|[:=])\s*\d{4}").expect("the rule compiles")
    });
    password.is_match(text)
}

/// What is taken from `head`/`text`: nothing at all if anything looks like a secret, else its cleaned beginning.
fn excerpt(head: &[u8], text: &str) -> Option<String> {
    let text: String = text.chars().take(HEAD).collect();
    let mut clean = crate::bundle::clean(&text, PER_FILE);
    // the scanner reads by lines, and joining the lines can hide or make a match: both forms are checked, and all that was read
    if !secrets::scan(head).is_empty() || !secrets::scan(text.as_bytes()).is_empty() || !secrets::scan(clean.as_bytes()).is_empty() {
        return None;
    }
    if says_password(&text) || says_password(&clean) {
        return None;
    }
    cut(&mut clean, PER_FILE);
    (clean.chars().count() >= 8).then_some(clean)
}

/// How long `s` is inside a JSON string (quotes and backslashes are written twice).
fn written(s: &str) -> usize {
    s.len() + s.bytes().filter(|b| matches!(b, b'"' | b'\\')).count()
}

fn cut(s: &mut String, max: usize) {
    while written(s) > max {
        s.pop();
    }
}

/// A web page without its code and tags.
fn html(text: &str) -> String {
    static CODE: OnceLock<regex::Regex> = OnceLock::new();
    let code = CODE.get_or_init(|| regex::Regex::new(r"(?is)<script\b.*?(</script>|$)|<style\b.*?(</style>|$)").expect("the rule compiles"));
    tagless(&code.replace_all(text, " "))
}

/// The words between the tags of XML (or HTML). The ends of paragraphs, cells and lines become spaces; other tags join,
/// because an office program splits one word into several runs.
fn tagless(xml: &str) -> String {
    const BREAKS: [&str; 13] = ["/w:p", "/text:p", "/text:h", "/a:p", "/si", "w:tab/", "w:br/", "text:s/", "text:tab/", "/table:table-cell", "/p", "br", "/title"];
    let mut out = String::new();
    let mut rest = xml;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let Some(end) = rest[at..].find('>') else {
            rest = "";
            break;
        };
        let tag = &rest[at + 1..at + end];
        if BREAKS.iter().any(|b| tag.strip_prefix(b).is_some_and(|r| r.is_empty() || r.starts_with([' ', '/']))) {
            out.push(' ');
        }
        rest = &rest[at + end + 1..];
    }
    out.push_str(rest);
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&nbsp;", " ").replace("&amp;", "&")
}

/// The text of a Word, Excel, PowerPoint or OpenDocument file: a zip whose main part is XML. `None` for any other zip.
fn office(file: &mut fs::File, len: u64) -> Option<String> {
    const PARTS: [&[u8]; 4] = [b"word/document.xml", b"content.xml", b"xl/sharedStrings.xml", b"ppt/slides/slide1.xml"];
    let u16_at = |b: &[u8], i: usize| b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as usize);
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]) as u64);
    fn at(file: &mut fs::File, from: u64, n: usize) -> Option<Vec<u8>> {
        file.seek(SeekFrom::Start(from)).ok()?;
        let mut b = Vec::new();
        file.take(n as u64).read_to_end(&mut b).ok()?;
        Some(b)
    }
    // the end record is at the very end, after at most 64 KiB of comment
    let tail = at(file, len.saturating_sub(65_557), 65_557)?;
    let end = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let (size, start) = (u32_at(&tail, end + 12)? as usize, u32_at(&tail, end + 16)?);
    let list = at(file, start, size.min(ZIP_DIRECTORY_MAX))?;
    let mut found: Option<(usize, usize, usize, u64)> = None; // rank, method, packed size, where
    let mut i = 0;
    while list.get(i..i + 4) == Some(b"PK\x01\x02") {
        let (name_len, extra, comment) = (u16_at(&list, i + 28)?, u16_at(&list, i + 30)?, u16_at(&list, i + 32)?);
        let name = list.get(i + 46..i + 46 + name_len)?;
        let locked = u16_at(&list, i + 8)? & 1 != 0;
        if let Some(rank) = PARTS.iter().position(|p| *p == name).filter(|r| !locked && found.is_none_or(|f| *r < f.0)) {
            found = Some((rank, u16_at(&list, i + 10)?, u32_at(&list, i + 20)? as usize, u32_at(&list, i + 42)?));
        }
        i += 46 + name_len + extra + comment;
    }
    let (_, method, packed, head_at) = found?;
    let head = at(file, head_at, 30)?;
    if !head.starts_with(b"PK\x03\x04") {
        return None;
    }
    let data = at(file, head_at + 30 + (u16_at(&head, 26)? + u16_at(&head, 28)?) as u64, packed.min(ZIP_PART_MAX))?;
    let xml = match method {
        0 => data,
        8 => {
            let mut out = Vec::new();
            // a part cut short, or one that unpacks to far more than its share, still gives its beginning
            let _ = flate2::read::DeflateDecoder::new(&data[..]).take(UNZIPPED_MAX).read_to_end(&mut out);
            out
        }
        _ => return None,
    };
    Some(tagless(&String::from_utf8_lossy(&xml)))
}

#[cfg(test)]
#[path = "excerpt_tests.rs"]
pub(crate) mod tests;
