# kit init

- `kit init NAME [--public] [--dir DIR] [--no-remote]`: a new project: `~/dev/NAME`, a private Gitea origin, a first commit and the push. The machine settings' `[init]` table (`launchers`, `remote`, `trust`) adds NAME's line in a launchers' list and a trusted clone on a dev server; without it neither happens. A published project gets only these `[init]` steps.
- NAME is ASCII letters, digits, `-`, `_` and `.`, starting with a letter, digit or `_`, up to 100 characters. `--dir DIR` puts the folder elsewhere; `--public` makes the repository public; `--no-remote` (also `--no-box`) skips the clone on the dev server and the trust command.
- kit checks everything that can refuse before it writes, and a refusal exits 2: a bad NAME, a DIR that is a file or inside another git repository, a Gitea repository with commits that local `main` lacks (clone it instead).
- A rerun is safe: a project whose Gitea repository has commits already is left as it is, and only the `[init]` steps it lacks are done.
- It writes AGENTS.md, CLAUDE.md, `kit.toml` and `.gitignore` (never over a file that exists), commits and pushes `main`. With `[init] remote` it clones the project there over ssh and runs `[init] trust` there; with `trust` alone the command runs here. The command gets `KIT_INIT_NAME` (NAME) and `KIT_INIT_DIR` (the folder on the machine it runs on) in its environment. Each step prints a line (`created`, `added`, `exists`, `failed`); a failed step exits 1 and a rerun finishes the rest.

Invocations:

- `kit init sketchbook`
- `kit init landing-site --public --dir ~/dev/landing-site`
- `kit init scratch --no-remote`

Mistakes:

- `mkdir`, `git init` and `tea repos create` by hand; they leave out the `[init]` steps.
- Running it inside another repository: kit exits 2; go to `~/dev` or pass `--dir`.
- Expecting a published repository's history to change: the rerun adds only the missing pieces.
