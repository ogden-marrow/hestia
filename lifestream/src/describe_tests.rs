//! `describe`, on a stand-in drive in a temporary folder only.

use super::*;
use std::os::unix::fs::{symlink, PermissionsExt};

/// In every file's contents (not in a README's heading): it must never appear in any page.
const SENTINEL: &str = "SENTINEL-CONTENTS-7f3a";

fn put(base: &Path, rel: &str, content: &str) {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, format!("{content}{SENTINEL}\n")).unwrap();
}

fn big(base: &Path, rel: &str, len: u64) {
    let p = base.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::File::create(p).unwrap().set_len(len).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git").arg("-C").arg(dir).args(["-c", "user.email=t@example.invalid", "-c", "user.name=t", "-c", "commit.gpgsign=false"]).args(args).output().unwrap().status.success();
    assert!(ok, "git {args:?}");
}

/// A token shape, put together here so that no such line is in this file.
fn token() -> String {
    format!("ghp_{}", "a1B2c3D4".repeat(5))
}

/// A drive (the temporary folder) with one person's home folder on it.
struct Fake {
    t: PathBuf,
    home: PathBuf,
    repo: PathBuf,
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.t.join("root"), fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&self.t);
    }
}

fn fake() -> Fake {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let t = std::env::temp_dir().join(format!("ls-describe-{}-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = fs::remove_dir_all(&t);
    fs::create_dir_all(&t).unwrap();
    let t = t.canonicalize().unwrap();
    let home = t.join("home/me");
    let repo = home.join("Home");

    big(&t, "usr/share/data.bin", 3 << 20);
    put(&t, "var/log/syslog", "");
    put(&t, "tmp/scratch", "");
    put(&t, "proc/cpuinfo", "");
    put(&t, "opt/someapp/run", "");
    put(&t, "root/notes", "");
    fs::set_permissions(t.join("root"), fs::Permissions::from_mode(0o000)).unwrap();
    symlink("usr/bin", t.join("bin")).unwrap();
    big(&t, "swap.img", 2 << 20);

    // the home repository: one committed document, one large file that is not
    put(&repo, "tree.toml", "# ");
    put(&repo, "Documents/Letters/hello.txt", "");
    put(&repo, "applications/linux/ubuntu/26.10/apt-manual.txt", "vim\n");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "one"]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]); // sent
    put(&repo, "Documents/Drafts/new.txt", "");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "not sent"]);
    big(&repo, "Videos/trip.mp4", 5 << 20);

    put(&home, "Documents/Taxes/return.pdf", "");
    put(&home, "Documents/claude-ai/How to hide a surprise party/conversation.json", "");
    put(&home, "Documents/My passwords/bank.txt", "");
    put(&home, "Documents/api_token.txt", "");
    put(&home, &format!("Documents/{}/x.txt", token()), "");
    put(&home, "Downloads/distro-image-name.iso", "");
    put(&home, ".ssh/id_ed25519", "");
    put(&home, "snap/some-app/common/save.dat", "");
    put(&home, ".config/htop/htoprc", "");
    put(&home, ".local/share/hestia/clipboard.jsonl", "");
    put(&home, "SteamLibrary/steamapps/common/Space Game/game.bin", "");
    put(&home, "SteamLibrary/steamapps/common/Proton 9.0/proton", "");

    // a project with uncommitted work and a private copy, and one that is on its remote
    let p = home.join("code/engine");
    put(&home, "code/engine/README.md", "[![build](badge.svg)](x)\n\n# The [Engine](https://example.invalid/e) \n\nSecond line ");
    git(&p, &["init", "-q", "-b", "main"]);
    git(&p, &["add", "-A"]);
    git(&p, &["commit", "-qm", "one"]);
    let d = home.join("code/done");
    put(&home, "code/done/a.txt", "");
    git(&d, &["init", "-q", "-b", "main"]);
    git(&d, &["add", "-A"]);
    git(&d, &["commit", "-qm", "one"]);
    let url = ["https://me:pw", "github.com/me/done.git"].join("@");
    git(&d, &["remote", "add", "origin", &url]);
    git(&d, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

    let record = json!({"code/engine": {"repo": "me/saved-engine-0123abcd", "snapshot": "x", "date": 4_000_000_000u64,
        "restore": "git clone -b hestia-saved/snapshot-abc https://github.com/me/saved-engine-0123abcd.git 'code/engine'"}});
    fs::create_dir_all(home.join(".local/share/hestia")).unwrap();
    fs::write(home.join(".local/share/hestia/files-push.json"), record.to_string()).unwrap();
    Fake { t, home, repo }
}

