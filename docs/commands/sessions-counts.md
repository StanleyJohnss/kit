# kit sessions — counts: cmds, scripts, gaps

These views of `kit sessions` count what agents ran instead of showing entries; the scope, the
`--since` window, `--host` and the last line work as in [sessions.md](sessions.md).

```
$ kit sessions cmds --since 7d --all --limit 3
   count  errors repeats  avg bytes    time  median     p90  command
   18791    0.6%    0.0%       2703    7.9h    0.8s    1.8s  head
   17189    0.8%    0.0%       2260   10.9h    0.8s    2.3s  grep
   10805    0.4%    0.0%       4916    3.5h    0.7s    1.6s  sed
97031 commands in 26407 calls, 1302 files read, all projects; 281 more rows, raise --limit
```

**`sessions cmds [--since 14d] [--project NAME | --all] [--limit 50] [--host ALIAS]`** counts
shell commands by program and subcommand, most frequent first, with the share of errors, the
share of repeats, the average output in bytes and the time the calls took:

- Shell calls are Claude's Bash, Codex's `exec_command` and the commands of an `exec` call
  (an `exec` whose `cmd` is not a string literal is left out), and OpenCode's `shell`.
- A call is split into simple commands at `|`, `||`, `&&`, `;`, `&`, parentheses and newlines,
  outside quotes, and each one counts by its program: `cd x && git diff | head` counts
  `git diff` and `head`. Heredoc bodies and the commands inside `$(...)`, `<(...)`, `>(...)`
  and backticks are not counted, and an array assignment `a=(x y)` is an assignment.
- The program is the first word after assignments (`A=1`), `sudo`, `env`, `time`, `nohup`,
  `exec`, `command`, `nice`, `timeout DURATION` with their options and the options' values
  (`env -u NAME`, `nice -n 10`, `sudo -u USER`, `sudo -nu USER`, `timeout -s KILL`), and
  keywords such as `if`, `then` and `do`, without its folder (`target/debug/kit` is `kit`).
  `command -v X` and `command -pv X` count as `command`. `cd`, `pushd`, `popd`, `for`, `case` and block ends (`fi`, `done`, `}`) are not
  counted.
- The subcommand is the next word when it is lowercase letters, digits, `-`, `_` and `:`
  (`git diff`, `tea api`, `kit shot`); git's `-C DIR` and `-c NAME=VALUE` before it are
  skipped. A program is split by subcommand only when at least two in three of its commands
  have one, so `head -50` and `grep foo` stay `head` and `grep`.
- A call is an error when Claude marks its result `is_error`, or Codex reports "Process exited
  with code N", an `exec` "Script failed" or "Script error", or an `"exit_code"` that is not 0,
  or OpenCode gives the call the status `error` or an `exit` that is not 0. A call that runs
  kit is an error also when its output ends with the pointer kit prints at column 0 after a
  usage error (exit 2), since a pipe such as `kit pr list | head` hides the exit code: among the
  pointer lines after the output's last other line, `kit: see kit skill CMD` for a kit command
  of the call whose sheet is CMD, or, as the very last line, the bare pointer or
  `kit: see kit skill steps` for any kit command. So `kit sessions show` that reprints another
  call's pointer indented, and `kit issue show` of a body that quotes one, are no error. A
  call's error and output size count for
  every command in it, so `head` after a failing command shares its error.
- A call's time runs from the call's timestamp to its result's, to the millisecond, and counts
  for every command in it, as its error does. `time` is the total, `median` and `p90` the
  median and the 90th percentile by nearest rank, in seconds, minutes or hours; a call without
  a result has no time, and a row without one shows `-`.
