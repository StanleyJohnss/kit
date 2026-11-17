# kit deploy — releases on a host

**`deploy [--timeout 60]`** publishes the files of HEAD's commit, or with `publish` that
directory's files as they are on disk at the upload, to the host in `[deploy]` of `kit.toml`
as a new release named after that commit;
**`deploy rollback [RELEASE] [--timeout 60]`** points the host back at an earlier one,
**`deploy list`** prints the releases, oldest first, with ` live` after the live one and
` rollback` after the one a bare rollback goes back to, and
**`deploy unlock`** removes the lock that a deploy or rollback left on the host when it was
stopped before its switch started, or that a switch which ended without a result left. It
refuses while a switch still runs on the host. A release is a directory in `releases/` with
a name kit gives, `YYYYMMDDTHHMMSSZ-SHA`: `list`, `rollback` and pruning see no other.
In a sub-project (a folder below the git toplevel with its own `kit.toml`) `kit deploy` covers
that folder alone: `paths`, `build`, `publish` and `health_cacert` are relative to it, without
`publish` the release holds the files below it of the commit whose short SHA ends its name,
with paths relative to it (`kit ssh diff` compares it with `SHA:FOLDER`), and the check for uncommitted
changes looks only at it; with a `build` and a `publish` directory, one `git status` of the
whole repository, split by the folder, also finds uncommitted changes elsewhere, which only get
a warning, since a build that reads them puts them into the release. The warning names the first three paths `git status` gives (an
untracked folder as one, both paths of a rename) and counts the rest, goes to stderr and the
log, and is `warning` in `--json`; when that `git status` fails, the warning says so and kit
checks the folder alone. It needs git 2.41 or later (exit 3 before it), whose `git archive`
applies `.gitattributes` and paths in a subdirectory correctly, and a folder HEAD holds unless a
`publish` directory is deployed; a `paths` entry with `:/` or `:(top)` exits 2.

```toml
[deploy]
host = "web"                    # an alias from ~/.ssh/config, or USER@HOST
path = "/srv/app"               # holds releases/, shared/, runs/, current, history, deploy.lock
paths = ["server", "package.json"]  # the paths of the commit to publish; all of it by default
build = "pnpm build"            # run locally in the project root before the upload
# publish = "dist"              # instead of paths: this directory's files make the release
shared = [".env", "data"]       # links in each release to the same paths in shared/
keep = 5                        # releases kept, the default
after = "systemctl reload app"  # run on the host in current after a switch
health = "https://app.example/health"  # or a list: ["https://app.example/health", "https://admin.example/health"]
# health_resolve = "127.0.0.1"  # check on the host, app.example pinned to this IP as the host sees it
# health_cacert = "origin-ca.pem"  # CA file beside the platform's; pinned, curl may trust it alone
```

```
$ kit deploy
built in 6.2s
web:/srv/app/releases/20261029T141616Z-442bf4d: 358 B in 0.4s
web:/srv/app/current -> 20261029T141616Z-442bf4d, was 20261028T090102Z-b484e48
https://app.example/health: answered 200 OK
removed old release 20261027T110312Z-0c9a7e1
```

1. kit takes the host's lock: it makes the directory `deploy.lock` and writes into it which
   machine, pid and time hold it. The host answers which release is live, read under the lock
   it took, or when it refuses the lock. A lock that exists stops the deploy, or a rollback,
   with that line, and only `deploy list` runs past it. Under the lock kit removes the
   `releases/*.partial` directories that an interrupted upload or a failed removal left, each
   renamed first to `releases/.NAME.partial.dead.PID` (step 3), and the
   `releases/.*.partial.dead.*` ones earlier removals left. One it cannot remove stays, with a
   warning in the log, and the deploy goes on. Until the switch
   starts (step 4), kit lets the lock go when the deploy ends, also after a failure or a
   signal, and when taking it fails partway, ssh dropping among the causes; from then on the
   host lets it go. With `build` set, changes that are not committed, untracked files among
   them, stop the deploy before the lock. Before the lock kit also resolves HEAD once into its
   full SHA, and a HEAD with no commit yet exits 2: that commit is the one checked and named.
   Without `publish` it is also the one archived (step 3), so a commit or checkout in another
   shell after the check changes neither what ships nor the release's name. With `publish`
   and no `build`, kit checks and lists the directory's files here; they go as they are on
   disk at the upload, so a checkout or a write in another shell during the deploy changes
   what ships, though not the name.