fn computer(f: &Fake) -> Computer {
    let sys = f.t.join("system-lists");
    for d in ["apps", "bin", "dpkg", "snap", "flatpak"] {
        fs::create_dir_all(sys.join(d)).unwrap();
    }
    let at = Where { home: f.home.clone(), os: ("ubuntu".into(), "26.10".into()), app_dirs: vec![sys.join("apps")], bin_dirs: vec![sys.join("bin")] };
    let parts = survey::Computer { at, dpkg_info: sys.join("dpkg"), snap_dir: sys.join("snap"), flatpak_dirs: vec![sys.join("flatpak")] };
    let machine = Machine { name: "Test Box".into(), distro: "ubuntu".into(), version: "26.10".into(), cpu: "A processor".into(), profile: "applications/linux/ubuntu/26.10".into(), ..Machine::default() };
    Computer { parts, root: f.t.clone(), share: f.home.join(".local/share"), machine }
}

const LONG: Duration = Duration::from_secs(120);

fn page<'a>(d: &'a Description, rel: &str) -> &'a str {
    &d.pages.iter().find(|(p, _)| p == rel).unwrap_or_else(|| panic!("no page {rel}: {:?}", d.pages.iter().map(|(p, _)| p).collect::<Vec<_>>())).1
}

fn all(d: &Description) -> String {
    d.pages.iter().map(|(p, b)| format!("== {p}\n{b}")).collect()
}

fn row<'a>(body: &'a str, start: &str) -> &'a str {
    body.lines().find(|l| l.starts_with(start)).unwrap_or_else(|| panic!("no row {start} in\n{body}"))
}

#[test]
fn nothing_private_and_no_file_contents_appear() {
    let f = fake();
    let d = describe(&computer(&f), &f.repo, LONG).unwrap();
    let text = all(&d);
    assert!(!d.partial);
    assert_eq!(d.name, "test-box");
    for never in [SENTINEL, "id_ed25519", "bank.txt", "api_token", "clipboard.jsonl", "surprise party", "Second line", "distro-image-name", "return.pdf", "conversation.json", "me:pw", "htoprc", token().as_str()] {
        assert!(!text.contains(never), "{never} is in the description:\n{text}");
    }
    let hidden = page(&d, "not-looked-at.md");
    assert!(row(hidden, "| `.ssh`").contains("SSH keys"), "{hidden}");
    assert!(hidden.contains("| `Documents/My passwords` |"), "a private folder is named: {hidden}");
    assert!(hidden.contains("And 1 file whose names suggest secrets"), "{hidden}");
    // nothing but the name: no page and no row looks inside a private place
    assert!(!text.contains("My passwords/"), "{text}");
}

#[test]
fn names_that_suggest_secrets_inside_caches_and_packages_are_counted_not_listed() {
    let f = fake();
    for p in [
        ".cargo/registry/src/index/token-stream-9.9/lib.rs", ".cargo/registry/src/index/secrecy/src/secret/a.rs", ".cache/tool/tokens/a",
        ".npm/_cacache/secret-thing/a", "code/engine/node_modules/csrf-token/i.js", "go/pkg/mod/some-secret/a.go",
        "Documents/Tokens of thanks/a.txt",
    ] {
        put(&f.home, p, "");
    }
    let d = describe(&computer(&f), &f.repo, LONG).unwrap();
    let hidden = page(&d, "not-looked-at.md");
    for line in ["- in `.cargo`: 2 folders", "- in `.cache`: 1 folder", "- in `.npm`: 1 folder", "- in `code`: 1 folder", "- in `go`: 1 folder"] {
        assert!(hidden.lines().any(|l| l == line), "{line}\n{hidden}");
    }
    for never in ["token-stream", "secrecy", "csrf-token", "some-secret", "secret-thing", "tool/tokens"] {
        assert!(!all(&d).contains(never), "{never}\n{hidden}");
    }
    // your own folders are still named, and the places that hold keys still are
    assert!(hidden.contains("| `Documents/Tokens of thanks` |") && hidden.contains("| `.ssh` |"), "{hidden}");
    assert!(!all(&d).contains(SENTINEL));
}

