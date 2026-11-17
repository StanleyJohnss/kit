# kit dev, kit wait, kit port, kit slots — local runs

**`kit dev start [NAME]`** starts the project's dev server on a free port, waits until it
answers and prints its URL:

```
$ kit dev start
web http://localhost:38367/ ready after 0.2s, pid 274530, log /Users/me/.local/state/kit/logs/dev-fa7cc30fec1ddc98-web.log
$ kit dev start
web http://localhost:38367/ already running, pid 274530, log /Users/me/.local/state/kit/logs/dev-fa7cc30fec1ddc98-web.log
```

- The command comes from `[dev]` in `kit.toml`: `command` is a shell command with `{port}`
  where the port goes, `ready` the path that answers 200 once the server is ready (`/` by
  default). `[dev.servers.NAME]` adds servers of the same shape, started as `kit dev start
  NAME`; `[dev]` itself is `web`. A server's `pages`, a list of paths or `"sitemap"` as in
  `[page]`, are the pages `kit shot --pages --serve=NAME` and `kit site check --serve=NAME`
  take in place of `[page] pages`; an empty `pages = []` exits 2. A command without `{port}`
  or an unknown key exits with 2.
  ```toml
  [dev]
  command = "pnpm astro dev --port {port} --ignore-lock"
  ready = "/"
  [dev.servers.api]
  command = "uv run uvicorn app:app --port {port}"
  ready = "/health"
  [dev.servers.studio]
  command = "pnpm studio --port {port}"
  pages = ["/?scenario=main", "/history?studio=empty"]
  ```
- Without `[dev] command` kit guesses from the project: a package.json `dev` script that runs
  `astro` gets `--port {port} --ignore-lock` (Astro 7 moves itself to the background when it
  detects an agent, and `--ignore-lock` keeps it in the foreground), `next` gets
  `--port {port} --hostname 127.0.0.1` (Next listens on every interface by default), `vite`
  gets `--port {port} --strictPort`. It runs through pnpm, yarn or bun when their lock file is
  there, else `npm run dev --`. A folder with `index.html` gets
  `'<path of kit>' dev serve . --port {port}`, with the path of the running kit. A missing
  package manager exits with 3. kit guesses only when it has to start the server, so a
  running one is found even when the guess would fail now.
- The port is a free loopback port, held under a flock on `<state>/slots/port-N.lock` that the
  server inherits and holds as long as it runs, so two worktrees starting at once never pick
  the same one, even when the start that picked it is cut off. A port `kit port` leased stays
  out until its lease ends. Each start removes the port lock files nobody holds and no lease
  keeps any more.