2. `build`, when set, runs under the lock, so a second deploy cannot rewrite the files this one
   packs, with `sh -c` in the project root, its output in the log. A build that fails stops the
   deploy with the build's last line. kit runs it to the end: `--timeout` does not bound it.
   When HEAD names another commit after the build, because the build committed
   (`npm version patch`) or another shell did, a deploy with `publish` stops before the upload
   as a failed build does, with `HEAD moved during the build (OLD -> NEW)`, since the directory
   may hold what the build made of the new commit: commit before `kit deploy`, not in `build`.
   Without `publish` the archive holds the checked commit anyway, so the deploy goes on with
   the warning `HEAD moved during the build (OLD -> NEW); the release holds OLD, the checked
   commit` on stderr, in the log and as `warning` in `--json`. A failure to read HEAD after the
   build, an unborn branch included, fails the deploy with exit 1, the log and the outcome.
3. `git archive --format=tar.gz SHA -- PATHS`, SHA the commit of step 1, goes to the host over
   ssh; uncommitted changes and untracked files under PATHS that git does not ignore stay out,
   and kit says so (`uncommitted` in `--json`). With `publish`, the files of that directory of
   the working tree go instead, as they are on disk at the upload (listed after the build, or
   in step 1 without one), under their paths in it, through `git archive --add-file`: a link
   goes as the regular file it points to. A `publish` that is not a directory, holds anything
   else (a link to a directory, a FIFO, a socket, a device, a link to one of them or a link kit
   cannot follow, named), or holds no file
   (only empty folders or nothing), exits 2 before kit reaches the host when there is no
   `build`; after a build it stops the deploy before the upload as a failed build does, exit 1
   with the log and the outcome, and the live release stays. Each file is an argument of git,
   so a `publish` of more than about 10,000 files can exceed the system's limit on arguments.
   On the host the archive unpacks into `releases/NAME.partial`, which is renamed to
   `releases/NAME`, where NAME is the UTC time and the short SHA of that commit, so names sort
   by the time of the deploy, and the live release is recorded in `releases/NAME.previous`.
   kit stops no process on the host: ssh may leave an unpack running after kit stopped a stalled upload, so a removal renames `NAME.partial` to
   `.NAME.partial.dead.PID` in one step before it deletes it. The unpack then writes on into the
   renamed directory, and renames `NAME.partial` to `NAME` only while that name still exists, so
   it never puts in a release; what stays of it, the next lock removes. Before the rename each
   path in `shared` becomes a link
   to `BASE/shared/PATH`, replacing what the archive has there; a shared path missing on the
   host, or one below a link in the release, stops the deploy, so create `shared/.env` and the
   like on the host first. A name that exists, or an archive that fails, stops the deploy with
   the live release untouched, and the error quotes the host's side first; a release the host
   unpacked from an archive that failed partway, or while ssh dropped, is removed. A path in
   `paths` that HEAD lacks, or one with `..`, exits 2 before kit reaches the host; kit leaves
   globs and other pathspec magic (`:!docs`) to git. git takes each pathspec alone, so before
   the lock kit reads the archive's headers up to its first file: `paths` that together select
   no file, such as `["app", ":!app"]` or a folder whose files are all `export-ignore`, exit 2,
   and so do a pathspec git archive refuses, such as a glob that matches nothing, and, without
   `paths`, a HEAD whose files are all `export-ignore`; another failure of git archive exits 1.
   Once kit read a file's header it stops git's group and goes on. This git archive runs in a
   group of its own with `LC_ALL=C`, so a refusal is told apart in any locale, with
   `GIT_TERMINAL_PROMPT=0` and ssh in batch mode, so it never prompts, and under `--timeout`
   or 60 seconds, whichever is longer, as git may fetch blobs in a partial clone: past it kit
   stops git and exits 1 with `git archive HEAD did not end in Ns`, and a signal stops git and
   kit with `kit: interrupted` and 128 + the signal. `paths` and `publish` together exit 2,
   and so does a `publish` or `shared` path that is absolute or holds `.` or `..`.
