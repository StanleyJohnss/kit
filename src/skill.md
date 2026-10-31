# kit

`kit` is the shared development CLI on box and the Mac. Each operation is one command with
flags and paths; it waits inside itself (`--timeout`) and prints one line per result, or
`--json`. Exit codes: 0 done, 1 a check found problems, 2 bad arguments, 3 a missing tool.
Results go to `$CLAUDE_JOB_DIR/tmp/kit/`, else the project's `runtime/kit/` when `runtime/` is
ignored, else the system temporary directory; `--out` puts them elsewhere. Project settings
live in `kit.toml`; `--project DIR` finds the project from DIR. `kit COMMAND --help` explains
every flag, `kit --version` names the build. When a case needs a little more than a command
does, fill the gap through its hatch instead of a scratch script: a `js` step or `on-open` in a
steps file, `[page] init` and `setup`, `--wait-js`, `[site] script`, a `route` step's
`body-file`, a `kit test` stage, `kit run`, `kit wait --until`. File what the hatch had to
cover with `kit issue file --repo toolkit --title TEXT --body TEXT`.

## Pages and images

- `kit shot URL|FILE|host:port [--width 1440,390] [--height H] [--dpr N] [--full] [--scheme light,dark] [--mobile] [--selector CSS [--pad PX] [--all [--name-attr ATTR]]] [--clip X,Y,W,H] [--hide CSS] [--css FILE] [--unstick] [--freeze | --freeze-scripts | --at MS] [--slice PX] [--format png|jpeg[:Q]] [--preset NAME] [--reduced-motion]`: screenshots that wait for the network and fonts, set `[page]` consent, storage, cookies and `init` from `kit.toml` before the page's scripts, and warn about overflow and page errors; look at the files it prints.
- `kit shot ... [--look] [--sheet]`: captures sized for your own eyes (DPR 1, strips you see whole), and one labelled sheet of every width and scheme; read these instead of full-size captures.
- `kit shot /path --serve[=NAME]`: the same on the worktree's dev server, started and stopped by kit.
- `kit shot --pages [--base URL] [--max-pages N] --serve --compare REF`: every `[page] pages` path on this worktree and on REF (a temporary worktree and server), with the diff of the pages that changed; exits 1 on differences.
- `--wait-for CSS`, `--wait-js EXPR` and `--settle MS` on `kit shot` and `kit probe`: wait for an element, an expression or quiet time after the fonts.
- `--clock 2026-09-14[T12:00Z]`, `--timezone Europe/Moscow`, `--locale de-DE` and `--reduced-motion` on `kit shot`, `kit probe` and `kit site check`: a fixed `Date`, time zone, locale and reduced motion instead of a script that patches them; `[page]` keys set them for the project, `=false` turns them off.
- `--engine chromium,webkit` on `kit shot`, `kit probe` and `kit site check`: the page in Playwright's WebKit too (its files end in `-webkit`), for layout and CSS questions about Safari; codecs, fonts, safe areas and Low Power Mode need a real device, and the `pinch` step and `probe --ax`/`--cls` run on Chromium only.
- `kit shot URL --steps FILE.toml`: a scenario per width and scheme instead of a Playwright script, as `[[steps]]` or `[[step]]`: actions (`open`, `wait`, `wait-response`, `js`, `click`, `click-text`, `hover`, `fill`+`text`, `press` with combos, `select`+`option`, `check`, `uncheck`, `dispatch`, `swipe`, `drag`, `pinch`, `upload`, `clipboard`, `scroll`, `reload`, `back`, `forward`, `viewport`, `clock`, `frame` on a step for an iframe, `shot = "NAME"`), `route = "GLOB"` with `status`, `body`, `body-file`, `abort` or `delay` to mock, fail or slow requests, and checks (`expect-visible`, `-hidden`, `-text`, `-url`, `-count`, `-focus`, `-attr`, `-value`, `-clipboard`) that print OK or FAIL and exit 1 on a FAIL; a file without `shot` steps writes no images. kit follows every navigation: a step that acted owns it, a step cut short before it acted runs again on the new page, and `on-open` runs once on each page where it stops; a dev server's reload shows up as a later FAIL naming that navigation, so before a `shot` of a new page wait for it with `wait = "CSS"` or `expect-url`.
- `kit probe URL|FILE [--width 360,390,768,1024,1440] [--height H] [--mobile] [--select CSS --style P,...] [--contrast CSS] [--ax | --ax-root CSS] [--cls] [--serve] [--crops]`: overflow, clipped text, wrapping buttons, ellipses and orphan words, with `--crops` a small image of each finding; text contrast, the accessibility tree and layout shift on request; exits 1 on problems.
- `kit img info FILE...`: width×height and size, for PNG, JPEG, WebP and SVG.
- `kit img crop FILE... --box X,Y,W,H | --frac X,Y,W,H [--sheet]`: a box out of images.
- `kit img zoom FILE... --scale N | --width W [--filter nearest|smooth] [--bg COLOR]`: enlarge icons pixel by pixel, scale others smoothly.
- `kit img slice FILE... --height 2400 [--overlap N] [--scale 0.5]`: tall captures into strips you can read.
- `kit img diff A B | DIR_A DIR_B [--threshold 24]`: where two images or two folders differ, with a sheet of the changed pairs; exits 1 on differences.
- `kit img convert FILE... --format png|jpeg[:Q]|webp [--width W,...] [--bg COLOR] [--fresh]`: another format or widths; `--fresh` keeps a result newer than its input.
- `kit img sheet FILE... [--cols N] [--width W] [--labels A,B] [--dark]`: a labelled grid, such as before and after or light and dark.
- `kit img stats FILE... [--at X,Y] [--alpha N | --bg COLOR] [--colors N]`: content box, coverage, mean luma, main colours and pixels; `kit img level FILE... --mean-luma L [--toward COLOR] [--width W]`: brings a set of images to one brightness.
- `kit gallery DIR|FILES... [--title TEXT] [--meta FILE] [--css FILE]`: one page of options A, B, C for the owner to pick from; open it with `show PATH` on box, `open PATH` on the Mac.
- `kit render TEMPLATE.html|.svg [--preset og|email|card|icons] [--param K=V]... [--batch JSON] [--selector CSS] [--width W] [--height H] [--dpr N] [--scheme light,dark] [--format png|png8|jpeg|webp[:Q]] [--max-kb KB] [--sizes 16,32,180] [--bg COLOR] [--pad RATIO]`: link previews, email images, cards and icon sets, the last three flags for icons.
- `kit site check [localhost:PORT | URL | --serve] [--width W,...] [--page PATH]... [--max-pages N] [--live https://SITE [--resolve HOST:IP] [--cacert PEM] [--header 'NAME: VALUE']]`: every page at `[site] widths` (1440, 390 and 360 by default) for status, errors, overflow, dashes, forbidden words, duplicates, anchors, axe and the project's `[site] script`; `--live` checks redirects, TLS, robots.txt, the sitemap, noindex and Open Graph images.
- `kit site status URL... [--expect 200,410] [--resolve HOST:IP] [--method GET|HEAD] [--cacert PEM] [--header 'NAME: VALUE']`: final status after redirects, time, certificate and IP of each URL, instead of a `curl` loop.