- The server runs through `sh -c` in its own process group, with the project root as its
  directory. The group's leader is a hidden `kit dev keep`, which runs that command and stops
  the group of a warm server once it is idle (below), so a stop of the group leaves no process
  of kit's behind and no daemon runs. It exits with the command's code once the server's
  processes have all ended, so a command that exits and leaves its server running (a wrapper
  such as `sh -c 'a & wait'` or a package manager's script) keeps its keeper. On Linux the
  keeper is the subreaper of the server's orphaned descendants, and its stop also reaches the
  group of a child that left the server's group. A SIGTERM to the keeper, as `kit dev stop`
  sends, makes it stop the server the same way. When the command exits with a code other than 0
  while processes it started still run, the keeper writes the code to
  `<state>/pids/dev-<root hash>-NAME.exited`, and a start waiting for a server that has not
  answered yet fails at once as for a server that exited; a start removes the file first. Its pidfile is
  `<state>/pids/dev-<root hash>-NAME.json`, which also records the `[dev]` command and the idle
  time, and its log
  `<state>/logs/dev-<root hash>-NAME.log`, emptied at each start. The root hash is a hash of
  the project root: the worktree root, or in a sub-project its folder, so each sub-project of
  a worktree has servers of its own.
- kit waits until `http://localhost:PORT<ready>` answers 200, checking every 25 ms in the
  first second of a start and every 200 ms otherwise, for `--timeout S` seconds (120 by
  default). A request may take all the time left, since a page compiled on its first request
  can take longer than `kit wait`'s 5 seconds. When the server exits first or the time runs
  out, kit prints the last 20 lines of the log, stops the group and exits with 1. A timeout
  too large for the clock exits with 2 before anything starts.
- Starts of the same server in the same worktree take turns under a flock, which the keeper
  also takes to stop an idle server and `--compare` holds while it uses the server of its
  temporary worktree. kit prints a line when it has to wait for the flock, waits up to
  `--timeout` seconds for it and exits with 1 after that; the start's own `--timeout` counts
  from the moment it gets the flock. A second `start` waits the same way until the running
  server answers and prints its URL, so a start that was cut off before it answered is never
  reported as ready. When the server never answered, kit stops it as above. When it answered
  once (the pidfile records `"ready": true`), kit prints the log (except after a signal)
  and exits with 1 but leaves it
  running, since an agent may be using it and a compile error can fail its page for a while.
- A running server starts again, with a line on stderr that says why, when it answered once
  and its port no longer accepts connections, or when its `[dev]` command in kit.toml changed
  since it started (from or to a guessed one too). A pidfile written by a kit older than this
  records no command and counts as unchanged. A server another kit command uses at that moment
  (it holds the use flock, below) stays as it is, with a line that says so; kit then waits for
  it to answer as for any running server.
- `--open` puts the server in front of the owner through box's `show --port PORT`; where `show`
  is missing or fails, kit prints a warning and still exits with 0.
- `kit shot --serve`, `kit probe --serve` and `kit site check --serve` start `web`, and
  `--serve=NAME` the server NAME, the same way, or use the one the worktree runs at once. A
  server they start stays warm: it stops once no kit command has used it for 10 minutes
  (`KIT_DEV_IDLE` seconds when it started, 600 by default; a value that is not a number exits
  with 2), on `kit dev stop`, and on `kit task land` or `--drop` of its worktree. A command
  uses the server from the moment it finds or starts it until it ends, under a shared flock on
  `<state>/pids/dev-<root hash>-NAME.used`, so commands running at the same time share it, and
  the file's modification time is the last use. The keeper reads both every second and stops
  the group (SIGTERM, SIGKILL after 5 seconds or once the server's processes have ended) only
  when the idle time has passed and it gets that flock and the start flock alone; it removes
  the pidfile under both, so a start that waited for the flock starts a new server. A warm
  server that kit was killed in the middle of starting is kept until a later call has seen it
  answer. A warm server whose use file is missing, deleted by hand, is kept until a command
  uses it again. `kit dev start` on a warm server keeps it until `kit dev stop`, as it keeps
  the servers it starts. The server of `--compare REF` in kit's temporary worktree still stops
  after the run.

**`kit dev stop [NAME]`** sends SIGTERM to the server's keeper alone, which sends SIGTERM to the
server's group and to its children that left the group, and SIGKILL to what is left after 5
seconds. kit sends SIGKILL to the group itself only when the keeper is still there 3 seconds
after that, or, for a server a kit older than this started without a keeper, SIGTERM and then
SIGKILL after 5 seconds. It removes the pidfile when it still names that server (same pid and
start time), so a server started meanwhile keeps its own. It never matches processes by name.

**`kit dev stop --port PORT [--force]`** stops what listens on TCP port PORT at an address
loopback reaches (the listeners `ls --all` lists), for the servers `pkill -f` used to stop. kit
finds the process by its socket, never by name (on Linux the inode in `/proc/net/tcp{,6}` and
the `/proc/PID/fd` links; on the Mac `lsof`), and prints a line per process
group as it stops it: port, pid, command, folder, what it stopped (`its group`, or `the
listener and its descendants`) and how many processes ran there when the stop began, or `--json` an
array with `port`, `pid`, `command`, `folder`, `stopped`, `kit` and `descendants_only`. The
command and folder are those of each group's own lowest pid, as `ls --all` shows them, on the Mac too; each group
is judged by its own processes for the forwarder and worktree checks, and any refused group refuses the stop. A dev server of
kit stops as `kit dev stop NAME` stops it; any other group gets SIGTERM and SIGKILL to what is
left after 5 seconds. It never signals its caller: when the listener's group holds kit or one
of its ancestors, as a server started with `&` from the agent's shell does, only the listener
and its descendants stop and the line says so; a pid among them that ends and comes back as
another process during the stop is left alone (kit knows each by its start time). A listener whose folder is under a git worktree
other than the current project's repository root belongs to another agent: kit names it and
exits 1 until `--force`; a git submodule counts as the worktree of its outermost superproject,
and a folder outside any git tree, or a removed one, counts as no other worktree, and outside a project every git tree is another. It exits 1 and names what it found
when nothing listens on PORT, when the listener is a process of another uid (its pid is
unreadable: another user's, or a rootless container's under a subordinate uid), when
the listener is an ancestor of kit, and when a container port forwarder holds the port
(a process is one when the file name of its executable or of its `argv[0]` is on the list, an
argument never counts; the Mac has only `argv[0]`, from ps's `comm`, so a path with spaces stays whole; a
`podman` or `conmon` that holds the port is refused too, as podman 3's rootlessport re-executes
podman: rootless docker's `rootlessport`, `docker-proxy` and `rootlesskit`; Docker Desktop's
`com.docker.*` and `vpnkit`; podman's `podman`, `conmon`, `pasta` and `slirp4netns`; `gvproxy`; Lima's and Colima's
`limactl`, `lima-hostagent` and `colima`): it then names the container from `docker ps
--filter publish=PORT` and says to stop it with `docker stop`, or with `kit db scratch stop
NAME` for a container labelled `kit.scratch=NAME`; without a container from docker it names the
forwarder and says to stop the container with the tool that runs it. All checks run before the
first signal, so a refusal stops nothing. A group that fails to stop exits 1 after the lines of
the groups already stopped; with `--json` it then prints an object `{"stopped": [...],
"error": "..."}` instead of the array. After the stop kit looks at the port once more for
1 second, since a supervisor such as nodemon, npm, `cargo watch` or a service manager may start
the server again. It skips the look when it stopped the whole group of every server, and each is
a dev server its pidfiles register, whose keeper starts nothing again; such a server stopped in
the listener and its descendants only, because its group holds kit's shell, gets the look. If anything listens on PORT again, it exits 1 with
one line, `port N listens
again: pid X CMD in FOLDER, parent pid Y CMD`, with `(another worktree's)` after the folder when
it is in a worktree other than the current one, so that `--force` does not stop another agent's
server by mistake. The line does not say whether that is a restart or another process. A
listener of another uid alone gives a line naming another uid, `port N listens again: a process
of another uid (another user's, or a rootless container's under a subordinate uid: docker ps or
podman ps names it)`; where several share the port, one with a pid is named. NAME and `--port`
exclude each other.

**`kit dev ls`** (`kit dev list`) lists the servers of every worktree on the machine, one line each: name,
worktree, URL, pid, uptime, how long a warm server has been idle and when it stops (`idle 2m,
stops in 8m`, `in use` while a command uses it, or `idle unknown, kept until its next use`
without a use file), or `until kit dev stop` for one `kit dev start` keeps, and log. It removes the pidfiles of servers that have ended, under
the flock that starts take, and leaves the pidfile of a server a start is busy with; it never
signals a process. `--all` adds a line for every TCP listener a connection to loopback reaches
(on 127.0.0.0/8, ::1, 0.0.0.0 or ::; `::ffff:127.0.0.1` shows as 127.0.0.1), by port and
address, and then removes nothing: `4321 127.0.0.1 pid 777 node astro dev in /home/u/dev/appdock (kit dev web)`. The
command line and directory are the lowest pid's of those that hold the socket, and the
directory is shown as the nearest folder above it with `.git`, as it is when there is none,
and as `/path (deleted)` when it was removed. The mark in parentheses is `kit dev NAME` when
the process's group is that of a dev server, `kit browser`, `kit test`, `kit run` or `kit ssh`
when it is that of another running process with a kit pidfile, `kit port lock` when kit's lock
on the port is held by a process of the listener's group or of a kit group, as for a
container's port proxy of a dev server (on Linux, from `/proc/locks`; kit never takes the lock
to find out), `kit port lease` when
the port has a `kit port` lease that has not ended, and `not kit` otherwise. A socket of
a process of another uid (another user's, or a rootless container's) has the pid `-` and neither command nor folder. On Linux kit reads
`/proc/net/tcp` and `tcp6` and finds the pids through the `socket:[INODE]` links of its own
processes' descriptors, and reads the two tables once more when a socket has no pid, so a
socket that closed meanwhile is left out rather than shown as another uid's; on the Mac it runs `lsof`, which lists only the user's own sockets,
and exits 3 without it. `--json` prints the results of all three
commands as structured data; for `start` it adds `started` (whether this call started the
server) and `ready_after` (the seconds it took to answer, null when it was already running),
each server has `idle_limit` (null when it is kept until `kit dev stop`), `idle` and
`stops_in` (seconds; null when kept, in use or without a use file) and `idle_unknown` (true
without a use file, the case `idle unknown, kept until its next use`),
and `ls --all` prints `{servers, listeners}` with `port`, `address`, `pid`, `command`,
`worktree` and `kit` (null for `not kit`) for each listener, while plain `ls` keeps its array
of servers.

**`kit dev serve DIR --port P`** serves the folder DIR the way static hosting does, in the
foreground until a signal. It is meant for `[dev] command` (`kit dev serve dist --port {port}`)
and the guess above, so start it through `kit dev start`, which picks the port, logs and stops
it. Projects kept their own servers for this (appdock's `serve.mjs`, folio's `serve-out.mjs`,
Sundial's `serve.py`, written because `http.server`'s listen backlog of 5 dropped connections).

- It listens on 127.0.0.1:P and on [::1]:P where the machine has IPv6, with a backlog of 128,
  and prints `serving DIR at http://localhost:P/` once, then one line per request
  (`GET /a/ 200 3 KB`), which `kit dev start` sends to the log. It does not read kit.toml.
- HTTP/1.1 GET and HEAD with keep-alive, each connection on a thread of its own; any other
  method gets 405. A connection silent for 5 seconds is closed. A request head over 16 KiB
  gets 431 and a malformed one 400. After an error or a request with a body, the server
  answers, stops sending and reads what the client still sends for up to a second before it
  closes, so the client gets the answer.
- Paths are percent-decoded; a NUL or a `..` segment gets 400. A path that resolves, through
  symlinks too, outside DIR gets 404. A directory without the trailing slash gets a 301 to
  `path/` with the query kept, and `path/` serves `path/index.html`. An unknown path gets
  `DIR/404.html` with status 404, or a plain `Not found`.
- Every answer has `Cache-Control: no-store` and a Content-Length. Content-Type comes from the
  extension (HTML, CSS, JS, JSON, CSV, source maps, SVG, PNG, JPEG, WebP, AVIF, GIF, icons,
  fonts, MP4, WebM, MOV, MP3, M4A, Ogg, WAV, WebAssembly, PDF; `application/octet-stream`
  otherwise). A single `Range: bytes=A-B` gets 206 with that part, so videos seek; a range
  that starts past the end gets 416, and several ranges, another unit or bad syntax get the
  whole file.
- A DIR that is not a folder exits with 2, a port that cannot be bound on 127.0.0.1 or on
  [::1] with 1.

Today 46 of 87 background starts never checked readiness. Agents waited 486 times with `curl`
and 296 times with an `until grep` loop over a log. In two weeks of October 2026 they wrote 947
poll loops (`until` or `while` with `sleep`) in 33 sessions on box (acme-dashboard 543, vaultly
203) and 106 on the Mac, most of them waiting for a log to show one of several markers, such as
a ready line or an error.

**`kit wait`** waits for one thing, checking again every 200 ms (every 25 ms in the first second
for `--url`, `--port`, `--file` and `--pid`), and gives up after `--timeout S` seconds (30 by
default, 230 with `--run`):

- `--run [ID]`: a run of `kit test --detach` or `kit run --detach` ends; kit prints what the call
  prints and exits with its code, or 124 when it still runs (see [detach.md](detach.md));
- `--url U [--status N]`: the URL answers with status N (200 by default), after redirects; a
  3xx status is checked on the first answer, without following the redirect. The request goes
  through the proxy variables like curl, and `NO_PROXY` keeps localhost direct;
- `--port P`: 127.0.0.1 or ::1 accepts a TCP connection on P;
- `--file F [--contains TEXT]... [--match REGEX]...`: the file or directory exists; with
  markers, a line of the file holds one of the texts or matches one of the regular expressions
  (Rust `regex` syntax). Both flags repeat, and the wait ends at the first marker found, the
  earliest line first, then the order `--contains` before `--match`. A line ends at `\n`,
  `\r\n` or `\r`, and the unfinished last line counts once it holds a character, so an empty
  file has no lines. The first check reads the whole file, a later one only what it gained,
  and the whole file again when it shrank, another file took its name or the first or last 64
  bytes the checks read changed, as when a log is cut and written again past its old end; a
  rewrite that keeps both goes unseen. A header rewritten in place has the whole file read
  again once per change, so a log that rewrites its header on every write is read whole at
  every check. A check reads for at most 5 seconds, in 1 MiB chunks, and the next one goes on
  where it stopped without the 200 ms pause, though never twice in a row, so a huge log takes
  several checks. A line still unfinished at a check is kept for the next one up to its last
  64 KiB, so a regular expression may miss a match that spans more of a longer line, and `^`
  does not match where the kept part starts; such a line prints with `…` in front. A marker
  that was already there before the wait ends it at once;
- `--file F --quiet S`: F exists and has kept its size, mtime and inode for S seconds, counted
  from its mtime or from the check that saw them change, whichever is later, as when a job
  stops writing its log; an mtime in the future counts from the first check. A file already
  quiet when the wait starts ends it at once; to wait for
  the next write to a file that is old at the start, use `--changed`. With markers, both run in
  every check and the first to fire ends the wait, the markers once they have read the whole
  file; the line says which (`quiet for 5s: 48 KB, last line: …`, or the marker);
- `--file F --nonempty`: F holds at least a byte, or a directory an entry (`not empty: 28 B`;
  `empty` while it does not). It combines with markers, which a non-empty file needs anyway,
  and with `--quiet`, which then also needs a byte;
- `--file F --tail N` (1 to 200): after the result line, ready or not, kit prints the file's
  last N lines, read from at most its last 64 KiB per line, each cut to 200 characters without
  escape sequences; when
  kit gives up they come before its error line on stderr;
- `--pid N`: the process has exited; a zombie counts as exited;
- `--gone REGEX`: no process of this user has a command line matching REGEX, anywhere in it
  as `pgrep -f` matches (on Linux the real uid from `/proc/*/status`, then that user's
  `/proc/*/cmdline`, the arguments joined by spaces; on the Mac
  `ps -axww -o pid=,ppid=,uid=,command=`, whose `ww` keeps long command lines whole). kit, the
  parents it had when the wait started and its `ps` never count,
  so the shell that runs `kit wait --gone 'sleep 30'` does not match itself; a pipeline
  neighbour such as `| grep sleep` does. It only reads. While one matches, kit saw `pid 123
  still runs: sleep 30`; then `no process matches /sleep 30/`;
- `--until -- PROGRAM [ARGS]`: the hatch for any other condition, in place of an `until …;
  do sleep 1; done` loop. kit runs the program, without a shell (`sh -c '…'` gives one), in
  the `--project` directory (the current one by default), at most once a second, until it
  exits with 0. Each run starts in a process group of its own with a pidfile,
  `wait-<kit pid>-<pid>`, in kit's state directory, its stdout and stderr go to a log,
  `wait/until-<kit pid>-…` in the output directory, which kit removes at the end, and it may
  take the time left; the first run always starts, a later one not with less than 100 ms left. At `--timeout`, on Ctrl-C, SIGTERM or SIGHUP (kit then exits with 128 + the signal)
  and right after the program exits, kit kills its group with SIGKILL, so nothing it started
  outlives the run. The next `--until` stops what a kit killed with SIGKILL left and removes
  its log. The line names the run and its last output line (`exit 0 on run 3, last line: call
  3`); a run the deadline cut short follows the run before it (`exit 1 on run 4, …; run 5
  stopped at the deadline after 0.4s`). A program that is not found exits with 3 before the
  first run. When the first run cannot start, for any reason (a missing `#!` interpreter, no
  execute permission), kit exits with 3 at once, after the `--json`
  object with `ready` false and the error as `last`; a later run that cannot start, as while
  its binary is relinked, is a failed run and kit goes on. With `--host` the program runs on
  the host instead (see below);
- `--changed PATH`: the file or directory changed since the wait started. kit keeps a file's
  size, mtime, inode and, for a regular file up to 1 MiB, a hash of its content, or a
  directory's own entries (not their contents) with their type, size, mtime and inode. A
  check hashes the file again when its size, mtime or inode changed, else at most once a
  second; a FIFO, socket or device is never opened. The line says what changed:
  `created`, `removed`, `size 1 KB → 3 KB`, `content changed`, `modified` (only the time or
  the inode), `replaced by a directory`, or for a directory `added a, b; removed c; changed d`,
  with at most 5 names and then `and N more`;
- `--ref REF`: the git ref points at another commit than at the first check, appeared or went,
  in the project's checkout (exit 2 outside one). A local ref is read with `git rev-parse`
  every second; `origin/NAME` asks origin with `git ls-remote origin refs/heads/NAME` every 5
  seconds and fetches nothing. git never prompts (`GIT_TERMINAL_PROMPT=0`, and ssh runs with
  `BatchMode=yes` unless `GIT_SSH_COMMAND`, `GIT_SSH` or `core.sshCommand` names another). A
  git call that takes longer than 15 seconds or the time left is stopped with its process
  group, and so is one running at Ctrl-C, SIGTERM or SIGHUP (kit then exits with 128 + the
  signal). A failed call shows git's first error line, and so does a stopped one before git
  ever answered; after an answer, a stopped call leaves the last answer as what kit saw;
- `--host ALIAS` with `--url`, `--port`, `--file` (with its markers, `--nonempty` and
  `--tail`), `--pid` or `--gone`: the same check runs on the host (an alias from
  `~/.ssh/config`, or `USER@HOST`) every 2 seconds, as POSIX sh that kit builds and quotes and
  feeds to `sh -s` over ssh, as `kit ssh read` does; it only reads. A relative `--file`, or
  one starting with `~/`, is in the ssh user's home directory, and one starting with `~USER/`
  in USER's. Each ssh call runs with
  `BatchMode=yes` in a process group of its own, is bounded by the time left and connects
  within `ConnectTimeout` of at most 10 seconds; after an answer, none starts with less than
  a second left. The checks share one connection: the first ssh starts a master
  (`ControlMaster=auto`, its socket in `/tmp/kit-UID-ssh/`, one per wait) that ends when the
  wait does (`ssh -O exit`, stopped after 5 seconds), or 10 seconds after its last check. A
  check cut short by the time left or a signal kills its ssh alone, so the master and its
  ProxyCommand stay; an ssh killed by a signal kit did not send is one failed check. The wait
  first stops the ssh of reads a killed kit left, once; then each check's ssh writes a
  pidfile while it runs, as `kit ssh read`'s does, except a run of `--until`, whose program
  may write, so no later kit stops it.
  The host needs curl for `--url` (sent as given, with `-g`; a request takes at most 5
  seconds), bash's `/dev/tcp` or `nc -z` for `--port` (its 127.0.0.1 or ::1; nc also when
  bash was built without `/dev/tcp`), awk, `tail`, `head`, `wc` and `cksum` for markers,
  `tail` and `cut` for `--tail`, and `pgrep` with `-a`, `-f` and `-u` for `--gone`; a host
  without one exits 3. `--file` alone tests `-e` and `-s`; the size it prints comes from
  `stat -c`, and markers fall back to `wc -c` without it. There `--match` and `--gone` are
  POSIX extended regular expressions (awk's and `pgrep -f`'s), and a pattern the host rejects
  exits 2. A line ends at `\n` (a `\r` before it is dropped); a check reads at most 64 MiB,
  and the next one goes on at once; a file that shrank, got another inode, or whose 64 bytes
  before where the last check stopped changed is read again from its start. `--tail` prints
  at most 2 KiB of each line. `--gone` matches the ssh user's processes, without the check's
  own shell and its parent, sshd's session. What ssh says when it fails, such as a refused
  connection, is what kit saw, and the wait goes on. `--changed`, `--ref` and `--quiet` with
  `--host` exit 2, and so does an alias that is empty, starts with `-` or holds whitespace.
  The line and `target` in `--json` start with `ALIAS: `, and `--json` adds `host`;
