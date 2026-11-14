# kit code — source files by line range

`kit code` reads source files the way agents read them between edits: line ranges, often of
several files, often at another revision or in another checkout. A study of 40 read chains of
box subagents over 14 days (to 2026-11-14) found 30% of chains reading another revision and 18%
another checkout by absolute path, agents numbering lines by hand 432 times and copying
revisions to /tmp 363 times. `kit code show` prints known ranges; the search that finds them
and prints the code around its hits is a later `kit code find`. It only reads: no checkout, no
temporary copies, no writes.

## kit code show

`kit code show REF... [--at REV] [--context N] [--max-bytes N]` prints each range a REF names,
numbered.

- **A REF** is `PATH:FROM-TO`, `PATH:LINE` or `PATH`, each also as `REV:PATH...`
  (`origin/main:src/hook.rs:44-60`). `PATH:FROM,TO` works as sed writes it, and `rg -n`'s
  `PATH:LINE:text` with its text. `PATH:LINE` prints `--context` lines on each side of LINE,
  20 by default, about a function's worth; the enclosing definition is left to `kit code find`.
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
