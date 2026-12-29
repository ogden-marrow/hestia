#!/usr/bin/env bash
# bootstrap.sh [home-repo] [--apply] [--only steps] [--allow-executable]
# Rebuild this computer from the home repository: what watch.sh captured for this system version, on top of the folders
# you keep for every version of this system (applications/linux/<id>/) and for every computer (applications/shared/).
# Per file and per package the most specific of the three wins.
#
#   (default)   DRY RUN: prints every step and changes nothing.
#   --apply     do it.
#   --only a,b  run only these steps. Steps: packages dotfiles config settings sources
#   --record FILE
#               also write each file placed as SOURCE NUL DEST NUL to FILE (rehearse.sh reads it to check the restore)
#   --allow-executable
#               also restore things that run by themselves or change what runs (shell startup files, .gitconfig,
#               environment.d, autostart entries, systemd user units, custom keyboard-shortcut
#               commands). Without it they are listed for you to read first and left alone.
#
# Safe by design:
#  * It never deletes. A file that is already there and different is moved aside to NAME.bak.<time>, never overwritten.
#  * Restore is file by file from a fixed list of names, with the file modes. ~/.ssh, ~/.gnupg and the keyring are never touched.
#  * Dotfiles and config are COPIED, never linked, so a live file never points into the repository.
#  * Anything that can run code or change what runs (shell startup files, .gitconfig, environment.d, autostart,
#    systemd user units, fish/zsh/bash config) is not restored unless you say so with --allow-executable.
#  * Package names from the repository are checked one by one; anything that could be read as an option, a file or a
#    removal is refused and listed. Nothing is installed without --apply.
#  * Third-party apt sources (they add software you did not review) only run when named with --only sources.
set -uo pipefail
umask 022   # folders it creates are never group-writable, whatever the person's umask (files get their captured mode explicitly)
repo=""; APPLY=0; ONLY=""; EXEC=0; RECORD=""
while [ $# -gt 0 ]; do
  case "$1" in
    --apply) APPLY=1 ;;
    --only) ONLY="${2:-}"; shift ;;
    --allow-executable) EXEC=1 ;;
    --record) RECORD="${2:-}"; shift ;;
    -h|--help) sed -n '2,25p' "$0"; exit 0 ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) repo="$1" ;;
  esac; shift
done
libexec="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
. "$libexec/home-repo.sh"
. "$libexec/restore-rules.sh"
. "$libexec/layers.sh"
repo="${repo:-$(hestia_home_repo)}"
[ -f "$repo/tree.toml" ] || { echo "not a Hestia home repository: $repo" >&2; exit 2; }
osrel="$(hestia_os_release)"
unset ID ID_LIKE VERSION_ID PRETTY_NAME
# shellcheck source=/dev/null
. "$osrel"
pm="$(hestia_pm)"
here="$repo/applications/linux/${ID:-linux}/${VERSION_ID:-unknown}"

