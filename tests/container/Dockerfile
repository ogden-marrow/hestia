# A clean Ubuntu with only what a person's computer has at run time: no compiler, no Rust, no Hestia.
FROM ubuntu:24.04@sha256:b70dd3c4c01054b2d52f59986b17a9b070612a0a8eee1bc8a8dde885bd120e18
RUN o='-o Acquire::Retries=5 -o Acquire::http::Timeout=15'; apt-get $o update \
 && DEBIAN_FRONTEND=noninteractive apt-get $o install -y --no-install-recommends \
    systemd dbus dbus-user-session gnome-keyring git ca-certificates python3 libglib2.0-bin \
    libdbus-1-3 libfontconfig1 libxkbcommon0 libwayland-client0 libvulkan1 \
 && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash ada && mkdir -p /srv/github && chown ada:ada /srv/github
COPY hestia-linux-x86_64.tar.gz fake-github.py inside.sh /opt/e2e/
# what stands in for GitHub's side of git: see the file
COPY git-to-github.sh /usr/local/bin/git
RUN chmod 755 /usr/local/bin/git
CMD ["/lib/systemd/systemd"]
