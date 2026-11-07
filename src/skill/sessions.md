# kit sessions

- `kit sessions grep TEXT [--since 14d] [--project NAME | --all] [--in prompts,replies,commands,output] [--limit N]`: Claude Code and Codex transcript entries that hold TEXT.
- `kit sessions show SESSION [--tail N | --from N|TIME | --entry N] [--in PART] [--subagents]`: one session's entries in order, instead of a JSONL parser.
- `kit sessions cmds [--since 14d] [--project NAME | --all] [--match REGEX] [--limit N]`: shell commands by program, with error share and output size; `--match` counts a pattern's commands per day and project.
- `kit sessions scripts [--since 14d] [--project NAME | --all] [--limit N]`: the scratch scripts agents wrote and their runs.
