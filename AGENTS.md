# kit — project rules

`kit` is a shared development CLI written in Rust. It replaces the scripts that Claude and Codex
agents write again in every project: screenshots, layout probes, image operations, galleries of
options, asset and video rendering, Gitea pull requests and issues, task worktrees, project
bootstrap, dev servers and waits, site checks, build and test output, test selection, text
replacement, remote scripts and deploys, database reads and transcript search. Codex and
Claude Code both read this file on top of their global instructions. The command specification
is [docs/commands.md](docs/commands.md).

## Purpose

`kit` exists to cut what agents spend of the owner's subscription limits. A tool agents call is
written, debugged and tested once, so an agent spends one command and a few lines of output where
it used to write, run and fix a scratch script every time. It also makes development, tests and
deploys faster: waits, retries, cleanup and the choice of what to run happen inside `kit`, not in
agent turns. And it gives better results: a script written on the spot misses the edge cases a
maintained tool has already met and fixed. Judge each feature by these three: fewer agent
commands and tokens, less time and machine load, fewer wrong results.

`kit` stays flexible. When an agent needs a little more than a command does, it fills the gap
inside `kit` through a hatch the command already has: a `js` step or a JavaScript expression in a
page, a command in a `kit test` stage, a program under `kit run`. It doesn't leave for a scratch
script that redoes the waits, output and cleanup `kit` already does. Give a new command such a
hatch where agents' needs vary (a hook for a script, an expression, a command), and keep it one
binary with no plugin system: what a hatch had to cover goes to
`kit issue file --repo toolkit`, so the next version covers it.

## Owner's decisions

- Development tooling only, no shared product code.
- Gitea commands live in `kit`, not in box.
- `kit` runs on box (Linux x86_64) and on the owner's Mac.
- Rust: one binary, light and fast.
- Box works on its own: the owner drives it from the Telegram Mini App with the Mac switched off,
  so no feature on box may need the Mac, reach it or wait for it (2026-10-30).
- Browser engines: Chromium by default, and WebKit. No Safari, which runs only on Apple systems,
  and no Firefox (2026-10-30).

## Why

A study of ~5,900 transcripts from box and the Mac, about 260,000 agent commands (October 2026):

- **Browser scripts.** Agents wrote ~890 one-off scripts (box 460, Mac 428): screenshots,
  slicing, measurements, comparisons. The committed `scripts/shot.mjs` in appdock and vaultly
  ran ~1,900 times.
- **Playwright imports.** On box 219 scratch scripts imported Playwright by an absolute path
  into another project's `node_modules`, 133 more through `createRequire`: a script in a
  temporary directory has no other way to import it.
- **Mac tools.** The Mac has no Pillow (155 errors) and no `timeout` (51); zsh failed 120 times
  on an unmatched glob. ffmpeg failed 28 times on `-vsync` and 22 times on `drawtext`.
- **Worktree isolation.** 62% of failed commands on box (~2,070 of 3,336) were its refusals of
  heredocs, `cd`, `git -C` and values computed on the fly.
- **Gitea.** About 3,200 `tea api` calls, each with `--login selfhost --repo unknown/<repo>`. PR
  text in `pr-body.md` was written from scratch ~175 times, and agents wrote about 50 scratch
  scripts such as `pr-open`, `merge_pr.sh` and `issue_edit.py`.
- **Video.** The "HTML scene → MP4" pipeline was written four times in ten days (ratecard,
  folio, Sundial, polyshop). ffmpeg ran ~1,800 times, and more than half of the calls
  extracted frames to look at.
- **The owner's requests:** options to choose from (~40 times), videos (~31), running only the
  affected tests (8), starting a project locally and opening it (~11), removing dashes (~11).

A second count on 2026-10-29, by regex over the transcripts of both machines (Mac 3,873 Claude
and Codex files, box 2,191; 261,000 shell commands), gives orders of magnitude. About 4,000
commands in ~500 sessions read transcripts, ~1,300 of them inline Python that writes a parser
again. Agents wrote about bugs outside their task in ~78 sessions and filed an issue in 26. ssh
with a remote command ran ~4,300 times on the Mac and ~1,200 on box, mostly to read logs and
files (`grep`, `head`, `tail`, `journalctl`, `docker logs`, `docker ps`), and Mac agents wrote
their own `remote-read`, `run-remote` and `remote` (326 runs). acme-dashboard's `capture-app.sh`
(98 runs) starts Studio, shoots a set of screens and stops the server with `pkill -f`;
`compare.mjs` ran ~230 times, scratch `compare` and `cmp` scripts ~100 more. `sed -i` and
`perl -i` appear in ~8,900 commands (Mac 4,694, box 4,236), ~270 scratch scripts have `edit` in
their name (`edit_dockerfiles.py`, `edit_compose.py`, `replace_section.py`; `replace-lines` ran
31 times), and box's worktree isolation refused `sed` with a computed value 76 times.

