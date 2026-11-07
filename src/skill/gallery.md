# kit gallery

- `kit gallery DIR|FILES... [--title TEXT] [--meta FILE] [--css FILE]`: one page of options A, B, C for the owner to pick from; open it with `show PATH` on box, `open PATH` on the Mac.
- The inputs are PNG, JPEG, WebP and SVG files and HTML fragments, or folders of them; the page carries everything in itself. Options are lettered A, B, C … in the order given (a folder's by name, `v2` before `v10`) and named by file stem. `--out FILE|DIR` sets the `.html` file; the result line is `PATH N options SIZE`.
- `--title TEXT` wins over `meta.json`'s title. `--css FILE` (repeatable) is put before each HTML fragment's own styles. An image up to 128 px is an icon: shown large and at 16, 24, 32 and 48 px on light and dark.
- `--meta FILE`, else `meta.json` in the first option's folder: `title`, and `options` keyed by file path relative to it, each with `name`, `notes`, `rank` (ranked options first), `swatches` (`#hex` chips) and `wordmark` (`text` and a `font` file).

Invocations:

- `kit gallery design/logos --title "Logo marks"`
- `kit gallery a.svg b.svg c.svg --meta runtime/meta.json`
- `kit gallery variants/*.html --css base.css`, then `show` the printed path.

Mistakes:

- Describing options in prose or sending ten screenshots one by one: build one page and show it.
- A `meta.json` key that names no file, or a bad colour, exits 2 naming the key.
- Forgetting `show PATH` on box: the owner opens nothing until you show it.
