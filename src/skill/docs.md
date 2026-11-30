# kit docs

- `kit docs show [REF...] [--section SECTION] [--search QUERY] [--no-sub]`: sections by link target (`docs/a.md#x`, `a.md#x`, `#x`), heading, `PATH:LINE`, `PATH:FROM-TO`, `--section` (heading, anchor or number, scoped to given PATHs or all docs), or `--search` (prints matching sections as `find` ranks them), instead of heading scans and `sed -n`; brief subagents with refs. A section number works as the anchor (`copy.md#7` for `## 7. Bonus`, `#2.1`), and `kit docs PATH#anchor` without `show` is `show`.
- `kit docs find QUERY... [--show [N]] [--limit 5] [--in PATH]`: the sections holding every word (prefixes, `a|b`), best first, instead of `rg` over docs.
- `kit docs toc [PATH...] [--depth N]`: the map of the docs, a file or a folder: headings, refs, lines, sizes.
- `kit docs for --changed [--base REF] | PATH... [--show]`: the sections `[[docs.rule]]` ties to changed files, to read before coding; a project without `[[docs.rule]]` in kit.toml prints one line saying so and exits 0.
- `kit docs check`: broken links and anchors, dead `[[docs.rule]]`s, docs over `[docs]` limits; exits 1 on problems.
- `--at REF` on `kit docs show`, `find`, `toc`, `for` and `check`, `--max-bytes N` on all but `check`: the docs as in a commit (`origin/main`); the 16 KB limit (`0` for all), whose cut ends in the command for the rest.
- `kit docs search` is `kit docs find`. A range of a doc is `kit docs show PATH:FROM-TO` (or `PATH#anchor`, or a heading), never `sed -n 'A,Bp' docs/X.md`; a guessed `kit docs search QUERY 2>/dev/null | grep` is `kit docs find QUERY`.