## Design rules

1. **One operation is one plain command:** flags and file paths, no heredocs, `cd`, pipes or
   substitutions. Multi-step flows (`pr open`, `task land`, `film render`) run inside `kit`.
2. **`kit` finds its context.** The project or worktree root comes from the current directory,
   `--project DIR` covers the exceptions: the nearest `kit.toml` below the git toplevel that git
   does not ignore defines the project, else the toplevel does. What belongs to the repository
   (Gitea, task worktrees, tree state, transcripts) uses `Project::repo_root()`, the toplevel.
   The Gitea slug comes from `git remote get-url origin`.
3. **Waiting happens inside the command**, bounded by `--timeout`. Agents need no `sleep`, which
   the harness blocks.
4. **Short output.** One line per result: path, width×height, bytes, warnings. `--json` prints
   the same as structured data. Exit codes:
   - 0: success;
   - 1: a check found problems;
   - 2: bad arguments;
   - 3: missing environment (browser, ffmpeg, tea).
5. **Reads and writes are separate subcommands.** Reading commands (`shot`, `probe`, `img`,
   `pr show`, `issue show`, `ssh run` without `--write`, `ssh read` in every mode, `--ls`,
   `--status`, `--disk`, `--ps` and `--grep` included, `ssh diff`, `task sync --check`,
   `sessions grep`, `cmds`, `scripts` and `show`, `slots`, `db query`) must fall unambiguously
   under the auto-mode rule "Read-Only Inspection". On a production host the box rules still
   decide which reads need the owner's go-ahead (`ssh read --ps` and `--grep`, `db query --host`).
6. **Results** go to `--out`. The default is:
   - `$CLAUDE_JOB_DIR/tmp/kit/` when the variable is set;
   - otherwise the project's `runtime/kit/` when `runtime/` is in `.gitignore` (so in box,
     acme-dashboard, folio, polyshop, Sundial, ratecard, acme-mascot);
   - otherwise the system temporary directory.

   Without an explicit `--out`, `kit` never writes into files under git. The exception is
   `kit replace`, which edits the files its PATHs name.
7. **Images inside the binary:** the `image` crate, `resvg` for SVG. Pillow, ImageMagick, sharp
   and `sips` are not needed.
8. **The only external dependencies are two browser engines and ffmpeg**, besides git, tea
   and ssh, and psql or docker for `kit db query`. Chromium is the default engine and WebKit
   the second; Safari and Firefox stay out (the owner's decision of 2026-10-30: Safari runs
   only on Apple systems, and box works without the Mac).
   - Chromium is driven over CDP with `chromiumoxide` 0.9.1 and shared per machine (Plan step
     2). The binary is looked up in order: `KIT_CHROMIUM`; the Playwright cache, on Linux
     `~/.cache/ms-playwright/chromium_headless_shell-*` (box has 1243 and 1248), on the Mac
     `~/Library/Caches/ms-playwright/`; the system Chrome.
   - WebKit is Playwright's build, driven over its inspector pipe (JSON messages ending in a NUL
     byte on fds 3 and 4). The Mac build has no debugging port, so every call starts its own
     WebKit and stops it; there is no keeper. The build is looked up in order: `KIT_WEBKIT`
     (the build's `pw_run.sh`); the newest complete `webkit-*` in the Playwright cache (box
     has 2359, the Mac 2336).

   Both caches honour `PLAYWRIGHT_BROWSERS_PATH`. `kit doctor` reports what it found and what
   is missing; a missing WebKit is optional there, and a command that needs it exits 3.
9. **The box proxy.** All traffic goes through `HTTPS_PROXY`. Chromium did not pick it up by
   itself (36 scripts set the proxy by hand), so `kit` passes `--proxy-server` from the
   variable, and Chromium bypasses localhost on its own. WebKit gets `--proxy` and, on Linux,
   an `--ignore-host` for each `NO_PROXY` entry and for localhost, 127.0.0.1 and ::1, which it
   does not bypass by itself. The HTTP client (`reqwest`) reads the proxy variables and
   `NO_PROXY`. Never unset the proxy variables: that is a box rule.
