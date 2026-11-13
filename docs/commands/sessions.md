# kit sessions — transcripts

`kit sessions` only reads: it searches, counts and shows the transcripts of Claude Code and Codex
and the sessions in OpenCode's database, each of which counts as a file read.
About 4,000 commands in ~500 sessions read transcripts, ~1,300 of them inline Python that wrote
a parser again.

`grep`, `cmds`, `scripts` and `gaps` read the entries of one project: `--project`'s, else the project
around the current directory. Outside any project (`~/dev`, a Claude job folder) and with
`--all` they read every project; `--all` with `--project` exits 2. A Codex file of another
project is left at its `session_meta` line. The last line names the scope and counts the files
read, which are all the files of the `--since` window whatever the scope; `--json` adds
`project` (the name, or `null` for every project), `seen` (whether the files read hold an entry
of the project, of any age and whether or not it matches, `null` for every project) and `read`
(the files read). Each machine keeps only its own transcripts (box's sessions on box, the Mac's
on the Mac), so a project worked on only on the Mac (verifio, folio) has no entries on box;
`--host` reads another machine's.
When the files read hold no entry of the project, the last line says `no entries of project
verifio in 1151 files read on this machine (transcripts are per machine; check the name)`, and
kit exits 0.

```
$ kit sessions grep 'kit shot' --since 3d --project acme-dashboard --in commands --limit 2
2026-10-29 11:37 acme-dashboard 26326807 #412 command/Bash: …/me/dev/acme-dashboard/.claude/worktrees/fu-select && kit shot http://127.0.0.1:5291/history?studio=ready --width 390 --out runtime/fu-select/probe-member…
2026-10-29 11:34 acme-dashboard 9216e145/agent-a8893bec #146 command/Bash: …/me/dev/acme-dashboard/.claude/worktrees/fu-select && kit shot --help 2>&1 | head -50; grep -n -i 'studio' docs/development/setup.md | head -30; grep -n '…
2 matches in 612 files read, project acme-dashboard; --all for every project; 2 more: narrow with --since, --project or --in, or raise --limit
```

**`sessions grep PATTERN [--since 14d] [--project NAME | --all] [--in PART,...] [--limit 50] [--host ALIAS]`**
prints the transcript entries that hold PATTERN, newest first:

- PATTERN is literal and case-sensitive.
- One line per match: the UTC time to the minute, the project, the first 8 characters of the
  session id, then for an entry of a Claude subagent's file `/agent-` and 8 characters of the
  agent's id, the entry's number in its file (`#146`), the role (`prompt`, `reply`,
  `command/TOOL`, `output`) and ~160 characters around
  the match with whitespace and control characters (so no escape sequence reaches the terminal)
  folded into spaces. `kit sessions show agent-a8893bec --entry 146` (or the session's id for
  an entry without an agent) prints the entry whole. An OpenCode id keeps 20 characters
  (`ses_` and the 12 hex digits of its time, which sessions of the same minutes share in
  part), and a child session's entry prints its top session, `/` and the child's id:
  `ses_6a1b2c3d4e5fAbCd/ses_6a1b2c3d4e60ZyXw #2`, opened with `show ses_6a1b2c3d4e60ZyXw --entry
  2`. Matches of the same time sort by file,
  part and call or line id. The last
  line counts the matches printed and, past `--limit`, the rest; `--json` prints `matches`
  (with the full session id, `agent`, the full `agent-<id>` or `null`, `entry` and the file)
  and `rest`.
- The numbers are `show`'s: after the search kit reads the files of the printed matches again,
  each up to its last printed entry, and counts their entries in file order. The session is the
  file's own id, so a resumed session's entries copied from an older file name the newer one,
  whose numbers they carry; a subagent's entry names the parent session its lines hold.
- `--since` takes `14d`, `12h` or a UTC date (`2026-10-20`). Files modified earlier are not
  opened, and entries older than that are left out.
