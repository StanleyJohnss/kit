# Installing kit

This page is written for the coding agent that does the install. Run the steps in order. Each
one ends with a check; go on only when it passes. Stop and ask your user where a step says so:
those are changes to their machine or accounts that are theirs to approve.

## 1. Check the machine

```console
$ uname -sm
$ cargo --version
$ git --version
```

- kit runs on Linux x86_64 and on macOS. On another system, stop and say so.
- kit builds from source with a stable Rust toolchain (edition 2024, so Rust 1.85 or newer).
  If `cargo` is missing or older, ask your user before installing or updating Rust with
  rustup: it changes their home directory and shell profile.

## 2. Install the binary

```console
$ cargo install --locked --git https://github.com/StanleyJohnss/kit kit
$ kit --version
kit 0.1.0 (commit SHA)
```

The build takes a few minutes and puts `kit` into `~/.cargo/bin`. Run it in the background
if your harness limits how long a command may run.

- `kit: command not found` after a successful build: `~/.cargo/bin` is not on `PATH`. Tell
  your user which line to add to their shell profile; do not edit the profile yourself.
- The clone is refused: the repository needs credentials that Cargo's own git client does not
  have. Run the same command with `CARGO_NET_GIT_FETCH_WITH_CLI=true` in front, so Cargo uses
  the `git` program and the access it already has.
- To update kit later, run the same install command again.

## 3. See what kit found

```console
$ kit doctor
```

`kit doctor` prints one line per program with its version and path, or what to install, and
exits with 3 when a required one is missing. Nothing has to be installed for kit to start: a
command that needs a missing program exits with 3 and names it. Install only what your user's
work needs, and ask before each install, since these are system packages and downloads:

| Program | Needed by | Install |
|---|---|---|
| Chromium | `shot`, `probe`, `site`, `render`, `film` | the system Chrome is enough; or a Playwright build: `npx playwright install chromium` |
| ffmpeg, ffprobe | `film`, video in `gallery` | `brew install ffmpeg`, `sudo apt install ffmpeg` |
| tea | `pr`, `issue`, `task`, `init` (Gitea only) | `brew install tea`, or a release from gitea.com/gitea/tea; then `tea login add` with the user's Gitea URL and token |
| WebKit (optional) | `--engine webkit` | `npx playwright install webkit` |
| psql or docker (optional) | `db` | the PostgreSQL client, or Docker |

Check: `kit doctor` lists every program your user asked for, and no line they need says
`missing`.

## 4. Teach the agents

kit carries its own manual: `kit skill` prints the overview and `kit skill COMMAND` one
command's sheet. An agent only has to learn that kit exists. Both files below belong to your
user's global agent setup, so tell them what you add.

**Claude Code.** Create `~/.claude/skills/kit/SKILL.md` with this content:

```markdown
---
name: kit
description: Use the kit CLI instead of a scratch script or hand-built Playwright, Pillow, ffmpeg, tea, ssh, psql or sed -i calls, for screenshots, layout and site checks, images, option galleries, video, dev servers and waits, test stages, long build and test output, Gitea PRs, issues and task worktrees, text replacement, doc lookups, scripts, reads and file copies on servers, read-only database queries, deploys and transcript search.
---

Run `kit skill` before your first kit command and follow the text it prints. If kit answers
that `skill` is an unrecognized subcommand, update kit with
`cargo install --locked --git https://github.com/StanleyJohnss/kit kit`, then run it.
```

**Codex.** Add this paragraph to `~/.codex/AGENTS.md`:

```markdown
Use the `kit` CLI instead of a scratch script or hand-built Playwright, Pillow, ffmpeg, tea,
ssh, psql or `sed -i` calls. Run `kit skill` before your first kit command in a session and
follow the text it prints; `kit skill COMMAND` prints one command's sheet.
```

Check: `kit skill` prints the overview, and a new agent session lists the `kit` skill.

## 5. Set up a project (optional)

kit needs no settings. Two things make it more useful in a repository:

- Add `runtime/` to the project's `.gitignore`. kit then writes screenshots, logs and other
  results to `runtime/kit/` in the project instead of the system temporary directory, and
  never into files under git.
- Add a `kit.toml` at the project root when the project has a dev server, test stages or page
  defaults worth recording. `kit skill test` and `kit skill dev` show the keys, and
  [commands.md](commands.md#common-flags-and-files) describes the file.

What differs per machine rather than per project, such as the `tea` login kit should use, goes
into `~/.config/kit/config.toml`; see "Machine settings" in
[commands.md](commands.md#common-flags-and-files).

## 6. Confirm it works

```console
$ kit shot https://example.com
/tmp/kit/index-1440.png 1440x900 82 KB
```

One line with the path of a PNG and its size means the browser, the output directory and the
network path all work. Read the file to see the page. Then report to your user: the kit
version, what `kit doctor` found and what is still missing, the files you created in step 4,
and anything you skipped because it needed their approval.
