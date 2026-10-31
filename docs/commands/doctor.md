# kit doctor

One line per program (Chromium, WebKit, ffmpeg, ffprobe, tea, git, psql, docker): version, path and, for
Chromium and WebKit, where the path came from. WebKit's version is the build number from its
directory's name, because running `pw_run.sh` starts a browser. Then the project (name, root,
Gitea slug, `kit.toml`; `sub-project of TOPLEVEL` and `sub_project_of` in `--json` for a
sub-project), the output directory and why it was chosen, the state directory and
the proxy. A missing program gets a line with what to install, and the command exits with 3.
WebKit, psql and docker are optional: a missing one gets `missing (optional)` and
`"optional": true` in `--json` but no exit 3; a command that needs it exits 3 itself.
