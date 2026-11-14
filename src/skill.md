# kit

`kit` is the shared development CLI on box and the Mac. Use it instead of a scratch script,
Playwright, Pillow, ffmpeg, `tea api`, `sed -i`, `sleep` loops or ssh one-liners: for
screenshots, layout and site checks, images, video, dev servers and waits, test stages, long
build output, Gitea PRs and issues, task worktrees, text replacement, doc lookups, server and
database reads, deploys and transcript search.

Before your first use of a command in a session, run `kit skill CMD` (`kit skill shot`,
`kit skill pr`): its sheet lists every subcommand and flag, the `kit.toml` keys it reads and
the mistakes agents make. `kit skill steps` is the grammar of `kit shot --steps` files. Only
the commands below exist; read the sheet instead of guessing a name, and don't hide kit's
errors with `2>/dev/null`.

## Conventions

- One operation is one command with flags and paths, no shell. It waits inside itself, bounded by `--timeout`, so you need no `sleep`.
- Output is one line per result (path, width×height, bytes, warnings); `--json` prints the same as JSON. `--field PATH` (repeatable, on every command) prints only those fields as text, a string raw: `kit pr show 128 --field body`, `--field head.sha`, `--field '[].url'`, `--field 'checks[0].name'`; with several, `PATH: value` lines. With several fields or a `[]` a string prints as a JSON string. A path that reaches nothing exits 1 with the keys there, after the command has done its work; a malformed one exits 2. Use it instead of `--json | python3 -c`.
- Exit codes: 0 done, 1 a check found problems, 2 bad arguments (an error about the flags ends with `see kit skill CMD`), 3 a missing tool (`kit doctor` says which).
- Results go to `--out`, else `$CLAUDE_JOB_DIR/tmp/kit/`, else the project's `runtime/kit/` when git ignores `runtime/`, else the system temporary directory. An existing `--out F` is refused with exit 2 and the message names the next free file (`home-2.log`): rerun with that. Only `kit replace`, `kit init` and `kit task sync` write tracked files.
- The project is found from the current directory, or from `--project DIR|NAME`: a value that is no directory is a project name, a folder of `~/dev` or `~/Documents/Codex`, so `kit --project toolkit task ls` works from anywhere (an unknown name exits 2 with the closest names). Its settings live in `kit.toml` at its root.
- `kit COMMAND --help` explains every flag, `kit --version` names the build.

When a command falls a little short, use its hatch instead of a scratch script (a `js` step or
`on-open`, `[page] init` and `setup`, `--wait-js`, `[site] script`, a `route` step's
`body-file`, a `kit test` stage, `kit run`, `kit wait --until`) and file what it covered with
`kit issue file --repo toolkit --title TEXT --body TEXT`.

## Pages and images

- `kit shot URL|FILE|host:port`: screenshots that wait for the page, at `--width 1440,390`, `--scheme light,dark`, `--full`, `--selector CSS`; `--look` and `--sheet` for reading, `--serve` on the dev server, `--steps FILE` for scenarios, `--pages --compare REF` for a visual diff.
- `kit probe URL|FILE`: overflow, clipped text, wrapping buttons and orphans per width; `--contrast`, `--ax`, `--cls`, `--crops`.
- `kit img info|crop|zoom|slice|diff|convert|sheet|stats|level FILE...`: image operations without Pillow or ImageMagick.
- `kit gallery DIR|FILES...`: one page of options for the owner to pick from.
- `kit render TEMPLATE.html|.svg`: link previews, email images, cards and icon sets (`--preset`, `--param K=V`, `--batch`).
- `kit site check|status`: every page of a site checked for status, errors, overflow and text (`--serve`, `--live https://SITE`); the final status of URLs.

## Video

- `kit film render|stills|check|sound|look|music|probe|web`: an MP4 of an HTML scene, its frames and soundtrack; frames, probes and web encodes of a video.

## Local runs

- `kit dev start|stop|ls|serve`: the project's dev server on a free port per worktree.
- `kit wait --url|--port|--file|--pid|--gone|--changed|--ref|--until`: a bounded wait instead of `sleep` and retry loops.
- `kit port`: a leased free port; `kit slots`: load and the holders of kit's slots.
- `kit test --changed|--all|--rerun-failed`: the `[test.NAME]` stages a change touches, one line per stage.
- `kit run -- PROGRAM ARGS...`: a long build or test, its output in a log, head and tail printed.
- `kit replace PATH... --old TEXT --new TEXT`: all-or-nothing replacement instead of `sed -i`; also `--old-file`/`--new-file`, `--from`/`--until`/`--through` for a span, `--regex`, `--pairs F.toml`, `--section`.
- `kit docs show|find|toc|for|check`: Markdown doc sections by ref, heading or search.
- `kit json FILE|-|REV:PATH [PATH...]`: values of JSON and TOML by path (`items[].id`), `--shape`, `--keys-diff A B`, instead of `python3 -c 'import json…'`.
- `kit db query --sql SQL`: read-only SQL through psql, locally, in a container or on a host.
- `kit db scratch start|sql|ls|stop`: a throwaway PostgreSQL in docker per worktree, instead of `docker run postgres` and `pg_isready` loops.
- `kit init NAME`: a new project with a Gitea origin.
- `kit doctor`: the programs, project and output directory kit finds.
- `kit skill [NAME]`: this text, or a command's sheet.

## Gitea and tasks

- `kit pr open|update|show|ls|comment|close|merge`: pull requests of the repository in origin.
- `kit issue ls|show|comment|edit|close|new|file`: issues; `file` for a bug outside the task.
- `kit task start|sync|candidate|land`: task worktrees in `.claude/worktrees/NAME`.

## Servers and transcripts

- `kit ssh run|read|put|diff ALIAS`: scripts, reads and copies on a host over ssh.
- `kit deploy [rollback|unlock|list]`: releases on the `[deploy]` host; only the owner deploys.
- `kit sessions grep|show|cmds|scripts|gaps|cost`: search Claude Code and Codex transcripts and their token usage.

Names agents guess that do not exist: `pr list` and `pr view` (`kit pr ls`, `kit pr show`),
`issue view` (`kit issue show`), `docs search` (`kit docs find`), `dev list` (`kit dev ls`),
`kit steps` (`kit skill steps`).
