# kit dev

- `kit dev start [NAME] [--open]`: the `[dev]` server on a free port, ready when it prints the URL; a second start reuses it. `kit dev serve DIR --port {port}` as `[dev] command` serves a static folder.
- `kit dev stop [NAME]`: stops its process group; never use `pkill -f`. A server `--serve` started stays warm and stops by itself after 10 min unused (`KIT_DEV_IDLE` seconds); `kit dev start` on it keeps it until `kit dev stop`; `kit task land` stops the worktree's servers.
- `kit dev stop --port N [--force]`: stops what listens on loopback port N, found by its socket, by process group (SIGTERM, SIGKILL after 5 s); a group that holds your shell stops without it. Another worktree's listener needs `--force`; a container-published port (docker, Docker Desktop, podman, Lima) is named with its container (`docker stop`, or `kit db scratch stop NAME`). Exit 1 naming the pid, folder (`another worktree's` when it is) and parent when anything listens on the port again within 1 s of the stop while a parent of what it stopped still runs (a supervisor, or another process). Use it in place of `pkill -f PATTERN`, which kills your own shell.
- `kit dev ls [--all]`: the dev servers of every worktree, with how long each warm one has been idle and when it stops; with `--all` every loopback listener too.
- `kit dev list` is `kit dev ls`.
