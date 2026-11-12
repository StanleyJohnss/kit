# kit run — builds and tests with their whole output

**`run [--out F] [--timeout 540] [--lines 80] -- PROGRAM [ARGS...]`** runs a program, such as
a build, a linter or a test suite, saves its whole output and prints its first and last lines.
It replaces `cargo build 2>&1 | tail -40`, whose cut drops the errors in the middle and sends
the agent to run the build again.

- PROGRAM runs directly, without a shell, with kit's environment unchanged and stdin from
  `/dev/null`. A name without `/` is looked up on PATH, a path is taken from the directory the
  program runs in, and kit starts the file it found, with PROGRAM as given for its name. The
  directory is the current one, or DIR with `--project DIR` (a project NAME too: its folder),
  for sessions that refuse `cd`,
  the same DIR kit finds the project and its `kit.toml` from; a DIR that is gone by the start
  exits 2.
  Pipes, `&&` and redirections need `-- sh -c '...'`. Everything after `--` goes to the
  program, its options too.
- stdout and stderr go, in the order the program wrote them, to one file: `--out F`, a new
  file, else `run/PROGRAM-YYYYMMDD-HHMMSS[-N].log` in kit's output directory, named the way
  `ssh run` names its logs (`./target/debug/kit` gives `kit-…`). kit replaces no file: an
  `--out` that exists, also as a directory or a symbolic link, exits 2 with
  `--out F: exists; kit writes only a new file, try F-2` (the next free name, `home-2.png` for
  `home.png`) before the program starts, and so does one
  that ends in `/` or has a file where a directory of its path would be. When the program
  fails to start, kit removes the file it created, so the same `--out` works again. kit prints all
  the lines when there are at most `--lines`, else the first half and the last half around a
  line naming the file, each line cut to 200 characters, then a summary line. When the
  program failed (an exit other than 0, a signal or the timeout), kit prints under the line
  that names the file the cut lines that report an error, with their line numbers in the file
  (`  1234: error[E0425]: ...`), at most a quarter of `--lines` and at least 10, each with
  the `-->` location that follows it, then `[N more error lines in FILE]` for the rest, a
  location not counted. Once the list is full, or 10,000 style findings (below) went past
  theirs, kit checks no more cut lines and says so: `[N more error lines up to line M of FILE,
  not checked past it]`, or `[not checked for errors past line M of FILE]`. kit
  strips terminal escape sequences (colours, charset switches) from every line it prints, and
  from error lines before it matches them. The patterns cover cargo and rustc (`error:`,
  `error[E…]:`, the `--> file:line` right after one, `panicked at`), Python (`Traceback`,
  `…Error:`, pytest's `E   ` and `FAILED`, and ruff, flake8 and pylint findings,
  `file:line:col: CODE`, or ruff's `CODE message` when a `-->` follows it; style findings,
  pylint's `C` and `R` codes, ruff's `PLC` and `PLR`, and pycodestyle's `E1`–`E7` and `W`,
  take only the room the others leave), Jest and Playwright (indented `Error:`), go (`--- FAIL:`, `file.go:line:col:`), tsc (`error TS…:`),
  eslint, gcc and clang (`: error:`), and the `FAIL` and `ERROR` lines of test runners. A
  `-->` right after an error printed before the cut is listed too:

```
$ kit run --lines 10 -- cargo clippy --all-targets -- -D warnings
   Compiling unicode-ident v1.0.27
    Checking cfg-if v1.0.5
    Checking memchr v2.8.3
    Checking once_cell v1.21.4
    Checking stable_deref_trait v1.2.1
[202 lines cut, all of them in $CLAUDE_JOB_DIR/tmp/kit/run/cargo-20261030-164412.log]
    Checking tower-http v0.6.11
    Checking reqwest v0.13.5
    Checking chromiumoxide v0.9.1
    Checking kit v0.1.0 (/Users/me/dev/toolkit)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 55.70s
cargo exit 0 after 55.8s: 212 lines, 7 KB in $CLAUDE_JOB_DIR/tmp/kit/run/cargo-20261030-164412.log
```

- The program runs in a process group of its own, with a pidfile in kit's state directory.
  After `--timeout` seconds, or on Ctrl-C, SIGTERM or SIGHUP, kit sends the group SIGINT, as
  a Ctrl-C would send, SIGTERM at 3 s and SIGKILL to what is left at 5 s. When the program
  exits by itself, background processes it left keep running, such as the sccache server a
  `cargo build` starts. The `--timeout` clock starts with the program. A timeout prints `cargo stopped after 540s`
  in the summary and exits 1; a signal exits 128 + the signal. The default of 540 seconds
  fits builds and test suites and stays within the 10 minutes Claude Code gives a foreground
  command. On Linux the program itself dies with kit, but only the program: a kit killed with
  SIGKILL leaves what it started running, also on Linux, and so does a setuid program, which
  drops that link. The next `kit run` stops such a group. One it cannot stop, such as a sudo
  child's, and a pidfile it cannot read, it reports once and forgets, and runs the program
  anyway.
- The exit code is 0 when the program exits 0, else 1 with `kit: cargo exited with 101` (or
  `killed by signal 9`) on stderr. A program that is not found, or whose `#!` line names an
  interpreter that is missing, exits 3; one that cannot start for another reason, such as a
  file without execute permission, exits 1. `--json` prints `program`, `args`, `cwd`, `exit`,
  `signal` (the one that killed the program), `timed_out`, `seconds`, `output`, `lines`,
  `bytes`, the `shown` lines (without the error lines) and the cut middle's `errors` (`line`,
  `text`), with `more_errors` past their limit and `scanned_to`, the last line checked, when
  kit stopped checking early.
