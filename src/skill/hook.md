# kit hook

- `kit hook`: Claude Code's PreToolUse hook on Bash; it reads the hook's JSON on stdin and prints a denial with the kit form, a one-line hint, or nothing. It never allows a call, and any error lets the call run. The owner registers it in settings.json.
- `kit hook --check COMMAND`: the classes, modes and kit forms for a shell command line, under the project's `[hook]`; exits 1 when the hook would deny it. It keeps no state.
- A denied command runs when you repeat it unchanged in the same session: do that when kit has no form for what you need (a computed edit, a wrong class), and file what was missing with `kit issue file --repo toolkit`.
- Denied: `sleep` over 2 s and sleeps in polling loops (`until`, `while`, a `for` that breaks; `kit wait`, and for a loop that waits for a background run, `kit run --detach` or `kit test --detach` with `kit wait --run`), `tea api` and `tea pulls|issues|comment` operations kit has on origin's repository (`kit pr`, `kit issue`; labels, assignees, reopening, another repo and `--login` pass), `pkill -f` (`kit dev stop`), builds and tests piped to `tail` or `head` (`kit run --`), exit-coded kit commands piped to `tail`, `head` or `grep`, inline scripts that rewrite a file (`kit replace`).
- Hinted once per session: `sed -n A,Bp FILE.md`, `sed -i`, `perl -i`, `git worktree add|remove`, `git -C worktrees/… status`, `convert`, `magick`, `sips`, `ffmpeg`, `ffprobe`, `ssh`, transcript reads, read-only kit commands piped to `head`.
- `kit sessions gaps` shows each class's mode and, once the hook has run, its denials, the kit forms and the repeats right after them, and its hints.
- `[hook]` in kit.toml sets a class to `deny`, `hint` or `off`: `sleep = "hint"`; `kit hook --check` names the classes.
