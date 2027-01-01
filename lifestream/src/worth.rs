//! What `files save` keeps, what it only writes down, and what it never sends. Read-only.
//!
//!  * **Never sent, encrypted or not** ([`never`]): sign-in stores and keyrings, browser profiles, SSH and GPG private
//!    key folders, Hestia's own data, what the person marked `sensitive = true`, and a name that is itself a secret.
//!  * **Sent only encrypted** ([`private_looking`], [`says_password`]): what looks like it holds a secret or something
//!    private, and AI chat transcripts ([`is_chat`]).
//!  * **Written down, not sent** ([`sort_out`]): what is easy to get again: program and game folders, game mods, and
//!    what a browser says it came from. What only the person has is kept even inside such a folder. When unsure, it is sent.

use crate::{appdata, coverage, deny, excerpt, push, saves, secrets};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const PRIVATE: &str = "a sign-in store, keyring, browser profile, private key folder or Hestia's own data";
pub(crate) const OWN: &str = "private by your own rule";
/// Where `restore` puts the chats, apart from the folders they were in.
pub(crate) const CHATS_DIR: &str = "Restored AI chats";

// ---- never, and only encrypted -----------------------------------------------------------------------------------

/// Files that are a program's saved sign-in, wherever they are.
const STORE_NAMES: &[&str] = &[
    ".netrc", "_netrc", ".git-credentials", ".pgpass", ".my.cnf", ".xauthority", ".iceauthority", ".vault-token",
    "logins.json", "key3.db", "key4.db", "cookies.sqlite", "login data", ".claude.json", ".credentials.json", "oauth_creds.json",
];

/// Why the file at `rel` (from the home folder) is never sent. `mine` is what the person marked sensitive.
pub(crate) fn never(rel: &str, mine: &[String]) -> Option<&'static str> {
    if coverage::covered_by(mine, rel) {
        return Some(OWN);
    }
    let lower = rel.to_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    // a private folder counts wherever it sits, not only at the top of the home folder
    let private_folder = (0..parts.len()).any(|i| {
        let tail = parts[i..].join("/");
        deny::SENSITIVE_DIRS.iter().any(|(d, _)| tail.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/') || (d.ends_with("credentials") && r.starts_with('.'))))
    });
    let assistant_sign_in = name == "auth.json" && parts.iter().any(|p| matches!(*p, ".codex" | ".gemini" | ".claude"));
    // what signs a launcher or store in, wherever a copy of it lies
    let launcher_sign_in = matches!(name, "loginusers.vdf" | "localconfig.vdf" | "launcher_accounts.json" | "launcher_msa_credentials.bin")
        || (name.strip_prefix("ssfn").is_some_and(|n| n.len() > 8 && n.bytes().all(|b| b.is_ascii_digit())))
        || (name == "config.vdf" && parts.iter().any(|p| p.contains("steam")));
    if private_folder || assistant_sign_in || launcher_sign_in || STORE_NAMES.contains(&name) {
        return Some(PRIVATE);
    }
    // names are sent too
    (!secrets::scan(rel.as_bytes()).is_empty()).then_some(push::SECRET)
}

/// Words that make a document private enough not to lie readable in the repository.
const PRIVATE_WORDS: &[&str] = &[
    "credential", "credentials", "passwd", "passphrase", "passcode", "recovery", "wallet", "mnemonic", "apikey", "2fa", "otp", "pin", "pins",
    "passport", "ssn", "tax", "taxes", "payslip", "paystub", "salary", "bank", "medical", "diagnosis", "prescription", "insurance",
    "diary", "private", "confidential", "personal",
];

/// Does the name say what is in it should only ever leave encrypted?
pub(crate) fn private_looking(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if crate::looks_secret(name) {
        return true;
    }
    // a source file is named for what it handles (`tokenizer.py`): its contents are read instead
    !secrets::is_code(rel) && (deny::private_place(rel) || rel.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| PRIVATE_WORDS.contains(&w)))
}

/// Does the text of a document give a password, recovery code or PIN in words?
pub(crate) fn says_password(rel: &str, head: &[u8]) -> bool {
    !secrets::is_code(rel) && excerpt::says_password(&String::from_utf8_lossy(head))
}

// ---- AI chats ----------------------------------------------------------------------------------------------------

/// Is this a chat transcript? By where it is and what it is called, or by what it starts with.
pub(crate) fn is_chat(rel: &str, head: &[u8]) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_lowercase();
    let text = name.starts_with(".aider") || [".jsonl", ".json", ".md", ".txt"].iter().any(|e| name.ends_with(e));
    (text && push::transcript_path(rel)) || push::transcript_content(name.ends_with(".jsonl"), head)
}

