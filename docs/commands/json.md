# kit json — values of JSON and TOML

`kit json` reads a value, the structure or the key differences of a JSON or TOML document in
one command. On box about 1,135 of 2,355 Python calls that edit nothing read JSON or TOML or
parse JSON from a pipe, and 63 more are `git show REV:file.json`; a mistake in such a one-liner
(a missing key, a list where a dict was expected) costs another attempt. In the 14 days to
2026-11-14, `kit sessions cmds --all` found 997 commands with `json.load`, 618 of them
`json.load(open(…))`, and 132 `git show REV:….json`, against 2 commands each that read YAML
or CSV through Python, so `kit json` reads neither.

It is a reading command: it never writes a file.

## Sources and formats

- **`kit json SOURCE [PATH...] [--format json|toml] [--max-bytes 8192]`** prints the values
  at the PATHs, or the whole value without one.
- SOURCE is a file (relative to the current directory, or to `--project`), `-` for stdin, or
  `REV:PATH` for a file as it is in a git revision, read with `git show REV:PATH` from the
  current directory, so PATH is relative to the repository root unless it starts with `./`. A
  file that exists wins over the `REV:PATH` reading of the same name. A missing file or
  revision exits 2 with git's reason, and so does a REV starting with `-`. Empty or blank
  input exits 1 with `no input, the text is empty`, as a document that does not parse does.
- The format comes from `--format`, else the extension (`.toml`; `.json`, `.jsonl`,
  `.ndjson`, `.geojson`, `.har`), else the text: JSON if it parses, else TOML; when neither
  parses the error is that of the format the text looks like (`{`, `[` or `"` first: JSON).
  Several JSON values one after another (JSON Lines) read as an array of them. A leading BOM is
  skipped. TOML dates become their text, and a non-finite float its text.
- Object keys come out sorted, since `serde_json` keeps no order here.

## Paths

A PATH is dotted keys, `[N]` for an element (`[-1]` the last), `[]` for every element, and
`"…"` for a key holding `.`, `[` or `"` (`\"` and `\\` inside). A leading `.` is allowed, as jq
writes it, and `.` alone is the whole value. Examples: `components.schemas.User`,
`items[].id`, `releases[-1].tag`, `"en.US".title`. A malformed PATH exits 2.

After a `[]` an element the rest of the PATH does not fit is skipped, so `items[].x` prints
the `x` of the elements that have one, the rows `--shape` marks `in 1 of 2`. A PATH that
reaches nothing exits 1 and says where it stopped: `no key "x" at nav; keys: about, home` (the
first 20 keys, and how many more), `no [5] at items: 3 items`, or `no key "id" at items[0]: it
is a string`.

The `--field PATH` flag of the `--json` commands reads the same syntax through the same module
(`src/field.rs`), with the same exit codes.

## Output

- One PATH without `[]` prints its value whole: a string raw, a number, bool or null as JSON,
  an object or array as indented JSON.
- A `[]` or several PATHs print one value per line as compact JSON, a string quoted, so a line
  break inside it cannot split a value; a `[]` does so even when it reaches one element. With
  several PATHs each line starts with the concrete path: `items[3].id: 5`.
- **`--max-bytes N`** (default 8192, `0` for all, as in `kit issue show`) cuts the text at N bytes in whole lines, or inside the
  first line when it alone is longer, and ends with a line naming the limit, what is left in
  bytes and lines, and the `--max-bytes` that prints it all:
  `[cut at the 8 KB limit, 133 KB in 12961 lines left: --max-bytes 144365 prints all; --shape
  for the structure, or a PATH]`.
- `--json` prints `{"source", "format", "values": [{"path", "value"}]}` uncut; the path of
  the whole value is `.`.

## The shape

**`kit json SOURCE [PATH...] --shape`** prints one line per place under each PATH instead of
its values: the path, padded to 40 characters, and what is there. The elements of an array
merge under `[]`, and a key's values merge across the objects that hold it, so a list of 13,736
transcript entries is one row per distinct key path. Each row names every type found there,
joined by ` | `, with sizes: `object of 3-25 keys`, `array of 0-5`, `string of 7-1066 chars`,
`number`, `bool`, `null`; a key that some objects lack adds `, in 720 of 13736`. The paths in
the rows are valid PATHs. The text is cut at `--max-bytes` like values; `--json` prints the
rows as `[{"path", "shape"}]` uncut.

```
.                      object of 3 keys
dependencies           object of 30 keys
dependencies.clap      object of 2 keys
dependencies.clap.features    array of 1
dependencies.clap.features[]  string of 6 chars
```

## Keys

**`kit json SOURCE [PATH...] --keys`** prints the keys of the object at each PATH, one per
line, sorted as everywhere in `kit json`; of an array, the keys any of its objects has, so
`kit json runs.jsonl --keys` names the fields of JSON Lines records. Several PATHs, or a
`[]`, print the union of the keys of every object they reach. A PATH that reaches no object
exits 1, even when another PATH reaches one (`no keys at name: not an object or an array of
objects`). The text is cut at `--max-bytes` like values; `--json` prints the keys as an array
uncut. It goes with neither
`--shape`, which prints the nested keys with their types, nor `--keys-diff`.

## Key differences

**`kit json --keys-diff A B [--format F] [--max-bytes N]`** compares the nested keys of two
sources, each a file, `-` or `REV:PATH`: locale files such as `en.json`, `ru.json` and
`ar.json`, or a config against its committed version. It takes no SOURCE or PATH. Keys nest
through objects, and the elements of an array merge under `[]`; values are not compared.

The first line counts the keys of each side and the places only one has; then one line per
place: `only in en.json: nav.about`, or for a missing object or array of objects one line with
the keys under it, `only in ru.json: footer (3 keys under it)`. It exits 1 when any place
differs, 0 when the keys match. `--json` prints `{"a", "b", "a_keys", "b_keys", "only_a":
[{"path", "keys_under"}], "only_b"}` uncut.
