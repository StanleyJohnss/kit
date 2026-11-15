# kit hook — the PreToolUse hook on Bash

`kit hook` is a Claude Code PreToolUse hook for the Bash tool. It reads the hook's JSON on
stdin, finds manual work with the classifier of `kit sessions gaps` (src/sessions/gaps.rs,
shell.rs for the parsing) and answers with the exact kit form, so the agent spends one turn
where a `sleep`, a `tea api` call or a `| tail` would cost several or hide a failure. The owner
registers it; kit changes no settings file.

- **`kit hook`** reads one PreToolUse input (`session_id`, `agent_id` in a subagent, `cwd`,
  `tool_name`, `tool_input.command`). Any other event or tool, a command in no class, input it
  cannot read, input without `session_id` and a terminal on stdin print nothing, write no
  entry and exit 0, so the call runs. Its own failure on a Bash command it read also lets the
  call run with no decision: a panic, a state directory it cannot create and a denial it
  cannot record are reported as below; a hint, `ran`, `again` or `error` mark it cannot record
  only leaves the call without its line. A bad argument exits 1, not 2: exit 2 from a
  PreToolUse hook blocks the call. It reads no transcript and uses no network. A line that runs none of the programs the
  classes need (`sleep`, `tea`, `pkill`, the builds, the interpreters, `kit`, `sed`, `git`,
  `ssh`, the image and video tools) and names no transcript folder gets no answer before the
  classifier is built; the classifier compiles in a few milliseconds, and a call that falls in
  a class reads `kit.toml` from `cwd` (Project::find, two git calls).
- It prints at most one JSON object and never `"allow"`, so the decisions of other hooks on
  the same event, such as `bash-guard.py` on the Mac, stand:
  - a denial: `{"hookSpecificOutput": {"hookEventName": "PreToolUse",
    "permissionDecision": "deny", "permissionDecisionReason": "kit hook [sleep]: … Nothing in
    this command ran: resend all of it with that part changed. Sent again within 2 minutes, a
    command of this class runs as it is."}}`; the agent reads the reason as the tool's error.
    The hook blocks
    the whole Bash call, so the closing sentence says that no part of a compound line ran,
    an edit or a heredoc before the denied part included;
  - a hint: `{"hookSpecificOutput": {"hookEventName": "PreToolUse", "additionalContext":
    "kit hook [docs-range]: …"}}`, with no decision: the call goes through the normal
    permission flow and runs, and the agent reads the line next to the tool's result.
  - The brackets name the classes the text answers, separated by spaces, for
    `kit sessions gaps`, so a change of the wording keeps the old events countable.