/// The transcripts and typing history the assistants keep in hidden folders of the home folder: nothing else of theirs
/// (their sign-ins and settings hold tokens). Returns (files, folders that could not be read).
pub(crate) fn assistant_chats(home: &Path, mine: &[String]) -> (Vec<String>, Vec<String>) {
    // Claude Code names a project's folder of transcripts after its path, with `-` for what is not a letter or digit
    let spelled = |p: &str| p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>();
    let private: Vec<String> = mine.iter().map(|m| spelled(&format!("{}/{m}", home.display()))).collect();
    let hidden = |rel: &str| {
        rel.strip_prefix(".claude/projects/").and_then(|r| r.split('/').next()).is_some_and(|d| private.iter().any(|p| d == p || d.strip_prefix(p.as_str()).is_some_and(|r| r.starts_with('-'))))
    };
    type Wanted = fn(&str) -> bool;
    let jsonl: Wanted = |rel| rel.ends_with(".jsonl");
    let session: Wanted = |rel| rel.ends_with(".jsonl") || rel.ends_with(".json");
    let written: Wanted = |rel| [".jsonl", ".json", ".md", ".txt"].iter().any(|e| rel.ends_with(e));
    let gemini: Wanted = |rel| {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        (rel.contains("/chats/") && (name.ends_with(".json") || name.ends_with(".jsonl"))) || name == "logs.json" || (name.starts_with("checkpoint") && name.ends_with(".json"))
    };
    let places: &[(&str, Wanted)] = &[
        (".claude/projects", jsonl), (".claude/transcripts", written), (".claude/history.jsonl", jsonl),
        (".codex/sessions", session), (".codex/archived_sessions", session), (".codex/history.jsonl", jsonl), (".codex/history.json", session),
        (".gemini/tmp", gemini),
    ];
    let (mut found, mut unread) = (Vec::new(), BTreeSet::new());
    let dev = fs::metadata(home).map(|m| m.dev()).unwrap_or(0);
    for (place, wanted) in places {
        // a link on the way there is not followed
        let linked = Path::new(place).ancestors().filter(|a| !a.as_os_str().is_empty()).find(|a| fs::symlink_metadata(home.join(a)).is_ok_and(|m| m.is_symlink()));
        if let Some(link) = linked {
            unread.insert(link.to_string_lossy().into_owned());
            continue;
        }
        let mut stack = vec![(place.to_string(), 0)];
        while let Some((rel, depth)) = stack.pop() {
            let Ok(meta) = fs::symlink_metadata(home.join(&rel)) else { continue };
            if meta.dev() != dev || never(&rel, mine).is_some_and(|why| why != push::SECRET) || hidden(&rel) {
                continue;
            }
            if meta.is_file() {
                if wanted(&rel) {
                    found.push(rel);
                }
            } else if meta.is_dir() && depth < 8 {
                match fs::read_dir(home.join(&rel)) {
                    Ok(read) => stack.extend(read.flatten().filter_map(|e| e.file_name().into_string().ok()).map(|n| (format!("{rel}/{n}"), depth + 1))),
                    Err(_) => {
                        unread.insert(rel);
                    }
                }
            }
        }
    }
    found.sort();
    (found, unread.into_iter().collect())
}

// ---- what is easy to get again -----------------------------------------------------------------------------------

/// Something not sent because it can be got again.
#[derive(Debug, Clone)]
pub(crate) struct Left {
    pub bytes: u64,
    pub how: String,
}

/// Files that are part of a program or a game, not something a person wrote.
const PROGRAM: &[&str] = &[
    "exe", "dll", "so", "node", "jar", "msi", "cab", "lib", "a", "pyc", "pyd", "asar", "pak", "dat", "bin", "assets", "ress", "resource",
    "bank", "bundle", "ucas", "utoc", "bsa", "ba2", "esm", "bdt", "bnd", "dcx", "vpk", "wad", "arc", "forge", "big", "rpf", "archive",
    "pck", "rpa", "cpk", "pk3", "pk4", "xnb", "bik", "bk2", "fsb", "wem", "usm",
];
/// Real programs: never taken for something the person's use of them wrote.
const CODE_OF_A_PROGRAM: &[&str] = &["exe", "dll", "so", "node", "jar", "msi", "cab"];
/// What game mods are made of.
const MOD: &[&str] = &["pak", "esp", "esm", "esl", "bsa", "ba2", "dll", "jar", "ucas", "utoc", "asi", "archive", "vpk", "scs", "package", "ts4script", "zip", "7z", "rar", "dds", "nif", "hkx"];
/// Data only a game reads: what a downloaded mod or game-data package is made of.
const GAME_DATA: &[&str] = &[
    "dcx", "fsb", "fev", "bnd", "bdt", "bhd", "flver", "tpf", "hkx", "emevd", "msb", "gfx", "pak", "ucas", "utoc", "uasset", "uexp", "ba2", "bsa",
    "esp", "esm", "esl", "nif", "dds", "vpk", "forge", "bundle", "assets", "ress", "resource", "arc", "pck", "rpa", "cpk", "pk3", "pk4", "xnb", "wem",
    "bik", "bk2", "usm", "rpf", "wad", "big", "asi", "package", "ts4script", "scs",
];
/// Saved games.
const SAVE_EXT: &[&str] = &["sav", "save", "sl2", "ess", "fos", "rpgsave", "rvdata2", "srm", "state", "savegame", "gci", "mcr", "mcd", "ps2", "dsv", "sgm"];
/// Folders whose contents the person made by playing or using.
const THEIR_FOLDERS: &[&str] = &["screenshots", "recordings", "captures", "userdata", "profile", "profiles", "replays", "backups"];
/// Documents, design files and camera pictures: the person's work wherever it lies.
const WORK: &[&str] = &[
    "doc", "docx", "odt", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "psd", "xcf", "kra", "blend", "kicad_pro", "kicad_pcb", "kicad_sch",
    "sch", "brd", "step", "stp", "stl", "3mf", "f3d", "f3z", "fcstd", "dwg", "dxf", "scad", "ai", "indd", "aup3", "kdenlive", "prproj",
    "aep", "sldprt", "sldasm", "cr2", "cr3", "nef", "arw", "dng", "orf", "rw2", "raf", "heic",
];
const MEDIA: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "mp4", "mkv", "mov", "avi", "webm", "wav", "mp3", "ogg", "flac", "m4a"];
/// What a browser fetched and can fetch again. Pictures, videos, sound and documents are not here: they are kept.
const FETCHABLE: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "tgz", "xz", "bz2", "zst", "exe", "msi", "run", "jar", "bin", "apk", "dmg", "pkg", "msix", "flatpak",
    "deb", "rpm", "appimage", "iso", "img", "pak", "bsa", "ba2", "esp", "esm", "esl", "vpk", "wbfs", "rvz", "nds", "3ds", "cia", "gba",
    "gbc", "gb", "sfc", "smc", "nes", "z64", "n64", "chd", "cso", "gguf", "safetensors", "ckpt", "pt", "onnx", "dll", "so", "whl", "vsix",
];
/// Where a person's own things are downloaded from: what came from there may be the only copy they can reach.
const THEIR_HOSTS: &[&str] = &[
    "drive.google.com", "mail.google.com", "docs.google.com", "photos.google.com", "takeout.google.com", "googleusercontent.com",
    "dropbox.com", "dropboxusercontent.com", "onedrive.live.com", "sharepoint.com", "1drv.com", "icloud.com", "icloud-content.com",
    "box.com", "boxcloud.com", "wetransfer.com", "proton.me", "mega.nz", "outlook.com", "outlook.live.com", "office.com",
    "office365.com", "discordapp.com", "discordapp.net", "slack.com", "localhost", "local", "lan",
];
/// An archive named for what the person keeps is kept.
const THEIR_ARCHIVES: &[&str] = &["backup", "photo", "picture", "export", "takeout", "save", "recording", "video", "document", "dump", "sql", "data", "report", "invoice", "statement", "scan", "project"];
/// What a virtual environment puts in its folder; anything else there is the person's.
const ENVIRONMENT: &[&str] = &["lib", "lib64", "libexec", "include", "share", "scripts", "bin", "sbin", "pkgs", "conda-meta", "envs", "ssl"];
/// Sources that are compiled: a folder holding them is someone's work, whatever was built beside them.
const SOURCES: &[&str] = &["c", "cc", "cpp", "cxx", "rs", "go", "java", "kt", "swift", "cs", "ino", "f90", "zig"];
const BUILD_FILES: &[&str] = &["cargo.toml", "cmakelists.txt", "makefile", "meson.build", "setup.py", "pyproject.toml", "go.mod", "build.gradle", "pom.xml", "project.godot"];
/// Unpacked archives bear one of these.
const ARCHIVE_ENDS: &[&str] = &[".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst", ".tgz", ".zip", ".7z", ".rar", ".tar"];
const NEWER: i64 = 24 * 60 * 60;
const BIG: u64 = 64 << 20;

