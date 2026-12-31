#!/usr/bin/env bash
# watch.sh [home-repo] — keep the machine capture current, in small commits, only when the computer is quiet.
# Run by hestia-watch.timer. Captures, then commits each kind of change on its own with a plain
# message, then pushes to the private origin. It only touches the capture files.
# The result is one line in watch.json: it starts with "ok" only when everything asked of it worked, and with
# "FAILED" (and the first line of what went wrong) otherwise. Exit 1 means FAILED; 75 means another run holds the lock.
# shellcheck disable=SC2069 # "2>&1 >/dev/null" is deliberate: keep git's complaint (stderr), drop its output
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
libexec="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$libexec/home-repo.sh"
. "$libexec/layers.sh"
repo="${1:-$(hestia_home_repo)}"   # the one setting the app shows; an argument is for tests
# nothing to do until Hestia has made the home repository
[ -f "$repo/tree.toml" ] && [ -e "$repo/.git" ] || exit 0
# shellcheck source=/dev/null
. "$(hestia_os_release)"
rel="applications/linux/${ID:-linux}/${VERSION_ID:-unknown}"
here="$repo/$rel"
mkdir -p "$here/apt-sources"
# One capture list that survives an OS upgrade: a new version folder starts from the nearest other version's list
# (the newest one below this version, else the newest of any), and only a machine that never had one gets the default.
if [ ! -e "$here/capture-paths.txt" ]; then
  osdir="$repo/applications/linux/${ID:-linux}"; cur="${VERSION_ID:-unknown}"; below=""; any=""
  while IFS= read -r v; do
    [ "$v" = "$cur" ] && { below="$any"; continue; }
    [ -e "$osdir/$v/capture-paths.txt" ] && any="$v"
  done < <({ ls -1 "$osdir" 2>/dev/null; echo "$cur"; } | sort -uV)
  prev="${below:-$any}"
  if [ -n "$prev" ]; then cp "$osdir/$prev/capture-paths.txt" "$here/capture-paths.txt"
  else cp "$libexec/capture-paths.default" "$here/capture-paths.txt"; fi
fi
state="${XDG_DATA_HOME:-$HOME/.local/share}/hestia"; mkdir -p "$state"

withheld_note=""
note() { # one line of JSON; quotes, backslashes and control characters in the text are made safe
  local t="${1//\\/\\\\}"; t="${t//\"/\\\"}"; t="$(printf '%s' "$t" | tr -d '\000-\037')"
  local now; now="$(date +%s)"
  printf '{"at":%s,"result":"%s%s"}\n' "$now" "$t" "$withheld_note" > "$state/watch.json"
  # the last 200 runs, one line each, for the Stream's feed (lifestream feed). A run that did not get the lock writes none.
  [ "${keep_history:-1}" = 1 ] || return 0
  printf '{"at":%s,"result":"%s","commits":%s}\n' "$now" "$t" "${made:-0}" >> "$state/watch-history.jsonl"
  if [ "$(wc -l < "$state/watch-history.jsonl")" -gt 200 ]; then
    tail -n 200 "$state/watch-history.jsonl" > "$state/watch-history.tmp" && mv -f "$state/watch-history.tmp" "$state/watch-history.jsonl"
  fi
}
die() { note "FAILED: $1"; exit 1; }
first() { local l; l="$(printf '%s\n' "$1" | sed -n '/[^[:space:]]/{p;q}')"; printf '%s' "${l:-no details}"; }   # first non-blank line

# one at a time. A second run says so (the app must not report "captured" when nothing ran).
exec 9>"${XDG_RUNTIME_DIR:-/tmp}/hestia-watch.lock"
flock -n 9 || { keep_history=0 note "busy: another capture is still running, so nothing new was captured"; exit 75; }