#[test]
fn the_drive_the_games_the_projects_and_what_is_safe() {
    let f = fake();
    let d = describe(&computer(&f), &f.repo, LONG).unwrap();
    let drive = page(&d, "drive.md");
    assert!(row(drive, "| `usr`").contains("3.0 MB"), "{drive}");
    assert!(row(drive, "| `bin`").contains("a link to `usr/bin`"), "{drive}");
    assert!(row(drive, "| `tmp`").contains("not measured"), "{drive}");
    assert!(row(drive, "| `swap.img`").contains("2.0 MB"), "{drive}");
    if fs::read_dir(f.t.join("root")).is_err() {
        assert!(row(drive, "| `root`").contains("only an administrator"), "{drive}");
        assert!(page(&d, "not-looked-at.md").contains("- `root`"));
    }

    let games = page(&d, "games.md");
    assert!(games.contains("| Space Game | under 1 MB | `SteamLibrary` |") && games.contains("1 game,") && games.contains("own tools: 1"), "{games}");

    let p = page(&d, "projects.md");
    let engine = p.split("\n### ").find(|s| s.starts_with("code/engine")).unwrap();
    assert!(engine.contains("The Engine\n") && engine.contains("saved-engine-0123abcd") && engine.contains("git clone -b hestia-saved/snapshot-abc"), "{p}");
    let done = p.split("\n### ").find(|s| s.starts_with("code/done")).unwrap();
    assert!(done.contains("all its work is on its remote") && done.contains("git clone https://github.com/me/done.git 'code/done'"), "{p}");

    let home = page(&d, "home.md");
    assert!(row(home, "| [Home](home/home.md)").contains("your home repository"), "{home}");
    assert!(row(home, "| [Documents](home/documents.md)").contains("only on this computer"), "{home}");
    assert!(row(home, "| [code](home/code.md)").contains("holds 2 project or download folders"), "{home}");
    assert!(row(home, "| [SteamLibrary]").contains("can be downloaded again"), "{home}");
    // what snap apps saved is not brought back by installing them again
    assert!(row(home, "| [snap]").contains("only on this computer"), "{home}");
    assert!(row(home, "| Downloads ").contains("can be downloaded again"), "only a disc image in it: {home}");
    let inner = page(&d, "home/home-documents.md");
    assert!(row(inner, "| Letters |").contains("yes, in your home repository on GitHub"), "{inner}");
    assert!(row(inner, "| Drafts |").contains("only on this computer"), "committed but never sent: {inner}");
    let code = page(&d, "home/code.md");
    assert!(row(code, "| engine |").contains("yes, a private copy from 2096-10-02"), "{code}");
    assert!(row(code, "| done |").contains("on its remote"), "{code}");
    assert!(page(&d, "downloads.md").contains("| `Downloads` | disc image | 1 |"), "{}", page(&d, "downloads.md"));
    assert!(page(&d, "software.md").contains("[apt-manual.txt](../../applications/linux/ubuntu/26.10/apt-manual.txt), 2 listed"), "{}", page(&d, "software.md"));
    let index = page(&d, "README.md");
    assert!(index.contains("(drive.md)") && index.contains("(projects.md)") && index.contains("sent there |"), "{index}");
}