#[derive(Clone, Copy)]
struct Info {
    size: u64,
    mtime: i64,
    exec: bool,
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

fn last(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn elf(home: &Path, rel: &str) -> bool {
    let mut head = [0u8; 4];
    fs::File::open(home.join(rel)).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == *b"\x7fELF"
}

/// What only the person has, though it lies in a program's folder. `inside` is the path from that folder, `installed`
/// when its programs were put there (0 when unknown).
fn theirs(inside: &str, i: Info, installed: i64) -> bool {
    let lower = inside.to_lowercase();
    let name = last(&lower);
    let e = ext(name);
    let in_their_folder = lower.rsplit_once('/').is_some_and(|(dirs, _)| dirs.split('/').any(|d| d.contains("save") || THEIR_FOLDERS.contains(&d)));
    let camera = ["img_", "dsc", "vid_", "mvi_", "pxl_", "gopr", "screenshot", "screen recording"].iter().any(|p| name.starts_with(p)) && MEDIA.contains(&e.as_str())
        || name.len() > 16 && name.as_bytes()[..4].iter().all(u8::is_ascii_digit) && name.as_bytes()[4] == b'-' && MEDIA.contains(&e.as_str());
    let named_save = name.contains("save") && !CODE_OF_A_PROGRAM.contains(&e.as_str());
    // written after the program was installed: by playing it, or by the person
    let written_since = installed > 0 && i.mtime > installed + NEWER && !CODE_OF_A_PROGRAM.contains(&e.as_str()) && (i.size < BIG || MEDIA.contains(&e.as_str()));
    SAVE_EXT.contains(&e.as_str()) || WORK.contains(&e.as_str()) || in_their_folder || camera || named_save || written_since
}

/// One folder of the loose files: the files right in it, and the folders.
#[derive(Default)]
struct Dir<'a> {
    files: Vec<&'a str>,
    folders: BTreeSet<&'a str>,
}

/// Someone's own project has sources, a build file or a project file. `names` are the files right in the folder.
fn project(names: &[String], folders: &[&str]) -> bool {
    names.iter().any(|n| {
        let e = ext(n);
        BUILD_FILES.contains(&n.as_str()) || SOURCES.contains(&e.as_str()) || ["sln", "csproj", "vcxproj", "uproject", "kicad_pro"].contains(&e.as_str())
    }) || (names.iter().any(|n| n == "package.json") && !names.iter().any(|n| n == "nw.dll"))
        || folders.iter().any(|f| f.eq_ignore_ascii_case("ProjectSettings"))
}

/// Is the folder, or its `src`, a project of the person's?
pub(crate) fn own_project(home: &Path, dir: &str) -> bool {
    [dir.to_string(), format!("{dir}/src")].iter().any(|d| {
        let (mut names, mut folders) = (Vec::new(), Vec::new());
        for e in fs::read_dir(home.join(d)).into_iter().flatten().flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            match e.file_type().is_ok_and(|t| t.is_dir()) {
                true => folders.push(name),
                false => names.push(name.to_ascii_lowercase()),
            }
        }
        project(&names, &folders.iter().map(String::as_str).collect::<Vec<_>>())
    })
}

