#!/usr/bin/env bash
# A clean computer, end to end: install from this checkout into an empty home folder, check what was installed, make a
# home repository, let the watcher capture it once, dry-run a restore, scan the result, uninstall, and check the person's
# own files survived. Runs in a scratch HOME with stand-ins for every system command (systemctl, gsettings, ...), so it
# can never touch a real session. (Build first: install.sh builds if needed.)
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"   # keep the toolchain findable
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
export HOME="$T/home" XDG_DATA_HOME="$T/home/.local/share" XDG_RUNTIME_DIR="$T" PREFIX="$T/home/.local" HESTIA_HOME="$T/home/Home" HESTIA_NOW=1 HESTIA_ROOT_DIR="$T/drive" HESTIA_PSI_DIR="$T/psi" HESTIA_POWER_DIR="$T/power"
mkdir -p "$T/bin" "$HOME" "$T/drive/etc"   # the description of the computer looks at a stand-in drive, never the real one
fail() { echo "FAIL: $*" >&2; exit 1; }
for c in systemctl pkill gsettings gtk-update-icon-cache update-desktop-database dconf; do printf '#!/bin/sh\necho "%s $*" >> "%s/calls.log"\n' "$c" "$T" > "$T/bin/$c"; done
chmod +x "$T"/bin/*
# Hostile on purpose, like a CI runner: a decoy XDG_CONFIG_HOME (the settings live in ~/.config/hestia/ whatever it says),
# and no installed Hestia on PATH (a developer's own install would hide a script that calls a bare `lifestream`).
export XDG_CONFIG_HOME="$T/decoy-config"
clean_path="$(printf '%s' "$PATH" | tr ':' '\n' | grep -v '/\.local/bin$' | paste -sd:)"
export PATH="$T/bin:$clean_path"
git config --global user.email t@t.t; git config --global user.name t; git config --global init.defaultBranch main

# 1. install onto a computer that has never seen Hestia
bash "$here/install.sh" >"$T/install.log" 2>&1 || { cat "$T/install.log" >&2; fail "install.sh failed"; }
for b in hestia hestia-tray lifestream; do [ -x "$PREFIX/bin/$b" ] || fail "$b was not installed"; done
# Quit from the menu bar must stay quit: systemd restarts the tray only after a failure, never after a clean exit
grep -q "^Restart=on-failure$" "$here/packaging/systemd/hestia-tray.service" || fail "hestia-tray.service must restart on failure only, so Quit stays quit"
"$PREFIX/bin/lifestream" --version >/dev/null || fail "lifestream does not run"
for f in watch.sh capture.sh left-out.sh bootstrap.sh rehearse.sh restore-rules.sh layers.sh dconf-filter.sh capture-paths.default; do [ -e "$PREFIX/libexec/hestia/$f" ] || fail "libexec/$f missing"; done
for f in watch.sh capture.sh bootstrap.sh rehearse.sh dconf-filter.sh; do [ -x "$PREFIX/libexec/hestia/$f" ] || fail "$f is not executable"; done
cmp -s "$here/packaging/file-types.toml" "$PREFIX/libexec/hestia/file-types.toml" || fail "the list of file types was not installed"
grep -qx "home=$HESTIA_HOME" "$HOME/.config/hestia/settings" || fail "the home repository setting was not seeded in the app's settings"
[ ! -e "$HOME/.config/environment.d/hestia.conf" ] || fail "a second place for the home repository was written (one setting only)"
unit="$HOME/.config/systemd/user"
for u in hestia-watch.service hestia-watch.timer hestia-rehearse.service hestia-rehearse.timer hestia-update.service hestia-update.timer lifestream-nightly.service lifestream-morning.service hestia-tray.service; do [ -f "$unit/$u" ] || fail "$u missing"; done
grep -l '@[A-Z_]*@' "$unit"/* 2>/dev/null && fail "a systemd unit still has an unfilled placeholder"
grep -qx "ExecStart=$PREFIX/libexec/hestia/watch.sh" "$unit/hestia-watch.service" || fail "the watch unit must run the installed script and take the home repository from the setting, not carry its own copy"
grep -q '^OnActiveSec=' "$unit/hestia-watch.timer" || fail "the watch timer would not fire after install"
grep -qx "ExecStart=$PREFIX/libexec/hestia/rehearse.sh" "$unit/hestia-rehearse.service" || fail "the rehearsal unit must run the installed script"
grep -q '^OnCalendar=weekly' "$unit/hestia-rehearse.timer" && grep -q '^Persistent=true' "$unit/hestia-rehearse.timer" && grep -q '^RandomizedDelaySec=' "$unit/hestia-rehearse.timer" || fail "the rehearsal timer is not weekly, persistent and randomized"
grep -q '^IOSchedulingClass=idle' "$unit/hestia-rehearse.service" && grep -q '^Nice=' "$unit/hestia-rehearse.service" && grep -q '^ConditionACPower=true' "$unit/hestia-rehearse.service" || fail "the rehearsal runs at full priority or on battery"
grep -q "systemctl --user enable hestia-rehearse.timer" "$T/calls.log" || fail "the rehearsal timer was not enabled"
# Hestia's own model runtime (#295): its own port and folder, polite, on demand, never the system Ollama
for u in hestia-models.service hestia-models.socket hestia-models-proxy.service; do [ -f "$unit/$u" ] || fail "$u missing"; done
grep -qx "ListenStream=127.0.0.1:11436" "$unit/hestia-models.socket" || fail "the models socket must listen on loopback 11436 only"
grep -qx "Environment=OLLAMA_MODELS=%h/.local/share/hestia/models" "$unit/hestia-models.service" || fail "the models service must keep its models in Hestia's own folder"
for k in OLLAMA_KEEP_ALIVE=2m OLLAMA_MAX_LOADED_MODELS=1 OLLAMA_NUM_PARALLEL=1 Nice=19 IOSchedulingClass=idle Restart=on-failure StopWhenUnneeded=yes; do grep -qx "\(Environment=\)\?$k" "$unit/hestia-models.service" || fail "the models service lacks $k"; done
grep -q "Hestia's on-device models need Ollama installed; slice 2 will bundle it" "$unit/hestia-models.service" || fail "the models service has no plain sentence for a missing Ollama"
grep -rn '11434\|ollama\.service' "$unit"/hestia-models* && fail "a models unit names the system Ollama's port or service"
grep -q "systemctl --user enable hestia-models.socket" "$T/calls.log" || fail "the models socket was not enabled"
grep -q "enable hestia-models.service\|enable --now hestia-models.service\|start hestia-models.service" "$T/calls.log" && fail "the models runtime must start on demand, not at install"
if command -v systemd-analyze >/dev/null; then systemd-analyze --user verify "$unit/hestia-models.service" "$unit/hestia-models.socket" "$unit/hestia-models-proxy.service" 2>&1 | grep -i "hestia-models" && fail "systemd-analyze verify complains about the models units"; fi
grep -q "Exec=" "$HOME/.local/share/applications/app.hestia.Hestia.desktop" || fail "no desktop entry"
[ -d "$HOME/.local/share/gnome-shell/extensions/hestia-clipboard@hestia.app" ] || fail "the shell extension was not installed"
grep -q '^OnCalendar=daily' "$unit/hestia-update.timer" && grep -q '^Persistent=true' "$unit/hestia-update.timer" && grep -q '^RandomizedDelaySec=' "$unit/hestia-update.timer" || fail "the update timer is not daily, persistent and randomized"
grep -qx "ExecStart=$PREFIX/bin/lifestream update auto run\|ExecStart=%h/.local/bin/lifestream update auto run" "$unit/hestia-update.service" || fail "the update unit must run the installed lifestream"
grep -q '^IOSchedulingClass=idle' "$unit/hestia-update.service" && grep -q '^Nice=19' "$unit/hestia-update.service" && grep -q '^ConditionACPower=true' "$unit/hestia-update.service" || fail "the update runs at full priority or on battery"
grep -q "systemctl --user enable hestia-update.timer" "$T/calls.log" || fail "the update timer was not enabled"
grep -q '"enabled":false' <<<"$("$PREFIX/bin/lifestream" update auto status)" || fail "automatic updates are not off after an install"
grep -q "systemctl --user enable hestia-watch.timer" "$T/calls.log" || fail "the watch timer was not enabled"
# the build has its own folder; the installed programs and scripts are links through `current` (the units never name a build
# folder, so an update or rollback is one rename); install.json says which build is installed and where it came from
[ "$(find "$PREFIX/lib/hestia/builds" -mindepth 1 -maxdepth 1 | wc -l)" = 1 ] || fail "a fresh install should have exactly one build folder"
for b in hestia hestia-tray lifestream; do [ "$(readlink -f "$PREFIX/bin/$b")" = "$(readlink -f "$PREFIX/lib/hestia/current")/bin/$b" ] || fail "$b is not a link through the current build"; done
[ -L "$PREFIX/libexec/hestia" ] || fail "the scripts are not a link through the current build"
grep -l "lib/hestia/builds" "$unit"/* && fail "a systemd unit names a build folder"
grep -q "\"build_id\":\"$(git -C "$here" rev-parse --short=8 HEAD)" "$XDG_DATA_HOME/hestia/install.json" && grep -q "\"source\":\"checkout\",\"source_dir\":\"$here\"" "$XDG_DATA_HOME/hestia/install.json" || fail "install.json does not say what was installed from where: $(cat "$XDG_DATA_HOME/hestia/install.json" 2>&1)"

# 2. the person's own home repository, and a file of theirs that must survive everything below
mkdir -p "$HESTIA_HOME"; ( cd "$HESTIA_HOME" && git init -q . && touch tree.toml && git add -A && git commit -qm "Start the home repository" )
echo 'alias ll="ls -l"' > "$HOME/.bashrc"; echo "mine" > "$HESTIA_HOME/notes.txt"
git -C "$HESTIA_HOME" add notes.txt && git -C "$HESTIA_HOME" commit -qm "my notes"

# 3. the watcher captures this clean computer once; a local remote is refused (only a private GitHub repository is pushed to)
git init -q --bare "$T/remote.git"; git -C "$HESTIA_HOME" remote add origin "$T/remote.git"
# no argument: it finds the repository from the setting. It reports FAILED (exit 1) for the refused remote, checked below.
bash "$PREFIX/libexec/hestia/watch.sh" || [ "$?" = 1 ] || fail "the watcher crashed on a clean computer"
git -C "$HESTIA_HOME" log --format=%s | grep -q "first capture of this computer" || fail "the first capture was not committed"
ls "$HESTIA_HOME"/machines/*/machine.toml >/dev/null 2>&1 || fail "the watcher did not write this computer's fingerprint (it must use the installed lifestream, not whatever is on PATH): $(tail -3 "$XDG_DATA_HOME/hestia/watch.err" 2>&1)"
grep -q "FAILED: not pushed: remote is not a GitHub repository" "$XDG_DATA_HOME/hestia/watch.json" || fail "the watcher must refuse a remote that is not a private GitHub repository: $(cat "$XDG_DATA_HOME/hestia/watch.json")"
[ -z "$(git -C "$T/remote.git" rev-parse --verify -q main 2>/dev/null)" ] || fail "something was pushed to a non-GitHub remote"
[ -z "$(git -C "$HESTIA_HOME" status --short)" ] || fail "the home repository is not clean after a capture"
ls "$HESTIA_HOME"/machines/*/README.md "$HESTIA_HOME"/machines/*/drive.md >/dev/null 2>&1 || fail "the watcher did not describe this computer: $(tail -3 "$XDG_DATA_HOME/hestia/watch.err" 2>&1)"
grep -q "machine: description of this computer updated" <<<"$(git -C "$HESTIA_HOME" log --format=%s)" || fail "the description is not its own commit"

