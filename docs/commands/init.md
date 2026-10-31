# kit init — a new project

**`kit init NAME [--dir DIR] [--public]`** starts a project: the folder `~/dev/NAME` (or DIR),
a git repository on `main`, a first commit, a Gitea repository of the selfhost login's user as
its origin, and NAME's line in `~/.local/share/claude-launchers/projects`. NAME is up to 100
ASCII letters, digits, `-`, `_` and `.`, starts with a letter, digit or `_`, and does not end
with `.git`, `.wiki`, `.rss` or `.atom` in any case. The repository is private unless `--public`.

kit checks everything that can refuse before it writes anything; each refusal exits 2:

- a bad NAME;
- DIR is a file, or lies inside another git repository (DIR itself or its nearest existing
  parent is checked with `git rev-parse --show-toplevel`);
- DIR is a repository whose HEAD is not `main`;
- Gitea already has OWNER/NAME with commits that local `main` lacks (the head of its default
  branch is not an ancestor of `main`): clone it instead;
- DIR's origin names another OWNER/NAME or another host than Gitea's (the host of `ssh_url` or
  `clone_url`, or an ssh alias whose `ssh -G` hostname is one, so `gitea-ssh:OWNER/NAME.git`,
  `ssh://` with or without `.git`, http and https all pass), or DIR has an origin and Gitea
  has no OWNER/NAME.

Without tea kit exits 3; a tea without the selfhost login fails with what tea said. The owner
is the login of `GET user`.

Then come the steps, one line each, `created`, `added` or `exists` for what was already there,
so a rerun finishes a run that stopped halfway and a folder with files and no origin gets the
rest:

```
created /home/me/dev/folio
created git repository, branch main
created AGENTS.md
created CLAUDE.md
created kit.toml
created .gitignore
committed 92e3e4a44f4915ddd26e097987c94d684794d998
created owner/folio http://gitea.example.com:3030/owner/folio
added origin ssh://git@gitea.example.com:2222/owner/folio.git
pushed main 92e3e4a44f4915ddd26e097987c94d684794d998
added folio to /home/me/.local/share/claude-launchers/projects
```

- The folder and `git init -b main`, unless DIR is a repository already.
- AGENTS.md (`# NAME`, that Codex and Claude Code read it, a pointer to `kit`), CLAUDE.md
  (`@AGENTS.md`), kit.toml (a header comment only) and .gitignore (`.claude/` and `runtime/`).
  A file that exists is never overwritten; an existing .gitignore only gets the two lines it
  lacks, with or without their slashes, appended (`added .gitignore: runtime/`). A file git
  ignores is skipped (`skipped kit.toml: ignored by git`).
- `git add` of the files kit wrote now and of those HEAD lacks; a file in HEAD with edits of
  the user's is not added. Then a commit `Start NAME: FILES` of the four whose staged content
  differs from HEAD, so one a failed commit left staged goes in on the rerun; FILES lists them.
  Other staged files stay out of it.
- `POST user/repos` unless Gitea has OWNER/NAME; origin set to its `ssh_url` unless DIR has
  one; `git push -u origin main`.
- NAME appended to the launchers' list unless a line holds it. With a DIR other than
  `~/dev/NAME` (both resolved through symlinks) kit skips it and says so (`skipped NAME in …`): the launchers open a name as
  `~/dev/NAME`.

`--json` prints the steps as an array of `{action, what}` at the end.