/// Name and size of each file in an archive, as `tar` or `unzip` lists them: with and without the top folder. None: not
/// one that can be listed, so what lies beside it is kept.
fn archive_entries(path: &Path) -> Option<HashSet<(String, u64)>> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let zip = lower.ends_with(".zip");
    let mut c = Command::new(if zip { "unzip" } else { "tar" });
    if zip {
        c.arg("-l");
    } else if ARCHIVE_ENDS.iter().any(|e| e.contains("tar") && lower.ends_with(e)) || lower.ends_with(".tgz") {
        c.args(["--quoting-style=literal", "--numeric-owner", "-tvf"]);
    } else {
        return None;
    }
    let o = c.arg(path).env("LC_ALL", "C.UTF-8").stdin(std::process::Stdio::null()).output().ok().filter(|o| o.status.success())?;
    Some(listed(&String::from_utf8_lossy(&o.stdout), zip))
}

/// What `unzip -l` or `tar -tv` printed.
fn listed(said: &str, zip: bool) -> HashSet<(String, u64)> {
    let mut out = HashSet::new();
    for line in said.lines() {
        // zip: size date time name; tar: mode owner size date time name
        let (before, size_at) = if zip { (3, 0) } else { (5, 2) };
        if !zip && !line.starts_with('-') {
            continue;
        }
        let (mut fields, mut rest) = (Vec::new(), line);
        while fields.len() < before {
            let Some((field, after)) = rest.trim_start().split_once(' ') else { break };
            fields.push(field);
            rest = after;
        }
        // a date has dashes; the line of totals does not
        if fields.len() < before || !fields[before - 2].contains('-') {
            continue;
        }
        let Ok(size) = fields[size_at].parse::<u64>() else { continue };
        let name = rest.trim_start().trim_start_matches("./");
        out.insert((name.to_string(), size));
        if let Some((_, inner)) = name.split_once('/') {
            out.insert((inner.to_string(), size));
        }
    }
    out
}

/// A folder left out: how to get it again, when its programs were put there (0: unknown), and whether only what a virtual
/// environment puts there goes.
struct Found {
    how: String,
    installed: i64,
    environment: bool,
}

/// Is `dir` the folder of an installed or unpacked program or game?
fn program_folder(home: &Path, dir: &str, d: &Dir, under: &[(&str, Info)], all: &BTreeMap<String, Info>) -> Option<Found> {
    let names: Vec<String> = d.files.iter().map(|f| last(f).to_ascii_lowercase()).collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    let has_ext = |e: &str| names.iter().any(|x| ext(x) == e);
    let folder = |n: &str| d.folders.iter().any(|f| f.eq_ignore_ascii_case(n));
    let shared_library = |n: &str| n.ends_with(".so") || n.contains(".so.");
    let lib_folder = under.iter().any(|(r, _)| r[dir.len() + 1..].starts_with("lib") && shared_library(last(r)));
    let linux = (names.iter().any(|n| shared_library(n)) || lib_folder) && d.files.iter().any(|f| all.get(*f).is_some_and(|i| i.exec) && elf(home, f));
    let environment = has("pyvenv.cfg") || folder("conda-meta");
    let marked = environment
        || names.iter().any(|n| (n.starts_with("unins") || n.starts_with("uninstall") || n.starts_with("unitycrashhandler")) && n.ends_with(".exe"))
        || has("unityplayer.dll") || has("unityplayer.so") || has("apprun")
        || (has_ext("exe") && has_ext("dll"))
        || all.contains_key(&format!("{dir}/resources/app.asar"))
        || linux;
    if !marked {
        return None;
    }
    // mostly binaries, installers and game data, else it is a folder that only happens to hold a program
    let program = |r: &str, i: &Info| {
        let n = last(r).to_ascii_lowercase();
        PROGRAM.contains(&ext(&n).as_str()) || shared_library(&n) || (i.exec && elf(home, r))
    };
    let total: u64 = under.iter().map(|(_, i)| i.size).sum();
    let programs: u64 = under.iter().filter(|(r, i)| program(r, i)).map(|(_, i)| i.size).sum();
    if !environment && programs < total.div_ceil(2) {
        return None;
    }
    let installed = d.files.iter().filter(|f| CODE_OF_A_PROGRAM.contains(&ext(last(f)).as_str()) || names.iter().any(|n| shared_library(n) && last(f).eq_ignore_ascii_case(n))).filter_map(|f| all.get(*f)).map(|i| i.mtime).max().unwrap_or(0);
    Some(Found { how: format!("A program or game folder: install or download {} again", last(dir)), installed, environment })
}

/// The address without sign-in, question or fragment: what is needed to fetch it, and nothing that lets one in.
fn clean_url(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit('@').next().unwrap_or(host);
    let full = format!("{scheme}://{host}/{path}");
    Some(if secrets::scan(full.as_bytes()).is_empty() && !full.chars().any(char::is_control) { full } else { format!("{scheme}://{host}/") })
}

/// Is that where people keep their own things, or a computer of their own?
fn their_host(url: &str) -> bool {
    let host = url.split("://").nth(1).and_then(|r| r.split(['/', ':']).next()).unwrap_or("").to_ascii_lowercase();
    THEIR_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}"))) || host.starts_with("192.168.") || host.starts_with("10.") || host.starts_with("127.") || !host.contains('.')
}

fn xattr(path: &Path, name: &std::ffi::CStr) -> Option<String> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut buf = [0u8; 4096];
    // SAFETY: both names end in a zero byte and the buffer's true length is given
    let n = unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
    let n = usize::try_from(n).ok()?;
    std::str::from_utf8(&buf[..n]).ok().map(str::to_string)
}

