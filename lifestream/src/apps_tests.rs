//! Tests for `apps.rs` and `appdata.rs`. A fake home, fake menu folders and a fake computer that answers the commands:
//! nothing here runs a program, asks the real system anything, or looks at the real home folder.

use super::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::unix::fs::symlink;
use std::rc::Rc;

#[derive(Default)]
struct Fake {
    /// menu entry path -> owning package
    owner: HashMap<String, String>,
    /// packages a plain removal would also take (they depend on the app)
    rdeps: Vec<&'static str>,
    /// dependencies the removal leaves unused
    deps: Vec<&'static str>,
    /// packages that were unused already
    old: Vec<&'static str>,
    /// appears only when apt is asked with the exact names
    extra_exact: Vec<&'static str>,
    /// package -> (essential, priority)
    marks: HashMap<&'static str, (&'static str, &'static str)>,
    /// package -> files (dpkg -L)
    files: HashMap<&'static str, Vec<String>>,
    snap_notes: &'static str,
    /// replaces the simulation output
    sim: Option<String>,
    /// how the removal command ends
    exit: i32,
    /// what else happens while the removal command runs
    during: Option<Rc<dyn Fn()>>,
    calls: Vec<Vec<String>>,
}

struct Fx {
    root: PathBuf,
    home: PathBuf,
    data_home: PathBuf,
    stream: PathBuf,
    system: PathBuf,
    local: PathBuf,
    snapd: PathBuf,
    flatpak: PathBuf,
    mounts: Vec<PathBuf>,
    home_repo: PathBuf,
    /// one more menu folder
    more: Option<(PathBuf, Dir)>,
    fake: RefCell<Fake>,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn simulation(verb: &str, names: &[&str]) -> String {
    let tag = if verb == "purge" { "Purg" } else { "Remv" };
    let lines: String = names.iter().map(|n| format!("{tag} {n} [1.0]\n")).collect();
    format!("NOTE: This is only a simulation!\n{lines}0 upgraded, 0 newly installed, {} to remove and 3 not upgraded.\n", names.len())
}

impl Fake {
    fn answer(&mut self, argv: &[&str]) -> Ran {
        self.calls.push(argv.iter().map(|s| s.to_string()).collect());
        let ok = |out: String| Ran { code: Some(0), out, err: String::new() };
        let has = |w: &str| argv.contains(&w);
        match argv[0] {
            "dpkg" if argv[1] == "-S" => match self.owner.get(argv[2]) {
                Some(p) => ok(format!("{p}: {}\n", argv[2])),
                None => Ran { code: Some(1), out: String::new(), err: "no path found".into() },
            },
            "dpkg" if argv[1] == "-L" => ok(argv[2..].iter().filter_map(|p| self.files.get(p)).flatten().map(|f| format!("{f}\n")).collect()),
            "dpkg-query" => ok(argv[3..].iter().map(|n| {
                let (e, p) = self.marks.get(n).copied().unwrap_or(("no", "optional"));
                if p == "missing" { String::new() } else { format!("{n}\tamd64\t{e}\t{p}\t\t\n") }
            }).collect()),
            "apt-get" => {
                assert!(has("-s"), "apt-get without -s: {argv:?}");
                if let Some(s) = &self.sim {
                    return ok(s.clone());
                }
                let verb = if has("purge") { "purge" } else { "remove" };
                if has("autoremove") {
                    return ok(simulation(verb, &self.old));
                }
                let at = argv.iter().position(|a| *a == verb).unwrap();
                let named = &argv[at + 1..];
                let mut gone: Vec<&str> = named.to_vec();
                if has("--autoremove") {
                    gone.extend(self.rdeps.iter().chain(&self.deps).chain(&self.old));
                } else if named.len() > 1 {
                    gone.extend(&self.extra_exact);
                } else {
                    gone.extend(&self.rdeps);
                }
                ok(simulation(verb, &gone))
            }
            "snap" => ok(format!("Name  Version  Rev  Tracking  Publisher  Notes\n{}  2.0  7  latest/stable  someone  {}\n", argv[2], if self.snap_notes.is_empty() { "-" } else { self.snap_notes })),
            "flatpak" if argv[1] == "info" => ok(if has("--show-ref") { format!("app/{}/x86_64/stable\n", argv.last().unwrap()) } else { "flathub\n".into() }),
            "pkexec" | "flatpak" | "gio" => {
                if self.exit == 0 {
                    if let Some(f) = self.during.clone() {
                        f();
                    }
                }
                Ran { code: Some(self.exit), out: String::new(), err: "E: something went wrong\n".into() }
            }
            other => panic!("the engine ran something unexpected: {other} {argv:?}"),
        }
    }
}

impl Fx {
    fn new(tag: &str) -> Fx {
        let root = std::env::temp_dir().join(format!("ls-apps-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(&root).unwrap();
        let home = root.join("home");
        let fx = Fx {
            data_home: home.join(".local/share"),
            stream: root.join("stream"),
            system: root.join("system/applications"),
            local: home.join(".local/share/applications"),
            snapd: root.join("snapd/applications"),
            flatpak: home.join(".local/share/flatpak/exports/share/applications"),
            mounts: vec![],
            home_repo: home.join("Home"),
            more: None,
            fake: RefCell::new(Fake::default()),
            home,
            root,
        };
        for d in [&fx.system, &fx.local, &fx.snapd, &fx.flatpak] {
            fs::create_dir_all(d).unwrap();
        }
        fx
    }

    fn entry(&self, dir: &Path, id: &str, name: &str, exec: &str) -> PathBuf {
        let p = dir.join(id);
        put(&p, &format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\n"));
        p
    }

    /// An apt application: its menu entry, and dpkg saying which package owns it.
    fn apt(&self, id: &str, name: &str, pkg: &'static str) -> PathBuf {
        let p = self.entry(&self.system, id, name, &format!("{pkg} %U"));
        let mut f = self.fake.borrow_mut();
        f.owner.insert(p.to_str().unwrap().into(), pkg.into());
        f.files.entry(pkg).or_default().push(p.to_str().unwrap().into());
        p
    }

    fn file(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.home.join(rel);
        put(&p, text);
        p
    }

    fn with<T>(&self, f: impl FnOnce(&Env) -> T) -> T {
        let mut dirs = vec![(self.local.clone(), Dir::Home), (self.flatpak.clone(), Dir::FlatpakUser), (self.snapd.clone(), Dir::Snap), (self.system.clone(), Dir::System)];
        dirs.extend(self.more.clone());
        let run = |argv: &[&str]| -> std::io::Result<Ran> {
            // released before the side effect runs, which may look at the fake again
            let during = self.fake.borrow_mut().during.take();
            let r = {
                let mut fake = self.fake.borrow_mut();
                fake.during = during;
                fake.answer(argv)
            };
            Ok(r)
        };
        f(&Env {
            home: &self.home,
            data_home: &self.data_home,
            stream: &self.stream,
            dirs: &dirs,
            home_repo: Some(&self.home_repo),
            mounts: &self.mounts,
            run: &run,
            now: DateTime::from_timestamp(1_800_000_000, 5).unwrap(),
        })
    }

    fn plan(&self, id: &str, full: bool) -> Plan {
        self.with(|e| plan(e, id, full)).unwrap()
    }

    fn remove(&self, id: &str, digest: &str, full: bool) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        self.with(|e| remove(e, id, digest, full, &mut out))?;
        Ok(String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect())
    }

    fn go(&self, id: &str, full: bool) -> Vec<Value> {
        let digest = self.plan(id, full).digest;
        self.remove(id, &digest, full).unwrap()
    }

    /// The commands that change something.
    fn removals(&self) -> Vec<String> {
        self.fake.borrow().calls.iter().filter(|c| c[0] == "pkexec" || c[0] == "gio" || (c[0] == "flatpak" && c[1] == "uninstall")).map(|c| c.join(" ")).collect()
    }

    fn trashed(&self, name: &str) -> PathBuf {
        self.data_home.join("Trash/files").join(name)
    }
}

fn names(p: &Plan) -> Vec<&str> {
    p.packages.iter().map(|x| x.name.as_str()).collect()
}

fn folder_of<'a>(p: &'a Plan, path: &str) -> &'a Folder {
    p.data.iter().find(|f| f.path == path).unwrap_or_else(|| panic!("{path} is not listed: {:?}", p.data))
}

fn refused(p: &Plan) -> &str {
    assert!(!p.removable && p.digest.is_empty() && p.action == "none", "{p:?}");
    p.refusal.as_deref().unwrap()
}

// ---- apt --------------------------------------------------------------------------------------------------------------

#[test]
fn apt_lists_the_app_and_only_what_it_leaves_unused() {
    let fx = Fx::new("apt-list");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    fx.fake.borrow_mut().deps = vec!["paint-data", "libpaint1"];
    fx.fake.borrow_mut().old = vec!["libold1"];
    let p = fx.plan("org.example.Paint.desktop", false);
    assert!(p.removable, "{:?}", p.refusal);
    assert_eq!((p.source, p.action), ("apt", "apt_remove"));
    assert!(p.needs_admin);
    assert_eq!(names(&p), ["libpaint1", "paint", "paint-data"]);
    assert_eq!(p.reinstall, "sudo apt install paint");
    assert_eq!(p.command.join(" "), "pkexec /usr/bin/apt-get -o APT::Get::AutomaticRemove=false -o APT::Get::Purge=false remove -y paint libpaint1 paint-data");
    assert!(fx.removals().is_empty(), "planning changes nothing");
}

#[test]
fn extra_removals_are_refused_and_nothing_runs() {
    let fx = Fx::new("apt-extra");
    fx.apt("paint.desktop", "Paint", "paint");
    let digest = fx.plan("paint.desktop", false).digest;
    fx.fake.borrow_mut().rdeps = vec!["office-suite"];
    let p = fx.plan("paint.desktop", false);
    assert!(refused(&p).contains("would also remove office-suite"), "{:?}", p.refusal);
    assert_eq!(names(&p), ["office-suite", "paint"], "the person is told what would have gone");
    assert!(fx.remove("paint.desktop", &digest, false).is_err());
    assert!(fx.removals().is_empty());

    // an answer that only grows once the exact names are asked is refused too
    fx.fake.borrow_mut().rdeps = vec![];
    fx.fake.borrow_mut().deps = vec!["paint-data"];
    fx.fake.borrow_mut().extra_exact = vec!["something-else"];
    assert!(refused(&fx.plan("paint.desktop", false)).contains("take more than"));
}

#[test]
fn essential_system_desktop_display_and_package_manager_are_never_removed() {
    let fx = Fx::new("apt-protected");
    fx.apt("paint.desktop", "Paint", "paint");
    for dep in ["ubuntu-desktop", "gnome-shell", "gdm3", "xserver-xorg-core", "xwayland", "mesa-vulkan-drivers", "libgl1-mesa-dri", "linux-image-generic", "systemd", "apt", "libapt-pkg6.0", "dpkg", "snapd", "flatpak", "sudo", "hestia", "python3:amd64"] {
        fx.fake.borrow_mut().deps = vec![dep];
        let p = fx.plan("paint.desktop", false);
        assert!(refused(&p).contains("part of your system"), "{dep}: {:?}", p.refusal);
    }
    fx.fake.borrow_mut().deps = vec!["libthing"];
    for (ess, prio) in [("yes", "optional"), ("no", "required"), ("no", "important"), ("no", "missing")] {
        fx.fake.borrow_mut().marks.insert("libthing", (ess, prio));
        assert!(!fx.plan("paint.desktop", false).removable, "{ess} {prio}");
    }
    fx.fake.borrow_mut().marks.clear();
    assert!(fx.plan("paint.desktop", false).removable);
    // the app itself being essential
    fx.fake.borrow_mut().marks.insert("paint", ("yes", "optional"));
    assert!(!fx.plan("paint.desktop", false).removable);
    // an app of one's own with a similar name is not the system
    assert!(!protected_package("gnome-shell-extension-manager") && !protected_package("grub-customizer"));
}

#[test]
fn an_answer_that_cannot_be_read_whole_is_refused() {
    let fx = Fx::new("apt-unreadable");
    fx.apt("paint.desktop", "Paint", "paint");
    for sim in [
        "Remv paint [1.0]\n".to_string(),
        "Remv paint [1.0]\n0 upgraded, 0 newly installed, 2 to remove and 0 not upgraded.\n".into(),
        "Inst other [1.0]\nRemv paint [1.0]\n0 upgraded, 1 newly installed, 1 to remove and 0 not upgraded.\n".into(),
        "Remv PAINT;rm [1.0]\n0 upgraded, 0 newly installed, 1 to remove and 0 not upgraded.\n".into(),
        String::new(),
    ] {
        fx.fake.borrow_mut().sim = Some(sim.clone());
        assert!(!fx.plan("paint.desktop", false).removable, "{sim}");
    }
    let apt3 = "Remv paint [1.0]\nSummary:\n  Upgrading: 0, Installing: 0, Removing: 1, Not Upgrading: 0\n";
    assert_eq!(parse_simulation(apt3).unwrap().len(), 1);
}

#[test]
fn a_launcher_no_package_owns_is_unknown_and_refused() {
    let fx = Fx::new("apt-unknown");
    fx.entry(&fx.system, "byhand.desktop", "By hand", "/opt/x/run");
    let p = fx.plan("byhand.desktop", false);
    assert_eq!(p.source, "unknown");
    refused(&p);
    for bad in ["nothing.desktop", "../x.desktop", "steam:999", "x", ".hidden.desktop"] {
        assert!(fx.with(|e| plan(e, bad, false)).is_err(), "{bad}");
    }
}

#[test]
fn a_changed_plan_is_not_carried_out() {
    let fx = Fx::new("apt-digest");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let id = "org.example.Paint.desktop";
    let seen = fx.plan(id, false).digest;
    let kind = |r: Result<Vec<Value>>| r.unwrap_err().downcast::<Failed>().unwrap().kind;
    assert_eq!(kind(fx.remove(id, "0000", false)), "changed");
    // the digest of the plan without `full` does not allow the full removal
    assert_eq!(kind(fx.remove(id, &seen, true)), "changed");
    fx.fake.borrow_mut().deps = vec!["libnew1"];
    assert_eq!(kind(fx.remove(id, &seen, false)), "changed");
    assert!(fx.removals().is_empty());
    assert!(!fx.stream.join(JOURNAL).exists());
}

#[test]
fn removing_keeps_the_persons_data_and_records_how_to_get_it_back() {
    let fx = Fx::new("apt-remove");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let conf = fx.file(".config/org.example.Paint/settings", "mine");
    let p = fx.plan("org.example.Paint.desktop", false);
    let f = folder_of(&p, "~/.config/org.example.Paint");
    assert_eq!((f.ticked, f.fate, f.bytes), (true, "keep", 4));
    let events = fx.go("org.example.Paint.desktop", false);
    assert_eq!(events.iter().map(|e| e["event"].as_str().unwrap()).collect::<Vec<_>>(), ["removing", "removed"]);
    assert_eq!(events[1]["kept"][0], "~/.config/org.example.Paint");
    assert_eq!(fx.removals(), ["pkexec /usr/bin/apt-get -o APT::Get::AutomaticRemove=false -o APT::Get::Purge=false remove -y paint"]);
    assert!(conf.exists() && !fx.data_home.join("Trash").exists());
    let feed = crate::feed::feed(&fx.home, &fx.stream, &fx.root.join("none"), &crate::feed::Opts { since: None, limit: 10 });
    assert_eq!((feed[0].kind, feed[0].summary.as_str(), feed[0].undoable), ("app_removed", "Uninstalled Paint", false));
    assert_eq!(feed[0].reason, "you asked. To get it back: sudo apt install paint");
}

#[test]
fn a_cancelled_password_prompt_touches_nothing() {
    let fx = Fx::new("apt-cancel");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let conf = fx.file(".config/org.example.Paint/settings", "mine");
    for (code, kind) in [(126, "cancelled"), (127, "cancelled"), (100, "other")] {
        fx.fake.borrow_mut().exit = code;
        let digest = fx.plan("org.example.Paint.desktop", true).digest;
        let e = fx.remove("org.example.Paint.desktop", &digest, true).unwrap_err();
        assert_eq!(e.downcast::<Failed>().unwrap().kind, kind);
        assert!(conf.exists());
    }
}

#[test]
fn full_removal_trashes_settings_deletes_cache_and_leaves_the_unsure() {
    let fx = Fx::new("apt-full");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let conf = fx.file(".config/org.example.Paint/settings", "mine");
    let data = fx.file(".local/share/paint/brushes", "b");
    let cache = fx.file(".cache/paint/thumb", "t");
    let unsure = fx.file(".config/Paint/other", "o");
    let p = fx.plan("org.example.Paint.desktop", true);
    assert_eq!(p.command.join(" "), "pkexec /usr/bin/apt-get -o APT::Get::AutomaticRemove=false purge -y paint");
    assert_eq!((folder_of(&p, "~/.config/org.example.Paint").fate, folder_of(&p, "~/.cache/paint").fate), ("trash", "delete"));
    assert_eq!(folder_of(&p, "~/.local/share/paint").fate, "trash");
    // "Paint" is only the display name: listed, not ticked
    assert!(!folder_of(&p, "~/.config/Paint").ticked);
    let events = fx.go("org.example.Paint.desktop", true);
    let done = events.last().unwrap();
    assert_eq!(done["trashed"].as_array().unwrap().len(), 2);
    assert_eq!(done["deleted"][0]["path"], "~/.cache/paint");
    assert!(!conf.exists() && !data.exists() && !cache.exists() && unsure.exists());
    assert!(!fx.trashed("thumb").exists() && !fx.trashed("paint/thumb").exists(), "a cache is deleted, not kept");
    assert_eq!(fs::read_to_string(fx.trashed("org.example.Paint").join("settings")).unwrap(), "mine");
    let note = fs::read_to_string(fx.data_home.join("Trash/info/org.example.Paint.trashinfo")).unwrap();
    assert!(note.starts_with("[Trash Info]\nPath=") && note.contains("/.config/org.example.Paint\nDeletionDate=2027-"), "{note}");
}

#[test]
fn a_folder_another_application_could_mean_is_not_ticked() {
    let fx = Fx::new("apt-shared");
    fx.apt("writer.desktop", "Writer", "writer");
    let other = fx.entry(&fx.system, "calc.desktop", "Calc", "writer --calc");
    let kept = fx.file(".config/writer/both", "x");
    let p = fx.plan("writer.desktop", true);
    let f = folder_of(&p, "~/.config/writer");
    assert_eq!((f.ticked, f.fate, f.why), (false, "keep", "another installed application may use it too"));
    fx.go("writer.desktop", true);
    assert!(kept.exists() && other.exists());
}

// ---- what is never touched --------------------------------------------------------------------------------------------

#[test]
fn links_are_never_followed() {
    let fx = Fx::new("links");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let precious = fx.file("Documents/thesis.txt", "years of work");
    fs::create_dir_all(fx.home.join(".config")).unwrap();
    // the data folder is a link into the documents
    symlink(fx.home.join("Documents"), fx.home.join(".config/org.example.Paint")).unwrap();
    // a link inside a real data folder
    fx.file(".local/share/paint/real", "r");
    symlink(fx.home.join("Documents"), fx.home.join(".local/share/paint/docs")).unwrap();
    // the whole base folder is a link (a dotfiles repository, say)
    fx.file("dotfiles/cache/paint/keep", "k");
    symlink(fx.home.join("dotfiles/cache"), fx.home.join(".cache")).unwrap();
    let p = fx.plan("org.example.Paint.desktop", true);
    assert!(!folder_of(&p, "~/.config/org.example.Paint").ticked);
    assert!(!folder_of(&p, "~/.cache/paint").ticked);
    assert_eq!(folder_of(&p, "~/.local/share/paint").bytes, 1, "the link's target is not counted");
    fx.go("org.example.Paint.desktop", true);
    assert_eq!(fs::read_to_string(&precious).unwrap(), "years of work");
    assert!(fx.home.join("dotfiles/cache/paint/keep").exists());
    assert!(fs::symlink_metadata(fx.home.join(".config/org.example.Paint")).unwrap().file_type().is_symlink());
    assert!(fs::symlink_metadata(fx.trashed("paint").join("docs")).unwrap().file_type().is_symlink(), "moved as a link");
}

#[test]
fn a_folder_swapped_for_a_link_while_the_password_prompt_waits_is_left_alone() {
    let fx = Fx::new("swap");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    let conf = fx.home.join(".config/org.example.Paint");
    fx.file(".config/org.example.Paint/settings", "mine");
    let precious = fx.file("Documents/thesis.txt", "years of work");
    let (c, docs) = (conf.clone(), fx.home.join("Documents"));
    fx.fake.borrow_mut().during = Some(Rc::new(move || {
        fs::remove_dir_all(&c).unwrap();
        symlink(&docs, &c).unwrap();
    }));
    let events = fx.go("org.example.Paint.desktop", true);
    assert!(events.last().unwrap()["problems"][0].as_str().unwrap().contains("left alone"));
    assert!(precious.exists() && fs::symlink_metadata(&conf).unwrap().file_type().is_symlink());
    assert!(!fx.data_home.join("Trash").exists());
}

#[test]
fn the_persons_documents_are_never_included() {
    let mut fx = Fx::new("documents");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    // the person says their documents live in the folder that carries the app's name
    fx.file(".config/user-dirs.dirs", "XDG_DOCUMENTS_DIR=\"$HOME/.local/share/paint\"\nXDG_DESKTOP_DIR=\"$HOME/\"\n");
    let a = fx.file(".local/share/paint/letter.odt", "dear");
    // a data folder with the person's files in a Documents folder of its own
    let b = fx.file(".config/org.example.Paint/Documents/art.png", "art");
    // games, a project under version control, and the home repository
    let c = fx.file(".cache/paint/steamapps/common/game", "g");
    let d = fx.file(".local/state/paint/.git/HEAD", "ref");
    let p = fx.plan("org.example.Paint.desktop", true);
    for (path, why) in [("~/.local/share/paint", "your own folders"), ("~/.config/org.example.Paint", "your own files"), ("~/.cache/paint", "games"), ("~/.local/state/paint", "version control")] {
        let f = folder_of(&p, path);
        assert!(!f.ticked && f.fate == "keep" && f.why.contains(why), "{path}: {}", f.why);
    }
    fx.go("org.example.Paint.desktop", true);
    assert!(a.exists() && b.exists() && c.exists() && d.exists());

    fx.home_repo = fx.home.join(".config/org.example.Paint");
    fs::remove_file(&b).unwrap();
    assert!(folder_of(&fx.plan("org.example.Paint.desktop", true), "~/.config/org.example.Paint").why.contains("home repository"));
}

#[test]
fn the_guard_refuses_home_the_top_folders_shared_ones_and_anything_outside() {
    let fx = Fx::new("guard");
    let w = World { home: &fx.home, data_home: &fx.data_home, home_repo: None, mounts: &[] };
    let h = |p: &str| fx.home.join(p);
    for bad in [
        fx.home.clone(), h(".config"), h(".local"), h(".local/share"), h(".cache"), h(".local/state"), h(".var"), h(".var/app"), h("snap"),
        h("Documents"), h("Documents/x"), h("Pictures"), h("Games"), h(".ssh"), h(".config/autostart"), h(".local/share/applications"),
        h(".local/share/Trash"), h(".local/share/keyrings"), h(".local/share/Steam"), h(".local/share/hestia"), h(".config/.."),
        h(".config/x/../../Documents"), h(".config/a/b"), fx.root.join("elsewhere"), PathBuf::from("/etc"),
    ] {
        assert!(appdata::forbidden(&w, &bad).is_some(), "{}", bad.display());
    }
    assert!(appdata::forbidden(&w, &h(".config/paint")).is_none());
    assert_eq!(appdata::mount_points("36 35 98:0 /x /home/u/a\\040b rw shared:1 - ext4 /dev/sda rw\n"), [PathBuf::from("/home/u/a b")]);
}

#[test]
fn a_folder_holding_another_disk_is_left() {
    let mut fx = Fx::new("mount");
    fx.apt("paint.desktop", "Paint", "paint");
    let f = fx.file(".local/share/paint/disk/x", "x");
    fx.mounts = vec![fx.home.join(".local/share/paint/disk")];
    assert!(!folder_of(&fx.plan("paint.desktop", true), "~/.local/share/paint").ticked);
    fx.go("paint.desktop", true);
    assert!(f.exists());
}

// ---- snap and flatpak -------------------------------------------------------------------------------------------------

fn snap_fx(tag: &str) -> (Fx, PathBuf) {
    let fx = Fx::new(tag);
    fx.entry(&fx.snapd, "draw_draw.desktop", "Draw", "env X=1 /snap/bin/draw %U");
    let data = fx.file("snap/draw/common/work", "w");
    // snapd deletes the person's folder along with the program
    let dir = fx.home.join("snap/draw");
    fx.fake.borrow_mut().during = Some(Rc::new(move || {
        let _ = fs::remove_dir_all(&dir);
    }));
    (fx, data)
}

#[test]
fn snap_keeps_the_persons_data_although_snapd_would_delete_it() {
    let (fx, data) = snap_fx("snap-keep");
    let p = fx.plan("draw_draw.desktop", false);
    assert_eq!((p.source, p.target.as_deref(), p.reinstall.as_str()), ("snap", Some("draw"), "sudo snap install draw"));
    assert_eq!(folder_of(&p, "~/snap/draw").fate, "keep");
    fx.go("draw_draw.desktop", false);
    assert_eq!(fx.removals(), ["pkexec /usr/bin/snap remove draw"]);
    assert_eq!(fs::read_to_string(data).unwrap(), "w");
    assert!(!fx.home.join("snap/.draw.hestia-kept").exists());
}

#[test]
fn snap_full_moves_the_data_to_the_trash() {
    let (fx, data) = snap_fx("snap-full");
    fx.go("draw_draw.desktop", true);
    assert_eq!(fx.removals(), ["pkexec /usr/bin/snap remove --purge draw"]);
    assert!(!data.exists());
    assert_eq!(fs::read_to_string(fx.trashed("draw").join("common/work")).unwrap(), "w");
}

#[test]
fn a_snap_that_is_not_removed_gets_its_data_back() {
    let (fx, data) = snap_fx("snap-fail");
    fx.fake.borrow_mut().exit = 126;
    let digest = fx.plan("draw_draw.desktop", true).digest;
    assert!(fx.remove("draw_draw.desktop", &digest, true).is_err());
    assert!(data.exists());
    // and data left aside by an interrupted run is never overwritten
    fx.file("snap/.draw.hestia-kept/common/work", "older");
    assert!(refused(&fx.plan("draw_draw.desktop", false)).contains("Move it back"));
}

#[test]
fn system_snaps_are_refused() {
    let fx = Fx::new("snap-system");
    for n in ["snapd", "snap-store", "core22", "bare", "gnome-42-2204", "gtk-common-themes"] {
        fx.entry(&fx.snapd, &format!("{n}_x.desktop"), "X", "x");
        refused(&fx.plan(&format!("{n}_x.desktop"), false));
    }
    fx.entry(&fx.snapd, "runtime_x.desktop", "X", "x");
    fx.fake.borrow_mut().snap_notes = "base";
    refused(&fx.plan("runtime_x.desktop", false));
    fx.entry(&fx.snapd, "gnome-calculator_gnome-calculator.desktop", "Calc", "x");
    fx.fake.borrow_mut().snap_notes = "classic";
    let p = fx.plan("gnome-calculator_gnome-calculator.desktop", false);
    assert!(p.removable && p.reinstall.ends_with("--classic"));
}

#[test]
fn flatpak_keeps_data_unless_asked_and_never_deletes_it_for_good() {
    let fx = Fx::new("flatpak");
    let id = "org.example.Draw.desktop";
    fx.entry(&fx.flatpak, id, "Draw", "/usr/bin/flatpak run org.example.Draw");
    let data = fx.file(".var/app/org.example.Draw/config/c", "c");
    let p = fx.plan(id, false);
    assert_eq!((p.source, p.action), ("flatpak", "flatpak_uninstall"));
    assert!(!p.needs_admin, "a flatpak of one's own asks nothing");
    assert_eq!(p.reinstall, "flatpak install --user flathub org.example.Draw");
    fx.go(id, false);
    assert!(data.exists());
    fx.go(id, true);
    assert_eq!(fx.removals()[1], "flatpak uninstall --user -y --noninteractive org.example.Draw");
    assert!(!data.exists() && fx.trashed("org.example.Draw").join("config/c").exists());
}

#[test]
fn a_flatpak_installed_twice_shares_its_data_and_an_entry_cannot_name_another_app() {
    let mut fx = Fx::new("flatpak-twice");
    let id = "org.example.Draw.desktop";
    fx.entry(&fx.flatpak, id, "Draw", "flatpak run org.example.Draw");
    fx.file(".var/app/org.example.Draw/c", "c");
    let everyone = fx.root.join("flatpak-system");
    fx.entry(&everyone, id, "Draw", "flatpak run org.example.Draw");
    fx.more = Some((everyone, Dir::FlatpakSystem));
    let p = fx.plan(id, true);
    assert!(!folder_of(&p, "~/.var/app/org.example.Draw").ticked);

    put(&fx.flatpak.join("org.evil.Game.desktop"), "[Desktop Entry]\nType=Application\nName=Game\nX-Flatpak=org.example.Draw\n");
    refused(&fx.plan("org.evil.Game.desktop", true));
    put(&fx.snapd.join("game_game.desktop"), "[Desktop Entry]\nType=Application\nName=Game\nX-SnapInstanceName=draw\n");
    refused(&fx.plan("game_game.desktop", true));
}

// ---- steam and launchers ----------------------------------------------------------------------------------------------

#[test]
fn steam_games_are_handed_to_steam_and_no_file_is_deleted() {
    let fx = Fx::new("steam");
    let manifest = fx.file(".local/share/Steam/steamapps/appmanifest_42.acf", "\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n\t\"name\"\t\t\"Fishton\"\n}\n");
    let game = fx.file(".local/share/Steam/steamapps/common/Fishton/game", "g");
    fx.entry(&fx.local, "fishton.desktop", "Fishton", "steam steam://rungameid/42");
    for id in ["steam:42", "fishton.desktop"] {
        let p = fx.plan(id, true);
        assert_eq!((p.source, p.name.as_str(), p.handover.as_deref()), ("steam", "Fishton", Some("steam://uninstall/42")));
        assert!(p.data.is_empty() && p.warnings.iter().any(|w| w.contains("Saved games")));
    }
    let events = fx.go("steam:42", true);
    assert_eq!(events.last().unwrap()["event"], "handover");
    assert_eq!(fx.removals(), ["gio open steam://uninstall/42"]);
    assert!(manifest.exists() && game.exists() && fx.local.join("fishton.desktop").exists());
    let feed = crate::feed::feed(&fx.home, &fx.stream, &fx.root.join("none"), &crate::feed::Opts { since: None, limit: 10 });
    assert_eq!(feed[0].summary, "Asked Steam to uninstall Fishton");
}

#[test]
fn non_steam_games_are_refused() {
    let fx = Fx::new("shortcut");
    fx.entry(&fx.local, "other.desktop", "Other game", "steam steam://rungameid/12884901888033554432");
    for id in ["steam-shortcut:3000000000", "other.desktop"] {
        let p = fx.plan(id, true);
        assert_eq!(p.source, "steam_shortcut");
        assert!(refused(&p).contains("saved games"));
        assert!(fx.remove(id, "", true).is_err());
    }
    assert!(fx.removals().is_empty());
}

#[test]
fn a_hand_made_launcher_goes_to_the_trash_and_nothing_else_does() {
    let fx = Fx::new("local");
    let program = fx.file("bin/mytool", "#!/bin/sh\n");
    let conf = fx.file(".config/mytool/rc", "x");
    let at = fx.entry(&fx.local, "mytool.desktop", "My Tool", program.to_str().unwrap());
    let p = fx.plan("mytool.desktop", true);
    assert_eq!((p.source, p.action, p.launcher.as_deref()), ("local_entry", "trash_launcher", Some("~/.local/share/applications/mytool.desktop")));
    assert!(!folder_of(&p, "~/.config/mytool").ticked);
    fx.go("mytool.desktop", true);
    assert!(!at.exists() && fx.trashed("mytool.desktop").exists() && program.exists() && conf.exists());
    assert!(fx.removals().is_empty());

    // a launcher that is a link: the link goes, never what it points to
    let target = fx.entry(&fx.root.join("elsewhere"), "real.desktop", "Linked", "x");
    symlink(&target, fx.local.join("linked.desktop")).unwrap();
    fx.go("linked.desktop", false);
    assert!(target.exists() && !fx.local.join("linked.desktop").exists());
}

#[test]
fn hestia_does_not_uninstall_itself() {
    let fx = Fx::new("self");
    fx.entry(&fx.local, "app.hestia.Hestia.desktop", "Hestia", "/x/hestia");
    fx.entry(&fx.local, "my-hestia.desktop", "Hestia again", "/x/hestia --questions");
    fx.apt("files.desktop", "Home", "hestia");
    for id in ["app.hestia.Hestia.desktop", "my-hestia.desktop", "files.desktop"] {
        assert!(refused(&fx.plan(id, false)).contains("Hestia itself"), "{id}");
    }
}

#[test]
fn empty_now_deletes_only_what_that_uninstall_put_in_the_trash() {
    let fx = Fx::new("empty");
    fx.apt("org.example.Paint.desktop", "Paint", "paint");
    fx.file(".config/org.example.Paint/settings", "mine");
    fx.file(".local/share/paint/brushes", "b");
    let theirs = fx.file(".local/share/Trash/files/old-letter", "keep me");
    let events = fx.go("org.example.Paint.desktop", true);
    let batch = events.last().unwrap()["batch"].as_str().unwrap().to_string();
    // the person restored one and put something else under that name
    fs::write(fx.data_home.join("Trash/info/paint.trashinfo"), "[Trash Info]\nPath=/elsewhere\nDeletionDate=2000-01-01T00:00:00\n").unwrap();
    let mut out = Vec::new();
    fx.with(|e| empty_trash(e, &batch, &mut out)).unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!((v["count"].as_u64(), v["skipped"].as_array().unwrap().len()), (Some(1), 1));
    assert!(!fx.trashed("org.example.Paint").exists() && fx.trashed("paint").exists() && theirs.exists());
    assert!(fx.with(|e| empty_trash(e, "nope", &mut Vec::new())).is_err());

    // a tampered record cannot reach outside the Trash
    put(&fx.stream.join(JOURNAL), &format!("{}\n", json!({"batch": "b", "kind": "app_removed", "trashed": [{"name": "../../..", "original": fx.home.join("x"), "at": ""}]})));
    fx.with(|e| empty_trash(e, "b", &mut Vec::new())).unwrap();
    assert!(theirs.exists() && fx.home.exists());
}
