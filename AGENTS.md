# kit — project rules

`kit` is a shared development CLI written in Rust. It replaces the scripts agents write again in
every project: screenshots, layout probes, image operations, galleries of options, asset and
video rendering, Gitea pull requests and issues, task worktrees, project bootstrap, dev servers
and waits, site checks, build and test output, test selection, text replacement, doc lookups,
remote scripts and deploys, database reads and transcript search. The command specification is
[docs/commands.md](docs/commands.md).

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

The commands answer a study of ~5,900 transcripts from box and the Mac (about 260,000 agent
commands, October 2026): ~890 one-off browser scripts, ~3,200 `tea api` calls and ~50 Gitea
scratch scripts, ~8,900 `sed -i` and `perl -i` edits and ~270 edit scripts, ~5,500 ssh calls
that mostly read logs and files, ~4,000 commands that read transcripts, the "HTML scene → MP4"
pipeline written four times in ten days, box's worktree isolation behind 62% of its failed
commands, and the owner's repeated requests for options to choose from, videos and runs of only
the affected tests. Fresh numbers come from `kit sessions`.

## Owner's decisions

- Development tooling only, no shared product code.
- Gitea commands live in `kit`, not in box.
- `kit` runs on box (Linux x86_64) and on the owner's Mac.
- Rust: one binary, light and fast.
- Box works on its own, with the Mac switched off, so no feature on box may need the Mac,
  reach it or wait for it (2026-10-30).
- Browser engines: Chromium by default, and WebKit. No Safari, which runs only on Apple systems,
  and no Firefox (2026-10-30).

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
5. **Reads and writes are separate subcommands.** Reading commands (`shot` without
   `--save-auth`, `probe`, `img`, `pr show`, `issue show`, `ssh run` without `--write`,
   `ssh read` in every mode, `--ls`, `--status`, `--disk`, `--ps` and `--grep` included,
   `ssh diff`, `ssh get`, `task sync --check`, `sessions grep`, `cmds`, `scripts` and `show`, `slots`,
   `db query`, `docs`, `json`, `code show`, `code find`) must fall unambiguously under the auto-mode rule "Read-Only Inspection". On a production host the
   box rules still decide which reads need the owner's go-ahead (`ssh read --ps` and `--grep`,
   `db query --host`).
6. **Results** go to `--out`. The default is:
   - `$CLAUDE_JOB_DIR/tmp/kit/` when the variable is set;
   - otherwise the project's `runtime/kit/` when `runtime/` is in `.gitignore`;
   - otherwise the system temporary directory.

   Without an explicit `--out`, `kit` never writes into files under git. The exceptions are
   `kit replace`, which edits the files its PATHs name, and the commits of `kit init` and the
   merges of `kit task sync`.
7. **Images inside the binary:** the `image` crate, `resvg` for SVG. Pillow, ImageMagick, sharp
   and `sips` are not needed.
8. **The only external dependencies are two browser engines and ffmpeg**, besides git, tea
   and ssh, psql or docker for `kit db query`, and python3 or sqlite3 on a `--sqlite` host.
   Chromium, the default, is driven over CDP with `chromiumoxide` 0.9.1 and shared per machine.
   WebKit is Playwright's build, driven over its inspector pipe (JSON messages ending in NUL on
   fds 3 and 4); the Mac build has no debugging port, so each call starts and stops its own
   WebKit, with no keeper. Where kit finds each engine is in docs/commands.md ("Common flags
   and files"). `kit doctor` reports what it found and what is missing (WebKit is optional),
   and a command that needs a missing engine exits 3.
9. **The box proxy.** All traffic goes through `HTTPS_PROXY`. Chromium does not pick it up by
   itself, so `kit` passes `--proxy-server` from the variable, and Chromium bypasses localhost
   on its own. WebKit gets `--proxy` and, on Linux, an `--ignore-host` for each `NO_PROXY` entry
   and for localhost, 127.0.0.1 and ::1, which it does not bypass by itself. The HTTP client
   (`reqwest`) reads the proxy variables and `NO_PROXY`. Never unset the proxy variables: that
   is a box rule.
10. **Processes.** Each one starts in its own process group, with a pidfile in `kit`'s state
    directory (`$XDG_STATE_HOME/kit` or `~/.local/state/kit`). Stop a process by its group,
    never with `pkill -f`: it killed the agent's shell ~100 times (exit 143/144). WebKit is the
    exception to the pidfile: it lives only as long as the call that started it, which closes
    it and then kills its group. A kit killed with SIGKILL closes the inspector pipe, and the
    pipe's end makes WebKit's whole group exit.
11. **Ports.** A free port is taken under a file lock, because the standard ports (4321, 4329,
    4173, 3100) collide between worktrees.
12. **Machine slots on flock** guard heavy work: the browser, video rendering, tests;
    `kit slots` shows who holds them.
13. **Project settings** live in `kit.toml` at the project root: `[page]`, `[shot]`, `[site]`,
    `[dev]`, `[task]`, `[test.NAME]`, `[deploy]`, `[db]`, `[docs]` and `[slots]`,
    described in docs/commands.md. Without the file `kit` runs on defaults. What differs per
    machine lives in `~/.config/kit/config.toml`.
14. **Don't duplicate box.** Box already has `show` (opens a file, port or URL for the owner),
    `ask-codex`, `box-hygiene` (cleanup of merged worktrees) and `claude-project-info` (the
    slug from origin).

## Process

- `kit` is infrastructure: run the `code-review` skill at `high` before a merge, at `xhigh` for
  `kit deploy`.
- Tests cover only the commands that merge, delete, deploy or overwrite files (the full-SHA
  check and stages a merge needs, `task land`'s and `--drop`'s deletions, `task sync`'s merge,
  `deploy`'s switch and rollback, replace's all or nothing), the secrets `issue file --last`
  masks and `--auth` keeps from output and git, the sheets' CLI coverage.
- Only the owner runs `kit deploy`.
- Text for outside readers (README.md, docs/install.md) follows docs/copy.md.
- Try a branch with `target/debug/kit`. Install from `main` after the merge: on box
  `cargo install --locked --path .` (`~/.cargo/bin` is on PATH), which replaces the `kit`
  every session there uses; on the Mac `CARGO_NET_GIT_FETCH_WITH_CLI=true cargo install
  --locked --git ORIGIN --branch main kit` (needs rustup; ORIGIN is what
  `git remote get-url origin` prints), since Cargo's own git client finds no ssh key for Gitea there.
- docs/commands.md holds what the commands share and an index of docs/commands/, one file per
  command. A doc stays under 40,000 bytes and this file under 10,000 (`kit test` stage `docs`):
  split a doc by topic rather than raise a limit.
- A new or changed command or flag goes into its sheet, `src/skill/<command>.md`, which
  `kit skill COMMAND` prints, in the PR that makes it, instead of into agent-config;
  `cargo test` fails on a command or flag its sheet lacks.
- The check of kit's adoption against the 2026-10-29 baseline is #234, due on 2026-11-12.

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