# ---- a person who never opens Hestia must still find out when the backup keeps failing (#225).
# After every run (whatever way it ends) the engine decides, sends at most ONE desktop notification in plain words (no paths,
# no secrets) and remembers it, or one quiet "working again" when a told problem is over: `lifestream backup-state --notify`,
# the same code the tray runs every minute, so a stopped timer is still told (#252) and the two never tell one problem twice.
tell() {
  [ -x "${LS:-}" ] || return 0
  "$LS" backup-state --share "${state%/hestia}" --notify >/dev/null 2>&1 || true
}
trap tell EXIT

# ---- is the computer quiet enough? (quiet.sh, which automatic updates use too)
# Waiting is never for ever: after HESTIA_MAX_WAIT seconds (6 h) since the last capture it runs anyway.
. "$libexec/quiet.sh"
overdue=0; [ "$(( $(date +%s) - $(cat "$state/last-capture" 2>/dev/null || echo 0) ))" -gt "${HESTIA_MAX_WAIT:-21600}" ] && overdue=1
if [ "${HESTIA_NOW:-0}" != 1 ] && [ "$overdue" = 0 ]; then
  if computer_busy; then note "busy: waiting for a quieter moment"; exit 0; fi
  if battery_low; then note "battery low: skipped"; exit 0; fi
fi
# git leaves index.lock behind when it is killed. Ours is the only run, so one that is old is stale.
lock="$(git -C "$repo" rev-parse --git-path index.lock 2>/dev/null)"; case "$lock" in /*) ;; *) lock="$repo/$lock" ;; esac
if [ -e "$lock" ]; then
  [ -z "$(find "$lock" -mmin +10 2>/dev/null)" ] && { note "git is busy: skipped"; exit 0; }
  rm -f -- "$lock"
fi

# ---- the one secret scanner (lifestream secret-scan). No scanner, no commit: fail closed.
LS="${LIFESTREAM:-$(command -v lifestream 2>/dev/null || echo "$HOME/.local/bin/lifestream")}"
[ -x "$LS" ] || die "nothing committed: the secret scanner is missing"

export LIFESTREAM="$LS"   # capture.sh asks the engine's one deny-list which paths it may copy
# ---- capture at the lowest priority
nice -n 19 ionice -c 3 "$libexec/capture.sh" "$here" >/dev/null 2>"$state/watch.err" || die "capture failed: $(first "$(tac "$state/watch.err")")"
date +%s > "$state/last-capture"

# ---- withhold anything that looks like a secret. Nothing is ever changed on this computer: only the captured
# copy. A shell startup file keeps everything except the lines that look like secrets (each becomes a comment);
# any other file with a hit is left out whole, and so is any file holding a private key. The status lists counts,
# never values. The scanner prints path, line and rule each ended by a NUL, so any file name is read back whole.
withheld=0; redacted=0
declare -A drop redact
scan_rc=0; "$LS" secret-scan -z "$here" > "$state/scan.out" 2>"$state/scan.err" || scan_rc=$?
[ "$scan_rc" -le 1 ] || die "the secret scanner could not finish, so nothing was committed: $(first "$(cat "$state/scan.err")")"
while IFS= read -r -d '' f && IFS= read -r -d '' n && IFS= read -r -d '' r; do
  case "$f" in
    */dotfiles/.bashrc|*/dotfiles/.profile|*/dotfiles/.bash_profile|*/dotfiles/.bash_logout|*/dotfiles/.zshrc|*/dotfiles/.zprofile|*/dotfiles/.zshenv|*/dotfiles/.zlogout)
      if [ "$r" = "private key" ]; then drop["$f"]=1; else redact["$f"]+=" $n"; fi ;;
    *) drop["$f"]=1 ;;
  esac
