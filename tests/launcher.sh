#!/usr/bin/env bash
# Press real keys on the Alt+Space bar: a headless GNOME Shell on a private bus with a throwaway HOME
# and two pretend apps. Nothing of the person's session or files is touched.
#   tests/launcher.sh [path/to/hestia] [path/to/launcher.js]
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
engine=$(readlink -f "${1:-$HOME/.local/bin/hestia}" || true)
launcher=$(readlink -f "${2:-$here/../packaging/gnome-extension/hestia-clipboard@hestia.app/launcher.js}")
for tool in gnome-shell dbus-run-session gsettings; do
    command -v "$tool" >/dev/null || { echo "skip: $tool is not installed"; exit 0; }
done
[ -x "$engine" ] || { echo "skip: no hestia engine at '$engine' (build one, or pass its path)"; exit 0; }

T=$(mktemp -d /tmp/ht.XXXXXX)
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/run" "$T/home/.local/bin" "$T/home/.local/share/applications" "$T/home/.local/share/gnome-shell/extensions"
chmod 700 "$T/run"
ln -s "$engine" "$T/home/.local/bin/hestia"
cp -r "$here/launcher" "$T/home/.local/share/gnome-shell/extensions/hestia-test@local"
for app in "one:Zzqtest" "two:Zzqtest Two"; do
    printf '#!/bin/sh\necho %s >> %s/launched\n' "${app%%:*}" "$T" > "$T/${app%%:*}.sh"
    chmod +x "$T/${app%%:*}.sh"
    printf '[Desktop Entry]\nType=Application\nName=%s\nExec=%s/%s.sh\n' "${app#*:}" "$T" "${app%%:*}" \
        > "$T/home/.local/share/applications/zzqtest-${app%%:*}.desktop"
done

env -i PATH=/usr/bin:/bin LANG=C.UTF-8 HOME="$T/home" XDG_RUNTIME_DIR="$T/run" XDG_CONFIG_HOME="$T/home/.config" \
    XDG_DATA_HOME="$T/home/.local/share" XDG_CACHE_HOME="$T/home/.cache" \
    XDG_DATA_DIRS=/usr/share/ubuntu:/usr/share/gnome:/usr/local/share:/usr/share XDG_CURRENT_DESKTOP=ubuntu:GNOME \
    GSETTINGS_BACKEND=keyfile HT_LAUNCHER="$launcher" HT_DONE="$T/done" HT_LOG="$T/launched" T="$T" \
    timeout 120 dbus-run-session -- bash -c '
        gsettings set org.gnome.shell disable-user-extensions false
        gsettings set org.gnome.shell enabled-extensions "[\"hestia-test@local\"]"
        gsettings set org.gnome.shell welcome-dialog-last-shown-version "999"
        gnome-shell --headless --virtual-monitor 1280x720 > "$T/shell.log" 2>&1 &
        shell=$!
        for _ in $(seq 1 180); do [ -e "$T/done" ] && break; kill -0 "$shell" 2>/dev/null || break; sleep 0.5; done
        kill "$shell" 2>/dev/null; sleep 1; kill -9 "$shell" 2>/dev/null; true' >/dev/null 2>&1 || true

grep -ao 'HT .*' "$T/shell.log" | sed 's/^HT //' || true
if [ "$(cat "$T/done" 2>/dev/null)" != "done" ]; then
    echo "launcher test did not finish:"; tail -20 "$T/shell.log"; exit 1
fi
if grep -aq 'HT check FAIL' "$T/shell.log"; then echo "launcher test: FAILED"; exit 1; fi
echo "launcher test: passed"
