#!/usr/bin/env bash
# One setup across computers (#332): the shared layer and the per-system layers under a computer's own capture, and Fedora
# (dnf). The package tools are stand-ins that only write down what they were asked: PATH holds nothing else that could
# install or remove anything. Temp HOME only, never the real one.
# shellcheck disable=SC2088 # a literal "~/" is what capture-paths.txt holds
set -euo pipefail
# shellcheck source=tests/no-sign-in.sh
. "$(dirname "${BASH_SOURCE[0]}")/no-sign-in.sh"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
lib="$here/packaging/libexec"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
export HOME="$T/home" XDG_RUNTIME_DIR="$T" HESTIA_NOW=1 GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_GLOBAL="$T/gitconfig"
unset XDG_DATA_HOME
case "$HOME" in "$T"/*) ;; *) echo "FAIL: HOME is not in the sandbox: $HOME" >&2; exit 1 ;; esac
mkdir -p "$HOME"
ls_bin="$here/target/release/lifestream"; [ -x "$ls_bin" ] || ls_bin="$here/target/debug/lifestream"
[ -x "$ls_bin" ] || { echo "build lifestream first (cargo build)" >&2; exit 2; }
export LIFESTREAM="$ls_bin"

# ---- the sandbox PATH: ordinary tools only, then the stand-ins
tools="$T/tools"; mkdir -p "$tools"
for t in awk basename bash cat chmod cmp cp cut date dirname env find flock git grep head ionice ln ls mkdir mktemp mv nice paste readlink realpath rm sed sleep sort stat tac tail tar timeout touch tr uname uniq wc xargs sha256sum; do
  p="$(type -P "$t")" || fail "the test needs $t"; ln -s "$p" "$tools/$t"
done
asked="$T/asked"; : > "$asked"
stand_in() { # dir name body
  mkdir -p "$1"; printf '#!/usr/bin/env bash\nprintf "%%s" "%s" >> %q; printf " [%%s]" "$@" >> %q; printf "\\n" >> %q\n%s\n' "$2" "$asked" "$asked" "$asked" "${3:-}" > "$1/$2"; chmod +x "$1/$2"
}
apt="$T/apt-computer"; dnf="$T/dnf-computer"
for d in "$apt" "$dnf"; do
  stand_in "$d" sudo
  stand_in "$d" flatpak '[ "$1" != list ] || printf "org.example.Draw\tflathub\n"'
  stand_in "$d" dconf
done
stand_in "$apt" snap
stand_in "$apt" apt-mark 'printf "zsh\ncurl\n"'
stand_in "$apt" dpkg-query 'printf "ii |curl|curl\n"'
stand_in "$dnf" rpm 'printf "bash\nbash.x86_64\n"'
# a Fedora without snap; what dnf says it was asked to install is in $T/userinstalled
stand_in "$dnf" dnf '[ -e '"$T"'/dnf-broken ] && exit 1; cat '"$T"'/userinstalled'
printf 'ID=ubuntu\nVERSION_ID="26.10"\nID_LIKE=debian\nPRETTY_NAME="Ubuntu 26.10"\n' > "$T/ubuntu"
printf 'ID=fedora\nVERSION_ID=44\nPRETTY_NAME="Fedora 44"\n' > "$T/fedora"
on_ubuntu() { PATH="$apt:$tools" HESTIA_OS_RELEASE="$T/ubuntu" "$@"; }
on_fedora() { PATH="$dnf:$tools" HESTIA_OS_RELEASE="$T/fedora" "$@"; }
boot() { bash "$lib/bootstrap.sh" "$@" 2>&1; }
has() { grep -qF -- "$1" <<<"$out" || fail "$2"$'\n'"$out"; }
hasnt() { if grep -qF -- "$1" <<<"$out"; then fail "$2"$'\n'"$out"; fi; }
installs() { grep -E '^sudo|^flatpak \[install\]' "$asked" || true; }
put() { mkdir -p "$(dirname "$1")"; printf '%s\n' "${@:2}" > "$1"; }

# ---- 1. a home repository as it is today: nothing new appears, the same things happen, nothing in it is moved or written
r="$T/old"; v="$r/applications/linux/ubuntu/26.10"; put "$r/tree.toml" ""
put "$v/config/htop/htoprc" mine; put "$v/apt-manual.txt" curl zsh; put "$v/snap.txt" "draw latest"; put "$v/flatpak.txt" $'org.example.Draw\tflathub'
before="$(cd "$r" && find . -printf '%p %s\n' | sort)"
out="$(on_ubuntu boot "$r")"
hasnt "layers (" "an existing repository was described as layered"
has "would install 1 of the 2 listed packages (1 already installed)" "the plan does not say what would be added"
has "    zsh" "the plan does not name the package"
has "[dry run] sudo snap install draw --channel=latest" "the snap plan is missing"
has "[dry run] flatpak install -y flathub org.example.Draw" "the flatpak plan is missing"
[ -z "$(installs)" ] || fail "a dry run asked to install: $(installs)"
[ ! -e "$HOME/.config" ] || fail "a dry run wrote files"
on_ubuntu boot "$r" --apply >/dev/null
[ "$(cat "$HOME/.config/htop/htoprc")" = mine ] || fail "the captured file was not restored"
grep -qxF 'sudo [apt-get] [install] [-y] [--no-install-recommends] [--] [curl] [zsh]' "$asked" || fail "apt was not asked as expected: $(installs)"
[ "$(cd "$r" && find . -printf '%p %s\n' | sort)" = "$before" ] || fail "restoring changed the repository"
# the folder of this system without any layer file is not a layer: an uncaptured version still says so
sed 's/26.10/27.04/' "$T/ubuntu" > "$T/next"
rc=0; out="$(PATH="$apt:$tools" HESTIA_OS_RELEASE="$T/next" boot "$r")" || rc=$?
[ "$rc" = 2 ] && grep -q "nothing captured" <<<"$out" || fail "an uncaptured version no longer says so: $out"

# ---- 2. three layers: the computer's own capture over the system's folder over the shared one
rm -rf "$HOME"; mkdir -p "$HOME"; : > "$asked"
r="$T/layers"; s="$r/applications/shared"; o="$r/applications/linux/ubuntu"; v="$o/26.10"; put "$r/tree.toml" ""
put "$s/config/htop/htoprc" shared; put "$o/config/htop/htoprc" ubuntu; put "$v/config/htop/htoprc" this-computer
put "$s/config/mpv/mpv.conf" shared; put "$o/config/mpv/mpv.conf" ubuntu
put "$s/config/gtk-3.0/settings.ini" shared
put "$s/config/gtk-4.0" a-file; put "$o/config/gtk-4.0/settings.ini" inside-a-folder
put "$s/dotfiles/.nvidia-settings-rc" shared
put "$s/config/autostart/x.desktop" "[Desktop Entry]"
put "$s/dconf.ini" "[org/a]" "k=1"; put "$v/dconf.ini" "[org/a]" "k=2"
put "$s/apt-manual.txt" "# for every computer" git curl; put "$v/apt-manual.txt" curl zsh
put "$s/snap.txt" "draw beta" "notes stable"; put "$v/snap.txt" "draw latest"
put "$s/flatpak.txt" $'org.example.Draw\tother'; put "$o/flatpak.txt" $'org.example.Draw\tflathub'
put "$s/dnf-user.txt" vim
out="$(on_ubuntu boot "$r")"
has "  - ubuntu 26.10" "the layers are not listed"
has "  - ubuntu, every version" "the system layer is not listed"
has "  - shared" "the shared layer is not listed"
has "not used here (package names differ): dnf-user.txt in shared" "another system's package list is not mentioned"
has "would install 2 of the 3 listed packages" "the lists were not combined"
hasnt "--channel=beta" "the general channel won over this computer's"
has "dconf load / from shared" "the shared settings are not in the plan"
grep -n "dconf load" <<<"$out" | head -1 | grep -q "from shared" || fail "the general settings must be loaded first: $out"
[ -z "$(installs)" ] || fail "a dry run asked to install"
on_ubuntu boot "$r" --apply --only packages,dotfiles,config > "$T/out"; out="$(cat "$T/out")"
[ "$(cat "$HOME/.config/htop/htoprc")" = this-computer ] || fail "the computer's own capture did not win"
[ "$(cat "$HOME/.config/mpv/mpv.conf")" = ubuntu ] || fail "the system layer did not win over the shared one"
[ "$(cat "$HOME/.config/gtk-3.0/settings.ini")" = shared ] || fail "the shared layer was not applied"
[ "$(cat "$HOME/.nvidia-settings-rc")" = shared ] || fail "a shared dotfile was not applied"
[ -d "$HOME/.config/gtk-4.0" ] && [ "$(cat "$HOME/.config/gtk-4.0/settings.ini")" = inside-a-folder ] || fail "a folder of a specific layer did not win over a general file"
[ ! -e "$HOME/.config/autostart" ] || fail "a shared autostart entry was restored without permission"
[ -z "$(find "$HOME" -name '*.bak.*')" ] || fail "layers wrote one destination twice"
has "A more specific layer was used" "nothing says a general copy was not used"
grep -qxF 'sudo [apt-get] [install] [-y] [--no-install-recommends] [--] [curl] [zsh] [git]' "$asked" || fail "apt got the wrong list: $(installs)"
grep -qxF 'sudo [snap] [install] [draw] [--channel=latest]' "$asked" && grep -qxF 'sudo [snap] [install] [notes] [--channel=stable]' "$asked" || fail "snap got the wrong list: $(installs)"
grep -qxF 'flatpak [install] [-y] [flathub] [org.example.Draw]' "$asked" || fail "flatpak got the wrong origin: $(installs)"
# the weekly rehearsal passes with layers: every file it restores is checked against the layer it came from. It reads this
# computer's real system version, so the layers are moved to where that looks.
g="$T/rehearsal"; cp -r "$r" "$g"
(
  . /etc/os-release
  cd "$g/applications/linux" && mv ubuntu _u && mkdir -p "$ID" && cp -r _u/. "$ID/" && rm -rf _u
  [ "$ID/26.10" = "$ID/$VERSION_ID" ] || mv "$ID/26.10" "$ID/$VERSION_ID"
  put "$ID/$VERSION_ID/capture-paths.txt" '~/.config/htop'
)
git config --global user.email t@t.t; git config --global user.name t
git init -q -b main "$g"; git -C "$g" add -A; git -C "$g" commit -qm c; : > "$asked"
out="$(PATH="$apt:$tools" bash "$lib/rehearse.sh" --repo "$g" --share "$T/share" 2>&1)" || fail "the rehearsal of a layered repository failed: $out"
grep -q passed <<<"$out" || fail "the rehearsal of a layered repository did not pass: $out"
[ -z "$(installs)" ] || fail "the rehearsal asked to install: $(installs)"

# ---- 3. a new computer with nothing captured yet gets the shared and system layers
rm -rf "$HOME"; mkdir -p "$HOME"; : > "$asked"; rm -rf "$v"
on_ubuntu boot "$r" --apply --only config >/dev/null
[ "$(cat "$HOME/.config/htop/htoprc")" = ubuntu ] || fail "a new computer did not get the system layer"
[ "$(cat "$HOME/.config/gtk-3.0/settings.ini")" = shared ] || fail "a new computer did not get the shared layer"

# ---- 4. Fedora: the plan, then dnf only with --apply; the apt list is not used
rm -rf "$HOME"; mkdir -p "$HOME"; : > "$asked"
r="$T/fed"; v="$r/applications/linux/fedora/44"; put "$r/tree.toml" ""
put "$v/dnf-user.txt" bash NetworkManager-tui gcc-c++; put "$r/applications/shared/apt-manual.txt" curl
put "$r/applications/shared/dnf-user.txt" vim-enhanced bash
put "$v/apt-sources/x.list" "deb https://example.invalid/ a b"
out="$(on_fedora boot "$r")"
has "packages: dnf (4)" "the dnf list was not read"
has "would install 3 of the 4 listed packages (1 already installed)" "the plan is wrong"
has "    NetworkManager-tui" "the plan does not name the packages"
has "not used here (package names differ): apt-manual.txt in shared" "the apt list is not mentioned"
[ -z "$(installs)" ] || fail "a Fedora dry run asked to install: $(installs)"
out="$(on_fedora boot "$r" --only sources --apply)"
has "not used on this computer" "apt sources were offered to a Fedora computer"
[ -z "$(installs)" ] || fail "apt sources reached a Fedora computer: $(installs)"
on_fedora boot "$r" --apply --only packages >/dev/null
grep -qxF 'sudo [dnf] [install] [-y] [--setopt=install_weak_deps=False] [--] [bash] [NetworkManager-tui] [gcc-c++] [vim-enhanced]' "$asked" || fail "dnf was not asked as expected: $(installs)"
grep -q 'apt-get' "$asked" && fail "apt-get was asked on Fedora"

# ---- 5. the repository is untrusted: nothing that could be an option, a file, a group or a removal reaches a package tool
: > "$asked"; : > "$T/payload"
bad_dnf=('-y' '--setopt=reposdir=/tmp/x' '@core' 'evil.rpm' '/usr/bin/x' './a' 'https://example.invalid/a.rpm' 'a b' '*' 'x;reboot' '$(reboot)')
bad_apt=('-oDPkg::Pre-Invoke::=reboot' '--reinstall' 'sudo-' 'sudo-:amd64' './a.deb' 'a.deb' 'a b' 'curl*' 'pkg=1' 'pkg/stable' '^a' $'\e]0;x\a')
r="$T/bad"; put "$r/tree.toml" ""; u="$r/applications/linux/ubuntu/26.10"; f="$r/applications/linux/fedora/44"
put "$u/apt-manual.txt" "${bad_apt[@]}" good-apt; put "$f/dnf-user.txt" "${bad_dnf[@]}" good-dnf
put "$u/snap.txt" "--dangerous latest" "a --dangerous" "b latest --devmode" "c latest --classic --dangerous" "./d.snap latest" "good-snap latest --classic"
put "$u/flatpak.txt" "--from flathub" "org.a.B.flatpakref flathub" "org.a.B --no-gpg-verify" "org.a.B /tmp/r" "org.a.B flathub extra" "plain flathub" "org.good.App flathub"
out="$(on_ubuntu boot "$r" --apply --only packages)"
[ "$(installs)" = 'sudo [apt-get] [install] [-y] [--no-install-recommends] [--] [good-apt]
sudo [snap] [install] [good-snap] [--channel=latest] [--classic]
flatpak [install] [-y] [flathub] [org.good.App]' ] || fail "something hostile reached a package tool: $(installs)"
[ "$(grep -c '^  - ' <<<"$out")" = $(( ${#bad_apt[@]} + 5 + 6 )) ] || fail "not every refused name is listed: $out"
if grep -q $'\e' <<<"$out"; then fail "a control character from the repository was printed"; fi
: > "$asked"; out="$(on_fedora boot "$r" --apply --only packages)"
[ "$(installs)" = 'sudo [dnf] [install] [-y] [--setopt=install_weak_deps=False] [--] [good-dnf]' ] || fail "something hostile reached dnf: $(installs)"
[ "$(grep -c '^  - ' <<<"$out")" = ${#bad_dnf[@]} ] || fail "not every refused dnf name is listed: $out"

# ---- 6. links that lead out of the repository are not followed, and what they point at is never printed
rm -rf "$HOME"; mkdir -p "$HOME"; : > "$asked"
r="$T/links"; put "$r/tree.toml" ""; v="$r/applications/linux/ubuntu/26.10"
put "$T/outside/config/htop/htoprc" outside; put "$T/outside/apt-manual.txt" from-outside
mkdir -p "$v"; ln -s "$T/outside" "$r/applications/shared"; ln -s "$T/outside/apt-manual.txt" "$v/apt-manual.txt"; ln -s "$T/outside/config" "$v/config"
out="$(on_ubuntu boot "$r" --apply --only packages,config)"
has "ignored (a link that leads out of the repository): shared" "a shared folder outside the repository was used"
has "ignored (not a plain file, or too large)" "a linked package list was read"
has "ignored (a link): config" "a linked config folder was used"
hasnt "from-outside" "what a link points at was printed"
[ ! -e "$HOME/.config/htop" ] && [ -z "$(installs)" ] || fail "something came through a link: $(installs)"

# ---- 7. capture on Fedora: the person's dnf packages, no apt, no snap
rm -rf "$HOME"; mkdir -p "$HOME"; : > "$asked"
printf 'vim-enhanced\n\nbash\nLast metadata expiration check: now\n-x\nbash\n' > "$T/userinstalled"
c="$T/cap"; mkdir -p "$c"; : > "$c/capture-paths.txt"
out="$(on_fedora bash "$lib/capture.sh" "$c" 2>&1)" || fail "capture failed on Fedora: $out"
[ "$(cat "$c/dnf-user.txt")" = $'bash\nvim-enhanced' ] || fail "the dnf list is wrong: $(cat "$c/dnf-user.txt")"
grep -qxF 'dnf [-C] [repoquery] [--userinstalled] [--queryformat] [%{name}\n]' "$asked" || fail "dnf was not asked as expected: $(cat "$asked")"
[ ! -e "$c/apt-manual.txt" ] && [ -e "$c/snap.txt" ] && [ ! -s "$c/snap.txt" ] || fail "a Fedora capture has apt or snap leftovers"
[ "$(cat "$c/flatpak.txt")" = $'org.example.Draw\tflathub' ] || fail "the flatpak list is missing"
has "2 dnf" "the capture does not say what it listed"
touch "$T/dnf-broken"
if on_fedora bash "$lib/capture.sh" "$c" >/dev/null 2>&1; then fail "a broken dnf did not fail the capture"; fi
[ "$(cat "$c/dnf-user.txt")" = $'bash\nvim-enhanced' ] || fail "a broken dnf emptied the list"
rm "$T/dnf-broken"

# ---- 8. the watcher on Fedora commits the dnf list on its own and never touches the shared layer
rm -rf "$HOME"; mkdir -p "$HOME"
r="$T/watched"; git init -q -b main "$r"; put "$r/tree.toml" ""; git -C "$r" add -A; git -C "$r" commit -qm init
put "$r/applications/shared/apt-manual.txt" curl
on_fedora bash "$lib/watch.sh" "$r" || fail "the watcher failed on Fedora: $(cat "$HOME/.local/share/hestia/watch.json" "$HOME/.local/share/hestia/watch.err")"
echo htop >> "$T/userinstalled"
on_fedora bash "$lib/watch.sh" "$r" || fail "the second run failed: $(cat "$HOME/.local/share/hestia/watch.json")"
git -C "$r" log -1 --format=%s | grep -qxF 'machine: dnf +1 (htop)' || fail "the dnf change has no plain commit: $(git -C "$r" log --format=%s)"
[ "$(git -C "$r" status --porcelain)" = '?? applications/shared/' ] || fail "the watcher touched the shared layer or left something behind: $(git -C "$r" status --porcelain)"
echo "layers ok"
