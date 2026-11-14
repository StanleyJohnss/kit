# kit test --detach, kit run --detach, kit wait --run — background runs

About 29 of 40 `sleep` calls looked at on box waited for a background `kit test` or build: the
agent started the run with `&`, looped `until grep -q '^EXIT' F; do sleep 5; done` under
`timeout 225` and read the log's tail. Box made 505 `sleep` calls over 13.4 hours of waiting.
In acme-dashboard `kit test` takes 4.9 minutes at p90, and a subagent keeps each wait under 4
minutes, or its cache goes cold. A detached run and `kit wait --run` replace the loop with two
commands, each bounded.

**`kit test … --detach`** and **`kit run --detach -- PROGRAM ARGS`** start the same call in the
background and print one line at once:

```
$ kit test --changed --detach
test-152840 started, usually 5 min, log runtime/kit/detached/test-152840.log; wait with: kit wait --run test-152840
```

- The run is kit itself, started again with the same arguments without `--detach`, from the same
  directory: it takes the same slots, prints the same stage lines and records its results in the
  repository's record of runs for `kit pr open --checks` and `kit pr merge` as a foreground
  `kit test` does.
- It runs in a process group of its own, with a pidfile `detached-ID` in kit's state directory,
  stdin from `/dev/null` and stdout and stderr in the log, `detached/ID.log` in kit's output
  directory. With `--json` the line is `{id, log, pid, usual}`, and the run's own output in the
  log is JSON too.
- The id is the command and the local time, `test-HHMMSS` or `run-HHMMSS`, with `-2`, `-3` for a
  second run in the same second.
- `usually` is how long the stages that will run take by their usual durations
  (`kit test --plan`), `--jobs` at a time: the longest first, each into the lane that frees
  first, needs and locks left out; it is left out when none has one, and for `kit run`.
- `kit test --detach` first picks its stages as a foreground run does: a run with nothing to do
  (`no changes against origin/main`, `no stage matches …`) prints that and starts nothing. It
  does not go with `--plan` or `--unaffected` (exit 2), which run nothing. `kit run --detach`
  checks first that the program exists (exit 3).
- What the run knows of itself, `<state>/detached/ID.json` (the call, its worktree, log and
  start) and `ID.exit` (its exit code and seconds, written as it ends), stays for 7 days; the
  next `--detach` removes older ones with their logs.

A foreground `kit test` whose stages usually take longer than 4 minutes in all, reckoned as
`usually` is, prints, as its first line, the form that does not hold the agent:
`usually 5 min: kit test --changed --detach, then kit wait --run`. kit itself does not go to the
background, and a detached run does not print the line into its log.

**`kit wait --run [ID]`** waits until the run ends, for `--timeout` seconds, 230 by default,
checking every 200 ms, and prints what the call would have printed in the foreground: the
first and last 40 lines of its log (stage lines and summary for `kit test`; the head and tail of
the program's output and its summary line for `kit run`), then a last line
`ID exited N after Ss`. It exits with the run's code N. That last line tells a run whose own
code is 124 or 2 from a run that still goes on, whose last line is the `still runs` one below,
and from a bad call of `kit wait`, which prints a usage error and no log.

- Without ID it takes the one run that goes on in this worktree (the git worktree root, or the
  folder outside git), and when none goes on, the last one that ran there. With several going on
  it lists them, one line each, and exits 2; with no run there it exits 2.
- A run that ended is printed at once, as many times as asked.
- At the timeout it prints the log so far (the stages that ended), a `running:` line for each
  stage that runs, or the program of `kit run`, with how long it runs and the last line of its
  log, and on stderr, as its last line, the command for the next wait; it exits 124, as GNU
  `timeout` does:

```
$ kit wait --run --timeout 3
running: sh -c 'echo first; sleep 20' for 3s, last line: first
kit: run-152847 still runs after 3s; wait again: kit wait --run run-152847
```

- A run that ended without writing its exit code, killed by SIGKILL or a crash of kit, exits 1
  with `ID ended without an exit code`.
- `--json` prints `id`, `command`, `log`, `state` (`running`, `exited` or `lost`), `exit`,
  `seconds`, `shown` (the lines printed) and `inside` (`name`, `seconds` and `last` per stage or
  program that runs).
- `--run` goes with `--timeout` alone; `--host`, `--status`, `--contains`, `--match`, `--quiet`,
  `--nonempty` and `--tail` exit 2.

A run stops by its process group: SIGTERM, which `kit test` and `kit run` answer by stopping
their stages or program, then SIGKILL after 10 seconds. `kit task land` stops the runs of the
worktree it removes, a `stopped detached run ID` step each (`kept` with the error when the
group outlives SIGKILL, and the worktree stays), and `kit slots` lists the runs that go on, a
`detached ID running 75s: kit test --changed in /path` line each (`detached` in `--json`:
`id`, `state`, `command`, `root`, `started` in seconds since the epoch and `pid` per run).

```
$ kit run --detach -- cargo build --release
$ kit test --changed --detach
$ kit wait --run
$ kit wait --run test-152840 --timeout 120
```
