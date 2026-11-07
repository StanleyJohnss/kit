# kit replace

- `kit replace PATH... (--old TEXT | --old-file F) (--new TEXT | --new-file F) [--regex] [--count N]`: all-or-nothing text replacement instead of `sed -i` or an edit script; repeat the pair for several edits in order (`--count` per pair), or `kit replace PATH... --pairs F.toml` (`[[pair]]` old, new, count, regex).
- `kit replace DOC.md --section '## Heading' --new-file F`: a Markdown section, heading included.