10. **Processes.** Each one starts in its own process group, with a pidfile in `kit`'s state
    directory (`$XDG_STATE_HOME/kit` or `~/.local/state/kit`). Stop a process by its group,
    never with `pkill -f`: it killed the agent's shell ~100 times (exit 143/144). WebKit is the
    exception to the pidfile: it lives only as long as the call that started it, which closes
    it and then kills its group. A kit killed with SIGKILL closes the inspector pipe, and the
    pipe's end makes WebKit's whole group exit.
11. **Ports.** A free port is taken under a file lock, because the standard ports (4321, 4329,
    4173, 3100) collide between worktrees. The model is `free_port()`, `reserve_ports()` and
    the flock slots in `~/dev/acme-dashboard/scripts/verify.py`.
12. **Machine slots on flock** guard heavy work: the browser, video rendering, tests. Today they
    are written three times: in `verify.py`, in box's `suite.sh` and in acme-mascot's
    `blender.sh`.
13. **Project settings** live in `kit.toml` at the project root:
    - the dev server command and the path that shows it is ready, and more named servers;
    - widths and pages;
    - the cookie consent, localStorage items, cookies, reduced motion, the clock, time zone and
      locale, an init script, setup pages and requests, selectors to hide;
    - the branch prefix, sparse patterns, bootstrap commands, worktrees directory, base branch;
    - the site check's forbidden words and other settings, test stages;
    - the deploy host, the database `kit db query` reads, the project's own locks for
      `kit slots`.

    Without the file `kit` runs on defaults.
14. **Don't duplicate box.** Box already has `show` (opens a file, port or URL for the owner),
    `ask-codex`, `box-hygiene` (cleanup of merged worktrees) and `claude-project-info` (the
    slug from origin).

## Plan

Each PR is up to ~500 lines and delivers a working step.

1. Setup and visual commands.
   - The first commit in `main`: this file, `docs/commands.md`, `.gitignore`.
   - The `owner/toolkit` repository in Gitea, `toolkit` in
     `~/.local/share/claude-launchers/projects`.
   - Then branches and PRs: the skeleton (cargo, `kit.toml`, root lookup, output, `kit doctor`)
     and `kit shot`; then `kit img`; then `kit probe` and `kit gallery`.
   - Acceptance: `kit shot` images match `shot.mjs` images on appdock and vaultly pages (1440
     and 390, `--full`), compared with `kit img diff`.
   - Install: on box `cargo install --path .` (`~/.cargo/bin` is on PATH), on the Mac
     `CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install --locked --git
     ssh://git@gitea.example.com:2222/owner/toolkit.git --branch main kit` (needs rustup). Cargo's
     own git client finds no ssh key for Gitea there, so the fetch goes through the git CLI.
2. One shared browser per machine: one Chromium, a separate context per call, a tab limit,
   shutdown after idling. Measure memory before and after.
3. `kit pr`, `kit issue`, `kit task`, and a box PR with auto-mode rules for `kit`: the rules
   "Solo Gitea Merges", "Read-Only Inspection" and "Finished Branch Cleanup" in
   `~/dev/box/setup/files/claude/settings.json` are written for `tea` and `git`.
4. `kit dev`, `kit wait`.
5. `kit film`, `kit render`.
6. `kit site check`.
7. `kit ssh run`, `kit deploy`. `kit ssh run` is a PR of its own and waits for neither
   `kit deploy` nor `kit film`.
8. `kit test --changed`.
9. `kit sessions`: `grep`, `cmds` and `scripts` over the transcripts.
10. `kit issue file`, after step 3.
11. `kit shot --pages` with `kit img diff` of two folders; `--serve` after step 4 and the
    `kit shot` flags.
12. `kit replace`.

