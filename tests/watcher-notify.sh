#!/usr/bin/env bash
# A person who never opens Hestia must still find out when the backup keeps failing (issue #225): one gentle desktop
# notification once a problem has lasted 6 hours, never on the first blip, never twice for the same problem, quiet when
# healthy, and silent when notifications=off. A fake HOME in a temp folder, a notify-send stub that records its calls, a
# real watcher run that really fails (a commit that cannot be signed). Never touches the real HOME or any real repository.
# shellcheck disable=SC2088 # a literal "~/" is what capture-paths.txt holds
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
w="$here/packaging/libexec/watch.sh"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
export HOME="$T/home" XDG_RUNTIME_DIR="$T" HESTIA_NOW=1 GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_GLOBAL="$T/home/.gitconfig"
export HESTIA_DESCRIBE=0   # describing the computer is tests/watcher.sh's job, and would look at the real drive here
unset XDG_DATA_HOME
mkdir -p "$HOME"
case "$HOME" in "$T"/*) ;; *) echo "FAIL: HOME is not in the sandbox: $HOME" >&2; exit 1 ;; esac
ls_bin="$here/target/release/lifestream"; [ -x "$ls_bin" ] || ls_bin="$here/target/debug/lifestream"
[ -x "$ls_bin" ] || { echo "build lifestream first (cargo build)" >&2; exit 2; }
tray_bin="$(dirname "$ls_bin")/hestia-tray"
[ -x "$tray_bin" ] || { echo "build hestia-tray first (cargo build)" >&2; exit 2; }
export LIFESTREAM="$ls_bin"
fail() { echo "FAIL: $*" >&2; exit 1; }
git config --global user.email t@t.t; git config --global user.name t
. /etc/os-release; rel="applications/linux/${ID:-linux}/${VERSION_ID:-unknown}"

# notify-send stub: records "title | body" (and the urgency) one line per call
mkdir -p "$T/bin"; calls="$T/calls"
cat > "$T/bin/notify-send" <<EOF
#!/usr/bin/env bash
u=""; [ "\$1" = -u ] && { u="\$2"; shift 2; }
[ "\$1" = -a ] && shift 2
printf '%s | %s | %s\n' "\$u" "\$1" "\$2" >> "$calls"
EOF
chmod +x "$T/bin/notify-send"; export PATH="$T/bin:$PATH"

share="$HOME/.local/share/hestia"; hist="$share/watch-history.jsonl"
now() { date +%s; }
ago() { # hours-ago result : one line of history (as the watcher writes it)
  mkdir -p "$share"; printf '{"at":%s,"result":"%s","commits":0}\n' "$(( $(now) - $1 * 3600 ))" "$2" >> "$hist"
}
n=0
fresh() { # a new home repository with one file to capture, an empty history, no notifications yet. $1: hours since its first commit (then the settings point at it, so backup-state judges it)
  local age="${1:-0}" when; when="$(( $(now) - age * 3600 ))"
  n=$((n+1)); S="$T/s$n"; mkdir -p "$S/home"; export HOME="$S/home" XDG_RUNTIME_DIR="$S" GIT_CONFIG_GLOBAL="$S/home/.gitconfig"
  case "$HOME" in "$T"/*) ;; *) fail "HOME is not in the sandbox: $HOME" ;; esac
  git config --global user.email t@t.t; git config --global user.name t
  share="$HOME/.local/share/hestia"; hist="$share/watch-history.jsonl"; calls="$S/calls"
  sed -i "s#>> \"[^\"]*\"\$#>> \"$calls\"#" "$T/bin/notify-send"; : > "$calls"
  r="$S/repo"; git init -q -b main "$r"; touch "$r/tree.toml"; git -C "$r" add -A
  GIT_AUTHOR_DATE="@$when +0000" GIT_COMMITTER_DATE="@$when +0000" git -C "$r" commit -qm init
  if [ "$age" -gt 0 ]; then mkdir -p "$HOME/.config/hestia"; printf 'home=%s\n' "$r" > "$HOME/.config/hestia/settings"; fi
  mkdir -p "$r/$rel"; printf '%s\n' '~/.bashrc' > "$r/$rel/capture-paths.txt"
  echo 'export A=1' > "$HOME/.bashrc"
  # the first capture is made (and its record thrown away), so a later failure is a plain failure to commit a change
  bash "$w" "$r" || fail "the first capture did not work"; rm -rf "$share"; : > "$calls"
}
broken() { git -C "$r" config commit.gpgsign true; git -C "$r" config gpg.program /bin/false; }   # every commit fails
mended() { git -C "$r" config commit.gpgsign false; }
run() { echo "export N=$RANDOM" >> "$HOME/.bashrc"; rc=0; bash "$w" "$r" || rc=$?; }
sent() { grep -c . "$calls" || true; }
is() { local j; j="$(state)"; case "$j" in *"$1"*) ;; *) return 1 ;; esac; case "$j" in *"$2"*) ;; *) return 1 ;; esac; }
state() { "$ls_bin" backup-state --share "$HOME/.local/share"; }

# ---- the engine's contract: one JSON line with exactly these fields
fresh; ago 1 "ok: 0 commit(s), up to date"
js="$(state)"; [ "$(printf '%s\n' "$js" | wc -l)" = 1 ] || fail "backup-state must print one line"
for k in state since reason failing_runs last_ok notify; do case "$js" in *"\"$k\":"*) ;; *) fail "no $k in: $js" ;; esac; done
is '"state":"ok"' '"notify":false' || fail "a run an hour ago is ok and quiet: $js"

# ---- ok never notifies (and says nothing about recovery when there was nothing to recover from)
fresh; run; [ "$rc" = 0 ] || fail "a good run must exit 0 (got $rc)"
[ "$(sent)" = 0 ] || fail "a healthy run sent a notification: $(cat "$calls")"
ago 30 "FAILED: x"; run   # an old, already-mended failure is history, not news
[ "$(sent)" = 0 ] || fail "a failure that is over sent a notification"

# ---- 5 hours of failing is not enough
fresh; broken; ago 10 "ok: 0 commit(s), up to date"; ago 5 "FAILED: offline"; run
[ "$rc" = 1 ] || fail "the run should have failed (rc $rc)"
[ "$(sent)" = 0 ] || fail "5 hours of failing already sent a notification"
is '"state":"failing"' '"notify":false' || fail "5 hours: failing but not yet worth a notification: $(state)"

# ---- 7 hours notifies, exactly once, however many runs follow; the words are plain
fresh; broken; ago 10 "ok: 0 commit(s), up to date"; ago 7 "FAILED: offline: push could not reach GitHub, will retry"; run
[ "$(sent)" = 1 ] || fail "7 hours of failing should send one notification (sent $(sent))"
run; run; run
[ "$(sent)" = 1 ] || fail "the same problem was announced again (sent $(sent))"
line="$(head -1 "$calls")"
case "$line" in "normal | Hestia: your backup needs you | "*) ;; *) fail "title or urgency is wrong: $line" ;; esac
body="${line#*| Hestia: your backup needs you | }"
[ -n "$body" ] || fail "the notification has no words"
case "$body" in */*|*"$HOME"*|*ghp_*|*"~"*) fail "the body must hold no path or token: $body" ;; esac
[ -f "$share/notified.json" ] || fail "the told episode was not remembered"

