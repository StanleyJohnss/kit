# kit doctor

- `kit doctor`: the programs kit finds, the project and the output directory.
- The first line is kit's build (version, commit, path); then one line per program (Chromium, WebKit, ffmpeg, ffprobe, tea, git, psql, docker) with its version and path, and `missing` for one it does not find; WebKit is optional. A `kit.toml` that does not parse is reported here, and so is the machine settings' `~/.config/kit/config.toml` (`machine`: its path, whether it was found, or why it could not be read).
- `kit doctor --json` prints the same as data; `--field 'tools[0].path'` picks a field as text.

Invocations:

- `kit doctor`: after an exit 3 from another command, to see which tool is missing; also to check which `kit` build runs on this machine.

Mistakes:

- Reinstalling kit or a browser on an exit 3 before reading this output; it names what is missing and where kit looked.
- Putting `kit.toml` keys it does not know: every other command exits 2 on them, and doctor says which key.
