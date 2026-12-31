#!/usr/bin/env bash
# Automatic updates (`lifestream update auto`), in a scratch HOME against a local bare repository standing in for the public
# origin and a small server on this computer standing in for GitHub's checks API. It never touches the real HOME, the real
# checkout or any home repository, and never asks GitHub anything. Stubbed builds as in tests/update.sh.
# (Build first: cargo build --release --locked.)
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
engine="$here/target/release/lifestream"
[ -x "$engine" ] || { echo "build first: cargo build --release --locked" >&2; exit 2; }
T="$(mktemp -d)"; server=""; trap '[ -z "$server" ] || kill "$server" 2>/dev/null; rm -rf "$T"' EXIT
export HOME="$T/home" XDG_DATA_HOME="$T/home/.local/share" XDG_CONFIG_HOME="$T/home/.config" XDG_RUNTIME_DIR="$T/run" PREFIX="$T/home/.local" HESTIA_HOME="$T/home/Home"
export HESTIA_PSI_DIR="$T/psi" HESTIA_POWER_DIR="$T/power" HESTIA_TEST_LOG="$T/smoke.log"
case "$HOME" in "$T"/*) ;; *) echo "refusing to run: HOME is not inside the scratch folder" >&2; exit 2 ;; esac
mkdir -p "$HOME" "$T/bin" "$XDG_RUNTIME_DIR" "$T/psi" "$T/power/AC"
fail() { echo "FAIL: $*" >&2; exit 1; }
for c in systemctl pkill gsettings gtk-update-icon-cache update-desktop-database notify-send; do printf '#!/bin/sh\necho "%s $*" >> "%s/calls.log"\n' "$c" "$T" > "$T/bin/$c"; done
chmod +x "$T"/bin/*; : > "$T/calls.log"; : > "$HESTIA_TEST_LOG"
clean_path="$(printf '%s' "$PATH" | tr ':' '\n' | grep -v '/\.local/bin$' | paste -sd:)"
export PATH="$T/bin:$clean_path"
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t.t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t.t
git config --global init.defaultBranch main
LS="$PREFIX/bin/lifestream"
field() { printf '%s' "$1" | tail -1 | python3 -c 'import json,sys; v=json.load(sys.stdin)[sys.argv[1]]; print(json.dumps(v) if not isinstance(v,str) else v)' "$2"; }
id() { git -C "$1" rev-parse --short=8 HEAD; }
installed() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["build_id"])' "$XDG_DATA_HOME/hestia/install.json"; }
asked() { wc -l < "$T/requests.log"; }
quiet_computer() { echo 'some avg10=0.00 avg60=0.00 avg300=0.00 total=0' > "$T/psi/cpu"; cp "$T/psi/cpu" "$T/psi/io"; echo 1 > "$T/power/AC/online"; }
quiet_computer

# ---- GitHub's stand-in: answers by the word in $T/mode for whichever commit is asked about; runs $T/hook once, first
cat > "$T/api.py" <<'PY'
import http.server, json, os, subprocess, sys
T = sys.argv[1]
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        with open(T + "/requests.log", "a") as f:
            f.write("%s auth=%s\n" % (self.path, self.headers.get("Authorization")))
        if os.path.exists(T + "/hook"):
            subprocess.run(["bash", T + "/hook"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            os.remove(T + "/hook")
        mode = open(T + "/mode").read().strip()
        sha = self.path.split("/commits/")[1].split("/")[0]
        run = lambda n, s="completed", c="success": {"name": n, "status": s, "conclusion": c, "head_sha": sha, "app": {"slug": "github-actions"}}
        runs = [run(n) for n in ("build-test", "dependencies", "privacy", "shell", "linux")]
        code = 200
        if mode == "red": runs[4] = run("linux", c="failure")
        if mode == "pending": runs[0] = run("build-test", "in_progress", None)
        if mode == "missing": runs = runs[1:]
        if mode == "none": runs = []
        body = {"total_count": len(runs), "check_runs": runs}
        if mode == "ratelimit": code, body = 403, {"message": "API rate limit exceeded"}
        if mode == "garbage": body = "not this"
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
s = http.server.HTTPServer(("127.0.0.1", 0), H)
open(T + "/port", "w").write(str(s.server_port))
s.serve_forever()
PY
: > "$T/requests.log"; echo green > "$T/mode"
python3 -I "$T/api.py" "$T" & server=$!
for _ in $(seq 1 100); do [ -s "$T/port" ] && break; sleep 0.1; done
port="$(cat "$T/port")"; export HESTIA_UPDATE_CHECKS_API="http://127.0.0.1:$port"

# ---- the stand-in public repository
dev="$T/dev"; mkdir -p "$dev/bin"
cp -r "$here/install.sh" "$here/uninstall.sh" "$here/packaging" "$dev/"
printf '#!/bin/sh\nexec "%s" "$@"\n' "$engine" > "$dev/bin/lifestream"
# shellcheck disable=SC2016 # expanded when the stand-in runs, not here
good='#!/bin/sh\necho "$(nice) ${CARGO_BUILD_JOBS:-unset}" >> "$HESTIA_TEST_LOG"\n'
# shellcheck disable=SC2059
printf "$good" > "$dev/bin/hestia"; printf '#!/bin/sh\nexit 0\n' > "$dev/bin/hestia-tray"; chmod +x "$dev"/bin/*
echo '# Changelog' > "$dev/CHANGELOG.md"
git -C "$dev" init -q && git -C "$dev" add -A && git -C "$dev" commit -qm A
git init -q --bare "$T/origin.git"; git -C "$dev" push -q "$T/origin.git" main
git clone -q "$T/origin.git" "$T/checkout"; src="$T/checkout"
case "$src" in "$T"/*) ;; *) fail "the checkout is outside the scratch folder" ;; esac
export HESTIA_UPDATE_ORIGIN="$T/origin.git"
push() { echo "$1" >> "$dev/notes"; git -C "$dev" add -A && git -C "$dev" commit -qm "$1" && git -C "$dev" push -q "$T/origin.git" main; }
run() { rc=0; out="$("$LS" update auto run)" || rc=$?; }
# deferred, saying why, and nothing installed or moved
waits() { # words-in-the-reason what
  run
  [ "$rc" = 0 ] && [ "$(field "$out" last_result)" = deferred ] || fail "$2: not deferred ($rc): $out"
  case "$(field "$out" reason)" in *"$1"*) ;; *) fail "$2: the reason is not plain: $out" ;; esac
  [ "$(installed)" = "$have" ] && [ "$(id "$src")" = "$have" ] || fail "$2: something was installed or the checkout moved: $out"
}

bash "$src/install.sh" >"$T/install.log" 2>&1 || { cat "$T/install.log" >&2; fail "install failed"; }
have="$(id "$src")"; unit="$HOME/.config/systemd/user"; settings="$HOME/.config/hestia/settings"
[ -f "$unit/hestia-update.timer" ] && [ -f "$unit/hestia-update.service" ] || fail "setup did not install the update units"
grep -q "systemctl --user enable hestia-update.timer" "$T/calls.log" || fail "the update timer was not enabled"

# 1. off is the default, and off does nothing: no request, no fetch, nothing written
out="$("$LS" update auto status)"
[ "$out" = '{"enabled":false,"last_check":null,"last_result":null,"last_updated":null,"reason":null}' ] || fail "status after install: $out"
push B; B="$(id "$dev")"
before="$(git -C "$src" rev-parse origin/main)"; : > "$HESTIA_TEST_LOG"
run
[ "$rc" = 0 ] && [ "$(field "$out" enabled)" = false ] && [ "$(field "$out" last_result)" = null ] || fail "run while off: $rc $out"
[ "$(asked)" = 0 ] && [ "$(git -C "$src" rev-parse origin/main)" = "$before" ] && [ "$(installed)" = "$have" ] || fail "off still used the network or changed something"
[ ! -e "$XDG_DATA_HOME/hestia/auto-update.json" ] || fail "off wrote a state file"

# 2. the switch: one writer, every other line kept
printf 'scheme=dark\nsomething_else=1=2\n' >> "$settings"; cp "$settings" "$T/settings.before"
[ "$(field "$("$LS" update auto on)" enabled)" = true ] && grep -qx 'auto_update=on' "$settings" || fail "on"
[ "$(field "$("$LS" update auto off)" enabled)" = false ] && grep -qx 'auto_update=off' "$settings" || fail "off"
"$LS" update auto on >/dev/null
diff <(grep -v '^auto_update=' "$settings") "$T/settings.before" >/dev/null || fail "turning updates on or off changed other settings"
[ "$(grep -c '^auto_update=' "$settings")" = 1 ] || fail "more than one auto_update line"

# 3. not now: on battery, busy, a backup running; GitHub is not even asked
echo 0 > "$T/power/AC/online"; waits "on battery" "on battery"; quiet_computer
echo 'some avg10=90.00 avg60=0.00 avg300=0.00 total=0' > "$T/psi/cpu"; waits "busy" "busy processor"; quiet_computer
echo 'some avg10=90.00 avg60=0.00 avg300=0.00 total=0' > "$T/psi/io"; waits "busy" "busy disk"; quiet_computer
[ "$(asked)" = 0 ] || fail "GitHub was asked although the computer was not ready"
for lock in hestia-watch hestia-rehearse hestia-update; do
  out="$(flock "$XDG_RUNTIME_DIR/$lock.lock" "$LS" update auto run)" || fail "run under $lock failed: $out"
  [ "$(field "$out" last_result)" = deferred ] && [ "$(installed)" = "$have" ] && [ "$(id "$src")" = "$have" ] || fail "ran while $lock was held: $out"
done

# 4. checks that are not all green, or cannot be read, never update
for m in red pending missing none ratelimit garbage; do echo "$m" > "$T/mode"; waits "" "checks $m"; done
grep -q "auth=None" "$T/requests.log" && ! grep -v "auth=None" "$T/requests.log" || fail "the checks API was sent credentials"
grep -q "/repos/ogden-marrow/hestia/commits/$(git -C "$dev" rev-parse HEAD)/check-runs" "$T/requests.log" || fail "the checks asked about were not the target commit's"
echo green > "$T/mode"
HESTIA_UPDATE_CHECKS_API="http://127.0.0.1:1" waits "could not be asked" "unreachable"
HESTIA_UPDATE_CHECKS_API="http://example.invalid" waits "could not be asked" "a stand-in that is not on this computer"

# 5. anything of the person's own in the folder, untracked too, waits
echo mine > "$src/mine.txt"; waits "changes of its own" "an untracked file"; rm "$src/mine.txt"

# a coding assistant's folder inside the checkout is not part of the build and holds nothing up
mkdir -p "$src/.claude/worktrees"; echo x > "$src/.claude/worktrees/notes"

# 6. green: updates. main moves while GitHub is being asked: exactly the checked commit is installed
printf 'cd "%s" && echo C >> notes && git add -A && git commit -qm C && git push -q "%s" main\n' "$dev" "$T/origin.git" > "$T/hook"
: > "$T/calls.log"; : > "$HESTIA_TEST_LOG"
run
[ "$rc" = 0 ] && [ "$(field "$out" last_result)" = updated ] && [ "$(field "$out" reason)" = null ] || fail "green did not update: $rc $out"
C="$(id "$dev")"; [ "$C" != "$B" ] && [ ! -e "$T/hook" ] || fail "the test did not move main"
[ "$(installed)" = "$B" ] && [ "$(id "$src")" = "$B" ] || fail "installed $(installed), not the checked commit $B (main is at $C)"
have="$B"
case "$out" in *'"needs_relogin":false'*) ;; *) fail "the extension did not change but the event says otherwise: $out" ;; esac
[ "$(grep -c '^notify-send ' "$T/calls.log")" = 1 ] || fail "not exactly one notification"
grep -q "Hestia updated itself. Restart Hestia to use it.$" "$T/calls.log" || fail "the notification: $(grep notify "$T/calls.log")"
[ "$(field "$out" last_updated)" != null ] && [ "$(field "$out" last_check)" != null ] || fail "status lacks the times: $out"
grep -q '"kind":"hestia_updated".*"Hestia updated itself"' <<<"$("$LS" feed --limit 5)" || fail "the feed does not say Hestia updated itself"
read -r niceness jobs < "$HESTIA_TEST_LOG"
half=$(( $(nproc) / 2 )); [ "$half" -ge 1 ] || half=1; [ "$half" -le 4 ] || half=4
[ "$niceness" = 19 ] && [ "$jobs" -le "$half" ] || fail "the build ran at niceness $niceness with $jobs jobs"

# 7. the extension changed: the event and the notification say to log out
printf '// changed\n' >> "$dev/packaging/gnome-extension/hestia-clipboard@hestia.app/extension.js"; push D; D="$(id "$dev")"
: > "$T/calls.log"; run
[ "$(installed)" = "$D" ] || fail "did not update to D: $out"; have="$D"
case "$out" in *'"needs_relogin":true'*) ;; *) fail "no needs_relogin: $out" ;; esac
grep -q "Restart Hestia to use it. Log out to refresh the launcher.$" "$T/calls.log" || fail "the notification does not say to log out"

# 8. nothing new
run; [ "$rc" = 0 ] && [ "$(field "$out" last_result)" = up_to_date ] || fail "nothing new: $out"

# 9. a version the person rolled back is not put straight back
"$LS" update rollback >/dev/null || fail "rollback failed"
[ "$(installed)" = "$B" ] || fail "rollback did not go back to B"
run
[ "$(field "$out" last_result)" = deferred ] && [ "$(installed)" = "$B" ] || fail "the rolled-back version came straight back: $out"
push E; E="$(id "$dev")"; run; [ "$(installed)" = "$E" ] || fail "a newer version after a rollback was not installed: $out"; have="$E"

# 10. a commit that does not start, or does not build, is tried once; a newer one is tried again
printf '#!/bin/sh\necho tried >> "$HESTIA_TEST_LOG"\nexit 1\n' > "$dev/bin/hestia"; push F
: > "$T/calls.log"; : > "$HESTIA_TEST_LOG"; run
[ "$rc" = 1 ] && [ "$(field "$out" last_result)" = failed ] && [ "$(installed)" = "$have" ] || fail "a build that does not start: $rc $out"
grep -q '^notify-send ' "$T/calls.log" && fail "a failed update announced success"
run; [ "$rc" = 0 ] && [ "$(field "$out" last_result)" = deferred ] || fail "the failed commit was tried again: $out"
[ "$(grep -c tried "$HESTIA_TEST_LOG")" = 1 ] || fail "the failed commit was built again"
case "$out" in *'"step"'*) fail "the failed commit was built again: $out" ;; esac
# shellcheck disable=SC2059
printf "$good" > "$dev/bin/hestia"; rm "$dev/bin/hestia-tray"; push G
run; [ "$rc" = 1 ] && [ "$(field "$out" last_result)" = failed ] && [ "$(installed)" = "$have" ] || fail "a build that fails: $rc $out"
run; case "$out" in *'"step"'*) fail "the commit that did not build was built again: $out" ;; esac
printf '#!/bin/sh\nexit 0\n' > "$dev/bin/hestia-tray"; chmod +x "$dev/bin/hestia-tray"; push H; H="$(id "$dev")"
echo "notifications=off" >> "$settings"; : > "$T/calls.log"
run; [ "$(installed)" = "$H" ] || fail "a newer commit after a failed one was not installed: $out"
grep -q '^notify-send ' "$T/calls.log" && fail "notifications=off was ignored"

# 11. uninstall removes the units and what was recorded
bash "$src/uninstall.sh" >/dev/null 2>&1 || fail "uninstall failed"
[ ! -e "$unit/hestia-update.timer" ] && [ ! -e "$unit/hestia-update.service" ] && [ ! -e "$XDG_DATA_HOME/hestia/auto-update.json" ] || fail "uninstall left automatic update files"
echo "auto update ok"
