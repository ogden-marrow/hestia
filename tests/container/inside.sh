#!/usr/bin/env bash
# The person's side of tests/container-e2e.sh: runs inside the throwaway container as a new user with an empty home.
set -euo pipefail
fail() { echo "FAIL: $*" >&2; exit 1; }
step() { echo "== $*"; }
wait_for() { # seconds, what is awaited, command...
  local n="$1" what="$2"; shift 2
  for _ in $(seq 1 $((n * 5))); do "$@" >/dev/null 2>&1 && return 0; sleep 0.2; done
  fail "timed out waiting for $what"
}
[ -f /.dockerenv ] && [ "$(id -un)" = ada ] || fail "this runs only inside the test container"
command -v cargo rustc cc >/dev/null 2>&1 && fail "the clean machine has a compiler"

# the pretend GitHub, on loopback only; the token is made up here and lives in this container
port=8765
tok="gho_$(printf 'FAKE0123%.0s' 1 2 3 4 5)"
systemd-run --user --quiet --collect --unit=fake-github python3 /opt/e2e/fake-github.py "$port" "$tok"
fake_up() { (exec 3<>"/dev/tcp/127.0.0.1/$port"); }
wait_for 10 "the pretend GitHub" fake_up
export HESTIA_GITHUB_WEB="http://127.0.0.1:$port" HESTIA_GITHUB_API="http://127.0.0.1:$port"
# the services get the same, plus "do not wait for a quiet computer" (a build runner looks busy)
systemctl --user set-environment HESTIA_GITHUB_WEB="$HESTIA_GITHUB_WEB" HESTIA_GITHUB_API="$HESTIA_GITHUB_API" HESTIA_NOW=1

git config --global user.name Ada; git config --global user.email ada@example.invalid
# a few files of the person's own. No Pictures or Videos folder: not every computer has them.
mkdir -p "$HOME/Documents" "$HOME/Downloads"
echo "Dear Charles, the engine might compose music." > "$HOME/Documents/letter.txt"
echo "a,b" > "$HOME/Downloads/table.csv"

step "install.sh from the release tarball"
mkdir "$HOME/dl"; tar -xzf /opt/e2e/hestia-linux-x86_64.tar.gz -C "$HOME/dl"
"$HOME/dl/hestia-linux-x86_64/install.sh" >"$HOME/install.log" 2>&1 || { cat "$HOME/install.log" >&2; fail "install.sh failed"; }
export PATH="$HOME/.local/bin:$PATH"
for b in hestia hestia-tray lifestream; do command -v "$b" >/dev/null || fail "$b was not installed"; done
lifestream --version >/dev/null || fail "lifestream does not run"
hestia --list-scenes >/dev/null || fail "hestia does not start"
unit="$HOME/.config/systemd/user"
# the real systemd accepts every unit, and what should be on is on
out="$(systemd-analyze --user verify "$unit"/*.service "$unit"/*.timer "$unit"/*.socket 2>&1)" || fail "a unit does not verify: $out"
if grep -E "hestia|lifestream" <<<"$out"; then fail "systemd complains about a unit"; fi
for u in hestia-watch.timer hestia-rehearse.timer hestia-update.timer lifestream-nightly.timer lifestream-morning.timer hestia-models.socket; do
  systemctl --user is-enabled --quiet "$u" || fail "$u is not enabled"
  systemctl --user is-active --quiet "$u" || fail "$u is not running"
done
# before there is a home repository the watcher does nothing, successfully
systemctl --user start hestia-watch.service || fail "the watcher fails on a computer with no home repository"
[ ! -e "$HOME/Home" ] || fail "the watcher made something before there was a home repository"

