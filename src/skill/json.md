# kit json

Values, the shape and the key differences of JSON and TOML, in place of `python3 -c 'import json; d=json.load(open(F)); print(d[...])'`, `tomllib` one-liners, `git show REV:F.json | python3 …` and `… --json | python3 -c`. It only reads.

Flags:

- `kit json SOURCE [PATH...]`: SOURCE is a file, `-` for stdin, or `REV:PATH` for a file in a git revision (`origin/main:package.json`). The format comes from the extension (`.json`, `.jsonl`, `.toml`), else from the text; JSON Lines read as an array. Without a PATH the whole value prints.
- PATH: dotted keys `a.b`, `[N]` and `[-1]` for an element, `[]` for every element (`items[].id`), `"a.b"` for a key with dots (`"en.US".title`); a leading `.` as in jq is fine. After `[]` the elements without the key are skipped, so a key `--shape` marks `in N of M` still picks.
- `--shape` on `kit json`: one line per place under each PATH instead of values: path, type, sizes (keys, items, chars) and `in N of M` for a key some objects lack; the paths it prints are valid PATHs.
- `--keys` on `kit json`: the keys of the object at each PATH, one per line; of an array of objects, the keys any of them has. A PATH that reaches no object exits 1.
- `--keys-diff A B` on `kit json`: the nested keys one source has and the other lacks, as for locale files `en.json` and `ru.json`; a missing object is one line with the number of keys under it. Exits 1 when the keys differ. Takes no SOURCE or PATH.
- `--format json|toml` on `kit json`: read as this format, for stdin or an odd extension.
- `--max-bytes N` on `kit json`: cut the text at N bytes (default 8192, `0` for all) in whole lines; the last line says how much was cut and the `--max-bytes` that prints it all.

Output: one PATH without `[]` prints its value whole, a string raw and an object or array as indented JSON. A `[]` or several PATHs print one value per line as compact JSON, a string quoted, after its concrete path (`items[3].id: 5`) when there are several PATHs. Empty input exits 1. `--json` prints `{source, format, values: [{path, value}]}`, the `--shape` rows or the `--keys-diff` lists, uncut.

Invocations:

- `kit json package.json scripts dependencies.react`
- `kit json openapi.json components.schemas.User --shape`
- `kit json HEAD~1:locales/en.json nav.title`
- `kit json --keys-diff locales/en.json locales/ar.json`
- `kit json pyproject.toml project.dependencies`
- `kit json - number` reads stdin, for output a pipe already carries; a kit command with `--json` usually has a saved file or a flag that prints the field.

Mistakes and the form that works:

- A PATH that reaches nothing exits 1 and names the keys that are there (the first 20), and a malformed PATH exits 2, as with `--field`; an index past the end names the length. Read them, or run `--shape`, instead of guessing again.
- `jq` filters (`.[] | select(...)`, `map`, `keys`) are not PATHs: pick the field with `[]` and filter the lines, or use `--keys` for the keys and `--shape` for the structure.
- Object keys print in sorted order, not the file's.