/// What `gio info` says each file was downloaded from (Firefox records it there).
fn gio_addresses(said: &str) -> HashMap<String, String> {
    let (mut out, mut path) = (HashMap::new(), None);
    for line in said.lines() {
        if let Some(p) = line.strip_prefix("local path: ") {
            path = Some(p.to_string());
        } else if let (Some(p), Some(url)) = (&path, line.trim().strip_prefix("metadata::download-uri: ")) {
            out.insert(p.clone(), url.to_string());
        }
    }
    out
}

/// Where the browser says each of these files came from, when it says.
pub(crate) fn source_addresses(home: &Path, rels: &[&str]) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = rels.iter().filter_map(|r| Some((r.to_string(), clean_url(&xattr(&home.join(r), c"user.xdg.origin.url")?)?))).collect();
    // gio keeps its notes per user, so it is only asked about the user's own home folder
    let own = std::env::var_os("HOME").and_then(|h| fs::canonicalize(h).ok()).is_some_and(|h| h == home);
    let rest: Vec<&str> = rels.iter().copied().filter(|r| !out.contains_key(*r)).collect();
    if !own {
        return out;
    }
    for chunk in rest.chunks(200) {
        let Ok(o) = Command::new("gio").args(["info", "-a", "metadata::download-uri", "--"]).args(chunk.iter().map(|r| home.join(r))).env("LC_ALL", "C.UTF-8").output() else { break };
        for (path, url) in gio_addresses(&String::from_utf8_lossy(&o.stdout)) {
            if let (Ok(rel), Some(url)) = (Path::new(&path).strip_prefix(home), clean_url(&url)) {
                out.insert(rel.to_string_lossy().into_owned(), url);
            }
        }
    }
    out
}

/// Is a single file something a browser fetched and can fetch again?
pub(crate) fn fetched(rel: &str, url: &str) -> bool {
    let name = last(rel).to_ascii_lowercase();
    let e = ext(&name);
    let archive = ARCHIVE_ENDS.iter().any(|a| name.ends_with(a));
    (FETCHABLE.contains(&e.as_str()) || archive) && !their_host(url) && !(archive && THEIR_ARCHIVES.iter().any(|w| name.contains(w)))
}

/// The folder browsers save into.
fn downloads(home: &Path) -> PathBuf {
    let set = fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let named = set.lines().filter_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR=")).filter_map(|v| v.trim_matches('"').strip_prefix("$HOME/")).next_back();
    home.join(named.map(|n| n.trim_end_matches('/')).filter(|n| !n.is_empty()).unwrap_or("Downloads"))
}

/// Is this a downloaded mod or package of game data: several data files only a game reads, making up most of it, and no
/// work of the person's among them?
fn game_data(files: &[(&str, Info)]) -> bool {
    let data: Vec<u64> = files.iter().filter(|(r, _)| GAME_DATA.contains(&ext(last(r)).as_str())).map(|(_, i)| i.size).collect();
    let total: u64 = files.iter().map(|(_, i)| i.size).sum();
    data.len() >= 3 && total > 0 && data.iter().sum::<u64>() >= total / 5 * 4 && !files.iter().any(|(r, _)| WORK.contains(&ext(last(r)).as_str()) || SOURCES.contains(&ext(last(r)).as_str()))
}

