# kit docs — sections of a project's docs

`kit docs` finds and prints the part of a project's Markdown docs an agent needs, by the
sections Gitea shows. No tool an agent has opens a section: Claude's Read and the shell's `sed`
take line numbers, so agents scan a file for headings, guess a range, read it and often read
another. In acme-dashboard over 14 days to 2026-11-01 that was 7,357 shell commands on box and
783 tool calls on the Mac; about half came in runs of three or more lookups, a routed section
was read at two to six times its size, and 39-49% of the lines read had already been read in
the same session.

## What the commands share

- **Headings** are what Gitea renders as headings: `#` to `######` lines and setext
  underlines (`===`, `---` under a paragraph), never a line in a code fence, an HTML comment or
  the YAML front matter at the top. A section runs from its heading to the next heading of the
  same or a higher level, subsections included, without the blank lines before it: the span
  `kit replace --section` replaces, so a section read with `kit docs` can be rewritten with
  `kit replace`.
- **Anchors** are the ones Gitea 1.27 gives a heading: its text as shown (code spans' content,
  a link's text, no images, HTML or emphasis marks), in lower case, letters of any script,
  digits, `_` and `-` kept, each space a `-`, the rest dropped; `## Verify.py and docs` is
  `#verifypy-and-docs`, and `{#id}` at a heading's end sets the anchor. kit decodes the
  entities `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, `&nbsp;` and numeric ones; another
  named entity counts as punctuation, which is wrong only for letters such as `&eacute;`.
  Headings after a list marker or `>` count, and a line inside an HTML block such as
  `<div>`, which runs to a blank line, is no heading. Gitea gives repeated
  headings the same anchor and a link opens the first; kit names the repeats `-1`, `-2`, as
  GitHub does. kit's anchors matched Gitea's on all 1,149 headings of acme-dashboard,
  tools-bot, box, notely, orbit and toolkit, rendered by Gitea's `/markdown` API.
- **The docs** of a project are `AGENTS.md`, `CLAUDE.md`, `README.md` and `docs/` at its
  root, as git lists them: tracked files and the untracked ones a worktree has just added,
  without ignored, deleted or symlinked ones; outside git, the files under them. `[docs]` in
  kit.toml changes the list and leaves paths out:

  ```toml
  [docs]
  paths = ["AGENTS.md", "README.md", "docs", "design"]  # files and folders from the root
  exclude = ["landings", "legacy", "docs/archive/*.md"] # globs; a folder leaves out all in it
  ```

  Exclusions shape the lists, searches, maps and checks, so kit never lists an excluded file;
  a file named explicitly is read wherever it is, inside the project or outside it, as Read
  would read it (`kit docs toc ~/.codex/docs/gitea.md`). A bad glob or an unknown key exits 2.
- **A PATH** is looked up from the current directory, then from the project root, then as the
  unique tail of a docs path, so `setup.md` and `operations/deployment.md` name
  `docs/operations/deployment.md`. A name that matches nothing, or several files, exits 2 and
  lists the closest docs. A folder names its Markdown files (`.md`, `.markdown`), without
  excluded ones; outside git kit skips hidden folders, `node_modules` and `target`. kit prints
  paths from the project root, else from `~`.
- **`--at REF`** reads the docs as they are in a commit, such as `origin/main` or a SHA,
  instead of the working tree, through one `git cat-file --batch`, for what agents read with
  `git show origin/main:docs/...` (486 commands on box). A REF that is not a commit exits 2,
  and so does a file outside the project with it.
- The commands only read: they write no files, run no program but git, and keep no index, so
  every call reads the docs as they are. Exit codes: 0 done, also when a search finds nothing;
  1 when `check` finds problems; 2 for a PATH or REF that names nothing or several places, a bad
  flag, or a setting the command needs that the project lacks. `--json` prints the same data.
- **`--max-bytes N`** (default 16384) is the limit of the text a command prints; maps mark the
  sections over it, since printing one takes its subsections or a line range. Nine in ten
  level-2 sections of acme-dashboard's docs are under about 9 KB.

## kit docs toc [PATH...]

**`kit docs toc [PATH...] [--depth N] [--at REF] [--max-bytes N]`** prints the map of the docs:
what there is, where and how large, so an agent picks a section instead of reading to find out.

- Without PATH: each of the project's docs with its size and lines, and under it its headings
  to level 2; with a file, all its headings; with a folder, its Markdown files to level 2.
  `--depth N` (1 to 6) sets the deepest level. Any Markdown file gets a map whatever its size.
- A heading's line is indented by its level and holds its title, its anchor (or `:LINE` when
  Gitea gives it none), its lines and its size with subsections; a section over the limit ends
  in `over the limit`. The file and the anchor make the section's ref:

  ```
  $ kit docs toc --project ~/dev/acme-dashboard --at origin/main docs/operations/migrations.md
  docs/operations/migrations.md  12.1 KB, 162 lines
    Migrations and schema state  #migrations-and-schema-state  1-162  12.1 KB
      Add a migration  #add-a-migration  5-119  8.9 KB
        Link geo-exemption storage  #link-geo-exemption-storage  70-80  798 B
        Invitation account storage  #invitation-account-storage  82-119  3.0 KB
      Baseline  #baseline  121-133  1.0 KB
  ```

- No docs (no PATH and none of the paths exists) exits 2. `--json` prints for each file
  `path`, `bytes`, `lines` and `headings`, each with `ref`, `level`, `title`, `from`, `to`,
  `bytes` and `over_limit`.
