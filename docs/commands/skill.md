# kit skill

`kit skill` prints the text of the `kit` skill for agents, built into the binary from
`src/skill.md`: what kit is, the output directories and exit codes, the hatch rule, and one
line per command with its main flags. `--json` prints it as `{"text": "…"}`. The skill file in
agent-config keeps only its front matter, whose description decides when the skill loads, and
a line that tells the agent to run `kit skill` first, so an agent reads the text of the kit it
runs, on box and on the Mac alike, even when the two machines' builds differ.

A PR that adds or changes a command or flag changes its line in `src/skill.md` in the same
diff. A test in `cargo test` (the `test` stage of `kit test`) fails when the text lacks a
command path (`kit pr merge`) or a long flag of a command in a line that names the command's
group (`kit pr`); `--help`, `--version`, `--json`, `--project`, `--out` and `--timeout`,
which most commands share, are named once at the top. Hidden commands are left out. Every
session that loads the skill reads all of it, so the text stays about 15 KB: a line names a
command's main flags with their values and its other flags by name only.
