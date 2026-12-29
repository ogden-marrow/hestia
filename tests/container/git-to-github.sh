#!/bin/sh
# Installed as /usr/local/bin/git in the test container only. The container has no network; GitHub's repositories are bare
# repositories under /srv/github. Only the commands that talk to a server are sent there, so `git remote get-url` still
# says github.com and the watcher's "only a private GitHub repository" check runs on the real address.
for a in "$@"; do
  case "$a" in
    push|fetch|clone) exec /usr/bin/git -c url.file:///srv/github/.insteadOf=https://github.com/ "$@" ;;
  esac
done
exec /usr/bin/git "$@"
