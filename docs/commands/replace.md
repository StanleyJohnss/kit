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
- **Texts as plain words.** `kit replace FILE OLD NEW`, with no text flag, runs as
  `kit replace FILE --old OLD --new NEW` when FILE is a file and neither OLD nor NEW names a
  file or folder, and `kit replace OLD NEW PATH...` as `kit replace PATH... --old OLD --new NEW`
  when every PATH is a file and neither text names one. A path in this form is a file as
  written, never a glob (`*`, `?`, `[`), since a glob could match the file meant as a text and
  a guess must not write the wrong file; give globs after `--old` and `--new`. Any other call
  with three or more plain words exits 2 with the two commands it may mean, the last two words as the texts and the
  first two: `kit: kit replace takes the texts as --old and --new, after the paths: kit replace
  missing.txt --old x --new y, or kit replace y --old missing.txt --new x`.
- **Several pairs.** Repeat the pair: `--old A --new B --old C --new D`. The n-th old text goes
  with the n-th new text, and unequal numbers of them exit 2. `--old` and `--old-file` mix, as
  do `--new` and `--new-file`: each side counts its texts in the order they stand on the
  command line, so `--old A --new-file n.txt --old-file o.txt --new B` pairs A with n.txt and
  o.txt with B.
  `--regex` and `--count N` on the command line bind to every pair: each pair is a regex, and
  each must make N replacements in all files together. `--all` replaces every match, which a
  text or regex call does without it too, and every span of a span call (see below); it exits
  2 with `--count`, `--section` or `--pairs`.
- **Files first.** An `--old-file`, `--new-file` or `--pairs` file that does not exist exits 2
  naming its path once, before kit's own checks of the call.
- **`kit replace PATH... --pairs FILE [--count N] [--regex]`** reads the pairs from a TOML
  file, for multi-line text without shell quoting and for a count or regex per pair:

  ```toml
  [[pair]]
  old = '''
  fn main() {
  '''
  new = '''
  fn main() -> Result<()> {
  '''
  count = 1

  [[pair]]
  old = 'v(\d+)'
  new = 'v${1}.0'
  regex = true
  ```

  `old` and `new` are required, `count` and `regex` optional; the command line's `--count` and
  `--regex` are the defaults of the pairs that set none. In a `'''` string the line break
  right after the opening quotes is dropped and the one before the closing quotes is kept,
  so the pair above replaces the line with its newline. Literal `'...'` strings keep
  backslashes as they are. A file that is not valid TOML, or has a key that is unknown,
  missing or of the wrong type, exits 2 with the file and the line where the TOML parser
  reports one; a file without `[[pair]]` exits 2 with the file. `[[pairs]]` works as
  `[[pair]]` does. `--pairs` takes no `--old`, `--new` or their `-file`
  forms. A table may also hold a span, `from` with `until` or `through` in place of `old` (see
  the next item); a table with both kinds of key, or with `from` alone, exits 2 with the file
  and the number of the table.
- **`kit replace PATH... --from TEXT (--until TEXT | --through TEXT) (--new TEXT | --new-file F)
  [--count N] [--regex]`** replaces a span, such as a whole method, in one call, with no script
  that cuts the text between two anchors. The span starts at the first match of `--from` and
  ends at the start of the first match of `--until` after it, which stays in the file, or, with
  `--through`, after that match, which goes with the span. Repeat the group for several spans,
  each `--from` before its `--until` or `--through` (`--from A --until B --from C --through D`):
  the n-th group goes with the n-th new text, and unequal numbers or another order exit 2. A call is either spans or `--old`
  pairs; `--pairs` tables mix both. `--regex` makes the anchors regexes, and the new text is
  then literal, with no `$1`. The second anchor is searched from the end of the first, and the
  next span from the end of the last, so spans do not overlap. Unless `--count N` says
  otherwise, each file holds one span: a file with two exits 1 with its name, and a named file
  with none exits 1. `--count N` is the number of spans in all files together, and it replaces
  all of them; `--all` replaces every span, one or more, in each named file. An empty anchor
  exits 2.
- **`kit replace DOC.md --section '## Heading' (--new TEXT | --new-file F)`** replaces the
  section from the heading line to the last line that is not blank before the next heading of
  the same or a higher level, or the end of the file. The new text replaces the heading too,
  so it starts with the heading, kept or renamed; its trailing blank lines are dropped and the
  file keeps the blank lines it had before the next heading. Headings are the ones
  `kit docs` reads ([docs.md](docs.md)): `#` lines and setext underlines, none in a code fence,
  an HTML comment or the front matter; a setext heading is named as `## Title` at its level,
  and a heading inside a list item or a quote has no name, so its markers are never cut. A
  fence closes only with a bare line of its own character, at least as long, so a
  three-backtick example inside a four-backtick block stays inside it. In a file with
  CRLF line endings the new text gets CRLF too. A named file that is not UTF-8 exits 2; one
  that a folder or glob brings in has no sections. `--section` takes neither `--regex` nor
  `--count`.

Pairs apply in order, in every file, each to the text the pairs before it left, so a later
pair can match text an earlier one put in. Each pair must match as its count requires, counted
in that text: the all-or-nothing rule below says how. `--section` stays a single edit and takes
one `--new` or `--new-file`.