done < "$state/scan.out"
# What was withheld is recorded for `lifestream left-out` (left-out.sh, in Hestia's data folder on this computer, never
# committed): the home-relative path, the kind and how many lines. Never the line, its number or anything the scanner matched.
. "$libexec/left-out.sh"
left_out_begin "$state/withheld.jsonl"
home_of() { case "$1" in "$here/config/"*) printf '.config/%s' "${1#"$here/config/"}" ;; "$here/dotfiles/"*) printf '%s' "${1#"$here/dotfiles/"}" ;; esac; }
for f in "${!drop[@]}"; do [ -f "$f" ] && rm -f -- "$f" && withheld=$((withheld+1)) && left_out withheld_secret_file "$(home_of "$f")"; done
for f in "${!redact[@]}"; do
  [ -f "$f" ] && [ -z "${drop[$f]:-}" ] || continue
  k=0
  # shellcheck disable=SC2086 # the recorded line numbers are a space-separated list: splitting is the point
  for n in $(printf '%s\n' ${redact[$f]} | sort -un); do
    sed -i "${n}s/.*/# [Hestia left this line out: it looked like a secret]/" "$f" && redacted=$((redacted+1)) && k=$((k+1))
  done
  [ "$k" = 0 ] || left_out withheld_secret_lines "$(home_of "$f")" "\"count\":$k"
done
left_out_end
{ [ "$withheld" -gt 0 ] || [ "$redacted" -gt 0 ]; } && withheld_note="; $withheld file(s) and $redacted line(s) withheld: possible secrets"
if [ -s "$here/SKIPPED.txt" ]; then withheld_note="$withheld_note; $(wc -l < "$here/SKIPPED.txt") file(s) skipped: unreadable or too big (see SKIPPED.txt)"; fi

# ---- who is this machine (machines/<name>/machine.toml)
"$LS" machine --repo "$repo" --write >/dev/null 2>>"$state/watch.err" || true

# ---- git, where every failure is a result. g runs a git command that must work; nothing is hidden.
g() { local e; e=$(git -C "$repo" "$@" 2>&1 >/dev/null) || die "git $1 failed: $(first "$e")"; }
has_staged() { local e rc=0; e=$(git -C "$repo" diff --cached --quiet -- "$@" 2>&1) || rc=$?; [ "$rc" -le 1 ] || die "git diff failed: $(first "$e")"; [ "$rc" = 1 ]; }
# changed files under the given paths, NUL-separated (-z: a name with a space, an accent or a newline is still one name)
changed() { git -C "$repo" ls-files -z -m -d -o --exclude-standard -- "$@" | sort -zu; }
count() { tr -cd '\0' | wc -c; }
firstnames() { tr '\0' '\n' | sed "s#^$rel/##" | head -3 | paste -sd, -; }

# git refuses a path it has never seen: keep only paths that hold files or are tracked
live() { for p in "$@"; do if [ -n "$(find "$repo/$p" -type f 2>/dev/null | head -1)" ] || [ -n "$(git -C "$repo" ls-files -- "$p")" ]; then printf '%s\n' "$p"; fi; done; }

