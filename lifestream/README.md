# lifestream (phase 0)

Read-only ingest and deterministic filing. See the repository README.

```bash
cargo build --release   # from the repository root
target/release/lifestream scan ~/Documents ~/Pictures --dry-run   # preview
target/release/lifestream scan ~/Documents ~/Pictures                      # write the stream
target/release/lifestream report                                           # stats on the stream
```

More commands (phase 1a):

```bash
lifestream find game save --tag backup --year 2026   # search: words match path, kind, tags (newest first)
lifestream brief                                    # the morning briefing text
lifestream views list                               # saved views in your home repo's views/*.toml, with counts
lifestream views save taxes tax --kind document     # keep a search; then: lifestream feed --view taxes
lifestream views render                             # each view as a folder of symlinks
```

The app is Hestia, a separate Rune app in `../ui` (`hestia`): briefing header, views with counts,
the stream, a detail pane, a word filter, ask-by-meaning, and **teach** (type `kind [tags]`, e.g.
`document/manual help`; stored as a *human* decision that rules and models never overwrite).
It edits only stream records, never your files.

Meaning search (phase 1b, needs Hestia's own on-device model runtime, see below):

```bash
lifestream embed                       # embed names, tags and excerpts (incremental)
lifestream ask dark souls save games   # ranked by meaning, not by words
```

- **Names, paths, kinds, tags and a short excerpt** of each file are embedded, only by a
  model on this machine: any non-loopback host is refused (see "What the models see" below).
  Derived files (thumbnails) are skipped unless `--all`. Only the vectors are kept, next to the
  stream (`~/.local/share/lifestream/emb-*.f32`), not in git.

- **What the models see** (`excerpt.rs`). `suggest` and `embed` show the models names and, for some files,
  the first words inside them:
  - *Which files:* text files (decided by their bytes, not their name), PDFs (first two pages, through the system's
    `pdftotext`, package `poppler-utils`; without it PDFs go by name), and docx, xlsx, pptx, odt, ods and odp.
    Images, audio and video go by name only.
  - *How much:* at most 300 bytes a file, 8 files and 1800 bytes for one folder's question; only the first 16 KiB of
    a text file is read. Text files over 100 MB and documents over 20 MB are skipped; `pdftotext` is stopped after 5 s.
  - *Never opened:* private places (`deny.rs`), your `sensitive = true` folders (in the home repository's
    `manifest/rules.toml`; if Hestia cannot read that list it opens nothing), hidden files and folders, `~/snap`,
    names that look like keys or ways into accounts, links, files with more than one name, other filesystems.
  - *Never shown:* anything from a file in which the secret scanner finds something, or that reads like a written-down
    password or PIN. A filter, not a guarantee.
  - *Where it goes:* to the loopback model server only (no redirects, no proxy), and not to hosted `cloud` models.
    Excerpts are never written to git, the stream, a log or a cache; when a model was shown excerpts, its free-text
    description is not saved either. The kind it answers must be one it was offered.
  - A folder is asked about again when its files change. `read_contents=off` in `~/.config/hestia/settings` goes back
    to names only.

- **Hestia's own models** (#295). The engine talks to a private runtime on `http://127.0.0.1:11436`
  (the `hestia-models.socket` user unit starts it when needed and it stops when idle), with models in
  `~/.local/share/hestia/models`; it never uses, stops or changes the system Ollama (port 11434). Settings in
  `~/.config/hestia/settings` override: `model_host=` (still loopback only), `model=` (the chat models, one or two names
  separated by commas) and `embed_model=`. A model is not loaded while the graphics card is busy (under 3 GB of free
  video memory or over 50% utilisation; read from `nvidia-smi` or AMD sysfs): the job says "Waiting for the graphics card" and
  exits 75 to be tried again later. `lifestream suggest` keeps what it finished and stops quietly.
  - `lifestream models status [--out STREAM]` prints one JSON line:
    `{"host","private","up","starts_when_needed","runtime_missing":null|"sentence","waiting":null|"sentence"}`.
  - `lifestream models pull NAME` downloads into that runtime only, one JSON line per step
    (`{"event":"progress","model","status","completed","total"}`, then `{"event":"done"}` or `{"event":"error","message"}`).
    It refuses names not in `packaging/models-allowlist.txt` (or chosen in the settings) and the system Ollama's port.
  - `system::gather` (the System screen) gains `models_on_demand`, `models_missing` and `waiting_for_gpu`; nothing was removed.

- **Views** are saved queries (`views/*.toml`): the paper's *substreams*. `views render`
  builds them as folders of **symlinks** under `~/.local/share/lifestream/views`
  (change with `--into`). It never moves or copies a file, only deletes symlinks it
  made, and refuses to touch a view folder that contains anything else.
- **Vanished files are history, not erased:** status becomes `gone` and the old
  paths are kept in `was`, so you can still search for what existed.

- **Read-only:** files are opened read-only; nothing is written inside scanned
  folders (`--out` inside a root is refused). Verified by fingerprinting folders
  before and after a 33 GB scan.
- **Fails closed:** needs `manifest/rules.toml` (the sensitive-path list). Without
  it, it refuses to scan. Listed sensitive paths and secret-looking file names
  (`.env`, `*.pem`, `id_rsa`, `*.kdbx`...) are never read, hashed or recorded.
- **Stream:** one JSON record per distinct file (id = sha256), sharded by the
  file's own month: `<out>/YYYY/MM.jsonl`. Default `<out>` is
  `~/.local/share/lifestream/stream`, outside the repo on purpose: it holds my
  file names. Commit it only when I decide to.
- **Rules** live in `rules.toml` (data, not code). Files no rule matches become
  `pending`: that list is the future AI / ask-me queue.
- **Incremental:** unchanged files (path+size+mtime) are not re-hashed; later AI or
  human decisions are never overwritten by a rule result; vanished files become `gone`.
- Git repos are recorded as one `project/git` entry (id = origin URL), so duplicate
  clones collapse into one record.

## File types (`lifestream types`)

`packaging/file-types.toml` is the one list of what an extension usually is (#336). It is compiled into the engine, so it
is installed with the app and updated with it (`install.sh` and the `.deb` also put a copy in `libexec/hestia/` to read).

```
lifestream types list [--ext E]
lifestream types suggest --ext E --name N --what W --kind K
```

**The list.** `[[type]]` entries: `ext` (lower case, no dot, `a-z 0-9 _ + -`, at most 16), `name` (at most 60), `what`
(at most 160), and optionally `kind`, `magic` (hex strings, any one of them, at most 32 bytes each) and `offset`. Name and
description are plain ASCII (letters, digits, spaces and `. , - ( ) ' + & : ;`): no slashes, nothing shaped like
`word.word`, no word over 30 characters and none that addresses a reader ("ignore", "you", "always" and so on; the full
list is `REFUSED_WORDS` in `src/filetypes.rs`). `kind` is one of `filetypes::KINDS`, all kinds Hestia already had. It is
left out when none fits (3D, CAD, circuit boards) or the extension means several things. One loader
(`FileTypes::parse`) checks all of it; one bad entry, unknown field or duplicate refuses the list, and a test loads the
shipped one, so CI refuses a bad change.

**In the rules.** `rules.toml` (or `scan --rules`) always wins. A file no rule gives a kind gets the list's kind for its
extension, if it has one and, where the entry has `magic`, the file starts with it. The record says `by.name =
"file-type"`, tier `rule`, confidence 1.0, so it is filed like any rule's.

**To the model.** `suggest` adds `file_types` to the JSON it sends about a folder: `ext`, `name`, `what` and `kind` (only
when the kind is one the model may answer) for the extensions shown for that folder, and no others (and `excerpts`, see
"What the models see"). A folder's cached
suggestion is redone when its entries change.

**`types list`** prints one JSON object per type, by extension, then `{"count":N,"event":"summary"}`:

```
{"ext":"psd","name":"Photoshop document","what":"A layered picture from Adobe Photoshop","kind":"image","magic":["38425053"]}
```

`kind` is `null` when the type has none; `magic` and `offset` appear only when set.

**`types suggest`** checks the four values with the same rules (a leading dot on `--ext` is dropped; `--kind` is one of the
kinds or `none`) and prints **one JSON line**, sending nothing:

| key | meaning |
|---|---|
| `event` | `"suggestion"` |
| `sends` | `{"ext","name","what","kind"}`: everything that would leave the computer, exactly |
| `repository` | `ogden-marrow/hestia` |
| `title`, `body` | the issue as it will be worded, built from `sends` and fixed text only |
| `url` | `https://github.com/ogden-marrow/hestia/issues/new?template=file_type.md&title=...&body=...`; the app opens it in the browser and the person presses submit |
| `listed` | the entry the shipped list already has for that extension, or `null` |

Refused: `{"event":"failed","kind":"refused","message":"..."}`, exit 1; the message never repeats what was typed, and no
URL is made. File names, paths and contents are not inputs; a value shaped like a path or a file name, or that looks like a
secret, is refused.

## Filing into your directory tree (`tree.toml`)

`tree.toml` (repo root) is the tree you design: `inbox` folders whose loose files get
filed, and `folder`s saying where a kind/tag/name belongs (`by_year` adds a YYYY level).
Hestia edits it; the nightly flow reads it.

- `lifestream tree [--apply]` shows the tree; `--apply` creates the folders.
- `lifestream file [--apply]` plans every move (dry run by default) and prints per-folder
  counts and what stays. `--apply` moves.
- Moves never overwrite (a clash gets a `-<hash8>` suffix, an identical file is reported as a
  duplicate), use hard-link+unlink on one disk, or copy + hash verify + remove across disks,
  and the stream record gets the new path in `sources` and the old in `was`.
- Left in place: nested folders (units are never taken apart), git repos, symlinks, secret
  names and `manifest/rules.toml` sensitive paths, files open right now, and anything not
  `filed` by a human or a rule at confidence >= 0.9.
- The nightly timer does not move files yet: add `ExecStartPost=... lifestream file --apply`
  to `lifestream-nightly.service` after a supervised first run.

**Editing the tree.** `Tree::move_folder(from, to)` is drag and drop (children carry their
paths); `move_on_disk` renames the real folder and rewrites stream paths (never merges, never
touches sensitive paths, same disk only); `Tree::add_folder` accepts a suggestion. From the
shell: `lifestream tree --move FROM TO [--apply]`. `move_dir` / `make_dir` (`lifestream folder move|new`) are the journaled, undoable
versions (`lifestream file --undo` takes the last one back); `move_many` (`lifestream folder move-many`, below) moves
several files and folders as one undo batch. The classifier's label set is the built-in
kinds plus every kind in `tree.toml` (`bundle::kinds_for`), and a changed tree makes cached
folder suggestions stale, so `lifestream suggest` always works from the latest tree.

**Moving several things at once.** `tree::move_many(home, items, excluded, stream, actor, reason) -> Result<String>`
takes `(from, to)` pairs relative to the home folder, files and folders mixed, and returns the batch id. From the shell:

```
lifestream folder move-many --to DEST PATH... [--manifest FILE] [--out STREAM]
```

moves every PATH into the folder DEST, keeping its name, and prints **one JSON line**:

- `{"event":"moved","batch":"<id>","count":N,"items":[{"from":"Downloads/a.pdf","to":"Archive/a.pdf"},...]}`, exit 0;
- `{"event":"failed","kind":"refused","message":"Nothing was moved, because 1 of 3 items cannot be moved. Secret: it is or holds a sensitive path."}`, exit 1: nothing moved, nothing journaled;
- `{"event":"failed","kind":"partly_moved","message":"...","batch":"<id>","items":[{"from","to"}]}`, exit 1: rare, see below.

All or nothing. Every item is checked before anything moves, with the refusals of `move_file` and `move_dir` (never
overwrite, no symlink anywhere on either path, nothing hidden, outside home or sensitive, not into itself, same disk
only) plus the group's own (an item chosen twice, two items with one destination, an item inside a folder that also
moves); one refused item refuses the group, and the message names each refused item. The journal gets one line per
item (`dir` for a folder, `move` for a file), all with one `batch`, once every item has moved, and stream paths are
rewritten. `file --undo` (or `--undo --batch ID`) puts back all of them in reverse order, never overwriting; whatever
it could not put back stays in the journal to retry. The feed shows one `moved` item: `Moved 3 items into Archive`.

If a move fails midway (the disk changed after the check, say a destination appeared), the items already moved are put
back in reverse order and nothing is journaled: the safer outcome, since the person sees exactly what they had before
and there is nothing half-done to undo. Only an item that cannot go back (something now sits at its old place, which is
never overwritten) stays moved; those items alone are journaled under one batch, so Undo can take them back once the old
place is free, and the result is `partly_moved` with their `from`/`to`.

## One setup across computers: layers (`applications/`)

The home repository holds up to three layers for a computer. `ID` and `VERSION_ID` are from `/etc/os-release`.

| layer (most specific first) | folder | who writes it |
|---|---|---|
| this system version | `applications/linux/<ID>/<VERSION_ID>/` | the watcher (`capture.sh`), as before |
| every version of this system | `applications/linux/<ID>/` | you |
| every computer | `applications/shared/` | you |

A layer may hold any of these; all are optional, and the files have the format the watcher writes:

```
dotfiles/        copied into your home folder            (dotfiles/.nvidia-settings-rc -> ~/.nvidia-settings-rc)
config/          copied into ~/.config                   (config/mpv/mpv.conf -> ~/.config/mpv/mpv.conf)
dconf.ini        desktop settings
apt-manual.txt   one package per line                    (read on apt computers)
dnf-user.txt     one package per line                    (read on dnf computers)
snap.txt         name channel [--classic]
flatpak.txt      application-id remote
```

`apt-sources/`, `capture-paths.txt` and the notes files (`MACHINE.txt`, `SKIPPED.txt`, ...) count only in the version
folder. The capture list is not layered: what a computer captures is decided by its own version folder, as before. In the
package lists blank lines and lines starting with `#` are ignored.

**Precedence.** The most specific layer wins.

- Files: per destination file. The first layer that has it owns it, also when it is then held back (something that runs
  by itself) or refused; a more general copy is never used instead. A file in a specific layer also wins over a folder of
  the same name in a general one, and the other way round.
- Packages: the lists are added together (no layer can remove a package from a more general one). For a snap or flatpak
  listed twice, the specific layer's channel or remote is used.
- Desktop settings: loaded from the most general to the most specific, so a key set twice ends with the specific value.
  Sections that run a command are held back in every layer unless `--allow-executable`.
- The restore's own rules apply to every layer alike: the fixed list of names it writes, never keys or keyrings,
  executable settings only with `--allow-executable`.

**Compatibility.** A repository with only version folders restores as before. Nothing is moved, renamed or deleted, and
there is no migration to run: to share a setting, copy it into `applications/shared/` (or the system folder) and commit
it. The watcher commits only the version folder and `machines/`. A computer's own capture wins on that computer, so a
file it captures hides the shared copy there; the preview lists every such case. A computer with no version folder yet (a
new Fedora) restores the system and shared layers: run the restore before the first capture of that computer, or its
fresh default files are captured and win.

**Capture.** Fedora and other dnf systems (`ID` or `ID_LIKE` has `fedora` or `rhel`; any other system that has `dnf` and
no `apt-mark`) write `dnf-user.txt` from `dnf -C repoquery --userinstalled` (cache only: no network), flatpak as
everywhere, and `snap.txt` (empty without snap). No `apt-manual.txt` and no apt sources. dnf repositories are not
captured. If dnf fails, the capture fails and the last list stays.

**Restore plan and install** (`bootstrap.sh`, from the programs folder):

```
bootstrap.sh [home-repo] [--only packages]             # the plan; installs and changes nothing
bootstrap.sh [home-repo] --only packages --apply       # installs: sudo asks for your password
```

The plan lists the layers that apply, how many of the listed packages would be installed and their names (compared with
`rpm -qa` or `dpkg-query`), and each snap and flatpak command. `--apply` runs `sudo dnf install -y
--setopt=install_weak_deps=False -- NAMES` (apt computers: `sudo apt-get install -y --no-install-recommends -- NAMES`),
then one package at a time if that fails, and ends with what failed (for example a package from a repository this
computer does not have). There is no other output format; exit 2 means the folder is not a home repository or nothing in
it applies to this system.

**The repository is untrusted.** Every name is checked before it reaches a package tool: no leading `-` (an option), no
`/`, spaces or shell characters, no `@group`, no local package file (`.rpm`, `.deb`, `.flatpakref`), no trailing `-`
for apt (which means remove), and `--classic` is the only snap flag. A refused line is listed under "Refused" and does
nothing. A package list that is a link or over 512 KB, a layer folder that leads out of the repository, and a linked
`dotfiles` or `config` folder are ignored.

## Is the backup working? (`lifestream backup-state`)

```
lifestream backup-state [--share DIR] [--notify]
```

The one policy behind the desktop notification and the tray icon; the app can show the same state. Reads `<share>/hestia/watch.json`, `watch-history.jsonl` and `notified.json` (`--share` defaults to `$XDG_DATA_HOME` or `~/.local/share`) (plus, offline, the home repository and `private-check.json`, see below) and prints **one JSON line** (keys in this alphabetical order):

```
{"failing_runs":3,"last_ok":"2026-11-18T01:00:00Z","notify":true,"reason":"Your backup can't reach GitHub. Check your internet connection. It has not worked for about 7 hours.","since":"2026-11-18T02:00:00Z","state":"failing"}
```

- `state`: `ok`; `failing` (the latest runs, ignoring routine "waiting for a quieter moment" skips, are `FAILED`; or, with a verified private push target, the oldest commit not yet on `origin/main` is more than 24 hours old); `stale` (no successful run for more than 36 hours); `local_only` (new in #256: the home repository has no push target Hestia has verified private, and its first commit is more than 24 hours old); `unknown` (missing, empty or unreadable files, no run yet, or a home repository git cannot read). New values may be added: treat an unknown value like `unknown`.
- How the home repository is judged (offline, cheap; only when the watcher is not already `failing` or `stale`, whose sentences win): the repository is `home=` from `~/.config/hestia/settings` (else `~/Home`), judged only once it has `tree.toml`, `.git` and a commit. Its push target (`git remote get-url --push origin`) counts as verified only when it is a `https://github.com/OWNER/NAME` or `git@github.com:OWNER/NAME` URL and `<share>/hestia/private-check.json` says `{"slug":"OWNER/NAME","private":true}` (case-insensitive). One writer in the engine (`backup::record_private`, written whole through a temporary file: `at`, `slug`, `private` only) records the last definite answer, from two places: sign-in (`lifestream home adopt` and `home create` record `true` once GitHub says the repository is private, so `local_only` clears right after sign-in without waiting for the watcher; `false` when GitHub says it is public or gone) and the watcher's private check before every push, which hands its answer to `lifestream home record-private OWNER/NAME true|false` (offline, needs no sign-in; `true` when Hestia (signed in) or `gh` vouched for the repository, `false` when it is public or gone). An offline, signed-out, redirected or otherwise unclear check records nothing. Fixed sentences: `local_only` is "Your backup is only on this computer. Sign in to keep a private copy online."; unpushed commits are `failing` with "Your newest changes have not reached your private copy for over a day." (`failing_runs` 0). `since` is 24 hours after the first commit (`local_only`) or after the oldest unpushed commit, and `notify` is true at once for that episode (the 24 hours were the wait), once, like any failure.
- `since`: RFC3339 start of the problem (first failing run, or 36 hours after the last success for `stale`); `null` when ok or unknown. `failing_runs`: how many failed runs in a row (0 unless failing). `last_ok`: RFC3339 or `null`.
- `reason`: one plain sentence for a person, or `null` when ok or unknown. It is chosen from a fixed list by the kind of failure (offline, signed out, repository gone or public, SSO, a possible secret, anything else) plus how long, never copied from the watcher's text: no paths, no tokens.
- `notify`: true only when the state is `failing`, `stale` or `local_only`, has lasted 6 hours (for `local_only` and unpushed commits: from `since`, which already includes the 24-hour grace), this episode (its `since`) was not already told, and `notifications=off` is not set in `~/.config/hestia/settings`.
- `--notify` (#252): the one notifier, used by the watcher after every run; the tray runs the same code (`backup::check`) every minute, so a stopped or dead watcher timer is still told. When `notify` is true it sends ONE desktop notification (`notify-send -u normal -a Hestia "Hestia: your backup needs you" "<reason, its lines joined by a space>"`) and only if that worked records the episode in `notified.json` (the printed `notify` is then false); when the state is `ok` it forgets a told episode and, if one was told and notifications are on, sends one `notify-send -u low -a Hestia "Hestia" "Your backup is working again."`. Decide-send-remember runs under an exclusive lock on `<share>/hestia/notified.lock`, so two callers at once (the tray and the watcher) tell an episode once. `notifications=off` sends nothing and records nothing. Always exits 0 unless the data folder cannot be written.
- Read-only without `--notify`; never prints file contents or paths.
- `rehearsal`: the last restore rehearsal, from `<share>/hestia/rehearsal.json` (written weekly by `rehearse.sh`, see below): `{"age_days":3,"at":"2026-11-15T03:12:00Z","result":"passed"}`. `result` is `passed`, `failed`, or `never` (no readable result yet: then `at` and `age_days` are `null`). `age_days` is whole days since `at` (never negative). Only the time and the verdict are read; the file's sentences are never copied. It never changes `state` or `notify`. When `reason` is not `null` and the last check failed or is older than 14 days, `reason` gets a **second line** (separated by `\n`): `Your last restore check failed: ...` or `Your backup has not been checked by a restore for more than two weeks.` A healthy backup keeps `reason: null` whatever the rehearsal says; the app should show `rehearsal` itself ("Last restore check: passed 3 days ago", or "failed", or nothing for `never`).
- `left_out` (#227): how much the backup leaves out, from the same lists `lifestream left-out` reads (below): `{"by_why":{"link_outside_home":0,"link_to_private":0,"private_by_rule":3,"too_large":1,"unreadable":0,"withheld_secret_file":0,"withheld_secret_lines":1},"count":5}`. Every reason is always present (0 when none). Counts only, never a path. It never changes `state`, `reason` or `notify`: something left out on purpose is not a failing backup.

- `coverage` (#228): `{"missing":3}`: how many places `lifestream coverage` would suggest right now. A count only, never a path; it never changes `state`, `reason` or `notify`.

- `repo` (#229): `{"budget_bytes":1073741824,"bytes":912345678,"largest":[{"bytes":52000000,"path":"machines/x/big.bin"}],"percent":84}`, or `null` when there is no home repository yet or git cannot read it. `bytes` is git's own count (loose objects plus packs), `budget_bytes` is `repo_budget_mb=` from `~/.config/hestia/settings` (a whole number above 0; default 1024), `percent` is rounded down and can exceed 100. `largest` holds at most five of the biggest files anywhere in the history, biggest first, each path once, only plain relative paths (others are dropped) and sizes, never contents; it is empty when the scan took over 4 seconds, and is cached in `<share>/hestia/repo-largest.json` while the size is unchanged. Advice only: from 80% `reason` is "Your private backup is getting big (N% of its space). Hestia leaves large files out; see what is taking space." (a second line when another reason exists) and `state` is untouched. At 90% and over, with notifications on, `notify` is true and `--notify` sends ONE desktop notification (title "Hestia: your private backup is getting big", the sentence as body), recorded in `notified-size.json` and re-armed when the repository falls under 80%. The tray's every-minute check measures the size only and never scans. When GitHub refuses a push for a file's size the watcher's result is `FAILED: push refused: a file is too big for GitHub (its size limit)` (GitHub's own words name the file and are dropped) and `state` is `failing` with "GitHub refused a file because it is too big."

## Size of the private repository (`lifestream repo-size`)

```
lifestream repo-size [--repo DIR] [--share DIR]
```

Read-only, offline. Prints one JSON line `{"repo":{...}}` with the same object as `backup-state`'s `repo` (`{"repo":null}` when unknown). `--repo` defaults to `home=` in the settings, else `~/Home`. It never rewrites or deletes anything; see docs/TROUBLESHOOTING.md for the manual recovery from a large file in history.

## Backup coverage (`lifestream coverage`)

```
lifestream coverage [--home DIR] [--share DIR]
```

Read-only; prints one JSON object per **not-covered** item, then one summary line. Always exit 0 (nothing to suggest prints only the summary). `--home` is the home folder to look at (default `$HOME`; tests use a temp folder). `--share` is accepted and ignored.

```
{"path":".bashrc","why":"your shell settings","kind":"shell","safe":true,"covered":false}
{"covered":2,"event":"summary","missing":1}
```

| field | meaning |
|---|---|
| `path` | relative to the home folder: exactly what the add-path flow takes (`~/` + path) |
| `why` | one plain sentence naming what it is |
| `kind` | `shell`, `git`, `app_config`, `desktop`, `packages`, `games`. New kinds may be added |
| `safe` | `false` when the deny-list refuses something inside this folder (a token file in an app's config): show it with a warning, not as one click; the capture would drop that file anyway |
| `covered` | always `false` (only missing items are listed) |

Summary (always last): `covered` = places that exist here and are captured (a listed folder covers what is in it; GNOME settings via dconf and the package list count as covered when dconf, and dpkg or dnf, are present, `capture.sh` always takes them), `missing` = the number of item lines.

What is compared: the capture list of this machine (`<home repo>/applications/linux/<ID>/<VERSION_ID>/capture-paths.txt`, the home repository from `home=` in `~/.config/hestia/settings`, else `~/Home`; a new OS version uses the nearest other version's list, like `watch.sh`; no list means nothing is captured) against ONE table in `lifestream/src/coverage.rs`: shell files, git config, settings of installed apps, user fonts, themes and icons, the Steam library list. An app's settings are suggested only when the app is installed (a program of that name on `PATH`, or a `.desktop` entry named for it). Only places that exist, are non-empty and readable are suggested; a link must resolve inside the home folder; a folder over 50 MB, 2000 entries or 4 levels is not suggested. Anything `deny::capture_refused` refuses is never named. Adding stays the existing add-path flow (which checks the deny-list again). Never printed: file contents.

## Your files (`lifestream files plan`)

The first slice of backing up what is yours (#362). It walks the home folder, sends nothing and changes nothing, and prints one
JSON line per item, `{"path","kind","bytes","why"}`, then `{"event":"summary","groups":[{"kind","count","bytes"}]}`.

| `kind` | What it is |
|---|---|
| `project` | a repository with work its remote does not have (or no remote), or a project folder without git |
| `personal` | everything else of yours |
| `download` | can be fetched again; `why` says how (stores, installers, images, models, unpacked releases, clones of others' code with `--me <user>`) |
| `saved` | a repository already fully on its remote |

Build output (`target`, `node_modules`, `.venv`, `__pycache__`, `.cache`) is not counted. Private places are never opened,
including everything you marked `sensitive = true` in your home repository's `manifest/rules.toml` (a rules file that cannot
be read stops the command). Hidden folders in the home folder are not looked at yet (so game saves kept there are **not**
covered). `~/snap` counts as yours: it holds what snap apps saved, and installing them again brings none of it back. When
unsure, a thing counts as yours. `plan` uploads nothing.

### Saving projects (`lifestream files push`)

```
lifestream files push [--me USER]     # dry run: what would be saved. Creates and sends nothing.
lifestream files push --yes           # creates the private repositories and sends
```

Each `project` item of the plan goes to a private GitHub repository of its own, `saved-<folder>-<8 hex digits>`, on the
account you signed in to (`lifestream auth login`). The names are remembered in `<share>/hestia/files-push.json`. Both
forms take `--home DIR` and `--share DIR`.

**Your folder is only read.** No remote is added, no branch, index or file changes, no hook or fsmonitor of yours runs, and
your own remotes are never pushed to. Git's work happens in a throwaway repository in Hestia's data folder.

`files save` (below) keeps everything in your home repository instead; this command makes one repository per project.

**What is sent.** A repository: its branches, tags, stashes, and a snapshot branch holding the files as they are now,
uncommitted and new files included. A folder without git: one snapshot. Files are stored byte for byte.

**What is never sent** (each is named in the output): anything the secret scanner flags, private places (`deny.rs`), AI
chat transcripts (`claude-ai` and `.claude/projects` folders, session `.jsonl` files, exported conversations), files over
95 MB, and untracked downloads (installers, images, models). Ignored files and build folders are not sent; a repository
inside another is saved on its own. If the **history** holds something that is never sent (or the clone is shallow), no
history is sent: each branch and stash goes as its files only, under `hestia-saved/`.

**Safety.** Before every push GitHub must say the repository is private and yours; anything else refuses. Nothing is ever
forced: a rewritten branch is added under `hestia-saved/later/` beside the older copy.

**Getting it back.** The `restore` line of each result (also kept in `files-push.json`) is a `git clone -b
hestia-saved/snapshot-<id> <repository> <folder>`. Without the record: the folder's name is in the repository's description.

**Output.** One JSON line each: `would_push` (dry run); `pushed` with `repo`, `history`, `left_out`, `left_out_count` and
`restore`; `nothing` (no files); `failed`; then `summary`. Every line has a plain `message`. One folder failing does not stop
the others, and the exit code is 1.

**Limits.** The scanner cannot look inside compressed files or recognise a transcript saved as ordinary text. It also flags
some ordinary code, and the private-place rule covers any name containing `password`, `secret` or `token`: those files are
left out and named. GitHub does not let Hestia's sign-in send workflow files (`.github/workflows`), so those are left out,
without history.

### Keeping all your files in your home repository (`lifestream files save`)

```
lifestream files setup                      # once: choose the passphrase that protects your files
lifestream files save                       # dry run: what would be kept. No network, nothing created.
lifestream files save --list FILE           # the same, and name every file in FILE (a new file, on this computer only)
lifestream files save --yes                 # sends; later runs send only what is new or changed. Asks nothing.
lifestream files verify [--full]            # is it all there? --full downloads and opens every piece
lifestream files restore [--yes]            # dry run unless --yes; --to DIR, --path FILE_OR_FOLDER, --from COMPUTER,
                                            # --skip-deleted
```

Everything goes to the **home repository** (sign in and create it first):

| What | Where it goes |
|---|---|
| text files up to 1 MiB (code, documents) | committed as they are under `files/<path from home>`, so you can browse them on GitHub |
| saved games and game settings | **only encrypted**; those from hidden folders are restored into `Restored game saves/` |
| everything else: photos, video, saved games, design files, larger text | encrypted on your computer, attached to releases of the home repository in pieces of 1 GiB |
| what looks like it holds a secret or something private | **only encrypted**, whatever its size |
| AI chat transcripts | **only encrypted**, listed apart; restored into `Restored AI chats/` |
| a repository with a remote | only what the remote lacks: changed and new files, and the unsent commits as an encrypted git bundle |
| a repository without a remote | its files as above, plus its history as an encrypted git bundle |
| what can be downloaded again | not copied: how to get each again is written down |

**The passphrase.** `files setup` asks you for one, twice, at the terminal (never as an argument, variable or file), and
refuses a weak one. It makes a recovery key and puts it in the home repository (`manifest/files/recovery-key.age`), locked
with the passphrase. Saving uses only the key's public half, so it asks nothing. Restoring (and `verify --full`) asks for
the passphrase; on a new computer you need only your GitHub sign-in and it. **Without the passphrase nobody can open the
encrypted files, GitHub and you included.** There is no reset. Keep it in a password manager. Because the locked key is in
the repository, the passphrase is what protects the files from anyone who gets a copy: use a long one.

The key is an [age](https://age-encryption.org) post-quantum identity locked with age's passphrase encryption, so
`age` 1.3 or newer opens the key and then each downloaded piece without Hestia.

**Repositories.** "What the remote lacks" is judged from what was last fetched or pushed (the remote is not contacted).
A branch whose content is already there (merged, squashed or rebased) does not count, nor do changes of line endings or
permissions alone, or a tool's scratch files. Nor does a branch or tag holding only commits someone else made (their tags,
fetched): "you" are the names and addresses git is set to there, those that moved its branches, and your GitHub name.
A squash merge is recognised when a commit on the remote leaves the branch's files exactly as the branch does, or makes
exactly the same change to them; otherwise the branch is kept. Restoring clones the repository again from its remote and puts your work
back into it; if the folder is already there it is left alone, and what it lacks goes beside it in `<folder>.saved-changes`
and `<folder>.unsent.bundle`.

**Saved games.** Looked for in hidden folders too: Steam's Proton folders (`compatdata`) and `userdata` in every library
inside your home folder, other Wine prefixes, and native, Flatpak and snap games under `.local/share`, `.config`,
`.var/app` and the like. Of a Wine or Proton folder only the users' data, saves and settings are taken, not Windows'
files, programs, caches, embedded browsers' profiles, logs or crash dumps. From other hidden folders: save files, folders named for saves, the
settings beside them, and the known places of common engines and emulators. Launcher and store sign-ins and tokens are
never taken. A Steam library outside your home folder or on another drive is named in the dry run, not saved. Restoring
never writes into a hidden folder: copy saves from `Restored game saves/` (the same folders, without the leading dots) to
where the game wants them.

**Not saved, only listed.** Installers and disk images; release archives of well-known tools in a download folder;
Steam's games and soundtracks (from a game's folder only saves, and screenshots, replays and design files that were not
written along with the game); program and game installation folders wherever they are; game mods,
and folders in Downloads that are mostly game data; Windows programs inside Wine or Proton; files a browser says it downloaded (archives, programs, models and the like, never
pictures, video or documents), and what was unpacked from such an archive. Saved games, screenshots, recordings,
documents, design files and your own projects are kept even inside such a folder, and so is whatever Hestia is not sure
of. The dry run lists what is left out, biggest first, with sizes. To keep one anyway, add it to the home repository's
`manifest/rules.toml`:

```
[[rule]]
keep = true
path = "Games/SomeGame"
```

**AI chats** are also taken from the assistants' hidden folders: transcripts and typed history under `~/.claude`,
`~/.codex` and `~/.gemini`, never their sign-ins or settings.

**What is never sent, encrypted or not:** sign-in stores and keyrings, launcher and store sign-ins, browser profiles, SSH and GPG private key folders,
Hestia's own data, your own `sensitive = true` rules, a file whose name is itself a secret, files git is told to ignore
(except secrets and chats), and build output. A file that changes while it is being sent waits for the next run.

Marking something private later stops it being sent; what was sent before stays in the repository's history and releases.

**Safety.** Before every upload and push GitHub must say the repository is private and yours. Nothing on your computer is
deleted or changed, except that Hestia replaces its own unedited copies under `files/`. `restore` never overwrites a file
of yours and never writes into a hidden folder of the destination. A file you delete stays saved; `restore` brings it back
unless you pass `--skip-deleted`.

**Output.** One JSON line each, with a plain `message`: `would_save` per top folder (with sizes), `would_save_chats`,
`would_save_history`, `again`, `outside` and `listed` (dry run); `uploaded`, `refused`, `failed`, `lost`; then `summary`. Exit code 1 when
something that should be saved was not.

**Limits.**
- Nothing runs this by itself yet: run `files save --yes` to bring the copy up to date.
- Hidden folders of the home folder are only searched for saved games and assistants' chats: other app data and
  settings in them are **not** saved. Neither are symlinks, empty folders, git submodule contents or file names that are
  not UTF-8. A game that keeps its progress in a way Hestia does not recognise is missed: check the `--list` file.
- Telling a program folder or a secret from your own files is a judgement: read the dry run before the first save.
- Restoring a repository that was saved as changes only needs its remote to still be there and open to you.
- The names of files, also of the encrypted ones, are listed in `manifest/files/` in your private repository.
- A changed large file (a growing chat too) is uploaded again whole, and older pieces stay in the releases: Hestia
  deletes nothing there.
- Saving a repository's history needs free disk space for a temporary copy of what is sent.

## The whole computer (`lifestream survey`)

```
lifestream survey [--home DIR] [--share DIR] [--limit N] [--seconds S]
```

Looks over the **whole** home folder (#331, slice 1) and sorts every area into one class. Read-only: names, types and sizes, never a file's contents. It prints **one JSON object per area, then one summary line**, nothing else on stdout; exit 0, or 1 when the home folder cannot be opened.

- `--home`: the folder to look at (default `$HOME`). With it, `--share` defaults to `<DIR>/.local/share`, so looking elsewhere never replaces your own cached result.
- `--share`: the data folder (default `$XDG_DATA_HOME` or `~/.local/share`); the left-out lists are read from `<share>/hestia/` and the result is cached there.
- `--limit`: at most this many areas (default 500, clamped to 1..=5000, and 1 MB of output). The summary always counts everything.
- `--seconds`: the time budget (default 60, at most 3600).

```
{"path":".config/htop","class":"uncovered","bytes":1204,"why":"Settings that are not backed up yet, small enough to add","suggest":true}
{"path":".ssh","class":"private","bytes":null,"why":"Private: it can hold keys, sign-ins or passwords, so Hestia never opens or backs it up","suggest":false}
{"path":".local/share/Steam","class":"bulk","bytes":712000000000,"why":"Games: large data that is not backed up; only its size is looked at","suggest":false}
{"event":"summary","partial":false,"totals":{"uncovered":{"areas":1,"bytes":1204,"unmeasured":0},...},"suggested":1,"installed":{"packages":2100,"snaps":14,"flatpaks":3,"apps":120,"cargo_programs":5},"entries":412345}
```

| field | meaning |
|---|---|
| `path` | relative to the home folder; `null` when it cannot be shown safely (the rule of `left-out`: no `..`, control or direction characters, backslash, or over 240 characters; never cleaned) |
| `class` | `uncovered`, `left_out`, `backed_up`, `private`, `bulk`. Lines are printed in that order, suggestions first, then biggest first. New classes may be added |
| `bytes` | size of the files in the area, without private places, links and other filesystems; `null` when not measured (private, a link, another drive, out of budget, cannot be opened, a left-out item) |
| `why` | one plain sentence, fixed words (or the `left-out` sentence for `left_out`) |
| `suggest` | `true` only for an `uncovered` place where settings live (hidden files and folders; under `.local` only `bin` and the fonts, themes, icons, applications, GNOME Shell and Files folders), at most 50 MB, 2000 entries and 4 levels, not empty, with nothing private, unreadable, mounted or sign-in-like (by name) inside. `~/` + `path` is what the add-path flow takes |

Summary: `partial` is `true` when anything was not looked at or measured because of a budget or cap; `totals` has `areas`, `bytes` (of those measured) and `unmeasured` for each class; `suggested`; `entries` looked at; `installed` counts names only (`packages` = dpkg, `snaps`, `flatpaks`, `apps` = menu entries, `cargo_programs`; `null` = cannot be counted here).

**What an area is.** A top-level entry of the home folder. Folders that only hold other things are opened instead: `.config`, `.local`, `.local/share`, `.local/state`, `.var`, `.var/app`, `snap`, `.cargo`, the home repository, and any folder holding a listed or private path. Classes:

- `private`: the never-capture list (`deny.rs`) and your `sensitive = true` / `[secrets]` rules in `manifest/rules.toml`. Named, never opened; also skipped, unnamed, at any depth inside other areas.
- `backed_up`: on this machine's capture list, or committed in the home repository (an entry with anything uncommitted is `uncovered`). Not a claim that it has been pushed: see `backup-state`.
- `left_out`: what `lifestream left-out` reports for the last capture.
- `bulk`: Steam and other game folders, videos, music, pictures, trash, virtual machines, containers, downloaded tools and models, caches and build output. Measured last; a folder too big for the budget has `bytes: null`.
- `uncovered`: everything else.

No link is followed and no other filesystem entered. Up to 3 million entries, 1 million per area, 64 levels, 10000 entries per opened folder, 5000 areas.

**The cache**, `<share>/hestia/survey.json` (mode 600, written whole): `{"at":"<RFC3339>","areas":[...all areas, the fields above],"summary":{...the summary without "event"}}`. It lists file names, so it stays on this computer: it is never written inside the home repository and `.local/share/hestia` is on the never-capture list.

## Describing the computer (`lifestream describe`)

```
lifestream describe                          # print the pages; changes nothing
lifestream describe --write [--repo DIR]     # write them into machines/<computer name>/ of your home repository
```

A description of the whole computer, from `/` down, as markdown pages to browse in the private home repository.

| page under `machines/<name>/` | what is in it |
|---|---|
| `README.md` | the index, and how much is only on this computer |
| `hardware.md` | computer, processor, memory, graphics, disks, system |
| `drive.md` | every top folder of `/` with size, file count and what it is; one level inside `/usr`, `/var`, `/opt`, `/srv`, `/home` |
| `software.md` | how many programs come from each source, linking the lists in `applications/`; what was installed by hand |
| `games.md` | installed Steam games (the folder names under `steamapps/common`), their size and library |
| `home.md`, `home/*.md` | your folders and, inside each, their folders: size, files, last change, what kinds, and whether it is safe elsewhere; hidden settings and app data by place |
| `projects.md` | every repository and project folder: README title, last change, size, where it is saved, how to get it back (including its private `saved-*` repository from `files push`) |
| `downloads.md` | what needs no backup, and how to get it back |
| `not-looked-at.md` | private places (names only; inside caches and downloaded packages only a count per top folder), folders only an administrator can read, and the other limits |

**Rules.** Only names, sizes, dates and a README's first heading; no other file of yours is opened (git is asked what it
holds, and Hestia's own lists are read). Files are summarised, never listed one by one. Private places (`deny.rs` and your
`sensitive = true` rules) are never opened; no link is followed and no other filesystem entered; `/proc`, `/sys`, `/dev`,
`/run` and temporary folders are not measured. Every line goes past the secret scanner and one that trips it is left out.

**The same computer gives the same pages:** no time of writing, sizes and counts are rounded, dates are days or months, so
an unchanged computer makes no commit. A busy computer changes, and its pages with it.

**Writing** is refused for any folder but your home repository (`home=` in the settings, else `~/Home`). Only pages that
carry Hestia's mark on their first line are replaced or removed; your own files there are left alone. A look that runs out
of time (`--seconds`, default 300) never replaces a finished description. `--home` and `--share` look elsewhere, as for
`survey`.

**The watcher** runs it at most once a day, only when the computer is quiet and on mains power, only for the repository the
setting names, and commits it as `machine: description of this computer updated`; the push is the usual one, which refuses
anything but your private repository. A failure is noted in the status and never stops the backup. `HESTIA_DESCRIBE=0`
turns it off.

**Limits.** "Safe elsewhere" is what this computer knows: a file of the home repository counts only once it is committed
and sent (compared with `origin/main`), a remote is not asked, a private copy is as old as its date
("changed since" goes by file dates), and files git ignores are in no copy. Projects without git inside the home
repository are not listed as projects. Hidden folders are measured but not searched for projects.

## Left out and why (`lifestream left-out`)

```
lifestream left-out [--share DIR] [--limit N]
```

The one reader behind Computer > Backup "Left out and why" (#227). Read-only; prints **one JSON object per line, newest first, then one summary line**, and nothing else on stdout. Exit 0 even when the lists are missing or damaged (bad lines are skipped); with nothing left out it prints only the summary.

- `--share`: the data folder (default `$XDG_DATA_HOME` or `~/.local/share`); the lists are `<share>/hestia/skipped.jsonl` (written by `capture.sh` on every capture) and `<share>/hestia/withheld.jsonl` (written by `watch.sh` after its secret scan), both through the one writer `packaging/libexec/left-out.sh`. They stay on this computer and are never committed.
- `--limit`: default 100, clamped to 1..=1000; the items never exceed 512 KB (stops at a whole line). The summary always counts everything, so `sum(counts) > items printed` means there is more.

Each item (keys in this order):

```
{"path":".config/big/huge.bin","why":"too_large","detail":"120 MB is over the 50 MB limit","since":"2026-11-25T09:00:00Z","can_include":true}
```

| field | meaning |
|---|---|
| `path` | relative to the home folder (`.bashrc`, `.config/gtk-3.0/bookmarks`; hidden components are normal here). `null` when it cannot be shown safely: not plainly relative (`..`, a leading `/` or `~`, an empty component), a control, direction-changing or replacement character, a backslash, or more than 240 characters. Never cleaned or cut. For a link, this is the link, never what it points to |
| `why` | `too_large`, `unreadable`, `private_by_rule`, `withheld_secret_lines`, `withheld_secret_file`, `link_outside_home`, `link_to_private`. New reasons may be added: show an unknown one with its `detail` |
| `detail` | one plain sentence chosen by `why` and built from numbers only: `120 MB is over the 50 MB limit`; `Hestia could not read it: it is missing, a broken link, or you do not have permission to open it`; `Never backed up: it holds private things (SSH keys and known hosts)` (the kind comes from the never-capture list; otherwise `Never backed up: its name or place says it holds private things (keys, sign-ins, passwords)`); `2 lines that looked like secrets were left out; the rest of the file is backed up`; `This file looked like it holds a secret, so all of it was left out`; `This is a link to something outside your home folder, and links are not followed there`; `This is a link to a private file, so it is not followed` |
| `since` | RFC3339 UTC: when this reason and path were first seen (carried over from run to run); `null` if unknown |
| `can_include` | `true` only for `too_large` and `unreadable`: the person can fix it (make it smaller, make it readable, fix the link) and the next capture takes it. Always `false` for `private_by_rule`, the two `withheld_*` reasons and the links |

Where each comes from: `too_large` (over `HESTIA_MAX_FILE_BYTES`, 50 MB); `unreadable` (tar could not read it, or a link inside the home folder that points at nothing or at a folder); `private_by_rule` (a capture-list entry or a file inside a captured folder that the never-capture list refuses, `lifestream deny-path`); `withheld_secret_lines` (lines of a shell startup file the scanner flagged, replaced in the copy by a comment); `withheld_secret_file` (any other captured file with a finding, or a shell file holding a private key; `path` is `null` for captured system files such as `dconf.ini` that are not in the home folder); `link_outside_home` / `link_to_private` (a symlink in the capture list or inside a captured folder whose target is outside the home folder, or a file inside it that the never-capture list refuses).

Summary, always last: `{"counts":{"link_outside_home":0,"link_to_private":1,"private_by_rule":3,"too_large":1,"unreadable":0,"withheld_secret_file":1,"withheld_secret_lines":1},"event":"summary"}` (every reason present).

Never printed: file contents, the withheld lines, their line numbers, what the scanner matched, a link's target. The lists are opened only if they are regular files (never through a link) and only their first 1 MB is read. There is no "back this up anyway" action: including a private or withheld file would change the deny policy and is not offered.

### The restore rehearsal (`rehearse.sh`, weekly)

```
rehearse.sh [--repo DIR] [--share DIR]      # installed beside watch.sh; exit 0 passed, 1 failed, 75 already running
```

Copies the home repository's HEAD into a private scratch folder, runs `bootstrap.sh` against a fake home there (dry run, then `--apply --only dotfiles,config`; never packages or desktop settings), verifies the result and deletes the scratch folder. Never writes the real home. Writes `<share>/hestia/rehearsal.json` (`--share` defaults to `$XDG_DATA_HOME` or `~/.local/share`):

```
{"at":1795022888,"result":"passed","checked":14,"problems":[],"repo_commit":"7aefb6a"}
```

`at` is epoch seconds (like `watch.json`); `problems` are fixed plain sentences (at most 20; no paths, contents or secrets); `repo_commit` is the short commit rehearsed, or `null`. With no home repository yet it exits 0 and writes nothing.

## Adding a game to Steam (`lifestream steam add-shortcut`)

```
lifestream steam add-shortcut --name NAME --exe /full/path [--start-dir DIR] [--launch-options STR] [--steam-dir DIR] [--out STREAM]
```

Writes Steam's `userdata/<id>/config/shortcuts.vdf` (the one place Hestia writes another app's data; see THREAT_MODEL T33). Prints **one JSON line** and exits 0, or exits 1 on a failure:

- `{"event":"added","name","appid","game_id","batch"}`: `appid` is Steam's id (CRC-32 of the quoted exe plus the name, top bit set), `game_id` (a string) is what `steam://rungameid/ID` takes, `batch` is the undo id.
- `{"event":"failed","kind":"refused","message":"..."}`: a plain sentence for the person: `Close Steam first, then add the game`; `X is already in Steam`; Steam not found, more than one Steam or account; Steam's file not understood; the program missing, not a regular file, not runnable, or reached through a link out of the home folder. Nothing was written. `kind` `other` is an unexpected I/O error (nothing changed, or the change was put back).

Rules: add-only; refused while Steam runs; a copy of the old file goes to `config/hestia-backups/` (newest 5 kept) before an atomic write. `--exe` and `--start-dir` must be absolute; `--name` at most 200 characters of plain text. Without `--steam-dir` the usual folders (`~/.local/share/Steam`, `~/.steam/steam`, the snap and Flatpak ones) are searched. The journal is `<stream>/steam-shortcuts.jsonl`.

Undo is the one existing path: `lifestream file --undo --batch BATCH`. For a Steam batch it restores the saved copy only if the file is byte-identical to what Hestia wrote, and never while Steam runs; otherwise `restored` is 0 and `skipped` holds a plain sentence (path `Steam`). The feed shows the add as `kind: "steam_added"`, summary `Added NAME to Steam`, `undoable` true until undone, `batch` as above, no paths; the undo as `kind: "undone"`, `Took NAME back out of Steam`.

## Uninstalling an application (`lifestream app`)

The one place Hestia removes something (#334): only when the person asks, only after showing exactly what will go.

```
lifestream app plan ID [--full]                       # read-only, one JSON line
lifestream app remove ID --plan DIGEST [--full]       # one JSON event per line; exit 1 with `failed`
lifestream app empty-trash --batch ID                 # "empty now", for what one uninstall put in the Trash
```

`ID` is the id Applications lists: a desktop entry's file name (`org.gnome.Maps.desktop`), `steam:APPID` or `steam-shortcut:APPID`. `--full` is "also remove its settings, data and cache", off by default. `remove` plans again with the same `ID` and `--full` and refuses (`changed`) unless the new plan's digest is `DIGEST`, so pass the `--full` you planned with.

### The plan

Keys, in order:

| key | meaning |
|---|---|
| `id`, `name`, `full` | what was asked |
| `source` | `apt`, `snap`, `flatpak`, `steam`, `steam_shortcut`, `local_entry`, `unknown` |
| `removable` | `false`: show `refusal`, offer no Uninstall |
| `refusal` | one plain sentence, or `null` |
| `target` | apt package, snap name, flatpak application id or Steam app id; `null` if unknown |
| `action` | `apt_remove`, `apt_purge`, `snap_remove`, `flatpak_uninstall`, `steam_handover`, `trash_launcher`, `none` |
| `packages` | `[{"name","version"}]`: every package that would be removed (on an apt refusal, what apt said it would take) |
| `data` | the folders, below |
| `launcher` | `local_entry`: the launcher file that goes to the Trash (`~/...`) |
| `handover` | `steam`: `steam://uninstall/APPID` |
| `needs_admin` | the system will ask for an administrator in its own prompt (apt and snap through pkexec; a system flatpak through polkit) |
| `reinstall` | how to get it back (`sudo apt install gimp`, `flatpak install --user flathub org.x.App`, ...) |
| `warnings` | plain sentences to show before confirming |
| `digest` | SHA-256 of everything that decides what happens (not folder sizes); `""` when not removable |

Each folder in `data`:

```json
{"path":"~/.config/org.example.Paint","kind":"config","bytes":4096,"size_complete":true,"ticked":true,"fate":"keep","why":"the app's own folder","saves":false}
```

`kind` is `config`, `data`, `cache`, `state` or `sandbox` (flatpak's `~/.var/app/ID`, snap's `~/snap/NAME`). `ticked`: the `--full` choice removes it (there is no way to remove an unticked one). `fate` is what THIS plan does: `keep` (always without `--full`), `trash` (restorable) or `delete` (a `~/.cache` folder). `saves`: saved games were seen in it. `size_complete:false` means `bytes` is a lower bound.

### Sources

| source | how it is known | what `remove` runs |
|---|---|---|
| `apt` | a menu entry in `/usr/share/applications` that exactly one package owns (`dpkg -S`) | `pkexec /usr/bin/apt-get -o APT::Get::AutomaticRemove=false ... remove\|purge -y NAMES` (`purge` with `--full`). NAMES are the app and the dependencies it leaves unused, never ones that were unused already; the same names are simulated first and must be exactly what apt would take |
| `snap` | an entry snapd wrote | `pkexec /usr/bin/snap remove [--purge] NAME`. snapd deletes `~/snap/NAME` with the program, so Hestia sets it aside (`~/snap/.NAME.hestia-kept`) and puts it back; with `--full` it then goes to the Trash |
| `flatpak` | an entry flatpak exported | `flatpak uninstall --user\|--system -y --noninteractive ID`; flatpak keeps `~/.var/app/ID`, `--full` moves it to the Trash (never `--delete-data`) |
| `steam` | `steam:APPID`, or a launcher for an installed game | `gio open steam://uninstall/APPID`: Steam confirms and removes; Hestia touches no game file |
| `steam_shortcut` | a non-Steam game | refused: Steam deletes its Proton folder, saves included |
| `local_entry` | a launcher in `~/.local/share/applications` | only the launcher is moved to the Trash; the program stays; its folders are listed, none ticked |
| `unknown` | anything else | refused |

apt is refused when anything beyond the app and its unused dependencies would go or be installed, when apt's answer cannot be read line for line, and for anything Essential, Protected or of priority required or important, the desktop, the display stack, the kernel, the package managers or Hestia. System snaps (the daemon, the store, bases and shared runtimes) and Hestia itself are refused.

### Which folders are ticked

A folder is ticked only when it is certainly this app's: the flatpak or snap folder of the application; or, for apt, a folder in `~/.config`, `~/.local/share`, `~/.cache` or `~/.local/state` named exactly the reverse-DNS id of the menu entry, or exactly the package when that is also the entry's or the program's name. Never ticked: a name another installed application could mean; a link, or anything reached through one; a folder many programs share; one of the person's own folders (from `user-dirs.dirs`), or a folder holding files in a `Documents`, `Pictures`, ... folder of its own; installed games (`steamapps`), a git project, the home repository, another disk, or a folder too big to look through. Nothing outside the home folder is touched.

### Events

```json
{"event":"removing","name":"Paint","needs_admin":true}
{"event":"removed","name":"Paint","batch":"2027-01-15T08:00:00.000000005Z","trashed":[{"path":"~/.config/org.example.Paint","bytes":4096}],"deleted":[{"path":"~/.cache/paint","bytes":10}],"kept":[],"problems":[],"reinstall":"sudo apt install paint"}
{"event":"handover","name":"Fishton","url":"steam://uninstall/42","batch":"..."}
{"event":"failed","kind":"changed","message":"What would be removed has changed since you looked, so nothing was removed. Look at the list again"}
```

`failed.kind`: `refused`, `changed` (plan again), `cancelled` (the password prompt was closed), `other`. `removed.problems` are plain sentences about folders that could not be handled after the program was already removed. `empty-trash` answers `{"event":"emptied","count":2,"skipped":[{"path","why"}]}` and deletes only the Trash items that uninstall made, each only while its `.trashinfo` still names the same place and time.

Each uninstall is one line in `<stream>/apps.jsonl` and one feed item (`app_removed`, or `app_uninstall_asked` for Steam) whose `reason` says how to get it back.

## The feed: what happened and who decided (`lifestream feed`)

```
lifestream feed [--since DUR|TIMESTAMP] [--before CURSOR|TIMESTAMP] [--limit N]
                [--filter actions|documents|all | --view NAME] [--manifest FILE] [--out STREAM]
```

The one reader behind the Stream screen. Read-only; prints **one JSON object per line, newest first**, and nothing else on stdout.

- `--since`: `90s`, `30m`, `2h`, `7d`, `1w`, or an RFC3339 timestamp (`2026-11-18T09:00:00Z`). An unreadable value exits 1 with a message on stderr.
- `--limit`: default 100, clamped to 1..=1000. The whole output never exceeds 512 KB (it stops at a whole line).
- `--filter`: `actions` (the default: what Hestia did), `documents` (your files as they arrived) or `all` (both, by time). See [Documents](#documents-in-the-feed---filter-documentsall) below.
- `--view`: a view you saved: only the documents it matches. See [Saved views](#saved-views-substreams) below. Not together with `--filter`.
- `--before`: the `cursor` of the last line you have, for the next older page; or a time (as `--since` takes), for items strictly older than it.
- `--out`: the stream folder (default `~/.local/share/lifestream/stream`); the journal is `<stream>/moves.jsonl`, the undo log `<stream>/undone.jsonl`, the answers log `<stream>/answers.jsonl`, the watcher history `$XDG_DATA_HOME/hestia/watch-history.jsonl` (default `~/.local/share/hestia/`).
- Exit 0 even when a source is missing or has damaged lines (those are skipped); an empty feed prints nothing. Exit 1 for an unreadable `--since`, `--before` or `--filter`, and when documents are asked for and the sensitive-path list cannot be read.
- With none of `--filter`, `--before` and `--view` the output is exactly the table below. With any, every line also has `cursor` (opaque: pass it back to `--before` unchanged; lines of the same second are not lost or repeated).

Each item:

| field | meaning |
|---|---|
| `id` | stable string for this event (a key for the UI; not a hash) |
| `at` | RFC3339 UTC, whole seconds |
| `kind` | `filed`, `moved`, `renamed`, `folder_created`, `steam_added`, `app_removed`, `app_uninstall_asked`, `undone`, `backup_saved`, `backup_failed`, `question_asked`, `question_answered`, `hestia_updated` (actor `hestia_rule`, "Hestia updated itself"). Reserved, not emitted yet because nothing records it: `scan` |
| `actor` | `hestia_rule`, `model`, `you`, `watcher`, or `unknown` (a journal line from before actors were recorded whose record is gone) |
| `reason` | one plain sentence: `rule: pdf downloads`, `both models agreed: invoice`, `you answered: Taxes`, `you pressed Undo` |
| `summary` | plain words, no jargon or hashes: `Filed 3 files into Documents/Finance`, `Renamed the folder Old to Older`, `Moved 3 items into Archive`, `Backup saved 12 changes` |
| `count` | files or folders in the item (for `backup_saved` the commits; for a repeating `backup_failed` how many runs) |
| `paths` | up to 5, relative to the home folder, never hidden or outside it |
| `undoable` | `true` for `filed`, `moved`, `renamed`, `folder_created`, and `question_answered` when the answer moved files, while the journal still holds the batch |
| `batch` | for those items the id to give `lifestream file --undo --batch ID` (one JSON line back: `{"event":"undone","restored":N,"skipped":[...]}`); `null` otherwise |

One journal batch can give several items when it holds different deciders; each keeps the same `batch`, and undoing the batch undoes them all. `file --undo` with no `--batch` still takes back the newest batch. An undone batch leaves the journal and appears as an `undone` item instead. A backup that fails again and again with the same words is one `backup_failed` item at its first run; runs that changed nothing and routine "waiting for a quieter moment" runs are not items.

Example:

```json
{"id":"2026-11-18T09:12:01.123456789Z:0","at":"2026-11-18T09:12:01Z","kind":"filed","actor":"hestia_rule","reason":"rule: pdf downloads","summary":"Filed 3 files into Documents/Finance","count":3,"paths":["Documents/Finance/a.pdf","Documents/Finance/b.pdf","Documents/Finance/c.pdf"],"undoable":true,"batch":"2026-11-18T09:12:01.123456789Z"}
```

### Documents in the feed (`--filter documents|all`)

The person's files in the order they arrived, newest first (issue #335, the Lifestreams model), read from the stream records a scan writes. A document line has the same fields as an action line, plus `document`:

| field | value on a document line |
|---|---|
| `id` | `doc:PATH` for one file, `docs:...` for a bulk arrival |
| `at` | when it arrived (below) |
| `kind` | `document` (one file) or `documents` (a bulk arrival) |
| `actor` | `none`: nobody decided an arrival |
| `reason` | `arrived in Downloads`, `filed into Documents/Finance`, `no longer there`, or `3000 files arrived together` |
| `summary` | the file name, or `3000 files in Downloads/app-1.0` |
| `count` | 1, or the number of files in the bulk arrival |
| `paths` | the file, or up to 5 of the files (newest first) |
| `undoable` / `batch` | always `false` / `null` (undo lives on the action lines) |
| `document.path` | relative to the home folder; where the file is now (or was last). For a bulk arrival, the folder (`""` is the home folder) |
| `document.name` | the file or folder name |
| `document.kind` | the record's kind (`document/pdf`, `image`, `project/git`, `unknown/xyz`); `null` for a bulk arrival of mixed kinds |
| `document.size` | bytes (on disk if it is there, else as last scanned); for a bulk arrival the sum as scanned |
| `document.filed` | the folder Hestia moved it into, from the move journal (a later folder rename is followed); `null` otherwise, and for a bulk arrival unless all went to one folder |
| `document.exists` | still there as a plain file (a folder for a git project), reached without any link; for a bulk arrival, at least one of its files is |

```json
{"id":"doc:Downloads/lease.pdf","at":"2026-12-29T09:12:00Z","kind":"document","actor":"none","reason":"arrived in Downloads","summary":"lease.pdf","count":1,"paths":["Downloads/lease.pdf"],"undoable":false,"batch":null,"document":{"path":"Downloads/lease.pdf","name":"lease.pdf","kind":"document/pdf","size":48213,"filed":null,"exists":true},"cursor":"2026-12-29T09:12:00.000000000Z,doc:Downloads/lease.pdf"}
```

**When a file arrived.** A scan records when it first saw a file (`first_seen`), the same moment for everything that scan found. The file's own modification time is used instead when it falls between the previous scan that found something new and this one (for the very first scan, any time up to it): so a download sits at the time it was downloaded, years of existing files spread over their own dates, and an archive unpacked with old dates sits at the time Hestia saw it. Arrivals are only as fresh as the last scan.

**Bulk arrivals.** Files are grouped per scan and folder. In a folder inside a top folder (`Downloads/app-1.0`, however deep the files are in it), 20 or more files seen by one scan are ONE item, whatever their dates. Loose files of a top folder (or of the home folder) are one item only when 20 or more arrived with no more than an hour between them, so a day of downloads stays separate documents. A group's `at` is its newest file, and it counts as one towards `--limit`.

**One path, one document.** A path named by more than one record (a file saved again) is listed once, as the newest version. A file that is gone is listed at the last place it was, unless something else is there now.

**Never listed, never counted:** anything hidden, outside the home folder, with control or direction-changing characters or longer than 240 characters; anything on Hestia's never-capture list (`deny.rs`: keys, sign-ins, profiles, and names containing words such as those, which also hides an innocent `tokenizer.py`); and anything under a `sensitive = true` or `[secrets]` path of the manifest. The manifests that count are the home repository's, the one found from the working directory and `--manifest`, all together. If there are records and no manifest can be found, or one does not parse, `documents` and `all` exit 1 and print nothing. The filter is about documents: action lines are the same as without it.

Only names, sizes and whether a file is there are looked at (`lstat`); no file is opened, no link followed, nothing written. Stream shards that are links are not read, and at most 256 MB of the stream is read. Action lines still come from the newest 4 MB of each log, so very old actions end before very old documents do.

### Saved views (substreams)

A search kept by name, live, in place of a folder (issues #335 and #14). It is a query, never a copy: saving, listing, opening and removing one moves, deletes and changes none of your files.

```
lifestream views save NAME [WORDS...] [--kind PREFIX] [--since TIME] [--before TIME] [--replace] [--out STREAM]
lifestream views saved  [--out STREAM]
lifestream views remove NAME [--out STREAM]
lifestream feed --view NAME [--since TIME] [--before CURSOR|TIME] [--limit N] [--manifest FILE] [--out STREAM]
```

| part | meaning | accepted |
|---|---|---|
| `name` | unique without regard to case | 1 to 40 letters (any alphabet), digits, single spaces, `-`, `_`; starts with a letter or digit |
| `words` | every one appears in the path, kind or tags, as `find` matches (case does not matter) | 1 to 12 words, at most 200 characters, no control or direction characters |
| `kind` | the record's kind starts with this (`document`, `document/pdf`, `image`) | at most 60 lower-case letters, digits and `/ - _ . +` |
| `since` | items from this time on | what `feed --since` takes; `7d` and the like are kept as written and measured when the view is opened |
| `before` | items strictly older than this | the same; with `since`, must be later than it |

At least one of the four query parts is needed, and at most 100 views are kept.

- `save` prints the view as stored, one JSON object: `{"name":"Invoices","words":"invoice pdf","kind":"document","since":null,"before":null}` (words single-spaced). A name already taken exits 1 unless `--replace`.
- `saved` prints one such object per line, in the order first saved; nothing when there are none. (`views list` is the other thing: the home repository's `views/*.toml`, which `feed --view` does not read.)
- `remove` prints `{"removed":"Invoices"}`.
- `feed --view` prints document lines exactly as [`--filter documents`](#documents-in-the-feed---filter-documentsall) does, `cursor` included: pass it to `--before` with the same `--view` for the next page. `--since` narrows the view further, never widens it. What Hestia did is not part of a view. As with `find`, a file that a scan has seen vanish is left out. In a bulk arrival only the matching files are counted, so fewer than 20 matches show as separate documents.
- The deny-list and sensitive paths are the feed's, and words only see the path that is listed, not other places the same file's record names.
- Every command exits 1, with a plain message on stderr, for a refused name or query, an unknown view, or a views file it cannot trust. That file is `<stream>/views.json` (mode 0600); a link, an unknown field or a refused value is an error, and it is then never written over.

**From Rust** (what the app calls; no process to start):

```rust
use lifestream::{feed, substreams};

substreams::list(&stream)?;                              // Vec<substreams::Saved>: the sidebar
substreams::save(&stream, saved, false /* replace */)?;  // Saved { name, words, kind, since, before }: Option<String> each but name
substreams::remove(&stream, name)?;
// one page of a view, newest first; page on with view.before = feed::Before::parse(&last.cursor, Utc::now())?
let history = feed::history_path().unwrap_or_default();
let entries: Vec<feed::Entry> =
    substreams::page(&home, &stream, &history, name, &feed::Opts { since: None, limit: 100 }, &feed::View::default())?;
```

To preview a query before it is saved (narrowing step by step), call `feed::page` with `feed::View { saved: Some(saved), ..Default::default() }`.

### Questions asked and answered (`<stream>/answers.jsonl`)

An append-only log, one JSON object per line, with two writers: `lifestream suggest` (the nightly look at the question
queue) writes `asked` for every folder new to the queue or whose files changed (a changed label set alone asks nothing
new), all lines of one run sharing one `at`, and only once: a run that a busy graphics card defers does not ask again (the
folders asked about are remembered in `asked.json` beside the stream folder); and the one place an answer is recorded, `teach` (and `teach_and_file`,
which also files what the answer covers in one journaled batch), writes `answered`, one line per folder the answered
files were asked about.

```json
{"at":"2026-11-27T09:00:00.123Z","kind":"asked","id":"q-3f2a9c0d1e4b5a6c","actor":"model","folder":"Downloads/App","choice":null,"batch":null}
{"at":"2026-11-27T09:05:00.456Z","kind":"answered","id":"q-1b2c3d4e5f607182","actor":"you","folder":"Downloads/2024","choice":"finance/taxes","batch":"2026-11-27T09:05:00.401234567Z"}
```

| field | meaning |
|---|---|
| `at` | RFC3339 UTC |
| `kind` | `asked` or `answered` |
| `id` | the question's id: `q-` and 16 hex characters derived from the folder, the same for the question and its answer |
| `actor` | `model` (asked), `you` (answered; `model` is accepted for answers the models give) |
| `folder` | relative to the home folder, `""` for the home folder itself; only a plain, visible path inside it is ever written |
| `choice` | `answered` only: the kind picked, lower case, letters, digits and `/ - _ : .` (e.g. `finance/taxes`) |
| `batch` | `answered` only: the journal batch (`moves.jsonl`) when the answer moved files, otherwise `null` |

Never file names, contents or secrets. The feed treats every line as untrusted: a line with a bad time, an unknown
kind or actor, an id with anything but letters, digits and `-` (or over 64 long), a choice outside those characters or over 80 long, or a folder that is
not a plain visible path inside the home folder is skipped. It shows:

- `question_asked`: one item per run and top folder, actor `model`, `count` = folders, `paths` = up to 5 folders:
  `Hestia has 3 questions about Downloads`, or `Hestia has a question about Downloads/App` for one.
- `question_answered`: one item per answer, `count` 1, `paths` = the folder: `You answered: Taxes for Downloads/2024`,
  reason `you answered: taxes`. `undoable` with its `batch` while the journal holds that batch (an undone or forged
  batch shows `null` and no Undo). The files it moved also show as a `filed` item with the same `batch`; undoing either
  undoes both.

The journal format (`moves.jsonl`) gained `actor` and `reason` on every line; older lines without them are read as the person's own (`you`) for folder changes, and for files from the record that was filed, otherwise `unknown`.

## Updating Hestia (`lifestream update`)

```
lifestream update check [--source DIR]
lifestream update apply
lifestream update rollback
lifestream update auto status|on|off|run
```

What Settings > About calls (#265). Only `auto` (below, off by default) ever runs by itself. Nothing about you is sent
anywhere: the network use is a `git fetch` of the public repository and, for automatic updates, a read of its check results.

**Where things are.** `install.sh` puts every build in its own folder, `<prefix>/lib/hestia/builds/<date>-<build id>/`
(`bin/`, `libexec/`, `build-info.json`). `<prefix>/lib/hestia/current` and `previous` are links to two of them; the
installed programs (`<prefix>/bin/{hestia,hestia-tray,lifestream}`) and scripts (`<prefix>/libexec/hestia`) are links
through `current`, so the systemd units never name a build and switching is one atomic rename. Exactly one older build is
kept. `$XDG_DATA_HOME/hestia/install.json` (default `~/.local/share/hestia/`) records the installed build:

```json
{"build_id":"9641b2ee","source":"checkout","source_dir":"/home/you/hestia","installed_at":"2026-11-25T19:55:01Z","prefix":"/home/you/.local"}
```

`build_id` is the same id the app shows (`ui/build.rs`: the short commit, `+local` when tracked files had changes of their
own). `source` is `checkout` (built from a git checkout) or `release` (a downloaded tarball, which carries a `BUILD` file).

### `check`: one JSON line, always exit 0

```json
{"installed":"9641b2ee","available":"ac5f019a","newer":true,"changes":["A weekly restore rehearsal: a backup nobody has restored is a hope."],"source":"checkout","checked_at":"2026-11-25T19:56:29Z","error":null}
```

- `installed`: the build id in install.json, or `null` if Hestia was not installed with install.sh.
- `available`: origin/main's build id after the fetch, or `null` (offline, refused, a release install).
- `newer`: origin/main has commits the installed build does not (false when they are the same or the installed build is ahead).
- `changes`: up to 10 plain one-line entries added to `CHANGELOG.md` between the two (markdown, issue numbers and commit
  hashes removed, first sentence, at most 160 characters); `[]` when not newer.
- `source`: `checkout` or `release`. For `release`, `available` is `null` and `error` says updates come with signed
  releases (the hook for #244 is `release_available` in `src/update.rs`).
- `checked_at`: RFC 3339, UTC.
- `error`: `null`, or one plain sentence for a person (offline; the folder is gone; its origin is not the public repository;
  not installed with install.sh; a release install). Never a path, a URL or git's own words.

For a checkout: the folder Hestia was installed from (or `--source DIR`) must be a git work tree whose `origin`, as git will
really fetch it (after `insteadOf`), is `https://github.com/ogden-marrow/hestia(.git)`. The fetch is
`git fetch --no-tags origin main` with no credential helper, no prompt (`GIT_TERMINAL_PROMPT=0`), no redirects, only the
https protocol (and local paths, for tests), killed after 20 seconds. It updates `origin/main` inside `.git` and never
touches the working tree.

### `apply` and `rollback`: one JSON event per line, exit 0 on success and 1 on failure

```json
{"event":"step","step":"fetch","pct":5}
{"event":"step","step":"build","pct":15}        (then more build events, up to 75, as cargo compiles)
{"event":"step","step":"test","pct":80}
{"event":"step","step":"switch","pct":90}
{"event":"updated","from":"9641b2ee","to":"ac5f019a","needs_relogin":false}
```

`needs_relogin` is true when the GNOME Shell extension's files changed: on Wayland the shell keeps running the old code
until the person logs out.

or, at any point, a last line `{"event":"failed","message":"<one plain sentence>"}`. Before any step it refuses (and
changes nothing) when: a backup (`watch.sh`) or a restore check (`rehearse.sh`) holds its lock (the same `flock` files in
`$XDG_RUNTIME_DIR`, held until the update ends, so neither starts during it), another update is running, Hestia was not
installed from a checkout, the folder's origin is not the public repository, it is not on `main`, or tracked files have
changes of their own. Then: fetch; fast-forward the checkout to `origin/main` (`git merge --ff-only`: never a reset, a merge
commit or a force; a checkout with commits of its own is refused); `install.sh --stage` builds into a new build folder
(cargo's output goes to `update.log` next to install.json); `install.sh --smoke` checks that `lifestream --version` and
`hestia --list-scenes` (headless) work, and a build that fails is deleted; `install.sh --activate` installs the desktop
entry, icons and extension and runs the new build's `lifestream update switch`, which moves the links, removes every build
except `current` and `previous`, writes install.json and refreshes the user units (`setup-user.sh` restarts a timer only when
its unit file changed; the tray is restarted onto the new build if it was running). Until the switch, the old build stays
installed and running. The app itself keeps running the old program until it is restarted.

`rollback` takes the same locks, emits `{"event":"step","step":"switch","pct":50}` and then
`{"event":"rolled_back","from":"ac5f019a","to":"9641b2ee"}`, or `failed` ("There is no earlier version to go back to."). It
swaps `current` and `previous`, so the build it leaves is kept and a later update or rollback can return to it. The desktop
entry, icons and extension stay as the newer build installed them. `uninstall.sh` removes every build folder and install.json.

### `auto`: automatic updates, off unless turned on

The setting is `auto_update=on|off` in `~/.config/hestia/settings`; only an explicit `on` counts. `on` and `off` write it
(every other line is kept). Anything else that rewrites that file must keep the line.

`status`, `on` and `off` print one JSON line:

```json
{"enabled":true,"last_check":"2027-01-02T03:04:05Z","last_result":"deferred","last_updated":null,"reason":"The computer is busy; Hestia will update at a quieter moment."}
```

- `enabled`: the setting.
- `last_check`: when `run` last looked for a new version (RFC 3339, UTC), or `null`.
- `last_result`: `null`, `up_to_date`, `updated`, `deferred` (not now, nothing wrong with trying again) or `failed`.
- `last_updated`: when it last updated by itself, or `null`.
- `reason`: one plain sentence for `deferred` and `failed`, otherwise `null`.

`run` (what `hestia-update.timer` calls, daily, only on mains power) does nothing while off: no network use, nothing
written. While on it may print the `apply` events first; its last line is always the status line. Exit 1 only when an
update was tried and failed. It updates only when all of these hold:

- `check` says newer, and the commit was not one that failed to build or start, or one you rolled back;
- the computer is plugged in and quiet (`libexec/hestia/quiet.sh`, the watcher's rule);
- every check run GitHub lists for that exact commit (public API, no token) is completed with success, and CI's
  `build-test`, `dependencies`, `privacy` and `shell` are among them;
- no backup, restore check or update holds its lock, and the folder is on `main` with nothing of its own, untracked
  files included (`.claude/`, which is never built, is not counted).

It then installs that commit and no other, building at nice 19 and idle I/O with `CARGO_BUILD_JOBS` at most half the cores
and at most 4. Afterwards: one desktop notification (none with `notifications=off`), and a `hestia_updated` item in the
feed. State is in `auto-update.json` and `auto-updates.jsonl` in Hestia's data folder.