# ---- it works again: the episode is forgotten, with at most one quiet "working again"
mended; run; [ "$rc" = 0 ] || fail "the mended run should be ok (rc $rc: $(cat "$share/watch.json"))"
[ "$(sent)" = 2 ] || fail "expected the failure notice and one 'working again' (sent $(sent))"
case "$(tail -1 "$calls")" in "low | Hestia | Your backup is working again.") ;; *) fail "the recovery line is wrong: $(tail -1 "$calls")" ;; esac
[ ! -e "$share/notified.json" ] || fail "the episode was not cleared when the backup worked again"
run; [ "$(sent)" = 2 ] || fail "'working again' repeated"
# a new failure is a new episode and is told again after its own 6 hours
broken; : > "$hist"; ago 9 "ok: 0 commit(s), up to date"; ago 7 "FAILED: offline"; run
[ "$(sent)" = 3 ] || fail "a new failure after recovery was not announced (sent $(sent))"
run; [ "$(sent)" = 3 ] || fail "the second episode was announced twice"

# ---- stale: the timer stopped (no run at all) for more than 36 hours, and it matters after 6 more
fresh; ago 40 "ok: 0 commit(s), up to date"
is '"state":"stale"' '"notify":false' || fail "40 hours without a run: stale but not yet news: $(state)"
fresh; ago 43 "ok: 0 commit(s), up to date"
is '"state":"stale"' '"notify":true' || fail "43 hours without a run should be stale and news: $(state)"
case "$(state)" in *'"last_ok":"'*) ;; *) fail "stale must say when it last worked: $(state)" ;; esac
state | grep -q '"reason":"[^"/]*"' || fail "the stale sentence is not plain"
"$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 1 ] || fail "--notify should send the stale notice once (sent $(sent))"
is '"state":"stale"' '"notify":false' || fail "stale told once must stay quiet: $(state)"

