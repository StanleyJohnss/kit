<p align="center">
  <img src="assets/banner.png" width="100%" alt="kit. Fewer commands. Fewer tokens. Fewer wrong results.">
</p>

<h1 align="center">One command where your coding agent used to write a script</h1>

Your agent burns tokens on the same throwaway scripts in every project: a Playwright file for
one screenshot, an ffmpeg pipeline, a `sed -i`, a retry loop around `curl`. It writes each one,
runs it, fixes it and forgets it.

**kit ends that.** One Rust binary, one command per job, a few lines of output. The waiting,
the retries, the cleanup and the edge cases are already inside, built and tested once.

- **Spend fewer tokens.** One call and one line per result replace a script, its output and
  its fixes.
- **Finish sooner.** Waits, retries, free ports and picking only the tests a change touches
  happen inside kit, not in agent turns.
- **Stop redoing work.** kit has already met the edge cases that a script written on the spot
  misses.

## See it

```console
$ kit shot localhost:4321 --width 1440,390
runtime/kit/index-1440.png 1440x900 212 KB
runtime/kit/index-390.png 780x1688 96 KB

$ kit probe localhost:4321 --width 390
390 overflow 38px: .pricing-table +38

$ kit test --changed
4 ok, 0 failed in 95.1s
```

No `sleep`, no retry loop, no output to parse. Each command waits for what it needs up to
`--timeout`, prints one line per result, and its exit code says the rest: 0 done, 1 a check
found problems, 2 bad arguments, 3 a missing program.

## Built from what agents really do

kit started with a count: about 5,900 agent transcripts, some 260,000 commands, October 2026.
Every command replaces something agents kept building by hand.

| Agents kept writing | How often | Now it is |
|---|---|---|
| One-off browser scripts for screenshots and layout checks | about 890 scripts | `kit shot`, `kit probe`, `kit site` |
| `sed -i` and `perl -i` edits, and scripts that edit a file | about 8,900 edits, 270 scripts | `kit replace` |
| ssh calls, mostly to read logs and files | about 5,500 calls | `kit ssh` |
| Raw Gitea API calls and scratch scripts around them | about 3,200 calls, 50 scripts | `kit pr`, `kit issue`, `kit task` |
| Commands that search the agent's own transcripts | about 4,000 commands | `kit sessions` |
| A pipeline from an HTML scene to an MP4 | written four times in ten days | `kit film` |

Run the same count on your own work: `kit sessions` reads your Claude Code and Codex
transcripts.

## Sharpened in use

kit is used by the agents that build it and in the projects around it. When a command falls
short, the agent files what was missing with `kit issue file`, and the next version covers it.
More than 300 pull requests were merged in the first month. They live on the maintainer's own
Git server: this repository is a published copy of its main branch, which is why you see one
author and no pull requests here.

## Measured

**Hand-written commands all but disappeared.** Counted from agent transcripts two weeks before
kit and two weeks after, in every project except kit's own:

| What agents ran by hand | Mac | Linux dev server |
|---|---|---|
| Raw Gitea API calls | 637 → 84 | 3,158 → 24 |
| `ssh` calls | 2,990 → 372 | 1,291 → 28 |
| `sed -i` and `perl -i` edits | 352 → 57 | 2,156 → 596 |
| `git worktree add` and `remove` | 234 → 15 | 597 → 31 |
| `sleep` | 169 → 26 | 937 → 161 |

**A quarter less waiting on the same tasks.** In an A/B run of seven tasks, agents with kit
finished in 26% less wall time and used 9% fewer tokens than agents told to work without it.
They got 14 of 14 answers right against 13 of 14.

kit does not win everywhere. A one-off Gitea read or a server start takes one `tea` or `curl`
call either way, and there a fresh agent first pays for reading kit's sheet. The gain is in
browser checks, video and transcript work. Every task, number and caveat is in
[docs/measured.md](docs/measured.md).

## What's inside

| Area | Commands |
|---|---|
| Pages and images | `shot` screenshots that wait for the page · `probe` overflow, clipped text, contrast · `img` crop, diff, convert, contact sheets · `gallery` one page of options to pick from · `render` link previews, cards, icon sets · `site` every page of a site checked |
| Video | `film` an MP4 of an HTML scene, its frames and soundtrack |
| Local runs | `dev` a dev server on a free port per worktree · `wait` a bounded wait for a URL, port, file or process · `test` only the stages a change touches · `run` a long build with its output in a log · `replace` all-or-nothing text replacement · `docs`, `code`, `json` the part of a file you need · `db` read-only SQL |
| Gitea and tasks | `pr`, `issue` pull requests and issues · `task` task worktrees · `init` a new project |
| Servers and transcripts | `ssh` scripts, reads and file copies on a host · `deploy` releases with rollback · `sessions` search and token counts over agent transcripts |

The full specification is in [docs/commands.md](docs/commands.md), one file per command.

## Install

Hand the job to your agent:

> Install kit from https://github.com/StanleyJohnss/kit by following docs/install.md in that
> repository.

[docs/install.md](docs/install.md) is written for the agent: every step has a check, and it
says where to stop and ask you. By hand it is two commands:

```console
$ cargo install --locked --git https://github.com/StanleyJohnss/kit kit
$ kit doctor
```

`kit doctor` lists the programs kit found and what is missing. Page commands need Chromium (a
Playwright build or the system Chrome), `kit film` needs ffmpeg, the Gitea commands need `tea`.
Nothing else is required, and a command that needs a missing program names it and exits with 3.

## Your agent already knows how to use it

kit carries its own manual. `kit skill` prints a one-page overview written for agents, and
`kit skill shot` prints one command's sheet: every flag, the settings it reads and the
mistakes agents make with it. A short skill file tells Claude Code to read it before the
first kit command; Codex gets the same line in its AGENTS.md.

The sheets ship inside the binary, and a test fails when a flag has no entry. The manual
cannot fall behind the code.

## Settings

kit runs without any. A project keeps its settings in `kit.toml` at its root: page defaults,
the dev server, test stages, deploy and database targets. What differs per machine lives in
`~/.config/kit/config.toml`. Both are described in [docs/commands.md](docs/commands.md).

## Good to know

- Version 0.1.0, under active development: commands and flags still change. Pin a commit if
  you need them to hold still.
- Linux x86_64 and macOS, built with a stable Rust toolchain.
- The pull request, issue and task commands speak to Gitea through `tea`, not to GitHub.
  Everything else works wherever your code is hosted.
- The docs are a working specification written for the agents that build kit. Their examples
  name `box`, the maintainer's Linux dev server, and `the Mac`.

## License

MIT, see [LICENSE](LICENSE). The binary bundles axe-core (MPL-2.0) and Playwright's clock
(Apache-2.0); their licenses are in [vendor/](vendor/).
