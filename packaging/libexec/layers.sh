#!/usr/bin/env bash
# layers.sh — one setup across computers (#332): which folders of the home repository apply to this computer, which package
# manager it has, and which package names from those folders may be handed to it. Source this; it only defines functions.
# capture.sh and watch.sh use the first two, bootstrap.sh all of them. The layout is documented in lifestream/README.md.

# os-release of this computer. HESTIA_OS_RELEASE is for tests (a stand-in Fedora).
hestia_os_release() { printf '%s' "${HESTIA_OS_RELEASE:-/etc/os-release}"; }

# apt or dnf, from ID and ID_LIKE (source os-release first). A system that says neither keeps today's behaviour (apt)
# unless it only has dnf.
hestia_pm() {
  case " ${ID:-} ${ID_LIKE:-} " in
    *" debian "*|*" ubuntu "*) echo apt ;;
    *" fedora "*|*" rhel "*) echo dnf ;;
    *) if ! command -v apt-mark >/dev/null 2>&1 && command -v dnf >/dev/null 2>&1; then echo dnf; else echo apt; fi ;;
  esac
}

# May this word from a repository file be given to a package tool? The repository is untrusted: a word must never be read as
# an option (-o...), a file or address (./x.rpm, x.deb, a .flatpakref), a group (@x), a pattern, or "remove this" (apt's
# trailing -). KIND: apt dnf snap channel flatpak remote.
hestia_name_ok() { # kind name
  local LC_ALL=C n="$2"
  [ "${#n}" -ge 1 ] && [ "${#n}" -le 128 ] || return 1
  case "$1" in
    apt) [[ $n =~ ^[A-Za-z0-9][A-Za-z0-9+.-]*(:[a-z0-9-]+)?$ ]] && [[ $n != *- && ${n%%:*} != *- && ${n%%:*} != *.deb && $n != *.deb ]] ;;
    dnf) [[ $n =~ ^[A-Za-z0-9][A-Za-z0-9+._-]*$ && $n != *.rpm ]] ;;
    snap) [[ $n =~ ^[a-z0-9][a-z0-9-]*(_[a-z0-9]+)?$ ]] ;;
    channel) [[ $n =~ ^[A-Za-z0-9][A-Za-z0-9._/-]*$ && $n != *..* ]] ;;
    flatpak) [[ $n =~ ^[A-Za-z_][A-Za-z0-9_-]*(\.[A-Za-z0-9_-]+)+$ && $n != *.flatpak && $n != *.flatpakref && $n != *.flatpakrepo ]] ;;
    remote) [[ $n =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]*$ && $n != *.flatpakref && $n != *.flatpakrepo ]] ;;
    *) return 1 ;;
  esac
}

# Is DIR (a layer folder) really inside the repository's applications/ folder? A link that leads elsewhere is not followed.
hestia_inside_repo() { # repo dir
  local top real
  top="$(realpath -e -- "$1" 2>/dev/null)" && real="$(realpath -e -- "$2" 2>/dev/null)" || return 1
  case "$real" in "$top"/applications/*) return 0 ;; esac
  return 1
}

# Does DIR hold anything a layer is made of? (applications/linux/<id> always exists: it holds the version folders.)
hestia_is_layer() {
  local p
  for p in dotfiles config dconf.ini apt-manual.txt dnf-user.txt snap.txt flatpak.txt; do [ -e "$1/$p" ] && return 0; done
  return 1
}
