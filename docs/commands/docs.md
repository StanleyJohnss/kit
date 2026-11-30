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
  `#verifypy-and-docs`, and `{#id}` at a heading's end sets the anchor. kit parses the file
  with `pulldown-cmark`, a CommonMark parser, with GitHub's tables, strikethrough, task lists
  and footnotes, as Gitea's goldmark does, so a heading inside a list item or a quote counts,
  and a line in an HTML block or indented code does not. Gitea gives repeated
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
  would read it (`kit docs toc ~/notes/setup.md`). A bad glob or an unknown key exits 2.
- **A REF** names a section, lines or a file:
  - a path with an anchor, as links are written: `docs/development/setup.md#verification`; a
    whole Markdown link pasted from a doc (`[Verification](setup.md#verification)`), a
    `<target>`, a percent-encoded or `user-content-` anchor and a Gitea file URL work too;
  - a shorter form that names one place: `setup.md#verification`, or `#verification` alone,
    looked up in all the docs;
  - a section number as the anchor, when no anchor matches it: `copy.md#7` or `design.md#2.1`
    names the heading whose title starts with it (`## 7. Bonus`, `### 2.1. Colors`, not
    `## 17. Wheel` or `### 7.1 Tone`), and digits alone then the heading whose anchor starts
    with them and a dash (`#22` for `22-typography`);
  - a heading's text, `'## Verification'` (that level) or `Verification` (any), in any case;
    `Verify.py` also matches the heading whose anchor it makes;
  - `PATH:LINE`, as `rg -n` prints it (its `:text` after the number may stay): the innermost
    section that holds the line, or the text before the first heading;
  - `PATH:FROM-TO`: those lines, under the chain of headings they sit in;
  - `PATH` alone: the whole file.

  `kit docs REF...` without a subcommand, when its first REF holds `#`, `/` or `:` or ends
  with `.md`, is `kit docs show REF...`.

  A REF that names nothing, or several sections, exits 2 and lists the closest sections, or
  the ones it matched, as refs:
  `kit: ## User-facing text: several sections: AGENTS.md#user-facing-text, docs/architecture.md#user-facing-text`.
- **A PATH** is looked up from the current directory, then from the project root (the root
  first when the current directory lies outside the project, as with `--project`); then,
  after any leading `../` and `./`, from the root and as the unique tail of a docs path. So
  `setup.md`, `../operations/deployment.md` (a link from a doc in another folder) and
  `operations/deployment.md` name `docs/operations/deployment.md`, and
  `../../deploy/relay/README.md` names `deploy/relay/README.md`; when several docs end with it,
  the one with the anchor counts. A name that matches nothing, or several files, exits 2 and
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
- **`--max-bytes N`** (default 16384, `0` for all, as in `kit issue show`) is the limit of the
  text a command prints; maps mark the sections over it, since printing one takes its
  subsections or a line range. Nine in ten
  level-2 sections of acme-dashboard's docs are under about 9 KB.

## kit docs toc [PATH...]

**`kit docs toc [PATH...] [--depth N] [--at REF] [--max-bytes N]`** prints the map of the docs:
what there is, where and how large, so an agent picks a section instead of reading to find out.

- Without PATH: each of the project's docs with its size and lines, and under it its headings
  to level 2; with a file, all its headings; with a folder, its Markdown files to level 2.
  `--depth N` (1 to 6) sets the deepest level. Any Markdown file gets a map whatever its size.
- A heading's line is indented by its level and holds its title, its anchor (or `:LINE` when
  Gitea gives it none), its lines and its size with subsections; a section over the limit ends
  in `over the limit`. The file and the anchor make the section's ref. An anchor longer than 48
  characters, as the dated headings of a state log have, is left out, since `PATH:LINE` with
  the heading's first line names the section too:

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

## kit docs show REF...

**`kit docs show [REF...] [--section SECTION]... [--search QUERY] [--no-sub] [--at REF] [--max-bytes N]`** prints sections. An agent runs
it when AGENTS.md, a doc, a brief or a search points at a section: one call instead of a
heading scan and a guessed `sed -n` range.

- `--section SECTION` (repeatable, conflicts with `--search`) selects a section by heading
  title, heading line (`## Verification`), `#anchor`, anchor slug or section number (`7`,
  `2.1`). Given one or more file or folder PATHs as positional arguments, it looks inside
  those files; without positional arguments, it searches all project docs (and accepts
  `PATH#anchor`).
- `--search QUERY` (conflicts with `--section`) finds sections holding every word of QUERY,
  using the same prefix/`a|b` matching, ranking and oversized-section paragraph splitting as
  `kit docs find`, scoped to the given file or folder PATHs or all project docs, and prints
  the matching sections under `--max-bytes`. When nothing matches it prints the same
  no-match line as `find` (empty `sections` in `--json`) and exits 0.
