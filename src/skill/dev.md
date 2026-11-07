# kit dev

- `kit dev start [NAME] [--open]`: the `[dev]` server on a free port, ready when it prints the URL; a second start reuses it. `kit dev serve DIR --port {port}` as `[dev] command` serves a static folder.
- `kit dev stop [NAME]`: stops its process group; never use `pkill -f`.
- `kit dev ls [--all]`: the dev servers of every worktree, with `--all` every loopback listener too.
- `kit dev list` is `kit dev ls`.