#[test]
fn written_only_into_the_home_repository_and_an_unchanged_computer_changes_nothing() {
    let f = fake();
    let c = computer(&f);
    let at = &c.parts.at;
    let other = f.home.join("code/done");
    let d = describe(&c, &f.repo, LONG).unwrap();
    assert!(write(at, &other, &d).unwrap_err().to_string().contains("not your home repository"));
    assert!(!other.join("machines").exists());

    let base = f.repo.join("machines/test-box");
    fs::create_dir_all(&base).unwrap();
    fs::write(base.join("machine.toml"), "name = \"x\"\n").unwrap();
    fs::write(base.join("games.md"), "my own notes\n").unwrap();
    let (written, removed) = write(at, &f.repo, &d).unwrap();
    assert_eq!((written, removed), (d.pages.len() - 1, 0), "the person's own page is left alone");
    assert_eq!(fs::read_to_string(base.join("games.md")).unwrap(), "my own notes\n");

    // committing the pages (as the watcher does) and looking again changes nothing
    git(&f.repo, &["add", "machines"]);
    git(&f.repo, &["commit", "-qm", "described"]);
    let again = describe(&c, &f.repo, LONG).unwrap();
    for ((p, a), (q, b)) in d.pages.iter().zip(&again.pages) {
        assert_eq!((p, a), (q, b));
    }
    assert_eq!(write(at, &f.repo, &again).unwrap(), (0, 0));

    // a folder that is gone loses its page; nothing without the mark is touched
    assert!(base.join("home/code.md").is_file());
    fs::remove_dir_all(f.home.join("code")).unwrap();
    fs::write(base.join("home/mine.md"), "keep\n").unwrap();
    let (_, removed) = write(at, &f.repo, &describe(&c, &f.repo, LONG).unwrap()).unwrap();
    assert!(removed >= 1 && !base.join("home/code.md").exists() && base.join("home/mine.md").is_file() && base.join("machine.toml").is_file());

    // a look that could not finish keeps the last description
    let before = fs::read_to_string(base.join("README.md")).unwrap();
    let cut = describe(&c, &f.repo, Duration::ZERO).unwrap();
    assert!(cut.partial);
    assert!(write(at, &f.repo, &cut).unwrap_err().to_string().contains("kept"));
    assert_eq!(fs::read_to_string(base.join("README.md")).unwrap(), before);
}

#[test]
fn a_link_in_place_of_the_machines_folder_is_refused() {
    let f = fake();
    let c = computer(&f);
    let d = describe(&c, &f.repo, LONG).unwrap();
    let outside = f.t.join("outside");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, f.repo.join("machines")).unwrap();
    assert!(write(&c.parts.at, &f.repo, &d).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn the_persons_own_private_folders_are_not_opened() {
    let f = fake();
    put(&f.repo, "manifest/rules.toml", "[[rule]]\nsensitive = true\npath = \"Documents/Taxes\"\n#");
    let d = describe(&computer(&f), &f.repo, LONG).unwrap();
    assert!(!page(&d, "home/documents.md").contains("Taxes"), "{}", page(&d, "home/documents.md"));
    assert!(page(&d, "not-looked-at.md").contains("| `Documents/Taxes` | private by your own rule |"));
}

#[test]
fn only_a_heading_is_a_title() {
    assert_eq!(title_of("# Saab Link #\ntext").as_deref(), Some("Saab Link"));
    assert_eq!(title_of("Name of it\n=====\n").as_deref(), Some("Name of it"));
    assert_eq!(title_of("<!--\n# not this\n-->\n```\n# nor this\n```\n<h1 align=\"center\">This</h1>\n").as_deref(), Some("This"));
    assert_eq!(title_of("just a first line of prose\nand more\n"), None);
    // front matter and a rule further down are not headings: that would be the file's contents
    assert_eq!(title_of("---\nsummary: private words\n---\nprose\n"), None);
    assert_eq!(title_of("prose\nmore private words\n---\n"), None);
    assert_eq!(title_of("=====\nOver and under\n=====\n").as_deref(), Some("Over and under"));
    assert_eq!(title_of("# ![logo](a.png)\n\n## Sub only\n"), None);
}

#[test]
fn sizes_and_counts_are_rounded() {
    assert_eq!(size(0), "nothing");
    assert_eq!(size(900), "under 1 MB");
    assert_eq!(size(1_234 << 20), "1.2 GB");
    assert_eq!(size((123 << 30) + 5), "120 GB");
    assert_eq!(number(99), "99");
    assert_eq!(number(12_345), "12,000");
    assert_eq!(text("a|b_[c]"), "a\\|b\\_\\[c\\]");
}
