# kit wait

- `kit wait --url URL [--status N] | --port P | --file F [--nonempty] [--contains TEXT]... [--match REGEX]... [--quiet S] [--tail N] | --pid N | --gone REGEX | --changed PATH | --ref REF | --until -- PROGRAM ARGS [--host ALIAS]`: instead of `sleep`, `curl` retries and `until grep` loops; the first marker found ends the wait; `--ref origin/NAME` waits for a push, `--until` for a program to exit 0, `--host` waits on a server.
- `kit wait --run [ID]` waits for a run of `kit test --detach` or `kit run --detach` (without ID, the one that goes on in this worktree, else its last run; several are listed, exit 2), up to `--timeout` 230 by default, and prints what the call prints, a last line `ID exited N after Ss` and the run's exit code. Still running at the timeout: the stages that ended, a `running:` line per stage with its log's last line, the command to wait again, exit 124.
- `--timeout S` (30 by default) bounds every wait; on a timeout kit exits 1 and names the last thing it saw. Give a long job its own: `--timeout 600`.
- `--file F` alone waits for the file to exist. With `--contains`/`--match` it waits for a line, and a line already there ends it at once; `--quiet S` ends when F stops changing for S seconds (a job stopped writing its log); `--nonempty` needs a byte (a directory an entry); `--tail N` prints the file's last N lines after the result.
- `--changed PATH` waits for a change made after the wait starts, not for one already there; for a file that is old now, that is the next write.
- `--gone REGEX` matches command lines as `pgrep -f` does and never counts kit or its parents, so `kit wait --gone 'cargo build'` does not match itself.
- `--until -- PROGRAM ARGS` runs the program every second, with no shell, until it exits 0; pass `sh -c 'A | B'` for a pipe. Flags of kit go before the `--`.
- `--host ALIAS` runs the check of `--url`, `--port`, `--file`, `--pid`, `--gone` or `--until` on the host over ssh, every 2 seconds.
- Output is one line with what kit saw and the time (`runtime/dev.log matches /RE/ on line 7: … after 1.8s`); with `--json`: `target`, `ready`, `seconds`, `last`, `marker`, `exit`; `--field seconds` prints one as text.

Invocations:

- `kit wait --url http://localhost:4321/ --timeout 60`: a dev server answers.
- `kit wait --file runtime/dev.log --contains "ready in" --match '(?i)\berror\b' --timeout 30`: ready or failed, whichever the log shows first; read the line to see which.
- `kit wait --file runtime/job.log --quiet 5 --timeout 600 --tail 5`: a job stopped writing.
- `kit wait --until --timeout 60 -- sh -c 'curl -fsS localhost:8080/health'`: any check you would loop on.
- `kit wait --ref origin/main --timeout 900`: another branch is pushed or merged.
- `kit wait --host web --url http://127.0.0.1:8080/health --timeout 60`: a service on a server.

Mistakes:

- `kit test … &` and `until grep -q '^EXIT' F; do sleep 5; done`: start it with `--detach` and wait with `kit wait --run`, each wait under 4 minutes.
- `sleep 30; cat out.log`, `sleep N && curl …` and `until grep -q …; do sleep 1; done` run into the harness's sleep block or waste turns; use `kit wait --file out.log --contains TEXT` or `--quiet`.
- A `--contains` marker for success alone hangs to the timeout when the job fails; add the failure text as a second `--contains` or `--match`.
- `kit wait --file F --status 200`: `--status` goes with `--url`; `--contains`, `--match`, `--quiet`, `--nonempty` and `--tail` go with `--file`. Others exit 2.
- A `kit wait` after `kit dev start` or `kit shot --serve`: they already wait until the server answers.
- `kit wait 1234`, `kit wait http://…` or `kit wait --until "curl -fsS URL"`: what to wait for is a flag; kit exits 2 with the command to type (`--pid 1234` or `--url http://localhost:1234/` for a number, `--url …`, `--until -- curl -fsS URL`, `sh -c` for a line with shell syntax).