- **When the kit form was not used, or the hook failed**, it hands the agent the command that
  files the reason, so the report costs one call; kit sends nothing by itself. Each such event
  writes an entry to the hook's journal (<state>/hook-journal.jsonl, in
  [issue.md](issue.md)) and adds one line of `additionalContext` with no decision, the call
  running, that ends in `kit [--project ROOT] issue file --repo toolkit --last ID --title "…"
  --body "…"`, built as after a failed kit call (`--project` when `cwd` is not in the entry's
  project). A command outside any project gets neither. The entry holds the project's name and
  root, the time, the event, the class ids, and of the command only its skeleton, an
  allowlist built from its first line:
  - the line is split into simple commands with the parser of `kit sessions` (`src/shell.rs`);
    a first line that leaves a quote, a backtick or a `$(`/`<(` parenthesis open is `…`;
  - kept as they are: the operators `|`, `|&`, `||`, `&&`, `;` and `&`, the keywords `until`,
    `while`, `for`, `do`, `done`, `if`, `then`, `else`, `fi` and `!` where a command starts,
    and a redirection's operator (`>`, `>>`, `<`, `2>&1`, `<<`, `<<<`), never its file,
    heredoc delimiter or here-string; parentheses and comments are left out;
  - of each simple command: its leading assignments as `NAME=…`, the name only, when it is
    `[A-Za-z_][A-Za-z0-9_]*`; its program's basename when that is `[a-z][a-z0-9._+-]{0,30}`,
    else `…`; for `git`, `cargo`, `npm`, `pnpm`, `yarn`, `uv`, `kit`, `docker`, `kubectl`,
    `tea`, `gh`, `brew`, `make` and `systemctl` the next word when it is `[a-z][a-z-]{0,20}`,
    the subcommand, and for `kit` the word after that by the same rule (`kit pr show`); any
    lowercase word in that place counts, so `cargo fakemark` is kept as it is, while
    `cargo FAKE1` is `cargo …`; after `for`, nothing more;
  - option names: `--name` and `--name=VALUE` as `--name` and `--name=…` when the name is
    `[a-z][a-z0-9-]{0,30}`; a word with one leading `-` as `-` and its first character when
    that is a letter or digit, with `…` for the rest (`-la` is `-l…`, `-pSECRET` is `-p…`,
    `-5` stays); a lone `-` and `--`;
  - every other word (arguments, option values, paths, URLs, substitutions, quoted text) is
    dropped, each run of dropped words as one `…`; later lines add ` … (+N lines)`; the whole
    is cut to 300 characters, the count of lines kept.

  `sleep 30; curl -u user:PASS https://h/ | tail -1` is kept as `sleep …; curl -u … | tail -1`,
  and `FOO_TOKEN=X kit run -- pnpm test | tail -3` as `FOO_TOKEN=… kit run -- … | tail -3`.
  The skeleton still shows program names, subcommands, option names, variable names, a
  word's first letter after `-`, and the entry the project's name and path: a secret written
  as one of those (a lowercase word after `cargo`, a variable named like a token) is kept. The
  kit form the hook named is not stored; `--last` gives the class ids with a fixed sentence
  for the event. The line printed to the agent is not stored and holds the kit form the hint
  gave and the command that files the entry. When the entry cannot be written (the journal's
  lock stays taken for 200 ms, or the file cannot be written) nothing is printed and no mark
  is kept, so a later command of the class tries again. The lines:
  - the first command of a denied class inside its window, once per denial: `kit hook [sleep
    ran]: this command ran as it is. If the kit form could not do it, file what it lacked: …`;
  - the next command of a hinted class, once per class and agent, and never again: `kit hook
    [docs-range again]: KIT FORM If it does not fit here, file why: …`, the form as the hint
    gave it for this command;
  - the hook's own failure after it read a Bash command, once per agent, when its state can
    record that it said so: `kit hook [error]: kit hook failed on this command and let it run
    (KIND). File it: …`. KIND comes from a closed set: `panic at FILE:LINE` (as in a
    classifier that failed; the panic's place in kit's source, a dependency's path from its
    crate's folder on), `state cannot be opened` (a state directory it cannot create) and
    `state cannot be written` (a denial it cannot record). The entry stores the same kind and
    place, never a panic's message, which may quote the command. Without that state the entry
    is written and nothing printed. When the hook journal's newest entry is the same failure
    in the same project, no entry is added and the line names that entry's ID.
  A command in no class reads no state and no journal; an event appends one line to each.
- **Repeats.** For 120 seconds after a denial for a class, the agent's commands that fall in
  that class run, whatever their text (the denied command, or one with another part changed),
  the first of them with the `ran` line above and the rest with nothing; after that the class
  is denied again. Nothing consumes the window: a
  parallel call of the same class, sent before the agent read the denial, leaves the retry its
  run, and two hooks that deny at once only both renew it. A computed edit or a wrong class
  costs one turn and no magic word. A command in several denied classes is denied for the
  classes with no live window, the text names only those, and each of them gets a new denial
  time; it runs when every one of them is live. A hint comes once per class, and the `again`
  line once after it. All of it is kept
  per agent: a file in `hook/` of kit's state directory named by `session_id`, and
  `-agent_id` in a subagent (a subagent's input carries the session's `session_id` and its own
  `agent_id`), with a line `denied CLASS UNIXSECS` per denial of a class, `ran CLASS UNIXSECS`
  once the `ran` line answered the denial of that time, `hint CLASS` per hinted class,
  `again CLASS` once its `again` line came, and `error` once a failure was reported; a
  class's newest `denied` line decides, and a time in the future is not live. A `ran` or
  `again` mark goes in after its entry was written. The test of a mark and its append happen
  under an exclusive lock on the agent's file, so parallel commands print a line once; a hook
  that cannot take the lock within 200 ms prints nothing and writes no entry.
  The lines of older formats (`deny HASH`, `denied CLASS` with no time, `ran CLASS` with no
  time) are ignored. Files untouched for three days go when a new one is made.
- **`kit hook --check COMMAND`** prints a line per class the command line falls in,
  `CLASS MODE: kit form`, or `no class: the command runs`, under the project's `[hook]`; it
  exits 1 when the hook would deny the command, and keeps no state. `--json` prints `classes`
  (`class`, `mode`, `kit`) and `decision` (`deny`, `hint` or `none`). A `[hook]` key that names
  no class gets a warning.
- **`[hook]`** in kit.toml sets a class's mode: `deny`, `hint` or `off`, as in
  `sleep = "hint"`. A broken kit.toml leaves the defaults.

## Classes

Denied by default, where the kit form saves turns or prevents a wrong result:

- `sleep`: `sleep` over 2 seconds (any unreadable duration counts as long), and any `sleep`
  inside a loop that polls: an `until` or `while` loop, or a `for` loop whose body breaks out
  (`break`, `exit`, `return`). A short sleep elsewhere on the line, after a `for` loop or in
  one that only iterates, passes. The reason names the `kit wait` mode for the check:
  `--url URL` for `curl` or `wget` (`http://` added to a bare `localhost:PORT`),
  `--file F --contains TEXT` for `grep TEXT F` with fixed text (options only `-q`, `-s`, `-F`
  and `-e TEXT`, and no regex character without `-F`), `--file F` (`--nonempty` for `-s`) for
  `test -f F` or `[ ! -f F ]` in `while`, `--gone RE` for `while pgrep -f RE`, `--pid N` for
  `while kill -0 N`, else `--until -- sh -c 'CHECK'` with the loop's condition and its pipe (a
  condition with `$` gets the list of modes instead: its words have lost their quotes, so kit
  cannot tell the shell's `$` from the text's); a sleep in the loop's own condition
  (`while sleep 1; do ...`) or with no check lists the modes. A word with `$` or a backtick stays in double quotes,
  so `--pid "$PID"` still expands. A loop that waits for a background run gets
  `kit run --detach -- PROGRAM ARGS` or `kit test --detach` to start it and `kit wait --run`
  to wait, which prints the run's result and exits with its code: a loop that greps for `EXIT`
  or names a Claude Code task's output (`…/tasks/ID.output`), or one followed by a `tail` or
  `cat` of a file (its last word that is no option) after it grepped that same file
  (`until grep -q 'failed in' "$f"; do sleep 5; done; tail -12 "$f"`) or polled (`kill -0`,
  `pgrep`) a process the line started with `&` before the loop
  (`cargo test > LOG 2>&1 & until ! kill -0 $!; do sleep 5; done; tail -25 LOG`). A loop that
  polls a process the line did not start gets `kit wait --pid` or `--gone`.