4. The switch is a transaction that runs on the host on its own. kit starts it with one call,
   and the host runs it detached from the connection: in a background subshell that ignores
   SIGHUP, as `nohup` does, with stdin from `/dev/null` and its output in `runs/ID.out`, where
   ID is kit's start time, pid and a count. Each step goes into `runs/ID.state`; a new transaction
   removes the files of earlier ones, but for the newest, whose kit may still read them, and
   those of one that still runs. Its heartbeat, `runs/ID.beat`, holds the host's time: it is
   written before the switch, and the call that starts the transaction returns only once it is
   there; when the first beat cannot be written, the start fails and leaves no state. Then the
   transaction's parent rewrites it every 2 seconds while the transaction lives and its state
   is there, so the beat stops when either dies; one the parent saw end without the final line
   gets the beat 0, which kit takes as ended at once. The parent checks the transaction with
   `kill -0` on its pid, so in theory a process that the system gives that pid within 2 seconds
   of the transaction's death keeps the beat fresh while it lives. A transaction runs while
   its state has no final line and its heartbeat is less than 30 seconds old; one whose
   heartbeat went stale without the final line ended without a result, killed or with the
   host rebooted. The transaction holds the lock until it ends: while it
   runs, a deploy or rollback stops with the heartbeat's path and `deploy unlock` refuses. A
   state without a heartbeat, which a start call stopped before the first beat leaves, stops
   neither. A host that stalls for 30 seconds or more, suspended or starved under load, makes
   a transaction that goes on afterwards look ended meanwhile: a deploy's lock error and
   `deploy unlock` then treat it as ended, so an unlock removes its lock, but kit, which
   follows it, waits for its final line until its own deadline. The heartbeat follows the wall
   clock, so a clock that jumps misleads it too: one set forward 30 seconds or more makes a
   running transaction look ended until its next beat, and one set back makes an ended one
   look running for as long as it went back; remove `runs/ID.beat` by hand once no switch
   runs, then run `deploy unlock`. The transaction:
   - makes `current.next`, a relative link to the release, and renames it over `current`
     (`mv -Tf`, `mv -hf` on macOS): a reader sees the old release or the new one. A `current`
     that is a directory rather than a link stops it, and the release is removed, so a
     rollback cannot pick a release that was never live;
   - runs `after`, when set, with `sh -c` in `current`, in a process group of its own made
     with `setsid` (util-linux, BusyBox) or else perl's `setpgrp` (macOS has perl). Past
     `--timeout` seconds (up to one more, as the host counts whole seconds) the group, the
     children of `after` among them, gets SIGTERM, and SIGKILL 3 seconds later, and `after`
     counts as failed (`after did not finish in Ns and was stopped`). With `after` set, a host
     with neither refuses a deploy or a rollback at the lock call (step 1), before the build,
     since signals to the `sh -c` of `after` alone would leave its children running beside the
     release switched back to: it takes no lock, `current` stays as it was, and kit exits 3
     with `after needs setsid or perl on the host to stop it past --timeout`. What `after` leaves
     running when it ends in time, such as a server it starts, stays; give it a log of its
     own, since what it prints goes to `runs/ID.after`, which a later deploy removes. `after` and what it
     starts run with SIGINT, SIGQUIT and SIGHUP ignored: the host's shell starts them in the
     background, and no shell (dash, bash, BusyBox) can undo that. So start a server through
     its service manager, such as `systemctl restart app`, rather than with `&` from `after`.
     The state records the exit code of `after` and the last line of its own output that is
     not blank, found in that output's last 4 KiB, so what a server an earlier `after` started
     prints stays out of it. That output stays in `runs/ID.after` (`runs/ID.back-after` for
     the release switched back to) until the next deploy, so what a process `after` started
     prints later reaches kit's log too. A failed switch records the last line of its error;
   - once `after` passed, records `ready` and waits up to `--timeout` + 60 seconds for kit's
     verdict, the file `runs/ID.verdict`;
   - on `ok`, keeps the release, writes the history (below) and keeps `keep` releases, never
     fewer than the new one and the one live before it, picked in this order: those two, the
     history newest first, then the other releases newest first. A release rolled back from
     thus goes before an older one that stayed good. Only directories with names kit gives
     (`YYYYMMDDTHHMMSSZ-SHA`) count and go, oldest first. A removal renames
     the release to `NAME.partial` first, so a delete that fails partway leaves no half release
     in the list;
   - on `abort`, a failed `after` or no verdict in time, switches `current` back to the release
     that was live, runs `after` for it and removes the new release. On a first deploy there is
     nothing to go back to: the release stays live. An `abort` written before the switch
     leaves `current` alone and removes the release;
   - in every case lets the lock go and writes the final line, `done`, with the outcome and the
     release live at the end. A lock that is no longer this deploy's, another deploy's after
     someone ran `deploy unlock`, or one without an owner yet that another deploy is taking,
     stays, and kit says so without naming `deploy unlock`.
