# kit init

- `kit init NAME [--public] [--dir DIR] [--no-box]`: a new project: `~/dev/NAME`, a private Gitea origin, a first commit, its launchers line and a trusted clone on box; a published project gets only the last two.
- NAME is ASCII letters, digits, `-`, `_` and `.`, starting with a letter, digit or `_`, up to 100 characters. `--dir DIR` puts the folder elsewhere; `--public` makes the repository public; `--no-box` skips the clone on box and Claude Code's trust of the folder (use it on the Mac when box is not wanted).
- kit checks everything that can refuse before it writes, and a refusal exits 2: a bad NAME, a DIR that is a file or inside another git repository, a Gitea repository with commits that local `main` lacks (clone it instead).
- A rerun is safe: a project whose Gitea repository has commits already is left as it is, and only the launchers line and the box clone it lacks are added.
- It writes AGENTS.md, CLAUDE.md, `kit.toml` and `.gitignore` (never over a file that exists), commits and pushes `main`. On the Mac it clones the project to box over the `box` ssh alias; on box only the trust of `~/dev` runs. Each step prints a line (`created`, `added`, `exists`, `failed`); a failed step exits 1 and a rerun finishes the rest.

Invocations:

- `kit init sketchbook`
- `kit init landing-site --public --dir ~/dev/landing-site`
- `kit init scratch --no-box`

Mistakes:

- `mkdir`, `git init` and `tea repos create` by hand; they leave out the launchers line and box's trust of the folder.
- Running it inside another repository: kit exits 2; go to `~/dev` or pass `--dir`.
- Expecting a published repository's history to change: the rerun adds only the missing pieces.
