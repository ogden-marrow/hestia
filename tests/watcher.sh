#!/usr/bin/env bash
# The machine watcher on a brand-new home repository: first capture, then one commit per change, and no
# crash when nothing is set up. Runs in a scratch HOME; never touches the real one.
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
w="$here/packaging/libexec/watch.sh"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
mkdir -p "$T/home" "$T/repo"
# the watcher politely skips a busy computer; a CI runner that has just finished a build can look busy, so the test says "now"
export HOME="$T/home" XDG_RUNTIME_DIR="$T" HESTIA_NOW=1
# the description of the computer: a stand-in drive, pressure and power, never the real ones
mkdir -p "$T/drive/etc"; export HESTIA_ROOT_DIR="$T/drive" HESTIA_PSI_DIR="$T/psi" HESTIA_POWER_DIR="$T/power"
git config --global user.email t@t.t; git config --global user.name t
ls_bin="$here/target/release/lifestream"; [ -x "$ls_bin" ] || ls_bin="$here/target/debug/lifestream"
[ -x "$ls_bin" ] || { echo "build lifestream first (cargo build)" >&2; exit 2; }
export LIFESTREAM="$ls_bin"
run() { bash "$w" "$T/repo"; }
runf() { bash "$w" "$T/repo" || true; }   # a run that is expected to report FAILED
fail() { echo "FAIL: $*" >&2; exit 1; }

# no home repository yet: do nothing, quietly
run || fail "should exit quietly without a home repository"

# as `home create` leaves it: this computer's folder already holds a note
# shellcheck source=/dev/null
note="applications/linux/$(. /etc/os-release; echo "${ID:-linux}/${VERSION_ID:-unknown}")/README.md"
cd "$T/repo"; git init -q -b main .; touch tree.toml; mkdir -p "$(dirname "$note")"; echo "how this computer is set up" > "$note"; git add -A; git commit -qm init
echo 'export PATH=$PATH' > "$T/home/.bashrc"

run
grep -q "first capture of this computer" <<<"$(git log --format=%s)" || fail "no first capture commit"
[ -z "$(git status --short)" ] || fail "tree not clean after the first capture"
grep -q '"result":"ok' "$T/home/.local/share/hestia/watch.json" || fail "no status written"
# every run adds one line to the history the Stream's feed reads: when, the result and how many commits it made
hist="$T/home/.local/share/hestia/watch-history.jsonl"
[ "$(wc -l < "$hist")" = 1 ] || fail "the first run did not write exactly one history line"
grep -Eq '^\{"at":[0-9]+,"result":"ok[^"]*","commits":[1-9][0-9]*\}$' "$hist" || fail "the history line has no result and commit count: $(cat "$hist")"
# only the last 200 runs are kept
for i in $(seq 1 205); do echo "{\"at\":$i,\"result\":\"ok: filler\",\"commits\":0}" >> "$hist"; done
run
[ "$(wc -l < "$hist")" = 200 ] || fail "the history is not trimmed to 200 runs: $(wc -l < "$hist")"
tail -1 "$hist" | grep -q '"commits":0' || fail "the newest run is not last in the history"

echo 'export FOO=1' >> "$T/home/.bashrc"; run
grep -q "config, 1 files changed" <<<"$(git log -1 --format=%s)" || fail "a changed dotfile is not its own commit"

before=$(git rev-list --count HEAD); run
[ "$(git rev-list --count HEAD)" = "$before" ] || fail "an unchanged machine must make no commit"
# a secret in a captured file is withheld: never committed, and the status says so
tok="ghp_$(printf 'a1B2c3D4%.0s' 1 2 3 4 5)"
echo "export GITHUB_TOKEN=$tok" >> "$T/home/.bashrc"; run
grep -q "$tok" <<<"$(git log -p --all)" && fail "a secret was committed"
grep -q 'withheld' "$T/home/.local/share/hestia/watch.json" || fail "the status does not say a file was withheld"
grep -q "$tok" "$T/home/.local/share/hestia/watch.json" && fail "the status leaked the secret"
grep -q "$tok" "$T/home/.bashrc" || fail "the original file must be left alone"
# the rest of the shell file is still backed up; only the secret line is left out
cap=$(ls -d applications/linux/*/*)/dotfiles/.bashrc
[ -s "$cap" ] || fail "the shell file should be captured with the secret line left out, not dropped"
grep -q 'export PATH=' "$cap" || fail "ordinary lines of the shell file were lost"
grep -q 'looked like a secret' "$cap" || fail "the secret line was not replaced by a placeholder"
grep -q "$tok" "$cap" && fail "the captured copy still holds the secret"
# a private key anywhere in a shell file drops the whole captured copy
printf -- '-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n' >> "$T/home/.bashrc"; run
[ ! -e "$cap" ] || fail "a shell file holding a private key must not be captured at all"

# the push target is the URL git will really use: a pushInsteadOf to somewhere else is refused
git remote add origin https://github.com/someone/private-home.git
git config "url.file://$T/elsewhere.pushInsteadOf" https://github.com/someone/private-home.git
echo 'export BAR=2' >> "$T/home/.bashrc"; runf
grep -q 'FAILED: not pushed' "$T/home/.local/share/hestia/watch.json" || fail "a rewritten push target was not refused"
tail -1 "$hist" | grep -q '"result":"FAILED: not pushed' || fail "a failed run is not in the history"
# a live file that is a symlink into the repository is never deleted by capture (bootstrap layout)
git remote remove origin 2>/dev/null || true
echo 'export PATH=$PATH' > "$T/home/.bashrc"; run
rel=$(ls -d applications/linux/*/*)
cp "$rel/dotfiles/.bashrc" "$T/kept.bashrc"; rm -f "$T/home/.bashrc"; ln -s "$T/repo/$rel/dotfiles/.bashrc" "$T/home/.bashrc"
mark=$(git rev-parse HEAD)
run
[ -s "$rel/dotfiles/.bashrc" ] || fail "capture deleted a file that a live symlink points at"
grep -q 'dotfiles/.bashrc' <<<"$(git log --diff-filter=D --name-only --format= "$mark..HEAD")" && fail "a deletion of the live dotfile was committed"

