# kit code

- `kit code show REF... [--at REV] [--context 20] [--max-bytes N]`: numbered lines of any text file, several ranges and files per call, instead of `sed -n 'A,Bp' F`, `cat -n` and `git show REV:F | sed -n`. A REF is `PATH:FROM-TO`, `PATH:LINE` (20 lines on each side, `--context N`), `PATH` (the whole file), each also `REV:PATH...` (`origin/main:src/a.rs:10-40`); `rg -n`'s `PATH:LINE:text` works as it is. PATH may be absolute or `~/`, into another checkout: its own repository resolves REV.
- `--at REV` reads every REF without its own REV at that commit. Ranges of one file that overlap or touch print once; files print in the order given.
- Output: a `[REV:]PATH:FROM-TO  of N lines` header per range, then `  123  text` lines; past the 16 KB limit (`--max-bytes`) a last line names the `kit code show` command for the rest. A ref git cannot resolve or a missing path exits 2 naming it. It only reads: no checkout, no temp copies.
- Batch what you know into one call: `kit code show src/a.rs:10-60 src/b.rs:200 origin/main:src/a.rs:10-60`. A Markdown doc's section by heading is `kit docs show`.