- `--host ALIAS` with `--until -- PROGRAM [ARGS]`: the program runs on the host, at most once
  a second, until it exits with 0, over the same shared connection and with the same bounds
  on each ssh call. The program is the caller's, as a local one is, and need not only read.
  Each word goes to the host's `sh -s` single-quoted, as `kit ssh run ALIAS -- PROGRAM` sends
  it, so the host runs it without a shell (`sh -c '…'` gives one), in the ssh user's home
  directory, in the host's own environment and with stdin from `/dev/null`; a word need not be
  UTF-8, but a program name with a newline exits 2. The program is an executable file, found
  as `$PATH` finds it (an empty field, leading, trailing or doubled `:`, is the current
  directory) or by a path with `/`, so a shell builtin without one, such as `exit` or `cd`,
  is no program. A program the host
  does not have exits with 3 until a run has started it, then counts as a failed run. The
  line names the run, as a local one does (`exit 1 on run 4, last line: …`, the last line of
  what the program printed, its stdout and stderr together), and an ssh that could not run it
  says so with ssh's code and its message (`ssh exit 255 on run 2: ssh: Could not resolve
  hostname …`, the code `exit` in `--json` then null), so a program that
  exits with 255 itself reads apart from a host kit could not reach; the wait goes on after
  both. A program a signal killed shows the host shell's code, 128 + the signal (`exit 137`).
  A run the deadline cut short follows the run before it (`…; run 5 stopped at the deadline
  after 0.4s`). Where the host's `timeout` takes `timeout N PROGRAM` (GNU, BusyBox 1.30 and
  later), the run goes under `timeout` of the time left plus 2 seconds, so a program the
  deadline cut off ends on the host shortly after kit's ssh does; the first run that gets to
  the program finds that out, and later runs reuse it. timeout's own messages, such as GNU's
  `the monitored command dumped core`, are dropped, so the last line stays the program's;

What to wait for is a flag. A call that gives it as a plain word exits 2 with the command to
type, the other flags kept: a URL becomes `--url URL`; a number, a process or a port, gets
`--pid N` and, up to 65535, `--port N`, each command on its own line under a line that says
what it waits for; any other word, and the words after `--until`, become the program of
`--until -- PROGRAM`. One quoted line made only of ASCII letters, digits, spaces and
`-_./:=,@%+`, with no leading `NAME=`, splits into its words; any other runs under `sh -c`, and
an empty one gets the plain usage error. So `kit wait https://x.test/ --timeout 5` answers
`kit wait --timeout 5 --url https://x.test/`.

