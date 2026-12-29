#!/usr/bin/env bash
# The install, end to end, on a clean operating system: a throwaway Ubuntu container with a real systemd, no compiler and
# no network, a new person with an empty home. It installs from the release tarball with install.sh, signs in to a
# pretend GitHub on the container's own loopback, creates the home repository, runs the overnight scan and lets the watcher
# commit and push to a bare repository in the container (tests/container/inside.sh). Nothing of this computer is mounted.
# Needs docker. Build first: cargo build --release --locked, on Ubuntu 24.04 or older (CI does): the programs must start
# on the container's C library.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"; name="hestia-e2e-$$"; image="hestia-e2e:$$"
cleanup() { docker rm -f "$name" >/dev/null 2>&1 || true; docker rmi "$image" >/dev/null 2>&1 || true; rm -rf "$T"; }
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
command -v docker >/dev/null || fail "docker is needed"

# the build context is only the release tarball and the test's own files
bash "$here/packaging/build-release.sh" 0.0.0-e2e "$T/out" >/dev/null || fail "the release script failed"
mkdir "$T/ctx"; cp "$T/out/hestia-linux-x86_64.tar.gz" "$here"/tests/container/* "$T/ctx/"
docker build -t "$image" "$T/ctx" >"$T/build.log" 2>&1 || { tail -30 "$T/build.log" >&2; fail "the clean image could not be built"; }

# systemd as the first process, with its own cgroup tree and no extra privileges; no network at all
docker run -d --name "$name" --network none --cgroupns private --security-opt writable-cgroups=true \
  --tmpfs /run --tmpfs /run/lock "$image" >/dev/null || fail "the container did not start"
in_box() { docker exec "$name" "$@"; }
for _ in $(seq 1 100); do
  state="$(in_box systemctl is-system-running 2>/dev/null || true)"
  case "$state" in running|degraded) break ;; esac
  sleep 0.2
done
uid="$(in_box id -u ada)"
# the person's own systemd manager, as after logging in
in_box systemctl start "user@$uid.service" || { in_box journalctl --no-pager -n 50 >&2; fail "no user systemd manager (state: $state)"; }

if ! docker exec -u ada -w /home/ada -e HOME=/home/ada -e USER=ada -e XDG_RUNTIME_DIR="/run/user/$uid" \
  -e DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" "$name" bash /opt/e2e/inside.sh; then
  echo "---- journal (last lines) ----" >&2; in_box journalctl --no-pager -n 150 >&2 || true
  fail "the end-to-end install failed"
fi