# a capture that would drop most of what was captured before is refused, and the old copy stays
rm -f "$T/home/.bashrc"; cp "$T/kept.bashrc" "$T/home/.bashrc"
mkdir -p "$T/home/.config"
for f in .profile .bash_logout .nvidia-settings-rc .config/mimeapps.list .config/user-dirs.dirs; do echo "# $f" > "$T/home/$f"; done
run
rm -f "$T/home/.bashrc" "$T/home/.profile" "$T/home/.bash_logout" "$T/home/.nvidia-settings-rc" "$T/home/.config/mimeapps.list" "$T/home/.config/user-dirs.dirs"
run || true
[ -e "$rel/dotfiles/.profile" ] || fail "a mass deletion was not refused"
grep -q 'FAILED: capture failed' "$T/home/.local/share/hestia/watch.json" || fail "the refusal was not reported"
# a file that appears in the capture folder after the first capture is committed, not left untracked
echo 'export PATH=$PATH' > "$T/home/.bashrc"
for f in .profile .bash_logout .nvidia-settings-rc .config/mimeapps.list .config/user-dirs.dirs; do echo "# $f" > "$T/home/$f"; done
rel=$(ls -d applications/linux/*/*)
echo "a new kind of capture" > "$rel/new-capture.txt"; run
git ls-files --error-unmatch "$rel/new-capture.txt" >/dev/null 2>&1 || fail "a new capture file stayed untracked"
grep -q "new files captured (new-capture.txt)" <<<"$(git log -1 --format=%s)" || fail "the new file did not get its own plain commit"
[ -z "$(git status --short)" ] || fail "tree not clean after committing new capture files"
# the one deny-list: a sensitive path is never captured even if it is added to capture-paths.txt
mkdir -p "$T/home/.ssh"; echo "Host example" > "$T/home/.ssh/config"
# shellcheck disable=SC2088 # a literal '~/' line is what capture-paths.txt holds
echo '~/.ssh/config' >> "$rel/capture-paths.txt"
run
[ ! -e "$rel/dotfiles/.ssh/config" ] || fail "a path on the deny-list was captured"
git ls-files | grep -q '\.ssh' && fail "a path on the deny-list was committed"

# the deny-list also applies INSIDE a captured folder: the rest of the folder is kept, the refused file is not
mkdir -p "$T/home/.config/gtk-3.0" "$T/home/.config/htop"
echo "gtk-theme-name=Adwaita" > "$T/home/.config/gtk-3.0/settings.ini"; echo "file:///some/private/folder" > "$T/home/.config/gtk-3.0/bookmarks"
echo "hide_kernel_threads=1" > "$T/home/.config/htop/htoprc"; echo "k=v" > "$T/home/.config/htop/my-secret.conf"
run
[ -f "$rel/config/gtk-3.0/settings.ini" ] && [ -f "$rel/config/htop/htoprc" ] || fail "ordinary files inside captured folders were not kept"
[ ! -e "$rel/config/gtk-3.0/bookmarks" ] || fail "a bookmarks file inside a captured folder was captured"
[ ! -e "$rel/config/htop/my-secret.conf" ] || fail "a secret-named file inside a captured folder was captured"
git ls-files | grep -qE 'bookmarks|my-secret' && fail "a refused file inside a captured folder was committed"
grep -q "some/private/folder" "$T/home/.config/gtk-3.0/bookmarks" || fail "the original file must be left alone"

# signed in to Hestia: the repository must be vouched for by Hestia (a private repo of yours) before anything is sent
git config --unset-all "url.file://$T/elsewhere.pushInsteadOf" 2>/dev/null || true
git remote remove origin 2>/dev/null || true
git remote add origin https://github.com/someone/private-home.git
cat > "$T/fake-ls" <<EOF
#!/usr/bin/env bash
case "\$1 \$2" in
  "auth status") echo '{"event":"status","signed_in":true,"user":"someone"}' ;;
  "home check-private") exit 1 ;;
  *) exec "$ls_bin" "\$@" ;;
esac
EOF
chmod +x "$T/fake-ls"
echo 'export BAZ=3' >> "$T/home/.bashrc"
LIFESTREAM="$T/fake-ls" runf
grep -q "confirmed private repo of yours" "$T/home/.local/share/hestia/watch.json" || fail "a repository Hestia could not vouch for was pushed to"

# what the watcher learns about the push target is recorded for backup-state (#256): private:true only when Hestia vouched for it
pc="$T/home/.local/share/hestia/private-check.json"
[ ! -e "$pc" ] || fail "a failed, unexplained check must not record anything: $(cat "$pc")"
mkfake() { # the words and exit status of the fake `home check-private`
  cat > "$T/fake-ls" <<EOF
#!/usr/bin/env bash
case "\$1 \$2" in
  "auth status") echo '{"event":"status","signed_in":true,"user":"someone"}' ;;
  "home check-private") echo '$1'; exit $2 ;;
  "home record-private") echo "\$*" >> "$T/recorded"; exec "$ls_bin" "\$@" ;;
  *) exec "$ls_bin" "\$@" ;;
esac
EOF
}
# the engine is the ONE writer of private-check.json (#269): the watcher hands its answer to `home record-private`
rec() { grep -qx "home record-private -- someone/private-home $1" "$T/recorded" 2>/dev/null; }
mkfake '{"event":"offline"}' 1
echo 'export OFF=1' >> "$T/home/.bashrc"; HESTIA_NET_TIMEOUT=5 LIFESTREAM="$T/fake-ls" runf
[ ! -e "$pc" ] || fail "an offline check proves nothing and must not be recorded: $(cat "$pc")"
mkfake 'that repository is public' 1
echo 'export PUB=1' >> "$T/home/.bashrc"; HESTIA_NET_TIMEOUT=5 LIFESTREAM="$T/fake-ls" runf
grep -q '"slug":"someone/private-home"' "$pc" && grep -q '"private":false' "$pc" || fail "a public repository must be recorded as not private: $(cat "$pc" 2>/dev/null)"
rec false || fail "the watcher wrote private-check.json itself instead of through the engine's one writer"
mkfake '{"event":"private"}' 0
echo 'export PRIV=1' >> "$T/home/.bashrc"; HESTIA_NET_TIMEOUT=5 LIFESTREAM="$T/fake-ls" runf
grep -q '"slug":"someone/private-home"' "$pc" && grep -q '"private":true' "$pc" || fail "a verified private repository must be recorded: $(cat "$pc" 2>/dev/null)"
rec true || fail "the watcher wrote private-check.json itself instead of through the engine's one writer"
[ ! -e "$pc.tmp" ] || fail "a half-written private-check.json was left behind"

# the description of the computer (lifestream describe): only in the home repository the setting names, at most once a day,
# only on a quiet computer, as its own commit, and never a reason for the backup to fail
git remote remove origin
state="$T/home/.local/share/hestia"
rm -f "$state/last-describe"
run
[ ! -e machines ] || ! ls machines/*/drive.md >/dev/null 2>&1 || fail "a repository that is not the home repository was described"
mkdir -p "$T/home/.config/hestia"; echo "home=$T/repo" > "$T/home/.config/hestia/settings"
mkdir -p "$T/psi"; echo "some avg10=90.00 avg60=0 avg300=0 total=0" > "$T/psi/cpu"
run
[ ! -e "$state/last-describe" ] || fail "a busy computer was described"
rm -rf "$T/psi"
run
ls machines/*/README.md machines/*/drive.md machines/*/projects.md >/dev/null 2>&1 || fail "no description: $(cat "$state/watch.err")"
grep -q "machine: description of this computer updated" <<<"$(git log --format=%s)" || fail "the description is not its own commit"
[ -z "$(git status --short)" ] || fail "tree not clean after the description"
grep -q '"result":"ok' "$state/watch.json" || fail "describing made the run fail: $(cat "$state/watch.json")"
before=$(git rev-list --count HEAD); run
[ "$(git rev-list --count HEAD)" = "$before" ] || fail "a second run the same day made a commit"
rm -f "$state/last-describe"; run
[ "$(git rev-list --count HEAD)" = "$before" ] || fail "an unchanged computer made a commit a day later: $(git log -1 --stat)"
grep -q "$tok" <<<"$(cat machines/*/*.md)" && fail "a secret is in the description"
# a description that cannot be made is said, and the backup is still made
rm -f "$state/last-describe"; echo 'export AFTER=1' >> "$T/home/.bashrc"; HESTIA_ROOT_DIR="$T/no-such-drive" run
grep -q "description of this computer was not refreshed" "$state/watch.json" || fail "a failed description is not reported: $(cat "$state/watch.json")"
grep -q '"result":"ok' "$state/watch.json" || fail "a failed description failed the backup"
echo "watcher ok"