step "sign in and create the home repository"
# the system keyring, unlocked as it is after logging in
echo -n unlock-the-test-keyring | gnome-keyring-daemon --unlock --components=secrets >/dev/null
out="$(timeout 60 lifestream auth login --json)" || fail "sign-in failed: $out"
grep -q '"event":"approved"' <<<"$out" || fail "sign-in was not approved: $out"
out="$(timeout 60 lifestream home create --json)" || fail "home create failed: $out"
grep -q '"event":"created"' <<<"$out" || fail "the home repository was not created: $out"
remote=/srv/github/ada/home.git
git -C "$remote" cat-file -e main:tree.toml || fail "the first copy did not reach the remote"
[ "$(git -C "$HOME/Home" remote get-url origin)" = "https://github.com/ada/home.git" ] || fail "origin is not the GitHub address"
grep -qF "$tok" <(printf 'protocol=https\nhost=github.com\n\n' | git -C "$HOME/Home" credential fill) || fail "git does not get the sign-in from the keyring"
if grep -rqF "$tok" "$HOME"; then fail "the token was written to a file in the home folder"; fi

step "the overnight scan"
systemctl --user start lifestream-nightly.service || fail "the overnight scan failed: $(journalctl --user -u lifestream-nightly.service --no-pager 2>&1 | tail -15)"
found="$(lifestream find letter)"
grep -q "Documents/letter.txt" <<<"$found" || fail "the scan did not record the person's file: $found"

step "the watcher commits and pushes"
status="$HOME/.local/share/hestia/watch.json"
remote_log() { git -C "$remote" log --format=%s main; }
systemctl --user start hestia-watch.service || fail "the watcher failed: $(cat "$status" 2>&1)"
grep -q "machine: first capture of this computer" <<<"$(remote_log)" || fail "the first capture was not pushed: $(cat "$status")"
grep -q '"result":"ok: .*pushed' "$status" || fail "the watcher does not say it pushed: $(cat "$status")"
[ "$(git -C "$HOME/Home" rev-parse HEAD)" = "$(git -C "$remote" rev-parse main)" ] || fail "the remote is behind the home repository"

# a change on the computer, noticed by the timer itself (brought forward so the test does not wait minutes)
planted="ghp_$(printf 'a1B2c3D4%.0s' 1 2 3 4 5)"
printf 'export EDITOR=nano\nexport GITHUB_TOKEN=%s\n' "$planted" >> "$HOME/.bashrc"
mkdir -p "$unit/hestia-watch.timer.d"
printf '[Timer]\nOnActiveSec=\nOnActiveSec=2s\nRandomizedDelaySec=0\nAccuracySec=1s\n' > "$unit/hestia-watch.timer.d/soon.conf"
systemctl --user daemon-reload; systemctl --user restart hestia-watch.timer
# (the timer's own override is a user setting too, so it is captured in the same commit)
pushed_change() { grep -q "machine: config, .*dotfiles/\.bashrc" <<<"$(remote_log)"; }
( wait_for 60 "the timer" pushed_change ) || fail "the timer did not commit and push the change: $(cat "$status"); remote: $(remote_log | head -3)"
history="$(git -C "$remote" log -p main)"
grep -q "export EDITOR=nano" <<<"$history" || fail "the change did not reach the remote"
if grep -qF "$planted" <<<"$history"; then fail "a secret reached the remote"; fi
grep -q '"state":"ok"' <<<"$(lifestream backup-state)" || fail "the backup does not report ok: $(lifestream backup-state)"

step "uninstall"
"$HOME/dl/hestia-linux-x86_64/uninstall.sh" >/dev/null || fail "uninstall failed"
for b in hestia hestia-tray lifestream; do [ ! -e "$HOME/.local/bin/$b" ] || fail "$b survived uninstall"; done
left="$(systemctl --user list-units --all --plain --no-legend 'hestia*' 'lifestream*' | grep -E ' (active|activating|failed) ' || true)"
[ -z "$left" ] || fail "something of Hestia is still running after uninstall: $left"
[ -f "$HOME/Home/tree.toml" ] && [ -s "$HOME/Documents/letter.txt" ] || fail "uninstall touched the person's things"
echo "install end to end in a clean container ok"