A PATH is a file, a folder or a quoted glob that kit expands itself, since zsh fails on a glob
without matches. A folder and a glob cover only regular files under git (`git ls-files`, so no
build output, symlinks or submodules); a glob follows git's glob pathspec, where `*` stays
within a folder and `**/` crosses folders. Braces in a glob are alternates, an empty one
included: kit expands them into one glob pathspec per alternate for one `git ls-files` and lets
git judge each, so `'frontend/vite{,.studio}.config.ts'` covers `frontend/vite.config.ts` and
`frontend/vite.studio.config.ts` and `'{src,docs}'` covers both folders' files. Each alternate
must be a relative path: one that comes out empty or starting with `/`, as in `'{,src}/*.ts'`
or `'{/etc,src}/*.conf'`, exits 2, and for the first kind the error names the form that means
it, `'{*.ts,src/*.ts}'`. Braces nest, a `[...]` class and a backslash keep
what they hold, a `}` without a `{` is a literal, as in git, and a `{` without its `}` exits
2. A PATH that exists as a file is that file, braces or not. A folder name is taken literally,
so `app/[id]` is that folder only, and so is a leading part of a glob that names an existing
folder: `app/[id]/*.ts` covers `app/[id]/` and not `app/i/`. git runs in the folder, or for a
glob in the folder before its first part with a wildcard, so a path into another repository or
worktree uses that repository. Paths are relative to the current directory. A folder or glob
without files under git, a missing or unreadable file and a folder outside git exit 2. A file
named twice is edited once.

All or nothing: kit reads every file and applies every pair in memory first. Each pair's
matches must be as many as expected: `--count N` for all files together; without it, at least
one in each named file and in all files together; with `--section`, one heading per file and
at least one in each named file. Otherwise kit writes nothing, prints the count of each named
file and each file with matches, and exits 1. The error names the file; with `--count`, the
files with matches. With several pairs it names each pair that missed by its number and the
first line of its old text that is not blank, trimmed (an old text of blank lines only shows
escaped, such as `"\n  "`), as do the exit-2 errors of a pair, and each file line adds the
replacements of each pair, in order.

A miss says what to fix. A text that is not found comes with the closest line of the file
and its number, found in the text the pair ran on: the file as kit read it with the pairs
before it applied. When those pairs changed the file, the message ends with `(in the text
after pair 1)` or `(in the text after pairs 1-N)`, as its line numbers may not fit the file on
disk; when the pair's text is in the file as read, it then adds `found in the file as read;
pair N before it changed it`, naming the first pair after which the text is gone. For an old
text of several lines it names the old line that fits worst and its closest line; every line
the file lacks is compared, up to the first 30 of them. Closeness is the share of character
pairs two lines have in common after runs of white space become one space, so a line equal to
it once runs of white space are one space reads `(only the spacing differs)`, and a line below
40 percent is no near miss and the message says so. A wanted line shorter than a file line is
scored against that line's best stretch of its length, so a short text that sits in a longer
line still shows. A `--regex` old text or anchor gets no closest line. A span names the anchor
it did not find: `--from`, or `--until` or `--through` after the line where the `--from` match
ends, whose closest line is searched from that line on; an `--until` that exists only before
the end of the `--from` match names the last place before that end, and still gives the
closest line after it, past the line of the match when the anchor sits on it, unless no line
is left. An old text of blank lines only says it has no non-blank line.

```
$ kit replace r.rs --old 'let x = "b";' --new z
kit: nothing written: r.rs: no match; closest line 2: "    let x = \"a\";"

$ kit replace m.py --from "    def is_current" --until "    def done" --new-file m.txt
kit: nothing written: m.py: --until 'def done' not found after --from at line 2; closest line 5: "    def complete(self):"

$ kit replace a.txt b.txt --old alpha --new ALPHA
a.txt: 2
b.txt: 0
total: 2 in 1 file
kit: nothing written: b.txt: no match; no line is close to it

$ kit replace a.txt --old alpha --new ALPHA --old beta --new BETA --count 1
a.txt: 1 (pairs: 1, 0)
total: 1 in 1 file
kit: nothing written: pair 2 'beta': a.txt: expected 1 matches, found 0; no line is close to it
```

On success it prints `path: N` per file with matches, with `(pairs: …)` when the call has
several, and a total. A file whose text ends up as it was, such as with `--old a --new b --old
b --new a`, is not written, so it keeps its inode and hard links; on success its line ends
with `, text unchanged, not written`. The total counts only the files kit writes, or would
write, and their matches. kit writes every changed file to a
temporary file next to it, as `kit img` does, and renames them over the files only when all
are written; a write that fails, such as a read-only folder or a full disk, removes the
temporary files, writes nothing and exits 1, and so does a failure of the first rename. If a
rename fails after others, kit lists the files it wrote before the error. `--json` prints the
files with their counts (and a `pairs` array of each pair's count when the call has several,
and `"unchanged": true` for a file whose text ended up as it was), the total and whether kit
wrote any file; bytes of a file name that are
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