## Video

- `kit film render FILM [--out F.mp4] [--music F | --no-music] [--jobs N] [--fps N] [--crf N]`: an H.264 MP4 of an HTML scene with its soundtrack; run `kit film check FILM --pure T,...` before `--jobs` draws frames side by side.
- `kit film render`, `stills`, `check` and `sound` take `--param K=V`, `--no-captions`, `--scale N`, and `--seek EXPR`, `--stage CSS` and `--duration EXPR` for a scene without kit's conventions.
- `kit film stills FILM --at T,... | --every S [--sheet]`: frames of the scene without rendering the video.
- `kit film sound FILM [--out F.m4a | --measure] [--music F | --no-music]`: the soundtrack alone, or its loudness and true peak.
- `kit film look MP4|URL --at T,... | --every S [--crop X,Y,W,H] [--zoom F] [--sheet]`: frames of a video file or URL, instead of ffmpeg frame extraction.
- `kit film music FILE... [--near S]`: tempo, drop and beat offset of a track, for a film's music settings.
- `kit film probe MP4 [--sources PATH,...]`: size, fps, codecs, loudness, black and frozen spans, and whether a source is newer.
- `kit film web MP4 --profile 16x9|9x16|clip | --size WxH [--crf N] [--poster T [--poster-out F]]`: an encode for a site.