- `--project` takes a project's name, or a folder. A transcript's project is the folder under
  `~/dev` of its working directory (each Claude line's top-level `cwd`, a Codex session's
  `session_meta`, an OpenCode session's `directory`; an empty one is no project), else the last folder; a worktree under
  `.claude/worktrees/` belongs to its repository. A folder is named by the same rule, from the
  repository root of the project kit finds there, also in a sub-project, else from the folder
  itself; the current directory, from its repository root.
- `--in` limits the search to `prompts` (what the user or the launching agent typed),
  `replies` (the agent's text), `commands` (a shell call's command, or the text arguments of
  another tool, such as Write's path and content) and `output` (what a call returned). A Codex
  `exec` call, JavaScript that runs shell commands, is searched as its commands, unescaped and
  one per line, when each `cmd` is a lone string literal. A `cmd` built another way
  (`"cat "+p`, a template literal, a variable) leaves the whole JavaScript to search. kit reads
  the JavaScript literal by literal and passes over `//` and `/* */` comments and regular
  expressions (`s.replace(/'/g, "")`), so `cmd` inside a string or a comment is not a key. Each literal that starts with `*** Begin Patch`, passed to
  `tools.apply_patch` directly or through a variable, is searched on its own, unescaped, as an
  `apply_patch` command, and is cut out of the JavaScript, so a patch prints once. A template
  with `${...}` and the first part of a concatenation stay in the JavaScript.
- An entry repeated in several files (a resumed or forked session) prints once: a call and its
  output by the call id, text by the line's id. The copy kept is the newest, then the first by
  file path. While it reads, `grep` keeps only the first `--limit` matches and the ids of the
  rest.

On box, `kit sessions grep 'kit shot' --since 14d` reads 2,150 files and 7.3 GB, nearly all of
it, in ~1.5 s from the page cache on 16 cores (release build, 56 MB of memory), and in ~10 s
when a build has pushed the files out of the cache.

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
  or OpenCode gives the call the status `error` or an `exit` that is not 0.
  A call's error and output size count for every command in it, so `head` after a failing
  command shares its error.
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
  quotes gone, the wrappers and the program's folder kept: `'^tea api'` misses `env X=1 tea
  api`, and `(^|/)kit shot` finds `target/debug/kit shot`.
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
  `timeout 30 ssh HOST`, `VAR=1 ssh HOST` and `then sed -i …` fall in their rows, which
  `cmds --match '^sleep'` (the raw words from the first) misses. A path to the program is cut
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
  Markdown file (kit docs show); commands and scripts that read the transcripts of Claude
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

```
$ kit sessions show 8d41f0a7 --from 763 --tail 3
session 8d41f0a7-5e3b-4c26-9a1d-6f20b7c4e913, project toolkit, 774 entries: /Users/me/.claude/projects/-Users-me-dev-toolkit--claude-worktrees-orchestrator/8d41f0a7-5e3b-4c26-9a1d-6f20b7c4e913.jsonl
#763 2026-10-30 15:42:57 command/Bash
  git merge-base origin/main origin/ssh-run-04
#764 2026-10-30 15:42:57 output
  The file /Users/me/.claude/jobs/8d41f0a7/tmp/leftovers.md has been updated successfully. (file state is current in your context — no need to Read it back)
#765 2026-10-30 15:42:57 command/Bash
  git status -sb
762 earlier entries: --from 760
9 later entries: --from 766
```

**`sessions show SESSION ([--tail 50 | --from N|TIME | --entry N] [--in PART,...] | --subagents) [--host ALIAS]`**
prints one transcript's entries in file order, so an agent reads a session without a parser of
its own:

- SESSION is a session id or a prefix of it (a Claude file's name, the uuid at the end of a
  Codex `rollout-<time>-<uuid>`), a subagent's `agent-<id>` or a prefix of it, or the path of a
  `.jsonl` or `.jsonl.zst` file (Codex's when its name starts with `rollout-`, it is compressed
  or its first line is a `session_meta`). An OpenCode session is its id (`ses_…`) or a prefix
  of it, a child session's too, or the path `show` prints, the database's followed by the id.
  kit looks for it by file name among the sources below
  without reading them, in every project: `--project` does not apply. A whole id wins over the
  longer ids it starts. No file, several, or a folder exits 2; several are listed, five at most.
  A file that cannot be read exits 1 with the error.
- The entries are the ones `grep` searches, numbered from 1 in file order. Each prints a header,
  `#57 2026-10-29 11:37:02 command/Bash` (the UTC time to the second and the role as `grep`
  prints it, `error` for an output that reports a failure), then its text indented two spaces
  with control characters other than newline and tab removed. An output shows its first and
  last 10 lines, any other entry its first 40, and a line such as `… 340 lines cut: --entry 57`
  stands for the rest. A line longer than 300 characters is cut with `…`, and `… lines cut at
  300 characters: --entry 57` follows when no lines were cut.
- The first line names the session, a subagent's `agent-<id>` or an OpenCode child session's
  id after its top session, the
  project, the entries and the file. By default the last
  50 entries print, `--tail N` sets how many. `--from` starts at an entry's number or at a UTC
  time as `grep` prints it (`2026-10-29 11:37`, with a space or `T`, to the hour, minute or
  second) and prints `--tail` entries from there. `--in` keeps only some parts, numbered as
  before. The last lines count the entries left out before and after, with the `--from` that
  shows them. `--entry N` prints one entry whole and takes no `--tail` or `--from`; with
  `--in` it prints the entry when it is of one of those parts, else the line `entry 161 is of
  part commands, not of --in prompts`, and exits 0 either way; its `--json` adds `filtered`,
  the entry's part when `--in` left it out, else null.
- `--subagents` lists a Claude session's subagents instead: one line per file under
  `<session>/subagents/` (workflows' folders included) in the order they started, with its id,
  the `agentType` and `description` of its `agent-<id>.meta.json`, its entries and its first
  prompt, ~100 characters each. An OpenCode session's subagents are its child sessions and
  theirs, with the session's `agent` as the type and its `title` as the description. A Codex
  session has none.
- `--json` prints `session`, `agent` (`null` for a session), `project`, `file`, `total` and
  `entries` (`n`, `time`, `role`,
  `tool`, `key`, `error` and the whole `text`), with `earlier` and `later`; with `--subagents`,
  `subagents` (`id`, `type`, `description`, `entries`, `prompt`, `file`) in place of the
  entries.

```
$ kit sessions grep 'kit task land' --since 3d --host box --limit 1
2026-11-06 18:02 toolkit 8d41f0a7 #812 command/Bash: kit task land sessions-show
1 matches in 1302 files read, project toolkit; --all for every project; 4 more: narrow with --since, --project or --in, or raise --limit
```

**`--host ALIAS`**, on each of the five subcommands, runs the same query on another machine's
transcripts, as the Mac reads box's (box never needs the Mac):

- ALIAS is a host from `~/.ssh/config`, or `USER@HOST`. kit runs `kit sessions` there over ssh
  as `kit ssh read` connects, with BatchMode, so a host that asks for a password or a new host
  key fails at once, and waits for it up to `--timeout SECONDS` (600 by default; only with
  `--host`).
- The query goes over as it was parsed here, with the scope: `--project NAME` with the name kit
  found here (the current directory's project or `--project`'s), else `--all`, since the kit
  there starts in its home folder. `--json` goes with it.
- All of its stdout prints here, with `--json` whole, and its stderr goes to stderr. kit exits
  with that kit's code: 0, 2 and 3 as they are, 1 for any other.
- The kit there is the one on its PATH or in `~/.cargo/bin`; a host without kit exits 3, and
  ssh that cannot connect or log in (its 255) exits 1.

`cmds` and `scripts` parse every line of the scope. On box, over all 2,500 files and 7.7 GB, each takes ~9 s
in a debug build on 16 cores; `cmds --since 7d` takes 2 s and 105 MB of memory.

The sources are every `*.jsonl` under `projects/` of each Claude Code folder (`~/.claude`,
`~/.claude-2`, `CLAUDE_CONFIG_DIR`), session subfolders (`subagents/`) included and a file or
folder reached through symlinks read once (box's `~/.claude-2/projects` is a symlink to
`~/.claude/projects`), and `~/.codex/sessions/**/*.jsonl` and `.jsonl.zst`, decoded in Rust
(box has no `.zst` files, the Mac has), and OpenCode's database,
`$XDG_DATA_HOME/opencode/opencode.db`, else `~/.local/share/opencode/opencode.db`. kit opens
the database read-only with the SQLite built into it, while OpenCode's service keeps writing to
it in WAL mode, where a reader does not wait for the writer. It reads the sessions and the
messages of those updated within `--since` in one transaction, so both come from one snapshot
of what was committed, and keeps the messages in memory; each session is a source of its own.
A machine without the database (box) skips it silently; one without a table or column kit
reads, or locked for longer than 2 s, skips OpenCode with one note on stderr, and the rest of
the command runs. When OpenCode is not running, SQLite may leave its empty `-wal` and `-shm`
files next to the database, which do no harm. The sources are read on every core, largest
first, and a line (an OpenCode message's `data`) is parsed only when it holds the longest piece
of the pattern without `"`, `\` and control characters, which JSON escapes, as is or with each
character outside ASCII as a `\uXXXX` escape. With a project, a Claude line is parsed only when
it also holds the project's name, which its `cwd` does when it is the project's: its top-level
`cwd` is read until an entry of the project is found, and its other fields only when the
pattern is there too. A Codex file is read to its `session_meta` line, and further only when
that names the project, and an OpenCode session of another project is not parsed. The Mac holds
9.6 GB of Claude transcripts and 1 GB of Codex, box 7.5 GB and 153 MB. Token usage is left out:
box has it (`claude-usage`, usage in `box-info`), design rule 14.

The formats, as of October 2026:

- Claude's conversation lines start with `{"parentUuid":` and have `type` `user` or
  `assistant`, `uuid`, `sessionId`, `cwd` and `timestamp`. Lines that start with
  `{"type":"...` (`api-request-blob`, which repeats the whole request, `queue-operation`,
  `last-prompt` and others) hold no conversation and are skipped unparsed, and so are user lines
  with `isMeta` or `isCompactSummary`. A prompt is `message.content` as a string or `text`
  blocks. Assistant lines hold `text` and `tool_use` (`id`, `name`, `input`), user lines
  `tool_result` (`tool_use_id`, `content` as a string or blocks, `is_error`). After a resume the
  same line can appear in several files.
- Codex lines are `{"timestamp":...,"ordinal":N,"type":...,"payload":...}`. The first
  `session_meta` gives the session `id` and `cwd`; a forked session repeats its parent's after
  its own. Conversation is in `response_item`: a `message` with `role` `user`, `assistant` or
  `developer` and `input_text` or `output_text` blocks. Developer messages, and user messages
  that start with `# AGENTS.md instructions`, `<environment_context>` or `<user_instructions>`,
  are injected instructions and skipped. Shell is a `function_call` named `exec_command` (`arguments` is a JSON string with
  `cmd` and `workdir`), with its output in `function_call_output` ("Process exited with code
  N", "Wall time"). Newer sessions wrap calls in a `custom_tool_call` named `exec` whose
  `input` is JS with one or more `tools.exec_command({cmd:"..."})`, unquoted keys, and
  `custom_tool_call_output` has `input_text` blocks: the first starts with "Script completed",
  "Script failed" or "Script error", and each command's result follows as JSON with its
  `"exit_code"` (`{"chunk_id":...,"exit_code":0,"output":...}`). The same JS calls
  `tools.apply_patch("...")` with the patch as a string literal. Files created by
  `apply_patch` show as `*** Add File: PATH`, changed ones as `*** Update File: PATH`.
- OpenCode v2 (2.2.5) keeps sessions in `session_v2`: `id` (`ses_…`), `parent_id` (set for a
  child session), `directory`, `title`, `agent` and `time_updated` in milliseconds. Their
  messages are rows of `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`,
  `data` as JSON), read in `seq` order; `user` and `assistant` hold conversation, and `idle`,
  `synthetic`, `system`, `compaction` and the switches are skipped. A user message's prompt is
  `data.text`. An assistant's `content` holds `reasoning` (skipped), `text` (a reply) and `tool`
  items: `name` (`shell`, `read`, `edit`, `write`, `patch`, `subagent`, …), `state` with
  `status`, `input` (a shell call's `command`; another tool's string values make its command,
  one per line), `content` (the output) and `metadata.exit`, and `time` with `created` (else
  `ran`) and `completed`, which time the call and its output. An output without its own
  `completed` takes the message's `time.completed`, else the call's own time, and a call
  without both times of its own has no duration in `cmds`. A call still running has no output.
