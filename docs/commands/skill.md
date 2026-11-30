# kit skill

`kit skill` prints the core of the `kit` skill for agents, built into the binary from
`src/skill.md`: what kit is for, the conventions (one command per operation, output, exit
codes, where results go, the project and `kit.toml`), the shared flags, the hatch rule (with
the `kit issue file --repo REPO` line for what a hatch covered only when the machine settings
set `[reports] repo`, [commands.md](../commands.md)), one line per command with its subcommands or main flags, and the names agents guess that do not
exist. It tells the agent to run `kit skill CMD` before its first use of a command in a
session.

`kit skill NAME` prints the sheet of the top-level command NAME as typed (`shot`, `pr`,
`issue`, `task`, `sessions`, …), from `src/skill/NAME.md`: each subcommand and flag with a
line, the `kit.toml` keys the command reads, invocations of the kind agents run, and the
mistakes agents make with the form that works. `kit skill steps` prints the grammar of the
steps files `kit shot --steps` reads, from `src/skill/steps.md`: every action and check key
with a line, and the selector rule. Every visible top-level command has a sheet. A name with
no sheet exits 2 and lists the sheets. `--json` prints `{"text": "…"}` for the core and
`{"name": "…", "text": "…"}` for a sheet. `kit skill` needs no project, so a broken
`kit.toml` or a `--project` that names no directory does not touch it.

The sheets summarize docs/commands/; the files there stay the specification. Other code can
read a sheet with `skill::sheet(NAME)`.

A usage error (exit 2) ends with a pointer to the sheet: `kit: see kit skill replace`. kit
reads the top-level command from its arguments before clap parses them (the first word that is
neither a flag nor the value of `--project`), so the pointer follows clap's own errors, an
unknown flag or subcommand or a missing argument, and every `output::usage` error of a
command, a new one included. A first word that names no command points clap's errors to the
core, `kit: see kit skill`; `kit steps` and an error about a steps file point to
`kit skill steps` (`output::usage_steps`). `kit skill`'s own errors end with the list of the
sheets instead. An error that says there is no project here, or about `--project` or a
`kit.toml` that cannot be read or does not parse (`output::usage_project`), has no pointer,
since the sheet says nothing about it; an error about a setting or about stages, such as
`[db]` with both host and container or a `kit.toml` with no `[test.NAME]` stages, keeps the
pointer, since the sheets document those exits. The error carries where its pointer leads, and
the pointer goes straight to stderr, so it stays out of the journal and of
`kit issue file --last`. After an unknown subcommand or argument clap suggests no similar
name for, the line that gives the `kit issue file --last ID` command follows it
([issue.md](issue.md)). `--help` and
`--version` print and exit as clap makes them.

The skill file in agent-config keeps its front matter, whose description decides when the
skill loads, and a body that tells the agent to run `kit skill` first, and to update kit when
the command is unknown, so an agent reads the text of the kit it runs, on box and on the Mac
alike, even when the two machines' builds differ.

A PR that adds or changes a command or flag changes its sheet in the same diff, or the core
when the command's line there changes. A test in `cargo test` (the `test` stage of `kit test`)
reads the code spans of the core and of each command's sheet line by line and fails when:

- a command, such as `kit pr merge`, is in no span of its sheet that documents it, or one of
  its long flags is in none of them; the core's line is a summary and counts for nothing. A span that starts with the command and
  goes on documents it, wherever it stands in a list item (`kit img slice FILE... --scale 0.5`).
  An item without such a span documents the flags of its head, the part before its first
  colon outside a span, for each command the head names alone (`` `--clock ISO` on `kit shot`: ``)
  or as a sibling after a subcommand (`` `kit film render`, `stills` and `sound` take `--param` ``).
  Other flag spans and prose document nothing, so a line about several commands, such as the
  `--clock` line of `kit shot`, `kit probe` and `kit site check`, stands in each of their
  sheets;
- the `--wait-for`, `--clock` or `--engine` item differs between the sheets of the commands its
  head names, or one of them lacks it;
- a visible top-level command has no sheet, or a sheet but `steps` names no visible command;
- a line of the core or a sheet has an odd number of backticks (a span that wraps, or a fence,
  which the text does without; it uses no double backticks either);
- the core reaches 6,000 bytes, a sheet 7,000, or the steps sheet 8,500: every session that
  loads the skill reads the core, and the sheets of the commands it uses. The caps sit a little
  above the sizes, so a sheet grows by a choice made in the test.

`--help`, `--version`, `--json`, `--project`, `--out` and `--timeout`, which most commands
share, are named once in the core. Hidden commands and aliases are left out, and so are
groups such as `kit pr` that need a subcommand and have no flags of their own; `kit deploy`,
which runs alone, is checked.
