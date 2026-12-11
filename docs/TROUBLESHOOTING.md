# Troubleshooting

## "Your private backup is getting big" or "GitHub refused a file because it is too big"

Hestia never rewrites your history and never deletes anything for you. It tells you, and it leaves large files out (over 50 MB, see Left out and why).

- See what is taking space: `lifestream repo-size` (one line: size, budget, share used, the five largest files in the history). Change the space it measures against with `repo_budget_mb=2048` in `~/.config/hestia/settings` (default 1024, which is 1 GiB; GitHub advises keeping a repository well under that).
- A large file that is only in your folder: do nothing. It is left out and listed under Left out.
- A large file that is already in the history is the hard case: it stays in every copy, and GitHub refuses a push that carries a file over 100 MB. The repair is a deliberate, manual one.

### Recovering from a large file in history (by hand, on purpose)

1. Make a copy first: `cp -a ~/Home ~/Home-before-cleanup` (use your own folder from `home=` in the settings). The steps below rewrite history, which cannot be undone without that copy.
2. Find the file: `lifestream repo-size` lists the largest paths.
3. Stop Hestia's timer so nothing is committed meanwhile: `systemctl --user stop hestia-watch.timer`.
4. Remove the file from the history with a tool built for it, for example `git filter-repo --path THE/FILE --invert-paths` (or BFG). WARNING: this REWRITES every commit that touched the file and changes their ids, so the copy on GitHub no longer matches yours. Read that tool's own instructions first.
5. Only if you are sure, replace the private copy on GitHub: `git push --force origin main`. WARNING: this overwrites the remote history. Any other computer must start again from it (`git fetch`, then `git reset --hard origin/main`, which discards its unpushed work: copy that first).
6. Add the file's folder to the places Hestia leaves out, then start the timer again: `systemctl --user start hestia-watch.timer`.

If you would rather not touch history: create a new private repository, point Hestia at it (Settings), and keep the old one as an archive.