A request or connection attempt takes at most 5 seconds. When the thing is ready, kit prints
one line with what it saw and how long it took:

```
$ kit wait --url http://localhost:4321/
http://localhost:4321/ answered 200 OK after 2.2s
$ kit wait --file runtime/dev.log --contains "ready in" --match '(?i)\berror\b' --timeout 10
runtime/dev.log matches /(?i)\berror\b/ on line 7: Error: listen EADDRINUSE :::4321 after 1.8s
$ kit wait --file runtime/job.log --quiet 5 --timeout 600
runtime/job.log quiet for 5s: 48 KB, last line: done in 212s after 214.3s
$ kit wait --changed dist --timeout 60
dist added app.css, app.js; removed old.js after 3.1s
$ kit wait --ref origin/main --timeout 900
origin/main moved 50db54c → 1a2b3c4 after 312.4s
$ kit wait --file runtime/out.log --nonempty --tail 2
runtime/out.log not empty: 28 B after 1.0s
five
six
$ kit wait --gone 'sleep 30' --timeout 40
/sleep 30/ no process matches /sleep 30/ after 27.1s
$ kit wait --timeout 60 --until -- sh -c 'curl -fsS localhost:8080/health'
sh -c curl -fsS localhost:8080/health exit 0 on run 3, last line: ok after 2.2s
$ kit wait --host web --url http://127.0.0.1:8080/health --timeout 60
web: http://127.0.0.1:8080/health answered 200 OK after 4.1s
$ kit wait --host box --until -- test -d /tmp
box: test -d /tmp exit 0 on run 1 after 1.4s
```

