#!/usr/bin/env bash
# The machine watcher when things go wrong (issues #166-#172): every failure is a visible result that starts with
# FAILED, a stuck backup unsticks itself, and nothing hangs. Hostile on purpose: a fake HOME, fake gh, a fake git remote
# (a bare repository in a temp folder) and a fake "GitHub URL" for it. Never touches the real HOME or any real repository.
# shellcheck disable=SC2088 # a literal "~/" is what capture-paths.txt holds
# shellcheck disable=SC2254 # want() takes a glob on purpose
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
w="$here/packaging/libexec/watch.sh"
T="$(mktemp -d)"; trap 'chmod -R u+rwX "$T" 2>/dev/null; rm -rf "$T"' EXIT
# KEEP_GOING=1 lists every failing check instead of stopping at the first (to see which checks an old build fails)
bad=0
fail() { echo "FAIL: $*" >&2; bad=$((bad+1)); [ -z "${KEEP_GOING:-}" ] && exit 1; return 0; }
# the sandbox guard: every write below happens under $T, and the home is never a real one
export HOME="$T/home"
guard() { case "$HOME" in "$T"/*) ;; *) fail "HOME is not in the sandbox: $HOME" ;; esac; case "$HOME" in /home/*|/root*) fail "HOME looks real: $HOME" ;; esac; }
mkdir -p "$HOME"; guard
export GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_GLOBAL="$HOME/.gitconfig" XDG_RUNTIME_DIR="$T" HESTIA_NOW=1
ls_bin="$here/target/release/lifestream"; [ -x "$ls_bin" ] || ls_bin="$here/target/debug/lifestream"
[ -x "$ls_bin" ] || { echo "build lifestream first (cargo build)" >&2; exit 2; }
export LIFESTREAM="$ls_bin"
. /etc/os-release; rel="applications/linux/${ID:-linux}/${VERSION_ID:-unknown}"

# fake GitHub: git asks where "origin" pushes (answer: a GitHub URL) but really talks to the local bare repository;
# gh says private unless told otherwise; a push can be made to hang.
real_git="$(command -v git)"; mkdir -p "$T/bin"
cat > "$T/bin/git" <<EOF
#!/usr/bin/env bash
for a in "\$@"; do
  [ "\$a" = get-url ] && { echo https://github.com/someone/private-home.git; exit 0; }
  [ "\$a" = push ] && [ "\${FAKE_HANG:-}" = 1 ] && exec sleep 30
done
exec "$real_git" "\$@"
EOF
cat > "$T/bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${FAKE_GH:-true}"; exit "${FAKE_GH_RC:-0}"
EOF
# a Hestia that is signed in, whose check-private says whatever FAKE_CP says
cat > "$T/fake-ls" <<EOF
#!/usr/bin/env bash
case "\$1 \$2" in
  "auth status") echo '{"event":"status","signed_in":true,"user":"someone"}' ;;
  "home check-private") echo "\$FAKE_CP"; exit 1 ;;
  *) exec "$ls_bin" "\$@" ;;
esac
EOF
chmod +x "$T/bin/git" "$T/bin/gh" "$T/fake-ls"
export PATH="$T/bin:$PATH"

n=0
fresh() { # a new sandbox: home, a home repository that is already pushed once, and the bare "GitHub" side
  n=$((n+1)); S="$T/s$n"; mkdir -p "$S/home"; export HOME="$S/home" XDG_RUNTIME_DIR="$S" GIT_CONFIG_GLOBAL="$S/home/.gitconfig"; guard
  git config --global user.email t@t.t; git config --global user.name t
  git init -q --bare -b main "$S/remote.git"
  git init -q -b main "$S/repo"; touch "$S/repo/tree.toml"
  git -C "$S/repo" add -A; git -C "$S/repo" commit -qm init
  git -C "$S/repo" remote add origin "$S/remote.git"; git -C "$S/repo" push -q origin main
  r="$S/repo"; unset FAKE_HANG FAKE_GH FAKE_GH_RC FAKE_CP
}
paths() { mkdir -p "$r/$rel"; printf '%s\n' "$@" > "$r/$rel/capture-paths.txt"; }   # what to capture, instead of the default list
watch() { rc=0; bash "$w" "$r" || rc=$?; }
result() { sed -E 's/.*"result":"(.*)"\}$/\1/' "$HOME/.local/share/hestia/watch.json"; }
want() { case "$(result)" in $1) ;; *) fail "$2 (result: $(result))" ;; esac; }
tracked() { git -C "$r" ls-files --error-unmatch -- "$1" >/dev/null 2>&1; }
clean() { [ -z "$(git -C "$r" status --porcelain -uall -- "$rel")" ]; }
tok="ghp_$(printf 'a1B2c3D4%.0s' 1 2 3 4 5)"

# ---- #166: a commit that fails is a FAILED result with the reason, never "ok"
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
git -C "$r" config commit.gpgsign true; git -C "$r" config gpg.program /bin/false
watch; [ "$rc" = 1 ] || fail "a failed commit must exit 1 (got $rc)"
want 'FAILED: git commit failed: *' "a commit that could not be signed was not reported as FAILED"
want '*gpg*' "the result must carry the first line of git's complaint"
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
git config --global --unset user.email; git config --global --unset user.name; git config --global user.useConfigOnly true
watch; want 'FAILED: git commit failed: *' "a commit without a git identity was not reported as FAILED"
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; watch; want 'ok:*' "a good run must be ok"
echo 'export B=2' >> "$HOME/.bashrc"; printf 'garbage' > "$r/.git/index"
watch; want 'FAILED: *' "a corrupt index was not reported as FAILED"
# one canonical path for the reason: the result is one valid JSON line with the quotes in it made safe
grep -q '^{"at":[0-9]*,"result":"FAILED: [^"]*"}$' "$HOME/.local/share/hestia/watch.json" || fail "watch.json is not one clean JSON line"

# ---- #253: a failed commit leaves its files staged; once the cause is fixed the next run commits them normally
hist() { tail -1 "$HOME/.local/share/hestia/watch-history.jsonl"; }
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
git config --global --unset user.email; git config --global --unset user.name; git config --global user.useConfigOnly true
watch; want 'FAILED: git commit failed: *' "setup: the first capture without a git identity must fail"
hist | grep -q '"result":"FAILED: git commit failed' || fail "the failed first capture is not in the history"
git config --global user.email t@t.t; git config --global user.name t
watch; want 'ok:*' "after the git identity was set, the first capture still did not commit"
git -C "$r" log --format=%s | grep -qx 'machine: first capture of this computer' || fail "the run after the fix did not make the first capture commit"
clean || fail "tree not clean after the fixed first capture"
git -C "$r" show "HEAD:$rel/dotfiles/.bashrc" | grep -q 'export A=1' || fail "the first capture lost the captured file"
hist | grep -Eq '^\{"at":[0-9]+,"result":"ok[^"]*","commits":[1-9][0-9]*\}$' || fail "the history does not record the fixed run as ok with its commits: $(hist)"
# a later commit that fails (cannot be signed), then the fix: one ordinary commit, nothing left staged
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; watch; want 'ok:*' "setup for a later failed commit"
echo 'export B=2' >> "$HOME/.bashrc"
git -C "$r" config commit.gpgsign true; git -C "$r" config gpg.program /bin/false
watch; want 'FAILED: git commit failed: *' "setup: an unsignable later commit must fail"
git -C "$r" config --unset commit.gpgsign
watch; want 'ok:*' "after signing was fixed, the later change still did not commit"
git -C "$r" log -1 --format=%s | grep -q 'config, 1 files changed' || fail "the later change was not committed as an ordinary change: $(git -C "$r" log -1 --format=%s)"
git -C "$r" show "HEAD:$rel/dotfiles/.bashrc" | grep -q 'export B=2' || fail "the later change is not in the commit"
clean || fail "tree not clean after the fixed later commit"
[ -z "$(git -C "$r" diff --cached --name-only)" ] || fail "something is still staged"
hist | grep -Eq '"result":"ok[^"]*","commits":[1-9]' || fail "the history does not record the fixed later run: $(hist)"

# ---- #167: another computer pushed first: fetch, rebase, push; a real conflict is FAILED and leaves no half rebase
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; watch; want 'ok:*pushed*' "the first push failed"
git clone -q "$S/remote.git" "$S/other"; mkdir -p "$S/other/applications/linux/other/1"
echo hi > "$S/other/applications/linux/other/1/note.txt"; git -C "$S/other" add -A; git -C "$S/other" commit -qm "other computer"; git -C "$S/other" push -q origin main
echo 'export B=2' >> "$HOME/.bashrc"; watch
want 'ok:*pushed*' "a push rejected because another computer pushed first was not fixed by fetch and rebase"
[ -z "$(git -C "$r" log origin/main..HEAD --oneline)" ] || fail "commits are still unpushed"
git -C "$S/remote.git" show main:applications/linux/other/1/note.txt >/dev/null || fail "the other computer's file was lost"
echo 'export C=3' >> "$HOME/.bashrc"
mkdir -p "$S/other/$rel/dotfiles"; git -C "$S/other" pull -q --rebase origin main; echo "different" > "$S/other/$rel/dotfiles/.bashrc"
git -C "$S/other" add -A; git -C "$S/other" commit -qm "same file"; git -C "$S/other" push -q origin main
watch; want 'FAILED: could not combine*' "a rebase conflict was not reported as FAILED"
[ ! -d "$r/.git/rebase-merge" ] && [ ! -d "$r/.git/rebase-apply" ] || fail "a half-finished rebase was left behind"

# ---- #168: one huge file is skipped and listed, not pushed; the scanner tells "could not look" from "found one"
fresh; paths '~/.config/big' '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
mkdir -p "$HOME/.config/big"; head -c 5000 /dev/zero | tr '\0' 'x' > "$HOME/.config/big/huge.bin"; echo small > "$HOME/.config/big/small.txt"
HESTIA_MAX_FILE_BYTES=1000 watch
want 'ok:*' "a big file must not fail the whole capture"
[ ! -e "$r/$rel/config/big/huge.bin" ] || fail "a file over the size cap was captured"
tracked "$rel/config/big/small.txt" || fail "the small file next to the big one was lost"
grep -q 'huge.bin' "$r/$rel/SKIPPED.txt" || fail "the skipped big file is not listed in SKIPPED.txt"
want '*skipped*' "the result does not say a file was skipped"
clean || fail "tree not clean"
set +e; "$ls_bin" secret-scan "$T/does-not-exist" >/dev/null 2>&1; rc=$?; set -e
[ "$rc" = 2 ] || fail "a scanner that could not read a file must exit 2, not 1 (a finding) (got $rc)"
truncate -s 64M "$T/sparse"
set +e; ( ulimit -v 48000; "$ls_bin" secret-scan "$T/sparse" >/dev/null 2>&1 ); rc=$?; set -e
[ "$rc" = 0 ] || fail "scanning a 64 MB file must stream, not read it all into memory (exit $rc)"
rm -f "$T/sparse"

# ---- #169: a file name with a newline plus a token is withheld; an unsent commit that holds a secret is redone clean
fresh; paths '~/.config/odd'; mkdir -p "$HOME/.config/odd"
printf 'token=%s\n' "$tok" > "$HOME/.config/odd/$(printf 'x\ny.txt')"; echo ok > "$HOME/.config/odd/plain.txt"
watch; want 'ok:*pushed*' "a secret in a file with a newline in its name blocked the push or was committed (see the note)"
want '*withheld*' "the withheld file was not counted"
grep -q "$tok" <<<"$(git -C "$S/remote.git" log -p --all)" && fail "the secret reached the remote"
tracked "$rel/config/odd/plain.txt" || fail "the ordinary file next to it was lost"
out="$("$ls_bin" secret-scan -z "$HOME/.config/odd" 2>/dev/null | tr '\0' '|')" || true
case "$out" in "$HOME/.config/odd/x"$'\n'"y.txt|1|github token|"*) ;; *) false ;; esac || fail "secret-scan -z must print path, line and rule NUL-separated (got: $out)"
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
printf 'token=%s\n' "$tok" > "$r/leak.txt"; git -C "$r" add -A; git -C "$r" commit -qm "bad"; git -C "$r" rm -q leak.txt; git -C "$r" commit -qm "delete it"
watch; want 'ok:*pushed*' "a secret-flagged unsent commit blocked the pushes for good"
grep -q "$tok" <<<"$(git -C "$r" log -p --all)" && fail "the secret is still in the history"
want '*started again*' "the result does not say what was redone"

# ---- #170: (a) a mass deletion needs one way to confirm, and a changed capture list resets the baseline
many() { mkdir -p "$HOME/.config/many"; for i in 1 2 3 4 5 6; do echo "f$i" > "$HOME/.config/many/f$i"; done; }
fresh; paths '~/.config/many' '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; many; watch; want 'ok:*' "setup"
rm -rf "$HOME/.config/many"; watch; want 'FAILED: capture failed: REFUSED*touch*' "the refusal does not say how to confirm"
tracked "$rel/config/many/f1" || fail "the refusal deleted the old copy"
touch "$r/$rel/.accept-smaller-capture"; watch; want 'ok:*' "after confirming, the capture is still refused"
[ ! -e "$r/$rel/config/many/f1" ] || fail "the confirmed smaller capture was not made"
[ ! -e "$r/$rel/.accept-smaller-capture" ] || fail "the confirmation is not used up"
fresh; paths '~/.config/many' '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; many; watch
paths '~/.bashrc'; rm -rf "$HOME/.config/many"; watch; want 'ok:*' "changing the capture list must reset the mass-deletion baseline"
# (b) one unreadable file is skipped and listed, the rest is captured
if [ "$(id -u)" != 0 ]; then
  fresh; paths '~/.config/many'; many; chmod 000 "$HOME/.config/many/f3"; watch
  chmod 600 "$HOME/.config/many/f3"
  want 'ok:*' "one unreadable file failed the whole capture"
  tracked "$rel/config/many/f1" || fail "the readable files were not captured ($(result); $(cat "$HOME/.local/share/hestia/watch.err"); $(git -C "$r" ls-files | tr "\n" " "))"
  grep -q 'f3' "$r/$rel/SKIPPED.txt" || fail "the unreadable file is not listed"
else echo "skipped: running as root, chmod 000 does not stop root"; fi
# (c) an apostrophe, a # or a space in a path, and a trailing comment
fresh; paths "~/it's.conf  # a note" '~/a#b.conf' '~/spaced name.conf' '# ~/commented'
echo 1 > "$HOME/it's.conf"; echo 2 > "$HOME/a#b.conf"; echo 3 > "$HOME/spaced name.conf"; echo 4 > "$HOME/commented"
watch; want 'ok:*' "a path with an apostrophe or # killed the capture"
for f in "it's.conf" "a#b.conf" "spaced name.conf"; do tracked "$rel/dotfiles/$f" || fail "$f was not captured"; done
[ ! -e "$r/$rel/dotfiles/commented" ] || fail "a commented-out path was captured"

# ---- #171: names with spaces or non-ASCII letters are committed at once
fresh; paths '~/.config/odd' '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; mkdir -p "$HOME/.config/odd"; echo a > "$HOME/.config/odd/first"; watch
echo b > "$HOME/.config/odd/häl lö.conf"; echo c > "$HOME/.config/odd/with space"; watch
tracked "$rel/config/odd/häl lö.conf" && tracked "$rel/config/odd/with space" || fail "a file with a space or an accent stayed untracked"
clean || fail "tree not clean after files with unusual names"

# ---- #172: a stale index.lock, a hung push, a held lock, endless waiting, and the reason a repository is refused
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; watch
touch "$r/.git/index.lock"; echo 'export B=2' >> "$HOME/.bashrc"; watch; want 'git is busy*' "a fresh index.lock must be respected"
touch -d '1 hour ago' "$r/.git/index.lock"; watch; want 'ok:*' "a stale index.lock wedged the watcher"
[ ! -e "$r/.git/index.lock" ] || fail "the stale lock was not removed"
echo 'export C=3' >> "$HOME/.bashrc"; start=$SECONDS; FAKE_HANG=1 HESTIA_NET_TIMEOUT=2 watch
[ $((SECONDS - start)) -lt 20 ] || fail "a hung push held the watcher for $((SECONDS - start)) s"
want 'FAILED: push timed out*' "a hung push was not reported as timed out"
grep -q '^TimeoutStartSec=' "$here/packaging/systemd/hestia-watch.service" || fail "the watch service has no TimeoutStartSec"
grep -q '^SuccessExitStatus=75' "$here/packaging/systemd/hestia-watch.service" || fail "a second run that finds the lock held must not make the unit fail"
# a second run while one is running says so instead of letting "Capture now" claim it captured
( exec 8>"$S/hestia-watch.lock"; flock 8; sleep 6 ) & sleep 1
watch; [ "$rc" = 75 ] || fail "a run that finds the lock held must exit 75 (got $rc)"
want 'busy: another capture*' "the result does not say another capture is running"
wait
# quiet-gating has an upper bound
mkdir -p "$S/psi"; echo 'some avg10=90.00 avg60=90.00 avg300=90.00 total=1' > "$S/psi/cpu"
unset HESTIA_NOW; export HESTIA_PSI_DIR="$S/psi" HESTIA_MAX_WAIT=3600
date +%s > "$HOME/.local/share/hestia/last-capture"; watch; want 'busy: waiting*' "a busy computer must wait"
echo $(( $(date +%s) - 7200 )) > "$HOME/.local/share/hestia/last-capture"; watch; want 'ok:*' "waiting for a quiet moment must have an upper bound"
unset HESTIA_PSI_DIR HESTIA_MAX_WAIT; export HESTIA_NOW=1
# why a repository is refused: four different things to do about it
cp_state() { # what the engine says -> what the person is told
  fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"
  FAKE_CP="$1" LIFESTREAM="$T/fake-ls" watch; want "FAILED: not pushed: $2*" "check-private said $1"
}
cp_state '{"event":"failed","kind":"offline"}' 'offline'
cp_state '{"event":"failed","kind":"other","message":"you are not signed in to GitHub"}' 'signed out'
cp_state '{"event":"failed","kind":"other","message":"that repository was not found"}' 'the repository is gone'
cp_state '{"event":"failed","kind":"other","message":"that repository is public"}' 'the repository is public'
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; FAKE_GH=false watch
want 'FAILED: not pushed: the repository is public*' "the GitHub CLI path does not say the repository is public"
# ---- #173: the capture list survives an OS upgrade; symlinked dotfiles are captured by content; a nested git repository is
#      stored as files; deb822 apt sources are captured
osd="applications/linux/${ID:-linux}"
fresh; mkdir -p "$r/$osd/0.1" "$r/$osd/0.2"
printf '%s\n' '~/.bashrc' > "$r/$osd/0.1/capture-paths.txt"; printf '%s\n' '~/.bashrc' '~/.myrc' > "$r/$osd/0.2/capture-paths.txt"
echo a > "$HOME/.bashrc"; echo b > "$HOME/.myrc"; watch; want 'ok:*' "setup for the carried-forward list"
grep -qx '~/.myrc' "$r/$rel/capture-paths.txt" || fail "an OS upgrade lost the person's added path (the list was re-seeded from the default)"
tracked "$rel/dotfiles/.myrc" || fail "the carried-forward path was not captured"
echo c > "$HOME/.third"; echo '~/.third' >> "$r/$rel/capture-paths.txt"; watch
grep -qx '~/.third' "$r/$rel/capture-paths.txt" || fail "an existing list was overwritten"

fresh; paths '~/.bashrc' '~/.outside' '~/.mylink' '~/.tokrc' '~/.config/stowed'
mkdir -p "$HOME/dots" "$HOME/.config/stowed"
echo 'export A=1' > "$HOME/dots/bashrc"; ln -s "$HOME/dots/bashrc" "$HOME/.bashrc"
ln -s /etc/hostname "$HOME/.outside"
printf 'machine x login y\n' > "$HOME/.netrc"; ln -s "$HOME/.netrc" "$HOME/.mylink"
printf 'token=%s\n' "$tok" > "$HOME/dots/tokrc"; ln -s "$HOME/dots/tokrc" "$HOME/.tokrc"
echo 'inner' > "$HOME/dots/inner.conf"; ln -s "$HOME/dots/inner.conf" "$HOME/.config/stowed/inner.conf"; ln -s /etc/hostname "$HOME/.config/stowed/out.conf"
watch; want 'ok:*' "symlinked dotfiles broke the capture"
[ -f "$r/$rel/dotfiles/.bashrc" ] && [ ! -L "$r/$rel/dotfiles/.bashrc" ] && grep -q 'A=1' "$r/$rel/dotfiles/.bashrc" || fail "a symlinked dotfile was not captured by content"
git -C "$r" ls-files -s -- "$rel/dotfiles/.bashrc" | grep -q '^120000' && fail "a symlink was committed as a symlink blob"
[ ! -e "$r/$rel/dotfiles/.outside" ] || fail "a symlink to a file outside the home folder was captured"
[ ! -e "$r/$rel/dotfiles/.mylink" ] || fail "a symlink to a never-captured file was captured"
grep -q '.outside' "$r/$rel/SKIPPED.txt" && grep -q '.mylink' "$r/$rel/SKIPPED.txt" || fail "the refused symlinks are not listed in SKIPPED.txt"
grep -q "$tok" <<<"$(git -C "$S/remote.git" log -p --all)" && fail "a secret behind a symlink reached the remote"
grep -q inner "$r/$rel/config/stowed/inner.conf" && [ ! -L "$r/$rel/config/stowed/inner.conf" ] || fail "a symlink inside a captured folder was not captured by content"
[ ! -e "$r/$rel/config/stowed/out.conf" ] || fail "a symlink inside a folder that leaves the home folder was captured"
if git -C "$r" ls-files -s | grep -q '^120000'; then fail "a symlink blob is in the repository"; fi

fresh; paths '~/.config/nvim'; mkdir -p "$HOME/.config/nvim/lua"; echo 'vim.o.number=true' > "$HOME/.config/nvim/init.lua"
git init -q "$HOME/.config/nvim"; echo x > "$HOME/.config/nvim/lua/a.lua"
watch; want 'ok:*' "a nested git repository broke the capture"
tracked "$rel/config/nvim/init.lua" && tracked "$rel/config/nvim/lua/a.lua" || fail "the files of a captured git clone were not stored"
[ ! -e "$r/$rel/config/nvim/.git" ] || fail "the clone's .git was copied"
git -C "$r" ls-files -s | grep -q '^160000' && fail "a nested repository became a gitlink with no content"

fresh; paths '~/.bashrc'; echo a > "$HOME/.bashrc"; mkdir -p "$T/apt$n"
printf 'Types: deb\nURIs: https://example.com/repo\nSuites: stable\nComponents: main\n' > "$T/apt$n/ext.sources"
echo 'deb https://example.com/old stable main' > "$T/apt$n/ext.list"; echo 'Types: deb' > "$T/apt$n/ubuntu.sources"
HESTIA_APT_SOURCES_DIR="$T/apt$n" watch; want 'ok:*' "setup for apt sources"
tracked "$rel/apt-sources/ext.sources" || fail "a deb822 .sources file was not captured"
tracked "$rel/apt-sources/ext.list" || fail "a .list file was not captured"
tracked "$rel/apt-sources/ubuntu.sources" && fail "the distribution's own sources file was captured"

# ---- #227: everything left out is listed with a plain reason (lifestream left-out), counted in backup-state, and the list
#      never holds a secret. Each kind is made on purpose here.
fresh; guard
paths '~/.bashrc' '~/.config/big' '~/.config/many' '~/.config/gtk-3.0' '~/.ssh/config' '~/.config/odd' '~/.outside' '~/.mylink'
printf 'export A=1\nexport GITHUB_TOKEN=%s\nexport ALSO=%s\n' "$tok" "$tok" > "$HOME/.bashrc"
mkdir -p "$HOME/.config/big" "$HOME/.config/gtk-3.0" "$HOME/.ssh" "$HOME/.config/odd"; many
head -c 5000 /dev/zero | tr '\0' 'x' > "$HOME/.config/big/huge.bin"
echo "gtk-theme-name=Adwaita" > "$HOME/.config/gtk-3.0/settings.ini"; echo "file:///private" > "$HOME/.config/gtk-3.0/bookmarks"
echo "k=v" > "$HOME/.config/gtk-3.0/my-secret.conf"; echo "Host example" > "$HOME/.ssh/config"
printf 'token=%s\n' "$tok" > "$HOME/.config/odd/tok.conf"; echo fine > "$HOME/.config/odd/plain.txt"
ln -s /etc/hostname "$HOME/.outside"; printf 'machine x login y\n' > "$HOME/.netrc"; ln -s "$HOME/.netrc" "$HOME/.mylink"
unreadable=0; if [ "$(id -u)" != 0 ]; then chmod 000 "$HOME/.config/many/f3"; unreadable=1; fi
HESTIA_MAX_FILE_BYTES=1000 watch; [ "$unreadable" = 0 ] || chmod 600 "$HOME/.config/many/f3"
want 'ok:*' "setup for left-out"
lo="$("$ls_bin" left-out)" || fail "left-out failed"
has() { # why path: one line that says exactly this
  printf '%s\n' "$lo" | grep -qF "{\"path\":\"$2\",\"why\":\"$1\"," || fail "left-out does not list $2 as $1: $lo"
}
has too_large .config/big/huge.bin
[ "$unreadable" = 0 ] || has unreadable .config/many/f3
has private_by_rule .config/gtk-3.0/bookmarks
has private_by_rule .config/gtk-3.0/my-secret.conf
has private_by_rule .ssh/config
has withheld_secret_lines .bashrc
has withheld_secret_file .config/odd/tok.conf
has link_outside_home .outside
has link_to_private .mylink
printf '%s\n' "$lo" | grep -qF '{"path":".bashrc","why":"withheld_secret_lines","detail":"2 lines that looked like secrets were left out' || fail "the withheld lines are not counted in plain words: $lo"
printf '%s\n' "$lo" | grep '"why":"private_by_rule"' | grep -q '"can_include":true' && fail "a private-by-rule file must never be includable"
printf '%s\n' "$lo" | grep '"why":"too_large"' | grep -q '"can_include":true' || fail "a too-large file can be included after a fix"
printf '%s\n' "$lo" | tail -1 | grep -q '^{"counts":{.*"withheld_secret_file":1.*},"event":"summary"}$' || fail "no summary line last: $(printf '%s\n' "$lo" | tail -1)"
# the secret is in no list, no output and nothing captured (only in the person's own files)
state="$HOME/.local/share/hestia"
for f in "$state"/*; do grep -qF "$tok" "$f" && fail "the secret leaked into $f"; done
grep -rqF "$tok" "$r/$rel" && fail "the secret is in the captured copy"
grep -qF "$tok" <<<"$lo" && fail "left-out printed the secret"
bs="$("$ls_bin" backup-state)"; grep -qF "$tok" <<<"$bs" && fail "backup-state printed the secret"
grep -q '"left_out":{"by_why":{[^}]*"private_by_rule":3[^}]*"withheld_secret_lines":1[^}]*},"count":' <<<"$bs" || fail "backup-state does not count what was left out: $bs"
grep -qE 'huge|bookmarks|bashrc' <<<"$bs" && fail "backup-state names a path (counts only): $bs"
# since is when it was FIRST left out, carried over from run to run; a fixed problem leaves the list
sed -i 's/"path":".config\/big\/huge.bin","since":[0-9]*/"path":".config\/big\/huge.bin","since":1000000000/' "$state/skipped.jsonl"
HESTIA_MAX_FILE_BYTES=1000 watch
"$ls_bin" left-out | grep '"why":"too_large"' | grep -q '"since":"2001-09-09T01:46:40Z"' || fail "since was not carried over: $("$ls_bin" left-out)"
rm -f "$HOME/.config/big/huge.bin" "$HOME/.outside"; HESTIA_MAX_FILE_BYTES=1000 watch
"$ls_bin" left-out | grep -qE 'huge.bin|\.outside' && fail "a fixed problem is still listed"
# damaged lists are skipped, never fatal
printf 'garbage\n{"why":"nope"}\n' >> "$state/skipped.jsonl"; "$ls_bin" left-out >/dev/null || fail "a damaged list made left-out fail"

# ---- #229: GitHub refusing a push for a file's size is a FAILED result with one fixed phrase (no file name), and
# `lifestream backup-state` turns it into its fixed sentence; the commits stay local, nothing is deleted or rewritten
fresh; paths '~/.bashrc'; echo 'export A=1' > "$HOME/.bashrc"; watch; want 'ok:*pushed*' "the first push failed"
mkdir -p "$S/remote.git/hooks"
printf '#!/bin/sh\necho "remote: error: File secret-name.bin is 120.00 MB; this exceeds GitHub'"'"'s file size limit of 100.00 MB" >&2\necho "remote: error: GH001: Large files detected." >&2\nexit 1\n' > "$S/remote.git/hooks/pre-receive"
chmod +x "$S/remote.git/hooks/pre-receive"
echo 'export B=2' >> "$HOME/.bashrc"; watch
[ "$rc" = 1 ] || fail "a push refused for size must exit 1 (got $rc)"
want 'FAILED: push refused: a file is too big for GitHub*' "a size rejection was not reported with the fixed phrase"
case "$(result)" in *secret-name*) fail "the file name from GitHub's words was kept: $(result)" ;; esac
"$ls_bin" backup-state --share "$HOME/.local/share" | grep -q '"state":"failing"' || fail "a size rejection must be a failing backup: $("$ls_bin" backup-state --share "$HOME/.local/share")"
"$ls_bin" backup-state --share "$HOME/.local/share" | grep -q 'GitHub refused a file because it is too big' || fail "the fixed sentence is missing"
[ -n "$(git -C "$r" log origin/main..HEAD --oneline)" ] || fail "the refused commit must stay in the repository (nothing deleted or rewritten)"

[ "$bad" = 0 ] || exit 1
echo "watcher failures ok"
