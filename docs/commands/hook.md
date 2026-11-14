# kit hook — the PreToolUse hook on Bash

`kit hook` is a Claude Code PreToolUse hook for the Bash tool. It reads the hook's JSON on
stdin, finds manual work with the classifier of `kit sessions gaps` (src/sessions/gaps.rs,
shell.rs for the parsing) and answers with the exact kit form, so the agent spends one turn
where a `sleep`, a `tea api` call or a `| tail` would cost several or hide a failure. The owner
registers it; kit changes no settings file.

- **`kit hook`** reads one PreToolUse input (`session_id`, `agent_id` in a subagent, `cwd`,
  `tool_name`, `tool_input.command`). Any other event or tool, a command in no class, input it
  cannot read, any error and a panic print nothing and exit 0, so the call runs. A bad
  argument exits 1, not 2: exit 2 from a PreToolUse hook blocks the call. It reads no
  transcript and uses no network; the classifier compiles in a few milliseconds, and a call
  that falls in a class reads `kit.toml` from `cwd` (Project::find, two git calls).
- It prints at most one JSON object and never `"allow"`, so the decisions of other hooks on
  the same event, such as `bash-guard.py` on the Mac, stand:
  - a denial: `{"hookSpecificOutput": {"hookEventName": "PreToolUse",
    "permissionDecision": "deny", "permissionDecisionReason": "kit hook: … Repeat the command
    unchanged to run it anyway."}}`; the agent reads the reason as the tool's error;
  - a hint: `{"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext":
    "kit hook: …"}}`, with no decision: the call goes through the normal permission flow and
    runs, and the agent reads the line next to the tool's result.
- **Repeats.** The same command (its text, trimmed) repeated after a denial runs, so a
  computed edit or a wrong class costs one turn and no magic word. A hint comes once per class.
  Both are kept per agent: a file in `hook/` of kit's state directory named by `session_id`,
  and `-agent_id` in a subagent (a subagent's input carries the session's `session_id` and its
  own `agent_id`), with a line per denied command's hash and per hinted class. Files untouched
  for three days go when a new one is made.
- **`kit hook --check COMMAND`** prints a line per class the command line falls in,
  `CLASS MODE: kit form`, or `no class: the command runs`, under the project's `[hook]`; it
  exits 1 when the hook would deny the command, and keeps no state. `--json` prints `classes`
  (`class`, `mode`, `kit`) and `decision` (`deny`, `hint` or `none`). A `[hook]` key that names
  no class gets a warning.
- **`[hook]`** in kit.toml sets a class's mode: `deny`, `hint` or `off`, as in
  `sleep = "hint"`. A broken kit.toml leaves the defaults.

## Classes

Denied by default, where the kit form saves turns or prevents a wrong result:

- `sleep`: `sleep` over 2 seconds (any unreadable duration counts as long), and any
  `until`, `while` or `for` loop with a `sleep`. The reason names the `kit wait` mode for the
  check: `--url URL` for `curl` or `wget`, `--file F --contains TEXT` for `grep TEXT F`,
  `--file F` (`--nonempty` for `-s`) for `test -f F` or `[ ! -f F ]` in `while`, `--gone RE`
  for `while pgrep -f RE`, `--pid N` for `while kill -0 N`, else `--until -- sh -c 'CHECK'` with
  the loop's condition and its pipe; a sleep with no check lists the modes.
- `tea`: `tea api` on the pulls and issues endpoints kit covers (list, show, open, comment,
  edit, close, merge; the method from `-X` or a body flag) and `tea pulls|pr|issues|issue`
  `ls`, `N`, `create`, `edit`, `close`, `merge`, `tea comment`. Releases, reviews, checkout
  and the rest pass.
- `pkill`: `pkill -f` and `--full`, which match the agent's own shell: `kit dev stop [NAME]` or
  `kit dev stop --port N`. A plain `pkill NAME` passes.
- `piped-build`: `cargo build|test|clippy`, `uv run pytest`, `python -m pytest|unittest`,
  `pytest`, `pnpm` and `npm` (other than `ls`, `view`, `--version` and other reads) and
  `node --test`, piped into `tail` or `head`: `kit run -- COMMAND` or `kit test --stage NAME`.
- `piped-kit`: `kit test`, `task`, `replace`, `dev`, `deploy` and `pr open|update|merge`
  (`task ls` and `dev ls` aside) piped into `tail`, `head` or `grep`: the output is short and
  the pipe hides the exit code.
- `rewrite`: an inline python, perl, node or ruby script that reads a file, replaces text and
  writes a file (the `rewrites` test of gaps): `kit replace`, with `--old-file`, `--new-file`
  or `--pairs` for multi-line text.

Hinted by default, one line, the command runs: `docs-range` (`sed -n A,Bp FILE.md`, with
`kit docs show FILE.md:A-B`), `in-place` (`sed -i`, `perl -i`), `worktree`
(`git worktree add|remove`), `worktree-status` (`git -C …worktrees/… status`), `image`
(`convert`, `magick`, `sips`), `ffmpeg` (`ffmpeg`, `ffprobe`), `ssh`, `transcripts` (reads of
`.claude/projects`, `.codex/sessions`, `opencode.db`) and `kit-head` (other kit commands piped
into `head` or `tail`).

## In the transcript

Claude Code 2.1.325 writes a denial only as the tool's result: a `user` line whose
`message.content[0]` is `{"type": "tool_result", "is_error": true, "content": "PreToolUse:Bash
hook error: kit hook: …"}` and whose `toolUseResult` is the same text after `Error: `, with
`isSidechain` and `agentId` set in a subagent's file. A hint leaves two `attachment` lines
before the result: `{"type": "hook_success", "hookName": "PreToolUse:Bash", "toolUseID": …,
"stdout": "{…}", "exitCode": 0, "durationMs": …}` and `{"type": "hook_additional_context",
"content": ["kit hook: …"], "hookName": "PreToolUse:Bash", "toolUseID": …}`.