- A call is a repeat when the same agent (a Claude subagent's file, an OpenCode session, else
  the session's file, whose copied lines make a resumed or forked session follow the session it
  continues up to the copy, and not another resume or fork of it) made the identical call
  before, whole text compared, with no file change between: no Edit, MultiEdit, Write,
  NotebookEdit or apply_patch call, nor OpenCode's edit, write or patch, and no shell call that
  changes files, which is one with a redirection to a file (`>`, `>>`, `&>`, a heredoc's too;
  not to `/dev/` or a scratch place such as `/tmp/`, `runtime/` or a job folder, and not `>`
  inside `[[ ]]`), `kit replace`, `sed -i` or `perl -i` (`-i`, `-i.bak`, `-pi`, `-ni`, BSD sed's
  `-I`, `--in-place`; an option that takes a value, such as `-e` or perl's `-I`, takes the rest
  of its cluster or the next word, and perl's `-M`, `-x` and the like only the rest; perl's
  options end at the script's name), `patch`, `cp` into a file (the last operand, or the folder
  `-t`, `-tDIR`, a `t` in a cluster or `--target-directory` names), `mv`, `rm`, `mkdir`, `touch`
  or `tee` of one (a file is not in `/dev/` or a scratch place), `cargo fmt`, `rustfmt`, `ruff
  format` or `black` without `--check` or `--diff`, `prettier --write` or `-w` (also
  `prettier@3`, and through `npx`, `pnpm exec` and other package runners, whose own `-w` before
  prettier's word names a workspace), `go fmt`, `gofmt -w`, or git's `checkout`, `switch`,
  `restore`, `merge`, `rebase`, `pull`, `reset`, `stash`, `cherry-pick`, `revert`, `apply` or
  `am`. An agent's calls go in time order, then by call id, a call two copies of one file hold
  counted once, a Codex `exec`'s patches before its commands; a call without a time is left out,
  unless it changes files: then it goes after the agent's call before it in the same file (and
  before a call with that call's time), or, when the file has no earlier call with a time, just
  before the file's first call with one. Under `--since` such a change still ends the agent's
  repeats, though its call is not counted. `repeats` is the share of the row's commands in
  repeated calls.
- The last line gives the commands, the calls, the files read and the scope; `--json` prints
  `commands` (with `count`, `errors`, `repeats`, the total output `bytes`, `time_ms`, and
  `median_ms` and `p90_ms`, `null` without a time), `calls`, `total` and `rest`.

```
$ kit sessions cmds --match '^tea api' --since 10d --limit 3 --all
day          count  errors    time  median     p90  project
2026-10-29      34    8.8%   51.0s    1.2s    2.9s  acme-dashboard
2026-10-29      14   21.4%   20.3s    1.1s    2.4s  box
2026-10-29      11    0.0%   13.9s    1.0s    2.0s  toolkit
2026-10-29 16:25 toolkit a5a71fe7 #388: tea api --login selfhost --repo owner/toolkit repos/owner/toolkit/pulls/37
2026-10-29 16:12 toolkit a5a71fe7/agent-a784cf71 #57: tea api --login selfhost repos/owner/vaultly/pulls/4
2026-10-29 16:09 toolkit a5a71fe7 #371: tea api -i --login selfhost --repo owner/toolkit repos/{owner}/{repo}/pulls/999999
408 commands in 289 calls, 732 files read, all projects; 18 more rows, raise --limit
```

**`sessions cmds --match REGEX`** counts only the commands the regular expression finds (Rust
`regex` syntax, case-sensitive; an invalid one exits 2), per UTC day and project:

- It runs on the commands counted above, each one's words joined by single spaces with the
  quotes gone, and when that text has no match, on the words from the program's word on, as
  `gaps` reads them (wrappers, assignments and the program's folder gone): `'^tea api'` finds
  `env X=1 tea api` and `target/debug/tea api`, and `'^X=1'` still finds `X=1 tea api`. So
  `--match '^uv run'` counts the commands of the `uv run` row. An example shows the text that
  matched.
- The last line gives the commands found and the calls that hold them, as `cmds` gives its
  commands and calls: a call `uv run a && uv run b` is one call of two commands.
- Rows go newest day first, then by count. A call's error and time count for every command it
  found; the time columns are the ones above.
- After the rows come three examples: the newest three different commands, ~160 characters
  around the match, with the time, the project, the session, the agent and the call's entry
  number as in `grep`. Of a call in several files the copy shown is the newest, then the first
  by file path, as in `grep`.
- `--json` prints `days` (`day`, `project`, `count`, `errors`, `time_ms`, `median_ms`,
  `p90_ms`), `examples` (`time`, `project`, the full `session`, `agent`, `entry`, `command`),
  `calls`, `total` and `rest`.

```
$ kit sessions scripts --since 7d --limit 3 --all
 files   runs  name  newest
    74     74  edit  /Users/me/.claude-2/jobs/3a7c91e5/tmp/toolkit-kit-shot-serve/edit.py
    59    150  probe  /tmp/review-fu-966df6e2/bin/probe.py
    41     85  split  /Users/me/dev/acme-dashboard/.claude/worktrees/brand-horned-star/runtime/codex-brand-horned-star/scripts/split.py
2168 scripts run 5420 times, 1393 files read, all projects; 1160 more names, raise --limit
```

**`sessions scripts [--since 14d] [--project NAME | --all] [--limit 50] [--host ALIAS]`** counts the scratch scripts
agents wrote, the second half of the adoption check:

- A script is a file with the extension `.py`, `.js`, `.mjs`, `.cjs`, `.ts`, `.mts`, `.sh`,
  `.bash`, `.zsh`, `.rb` or `.pl` written with Claude's Write or OpenCode's write, a heredoc (`cat > F <<EOF`,
  `tee F <<EOF`, `cat <<EOF | tee F`) or the `*** Add File: F` of apply_patch or OpenCode's
  patch into a scratch folder: `/tmp`, the Mac's
  `/var/folders`, a `scratchpad/`, a `runtime/` at the root of a project or worktree (or a
  relative `runtime/...` or `./runtime/...`), a Claude job folder (`~/.claude*/jobs/`), `$TMPDIR` or
  `$CLAUDE_JOB_DIR`.
- Scripts group by file name without the extension and digits: `shot2.mjs` and `shot-390.mjs`
  are `shot`. The newest one's path is printed.
- A file counts once per agent: a Claude subagent has a file of its own (in `subagents/` or a
  workflow's folder under it), so does each OpenCode session, a child session too, else the
  session. Files that share a call are one agent: a
  resumed or forked session repeats earlier calls under its own id, and a subagent's file can
  sit in two folders. Each call counts once.
- A file's runs are the agent's shell commands that name its file name. A command that writes
  or patches a script of that name (a heredoc, `*** Add File:`, `*** Update File:`) counts only
  when it names it twice. A file name run from two folders counts each command once, and a
  committed script with the same name (`scripts/shot.mjs`) counts as well.
- `--json` prints `scripts` (`name`, `files`, `runs`, `example`), `files`, `runs` and `rest`.

```
$ kit sessions gaps --all --since 14d --limit 2
 calls  share   prev change  class                kit command      projects, newest
  1310  29.1%   2503   -48%  tea api              kit pr, issue    acme-dashboard 690, toolkit 549 | 2026-11-07 14:26 0cd6afc7/agent-a26c0b5a #49
   ...
 files   runs   prev change  uncovered scripts: name (main import or command)
    11     33     19   -42%  gen (python)         vaultly 6, acme-dashboard 5 | 2026-10-28 11:26 c3c129ce/agent-a5f2ea20 #27
     7     12      1  +600%  keys (python)        acme-dashboard 7 | 2026-11-01 02:27 fc27a39e/agent-a37adc14 #169
1090 scripts in no class, window 2026-10-24..2026-11-07 against 2026-10-10..2026-10-24, 4653 files read, all projects; 1088 more names, raise --limit
```

**`sessions gaps [--since 14d] [--project NAME | --all] [--limit 20] [--host ALIAS]`** shows
where agents did by hand what kit does, the owner's review of gaps and of adoption in one
command, and the rows of the adoption check (#234):

- `--since` (14d by default) is the window; it is compared with the window of the same length
  just before it, so kit reads twice the days of files. A call counts in the window by its own
  time.
- There is one row per class. `calls` counts the class's shell commands or its scripts; `kit
  command` names the kit command that covers the class; `share` is `calls` against the calls
  of that kit command in the window, `calls / (calls + kit calls)` in percent, so a high share
  is work still done by hand; `prev` and `change` give the window before and the change in
  percent (`new` where it had none). The last column holds the top three projects with their
  calls and the newest call as `grep` prints a match (`SESSION/agent-ID #ENTRY`), which `show`
  opens. A call in several files counts once, and a call counts in a class by its commands or
  by an inline script's contents, not both.
- A command is matched from its program's word on, the one `cmds` counts: `do sleep 1`,
  `timeout 30 ssh HOST`, `VAR=1 ssh HOST` and `then sed -i …` fall in their rows, as
  `cmds --match '^sleep'` finds them. A path to the program is cut
  to its name (`/usr/bin/ssh`), and kit's own `--json` and `--project DIR` before the
  subcommand are skipped, so `kit --json pr show 1` counts as a call of `kit pr`.
- The first twelve classes keep #234's rows, with the regular expression of each applied to the
  command from its program's word: `^tea api`, `^tea (pulls|pr|issues|issue|comment)`,
  `^git worktree (add|remove)`, `^sleep`, `^pkill`, `^ssh `, `^(ffmpeg|ffprobe) `,
  `^(convert|magick|sips) `, and `sed -i, perl -i`, whose `^(sed -i|perl -[a-z]*i)` is the
  command of `sed` or `perl` that edits in place by the rule `cmds` uses for a change of files
  (`-i`, `-i.bak`, `-pi`, `-ni`, `-I`, `--in-place`, after other options or not), so the row
  counts a little more than #234's expression did. Three rows of scripts are counted as
  `scripts` counts files: the names with a word (split at `-`, `_` and `.`) of the visual
  (shot, shots, screenshot, capture, probe, measure, overflow, split, crop, slice, zoom, sheet,
  grid, compare, diff, cmp), Gitea (pr, pull, issue, issues, merge, tea, gitea, comment, body)
  or edit (edit, replace, patch, rewrite) group. The count of a row is therefore at least what
  the sum of `count` over the days of `cmds --match REGEX --all` gives. To leave the toolkit
  project out as the baseline did, take its rows from `--project toolkit` and subtract:
  `--json` lists every project of a row.
- The added classes are `curl` of `/api/v1/` and scripts that call the Gitea API (kit pr and
  issue); `git -C` on a `worktrees/` path for `status` (kit task ls); `sed -n A,Bp` on a
  Markdown file (kit docs show); `git show REV:FILE`, piped or not (kit code show); commands and scripts that read the transcripts of Claude
  Code, Codex or OpenCode (kit sessions); and four classes of scripts told by their content,
  not their name: a browser driven (`playwright`, `puppeteer`, `chromium.launch`,
  `addCookies`, `selenium`; kit shot, probe, site), an image edited (PIL, cv2, sharp; kit
  img), a file read, text replaced and the file written back (kit replace), and `ffmpeg` or
  `ffprobe` (kit film, render).
- A script is counted from its content when it is written into a scratch folder (as `scripts`
  finds them, once per agent; each file is classified from its own text: its heredoc, the
  Write content or the added lines of its patch), and also when a call runs it inline: the
  text of the `-c` (python) or `-e` (perl, ruby) given before a script path; node's and bun's
  `-e`, `-p`, `-pe`, `--eval` and `--print`; `deno eval CODE` (the last word); or the heredoc
  that feeds an interpreter reading its script from stdin (`python3 - <<EOF`,
  `cat <<EOF | python3 -`, `node -`, `deno run -`, `bun run -`). Options that take a value are
  skipped (python's `-W`, `-X`; ruby's `-C`, `-E`, `-I`, `-r`; node's and bun's `-r`, `-C`,
  `--require`, `--import`, `--loader`, `--input-type`, `--preload`, `--cwd`, `--conditions`).
  Only the interpreter's own script text counts: `tea api … | python3 -c '…'` is a `tea api`
  call, not a script of the Gitea API, and neither `python3 tool.py -c config.toml` nor
  `python3 -m module` runs an inline script. A script that falls in several classes counts in
  each. A file read, replaced and written back needs a read, a `.replace(`, `re.sub(` or
  `gsub(`, and a write to a path: `open(PATH, 'w')` (a whole mode string such as `'w'`,
  `"ab"`, `'r+'`, inside open's own parentheses), `PATH.open('w')`, `write_text(`,
  `write_bytes(`, `writeFileSync` and the like. A filter from stdin to stdout is not one:
  `sys.stdin.read()`, `sys.stdin.buffer.read()`, `open(0).read()`, `readFileSync(0)` and
  `readFileSync('/dev/stdin')` are no reads, and `writeFileSync(1, …)` and
  `writeFileSync('/dev/stdout', …)` no writes.
- Uncovered scripts are the scratch scripts in no class, by name and by main import or
  command: a Python script's first import outside the standard library (else `python`), a
  Node script's first `require` or `from` that is not built in or relative (else `node`), a
  shell script's most run program that is not a builtin such as `set` or `echo`, a file
  command such as `ln` or `cp`, or a function the script defines (the first of a tie; else
  `sh`), and
  `ruby` or `perl` likewise. `files` counts the scripts, `runs` the commands that ran them as
  `scripts` counts them, most files first. They are the candidates for new kit features;
  `--limit` caps them.
- `--json` prints `classes` and `uncovered` with the same fields: `class` (an uncovered name
  is `name (main)`), `kit`, `calls`, `kit_calls`, `share`, `previous`, `change` (percent, `null`
  without a previous count), `runs` (`null` for a class of commands), `projects` (every project
  with `calls`) and `example` (`time`, `project`, `session`, `agent`, `entry`, `command`: the
  command, the first line of an inline script, or the script's path), and `total`, `rest`,
  `window`. `kit` and `share` are `null` for uncovered scripts.

On box, over all 14 and 14 days (4,653 files), it takes ~2.6 s in a release build (8 s when the files are not in the page cache) and 280 MB of memory, with other builds running; a debug build takes ~16 s.

