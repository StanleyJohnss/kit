# kit skill

- `kit skill`: the core: what kit is for, its conventions and one line per command.
- `kit skill NAME`: the sheet of the command NAME as typed (`kit skill shot`, `kit skill pr`), with every subcommand and flag; `kit skill steps` is the grammar of `kit shot --steps` files. An unknown name exits 2 and lists the sheets.
- `kit skill [NAME] --json`: `{"text"}` for the core, `{"name", "text"}` for a sheet. `--field PATH` on any command prints fields of its JSON as text (`kit skill`, Conventions).

The text is built into the binary, so it matches the kit that runs it. A command or flag that a sheet names and kit refuses means an older kit: update it.