# ---- the setting: notifications=off means no notification at all
fresh; broken; mkdir -p "$HOME/.config/hestia"; printf 'scheme=dark\nnotifications=off\n' > "$HOME/.config/hestia/settings"
ago 10 "ok: 0 commit(s), up to date"; ago 7 "FAILED: offline"; run
[ "$(sent)" = 0 ] || fail "notifications=off still sent one"
is '"state":"failing"' '"notify":false' || fail "off: still failing, never notify: $(state)"

# ---- garbage or missing files: unknown, and never a notification
fresh; is '"state":"unknown"' '"notify":false' || fail "nothing written yet: $(state)"
mkdir -p "$share"; printf 'not json\n{"at":"x","result":3}\n\001\002' > "$hist"; printf '{{{{' > "$share/watch.json"
is '"state":"unknown"' '"notify":false' || fail "garbage files: $(state)"
printf '{"at":%s,"result":"FAILED: x"}\n' "$(( $(now) - 9 * 3600 ))" > "$share/watch.json"; : > "$hist"
case "$(state)" in *'"state":"failing"'*) ;; *) fail "watch.json alone is enough to see a failure: $(state)" ;; esac

# ---- the words never copy the watcher's text: a path and a token in the failure stay out of the sentence
fresh; ago 8 "FAILED: git commit failed: $HOME/.bashrc ghp_$(printf 'a1B2c3D4%.0s' 1 2 3 4 5)"
reason="$(state | sed -n 's/.*"reason":"\([^"]*\)".*/\1/p')"
[ -n "$reason" ] || fail "no reason: $(state)"
case "$reason" in */*|*"$HOME"*|*ghp_*) fail "the reason holds a path or token: $reason" ;; esac

# ---- #256: a backup only on this disk is not a backup (no private remote Hestia verified)
fresh 2; run
[ "$rc" = 0 ] || fail "a run with no remote yet is fine (rc $rc)"
is '"state":"ok"' '"notify":false' || fail "2 hours after the first commit, signing in is not expected yet: $(state)"
[ "$(sent)" = 0 ] || fail "a new computer inside the grace sent a notification"
fresh 30; run
is '"state":"local_only"' '"notify":false' || fail "past the grace and told: local_only, no longer news: $(state)"
[ "$(sent)" = 1 ] || fail "local_only after the grace should send ONE notification (sent $(sent))"
grep -q "only on this computer" "$calls" || fail "the notification must say why: $(cat "$calls")"
case "$(cat "$calls")" in */*) fail "the notification holds a path: $(cat "$calls")" ;; esac
run; run
[ "$(sent)" = 1 ] || fail "the same local_only episode was announced again (sent $(sent))"
state | grep -q '"reason":"Your backup is only on this computer. Sign in to keep a private copy online."' || fail "wrong sentence: $(state)"
# signing in (a verified private remote, everything pushed) clears it, with one quiet "working again"
git -C "$r" remote add origin https://github.com/ada/home.git
printf '{"at":%s,"slug":"ada/home","private":true}\n' "$(now)" > "$share/private-check.json"
git -C "$r" update-ref refs/remotes/origin/main HEAD
is '"state":"ok"' '"notify":false' || fail "signed in and pushed should be ok: $(state)"
"$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 2 ] && [ "$(tail -1 "$calls")" = "low | Hestia | Your backup is working again." ] || fail "closing a told local_only episode should say 'working again' once: $(cat "$calls")"
# notifications=off: still local_only, never a notification
fresh 30; printf 'home=%s\nnotifications=off\n' "$r" > "$HOME/.config/hestia/settings"; run
is '"state":"local_only"' '"notify":false' || fail "off: local_only, never notify: $(state)"
[ "$(sent)" = 0 ] || fail "notifications=off still sent one for local_only"
# a repository git cannot read: unknown, never a notification
fresh 30; printf 'garbage' > "$r/.git/HEAD"; ago 1 "ok: 0 commit(s), up to date"
is '"state":"unknown"' '"notify":false' || fail "a broken repository must read unknown: $(state)"

# ---- #252: a stopped or dead watcher timer still raises its one notification. The tray is the always-on check: it asks
# the engine's one notifier at start (before it reaches for the bus) and every minute. Here there is no session bus, so
# each tray start does exactly that one check and then stops, which is a tray check every time it is run.
tray() { DBUS_SESSION_BUS_ADDRESS="unix:path=$S/no-bus" timeout 30 "$tray_bin" >/dev/null 2>&1 || true; }
# the watcher never ran for 2 days: stale, and the tray (not the watcher) tells it, once
fresh; ago 48 "ok: 0 commit(s), up to date"
is '"state":"stale"' '"notify":true' || fail "2 days without a run: stale and news: $(state)"
tray
[ "$(sent)" = 1 ] || fail "a watcher timer stopped for 2 days must raise ONE notification from the tray (sent $(sent))"
case "$(head -1 "$calls")" in "normal | Hestia: your backup needs you | "*timer*) ;; *) fail "the tray's notice must use the watcher's words: $(cat "$calls")" ;; esac
case "$(cat "$calls")" in */*|*"$HOME"*) fail "the notice holds a path: $(cat "$calls")" ;; esac
tray; tray; "$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 1 ] || fail "the tray told the same stopped timer again (sent $(sent))"
# the timer comes back: the watcher's good run says 'working again' once; the tray after it stays quiet
run; [ "$rc" = 0 ] || fail "the watcher's run after the stop should be ok (rc $rc)"
[ "$(sent)" = 2 ] && [ "$(tail -1 "$calls")" = "low | Hestia | Your backup is working again." ] || fail "recovery after a stopped timer: $(cat "$calls")"
[ ! -e "$share/notified.json" ] || fail "the stopped-timer episode was not cleared"
tray; [ "$(sent)" = 2 ] || fail "the tray repeated a notice after recovery: $(cat "$calls")"
# tray first, then the watcher, on the same failing episode: told once in all
fresh; broken; ago 10 "ok: 0 commit(s), up to date"; ago 7 "FAILED: offline"
tray; [ "$(sent)" = 1 ] || fail "the tray did not tell a 7-hour failure (sent $(sent))"
run; run; [ "$(sent)" = 1 ] || fail "the watcher told an episode the tray had told (sent $(sent))"
# the watcher first, then the tray
fresh; broken; ago 10 "ok: 0 commit(s), up to date"; ago 7 "FAILED: offline"
run; [ "$(sent)" = 1 ] || fail "the watcher did not tell a 7-hour failure (sent $(sent))"
tray; tray; [ "$(sent)" = 1 ] || fail "the tray told an episode the watcher had told (sent $(sent))"
# both at the same moment, several times over: still one
fresh; ago 48 "ok: 0 commit(s), up to date"
for _ in 1 2 3; do tray & "$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null & done; wait
[ "$(sent)" = 1 ] || fail "tray and watcher checking at once told one episode $(sent) times"
# notifications=off: the tray says nothing either
fresh; ago 48 "ok: 0 commit(s), up to date"; mkdir -p "$HOME/.config/hestia"; printf 'notifications=off\n' > "$HOME/.config/hestia/settings"
tray; tray
[ "$(sent)" = 0 ] || fail "notifications=off: the tray still sent one"
[ ! -e "$share/notified.json" ] || fail "notifications=off: nothing was told, so nothing may be remembered"

# ---- #229: the private repository getting big is advice. 80% says so in `reason` and never changes the state;
# only 90% raises ONE notification (the same stubbed notify-send), once per episode, and never with notifications=off.
# The budget is 2 MB (repo_budget_mb=2); random files grow the repository to the share wanted, measured by the engine itself.
fresh 1; mkdir -p "$HOME/.config/hestia"; budget=$((2 * 1048576))
printf 'home=%s\nrepo_budget_mb=2\n' "$r" > "$HOME/.config/hestia/settings"
ago 1 "ok: 0 commit(s), up to date"
rs() { "$ls_bin" repo-size --repo "$r" --share "$HOME/.local/share"; }
field() { rs | grep -o "\"$1\":[0-9]*" | head -1 | cut -d: -f2; }
grow() { # share wanted in percent: add one random file to reach it
  local have want; have="$(field bytes)"; want=$(( budget * $1 / 100 ))
  [ "$want" -gt "$have" ] || fail "cannot grow to $1% (have $have of $budget)"
  head -c $(( want - have - 4096 )) /dev/urandom > "$r/blob$1.bin"; git -C "$r" add -A; git -C "$r" commit -qm "blob $1"
}
case "$(state)" in *'"repo":{'*) ;; *) fail "backup-state has no repo key: $(state)" ;; esac
case "$(state)" in *getting\ big*) fail "advice for a tiny repository: $(state)" ;; esac
grow 70; p="$(field percent)"; [ "$p" -ge 68 ] && [ "$p" -le 72 ] || fail "grew to $p%, wanted about 70"
case "$(state)" in *getting\ big*) fail "advice below 80%: $(state)" ;; esac
"$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null; [ "$(sent)" = 0 ] || fail "70% sent a notification"
grow 85; p="$(field percent)"; [ "$p" -ge 80 ] && [ "$p" -lt 90 ] || fail "grew to $p%, wanted 80-89"
is '"state":"ok"' "getting big ($p% of its space). Hestia leaves large files out; see what is taking space." || fail "80-89%: ok plus advice: $(state)"
is '"notify":false' '"state":"ok"' || fail "80-89% must not be news: $(state)"
"$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null; [ "$(sent)" = 0 ] || fail "advice below 90% sent a notification: $(cat "$calls")"
state | grep -q '"largest":\[{"bytes":[0-9]*,"path":"blob70.bin"' || fail "the largest file is not listed: $(state)"
case "$(rs)" in *"$HOME"*|*"$r"*) fail "repo-size printed an absolute path: $(rs)" ;; esac
grow 95; "$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 1 ] || fail "90% should send ONE notification (sent $(sent))"
case "$(head -1 "$calls")" in "normal | Hestia: your private backup is getting big | Your private backup is getting big ("*"% of its space)."*) ;; *) fail "the size notification is wrong: $(head -1 "$calls")" ;; esac
case "$(cat "$calls")" in */*|*"$HOME"*) fail "the size notification holds a path: $(cat "$calls")" ;; esac
"$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null; "$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 1 ] || fail "the same size episode was told again"
is '"state":"ok"' '"notify":false' || fail "a full repository is advice, never a failing backup: $(state)"
# notifications=off: the advice is still there, nothing is sent
fresh 1; mkdir -p "$HOME/.config/hestia"; printf 'home=%s\nrepo_budget_mb=2\nnotifications=off\n' "$r" > "$HOME/.config/hestia/settings"; ago 1 "ok: 0 commit(s), up to date"
grow 95; "$ls_bin" backup-state --share "$HOME/.local/share" --notify >/dev/null
[ "$(sent)" = 0 ] || fail "notifications=off still sent the size notification"
case "$(state)" in *getting\ big*) ;; *) fail "off: the advice must still show: $(state)" ;; esac

echo "watcher notification checks passed"
