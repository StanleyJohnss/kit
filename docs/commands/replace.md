# kit replace — text in files

`kit replace` changes multi-line text in files without a heredoc, `sed -i` or a scratch script.
`sed -i` and `perl -i` appear in ~8,900 commands, ~270 scratch scripts have `edit` in their
name, and box's worktree isolation refused `sed` with a computed value 76 times.

- **`kit replace PATH... (--old TEXT | --old-file F) (--new TEXT | --new-file F) [--count N]
  [--regex] [--timeout 60]`** replaces every match of the old text with the new, byte for
  byte, so files that are not UTF-8 work too; a long old text, such as an `--old-file` of
  hundreds of KB, works as well. `--regex` reads the old text as a regular expression (Rust `regex` syntax;
  `(?m)` makes `^` and `$` match at lines), and the new text may then use `$1`, `${name}` and
  `$$` for a dollar sign. A group name runs as far as letters, digits and `_` go, so `$1_x` is
  the group `1_x`: write `${1}_x`. An empty old text, and a `$` reference to a group the regex
  does not have, `${}` included, exit 2.
- **`kit replace DOC.md --section '## Heading' (--new TEXT | --new-file F)`** replaces the
  section from the heading line to the last line that is not blank before the next heading of
  the same or a higher level, or the end of the file. The new text replaces the heading too,
  so it starts with the heading, kept or renamed; its trailing blank lines are dropped and the
  file keeps the blank lines it had before the next heading. Lines in fenced code blocks are
  not headings; a fence closes only with a bare line of its own character, at least as long,
  so a three-backtick example inside a four-backtick block stays inside it. In a file with
  CRLF line endings the new text gets CRLF too. A named file that is not UTF-8 exits 2; one
  that a folder or glob brings in has no sections. `--section` takes neither `--regex` nor
  `--count`.

A PATH is a file, a folder or a quoted glob that kit expands itself, since zsh fails on a glob
without matches. A folder and a glob cover only regular files under git (`git ls-files`, so no
build output, symlinks or submodules); a glob follows git's glob pathspec, where `*` stays
within a folder and `**/` crosses folders. A folder name is taken literally, so `app/[id]`
is that folder only, and so is a leading part of a glob that names an existing folder:
`app/[id]/*.ts` covers `app/[id]/` and not `app/i/`. git runs in the folder, or for a glob in
the folder before its first part with a wildcard, so a path into another repository or
worktree uses that repository. Paths are relative to the current directory. A folder or glob
without files under git, a missing or unreadable file and a folder outside git exit 2. A file
named twice is edited once.

All or nothing: kit reads every file and applies the change in memory first. The matches must
be as many as expected: `--count N` for all files together; without it, at least one in each
named file and in all files together; with `--section`, one heading per file and at least one
in each named file. Otherwise kit writes nothing, prints the count of each named file and each
file with matches, and exits 1:

```
$ kit replace a.txt b.txt --old alpha --new ALPHA
a.txt: 2
b.txt: 0
total: 2 in 1 file
kit: nothing written: b.txt: no match
```

On success it prints `path: N` per changed file and a total. kit writes every changed file to a
temporary file next to it, as `kit img` does, and renames them over the files only when all
are written; a write that fails, such as a read-only folder or a full disk, removes the
temporary files, writes nothing and exits 1, and so does a failure of the first rename. If a
rename fails after others, kit lists the files it wrote before the error. `--json` prints the
files with their counts, the total and whether kit wrote them; bytes of a file name that are
not UTF-8 show as U+FFFD.

The rename makes each changed file a new file of the user who runs kit. It keeps the old
file's permission bits without set-id bits, its other hard links keep the old text, a symlink
of yours is followed and somebody else's symlink is replaced with a regular file.

kit replace calls of one user on one machine take turns, so two of them on one file both land.
A call waits for the one before it up to `--timeout` seconds, says so on stderr, and exits 1
when the time runs out. Before the first rename kit compares each changed file's size,
modification time and text with what it read; a file that another program changed stops the
run, kit writes nothing and exits 1. Right before each rename kit checks the size and time once
more; a change found then stops the run, and kit lists the files it wrote before it. A write
that lands between that last check and the rename is lost.