## Local runs

- `kit init NAME [--public] [--dir DIR]`: a new project: `~/dev/NAME`, a private Gitea repository as origin, a first commit and its launchers line.
- `kit dev start [NAME] [--open]`: the `[dev]` server of `kit.toml` on a free port, ready when it prints the URL; a second start reuses it. `kit dev serve DIR --port {port}` as `[dev] command` serves a static folder.
- `kit dev stop [NAME]`: stops its process group; never use `pkill -f`.
- `kit dev ls [--all]`: the dev servers of every worktree, with `--all` every loopback listener too.
- `kit port [--hold S]`: a leased free loopback port for a server kit does not start; `kit port --release PORT` ends the lease.
- `kit slots`: load, memory, and who holds kit's slots and the project's locks, to tell a wait for a slot from a hang.
- `kit wait --url URL [--status N] | --port P | --file F [--nonempty] [--contains TEXT]... [--match REGEX]... [--quiet S] [--tail N] | --pid N | --gone REGEX | --changed PATH | --ref REF | --until -- PROGRAM ARGS [--host ALIAS]`: instead of `sleep`, `curl` retries and `until grep` loops; with several markers the first one found ends the wait; `--ref origin/NAME` waits for a push, `--until` for a program to exit 0, `--host` checks on a server.
- `kit test --changed [--base REF] | --all | --rerun-failed | --profile P [--jobs N] [--keep-going] [--on ALIAS]`: the `[test.NAME]` stages the change touches, one line and a log per stage, with `--on` on a host in a temporary copy of HEAD; each run is recorded against the commit for `kit pr open --checks` and `kit pr merge`.
- `kit run [--timeout S] [--lines N] -- PROGRAM ARGS...`: a long build or test run with its whole output in a log and only the first and last lines printed, instead of `| tail` or `| head` (no shell runs it).
- `kit db query --sql SQL | --file F [--container C | --host ALIAS [--os-user U]] [--database D] [--user ROLE] [--lines N]`: read-only SQL through psql, locally, in a container or on a host, as `pg_read_all_data`, output saved and its head and tail printed; on production only with the owner's go-ahead for that call.
- `kit replace PATH... (--old TEXT | --old-file F) (--new TEXT | --new-file F) [--regex] [--count N]`: all-or-nothing text replacement instead of `sed -i` or an edit script; repeat the pair for several edits in order (`--count` per pair), or `kit replace PATH... --pairs F.toml` (`[[pair]]` old, new, count, regex).
- `kit replace DOC.md --section '## Heading' --new-file F`: a Markdown section, heading included.
- `kit doctor`: the browsers, ffmpeg, tea, git, psql and docker kit finds, the project and the output directory.
- `kit skill`: this text, from the kit that runs it.

## Gitea and tasks

Gitea commands take the repository from origin and go through tea, with no `--login` or `--repo`.