The owner chose steps 13 to 19 on 2026-10-30 from a study of the agent transcripts of the last 30
days; they close the open issues of that day (#40, #73, #75, #78, #83, #89, #93, #94).

13. `kit run`: a build or test program with its whole output in a log and the errors of the cut
    middle printed, sharing the output handling with `kit ssh run` and `kit test`.
14. Task branches: `kit task sync` and `sync --check`, `kit task land --drop`,
    `kit task start --from REF`.
15. The page layer: `--clock` and `--timezone` (#94), the `route` step, and `--engine webkit` on
    `kit shot`, `kit probe` and `kit site check`. The three are planned together, so the clock
    and the routes are written once for both engines.
16. `kit ssh read` modes: `--ls`, `--status`, `--disk`, `--ps`, and `--grep` over a directory.
17. Small fixes: `kit film look URL` (#73), `kit pr show --body`, `[[step]]` in steps files,
    `kit wait --changed`, `--quiet` and `--ref`.
18. The review follow-ups of #40 and #93, and the bugs #75, #83 and #89.
19. The gaps of #78, except `kit fetch --static` (the owner declined it on 2026-10-30) and
    Firefox.

After step 1:

- a `kit` skill in agent-config that triggers on screenshots, layout and images, and later on
  PRs and merges;
- a line in the global CLAUDE.md: "for screenshots, layout and images call `kit`, don't write
  your own scripts". It names only the commands that exist (the owner's choice on 2026-10-29);
  PRs and dev servers join it with steps 3 and 4;
- old scripts in projects are replaced with `kit` calls in separate PRs in those projects.

## Adoption check

The baseline counts kit's use and the manual work it replaces over 2026-10-15 to 2026-10-29,
taken on 2026-10-29 before the global rules, the kit skill and the projects' `kit.toml` sent
agents to kit. It leaves out the toolkit project, whose own development was nearly all of kit's
use then (864 of box's 889 kit calls).

Repeat it on 2026-11-12 or later on the Mac and on box, with `--since 14d` and `--all`, since
`kit sessions` reads only the current project's transcripts by default:

- a `kit sessions cmds --match REGEX --since 14d --all --json` row is the sum of `count` over
  the `days` whose `project` is not `toolkit`;
- a script row is the `files` of the names in `kit sessions scripts --since 14d --all --json`
  that have a word (split at `-`, `_` and `.`) of the group, minus the same for
  `--project toolkit` (without `--all`).

Rows as `REGEX` or script group: Mac, box.

- kit, every command, `(^|/)kit [a-z]`: 5, 24.
- `(^|/)kit (shot|probe|img|gallery)( |$)`: 5, 16.
- `(^|/)kit (pr|issue|task)( |$)`: 0, 8.
- `(^|/)kit (dev|wait|test)( |$)`, `(^|/)kit (film|render|site)( |$)`, `(^|/)kit (ssh|deploy)( |$)`,
  `(^|/)kit replace( |$)` and `(^|/)kit sessions( |$)`: 0 each on both machines.
- `^tea api`: 637, 3,158.
- `^tea (pulls|pr|issues|issue|comment)`: 137, 277.
- `^git worktree (add|remove)`: 234, 597.
- `^(sed -i|perl -[a-z]*i)`: 352, 2,156.
- `^sleep`: 169, 937.
- `^pkill`: 32, 137.
- `^ssh `: 2,990, 1,291 (the Mac's includes its sessions on box).
- `^(ffmpeg|ffprobe) `: 61, 212.
- `^(convert|magick|sips) `: 38, 1,026.
- Visual scratch scripts (shot, shots, screenshot, capture, probe, measure, overflow, split,
  crop, slice, zoom, sheet, grid, compare, diff, cmp): 29, 563.
- Gitea scratch scripts (pr, pull, issue, issues, merge, tea, gitea, comment, body): 4, 119.
- Edit scratch scripts (edit, replace, patch, rewrite): 27, 414.

kit's rows should grow and the manual rows shrink. Box has about four times the Mac's shell
calls (109,603 against 27,200 in the window), so compare each machine with itself.

## Process

- `kit` is infrastructure: run the `code-review` skill at `high` before a merge, at `xhigh` for
  `kit deploy`.
- Tests cover only the commands that merge, delete, deploy or overwrite files: the full-SHA
  check, the deletions in `task land` (and `--drop`), the merge of `task sync`, the switch and
  the rollback in `deploy`, and replace's all or nothing.
- Only the owner runs `kit deploy`.
- Try a branch with `target/debug/kit`. `cargo install --path .` replaces the `kit` every
  session on box uses, so run it from `main` after the merge.

## Code

- Rust 2024. Before a commit: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`.
- `src/main.rs` holds the CLI, and each command has its own module. `project.rs` finds the
  project, `kit.toml` and the output directories; `tools.rs` finds the external programs;
  `output.rs` owns the exit codes and printing.
- Errors: `output::usage` exits with 2 (bad arguments, or a file or setting they name),
  `output::missing` with 3 (a program is missing). Any other error exits with 1, and so does a
  check that found problems, after it prints its results.
- Code runs on Linux and macOS only, so `std::os::unix` is fine; Mac paths sit behind
  `cfg!(target_os = "macos")`.
