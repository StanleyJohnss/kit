# kit doctor

The first line is kit itself: its version, the commit it was built from and the binary's path
(`kit` in `--json`: `version`, `commit`, `dirty`, `path`). `kit --version` prints the same
build: `kit 0.1.0 (commit SHA)`, `(commit SHA, dirty)` when the sources (`src`, `vendor`,
`build.rs`, `Cargo.toml`, `Cargo.lock`) differed from that commit, untracked files left out, or
`(commit unknown)` for a build outside a git checkout. `build.rs` reads it with `git` and
`GIT_OPTIONAL_LOCKS=0`, and reruns when the sources, HEAD, its reflog, the branch's ref,
`packed-refs` or the index change, so a commit or an edit changes the version and a build with
nothing changed compiles nothing.

Then one line per program (Chromium, WebKit, ffmpeg, ffprobe, tea, git, psql, docker): version,
path and, for Chromium and WebKit, where the path came from. WebKit's version is the build
number from its directory's name, because running `pw_run.sh` starts a browser. Then the
project (name, root, Gitea slug, `kit.toml`; `sub-project of TOPLEVEL` and `sub_project_of` in
`--json` for a sub-project), the output directory and why it was chosen, the state directory
and the proxy. A missing program gets a line with what to install, and the command exits with
3. WebKit, psql and docker are optional: a missing one gets `missing (optional)` and
`"optional": true` in `--json` but no exit 3; a command that needs it exits 3 itself.