- `kit pr open --body-file F [--base main] [--title T] [--checks] [--template]`: pushes the branch and opens its PR, or updates the open one; prints the number, URL and head SHA; `--checks` writes the `kit test` results on HEAD into its "## Checks" section.
- `kit pr update N --title T | --body-file F [--template] | --replace OLD NEW | --base B | --checks | --from-base`: edits guarded by `content_version`; `--from-base` merges the base into the branch on the server, leaving an unchecked head.
- `kit pr show [N] [--body] [--comments]`: open or merged, mergeable or the conflicting files, head and base SHAs, URL; without N the current branch's PR.
- `kit pr ls [--state open|closed|all]`: PRs, newest first, one line each.
- `kit pr comment N --body-file F [--edit ID]`: a PR comment, or your comment ID rewritten.
- `kit pr close N [--comment F]`: closes a PR unmerged.
- `kit pr merge N --head FULLSHA [--wait] [--update]`: FULLSHA is the 40-character head your own checks ran on, never one read back from the server; it warns, and merges anyway, unless `kit test` runs on it with a clean tree passed each `--all` stage whose paths the diff touches (every one after a change to its kit.toml, those without paths or with `paths = []` always), and its needs.
- `kit issue ls [--state S] [--label L] [--query TEXT]`: issues, newest first, one line each.
- `kit issue show N [--comments]`: state, title, URL, body and comments.
- `kit issue comment N --body-file F [--edit ID]`: a comment, or your comment ID rewritten.
- `kit issue edit N --replace OLD NEW | --tick TEXT`: one change to the body, or a checklist item ticked.
- `kit issue close N [--comment F]`: closes, after a comment.
- `kit issue new --title T --body-file F`: a new issue.
- `kit issue file --title T --body TEXT | --body-file F [--repo NAME] [--label L] [--to N | --new] [--last ID]`: a bug found outside the task, unless similar open issues exist; adds kit's build and host for toolkit. `kit issue file --last` prints your last three failed kit calls with their IDs and files nothing; `--last ID` adds one.
- `kit task start NAME [--from REF] [--sparse PATTERN]`: the worktree `.claude/worktrees/NAME` on a new branch from origin's default branch, or REF, with `[task]` bootstrap.
- `kit task sync [NAME]`: merges origin's default branch into the task's branch; `kit task sync --check [BRANCH...] [--onto REF]` only says whether each merges cleanly, instead of `git merge-tree` by hand.
- `kit task candidate [NAME] [--onto REF]`: HEAD merged with origin's default branch, or REF, in a detached worktree, to test what the PR would merge before merging it.
- `kit task land NAME [--drop]`: after the PR merged, from outside the worktree, deletes the branches, the worktree and `runtime/NAME/` where safe; `kept` lines say why not. `--drop` closes the PR and deletes the work unmerged: only after the owner chose to drop that work.

## Servers and transcripts

- `kit ssh run ALIAS [--dir DIR] [--write] [--sudo] [--timeout 60] [--lines 80] SCRIPT | -- PROGRAM ARGS...`: a local bash or Python script, or a program with each ARG quoted by kit, on a host, output saved and its head and tail printed; pass `--write` whenever it changes the host, `--sudo` to run it as root through `sudo -n`.
- `kit ssh read ALIAS --unit U [--user] | --status U... | --container C | --file PATH | --ls PATH [--depth N] | --disk[=PATH] | --ps | --containers [--since 2h] [--until TIME] [--grep RE [-i | --ignore-case]] [--lines N]`: a journal, unit states, a docker log, a file (with `--grep` every file under a directory), a listing, disks and memory, processes or containers on a host, read only, with kit doing the quoting; instead of `ssh HOST journalctl ... | grep | tail`, `ls`, `df`, `du`, `ps` or `docker ps`.
- `kit ssh put ALIAS LOCAL... REMOTE [--mode 0644] [--sudo]`: copies files to a host, each replaced whole, instead of `scp`; it is a write.
- `kit ssh diff ALIAS REMOTE [REF:]LOCAL [--lines N]`: which files on a host differ from the working tree or a commit, read only.
- `kit deploy`: publishes HEAD to `[deploy]` in `kit.toml` as a release; the host switches `current`, runs `after` and keeps the release only when kit's health check confirms it, otherwise switches back and lets the lock go by itself, even when kit dies; only the owner runs it.
- `kit deploy rollback [RELEASE]`: the same switch back to an older release; only the owner runs it.
- `kit deploy unlock`: removes the lock left by a deploy stopped before its switch, or by a switch that ended without a result; it refuses while a switch still runs.
- `kit deploy list`: the releases on the host and the live one.
- `kit sessions grep TEXT [--since 14d] [--project NAME | --all] [--in prompts,replies,commands,output] [--limit N]`: Claude Code and Codex transcript entries that hold TEXT.
- `kit sessions show SESSION [--tail N | --from N|TIME | --entry N] [--in PART] [--subagents]`: one session's entries in order, instead of a JSONL parser.
- `kit sessions cmds [--since 14d] [--project NAME | --all] [--match REGEX] [--limit N]`: shell commands by program, with error share and output size; `--match` counts the commands a pattern matches, per day and project.
- `kit sessions scripts [--since 14d] [--project NAME | --all] [--limit N]`: the scratch scripts agents wrote and their runs.