# 3b. one setting decides: pointing it elsewhere (absolute, ~/ and relative forms) moves the watcher, and nothing else is touched
before=$(git -C "$HESTIA_HOME" rev-list --count HEAD)
mkdir -p "$HOME/Other"; ( cd "$HOME/Other" && git init -q . && touch tree.toml && git add -A && git commit -qm "other" )
# shellcheck disable=SC2088 # "~/Other" is a literal setting value, not a path for the shell to expand
for form in "$HOME/Other" "~/Other" "Other"; do
  sed -i '/^home=/d' "$HOME/.config/hestia/settings"; echo "home=$form" >> "$HOME/.config/hestia/settings"
  bash "$PREFIX/libexec/hestia/watch.sh" || fail "the watcher failed for home=$form"
  git -C "$HOME/Other" log --format=%s | grep -q "first capture of this computer" || fail "home=$form did not move the watcher to the other repository. status: $(cat "$XDG_DATA_HOME/hestia/watch.json" 2>&1); errors: $(tail -5 "$XDG_DATA_HOME/hestia/watch.err" 2>&1); log: $(git -C "$HOME/Other" log --format=%s | head -3 | paste -sd'|')"
  git -C "$HOME/Other" reset -q --hard HEAD~1 2>/dev/null || true
done
[ "$(git -C "$HESTIA_HOME" rev-list --count HEAD)" = "$before" ] || fail "the watcher touched a repository the setting no longer names"
sed -i '/^home=/d' "$HOME/.config/hestia/settings"; echo "home=$HESTIA_HOME" >> "$HOME/.config/hestia/settings"