/// Take out of the loose files (paths from the home folder) what is easy to get again. `keep` is what the person said to
/// save anyway. Returns what stays, and what was taken out: by folder or file, its size and how to get it back.
pub(crate) fn sort_out(home: &Path, loose: Vec<String>, keep: &dyn Fn(&str) -> bool) -> (Vec<String>, BTreeMap<String, Left>) {
    let all: BTreeMap<String, Info> = loose.into_iter().filter_map(|r| {
        let m = fs::symlink_metadata(home.join(&r)).ok().filter(|m| m.is_file())?;
        Some((r, Info { size: m.len(), mtime: m.mtime(), exec: m.mode() & 0o111 != 0 }))
    }).collect();
    let mut dirs: BTreeMap<&str, Dir> = BTreeMap::new();
    for rel in all.keys() {
        let Some((mut dir, _)) = rel.rsplit_once('/') else { continue };
        dirs.entry(dir).or_default().files.push(rel);
        while let Some((up, name)) = dir.rsplit_once('/') {
            dirs.entry(up).or_default().folders.insert(name);
            dir = up;
        }
        dirs.entry(dir).or_default();
    }
    // the person's own folders are never taken for a program, whatever was dropped into them
    let person: BTreeSet<String> = appdata::user_dirs(home).iter().filter_map(|p| p.strip_prefix(home).ok()).filter_map(|p| p.to_str().map(str::to_string)).collect();
    let under = |dir: &str| -> Vec<(&str, Info)> {
        all.range(format!("{dir}/")..).take_while(|(r, _)| r.strip_prefix(dir).is_some_and(|x| x.starts_with('/'))).map(|(r, i)| (r.as_str(), *i)).collect()
    };

    let downloaded = downloads(home).strip_prefix(home).ok().and_then(|p| p.to_str()).map(|p| format!("{p}/"));

    let mut left: BTreeMap<String, Left> = BTreeMap::new();
    let mut gone: BTreeSet<&str> = BTreeSet::new();
    let mut roots: Vec<&str> = Vec::new();
    for (dir, d) in &dirs {
        if person.contains(*dir) || roots.iter().any(|r| dir.strip_prefix(r).is_some_and(|x| x.starts_with('/'))) {
            continue;
        }
        // nothing inside a project of the person's is taken for someone else's program
        let lower = dir.to_ascii_lowercase();
        let in_project = !lower.contains("drive_c/") && std::iter::successors(Some(*dir), |d| d.rsplit_once('/').map(|(up, _)| up)).filter(|a| !person.contains(*a)).any(|a| {
            [a.to_string(), format!("{a}/src")].iter().any(|x| dirs.get(x.as_str()).is_some_and(|d| project(&d.files.iter().map(|f| last(f).to_ascii_lowercase()).collect::<Vec<_>>(), &d.folders.iter().copied().collect::<Vec<_>>())))
        });
        if in_project {
            continue;
        }
        let files = under(dir);
        let windows = lower.ends_with("drive_c/windows");
        let installed_there = lower.ends_with("drive_c/program files") || lower.ends_with("drive_c/program files (x86)");
        let mods = matches!(last(&lower), "mods" | "~mods" | "mod") && {
            let total: u64 = files.iter().map(|(_, i)| i.size).sum();
            total > 0 && files.iter().filter(|(r, _)| MOD.contains(&ext(last(r)).as_str())).map(|(_, i)| i.size).sum::<u64>() >= total / 5 * 4
        };
        let whole = |how: &str| Some(Found { how: how.to_string(), installed: 0, environment: false });
        let found = if windows {
            whole("Windows files that Wine or Proton makes again")
        } else if installed_there {
            whole("Windows programs installed under Wine or Proton: install them again")
        } else if mods {
            whole("Game mods: download them again")
        } else if downloaded.as_ref().is_some_and(|d| dir.starts_with(d.as_str())) && game_data(&files) {
            whole(&format!("A downloaded mod or game data: download {} again", last(dir)))
        } else {
            program_folder(home, dir, d, &files, &all).or_else(|| {
                // a download of a repository's files, never touched since: every file bears the same time
                let zip = (last(dir).ends_with("-main") || last(dir).ends_with("-master")) && files.len() > 1 && files.windows(2).all(|w| w[0].1.mtime == w[1].1.mtime);
                zip.then(|| Found { how: format!("An unpacked download of source code: download {} again", last(dir)), installed: 0, environment: false })
            })
        };
        let Some(Found { how, installed, environment }) = found else { continue };
        roots.push(dir);
        for (rel, i) in files {
            let inside = &rel[dir.len() + 1..];
            let made_by_it = !environment || inside.split_once('/').is_some_and(|(top, _)| ENVIRONMENT.contains(&top.to_ascii_lowercase().as_str()));
            if made_by_it && !keep(rel) && !theirs(inside, i, installed) {
                gone.insert(rel);
                let e = left.entry(dir.to_string()).or_insert_with(|| Left { bytes: 0, how: how.clone() });
                e.bytes += i.size;
            }
        }
    }

    // single files the browser says where it got
    let candidates: Vec<&str> = all.keys().map(String::as_str).filter(|r| {
        let n = last(r).to_ascii_lowercase();
        !gone.contains(r) && !keep(r) && (FETCHABLE.contains(&ext(&n).as_str()) || ARCHIVE_ENDS.iter().any(|a| n.ends_with(a)))
    }).collect();
    let addresses = source_addresses(home, &candidates);
    for rel in candidates {
        let how = match addresses.get(rel) {
            Some(url) if fetched(rel, url) => format!("Download it again from {url}"),
            // the browser says it came from where the person keeps their own things
            Some(_) => continue,
            None if release_archive(home, rel) => format!("A released tool: download {} again from its maker", last(rel)),
            None => continue,
        };
        let Some((key, i)) = all.get_key_value(rel) else { continue };
        gone.insert(key);
        left.insert(rel.to_string(), Left { bytes: i.size, how });
        // unpacked beside it: only files that are in it, by name and size, and not changed since
        let lower = rel.to_ascii_lowercase();
        let Some(end) = ARCHIVE_ENDS.iter().find(|a| lower.ends_with(**a)) else { continue };
        let dir = &rel[..rel.len() - end.len()];
        let beside = under(dir);
        let Some(entries) = (!beside.is_empty()).then(|| archive_entries(&home.join(rel))).flatten() else { continue };
        for (child, c) in beside {
            let inside = &child[dir.len() + 1..];
            if !gone.contains(child) && !keep(child) && c.mtime <= i.mtime && entries.contains(&(inside.to_string(), c.size)) && !theirs(inside, c, 0) {
                gone.insert(child);
                let e = left.entry(dir.to_string()).or_insert_with(|| Left { bytes: 0, how: format!("Unpacked from {}: download that again and unpack it", last(rel)) });
                e.bytes += c.size;
            }
        }
    }
    let kept = all.keys().filter(|r| !gone.contains(r.as_str())).cloned().collect();
    (kept, left)
}

/// Every plain file under `rel` (or `rel` itself), as paths from the home folder: no link is followed, no other drive is
/// entered, no repository's own data and nothing that is never sent is opened.
pub(crate) fn files_under(home: &Path, rel: &str, mine: &[String]) -> Vec<String> {
    let dev = fs::metadata(home).map(|m| m.dev()).unwrap_or(0);
    let (mut out, mut stack) = (Vec::new(), vec![(rel.to_string(), 0)]);
    while let Some((rel, depth)) = stack.pop() {
        let full = home.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&full) else { continue };
        if meta.dev() != dev || never(&rel, mine).is_some() {
            continue;
        }
        if meta.is_file() {
            out.push(rel);
        } else if meta.is_dir() && depth < 64 {
            let entries = fs::read_dir(&full).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok());
            stack.extend(entries.filter(|n| n != ".git").map(|n| (format!("{rel}/{n}"), depth + 1)));
        }
    }
    out.sort();
    out
}

/// So many files written within a few minutes of each other were installed or updated, not made by a person.
const AT_ONCE: usize = 50;
const MINUTES: i64 = 10 * 60;

