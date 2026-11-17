# kit deploy

- `kit deploy`: publishes HEAD's commit to `[deploy]` as a release, kept only when kit's health check passes, else switched back, even when kit dies; only the owner runs it.
- `kit deploy rollback [RELEASE]`: the same switch back to an older release; only the owner runs it.
- `kit deploy unlock`: removes the lock of a deploy stopped before its switch or of a switch that ended without a result; refuses while a switch runs.
- `kit deploy list`: the releases on the host and the live one.
- Agents do not run `deploy`, `rollback` or `unlock`, and a merge that starts a deploy waits for the owner. `kit deploy list` is a read: releases oldest first, ` live` after the live one and ` rollback` after the one a bare rollback goes to.
- A release is `releases/YYYYMMDDTHHMMSSZ-SHA` on the host, SHA the short form of the commit HEAD named when the deploy started. Without `publish` it is `git archive` of that commit's `paths`, so uncommitted and untracked files are not in it; kit says so. With `publish` it holds that directory's files as they are on disk at the upload, so a checkout or write in another shell during the deploy changes them; `publish` needs no `build`. With `build` set, uncommitted changes stop the deploy before the lock; a build that commits, or a commit elsewhere during it, stops a `publish` deploy before the upload and only gets a warning without `publish`: commit before `kit deploy`.
- Order: lock the host, run `build` locally, upload, unpack, link `shared`, switch `current`, run `after`, check `health`; a failed `after` or health check switches back. `--timeout S` (60) bounds the host steps and `after`, not `build`.
- In a sub-project (a folder with its own `kit.toml`) the deploy covers that folder alone, and `paths`, `build` and `publish` are relative to it.

kit.toml:

- `[deploy]` keys: `host` (an alias or USER@HOST) and `path` (holds `releases/`, `shared/`, `current`), `paths` (what of the commit to publish; all by default), `build` (local command, `sh -c` in the project root), `publish` (a directory instead of `paths`), `shared` (links to `shared/` in each release), `keep` (releases kept, 5), `after` (run on the host in `current` after the switch), `health` (a URL, or a list of URLs, each of which must answer 2xx), `health_resolve` (an IP to pin each health host to), `health_cacert` (a CA file).

For the owner's go-ahead sessions:

- `kit deploy list` first to see the live release; then `kit deploy`; after a bad result `kit deploy rollback`.
- `kit ssh diff HOST PATH/current SHA:` (`SHA:FOLDER` in a sub-project), SHA from the live release's name, compares what runs with its commit; without `publish` only.

Mistakes:

- Starting a deploy, a rollback or an unlock yourself, or merging a PR that deploys on merge, without the owner's go-ahead.
- Starting a server with `&` in `after`: it runs with signals ignored; use `systemctl restart NAME`.
- A `shared` path that does not exist on the host stops the deploy; create it there first.
- A `publish` that is missing, holds anything but files, folders and links to files (a link to a directory, a broken link, a FIFO, a socket, a device), or holds no file, or only empty folders, exits 2 before the host without a `build`, and after a build stops the deploy before the upload with exit 1, as a failed build does: point `publish` at what the build writes.
- Deleting `deploy.lock` by hand; `kit deploy unlock` refuses while a switch still runs, and that is the answer.