commit_area() { # kind-of-change (for the reader of the call), message, paths...
  local msg="$2"; shift 2
  mapfile -t paths < <(live "$@"); set -- "${paths[@]}"; [ $# -gt 0 ] || return 0
  g add -A -- "$@"
  has_staged "$@" || return 0
  g commit -q -m "machine: $msg" -m "Captured automatically when the computer was quiet." -- "$@"; made=$((made+1))
}
# files directly in the capture folder that no other step owns (the capture list, the skipped list, anything a later Hestia starts capturing)
commit_strays() { # words for the message, then the ls-files flags that select them
  local words="$1" f; shift
  local top=(); mapfile -d '' -t all < <(git -C "$repo" ls-files -z "$@" --exclude-standard -- "$rel" | sort -zu)
  for f in "${all[@]}"; do [[ "$f" == "$rel"/* && "${f#"$rel"/}" != */* ]] && top+=("$f"); done
  [ "${#top[@]}" -gt 0 ] || return 0
  g add -A -- "${top[@]}"
  has_staged "${top[@]}" || return 0
  g commit -q -m "machine: $words ($(printf '%s\0' "${top[@]}" | firstnames))" -m "Captured automatically when the computer was quiet." -- "${top[@]}"; made=$((made+1))
}
made=0
commit_pages() { # the description of this computer: its pages are one commit of their own
  local pages=()
  mapfile -d '' -t pages < <(changed machines | grep -z '\.md$')
  [ "${#pages[@]}" -eq 0 ] || commit_area describe "description of this computer updated" "${pages[@]}"
}
# ---- one commit per kind of change
commit_all() {
  # every run starts from the last commit: what an earlier run staged but could not commit (no git identity, a commit
  # that could not be signed, a killed run) goes back to being an ordinary change in the folder and takes the one path
  # below. Only the index is reset, never the files themselves (#253).
  g reset -q -- "$rel" machines
  # the first capture of a computer is one commit; after that, one per kind of change
  # MACHINE.txt is what every capture writes: the folder itself already holds a note from when the repository was created
  if [ -z "$(git -C "$repo" ls-files -- "$rel/MACHINE.txt")" ]; then
    g add -A -- "$rel"
    if has_staged "$rel"; then
      g commit -q -m "machine: first capture of this computer" -m "Captured automatically when the computer was quiet." -- "$rel"; made=$((made+1))
    fi
  fi
  local f p add del what a r m sections n files
  for f in apt-manual.txt dnf-user.txt snap.txt flatpak.txt cargo-bins.txt docker-images.txt; do
    # a computer has one of apt-manual.txt and dnf-user.txt: git refuses a path it has never seen
    p="$rel/$f"; [ -e "$repo/$p" ] || [ -n "$(git -C "$repo" ls-files -- "$p")" ] || continue
    g add -A -- "$p"
    has_staged "$p" || continue
    add=$(git -C "$repo" diff --cached -U0 -- "$p" | grep -cE '^\+[^+]'); del=$(git -C "$repo" diff --cached -U0 -- "$p" | grep -cE '^-[^-]')
    what="${f%.txt}"; what="${what%-manual}"; what="${what%-user}"
    a=$(git -C "$repo" diff --cached -U0 -- "$p" | grep -E '^\+[^+]' | sed 's/^+//;s/ .*//' | head -3 | paste -sd, -)
    r=$(git -C "$repo" diff --cached -U0 -- "$p" | grep -E '^-[^-]' | sed 's/^-//;s/ .*//' | head -3 | paste -sd, -)
    m="$what"; [ "$add" -gt 0 ] && m="$m +$add ($a)"; [ "$del" -gt 0 ] && m="$m -$del ($r)"
    g commit -q -m "machine: $m" -m "Captured automatically when the computer was quiet." -- "$p"; made=$((made+1))
  done
  sections=$(git -C "$repo" diff HEAD -U0 -- "$rel/dconf.ini" | grep -E '^[+-]\[' | sed -E 's/^[+-]\[//;s/\]//' | sort -u | head -3 | paste -sd, -)
  n=$(git -C "$repo" diff HEAD -U0 -- "$rel/dconf.ini" | grep -cE '^[+-][^+-]')
  [ "$n" -gt 0 ] && commit_area dconf "GNOME settings, $n lines changed${sections:+ ($sections)}" "$rel/dconf.ini"
  n=$(changed "$rel/config" "$rel/dotfiles" | count); files=$(changed "$rel/config" "$rel/dotfiles" | firstnames)
  [ "$n" -gt 0 ] && commit_area config "config, $n files changed ($files)" "$rel/config" "$rel/dotfiles"
  n=$(changed "$rel/apt-sources" | count)
  [ "$n" -gt 0 ] && commit_area apt "apt sources changed" "$rel/apt-sources"
  commit_pages
  commit_area machine "machine fingerprint or hardware notes changed" "$rel/MACHINE.txt" machines
  commit_strays "new files captured" -o
  commit_strays "capture files changed" -m -d
  # nothing may be left behind: a commit that failed quietly is the worst kind of backup
  git -C "$repo" status --porcelain -z -uall -- "$rel" machines > "$state/left"
  [ ! -s "$state/left" ] || die "$(count < "$state/left") change(s) could not be committed (first: $(tr '\0' '\n' < "$state/left" | head -1 | cut -c4-))"
}
commit_all

# ---- the description of this computer (machines/<name>/*.md in the home repository, `lifestream describe`): names, sizes,
# dates and README titles. It looks over the whole drive, so: at most once a day, only on a quiet computer on mains power
# (also when the capture itself could not wait any longer), only into the home repository the setting names, and never a
# reason for the backup to fail. After the capture's commits, so it says what is kept; pushed by the same path below.
described="$(cat "$state/last-describe" 2>/dev/null)"; case "$described" in ''|*[!0-9]*) described=0 ;; esac
if [ "${HESTIA_DESCRIBE:-1}" != 0 ] && [ "$repo" -ef "$(hestia_home_repo)" ] && [ "$(( $(date +%s) - described ))" -ge 86400 ] \
   && ! computer_busy && ! on_battery; then
  date +%s > "$state/last-describe"   # stamped first: a look that dies is tried again tomorrow, not every quarter hour
  timeout "${HESTIA_DESCRIBE_TIMEOUT:-420}" nice -n 19 ionice -c 3 "$LS" describe --write --repo "$repo" >/dev/null 2>>"$state/watch.err" \
    || withheld_note="$withheld_note; the description of this computer was not refreshed"
  commit_pages
