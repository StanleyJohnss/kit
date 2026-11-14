# kit run

- `kit run [--timeout S] [--lines N] -- PROGRAM ARGS...`: a long build or test with its whole output in a log and the first and last lines printed, instead of `| tail` or `| head` (no shell).
- The whole output goes to `--out FILE`, else `run/PROGRAM-TIME.log` in kit's output directory; its path is printed, so read the log with `grep -n` instead of rerunning. The exit code is the program's.
- `kit run --detach -- PROGRAM ARGS` starts the run in the background and prints at once its id and log: `run-152847 started, log …; wait with: kit wait --run run-152847`. `kit wait --run` prints the result and exits with the run's code.
- `--lines N` prints N lines, the first half and the last half (80 by default).
- `--timeout S` (540 by default) stops the program with SIGINT, SIGTERM 3 s later and SIGKILL at 5 s; raise it for a long build.
- `--project DIR` and `--json` go before the `--`; every word after it belongs to the program. No shell runs the words: for a pipe or `&&` write `kit run -- sh -c 'A && B'`.

Invocations:

- `kit run -- cargo test skill`
- `kit run --timeout 1500 --lines 120 -- pnpm build`
- `kit run -- sh -c 'cd web && pnpm test'`: a `cd` or a pipe needs `sh -c`.

Mistakes:

- `cargo test 2>&1 | tail -30` hides the log and reruns when you need more; `kit run -- cargo test` keeps the log to read.
- `kit run cargo test` without `--`: exit 2; the program goes after `--`.
- Running the whole project's tests by hand: `kit test --changed` picks the stages a change touches, and `kit run` is for a command that is not a stage.
- Reading the head and tail only: the cause of a failure can sit in the middle; open the log path it printed, with `grep -n` on it.