The line names the marker found, with its line number and text; kit exits with 0 for any
marker, so the agent reads which one it was. On timeout it exits with 1 and names the last thing
it saw: the status that came back, the connection error, a missing file, a process still
running, or for markers all of them with the bytes read and the last line that was not blank
(`no "ready in" or /(?i)\berror\b/ in 114 B, last line: compiling module 6`), with `so far`
after the size when part of the file was left unread; `--quiet` adds the size and how long
ago the file was written, `--changed` says `unchanged` or `missing`, `--ref` the commit it
points at (`at 50db54c`), `missing`, or git's error. When the deadline cuts the last
request short and it times out, kit names what the attempt before it saw. `--json` prints
`target`, `ready`, `seconds` and `last` in both cases, and `marker`, `kind` and `line`: the
marker found (the text as given, or `/REGEX/`), `text` or `regex`, and its line number, all
null when no marker ended the wait. It also prints `changes`, the list of what `--changed` saw
change (`added a`, `size 1 KB → 3 KB`), empty otherwise, and `from` and `to`, the full SHAs of
`--ref` at the first check and at the end, null for a missing ref, and `to` also when the wait
gave up; `exit`, the exit code of `--until`'s last run, or of the run before one the deadline
cut short (null without `--until`, after a local run a signal killed and after an ssh that
failed or a signal killed before the program's exit code came), and `tail`, the lines `--tail` printed, empty otherwise.
`--status` without `--url`, `--contains`, `--match`, `--quiet`, `--nonempty` or `--tail`
without `--file`, a `--match` or `--gone` that does not parse (kit prints the last line of the
parser's error, such as `error: unclosed group`), a `--contains` with a line break and a
`--changed` PATH kit cannot read exit with 2, and so does a `--timeout` too large for the
clock.

**`kit port [--hold S] | kit port --release PORT`** leases a free loopback port to a server kit
does not start, such as one a script or a test harness runs, and prints the port alone
(`41234`), so a script can take it from the output. When the system's ephemeral range
(`/proc/sys/net/ipv4/ip_local_port_range` on Linux, `net.inet.ip.portrange.first` on the Mac)
starts at 21000 or above, kit picks the port at random from 20000 up to the range's start;
otherwise the port is one the system gives to a bind to port 0, so it lies in the ephemeral
range. kit takes a port that nothing listens on at 127.0.0.1, ::1, 0.0.0.0 or `::`, under the
same lock as `kit dev start`, and writes a record with the lease's end, now plus `--hold S`
seconds (600 by default, 1 to 86400), into `<state>/slots/port-N.lock`. The lease outlives
kit: until it ends, `kit dev start`, test stages that use `{port}` and other `kit port` calls
skip the port, though no process holds its lock, and below the ephemeral range the system does
not hand it out either. A program that picks a port number itself can still take a leased
port, and so can the system in the ephemeral range. The next call that takes a port removes
the files of ended leases. `--release PORT` ends a lease early and prints `released PORT`. It
waits up to 2 seconds for the lock, which a call taking a port holds for a moment, and exits
with 1 for a port with no lease (`port 41234 has no lease`) or one whose lock stays held
(`port 41234 is in use by pid 5555`, or `port 41234 is in use: its lock is held` when the
record names no running process). `--json` prints `port` and `until`, in seconds since the
epoch, or `released`. A `--hold` out of range exits with 2.

**`kit slots`** shows what the machine is busy with, so an agent can tell a wait for a slot
from a hang. It only reads and exits with 0:

- the first line: the load averages, the cores, the memory available and the swap free
  (`load 3.2 2.9 2.1 on 8 cores, memory 5.1 GB available of 16.0 GB, swap 1.0 GB free of 2.0
  GB`), from `/proc/meminfo` on Linux and on the Mac from the host's page counts, where the
  free (speculative included) and inactive pages count as available;
- the browser, test and video slots held of their capacity (`browser 1/4 held, test 0/4 held,
  video 0/1 held`);
- a line per held lock in `<state>/slots/`: `browser-0 pid 1234 2m kit shot … in /path`, a
  port of a dev server as `port-41234 pid 5555 3h web dev server in /path`, and the project
  lock of test stages, the `kit replace` and `kit issue file` locks and a `-turn` lock, which
  a command holds while it takes its slots, the same way. A command that takes slots writes
  this record, one JSON line, into their lock files and empties them when it lets go; `kit dev
  start` writes the server's pid instead of its own once the server answers, also when it
  finishes a start that was cut off. A lock without a record shows its holder from
  `/proc/locks` on Linux and `held` on the Mac. A holder that no longer runs, or a pid another
  process now has (its start time differs from the record's, or on Linux none of its
  descriptors holds the lock), shows as `pid 1234 gone kit shot … in /path`; on Linux, when a
  process it started still holds the lock through an inherited descriptor, as a dev server or
  a test stage does after its kit was killed, as `pid 1234 gone kit dev start … in /path, held
  by pid 5678 3h … in /path`;
- a line per lease of `kit port` that has not ended, whose lock nobody holds once its kit has
  ended: `port-41234 leased for 9m more, kit port in /path`;
- a line per lock of `[slots] locks` in kit.toml, by its path from the project root: its
  holder as above, `held`, or `free`;
- a line per detached run that goes on ([detach.md](detach.md)):
  `detached test-152840 running 75s: kit test --changed in /path`.

On Linux kit tells a held lock from `/proc/locks` (flock, POSIX and open file description
locks), matched by the file's device and inode, without touching the lock; a file with no entry
is free. The Mac lists no locks, so there kit takes a lock without waiting for a moment and lets
go at once when it gets it; a command that tries the same lock in that moment finds it busy.
Linux falls back to the same probe for a file when `/proc/locks` cannot be read, and when an
entry has the file's inode on another device, as on btrfs and overlayfs, which list the file
system's device there. `--json` prints `load`,
`cores`, `memory` (`total`, `available`, `swap_total` and `swap_free` in bytes), `kinds`
(`kind`, `held`, `capacity`) and `locks` (`path`, `kind`, `held`, `pid`, `running`,
`command`, `cwd`, `since`, in seconds since the epoch, and `held_by`, the process that holds
the lock for a gone holder, with `pid`, `command`, `cwd` and `since`, and `until`, the end of a
lease of `kit port`, in seconds since the epoch), with the free project locks and the leases,
whose `held` is false, among them.
