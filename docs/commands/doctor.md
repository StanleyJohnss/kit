# kit doctor

The first line is kit itself: its version, the commit it was built from and the binary's path
(`kit` in `--json`: `version`, `commit`, `dirty`, `path`). `kit --version` prints the same
build: `kit 0.1.0 (commit SHA)`, `(commit SHA, dirty)` when the sources (`src`, `vendor`,
`build.rs`, `Cargo.toml`, `Cargo.lock`) differed from that commit, held untracked files that
git does not ignore other than editor and merge leftovers (vim's `.sw?`, Emacs' `#*#` and
`.#*`, `~`, `.orig`, `.rej`, `.bak`, `.tmp`, JetBrains' `___jb_tmp___` and `___jb_old___`,
`.DS_Store`), or could not be read, or `(commit unknown)` for a build outside a git checkout;
`version` in `--json` is the version alone (`0.1.0`), with the commit and `dirty` in their
own fields. `build.rs` reads it with `git`, `GIT_OPTIONAL_LOCKS=0` and without the variables a
git hook sets that point git at a repository (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`,
`GIT_OBJECT_DIRECTORY`…); `GIT_CONFIG_*` settings still apply. It reruns when the sources,
`.gitignore`, `info/exclude`, HEAD, its reflog, the branch's ref, `packed-refs` or `reftable/`
change, so a commit or an edit changes the version; a nested `.gitignore` or a global excludes
file is not watched. It does not watch the index, which `git status` refreshes and `git add`
rewrites, so a build with nothing changed compiles nothing.

Then one line per program (Chromium, WebKit, ffmpeg, ffprobe, tea, git, psql, docker): version,
path and, for Chromium and WebKit, where the path came from. The version is read from the
first line that is not blank of what the program prints for `--version` (`-version` for ffmpeg
and ffprobe): the word after a `version` token (`Version:` too) when there is one, else the
first word that starts with a digit, without trailing punctuation (`29.9.2` from `Docker
version 29.9.2, build ...`). It is the word `kit db` reads its psql version from and `kit
deploy` its git version.
WebKit's version is the build number from its directory's name, because running `pw_run.sh`
starts a browser. Then the
project (name, root, Gitea slug, `kit.toml`; `sub-project of TOPLEVEL` and `sub_project_of` in
`--json` for a sub-project), the machine settings' file (`machine`: its path, `no PATH:
defaults` when there is none, or `PATH is broken: ERROR`; `path`, `found` and `error` in
`--json`; [commands.md](../commands.md), "Common flags and files"), the output directory and
why it was chosen, the state directory and the proxy. A broken machine file, like a broken
`kit.toml`, makes the command exit 2 after the report. A missing program gets a line with what to install (`brew install NAME`
on macOS, `sudo apt install NAME` on Linux), and the command exits with 3. WebKit, psql and docker are optional: a missing one gets `missing (optional)` and
`"optional": true` in `--json` but no exit 3; a command that needs it exits 3 itself. A
`KIT_WEBKIT` that is set but names no executable file is missing WebKit, with exit 3.