fi

# ---- push automatically, but only to a private GitHub repo (checked on the URL git will really push to,
# after pushurl and insteadOf rewrites) and only if the shared scanner finds nothing in the new commits
# Signed in to Hestia (the token lives in the system keyring)? Then Hestia vouches for the repository and git gets the
# token from the keyring; otherwise the GitHub CLI does both, as before.
signed_in() { "$LS" auth status --json 2>/dev/null | grep -q '"signed_in":true'; }
creds=()
# the network never holds the lock for ever: a stalled transfer is cut off
gitnet() { timeout "${HESTIA_NET_TIMEOUT:-600}" git -C "$repo" "${creds[@]}" -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=60 "$@" 2>&1 >/dev/null; }
netdie() { # what, output of the failed command, its exit status
  [ "$3" = 124 ] && die "$1 timed out: GitHub did not answer, will retry"
  # GitHub refusing a file for its size (100 MB per file, or a push that is too large): a fixed phrase; no file name is kept (#229)
  case "$2" in *"GH001"*|*"file size limit"*|*"Large files detected"*|*"exceeds maximum allowed size"*|*"pack exceeds"*) die "$1 refused: a file is too big for GitHub (its size limit)" ;; esac
  case "$2" in *"Could not resolve"*|*"unable to access"*|*"Connection"*|*"Network is unreachable"*) die "offline: $1 could not reach GitHub, will retry" ;; esac
  die "$1 failed: $(first "$2")"
}
# why is a repository not usable? offline, signed out, gone and public are different things to do about
why_not() { # the engine's JSON events (or gh's words), one string
  case "$1" in
    *'"kind":"offline"'*|*"resolve host"*|*"dial tcp"*|*"timeout"*) echo "offline: could not ask GitHub, will retry" ;;
    *"not signed in"*|*"HTTP 401"*|*"gh auth login"*|*"authentication"*) echo "signed out: sign in to GitHub again in Hestia" ;;
    *"was not found"*|*"HTTP 404"*|*"Could not resolve to a Repository"*) echo "the repository is gone: GitHub says it does not exist" ;;
    *"is public"*) echo "the repository is public: nothing is sent to a public repository" ;;
    *'"kind":"sso"'*) echo "your organisation needs you to approve Hestia (SSO) on GitHub" ;;
    *) echo "remote is not a confirmed private repo of yours" ;;
  esac
}
# What this run learned about the push target, for `lifestream backup-state` (offline, cheap): private-check.json says which
# repository was last found private ("private":true) or not. An offline or signed-out answer proves nothing, so it changes nothing.
# The engine is the one writer of that file (sign-in writes it too, #269); a refused record never stops the run.
record_private() { # slug true|false
  "$LS" home record-private -- "$1" "$2" >/dev/null 2>&1 || true
}
not_private() { # slug, the failed check's words
  case "$2" in *"is public"*|*"was not found"*|*"HTTP 404"*|*"Could not resolve to a Repository"*) record_private "$1" false ;; esac
}
publish() {
  git -C "$repo" remote get-url origin >/dev/null 2>&1 || { note "ok: $made commit(s) (no remote yet)"; return 0; }
  local url slug out e rc=0; url=$(git -C "$repo" remote get-url --push origin)
  case "$url" in https://github.com/*|git@github.com:*) ;; *) die "not pushed: remote is not a GitHub repository" ;; esac
  slug=$(printf '%s' "$url" | sed -E 's#^(https://github.com/|git@github.com:)##; s#\.git$##')
  if signed_in; then
    out=$("$LS" home check-private "$slug" 2>&1) || { not_private "$slug" "$out"; die "not pushed: $(why_not "$out")"; }
    record_private "$slug" true
    case "$LS" in *\'*) die "not pushed: the Hestia program path has a quote in it" ;; esac
    creds=(-c credential.helper= -c "credential.helper=!'$LS' auth git-credential")
  else
    out=$(gh repo view "$slug" --json isPrivate --jq .isPrivate 2>&1) || true
    [ "$out" = "true" ] || { [ "$out" = "false" ] && out="is public"; not_private "$slug" "$out"; die "not pushed: $(why_not "$out")"; }
    record_private "$slug" true
  fi
  # another computer may have pushed since: fetch, then put this computer's commits on top (the paths are different per computer)
  e=$(gitnet fetch -q origin main) || { rc=$?; case "$e" in *"couldn't find remote ref"*) ;; *) netdie "fetch" "$e" "$rc" ;; esac; }
  if git -C "$repo" rev-parse -q --verify origin/main >/dev/null && ! git -C "$repo" merge-base --is-ancestor origin/main HEAD; then
    e=$(git -C "$repo" rebase --autostash origin/main 2>&1 >/dev/null) || { git -C "$repo" rebase --abort >/dev/null 2>&1; die "could not combine with the other computer's changes: $(first "$e")"; }
  fi
  # a possible secret in a commit that was never pushed: start again from what GitHub has (the working files were just scanned and cleaned)
  local range="origin/main..HEAD"; git -C "$repo" rev-parse origin/main >/dev/null 2>&1 || range="all"
  scan_range() { rc=0; e=$("$LS" secret-scan --repo "$repo" --range "$range" 2>&1 >/dev/null) || rc=$?; [ "$rc" -le 1 ] || die "the secret scanner could not finish, so nothing was pushed: $(first "$e")"; [ "$rc" = 0 ]; }
  if ! scan_range; then
    [ "$range" != all ] || die "not pushed: possible secret in the unsent commits (run: lifestream secret-scan --repo $repo --range all)"
    g reset -q origin/main
    commit_all
    scan_range || die "not pushed: possible secret in the new commits (run: lifestream secret-scan --repo $repo --range $range)"
    withheld_note="$withheld_note; unsent commits held a possible secret: started again from what is on GitHub"
  fi
  if [ -z "$(git -C "$repo" log origin/main..HEAD --oneline 2>/dev/null)" ] && git -C "$repo" rev-parse -q --verify origin/main >/dev/null; then note "ok: $made commit(s), up to date"; return 0; fi
  e=$(gitnet push -q origin HEAD) || { rc=$?; printf '%s\n' "$e" >> "$state/watch.err"; netdie "push" "$e" "$rc"; }
  note "ok: $made commit(s), pushed"
}
# Auto-push is on by default; set HESTIA_AUTOPUSH=0 to turn it off.
if [ "${HESTIA_AUTOPUSH:-1}" = 0 ]; then note "ok: $made commit(s) (auto-push is off)"; else publish; fi