- `tea`: `tea api` on the pulls and issues endpoints kit covers (list, show, open, comment,
  edit, close, merge; the method from `-X` or a body flag) and `tea pulls|pr|issues|issue`
  `ls`, `N`, `create`, `edit`, `close`, `merge`, `tea comment`, on origin's repository: a
  `--repo` or an endpoint's OWNER/REPO that names another (`{owner}/{repo}` takes `--repo`)
  and any `--login` pass. Only what kit does is denied: a body, a PR title or base, closing;
  labels, assignees, milestones, an issue's title, `state=open` and other fields or options
  pass, and so do ids that are not numbers (`issues/search`). A `--data @FILE` the hook
  cannot read counts as an edit. Releases, reviews, checkout and the rest pass.
- `pkill`: `pkill -f` and `--full`, which match the agent's own shell: `kit dev stop [NAME]` or
  `kit dev stop --port N`. A plain `pkill NAME` passes.
- `piped-build`: `cargo build|test|clippy`, `uv run pytest`, `python -m pytest|unittest`,
  `pytest`, `pnpm` and `npm` (other than `ls`, `view`, `--version` and other reads) and
  `node --test`, piped into `tail` or `head`: `kit run -- COMMAND` or `kit test --stage NAME`.
- `piped-kit`: `kit test`, `run`, `task`, `replace`, `dev`, `deploy` and
  `pr open|update|merge` (`task ls` and `dev ls` aside) piped into `tail`, `head` or `grep`:
  the output is short and the pipe hides the exit code. A help lookup, a kit command line with
  `--help` or `-h` before any `--`, `kit help` or `kit skill`, piped into anything, falls in no
  class.

Hinted by default, one line, the command runs. The classifier reads a script by its patterns
and cannot be sure that it makes one replacement written back (a structured edit or a
generator can look the same), so `rewrite` is hinted, and `[hook] rewrite = "deny"` restores
its denial; the two rewrite classes choose which `kit replace` form the hint names:

- `rewrite`: an inline python, perl, node or ruby script that reads a file, replaces text and
  writes back a path it read, where the edit is one literal replacement call on one file, its
  first argument quoted text (`b'…'` and `r'…'` too) and its result written as it is (no
  `.rstrip()` or `+ "…"` after the call; `.encode()` and `.decode()` pass), with no other write mode than `w`:
  `kit replace FILE --old TEXT --new TEXT`, with `--old-file`, `--new-file` or `--pairs` for
  multi-line text. The paths come from the calls' first arguments (`open(P)`, `io.open(P)`,
  `codecs.open(P)`, `open(P, 'w')`, `Path(P).read_text()`, `P.write_text(…)`,
  `readFileSync(P)`, `writeFileSync(P, …)`, `File.read(P)`, `File.write(P, …)`), a name set
  to quoted text (`p = 'x.rs'`, `p = Path('x.rs')`) read as that text, a name set to another
  expression (`q = p`, `src = Path(sys.argv[1])`) read as that expression. A write back is
  proven by a written path that resolves to the text of a read one or is the same expression
  (`Path(sys.argv[1]).read_text()` and `Path(sys.argv[1]).write_text(…)`). A write whose path
  kit cannot find or resolve and that matches no read (`open(sys.argv[2], 'w')`,
  `p + '.tmp'`) makes the script `rewrite-many`, never `rewrite`. A script whose written
  paths all resolve to text it did not read (it generates `picker.html` from `index.html`)
  falls in no class. The test is gaps' `rewrites`,
  shared with its "scripts reading and writing a file back" row.

