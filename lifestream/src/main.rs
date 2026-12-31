//! lifestream command line and interactive screen.

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use lifestream::*;
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "lifestream: read-only ingest, search and briefing (the app is Hestia)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scan folders and update the stream. Read-only with respect to the folders.
    Scan {
        /// Folders to scan
        #[arg(required = true)]
        roots: Vec<PathBuf>,
        /// Where the stream is written (default: ~/.local/share/lifestream/stream)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Rules file (default: built-in rules.toml)
        #[arg(long)]
        rules: Option<PathBuf>,
        /// home-repo manifest/rules.toml listing sensitive paths (default: search upward from cwd)
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Compute and print everything but write nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Print statistics for an existing stream
    Report {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Search the stream (newest first). Words match path, kind and tags.
    Find {
        text: Vec<String>,
        #[arg(long)]
        tag: Vec<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        year: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Saved views (substreams): the ones you save here, and the ones in your home repo, views/*.toml
    Views {
        #[command(subcommand)]
        cmd: ViewsCmd,
    },
    /// Embed record names, tags and short excerpts with a LOCAL model so `ask` can search by meaning
    Embed {
        #[arg(long)]
        out: Option<PathBuf>,
        /// the model host (default: `model_host=` in the settings, else Hestia's own runtime on 127.0.0.1:11436)
        #[arg(long)]
        host: Option<String>,
        /// the embedding model (default: `embed_model=` in the settings)
        #[arg(long)]
        model: Option<String>,
        /// also embed derived files such as thumbnails
        #[arg(long)]
        all: bool,
    },
    /// Find by meaning, e.g. `ask dark souls save games`
    Ask {
        text: Vec<String>,
        #[arg(long, default_value_t = 15)]
        limit: usize,
        #[arg(long)]
        out: Option<PathBuf>,
        /// the model host (default: `model_host=` in the settings, else Hestia's own runtime on 127.0.0.1:11436)
        #[arg(long)]
        host: Option<String>,
        /// the embedding model (default: `embed_model=` in the settings)
        #[arg(long)]
        model: Option<String>,
    },
    /// Ask both local models what each unclassified folder is, from names and short excerpts (cached; run after a scan)
    Suggest {
        #[arg(long)]
        out: Option<PathBuf>,
        /// the model host (default: `model_host=` in the settings, else Hestia's own runtime on 127.0.0.1:11436)
        #[arg(long)]
        host: Option<String>,
    },
    /// Hestia's own on-device models: `status` (one JSON line) and `pull NAME` (one JSON line per step). Contract in lifestream/README.md.
    Models {
        #[command(subcommand)]
        what: ModelsCmd,
    },
    /// Uninstall an application: `plan` says everything that would go, `remove` does exactly that. Contract in lifestream/README.md.
    App {
        #[command(subcommand)]
        cmd: AppCmd,
    },
    /// Things Hestia does inside Steam
    Steam {
        #[command(subcommand)]
        cmd: SteamCmd,
    },
    /// The list of file types Hestia ships (what an extension usually is), and how to suggest a new one. One JSON object per line.
    /// Contract in lifestream/README.md.
    Types {
        #[command(subcommand)]
        cmd: TypesCmd,
    },
    /// Show the directory tree (tree.toml); --apply creates its folders
    Tree {
        #[arg(long)]
        tree: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
        /// drag and drop from the shell: move FROM (with its children) to TO, on disk with --apply
        #[arg(long, num_args = 2, value_names = ["FROM", "TO"])]
        r#move: Vec<String>,
    },
    /// File loose files from the inbox folders into the tree. Dry run unless --apply
    File {
        #[arg(long)]
        tree: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
        /// put the last batch of moves back where it came from (never overwrites); prints one JSON line
        #[arg(long, conflicts_with = "apply")]
        undo: bool,
        /// with --undo: put back the batch with this id (the `batch` of a feed item) instead of the last one
        #[arg(long, requires = "undo")]
        batch: Option<String>,
    },
    /// What happened and who decided it, newest first, one JSON object per line (the Stream's feed). Read-only.
    Feed {
        /// only items newer than this: 30m, 2h, 7d, or a timestamp like 2026-11-18T09:00:00Z
        #[arg(long)]
        since: Option<String>,
        /// at most this many items (default 100, never more than 1000)
        #[arg(long, default_value_t = lifestream::feed::DEFAULT_LIMIT)]
        limit: usize,
        /// the next page: the `cursor` of the last item shown, or only items older than a time (as --since takes)
        #[arg(long)]
        before: Option<String>,
        /// actions (what Hestia did, the default), documents (your files as they arrived) or all
        #[arg(long)]
        filter: Option<lifestream::feed::Show>,
        /// a saved view (`views save`): only the documents it matches, paged the same way
        #[arg(long, value_name = "NAME", conflicts_with = "filter")]
        view: Option<String>,
        /// a sensitive-path list to honour besides your home repository's manifest/rules.toml (documents only)
        #[arg(long)]
        manifest: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Is the backup working? One JSON line: state ok|stale|failing|unknown, since, a plain reason, failing_runs, last_ok and notify
    /// (true when a problem has lasted 6 hours and nobody was told yet). Reads the watcher's files only; prints no paths or secrets.
    BackupState {
        /// the data folder that holds hestia/watch.json (default $XDG_DATA_HOME or ~/.local/share)
        #[arg(long)]
        share: Option<PathBuf>,
        /// send the one desktop notification if it is due (or "working again" once a told problem is over) and remember it
        #[arg(long)]
        notify: bool,
    },
    /// How big is the private home repository against its space budget (`repo_budget_mb=` in the settings, default 1 GiB), and the
    /// largest files in its history. One JSON line `{"repo":{bytes,budget_bytes,percent,largest}}` (`{"repo":null}` when unknown).
    /// Read-only advice: nothing is rewritten or deleted. Contract in lifestream/README.md.
    RepoSize {
        /// the home repository (default: `home=` in the settings, else ~/Home)
        #[arg(long)]
        repo: Option<PathBuf>,
        /// the data folder that holds hestia/ (default $XDG_DATA_HOME or ~/.local/share)
        #[arg(long)]
        share: Option<PathBuf>,
    },
    /// What is NOT backed up and why, one JSON object per line, newest first, then a summary line (Computer > Backup). Read-only;
    /// reads the left-out lists only, never a file's contents. Contract in lifestream/README.md.
    LeftOut {
        /// the data folder that holds hestia/skipped.jsonl and hestia/withheld.jsonl (default $XDG_DATA_HOME or ~/.local/share)
        #[arg(long)]
        share: Option<PathBuf>,
        /// at most this many items (default 100, never more than 1000); the summary always counts everything
        #[arg(long, default_value_t = lifestream::leftout::DEFAULT_LIMIT)]
        limit: usize,
    },
    /// What matters on this computer and is not in the capture list (shell files, git config, settings of installed apps, fonts,
    /// Steam library list), one JSON object per line, then a summary. Read-only, always exit 0; never names a private path.
    /// Contract in lifestream/README.md.
    Coverage {
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// accepted so every reader takes the same flag; coverage reads the capture list, not the data folder
        #[arg(long)]
        share: Option<PathBuf>,
    },
    /// Your own files and unsaved work: what would be lost with this drive, and what only needs restore instructions.
    Files {
        #[command(subcommand)]
        cmd: FilesCmd,
    },
    /// Look over the whole home folder and say, area by area, whether it is backed up, left out, private, large data or not
    /// covered yet, one JSON object per line, then a summary with installed-software counts. Read-only: names, types and
    /// sizes, never a file's contents; bounded in time. The result is kept in <share>/hestia/survey.json (only you can read it).
    /// Contract in lifestream/README.md.
    Survey {
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// the data folder that holds hestia/ (default $XDG_DATA_HOME or ~/.local/share; with --home, inside it)
        #[arg(long)]
        share: Option<PathBuf>,
        /// at most this many areas are printed (default 500, never more than 5000); the summary counts everything
        #[arg(long, default_value_t = lifestream::survey::DEFAULT_LIMIT)]
        limit: usize,
        /// stop looking after this many seconds; what was not measured is null and the summary says partial
        #[arg(long, default_value_t = lifestream::survey::DEFAULT_SECONDS)]
        seconds: u64,
    },
    /// Rename or create one folder, or move several things at once, journaled so `file --undo` can take it back. One JSON line; exit 1 with a "failed" event if refused.
    Folder {
        #[command(subcommand)]
        cmd: FolderCmd,
        #[arg(long, global = true)]
        out: Option<PathBuf>,
        #[arg(long, global = true)]
        manifest: Option<PathBuf>,
    },
    /// Describe this whole computer, from / down, as pages to browse in your private home repository: hardware, the drive,
    /// software, games, the home folder, every project and whether it is safe elsewhere, and what was not looked into.
    /// Names, sizes, dates and README titles only; private places are never opened. Without --write it only prints.
    /// Contract in lifestream/README.md.
    Describe {
        /// write the pages into machines/<computer name>/ of your home repository (no other folder is accepted)
        #[arg(long)]
        write: bool,
        /// the home repository (default: `home=` in the settings, else ~/Home)
        #[arg(long)]
        repo: Option<PathBuf>,
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// the data folder that holds hestia/ (default $XDG_DATA_HOME or ~/.local/share; with --home, inside it)
        #[arg(long)]
        share: Option<PathBuf>,
        /// stop looking after this many seconds; an unfinished look never replaces a finished description
        #[arg(long, default_value_t = lifestream::describe::DEFAULT_SECONDS)]
        seconds: u64,
    },
    /// Fingerprint this computer into machines/<name>/machine.toml (--write), or just print it
    Machine {
        /// the home repository (default: search upward for tree.toml)
        #[arg(long)]
        repo: Option<PathBuf>,
        #[arg(long)]
        write: bool,
    },
    /// Which of these home-relative paths must never be captured? Prints the refused ones; exit 1 if any.
    DenyPath {
        paths: Vec<String>,
    },
    /// Find, adopt or create your home repository on GitHub (needs `auth login` first). One JSON event per line.
    Home {
        #[command(subcommand)]
        what: HomeCmd,
    },
    /// Sign in with GitHub. There is no Hestia account: GitHub only stores your private home repository.
    /// Every command prints one JSON event per line; none ever contains the token.
    Auth {
        #[command(subcommand)]
        what: AuthCmd,
    },
    /// Look for secrets before anything leaves this computer. Exit 1 if any are found; never prints the secret.
    SecretScan {
        /// the repository to check
        #[arg(long)]
        repo: Option<PathBuf>,
        /// check what is staged to be committed
        #[arg(long)]
        staged: bool,
        /// check every commit in a range, like origin/main..HEAD, or `all` for the whole history
        #[arg(long)]
        range: Option<String>,
        /// print `path`, line and rule each ended by a NUL byte, so any file name is safe to read back
        #[arg(short = 'z', long)]
        nul: bool,
        /// or check these files (a folder means every file inside it, except .git)
        paths: Vec<PathBuf>,
    },
    /// Update Hestia from where it was installed: check (one JSON line), apply and rollback (one JSON event per line).
    /// Contract in lifestream/README.md.
    Update {
        #[command(subcommand)]
        what: UpdateCmd,
    },
    /// The morning briefing: what happened overnight and what needs me
    Brief {
        #[arg(long, default_value_t = 24)]
        since_hours: i64,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TypesCmd {
    /// Every listed type, one JSON object per line, then a summary. Read-only.
    List {
        /// only this extension, e.g. dng
        #[arg(long)]
        ext: Option<String>,
    },
    /// Check a suggestion and print exactly what it would send, with a link to a new issue. Sends nothing itself.
    Suggest {
        /// the extension, without the dot, e.g. dng
        #[arg(long)]
        ext: String,
        /// what people call the type
        #[arg(long)]
        name: String,
        /// one short description of what such a file usually is
        #[arg(long)]
        what: String,
        /// one of Hestia's kinds, or none
        #[arg(long)]
        kind: String,
    },
}

#[derive(Subcommand)]
enum FilesCmd {
    /// Read-only: every folder as one JSON line (project, personal, download or saved), then the totals. Sends nothing.
    Plan {
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// your GitHub user name: a saved clone of someone else's code is listed as something to clone again
        #[arg(long)]
        me: Option<String>,
    },
    /// Save each project folder of the plan to a private GitHub repository of its own. A dry run unless --yes.
    Push {
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// the data folder that holds hestia/ (default $XDG_DATA_HOME or ~/.local/share; with --home, inside it)
        #[arg(long)]
        share: Option<PathBuf>,
        /// for the dry run: your GitHub user name, as in `plan` (with --yes the signed-in account is used)
        #[arg(long)]
        me: Option<String>,
        /// create the repositories and send; without this nothing is created or sent
        #[arg(long)]
        yes: bool,
    },
    /// Keep everything that would be lost with this drive in your private home repository: text files as they are, the
    /// rest encrypted on this computer. A dry run unless --yes.
    Save {
        /// the home folder to look at (default $HOME)
        #[arg(long)]
        home: Option<PathBuf>,
        /// the data folder that holds hestia/ (default $XDG_DATA_HOME or ~/.local/share; with --home, inside it)
        #[arg(long)]
        share: Option<PathBuf>,
        /// for the dry run: your GitHub user name, as in `plan`
        #[arg(long)]
        me: Option<String>,
        /// send; without this nothing is created or sent
        #[arg(long)]
        yes: bool,
        /// you saved a copy of the recovery key (`files key show`); needed before the first upload
        #[arg(long)]
        key_saved: bool,
    },
    /// Bring back what `files save` sent. A dry run unless --yes. A file that is already there is never replaced.
    Restore {
        /// the folder to restore into (default: your home folder)
        #[arg(long)]
        to: Option<PathBuf>,
        /// only this file or folder (from the home folder)
        #[arg(long)]
        path: Option<String>,
        /// which computer's files, when several are saved
        #[arg(long)]
        from: Option<String>,
        /// leave out files that had been deleted when last saved
        #[arg(long)]
        skip_deleted: bool,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        share: Option<PathBuf>,
        /// read the recovery key from standard input instead of the keyring
        #[arg(long)]
        key_stdin: bool,
        #[arg(long)]
        yes: bool,
    },
    /// Check that what `files save` sent is there.
    Verify {
        /// also download every piece, open it and check every file in it
        #[arg(long)]
        full: bool,
        #[arg(long)]
        home: Option<PathBuf>,
        #[arg(long)]
        share: Option<PathBuf>,
        /// read the recovery key from standard input instead of the keyring
        #[arg(long)]
        key_stdin: bool,
    },
    /// The recovery key that opens your encrypted files.
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Print the key, to write down or keep in a password manager
    Show,
    /// Put a key you saved into this computer's keyring (read from standard input); never replaces another one
    Use,
}

#[derive(Subcommand)]
enum FolderCmd {
    /// Rename FROM to TO (both relative to your home folder, e.g. Documents/Old Archive/Old); same disk only, never merges
    Move { from: String, to: String },
    /// Move every PATH (files or folders, relative to your home folder) into the folder DEST as one undo batch: all or nothing
    MoveMany {
        #[arg(long = "to", value_name = "DEST")]
        to: String,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Create one new empty folder PATH (relative to your home folder); its parent must exist
    New { path: String },
}

#[derive(Subcommand)]
enum ModelsCmd {
    /// One JSON line: where the models are, whether they are up, and plain sentences for what is wrong or waiting
    Status {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Download one model into Hestia's own runtime (only models on Hestia's list or chosen in the settings)
    Pull { name: String },
}

#[derive(Subcommand)]
enum UpdateCmd {
    /// Is there a newer Hestia? One JSON line: installed, available, newer, changes, source, checked_at, error
    Check {
        /// the checkout to look in (default: the one Hestia was installed from, in install.json)
        #[arg(long)]
        source: Option<PathBuf>,
    },
    /// Update to the newest Hestia, keeping this build for rollback. Refuses while a backup or restore check runs.
    Apply,
    /// Go back to the build that was installed before the last update
    Rollback,
    /// Automatic updates (off unless you turn them on): status, on, off, and run (what hestia-update.timer calls)
    Auto {
        #[command(subcommand)]
        what: AutoCmd,
    },
    /// Make DIR (a folder under PREFIX/lib/hestia/builds) the installed build. Run by install.sh --activate.
    #[command(hide = true)]
    Switch {
        #[arg(long)]
        prefix: PathBuf,
        dir: PathBuf,
    },
}

#[derive(Subcommand)]
enum AutoCmd {
    /// One JSON line: enabled, last_check, last_result, last_updated, reason
    Status,
    /// Turn automatic updates on (writes auto_update=on in the settings file)
    On,
    /// Turn automatic updates off
    Off,
    /// Update now if automatic updates are on and everything allows it; does nothing while off
    Run,
}

#[derive(Subcommand)]
enum HomeCmd {
    /// Look through your own private repositories for a home repository
    Discover {
        #[arg(long)]
        json: bool,
    },
    /// Download one of your private home repositories and make it this computer's home
    Adopt {
        /// owner/name
        repo: String,
        /// where to put it (default ~/Home); must be empty or missing
        #[arg(long)]
        into: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Is this one of your own PRIVATE repositories? (the watcher asks before every push)
    CheckPrivate {
        /// owner/name
        repo: String,
        #[arg(long)]
        json: bool,
    },
    /// Record a definite answer of a private check for `backup-state` (the watcher's; offline, needs no sign-in). Never use it
    /// for an offline or signed-out check: that proves nothing.
    RecordPrivate {
        /// owner/name
        repo: String,
        /// true (a private repository of yours) or false (public or gone)
        #[arg(value_parser = ["true", "false"])]
        private: String,
    },
    /// Make a new private home repository on GitHub, set it up here, and send the first copy
    Create {
        /// the repository name (default: home)
        #[arg(long, default_value = "home")]
        name: String,
        /// where to put it on this computer (default ~/Home); must be empty or missing
        #[arg(long)]
        into: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AuthCmd {
    /// Show a code, wait for you to approve in your browser, keep the token in the system keyring
    Login {
        #[arg(long)]
        json: bool,
    },
    /// Who is signed in
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Forget the token on this computer
    Logout {
        #[arg(long)]
        json: bool,
    },
    /// Answers git's password question from the keyring, for github.com over https only (used as a git credential helper)
    GitCredential { op: String },
}

#[derive(Subcommand)]
enum SteamCmd {
    /// Add one non-Steam game to Steam. Add-only, refused while Steam runs, backed up first, undoable with `file --undo --batch ID`.
    /// One JSON line: {"event":"added","name","appid","game_id","batch"} or {"event":"failed","kind":"refused"|"other","message"} (exit 1).
    AddShortcut {
        #[arg(long)]
        name: String,
        /// full path of the program (an executable file, or a .exe / .sh)
        #[arg(long)]
        exe: PathBuf,
        /// folder to start it in (default: the program's folder)
        #[arg(long)]
        start_dir: Option<PathBuf>,
        #[arg(long)]
        launch_options: Option<String>,
        /// the Steam folder (default: look in the usual places, refuse if there is more than one)
        #[arg(long)]
        steam_dir: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AppCmd {
    /// Where it came from and everything removing it would take, as one JSON line. Read-only.
    Plan {
        /// the id Applications lists: a desktop entry's file name, `steam:APPID` or `steam-shortcut:APPID`
        id: String,
        /// also remove its settings, data and cache
        #[arg(long)]
        full: bool,
    },
    /// Uninstall it, only if the plan is still the one with this digest. One JSON event per line.
    Remove {
        id: String,
        /// the `digest` of the plan the person confirmed
        #[arg(long = "plan")]
        digest: String,
        #[arg(long)]
        full: bool,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// "Empty now": delete for good what one uninstall put in the Trash
    EmptyTrash {
        /// the `batch` of its `removed` event
        #[arg(long)]
        batch: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ViewsCmd {
    /// Keep a search as a live view: `views save invoices invoice --kind document --since 90d`, then `feed --view invoices`
    Save {
        name: String,
        /// every word must appear in the path, kind or tags (as `find` matches)
        words: Vec<String>,
        /// only kinds starting with this: document, document/pdf, image
        #[arg(long)]
        kind: Option<String>,
        /// only items from this time on: 30m, 2h, 7d, 4w, or 2026-11-18T09:00:00Z
        #[arg(long)]
        since: Option<String>,
        /// only items older than this time (as --since takes)
        #[arg(long)]
        before: Option<String>,
        /// write over a view of the same name
        #[arg(long)]
        replace: bool,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// The views you saved, one JSON object per line
    Saved {
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Forget a saved view (your files are not touched)
    Remove {
        name: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// List your home repo's views and how many files each matches
    List {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Render every view as a folder of symlinks (never moves or copies files)
    Render {
        #[arg(long)]
        dir: Option<PathBuf>,
        /// where to put the view folders (default ~/.local/share/lifestream/views)
        #[arg(long)]
        into: Option<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// A job that waits for the graphics card is not a failure: it says so in plain words and exits 75 ("try again later").
fn main() {
    if let Err(e) = run() {
        if lifestream::models::is_deferred(&e) {
            eprintln!("{e}");
            std::process::exit(75);
        }
        eprintln!("Error: {e:?}");
        std::process::exit(1);
    }
}

/// Where GitHub is and the token from the keyring; without both, one "failed" event and exit 1.
fn home_or_env(home: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    home.or_else(|| std::env::var_os("HOME").map(PathBuf::from)).ok_or_else(|| anyhow::anyhow!("no home folder"))
}

fn stdin_text() -> anyhow::Result<String> {
    Ok(std::io::read_to_string(std::io::stdin())?)
}

/// What `files save`, `restore` and `verify` share: the sign-in, this computer's name and the data folder.
fn files_run(out: &mut std::io::Stdout, share: Option<PathBuf>, run: impl FnOnce(&mut std::io::Stdout, &lifestream::save::Ctx) -> bool) -> anyhow::Result<()> {
    let data = lifestream::backup::dir_of(share)?;
    let (ep, token) = signed_in(out);
    let exe = std::env::current_exe()?;
    // the watcher's own lock, so the two never commit at once
    let lock = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from).join("hestia-watch.lock");
    let machine = lifestream::save::machine_name();
    let ctx = lifestream::save::Ctx { token: &token, ep: &ep, git_base: "https://github.com", exe: &exe, data: &data, key: &lifestream::auth::RecoveryKey, machine: &machine, piece: lifestream::save::PIECE, lock: &lock };
    if !run(out, &ctx) {
        std::process::exit(1);
    }
    Ok(())
}

fn signed_in(out: &mut std::io::Stdout) -> (lifestream::auth::Endpoints, String) {
    use lifestream::auth::{self, Store};
    let ep = match auth::Endpoints::from_env() {
        Ok(e) => e,
        Err(e) => {
            auth::failed(out, "other", Some(("message", &e.to_string())));
            std::process::exit(1);
        }
    };
    let token = match auth::Keyring.get() {
        Ok(Some(t)) => t,
        Ok(None) => {
            auth::failed(out, "other", Some(("message", "you are not signed in to GitHub")));
            std::process::exit(1);
        }
        Err(auth::StoreErr::NoKeyring) => {
            auth::failed(out, "no-keyring", None);
            std::process::exit(1);
        }
        Err(auth::StoreErr::Other(m)) => {
            auth::failed(out, "other", Some(("message", &format!("the keyring said: {m}"))));
            std::process::exit(1);
        }
    };
    (ep, token)
}

fn run() -> Result<()> {
    let cmd = Cli::parse().cmd;
    match cmd {
        Cmd::Types { cmd: TypesCmd::List { ext } } => {
            lifestream::filetypes::cmd_list(ext.as_deref());
            Ok(())
        }
        Cmd::Types { cmd: TypesCmd::Suggest { ext, name, what, kind } } => {
            if !lifestream::filetypes::cmd_suggest(&ext, &name, &what, &kind) {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Tree { tree, apply, r#move } => lifestream::tree::cmd_tree(tree, apply, r#move),
        Cmd::File { tree, out, manifest, apply, undo, batch } => lifestream::tree::cmd_file(tree, &stream_dir(out)?, manifest, apply, undo, batch),
        Cmd::BackupState { share, notify } => lifestream::backup::cmd(share, notify),
        Cmd::RepoSize { repo, share } => lifestream::reposize::cmd(repo, share),
        Cmd::LeftOut { share, limit } => lifestream::leftout::cmd(share, limit),
        Cmd::Steam { cmd: SteamCmd::AddShortcut { name, exe, start_dir, launch_options, steam_dir, out } } => {
            lifestream::steam::cmd_add(&name, &exe, start_dir.as_deref(), launch_options.as_deref(), steam_dir.as_deref(), &stream_dir(out)?)
        }
        Cmd::App { cmd } => match cmd {
            AppCmd::Plan { id, full } => lifestream::apps::cmd_plan(&id, full, &stream_dir(None)?),
            AppCmd::Remove { id, digest, full, out } => lifestream::apps::cmd_remove(&id, &digest, full, &stream_dir(out)?),
            AppCmd::EmptyTrash { batch, out } => lifestream::apps::cmd_empty_trash(&batch, &stream_dir(out)?),
        },
        Cmd::Coverage { home, share: _ } => lifestream::coverage::cmd(home),
        Cmd::Files { cmd: FilesCmd::Plan { home, me } } => lifestream::files::cmd(home, me),
        Cmd::Files { cmd: FilesCmd::Push { home, share, me, yes } } => {
            let mut out = std::io::stdout();
            let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share")));
            let data = lifestream::backup::dir_of(share)?;
            let home = home.or_else(|| std::env::var_os("HOME").map(PathBuf::from)).ok_or_else(|| anyhow::anyhow!("no home folder"))?;
            if !yes {
                return lifestream::push::dry_run(&mut out, &home, &data, me.as_deref());
            }
            let (ep, token) = signed_in(&mut out);
            let exe = std::env::current_exe()?;
            let ctx = lifestream::push::Ctx { token: &token, ep: &ep, git_base: "https://github.com", exe: &exe, data: &data };
            if !lifestream::push::push(&mut out, &ctx, &home) {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Files { cmd: FilesCmd::Save { home, share, me, yes, key_saved } } => {
            let mut out = std::io::stdout();
            if !yes {
                return lifestream::save::dry_run(&mut out, &home_or_env(home)?, me.as_deref());
            }
            let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share")));
            let home = home_or_env(home)?;
            files_run(&mut out, share, |out, c| lifestream::save::save(out, c, &home, key_saved))
        }
        Cmd::Files { cmd: FilesCmd::Restore { to, path, from, skip_deleted, home, share, key_stdin, yes } } => {
            let mut out = std::io::stdout();
            let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share")));
            let home = home_or_env(home)?;
            let o = lifestream::restore::Options { to: to.unwrap_or_else(|| home.clone()), only: path, from, skip_deleted, yes };
            let key = key_stdin.then(stdin_text).transpose()?;
            files_run(&mut out, share, |out, c| lifestream::restore::restore(out, c, &home, &o, key.as_deref()))
        }
        Cmd::Files { cmd: FilesCmd::Verify { full, home, share, key_stdin } } => {
            let mut out = std::io::stdout();
            let share = share.or_else(|| home.as_ref().map(|h| h.join(".local/share")));
            let home = home_or_env(home)?;
            let key = key_stdin.then(stdin_text).transpose()?;
            files_run(&mut out, share, |out, c| lifestream::restore::verify(out, c, &home, full, key.as_deref()))
        }
        Cmd::Files { cmd: FilesCmd::Key { cmd } } => match cmd {
            KeyCmd::Show => lifestream::save::key_show(&mut std::io::stdout(), &lifestream::auth::RecoveryKey),
            KeyCmd::Use => lifestream::save::key_use(&mut std::io::stdout(), &lifestream::auth::RecoveryKey, &stdin_text()?),
        },
        Cmd::Survey { home, share, limit, seconds } => lifestream::survey::cmd(home, share, limit, seconds),
        Cmd::Describe { write, repo, home, share, seconds } => lifestream::describe::cmd(write, repo, home, share, seconds),
        Cmd::Feed { since, limit, before, filter, view, manifest, out } => lifestream::feed::cmd_feed(since, before, filter, view, limit, manifest, &stream_dir(out)?),
        Cmd::Folder { cmd, out, manifest } => {
            let stream = stream_dir(out)?;
            match cmd {
                FolderCmd::Move { from, to } => lifestream::tree::cmd_folder_move(&from, &to, &stream, manifest),
                FolderCmd::MoveMany { to, paths } => lifestream::tree::cmd_folder_move_many(&to, &paths, &stream, manifest),
                FolderCmd::New { path } => lifestream::tree::cmd_folder_new(&path, &stream),
            }
        }
        Cmd::Models { what } => match what {
            ModelsCmd::Status { out } => {
                let dir = stream_dir(out)?.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                println!("{}", lifestream::models::status_json(&lifestream::models::host(), &dir));
                Ok(())
            }
            ModelsCmd::Pull { name } => {
                let settings = std::fs::read_to_string(home()?.join(".config/hestia/settings")).ok();
                lifestream::models::pull(&name, &lifestream::models::host_from(settings.as_deref()), settings.as_deref(), &mut std::io::stdout())
            }
        },
        Cmd::Update { what } => {
            let mut out = std::io::stdout();
            let ok = match what {
                UpdateCmd::Check { source } => {
                    println!("{}", lifestream::update::check(source));
                    true
                }
                UpdateCmd::Apply => lifestream::update::apply(&mut out),
                UpdateCmd::Rollback => lifestream::update::rollback(&mut out),
                UpdateCmd::Auto { what } => {
                    use lifestream::autoupdate;
                    match what {
                        AutoCmd::Status | AutoCmd::Run => {}
                        AutoCmd::On => autoupdate::set(true)?,
                        AutoCmd::Off => autoupdate::set(false)?,
                    }
                    let ok = !matches!(what, AutoCmd::Run) || autoupdate::run(&mut out);
                    println!("{}", autoupdate::status());
                    ok
                }
                UpdateCmd::Switch { prefix, dir } => {
                    lifestream::update::switch(&prefix, &dir)?;
                    // a home repository set up by an earlier build may still name that build's folder, now removed
                    let home_repo = settings_home().or_else(|| std::env::var_os("HESTIA_HOME").map(PathBuf::from));
                    if let Some(Err(e)) = home_repo.map(|r| lifestream::ghrepo::repair_helper(&r)) {
                        eprintln!("could not update how your home repository signs in: {e:#}");
                    }
                    true
                }
            };
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Machine { repo, write } => {
            let m = lifestream::machine::probe(&chrono_today());
            if write {
                let repo = repo.or_else(|| lifestream::query::find_up("tree.toml").and_then(|p| p.parent().map(|x| x.to_path_buf()))).ok_or_else(|| anyhow::anyhow!("no home repository found: pass --repo"))?;
                println!("wrote {}", lifestream::machine::write(&repo, &m)?.display());
            } else {
                print!("{}", toml::to_string_pretty(&m)?);
            }
            Ok(())
        }
        Cmd::DenyPath { paths } => {
            let refused: Vec<&String> = paths.iter().filter(|p| lifestream::deny::capture_refused(p)).collect();
            refused.iter().for_each(|p| println!("{p}"));
            if !refused.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Home { what: HomeCmd::RecordPrivate { repo, private } } => {
            // offline: no GitHub, no keyring. The watcher hands over its own definite answer to the one writer.
            lifestream::backup::record_private(&lifestream::backup::dir_of(None)?, &repo, private == "true")
        }
        Cmd::Home { what } => {
            use lifestream::ghrepo;
            let mut out = std::io::stdout();
            let (ep, token) = signed_in(&mut out);
            // sign-in records what it learns about the repository's privacy where backup-state reads it (#269)
            let state = lifestream::backup::dir_of(None).ok();
            let ctx = |settings, exe, today| {
                let c = ghrepo::Ctx::new(&token, &ep, "https://github.com", settings, exe, today);
                match &state {
                    Some(d) => c.recording(d),
                    None => c,
                }
            };
            let ok = match what {
                HomeCmd::Discover { .. } => ghrepo::discover(&mut out, &token, &ep),
                HomeCmd::CheckPrivate { repo, .. } => ghrepo::check_private(&mut out, &token, &ep, &repo),
                HomeCmd::RecordPrivate { .. } => unreachable!("handled before signing in"),
                HomeCmd::Create { name, into, .. } => {
                    let dest = into.unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Home"));
                    let settings = ghrepo::default_settings().unwrap_or_else(|| PathBuf::from("settings"));
                    let exe = std::env::current_exe()?;
                    ghrepo::create(&mut out, &ctx(&settings, &exe, &chrono_today()), &name, &dest)
                }
                HomeCmd::Adopt { repo, into, .. } => {
                    let dest = into.unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Home"));
                    let settings = ghrepo::default_settings().unwrap_or_else(|| PathBuf::from("settings"));
                    let exe = std::env::current_exe()?;
                    ghrepo::adopt(&mut out, &ctx(&settings, &exe, &chrono_today()), &repo, &dest)
                }
            };
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::Auth { what } => {
            use lifestream::auth;
            let mut out = std::io::stdout();
            let ep = match auth::Endpoints::from_env() {
                Ok(e) => e,
                Err(e) => {
                    auth::failed(&mut out, "other", Some(("message", &e.to_string())));
                    std::process::exit(1);
                }
            };
            let ok = match what {
                AuthCmd::Login { .. } => auth::login(&mut out, &auth::Keyring, &ep, auth::CLIENT_ID),
                AuthCmd::Status { .. } => auth::status(&mut out, &auth::Keyring, &ep),
                AuthCmd::Logout { .. } => auth::logout(&mut out, &auth::Keyring),
                AuthCmd::GitCredential { op } => {
                    let mut input = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
                    auth::git_credential(&op, &input, &auth::Keyring, &mut out).is_ok()
                }
            };
            if !ok {
                std::process::exit(1);
            }
            Ok(())
        }
        Cmd::SecretScan { repo, staged, range, nul, paths } => {
            use std::io::Write;
            use std::os::unix::ffi::OsStrExt;
            let (mut found, mut broke) = (0, false);
            let mut say = |name: &[u8], line: usize, rule: &str| {
                let mut o = std::io::stdout().lock();
                if nul { let _ = o.write_all(&[name, b"\0", line.to_string().as_bytes(), b"\0", rule.as_bytes(), b"\0"].concat()); }
                else { let _ = writeln!(o, "{}:{line}: {rule}", String::from_utf8_lossy(name)); }
                found += 1;
            };
            if !paths.is_empty() {
                let mut files = Vec::new();
                for p in &paths { if std::fs::metadata(p).is_ok_and(|m| m.is_file()) { files.push(p.clone()); } else if let Err(e) = lifestream::secrets::files_under(p, &mut files) { eprintln!("could not read {}: {e}", p.display()); broke = true; } }
                for p in &files {
                    match std::fs::File::open(p).and_then(|f| lifestream::secrets::scan_reader_named(&p.to_string_lossy(), std::io::BufReader::new(f))) {
                        Ok(fs) => for f in fs { say(p.as_os_str().as_bytes(), f.line, f.rule) },
                        Err(e) => { eprintln!("could not read {}: {e}", p.display()); broke = true; }
                    }
                }
            } else {
                let repo = repo.unwrap_or_else(|| PathBuf::from("."));
                let scope = match (staged, range.as_deref()) {
                    (true, _) => lifestream::secrets::Scope::Staged,
                    (_, Some("all")) => lifestream::secrets::Scope::AllHistory,
                    (_, Some(r)) => lifestream::secrets::Scope::Range(r),
                    _ => anyhow::bail!("say what to check: --staged, --range <a..b|all>, or file paths"),
                };
                match lifestream::secrets::scan_git(&repo, scope) {
                    Ok(fs) => for (file, f) in fs { say(file.as_bytes(), f.line, f.rule) },
                    Err(e) => { eprintln!("could not scan: {e}"); broke = true; }
                }
            }
            // exit 1 means "found something"; exit 2 means "could not look": a broken scan is never reported as a finding
            if found > 0 { eprintln!("{found} possible secret(s) found: nothing was sent anywhere"); std::process::exit(1); }
            if broke { std::process::exit(2); }
            if !nul { println!("no secrets found"); }
            Ok(())
        }
        Cmd::Suggest { out, host } => {
            let stream = stream_dir(out)?;
            let dir = stream.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| stream.clone());
            let tree_path = lifestream::query::find_up("tree.toml");
            let tree = tree_path.as_ref().and_then(|p| lifestream::tree::Tree::load(p).ok());
            let domains = lifestream::domains::load(tree_path.as_ref().and_then(|p| p.parent()).map(|r| r.join("domains")).as_deref())?;
            let reader = lifestream::excerpt::Reader::this_computer();
            lifestream::bundle::run(&load_all(&stream)?, &stream, &dir, &host.unwrap_or_else(lifestream::models::host), &lifestream::bundle::taxonomy(tree.as_ref(), &domains), reader.as_ref())
        }
        Cmd::Find { text, tag, kind, year, status, limit, out } => {
            let recs = load_all(&stream_dir(out)?)?;
            let q = lifestream::query::Query {
                text: if text.is_empty() { None } else { Some(text.join(" ")) },
                tags_all: tag,
                kind_prefix: kind,
                year,
                status,
                ..Default::default()
            };
            lifestream::query::find(&recs, &q, limit);
            Ok(())
        }
        Cmd::Embed { out, host, model, all } => {
            let stream = stream_dir(out)?;
            let recs = load_all(&stream)?;
            let dir = stream.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| stream.clone());
            let reader = lifestream::excerpt::Reader::this_computer();
            lifestream::semantic::embed(&recs, &dir, &host.unwrap_or_else(lifestream::models::host), &model.unwrap_or_else(lifestream::models::embed_model), all, reader.as_ref())
        }
        Cmd::Ask { text, limit, out, host, model } => {
            if text.is_empty() {
                bail!("ask what? e.g. `lifestream ask dark souls save games`");
            }
            let stream = stream_dir(out)?;
            let recs = load_all(&stream)?;
            let dir = stream.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| stream.clone());
            lifestream::semantic::ask(&recs, &dir, &host.unwrap_or_else(lifestream::models::host), &model.unwrap_or_else(lifestream::models::embed_model), &text.join(" "), limit)
        }
        Cmd::Views { cmd } => match cmd {
            ViewsCmd::Save { name, words, kind, since, before, replace, out } => {
                let words = (!words.is_empty()).then(|| words.join(" "));
                let saved = lifestream::substreams::save(&stream_dir(out)?, lifestream::substreams::Saved { name, words, kind, since, before }, replace)?;
                println!("{}", serde_json::to_string(&saved)?);
                Ok(())
            }
            ViewsCmd::Saved { out } => {
                print!("{}", lifestream::feed::render(&lifestream::substreams::list(&stream_dir(out)?)?));
                Ok(())
            }
            ViewsCmd::Remove { name, out } => {
                let removed = lifestream::substreams::remove(&stream_dir(out)?, &name)?;
                println!("{}", serde_json::json!({"removed": removed}));
                Ok(())
            }
            ViewsCmd::List { dir, out } => {
                let recs = load_all(&stream_dir(out)?)?;
                for v in lifestream::query::load_views(&views_dir(dir)?)? {
                    let n = recs.iter().filter(|r| v.matches(r)).count();
                    println!("{:20} {:6}  {}", v.name.as_deref().unwrap_or(""), n, v.description.as_deref().unwrap_or(""));
                }
                Ok(())
            }
            ViewsCmd::Render { dir, into, out } => {
                let home = home()?;
                let recs = load_all(&stream_dir(out)?)?;
                let into = into.unwrap_or_else(|| home.join(".local/share/lifestream/views"));
                println!("rendering views into {}", into.display());
                lifestream::query::render(&lifestream::query::load_views(&views_dir(dir)?)?, &recs, &into, &home)
            }
        },
        Cmd::Brief { since_hours, out } => {
            print!("{}", lifestream::query::brief(&load_all(&stream_dir(out)?)?, since_hours));
            Ok(())
        }
        Cmd::Scan { roots, out, rules, manifest, dry_run } => cmd_scan(roots, out, rules, manifest, dry_run),
        Cmd::Report { out } => {
            let out = match out {
                Some(o) => o,
                None => home()?.join(".local/share/lifestream/stream"),
            };
            print_stats(&load_all(&out)?);
            Ok(())
        }
    }
}

fn chrono_today() -> String {
    String::from_utf8_lossy(&std::process::Command::new("date").arg("+%F").output().map(|o| o.stdout).unwrap_or_default()).trim().to_string()
}