/// Was a file written at `mtime` written together with many others? `all` is every time in its game's folder, sorted.
fn installed_with(all: &[i64], mtime: i64) -> bool {
    all.partition_point(|t| *t <= mtime.saturating_add(MINUTES)) - all.partition_point(|t| *t < mtime.saturating_sub(MINUTES)) >= AT_ONCE
}

/// In a folder of Steam's games (`steamapps/common` and its like): saved games, and what was clearly made by the person;
/// and the size of the rest. A game ships documents, design files and pictures of its own (skin templates, track data),
/// so those count only when they were not written along with the rest of the game.
pub(crate) fn theirs_in_games(home: &Path, dir: &str, mine: &[String], keep: &dyn Fn(&str) -> bool) -> (Vec<String>, u64) {
    let mut games: BTreeMap<String, Vec<(String, u64, i64)>> = BTreeMap::new();
    for rel in files_under(home, dir, mine) {
        let Ok(m) = fs::symlink_metadata(home.join(&rel)) else { continue };
        let inside = rel.strip_prefix(dir).unwrap_or(&rel).trim_start_matches('/');
        let game = inside.split('/').next().unwrap_or(inside).to_string();
        games.entry(game).or_default().push((rel, m.len(), m.mtime()));
    }
    let (mut kept, mut left) = (Vec::new(), 0);
    for files in games.into_values() {
        let mut times: Vec<i64> = files.iter().map(|(_, _, t)| *t).collect();
        times.sort_unstable();
        for (rel, size, mtime) in files {
            let inside = rel.strip_prefix(dir).unwrap_or(&rel).trim_start_matches('/').to_lowercase();
            let saved = saves::save_file(&inside) || inside.split('/').rev().skip(1).any(|d| saves::SAVE_DIRS.contains(&d));
            let made = || !installed_with(&times, mtime) && theirs(&inside, Info { size, mtime, exec: false }, 0);
            if keep(&rel) || saved || made() {
                kept.push(rel);
            } else {
                left += size;
            }
        }
    }
    kept.sort();
    (kept, left)
}

/// Tools whose releases their makers keep available.
const TOOLS: &[&str] = &[
    "ghidra", "openjdk", "jdk", "jre", "temurin", "ffdec", "jadx", "apktool", "dex2jar", "blender", "godot", "gradle", "apache-maven", "node", "go",
    "cmake", "ninja", "llvm", "clang", "android-studio", "platform-tools", "commandlinetools", "ideaic", "ideaiu", "pycharm", "clion", "rider",
    "webstorm", "eclipse", "arduino", "arduino-ide", "kicad", "freecad", "ffmpeg", "python", "ruby", "rust", "rustc", "zig", "julia", "dotnet-sdk",
    "swift", "flutter", "ge-proton", "wine", "mingw", "esp-idf", "openocd", "qemu", "firefox", "tor-browser", "wireshark", "nmap", "hashcat",
    "burpsuite", "binaryninja", "cutter", "rizin", "radare2", "x64dbg", "imhex", "autopsy", "sleuthkit", "scrcpy", "gimp", "inkscape", "audacity",
    "krita", "prusaslicer", "orcaslicer", "retroarch", "dolphin", "pcsx2", "rpcs3", "ppsspp",
];

/// Is this a released tool's archive, kept where downloads are kept: a well-known name with a version, or the `_PUBLIC_`
/// releases of Ghidra and its like?
fn release_archive(home: &Path, rel: &str) -> bool {
    let downloads = downloads(home);
    let folders = rel.rsplit_once('/').map_or("", |(f, _)| f);
    let kept_there = home.join(rel).starts_with(&downloads) || folders.split('/').any(|f| ["dl", "download", "downloads"].iter().any(|d| f.eq_ignore_ascii_case(d)));
    let name = last(rel).to_ascii_lowercase();
    let Some(stem) = ARCHIVE_ENDS.iter().find_map(|a| name.strip_suffix(a)) else { return false };
    // 1.2, 26.3.0: digits on both sides of a dot
    let versioned = stem.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b'.' && w[2].is_ascii_digit());
    let known = TOOLS.iter().any(|t| stem.strip_prefix(t).is_some_and(|r| !r.starts_with(|c: char| c.is_ascii_alphabetic())));
    kept_there && versioned && (known || stem.contains("_public")) && !THEIR_ARCHIVES.iter().any(|w| stem.contains(w))
}