The other hinted classes: `rewrite-many` (a `rewrite` script whose edit
is more than one literal replacement: two or more replacement calls, `re.sub`, a compiled
regex's `rx.sub`, `.gsub`, a `.replace` whose first argument is not quoted text (a
JavaScript regex, a variable) or whose result is changed before the write, writes to more
than one path or through a path kit cannot match to a read, a write in append mode, a search, a slice or an index assignment such as
`.index(`, `.find(`, `s[:i]` or `lines[3] = …` (a quoted key, `env['K'] = …`, is none), a loop or a glob, these signals searched in
the code outside its string literals; with `kit replace FILE... --pairs F.toml` for several
replacements, all or nothing, and `--from TEXT --until TEXT|--through TEXT --new TEXT` for a
span), `docs-range` (`sed -n A,Bp FILE.md`, with
`kit docs show FILE.md:A-B`), `rev-range` (`git [-C DIR] show REV:FILE` piped into
`sed -n 'A,Bp;Cp'` or `head -N`, with `kit code show REV:FILE:A-B` built from every such read
on the line; under `-C DIR` FILE is read from DIR's toplevel, which the hint names, and
`./FILE` from DIR; GNU sed's `A,+N` is A to A+N and `A,B` with B before A is A; a script kit
cannot read, a DIR git finds no repository in or a word with `$` gets `REV:FILE:A-B`; a
`git show` that is not piped passes), `in-place` (`sed -i`, `perl -i`), `worktree`
(`git worktree add|remove`), `worktree-status` (`git -C …worktrees/… status`), `image`
(`convert`, `magick`, `sips`), `ffmpeg` (`ffmpeg`, `ffprobe`), `ssh`, `transcripts` (reads of
`.claude/projects`, `.codex/sessions`, `opencode.db`) and `kit-head` (other kit commands piped
into `head` or `tail`, help lookups aside).

## In the transcript

Claude Code 2.1.325 writes a denial only as the tool's result: a `user` line whose
`message.content[0]` is `{"type": "tool_result", "is_error": true, "content": "PreToolUse:Bash
hook error: kit hook [CLASS …]: …"}` and whose `toolUseResult` is the same text after
`Error: `, with `isSidechain` and `agentId` set in a subagent's file. A hint leaves two `attachment` lines
before the result: `{"type": "hook_success", "hookName": "PreToolUse:Bash", "toolUseID": …,
"stdout": "{…}", "exitCode": 0, "durationMs": …}` and `{"type": "hook_additional_context",
"content": ["kit hook [CLASS …]: …"], "hookName": "PreToolUse:Bash", "toolUseID": …}`.

`kit sessions gaps` counts both ([sessions-counts.md](sessions-counts.md)), with what the
agent did next: after a denial its next call (`to-kit`, `repeat`), after a hint its later calls
(`heeded`, `ignored`). `kit sessions grep` and `show` print them with `--in hooks`
([sessions.md](sessions.md)), and the `ran`, `again` and `error` lines below with them. The transcript
reader skips attachment lines unless a reader asks for them (`transcripts::scan_hooks`,
`each_hooked`, `--in hooks`, as the `Role::Hook` item that `show` numbers as its call, so entry
numbers stay), and a
denial is the tool's error whose text starts with `PreToolUse:Bash hook error: kit hook`,
whatever its closing sentence, so the denials that ended in `Repeat the command unchanged to
run it anyway.` or `The next command of the same class runs as it is.` still count. An
event counts in each class its brackets name. A line whose brackets hold one of the words
`ran`, `again` or `error`, reserved for the lines that hand over `kit issue file`, is no event:
it counts in no column, and the call it came with still counts as the call after a denial (a
`ran` line's call is a repeat) or after a hint (an `again` line is no second hint, and its call
is the one `ignored` counts, once). The first
format, `kit hook: …` with no
brackets, counts in the classes the current classifier finds in the command with the event's
default mode (`deny` for a denial, `hint` for a hint).