# The layers that apply here, most specific first. A layer folder that is a link leading out of the repository is ignored.
layers=(); layer_names=()
add_layer() { # dir name
  [ -d "$1" ] || return 0
  if ! hestia_inside_repo "$repo" "$1"; then echo "ignored (a link that leads out of the repository): $2"; return 0; fi
  layers+=("$1"); layer_names+=("$2")
}
add_layer "$here" "${ID:-linux} ${VERSION_ID:-unknown}"
hestia_is_layer "$repo/applications/linux/${ID:-linux}" && add_layer "$repo/applications/linux/${ID:-linux}" "${ID:-linux}, every version"
hestia_is_layer "$repo/applications/shared" && add_layer "$repo/applications/shared" "shared"
[ ${#layers[@]} -gt 0 ] || { echo "nothing captured for ${PRETTY_NAME:-this system} in $repo yet (looked for $here)" >&2; exit 2; }
layered=0; { [ ${#layers[@]} -gt 1 ] || [ "${layers[0]}" != "$here" ]; } && layered=1

say()  { printf '\n== %s\n' "$*"; }
run()  { if [ "$APPLY" = 1 ]; then echo "+ $*"; "$@"; else echo "[dry run] $*"; fi; }
want() { if [ -n "$ONLY" ]; then [[ ",$ONLY," == *",$1,"* ]]; else [ "$1" != sources ]; fi; }
fail=(); review=()
stamp="$(date +%Y%m%d%H%M%S)"

n_new=0; n_same=0; n_bak=0; n_skip=0
mode_of() { printf '%o' $(( 8#$(stat -c %a -- "$1") & 8#755 )); } # keeps owner bits and private modes, drops setuid/setgid and group/other write

# make DEST (a directory) exist, giving each directory it creates the mode of its source twin
ensure_dir() { # srcdir destdir srcroot
  [ -d "$2" ] && return
  if [ "$1" = "$3" ]; then run mkdir -p -- "$2"; return; fi
  ensure_dir "$(dirname "$1")" "$(dirname "$2")" "$3"
  run mkdir -- "$2"; run chmod "$(mode_of "$1")" -- "$2"
}

# restore one captured file at DEST: copy with its mode; if a different file is there, keep it as NAME.bak.<time> first
place_file() { # src dest srcroot
  local src="$1" dest="$2"
  case "$(realpath -m -- "$dest")" in "$HOME"/*) ;; *) echo "refused (outside your home folder): $dest"; n_skip=$((n_skip+1)); return ;; esac
  if [ -L "$src" ] || [ ! -f "$src" ]; then echo "skipped (not a plain file): $src"; n_skip=$((n_skip+1)); return; fi
  if [ -f "$dest" ] && [ ! -L "$dest" ] && cmp -s "$src" "$dest" 2>/dev/null; then n_same=$((n_same+1)); return; fi
  if [ -e "$dest" ] || [ -L "$dest" ]; then run mv -- "$dest" "$dest.bak.$stamp"; n_bak=$((n_bak+1)); fi
  ensure_dir "$(dirname "$src")" "$(dirname "$dest")" "$3"
  run cp -- "$src" "$dest"; run chmod "$(mode_of "$src")" -- "$dest"
  n_new=$((n_new+1))
  [ -z "$RECORD" ] || printf '%s\0%s\0' "$src" "$dest" >> "$RECORD"
}

# Precedence: the first (most specific) layer to name a destination owns it, also when its file is held back or refused.
# A file and a folder of the same name count as the same destination. Layers are walked most specific first.
declare -A owner=() owner_src=() owned_dir=()
overrides=()
claim() { # src dest destroot: 0 if this layer owns DEST
  local d="$2" p
  if [ -n "${owner[$d]:-}" ]; then
    # links are never opened (a link to an endless device would hang the restore)
    { [ ! -L "$1" ] && [ ! -L "${owner_src[$d]}" ] && cmp -s -- "${owner_src[$d]}" "$1"; } || overrides+=("$d: ${owner[$d]} over $layer")
    return 1
  fi
  [ -z "${owned_dir[$d]:-}" ] || { overrides+=("$d: a folder in a more specific layer over $layer"); return 1; }
  p="$(dirname "$d")"
  while [ "$p" != "$3" ] && [ "$p" != / ] && [ "$p" != . ]; do
    [ -z "${owner[$p]:-}" ] || { overrides+=("$d: a file in ${owner[$p]} over $layer"); return 1; }
    p="$(dirname "$p")"
  done
  owner[$d]="$layer"; owner_src[$d]="$1"
  p="$(dirname "$d")"
  while [ "$p" != "$3" ] && [ "$p" != / ] && [ "$p" != . ]; do owned_dir[$p]=1; p="$(dirname "$p")"; done
  return 0
}

# restore everything captured under SRC-ROOT/NAME into DEST-ROOT/NAME, file by file
restore_top() { # kind srcroot destroot name
  local kind="$1" root="$2" droot="$3" name="$4" f rel
  if is_denied "$name"; then echo "refused (never restored): $name"; n_skip=$((n_skip+1)); return; fi
  if ! is_allowed "$name"; then echo "skipped (not on the restore list): $name"; n_skip=$((n_skip+1)); return; fi
  while IFS= read -r -d '' f; do
    rel="${f#"$root"/}"
    if is_denied "$rel"; then echo "refused (never restored): $rel"; n_skip=$((n_skip+1)); continue; fi
    claim "$f" "$droot/$rel" "$droot" || continue
    if is_executable_config "$rel" && [ "$EXEC" != 1 ]; then review+=("$kind/$rel"); continue; fi
    place_file "$f" "$droot/$rel" "$root"
  done < <(find "$root/$name" \( -type f -o -type l \) -print0 2>/dev/null)
}

if [ "$layered" = 1 ]; then
  say "layers (per file and package, the one listed first wins)"
  printf '  - %s\n' "${layer_names[@]}"
fi

# ---- packages: the union of the layers' lists, every name checked (hestia_name_ok); for snap and flatpak the most specific
# layer's channel or origin wins. Lists are read only from plain files.
refused=()
refuse_name() { refused+=("$1 in ${layer_names[$2]}: $(LC_ALL=C; printf '%q' "${3:0:60}")"); }
list_lines() { # file: its lines without blank lines and comments, trimmed
  [ -e "$1" ] || [ -L "$1" ] || return 0
  if [ -L "$1" ] || [ ! -f "$1" ] || [ "$(stat -c %s -- "$1")" -gt 524288 ]; then echo "ignored (not a plain file, or too large): ${1#"$repo"/}" >&2; return 0; fi
  LC_ALL=C tr -d '\000\r' < "$1" | LC_ALL=C sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//; /^(#|$)/d'
}
pkgs=(); snaps=(); flats=()
read_packages() {
  local i line name a b extra list
  local -A seen=()
  list=apt-manual.txt; [ "$pm" != dnf ] || list=dnf-user.txt
  for i in "${!layers[@]}"; do
    while IFS= read -r line <&3; do
      if ! hestia_name_ok "$pm" "$line"; then refuse_name "$list" "$i" "$line"; continue; fi
      [ -n "${seen[p $line]:-}" ] || { seen[p $line]=1; pkgs+=("$line"); }
    done 3< <(list_lines "${layers[$i]}/$list")
    while read -r name a b extra <&3; do
      if ! { hestia_name_ok snap "$name" && hestia_name_ok channel "${a:-stable}" && [ -z "$extra" ] && { [ -z "$b" ] || [ "$b" = --classic ]; }; }; then
        refuse_name snap.txt "$i" "$name $a $b${extra:+ $extra}"; continue
      fi
      [ -n "${seen[s $name]:-}" ] || { seen[s $name]=1; snaps+=("$name ${a:-stable} $b"); }
    done 3< <(list_lines "${layers[$i]}/snap.txt")
    while read -r name a extra <&3; do
      if ! { hestia_name_ok flatpak "$name" && hestia_name_ok remote "${a:-flathub}" && [ -z "$extra" ]; }; then
        refuse_name flatpak.txt "$i" "$name $a${extra:+ $extra}"; continue
      fi
      [ -n "${seen[f $name]:-}" ] || { seen[f $name]=1; flats+=("$name ${a:-flathub}"); }
    done 3< <(list_lines "${layers[$i]}/flatpak.txt")
  done
}

# what is installed now (read-only), so that the preview can say what would be added. Unknown: everything listed.
preview_packages() { # the command that would run
  local n p have="" missing=()
  if [ "$pm" = dnf ]; then have="$(rpm -qa --queryformat '%{NAME}\n%{NAME}.%{ARCH}\n' 2>/dev/null)" || have=""
  else have="$(dpkg-query -W -f='${db:Status-Abbrev}|${Package}|${binary:Package}\n' 2>/dev/null | awk -F'|' '$1 ~ /^ii/ { print $2; print $3 }')" || have=""; fi
  local -A here_now=()
  while IFS= read -r n; do [ -z "$n" ] || here_now[$n]=1; done <<< "$have"
  for p in "${pkgs[@]}"; do [ -n "${here_now[$p]:-}" ] || missing+=("$p"); done
  echo "[dry run] $1 would install ${#missing[@]} of the ${#pkgs[@]} listed packages ($(( ${#pkgs[@]} - ${#missing[@]} )) already installed)"
  [ ${#missing[@]} -eq 0 ] || printf '    %s\n' "${missing[@]}"
}

if want packages; then
  read_packages
  say "packages: $pm (${#pkgs[@]}), snap, flatpak"
  other=dnf-user.txt; [ "$pm" != dnf ] || other=apt-manual.txt
  for i in "${!layers[@]}"; do
    [ ! -s "${layers[$i]}/$other" ] || echo "not used here (package names differ): $other in ${layer_names[$i]}"
  done
  if [ ${#pkgs[@]} -gt 0 ]; then
    if [ "$pm" = dnf ]; then
      if [ "$APPLY" = 1 ]; then
        run sudo dnf install -y --setopt=install_weak_deps=False -- "${pkgs[@]}" \
          || for p in "${pkgs[@]}"; do sudo dnf install -y -- "$p" || fail+=("dnf:$p"); done
      else preview_packages "dnf install"; fi
    else
      if [ "$APPLY" = 1 ]; then
        run sudo apt-get install -y --no-install-recommends -- "${pkgs[@]}" \
          || for p in "${pkgs[@]}"; do sudo apt-get install -y -- "$p" || fail+=("apt:$p"); done
      else preview_packages "apt-get install"; fi
    fi
  fi
  for line in "${snaps[@]}"; do
    read -r name chan flag <<< "$line"
    # shellcheck disable=SC2086 # ${flag:-} is "" or "--classic" (checked above): it must vanish when empty
    run sudo snap install "$name" --channel="$chan" ${flag:-} || fail+=("snap:$name")
  done
  for line in "${flats[@]}"; do
    read -r app origin <<< "$line"
    run flatpak install -y "$origin" "$app" || fail+=("flatpak:$app")
  done
  if [ ${#refused[@]} -gt 0 ]; then
    echo "Refused (not a plain package name; nothing was done with these):"
    printf '  - %s\n' "${refused[@]}"
  fi
fi

if want dotfiles; then
  say "dotfiles (copied into your home folder with their modes; a different existing file is kept as NAME.bak.<time>)"
  for i in "${!layers[@]}"; do
    root="${layers[$i]}/dotfiles"; layer="${layer_names[$i]}"
    [ ! -L "$root" ] || { echo "ignored (a link): dotfiles in $layer"; continue; }
    for f in "$root"/.[!.]*; do
      [ -e "$f" ] || [ -L "$f" ] || continue
      restore_top dotfiles "$root" "$HOME" "$(basename "$f")"
    done
  done
fi

if want config; then
  say "config (~/.config)"
  for i in "${!layers[@]}"; do
    root="${layers[$i]}/config"; layer="${layer_names[$i]}"
    [ ! -L "$root" ] || { echo "ignored (a link): config in $layer"; continue; }
    for d in "$root"/*; do
      [ -e "$d" ] || [ -L "$d" ] || continue
      restore_top config "$root" "$HOME/.config" "$(basename "$d")"
    done
  done
fi

if want settings; then
  say "desktop settings (dconf)"
  safe="$(mktemp)"; trap 'rm -f "$safe" "$safe.review"' EXIT
  # most general first: dconf load merges, so what a more specific layer says is loaded last and wins
  for (( i=${#layers[@]}-1; i>=0; i-- )); do
    ini="${layers[$i]}/dconf.ini"
    [ -s "$ini" ] && [ -f "$ini" ] && [ ! -L "$ini" ] || continue
    from=""; [ "$layered" = 0 ] || from=" from ${layer_names[$i]}"
    # A custom keyboard shortcut runs a command. Those sections are held back unless --allow-executable.
    : > "$safe"; rm -f "$safe.review"
    awk -v allow="$EXEC" -v out="$safe" -v rev="$safe.review" '
      function flush() { if (n > 0) { if (bad && allow != 1) print sect >> rev; else printf "%s", buf >> out } buf=""; n=0; bad=0 }
      /^\[/ { flush(); sect=$0; buf=$0 "\n"; n=1; next }
      { buf = buf $0 "\n"; n++; if ($0 ~ /^(command|binding-command|exec)[[:space:]]*=/) bad=1 }
      END { flush() }' "$ini"
    [ -s "$safe.review" ] && while IFS= read -r s; do review+=("settings $s (runs a command)$from"); done < "$safe.review"
    if [ "$APPLY" = 1 ]; then dconf load / < "$safe" && echo "settings restored$from"; else echo "[dry run] dconf load /$from (with command-running sections removed)"; fi
    rm -f "$safe.review"
  done
fi

if want sources; then
  say "third-party apt sources (adds software you did not review here)"
  if [ "$pm" != apt ]; then echo "not used on this computer"
  else
    # only from this version's own capture: a third-party source belongs to one release
    for l in "$here"/apt-sources/*.list "$here"/apt-sources/*.sources; do
      [ -f "$l" ] && [ ! -L "$l" ] && hestia_inside_repo "$repo" "$l" && run sudo install -m 0644 "$l" "/etc/apt/sources.list.d/$(basename "$l")"
    done
    run sudo apt-get update
  fi
fi

say "summary"
echo "files: $n_new restored, $n_same already identical, $n_bak replaced (old copy kept as .bak), $n_skip skipped"
if [ ${#overrides[@]} -gt 0 ]; then
  echo "A more specific layer was used instead of a different, more general copy:"
  printf '  - %s\n' "${overrides[@]}"
fi
if [ ${#review[@]} -gt 0 ]; then
  echo "Held back because they run by themselves. Read them, then re-run with --allow-executable:"
  printf '  - %s\n' "${review[@]}" | sort -u
fi
if [ ${#fail[@]} -gt 0 ]; then printf 'failed: %s\n' "${fail[@]}"; else echo "no failures"; fi
[ "$APPLY" = 1 ] || echo "(dry run: nothing was changed. Re-run with --apply to do it.)"
