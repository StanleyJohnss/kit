# kit code — source files by line range and by match

`kit code` reads source files the way agents read them between edits: line ranges, often of
several files, often at another revision or in another checkout. A study of 40 read chains of
box subagents over 14 days (to 2026-11-14) found 30% of chains reading another revision and 18%
another checkout by absolute path, agents numbering lines by hand 432 times and copying
revisions to /tmp 363 times, and 30 of the 36 turns a tool could save were a grep followed by a
read at its hits. `kit code show` prints known ranges; `kit code find` searches and prints the
definition around each match. It only reads: no checkout, no temporary copies, no writes.

## kit code show

`kit code show REF... [--at REV] [--context N] [--max-bytes N]` prints each range a REF names,
numbered.

- **A REF** is `PATH:FROM-TO`, `PATH:LINE` or `PATH`, each also as `REV:PATH...`
  (`origin/main:src/hook.rs:44-60`). `PATH:FROM,TO` works as sed writes it, and `rg -n`'s
  `PATH:LINE:text` with its text. `PATH:LINE` prints `--context` lines on each side of LINE,
  20 by default, about a function's worth; the enclosing definition is `kit code find`'s.
  `PATH` alone prints the whole file, under the limit. A TO past the file's end stops at it.
- **Paths.** In the working tree a relative PATH is looked up from the current directory, then
  from the project root and the repository's toplevel. At a REV it is read as
  `git show REV:PATH` reads it: from the toplevel of the project kit found (the current
  directory's repository unless `--project` names another), and `./PATH` or `../PATH` from
  the current directory. An absolute or `~/`
  PATH may lie in another checkout: its own repository resolves REV and holds the file, so
  `origin/main:~/dev/acme-dashboard/backend/app.py:1-80` reads that checkout's `origin/main`.
  A path that holds a colon and exists in the working tree is a path, not `REV:PATH`.
- **`--at REV`** reads every REF without a REV of its own at that commit. A REV is anything
  `git rev-parse` takes; kit verifies it with `rev-parse --verify --end-of-options REV^{commit}`
  once per repository and reads every file at a commit in one `git cat-file --batch` per
  repository, the reader of `kit docs --at`, so a REV that looks like an option is never one.
  Two REFs of one file read it once.
- **Errors** exit 2 and name the REF: a revision the repository does not have, a path that is
  neither in the working tree nor in the commit, a folder, a line past the file's end, a
  binary file (one with a NUL byte). Text that is not UTF-8 prints with replacement characters.
- **Merging.** Ranges of one file at one revision that overlap or touch print as one. Files
  print in the order their first REF came, each file's ranges in line order; the same file in
  the working tree and at a revision are two files.
- **Output.** A header per range, `[REV:]PATH:FROM-TO  of N lines`, with N the file's lines,
  then each line as `  123  text`, the numbers right-aligned to the range's last line. PATH is
  printed so a header is a REF that prints the same lines again: in the working tree from the
  current directory when the file lies inside it, at a REV from the toplevel when the file is
  in the current directory's repository and that is the project's, else from `~` or `/`. An empty file prints
  `[REV:]PATH  empty`.
- **The limit.** Output stops at `--max-bytes`, 16 KB by default (the limit of `kit docs show`),
  at a whole line. A last line names the rest:
  `[cut at the 16.0 KB limit, 44.0 KB left: kit code show src/hook.rs:331-1092 src/a.rs:1-40]`,
  with `--max-bytes` when it was given; an empty file past the limit is in it too. When the
  first line alone is longer than the limit (minified code), its head prints, cut to the
  limit, and the rest names that line again with a `--max-bytes` it fits in.
- **`--json`** prints `ranges` (`ref`, `path`, `rev`, `commit`, `from`, `to`, `lines`, `text`
  without numbers and under the same limit, `cut`), `rest` (the command, or null) and
  `left_bytes`. An empty file is a range with `from` and `to` 0.

The hook hints `kit code show` for `git show REV:FILE | sed -n 'A,Bp'` (class `rev-range`,
docs/commands/hook.md).

## kit code find

`kit code find PATTERN [PATH...] [--at REV] [-F] [-i] [--context N] [--skip N] [--max-bytes N]`
prints each line that matches PATTERN with the definition that holds it, so the read after a
grep needs no second call.

- **PATTERN** is a regex in the syntax of Rust's `regex` crate, matched against each line:
  `'fn emit|fn merged'` finds either. `-F` (`--fixed-strings`) takes it as text, `-i`
  (`--ignore-case`) matches in any case. A pattern that does not parse exits 2.
- **What it searches.** Each PATH is a file or a folder, the current directory without one. In
  the working tree a folder gives what `git ls-files -co --exclude-standard` lists in it: the
  files git tracks and the untracked ones it does not ignore; a file named itself is searched
  even when ignored. A folder outside git exits 2. With `--at REV` each PATH is resolved as
  `kit code show` resolves one at a REV (a relative PATH from the project's toplevel, `./PATH` from the
  current directory, an absolute or `~/` PATH in its own repository), and its files are the
  blobs `git ls-tree -r` lists at that commit, read in one `git cat-file --batch` per
  repository. A PATH that names nothing exits 2. Binary files (a NUL byte) and symbolic links
  are skipped, and so are the files over 2 MB a folder holds, as generated or minified; a file
  a PATH names is searched whatever its size. The working tree's files are read on up to 8
  threads, and a NUL byte in a file's first 8000, as `git grep` tells binary files, leaves the
  rest unread.
- **Definitions.** By the file's extension: Python (`.py`, `.pyi`) `def`, `async def` and
  `class` blocks by indentation, where lines inside brackets or a triple-quoted string continue
  the line before; Rust (`.rs`) items (`fn`, `impl`, `struct`, `enum`, `trait`, `mod`, `type`,
  `const`, `static`, `macro_rules!`) and TS/JS (`.ts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs`,
  `.mts`, `.cts`) functions, classes, interfaces, enums, types, methods, `const`s that hold a
  function, an object or an array, and `test`, `it` and `describe` blocks, from their first line to where their braces close or a
  `;` before any brace, comments and strings (Rust's raw `r#"…"#` too) left out of the count;
  in TS/JS also to the first line outside every bracket that ends in no operator and that no
  line starting with one (`| B`, `&& ready`, `.then(next)`) continues; Markdown (`.md`)
  sections as `kit docs` reads them, each to its first subheading. A definition starts at the
  decorators, attributes (a Rust attribute over several lines whole) and comments right above
  it. A match takes the innermost definition
  that holds it; a match in none, or in a file of another kind, prints `--context` lines on
  each side, 15 by default, the median of the `grep -A` agents use.
- **The cap.** A definition over 80 lines prints its first 80 when the match is among its first
  60 lines, else its own line and 80 lines from 20 above the match. The last line names the
  `kit code show` refs of the lines left out.
- **Output.** The ranges print as `kit code show` prints them, a header
  `[REV:]PATH:FROM-TO  of N lines` and numbered lines, with `>` in place of the first space on
  each matching line. Ranges of one file that overlap or touch print once, so matches in one
  definition print it once. Files print in the order of the PATHs, each folder's in git's
  order, each file's ranges in line order. The last line counts what matched,
  `[3 matches in 2 files]`, and adds
  `; definitions past 80 lines: kit code show src/a.rs:215-250` when the cap cut one.
- **The limit.** Output stops at `--max-bytes`, 16 KB by default, at a whole line, as in
  `kit code show`, and the last line names the rest:
  `[cut at the 16.0 KB limit: 505 of 517 matches, in 148 of 149 files, left: CALL]`, with
  CALL such as `kit code find 'useState\(' frontend --skip 12`. `--skip N` leaves out the
  first N matches; the call starts at the first match whose range did not print whole, so that
  range prints again in full. When not even the first range printed whole, CALL is the
  `kit code show` command for what is left of the ranges up to the first match's, as
  `kit code show` names it, followed by `, then kit code find ... --skip N` for the matches
  after them when there are any.
- **Exit codes.** 0 when something matched, 1 when nothing did (`no match for PATTERN in N
  files`), 2 for a bad PATTERN, REV or PATH.
- **`--json`** prints `searched`, `files` (with matches), `matches`, `skipped`, `hits` (the
  printed matches as `[REV:]PATH:LINE`), `ranges` as `kit code show --json` gives them,
  `definitions_left` (the refs the cap left out), `matches_left` and `rest` (the command, the
  two joined by `, then ` when the first range was cut, or null).

The hook gives no hint for `grep -n` with `sed -n` in one command: the study found those calls
already batch a known range with an unrelated grep.