# 4. nothing private ended up in what was captured
"$PREFIX/bin/lifestream" secret-scan --repo "$HESTIA_HOME" --range all >/dev/null || fail "the captured history has a possible secret"
git -C "$HESTIA_HOME" ls-files | grep -qE '(^|/)\.(ssh|gnupg)/' && fail "a sensitive path was captured"

# 5. a restore is a dry run by default and changes nothing
echo 'my own bashrc' > "$HOME/.bashrc"
out=$(bash "$PREFIX/libexec/hestia/bootstrap.sh" "$HESTIA_HOME") || fail "bootstrap dry run failed"
echo "$out" | grep -q "dry run" || fail "bootstrap did not say it was a dry run"
[ "$(cat "$HOME/.bashrc")" = "my own bashrc" ] || fail "a dry run changed a file"

# 6. uninstall leaves the person's own things alone
bash "$here/uninstall.sh" >/dev/null || fail "uninstall failed"
for b in hestia hestia-tray lifestream; do [ ! -e "$PREFIX/bin/$b" ] || fail "$b survived uninstall"; done
[ ! -e "$unit/hestia-models.service" ] && [ ! -e "$unit/hestia-models.socket" ] && [ ! -e "$unit/hestia-models-proxy.service" ] || fail "the models units survived uninstall"
[ ! -e "$PREFIX/libexec/hestia" ] && [ ! -e "$unit/hestia-watch.timer" ] && [ ! -e "$unit/hestia-rehearse.timer" ] && [ ! -e "$unit/hestia-rehearse.service" ] && [ ! -e "$unit/hestia-update.timer" ] && [ ! -e "$unit/hestia-update.service" ] || fail "libexec or units survived uninstall"
[ "$(cat "$HESTIA_HOME/notes.txt")" = "mine" ] && [ -d "$HESTIA_HOME/.git" ] || fail "uninstall touched the home repository"
[ ! -e "$PREFIX/lib/hestia" ] && [ ! -e "$XDG_DATA_HOME/hestia/install.json" ] || fail "uninstall left the build folders or install.json behind"
[ "$(cat "$HOME/.bashrc")" = "my own bashrc" ] || fail "uninstall touched the person's files"
echo "install end to end ok"
