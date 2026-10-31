# kit skill

`kit skill` prints the text of the `kit` skill for agents, built into the binary from
`src/skill.md`: what kit is, the output directories and exit codes, the hatch rule, and one
line per command with its flags. `--json` prints it as `{"text": "…"}`. It needs no project,
so a broken `kit.toml` or a `--project` that names no directory does not touch it.

The skill file in agent-config keeps its front matter, whose description decides when the
skill loads, and a body that tells the agent to run `kit skill` first, and to update kit when
the command is unknown, so an agent reads the text of the kit it runs, on box and on the Mac
alike, even when the two machines' builds differ. The body shrinks to that only once every
machine runs a kit that has `kit skill`.

A PR that adds or changes a command or flag changes its line in `src/skill.md` in the same
diff. A test in `cargo test` (the `test` stage of `kit test`) reads the text's code spans line
by line and fails when:

- a command, such as `kit pr merge`, is in no span that documents it, or one of its long
  flags is in none of them. A span that starts with the command and goes on documents it,
  wherever it stands in a line (`kit img slice FILE... --scale 0.5`). A line without such a
  span documents the flags of its head, the part before its first colon outside a span, for
  each command the head names alone (`` `--clock ISO` on `kit shot`: ``) or as a sibling
  after a subcommand (`` `kit film render`, `stills` and `sound` take `--param` ``). Other
  flag spans document nothing;
- a line has an odd number of backticks (a span that wraps, or a fence, which the text does
  without; it uses no double backticks either), or the text reaches 16,000 bytes: every
  session that loads the skill reads all of it.

`--help`, `--version`, `--json`, `--project`, `--out` and `--timeout`, which most commands
share, are named once at the top. Hidden commands are left out, and so are groups such as
`kit pr` that need a subcommand and have no flags of their own; `kit deploy`, which runs
alone, is checked.
