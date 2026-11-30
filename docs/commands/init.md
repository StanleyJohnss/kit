# kit init — a new project

**`kit init NAME [--dir DIR] [--public] [--no-remote]`** starts a project: the folder
`~/dev/NAME` (or DIR), a git repository on `main`, a first commit, a Gitea repository of the
tea login's user as its origin, and the push. The machine settings' `[init]` table
([commands.md](../commands.md), "Common flags and files") may add two steps: NAME's line in a
launchers' list, and on a dev server a clone in `~/dev/NAME` that Claude Code trusts. Without
the table kit does neither and prints no line about them. NAME is up to 100 ASCII letters, digits, `-`, `_`
and `.`, starts with a letter, digit or `_`, and does not end with `.git`, `.wiki`, `.rss` or
`.atom` in any case. The repository is private unless `--public`.

A project is published when DIR's origin is Gitea's OWNER/NAME and that repository has commits,
unless all `main` has beyond them is kit init's own `Start NAME:` commits: a run that stopped
before its push, which the rerun pushes. kit init leaves a published project's git as it is: no
check of its branch or of the commits `main` lacks, no kit files, commit or push (`skipped kit
files, commit and push: OWNER/NAME has commits already`). It adds only what the `[init]` steps
lack, so a rerun on an older project puts it on the dev server, and a clone of a Gitea repository
gets no kit files.

kit checks everything that can refuse before it writes anything; each refusal exits 2:

- a bad NAME;
- DIR is a file, or lies inside another git repository (DIR itself or its nearest existing
  parent is checked with `git rev-parse --show-toplevel`);
- DIR is an unpublished repository whose HEAD is not `main`;
- Gitea already has OWNER/NAME with commits that local `main` lacks (the head of its default
  branch is not an ancestor of `main`), and the project is not published: clone it instead;
- DIR's origin names another OWNER/NAME or another host than Gitea's, or DIR has an origin and
  Gitea has no OWNER/NAME. Hosts are those of `ssh_url` and `clone_url`. An origin that speaks
  ssh (scp-like, `ssh://`, `git+ssh://` or `ssh+git://`, in any case) is read through `ssh -G`
  with its user, so an ssh alias passes when its hostname is Gitea's. Its port, compared as a
  number, is the URL's own, else the ssh config's, and must be that of `ssh_url`, else 22. When
  `ssh -G` gives no answer, the origin's own host must be Gitea's, and its explicit port, if it
  has one, `ssh_url`'s. An http(s) origin compares its host alone, since a reverse proxy may
  serve either scheme; other schemes (`git://`, `file://`) never match. So
  `gitea-ssh:OWNER/NAME.git`, `ssh://` with or without `.git`, http and https pass;
- with `[init] remote`, the dev server's `~/dev/NAME` holds files but no git repository, a
  repository without commits (as a failed clone leaves), a repository whose origin fails the
  same test, or any repository while Gitea has no OWNER/NAME. kit asks the server over ssh, in
  one call that also runs `ssh -G` for the origin's user and host there, whose ssh config the
  clone uses, not this machine's; a server that does not answer refuses nothing.

Without tea kit exits 3; a tea without the login kit names fails with what tea said. The owner
is the login of `GET user`.

Then come the steps, one line each, `created`, `added` or `exists` for what was already there,
so a rerun finishes a run that stopped halfway and a folder with files and no origin gets the
rest. The last three lines come from an `[init]` table with `launchers`, `remote = "box"` and
`trust`:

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
added folio to /home/me/.local/share/launcher/projects
created box:~/dev/folio, a clone of ssh://git@gitea.example.com:2222/owner/folio.git
added Claude Code trust of the projects in box:~/dev
```

- The folder and `git init -b main`, unless DIR is a repository already.
- AGENTS.md (`# NAME`, that Codex and Claude Code read it, a pointer to `kit` and
  `kit skill`),
  CLAUDE.md (`@AGENTS.md`), kit.toml (a header comment only, with the same pointer) and .gitignore (`.claude/` and `runtime/`).
  A file that exists is never overwritten; an existing .gitignore only gets the two lines it
  lacks, with or without their slashes, appended (`added .gitignore: runtime/`). A file git
  ignores is skipped (`skipped kit.toml: ignored by git`).
- `git add` of the files kit wrote now and of those HEAD lacks; a file in HEAD with edits of
  the user's is not added. Then a commit `Start NAME: FILES` of the four whose staged content
  differs from HEAD, so one a failed commit left staged goes in on the rerun; FILES lists them.
  Other staged files stay out of it.
- `POST user/repos` unless Gitea has OWNER/NAME; origin set to its `ssh_url` unless DIR has
  one; `git push -u origin main`.
- With `[init] launchers`, NAME appended to that list unless a line holds it. With a DIR other
  than `~/dev/NAME` (both resolved through symlinks) kit skips it and says so (`skipped NAME in
  …`): the launchers open a name as `~/dev/NAME`. A list that is a folder stops kit before
  the first write (exit 2); one kit cannot write is a `failed` line, and the steps on the
  server still run.
- With `[init] remote`, over that ssh alias: a `git clone` of the repository's `ssh_url` into
  the server's `~/dev/NAME` unless a repository is there (`exists ALIAS:~/dev/NAME`), then, with
  `[init] trust`, that command run there by `sh -c`, with `KIT_INIT_NAME` set to NAME and
  `KIT_INIT_DIR` to the folder on the machine it runs on; a command that trusts every folder
  under `~/dev` may ignore them. It is what makes Claude Code trust the folder, without which
  `claude --bg` there stops at the trust dialog; kit never writes `.claude.json` itself. kit says `added` when the command printed something, `exists` when
  not, and `failed` when it exited non-zero. Without `remote`, `trust` runs on this machine, in
  the home directory, for 60 seconds at most: the server's own machine file sets `trust` alone.

`--no-remote` (also `--no-box`), a DIR other than `~/dev/NAME`, or a machine without ssh skip
these steps (`skipped ALIAS: …`, or `skipped Claude Code trust of NAME: …` without `remote`).
When ssh cannot reach the server or resolve its name (exit 255), or the clone or the trust
fails, the line says `failed` and why: the steps before it stay done, kit exits 1, and a rerun does the rest once the cause is gone.

`--json` prints the steps as an array of `{action, what}` at the end, `failed` ones included.