- Each section opens with one line: the ref, its lines, its size and, when it has
  subsections, its own text's size and its direct subsections' anchors and sizes. Its text
  follows as it is in the file, without the blank lines and spaces at its end:

  ```
  $ kit docs show setup.md#verification --no-sub
  docs/development/setup.md#verification  lines 291-480  14.0 KB, own text 1.6 KB; subsections: #select-and-run 12.4 KB
  ## Verification
  ...
  ```

- `--no-sub` prints each section's own text, up to its first subheading, for a large section
  whose parts the agent picks from.
- Several REFs print in the order given, under one limit, each section once; a section and
  one of its subsections, or a line range inside it or equal to it, print as the section. An orchestrator
  passes the exact rules to a subagent or a Codex consult this way
  (`kit docs show AGENTS.md#checks setup.md#verification`), instead of "read AGENTS.md and the
  docs".
- A path without an anchor prints the whole file when it fits the limit, else its map, as
  `toc` prints it to the deepest level that fits, under
  `PATH  52.5 KB, over the 16.0 KB limit, so its map; show a section by its ref:`.
- `PATH:FROM-TO` prints what `sed -n FROM,TOp` prints, under a line with the range, its size
  and the headings it sits under: `docs/operations/migrations.md:100-104  474 B, under
  Migrations and schema state > Add a migration > Invitation account storage`. A range past
  the end stops at the last line; one that starts past it exits 2.