/// In a folder left out as a whole (an unpacked release): what only the person has, and the size of the rest.
pub(crate) fn theirs_in(home: &Path, dir: &str, mine: &[String], keep: &dyn Fn(&str) -> bool) -> (Vec<String>, u64) {
    let (mut kept, mut left) = (Vec::new(), 0);
    for rel in files_under(home, dir, mine) {
        let Ok(m) = fs::symlink_metadata(home.join(&rel)) else { continue };
        let inside = rel.strip_prefix(dir).unwrap_or(&rel).trim_start_matches('/');
        if keep(&rel) || theirs(inside, Info { size: m.len(), mtime: m.mtime(), exec: false }, 0) {
            kept.push(rel);
        } else {
            left += m.len();
        }
    }
    (kept, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_stores_and_key_folders_are_never_sent_and_private_names_only_encrypted() {
        let mine = vec!["Documents/diary".to_string()];
        for p in [".ssh/id_ed25519", "code/app/.ssh/key", ".gnupg/x", "backup/.mozilla/firefox/p/logins.json", "old/key4.db", ".netrc", "p/.aws/credentials", ".cargo/credentials.toml",
                  "p/.codex/auth.json", ".local/share/keyrings/login.keyring", ".local/share/hestia/x", ".config/google-chrome/Default/x", "snap/firefox/common/x", "Documents/diary/today.txt"] {
            assert!(never(p, &mine).is_some(), "{p}");
        }
        for p in ["Documents/passwords.txt", "Documents/keys/site.pem", "code/app/.env", "Documents/vault.kdbx", "notes/api_token.json", "id_rsa", "Documents/tax return.pdf", "Documents/bank/june.pdf"] {
            assert!(never(p, &mine).is_none() && private_looking(p), "{p}");
        }
        for p in ["Documents/notes.txt", "code/tokenizer.py", "Pictures/syntax.png", "code/app/.sshconfig-help.md"] {
            assert!(never(p, &mine).is_none() && !private_looking(p), "{p}");
        }
    }

    #[test]
    fn only_addresses_a_person_could_not_lose_anything_to_are_left_out() {
        assert_eq!(clean_url("https://who:pw@example.com/a/tool.zip?sig=abc#x").as_deref(), Some("https://example.com/a/tool.zip"));
        assert_eq!(clean_url("file:///tmp/x"), None);
        assert!(fetched("Downloads/tool.zip", "https://example.com/tool.zip"));
        for (rel, url) in [
            ("Downloads/holiday.jpg", "https://example.com/holiday.jpg"),
            ("Downloads/contract.pdf", "https://example.com/contract.pdf"),
            ("Downloads/clip.mp4", "https://example.com/clip.mp4"),
            ("Downloads/takeout-01.zip", "https://example.com/takeout-01.zip"),
            ("Downloads/stuff.zip", "https://takeout-download.usercontent.googleusercontent.com/x"),
            ("Downloads/stuff.zip", "http://192.168.1.4/stuff.zip"),
            ("Downloads/model.stl", "https://example.com/model.stl"),
        ] {
            assert!(!fetched(rel, url), "{rel} from {url}");
        }
    }

    #[test]
    fn released_tools_in_a_download_folder_are_told_from_the_persons_own_archives() {
        let home = Path::new("/nowhere/home");
        for rel in ["dl/ghidra_11.0.3_PUBLIC_20240410.zip", "stuff/dl/OpenJDK17U-jdk_x64_linux_hotspot_17.0.9_9.tar.gz", "Downloads/ffdec_26.3.0.zip", "Downloads/go1.22.3.linux-amd64.tar.gz", "dl/SomeExtension_2.1_PUBLIC_20240101.zip"] {
            assert!(release_archive(home, rel), "{rel}");
        }
        for rel in [
            "Documents/ffdec_26.3.0.zip", "dl/ffdec.zip", "dl/my-app-1.0.0-linux-x86_64.tar.gz", "dl/gopher_1.2.zip", "dl/node_backup_2.1.zip",
            "dl/holiday 2024.06.01.zip", "dl/ffdec_26.3.0.txt",
        ] {
            assert!(!release_archive(home, rel), "{rel}");
        }
    }

    #[test]
    fn in_a_steam_game_only_saves_and_what_the_person_made_are_theirs() {
        let home = std::env::temp_dir().join(format!("hestia-game-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let game = "lib/steamapps/common/Racer";
        let installed = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 24 * 60 * 60);
        let put = |rel: String, shipped: bool| {
            let p = home.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "x").unwrap();
            if shipped {
                fs::File::options().write(true).open(&p).unwrap().set_modified(installed).unwrap();
            }
        };
        // what the game installed all at once, design files and pictures of its own among it
        for i in 0..60 {
            put(format!("{game}/content/tracks/t{i}/ai/fast_lane.ai"), true);
        }
        for f in ["sdk/dev/skin_template.psd", "content/replays/demo.rpl", "ui/save_icon.png", "userdata/default.ini"] {
            put(format!("{game}/{f}"), true);
        }
        // saves, however they are dated, and what was made since
        let theirs = ["Saves/career.dat", "content/quick.sav", "sdk/dev/my_skin.psd", "screenshots/lap.png", "content/replays/mine.rpl"];
        for (i, f) in theirs.iter().enumerate() {
            put(format!("{game}/{f}"), i < 2);
        }
        let (kept, left) = theirs_in_games(&home, "lib/steamapps/common", &[], &|_| false);
        let mut want: Vec<String> = theirs.iter().map(|f| format!("{game}/{f}")).collect();
        want.sort();
        assert_eq!((kept, left), (want, 64));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn what_unzip_and_tar_list_is_read() {
        let entry = |n: &str, s: u64| (n.to_string(), s);
        let zip = "Archive:  a.zip\n  Length      Date    Time    Name\n---------  ---------- -----   ----\n        6  2026-12-31 18:56   kit/one two.txt\n     1234  2026-12-31 18:56   kit/sub/b.bin\n---------                     -------\n     1240                     2 files\n";
        assert_eq!(listed(zip, true), HashSet::from([entry("kit/one two.txt", 6), entry("one two.txt", 6), entry("kit/sub/b.bin", 1234), entry("sub/b.bin", 1234)]));
        let tar = "drwxrwxr-x 1000/1000         0 2026-12-31 18:56 kit/\n-rw-rw-r-- 1000/1000         6 2026-12-31 18:56 kit/one two.txt\n";
        assert_eq!(listed(tar, false), HashSet::from([entry("kit/one two.txt", 6), entry("one two.txt", 6)]));
    }

    #[test]
    fn what_gio_says_is_read() {
        let said = "uri: file:///x/a.zip\nlocal path: /x/a.zip\nattributes:\n  metadata::download-uri: https://example.com/a.zip\nuri: file:///x/b\nlocal path: /x/b\nattributes:\n";
        assert_eq!(gio_addresses(said), HashMap::from([("/x/a.zip".to_string(), "https://example.com/a.zip".to_string())]));
    }
}
