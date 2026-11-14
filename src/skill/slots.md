# kit slots

- `kit slots`: load, memory and the holders of kit's slots and the project's locks, to tell a wait from a hang.
- The first line is load, cores, available memory and swap; then `browser`, `test` and `video` slots held of their capacity; then one line per holder (`browser-0 pid 1234 2m kit shot … in /path`), `kit port` leases, the locks of `[slots] locks` and the detached runs that go on (`detached test-152840 running 75s: kit test --changed in /path`). A holder shown as `gone` has died; its lock frees when the processes it started end.
- `kit slots` only reads and exits 0; `--json` prints `load`, `cores`, `memory`, `kinds`, `locks` and `detached` (`id`, `state`, `command`, `root`, `started`, `pid` per run); `--field 'locks[].command'` picks one as text.

kit.toml:

- `[slots] locks = ["runtime/locks/*.lock"]`: lock files of the project's own scripts to list, relative to the project root; a glob matches files and skips `.git`, `node_modules` and `target`.

Invocations:

- `kit slots`: when `kit shot`, `kit test` or `kit film render` seems stuck, to see who holds the slot and for how long.

Mistakes:

- Killing a holder to free a slot: it may belong to another session's run. Wait for it with `kit wait --pid PID`, or lower your own parallelism.
- Treating a quiet `kit shot` as a hang before looking here: it waits for a browser slot up to its `--timeout`.