- The text stops at `--max-bytes` (16384 by default) at a line end, at least one line printed;
  a section that does not fit at all after others waits for the rest, and a map is never cut.
  The last line then says how much is left and gives the command that prints the rest, with
  the flags that change what it prints (`--no-sub`, `--at`, `--max-bytes`, and `--project`
  when the current directory's own project is another). Its refs name the same files from the
  current directory: a path that names another file there is absolute, one that starts with
  `-` gets `./`, and a word a shell would expand is quoted:
  `[cut at the 16.0 KB limit, 7.6 KB left: kit docs show docs/operations/deployment.md:257-358]`.
  Nothing is cut silently.
- `--json` prints `sections`, each with `ref`, `path`, `from`, `to`, `bytes`, `headings` (the
  titles it sits under, its own last), `subsections` (`ref`, `bytes`), `text`, `cut` and `map`,
  then `rest`, the command for the rest or null, and `left_bytes`.

## kit docs find QUERY

`kit docs search` is the same command.

**`kit docs find QUERY... [--show [N]] [--limit 5] [--in PATH]... [--at REF] [--max-bytes N]`**
answers "where is this described" in one call, instead of `rg` over the docs followed by reads.
40-46% of agents' searches swept all of docs/, most often with
`rg -n -i 'a|b' docs README.md AGENTS.md | head`.

- A section matches when each word of the query is in its heading or text, in any case, at the
  start of a word (after a character that is no letter, mark, digit or `_`), so `migrat`
  finds "migrations" and `verify.py` finds `scripts/verify.py`;
  `a|b` within a word gives alternatives, as agents write for `rg` (quote it). A section whose
  own heading holds one of the words may take the others from the headings above it, so
  `deploy rollback` finds "Rollback" under "Deploy and resume". The text before a file's first
  heading is a part of its own.
- Results are the innermost matching sections, best first: more words in the section's own
  heading, then in the headings above it and its own; then a section that does not just point
  to a result at least four times its size, by a link to its section or file (a summary in
  AGENTS.md that links to the full rules gives way to them); then more matches for its size (matches over the square root of
  its size in KB, at least 0.5 KB, in steps of half a power of two, so a section about the
  topic beats one that mentions it in passing and close weights tie); then the smaller one. On acme-dashboard's docs `user-facing text`, `add migration`, `studio runtime`,
  `deploy rollback`, `postgres` and `verify.py` each find the routed section first.
- Each result is one line, the ref, its size and the headings above it, then up to two of its
  lines that hold the most words, with their numbers, cut to 160 characters around the match,
  ellipses included.
  The last line says how many sections matched in how many files and how many `--limit` left
  out:

  ```
  $ kit docs find deploy rollback
  docs/operations/deployment.md#rollback  1.4 KB  Operations > Deploy and resume
    176: ...
  31 matches in 15 files, 26 more past --limit 5
  ```

- A section whose own text is over the limit, such as tools-bot's 44 KB "Tool
  integrations" without subheadings, gives its paragraphs (text between blank lines) that hold
  every word as results, `PATH:FROM-TO` with the headings above, so the agent prints just
  that; the section itself when no paragraph holds them all.
- `--show` also prints the first result's text, `--show N` the first N results', as
  `kit docs show` prints them, under the same limit. `--show` takes an optional number, so it
  goes after the query.
- `--in PATH` (repeatable) searches these Markdown files or folders instead of the docs: any
  Markdown, such as `design/` or `~/.codex/docs`.
- When nothing matches, the line says so, names the words no file holds and the three headings
  closest to the query's words, and kit exits 0:
  `no section holds all of: depoly rollbak; no file holds: depoly rollbak; closest headings: ...`.
- `--json` prints `results` (`ref`, `path`, `from`, `to`, `bytes`, `headings`, `lines` with
  `line` and `text`), `matched`, `files`, `more`, `closest`, `missing`, and `shown` as
  `kit docs show --json` prints it, or null.

## kit docs for --changed | PATH...

**`kit docs for (--changed [--base REF] | PATH...) [--show] [--at REF] [--max-bytes N]`** prints
the documented rules that apply to a change, so an agent reads them before writing the code
rather than meeting them in review, and an orchestrator puts them into a brief. acme-dashboard's
rules on the «ты» form, the date style and Russian plural forms were broken in code and caught
only in review.

- A project ties sections to path globs in `[[docs.rule]]` of kit.toml, as `[test.NAME] paths`
  ties test stages to paths: `section` is any REF, `paths` globs from the project root (`*`
  within a folder, `**` across folders, `{a,b}` either, an empty alternate included), and
  `note` an optional line `for` prints with it. As an array of tables, or
  `rule = [{ ... }, ...]` in `[docs]`:

  ```toml
  [[docs.rule]]
  section = "docs/architecture.md#user-facing-text"
  paths = ["frontend/src/**/*.tsx", "frontend/src/**/copy.ts"]
  note = "«ты» for members, the date style, Russian plural forms"
  ```

- `--changed` takes the files `kit test --changed` takes: changed since the merge base with
  origin's default branch (without an origin, the base `kit task` uses), or `--base REF`,
  uncommitted and untracked ones included. PATHs name files instead, existing or not, from the
  current directory.
- Each section that applies prints once, with its ref, its size and its note, then a line per
  glob that matched, with the files it matched; the last line counts the sections and files:

  ```
  $ kit docs for src/docs/check.rs src/main.rs
  docs/commands.md#common-flags-and-files  16.5 KB  what the commands share
    src/main.rs: src/main.rs
  docs/commands/docs.md  12.9 KB
    src/docs/**: src/docs/check.rs
  2 sections for 2 files
  ```

- `--show` prints their text, as `kit docs show` prints it, under the same limit.
- Without `[[docs.rule]]` it prints `no [[docs.rule]] in kit.toml: this project ties no docs
  to paths` and exits 0 before it reads the diff (`--json`: `{"rules": 0, "sections": []}`); a
  rule whose section names nothing exits 2 when one of its globs matches. When no rule applies
  it says so and exits 0. `--json` prints `rules` (their count), `files`, `sections` (`ref`,
  `bytes`, `note`, `matched` with `mask` and `files`) and `shown`.
- toolkit is its first user: each command's module brings up the docs/commands/ file that
  defines the command, which AGENTS.md says changes in the same PR.

## kit docs check

**`kit docs check [--at REF]`** keeps the docs addressable, as a `kit test` stage or on demand.
It reads the project's docs (with `--at`, as they are in that commit) and prints one line per
problem, `PATH:LINE: reason`:

- a relative Markdown link or image whose file does not exist or that climbs above the
  project (links in raw HTML are not checked: telling them from text and comments takes an
  HTML parser); a link with an anchor into a Markdown file, `#anchor`
  within a file included, that no heading and no HTML `id` or `name` there has in Gitea, with
  the closest anchors. Gitea compares anchors in their case, so `#INSTALL` misses `## Install`
  (`kit docs show` is lenient there), and puts `user-content-` before every id, so a link may
  carry it. A link to a repeated heading's `-1` is a problem too: Gitea gives the repeat no
  anchor of its own, so the link opens the first. Links resolve from the doc's folder, `/path`
  and Gitea's `/:media/` and `/:raw/` forms from the project root, percent-encoding decoded; a
  link with a `?query` opens another view, such as the source, so only its file counts, and
  `?q` alone opens the doc's folder;
- a `[[docs.rule]]` whose section does not resolve, or a glob of it that matches no path of
  the project as git lists them (symlinks and submodules included), at its line in kit.toml;
- when `[docs]` sets them, a file over `max_file` bytes, and a section whose own text, up to
  its first subheading, is over `max_section` bytes (subheadings make its parts addressable).
  `max_file` is a number, or a table of globs to numbers in which the first glob that matches
  a path counts: `max_file = { "AGENTS.md" = 10000, "**" = 40000 }`.

A glob that does not parse and a `max_file` that is not a number of bytes exit 2 before the
check reports anything. Links into excluded paths are not followed, and URLs with a scheme, `mailto:` included, are
left to `kit site check`. Links in code are none, since kit reads links with the same
CommonMark parser as headings. The last line counts the problems, files and relative links;
kit exits 1 when there are problems, else 0. `--json` prints `files`, `links` and `problems`
(`at`, `problem`). On acme-dashboard at origin/main it finds no problem in 27 files and 493
relative links.

toolkit's `[test.docs]` stage runs `cargo run --quiet -- docs check` (the branch's own kit) with
`max_file` holding AGENTS.md "Process"'s limits, instead of the `wc` script before it.
