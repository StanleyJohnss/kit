# kit replace

All-or-nothing text replacement in files, in place of `sed -i`, `perl -i` and `python3 -` heredocs with `assert s.count(old)==1; s.replace(old, new)`. It needs no Read first, so use it on a file you saw only through `sed -n` (the Edit tool refuses those with "File has not been read yet").

Flags:

- `kit replace PATH...`: files, folders (their files under git) or quoted globs such as `'docs/**/*.md'` or `'vite{,.studio}.config.ts'`.
- `--old TEXT` and `--old-file F` on `kit replace`: the text to replace; repeatable, and the two forms mix.
- `--new TEXT` and `--new-file F` on `kit replace`: the text to put in; the n-th new text goes with the n-th old text in command-line order, whichever form each one takes.
- `--from TEXT` with `--until TEXT` or `--through TEXT` on `kit replace`: replace a span, from the start of the first `--from` match to the start of the first `--until` match after it (which stays), or to the end of the `--through` match (which goes). Repeat the group for several spans, each `--from` before its `--until` or `--through`; a span call takes no `--old`.
- `--regex` on `kit replace`: the old texts, or the span anchors, are regexes; the new text may use `$1` except in a span, where it stays literal.
- `--count N` on `kit replace`: matches (spans) in all files together; a plain call needs at least one match in each file, a span call at most one span in each file, and one in each file you named.
- `--all` on `kit replace`: every match replaced (the default of a text call), and every span of a span call in place of one per file; it does not go with `--count`, `--section` or `--pairs`.
- `--pairs F.toml` on `kit replace`: `[[pair]]` (or `[[pairs]]`) tables with `old`, or `from` with one of `until` or `through`, plus `new`, `count`, `regex`; a table may be an `old` pair or a span.
- `--section '## Heading'` on `kit replace`: replace a Markdown section, heading included, with `--new-file F`.

Invocations:

- A whole method, up to the next one (the next `def` stays): `kit replace app/models.py --from '    def is_current' --until '    def complete' --new-file method.py`
- Through a closing line: `kit replace a.rs --from 'fn old\(' --through '(?m)^}\n' --regex --new-file f.rs`
- Mixed `--new` and `--new-file`: `kit replace a.ts --old 'let a = 1;' --new-file block.ts --old 'let b = 2;' --new 'let b = 3;'`
- Several edits, each with its own count or regex: `kit replace a.ts --pairs edits.toml`

Mistakes and the form that works:

- `kit replace FILE OLD NEW` and `kit replace OLD NEW FILE` run as `--old OLD --new NEW` when the file side names files as written (no globs) and the texts name none; otherwise kit exits 2 and prints the two commands it may mean.
- A scratch script that cuts between two anchors, or `assert s.count(old)==1`: use `--from`/`--until`, or `--old A --new B --count 1`.
- Two spans in one file without `--count 2` exit 1: lengthen the `--from` anchor or give `--count`.
- A miss prints the anchor not found, the file and the closest line with its number; fix the spacing or quote it shows and run again. "(only the spacing differs)" means the text is there with other spaces or indent. A regex miss gives no closest line. A later pair's miss is judged on the text the pairs before it left: "found in the file as read; pair N before it changed it" means an earlier pair consumed its text; "(in the text after pair 1)" says the closest line and its number are of that text.
- Anchors and spans take no `-file` form; put a multi-line anchor in a `--pairs` table.