5. kit follows the state with short calls, each waiting on the host up to 10 seconds for a new
   line, and prints the switch, quoting the last line the host recorded for a failed `after`.
   A stale heartbeat does not end the following: kit asks until the final line or its
   deadline, writes its verdict when the host gets ready, and reports a transaction that ended
   without a result only when its heartbeat is still stale at the end. kit stops at once when
   the host knows the transaction ended (beat 0) or its state is gone. Once the transaction has
   ended, kit appends `runs/ID.out` and then each non-empty `after` output under a header of its
   own line, `== kit deploy after output` or `== kit deploy back-after output`, to its log with
   one call; when that call fails, kit warns that the output stays in `runs/ID.out`, `.after`
   and `.back-after` on the host until a later deploy, on stderr and in the log, and when kit
   stops following without it, its message names those files. Once the host is ready, the
   health URL must answer with a 2xx status, asked every 200 ms (from kit's own machine every
   25 ms in the first second) until `--timeout`, following redirects. `health` may be a list
   of URLs, such as one for each public hostname: kit asks
   them all at once, each until it answers or the same `--timeout` runs out, prints a line for
   each that passed in kit.toml's order, and any that fails fails the check, its reason
   `URL: no 2xx answer in Ns: SEEN`, or `URL: kit has no result of its check` for a pinned URL
   the host gave no line for; a signal during the check keeps the passes and failures seen
   before it, and the reason ends with `interrupted by SIGNAL`. `health_resolve` and
   `health_cacert` apply to every URL. Lines, kit's `== kit deploy health` note in the log and
   `--json` name each URL as kit.toml writes it. In `--json`, `health` holds what the one URL
   saw, or with a list `URL: SEEN` for each URL kit checked, failed ones included, joined with
   `; `; `health_checks` holds `{"url": URL, "seen": SEEN}` for each configured URL, one or a
   list, in kit.toml's order, with `seen` null for a URL kit did not ask, as when the deploy
   stopped before the check, whose check a signal ended, or that kit has no result of; it is
   empty without `health`. Without `health_resolve`, kit asks each URL from its own machine
   through the proxy, as `kit wait` does, with one client; `health_cacert` (a PEM file,
   relative to the project root, under `~/` or absolute, read once) then adds its CA
   certificates to the platform's, such as a Cloudflare Origin CA. `health_resolve` (an IPv4
   or IPv6 address, IPv6 bare or in brackets) checks an origin behind a CDN: a proxy picks the
   address by the host's name, and from box it covers every public IP, so the deploy host asks
   instead, every URL at once in one ssh call, with `curl --connect-to HOST::IP:` (IP for HOST
   on any port). The host gets `--timeout` in whole seconds rounded up for all of them, and a
   second more as it counts whole seconds; it answers `health URL SEEN` for each URL as its
   check ends, in any order, the URL percent-encoded as kit sent it, `health URL the check
   ended without a result` for a check that ended early, on an error or a signal, then
   `checked` once all ended. The checks and their curl run in a process group of their own,
   made with `setsid` or perl's `setpgrp`, which the host's shell ends at once on a SIGHUP,
   SIGINT or SIGTERM, and once ssh is gone: while the checks run it writes an empty line about
   once a second, which kit skips, and the first after kit ended the call (a signal, or the
   bound below) fails, as sshd sends no SIGHUP to a call without a terminal. On a host with
   neither `setsid` nor perl, the checks run on to their end. kit bounds the call by that time
   and 25 seconds more, for ssh to connect, so the answer comes at least 30 seconds before the
   host stops waiting for the verdict, room for the verdict's attempts. A line the host gave
   stands, also when a signal
   ends the call: the URLs without a line then count as ended by the signal. A call ssh fails
   (exit 255) is not tried again, as the checks it started on the host may still run: the
   URLs without a line fail. When the answer lacks a URL and no signal ended the call, the
   reason ends with why, such as `HOST: the health check on the host exited with 255: LINE`,
   `exited with 1, without a line for every URL`, or `ended: a signal kit did not send
   stopped ssh`. The call's output
   goes into the log under its `== kit deploy health` header. The IP is the origin as the host
   sees it: `127.0.0.1` is the host's own server. An answer counts only from IP on the port of
   the URL it came from: a proxy that the host's environment sets, which curl follows, or a
   redirect to another host fails the check at once, `curl reached 127.0.0.1 port 3128, not
   the pinned IP (a proxy on the host, or a redirect to another host)`, and the host switches
   back as for any failed check: redirects must stay on the pinned host. With `health_cacert`
   too, kit sends the CA file to the host, which keeps it in a temporary file for curl's
   `--cacert` until the check ends. Some curl builds (OpenSSL's among them) then trust that
   file alone instead of the default bundle, so it must hold every root the pinned host's
   chain needs. The line, the log and `health` in `--json` then start with
   `origin HOST at IP (on the host)`:
   `https://app.example/health: origin app.example at 127.0.0.1 (on the host): answered 200`.
   A host without curl 7.49 or newer, the first with `--connect-to`, refuses a pinned deploy
   or rollback at the lock call (step 1), before the build, and kit exits 3 with
   `health_resolve needs curl 7.49 or newer on the host, …; it has curl 7.29`. When kit.toml is
   read, a `health` URL that is not http(s), an empty `health` list, a `health_resolve` that
   is not an IP or comes with a `health` URL whose host is an IP, either key without `health`,
   and `health_cacert` with an `http://` URL exit 2; a CA file that cannot be read, holds no
   certificate or a bad one exits 2 when a deploy or rollback starts, before any step, and
   `deploy list` and `deploy unlock` never read it. kit then writes `ok`, or `abort` when the
   check failed, and `ok` without a `health` URL; a write that fails is tried again every second
   while the host waits for it, each try bounded by what remains of that wait (a second at
   least) or by the call's bound below, whichever is shorter, and one whose connection dropped after the host took it
   counts as written. Then kit waits for the final line and prints what the host did: the
   host's final state is what kit reports, also in `--json`. kit waits for `ready` as long
   as `after` and `after` for the release switched back to may take, each `--timeout` and 5
   seconds, and one call's bound more (below); past that it writes `abort`, which the host follows once `after`
   ends. A good deploy exits 0, a release that did not stay live exits 1.
6. Ctrl-C, SIGTERM and SIGHUP never leave the host half deployed. The build and each ssh call
   run in a process group of their own, so a signal reaches kit alone. A signal kit catches
   stops the whole group; on Linux the build's `sh -c` and each ssh also die with a kit killed
   with SIGKILL, but what the build started may run on.
   - Before the transaction started, kit kills the build or the upload under way; the host's
     side of an interrupted upload removes `releases/NAME.partial`. kit removes a complete
     release that was never live and lets the lock go, each call bounded (below), so
     `current` stays as it was. A second signal stops these calls: the release and the lock
     stay, and kit says to run `deploy unlock` once nothing deploys.
   - After the transaction started, kit writes `abort` with one call and waits for the final
     line, which it prints. The host follows the `abort` once `after` has ended; after the
     health check passed and kit wrote `ok`, a signal changes nothing on the host.
   - A second signal or a kit killed with SIGKILL leave the transaction to the host, and so
     does an `abort` kit could not write: the host switches back when its wait for the verdict
     runs out. kit says so, names `deploy list` and prints `"settled": false` in `--json`.

   A SIGTERM or SIGHUP right after a SIGTERM or SIGHUP belongs to the same stop, which often
   sends several (GNU `timeout` signals kit and then its group, a closing terminal sends two
   hangups, systemd SIGTERM and then SIGHUP); every other signal after the first is a second
   signal: a SIGINT, Ctrl-C pressed again, and any signal after a SIGINT, as a supervisor that
   sends SIGINT, then SIGTERM, then SIGKILL (GitHub's runner) escalates. A wrapper that
   forwards Ctrl-C, such as `npm run`, delivers two SIGINTs, so run kit deploy directly. kit
   then prints the outcome, with `--json` too, writes its last line to the log
   as well, and exits with 128 + the signal (130, 143, 129). A signal kit ignored at start,
   such as SIGINT in a script's background job, stays ignored.

```
$ kit deploy        # SIGTERM during the health check; exit 143
web:/srv/app/releases/20261029T181147Z-891cc13: 418 B in 0.4s
web:/srv/app/current -> 20261029T181147Z-891cc13, was 20261029T181110Z-291003b
interrupted by SIGTERM
web:/srv/app/current -> 20261029T181110Z-291003b, was 20261029T181147Z-891cc13
removed 20261029T181147Z-891cc13
kit: interrupted by SIGTERM; 20261029T181110Z-291003b is live again; log in runtime/kit/deploy/web-20261029-201147-deploy.log
```

Every failure after kit reached the host ends with the outcome, also in `--json`, and a last
line that says which release is live. One before the switch, under the lock, a failed build,
upload or start, or a bare `rollback` with no record of the release before the live one, is the
`failure`; `current` is unchanged, `previous` and `live` name the release the host answered was
live when kit took the lock, and the last line is the failure and that release:

```
$ kit deploy        # exit 1
kit: build exited with 3: broken; 20261029T141616Z-442bf4d is live; log in runtime/kit/deploy/web-20261029-201147-deploy.log
```

It says `current is unchanged` instead when nothing is live. A lock call that fails, refused
because another deploy, rollback or switch holds the lock, or with no answer, as when ssh
cannot reach the host, gives `"settled": false` and `"live": null`, since whoever holds the
lock may change what is live: `previous` and the last line name the release the host answered
was live (`NAME was live when kit asked`), or the line says `kit cannot tell what is live`.
A signal that came meanwhile puts `interrupted by SIGNAL` before the failure, and kit exits
with 128 + the signal. Bad
settings exit 2 and a missing program 3, without the outcome; so does `rollback RELEASE` with
a RELEASE the host lacks. When switching back, `after` for the release switched back to, a
removal or the unlock fails on the host, kit still prints the outcome, and the error says
which release is live. When the call that starts the transaction fails after ssh started,
ssh dropping among the causes, kit asks the host's
state whether it started, and takes it as not started only when the host has no state for
it; when it cannot tell, a state without a heartbeat among the causes, kit says so, leaves the
release and names `deploy list` and `deploy unlock`. When the transaction's heartbeat goes
stale without its final line, killed or with the host rebooted, kit says so once its wait for
the final line runs out, or at once when the host knows it ended, and names `deploy list`
and `deploy unlock`. Each switch the host keeps writes `history` in the host's directory, in
one rename: the releases that went live and were not rolled back from, oldest first, one per
line, the last the release kit left live, without the releases that are gone. A history whose
last line is not the release that was live, as when there is none or the host cannot read it,
or after a switch by hand or by an older kit, starts again from the chain of
`releases/NAME.previous` back from the release that was live. Then a deploy appends its
release. A rollback cuts the lines after the last RELEASE, the release rolled back from among
them, or appends RELEASE when the history lacks it, so a bare rollback after a rollback by name
to a newer release returns to the release that was live. A switch back leaves the history
as it was. `rollback` without RELEASE picks the line before the live one in the history, when
its last line is the live one; else the one live before the live one was deployed
(`releases/LIVE.previous`), the line before it once the chain restarts the history. When that
names no release that exists, it fails with `HOST: no record of the release before LIVE: name
one (kit deploy list)`; with no `current`, `HOST: nothing is live: name a release (kit deploy
list)`; with `current` pointing elsewhere, `HOST: current points at "NAME", not at a release
kit lists: name one (kit deploy list)`. kit never picks by name, since the newest older
release may be the one rolled back from. So each bare rollback goes one release further back.
It runs the same transaction with that
release: a failed
`after` or health check, or a signal, switches back to the release that was live and keeps the
one it tried, and exits 1, or 128 + the signal. Every call is `ssh -o BatchMode=yes -o
ConnectTimeout=15 -o ServerAliveInterval=15 -T -- HOST sh -c SCRIPT kit ACTION ...` with kit's
script and its arguments quoted for the host's shell. The host needs nothing of kit, but it
needs:

- a Bourne-style login shell (`sh`, `bash`, `dash`, `zsh`): the quoted script spans several
  lines, which csh and tcsh refuse, and fish reads backslashes inside single quotes;
- a POSIX `sh` (dash, bash and BusyBox `sh` are tested), `tar`, `gzip`, `readlink`, `sleep`,
  `date +%s`, `wc -c` and `tail -c`, which GNU coreutils, BusyBox and macOS have;
- `mv -T`, which GNU coreutils and BusyBox have and BSD `mv` lacks, except on macOS, where kit
  uses `mv -h`;
- `setsid` (util-linux, BusyBox) or perl when `after` is set, to stop `after` past
  `--timeout`, and with `health_resolve`, to stop the host's health checks when kit ends
  their call;
- curl 7.49 or newer when `health_resolve` is set, to ask the pinned health URL;
- processes that outlive the ssh session: sshd leaves them, but systemd-logind with
  `KillUserProcesses=yes` kills the transaction with the session, and kit then reports that it
  ended without a result.

`--timeout`, up to 86400 seconds (a day), bounds `after` and the health check; with 60
seconds more it bounds the host's wait for the verdict. Each call to the host, of `deploy
list` and `deploy unlock` too, is bounded by `--timeout` or 60 seconds, whichever is longer,
so ssh has the time to connect; so is a poll of the state, past its 10 seconds of waiting on
the host. The build runs to the end. The upload stops when no byte went into ssh for that
bound, or the host has not finished that long after the last: kit then removes the release
(step 3), lets the lock go and fails with
`HOST: the upload stalled for Ns`, and `current` stays as it was. The bound counts from kit's
last write into ssh's pipe, and ssh and TCP hold a few megabytes besides, so a link that
needs longer than the bound to send them can trip it: raise `--timeout` on a slow link. ssh's
keepalives end a dead connection too. The build's output, the host's stderr, the
transaction's output with `after`'s among it, the pinned health check's answer, what each
health URL answered and kit's last line go to
`deploy/HOST-YYYYMMDD-HHMMSS-deploy.log`
(`-rollback.log`) in kit's output directory, named in local time with `-2`, `-3` added for a
second run in the same second, and an error quotes its last line. `--json` prints, also when
the deploy fails before the switch, `release` (null before kit named one), `bytes`,
`uncommitted`, `warning` (the sub-project's above or step 2's, null without one), `previous`, `health`, `health_checks` (step 5),
`failure`, `live` (null when kit cannot tell, or nothing is live), `rolled_back`, `removed`
(the old releases, or the failed one after a switch back), `error`, `interrupted` (the
signal's name, or null), `settled` (false when kit left the transaction to the host, or the
lock call failed) and `log`; for `rollback`, `release`
(null when it picked none), `previous`, `health`, `health_checks`, `failure`, `live`,
`rolled_back`, `error`, `interrupted`, `settled` and `log`; for `list`, `live`, `rollback`
(the release a bare rollback picks, or null), `history` (oldest first) and `releases`; for
`unlock`, `unlocked`. Settings missing or wrong exit 2.

Only the owner runs a deploy; a merge needs a review at `xhigh` first.
