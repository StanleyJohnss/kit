# kit ssh run, kit ssh read, kit ssh put, kit ssh diff, kit ssh get — servers

**`ssh run ALIAS [--dir DIR] [--write] [--sudo] [--out F] [--timeout 60] [--lines 80] SCRIPT`**
runs a local script on a host, and **`ssh run ALIAS [flags] -- PROGRAM [ARGS...]`** runs a
program there with no local file. ALIAS is a host from `~/.ssh/config` or `USER@HOST`; one that
is empty, starts with `-` or holds a space exits 2, so it cannot pass an ssh option. A SCRIPT
together with `--`, or neither a SCRIPT nor a word after `--`, exits 2. kit's flags go before
`--`: every word after it belongs to PROGRAM.

- The script goes through stdin to `ssh -o BatchMode=yes -T -- ALIAS bash -O extglob -s`, or
  `python3 -` for a `python` or `python3` shebang (`#!/usr/bin/env python3`) or a `.py` file
  without a shebang. The shebang decides over the extension: a `bash` or `sh` shebang runs with
  bash, also in a `.py` file, and so does a script with neither. Any other shebang, `python2`
  and `node` among them, and a script that cannot be read, exit 2. A shell script, also
  one with a `#!/bin/sh` shebang, needs bash on the host, which Alpine lacks unless installed.
  The shebang's options go before the `-s` or `-`: `#!/bin/bash -e` runs
  `bash -O extglob -e -s`, `#!/usr/bin/env -S bash -euo pipefail` runs
  `bash -O extglob -euo pipefail -s`, `#!/usr/bin/python3 -u` runs `python3 -u -`; an option
  with characters other than letters, digits and `-_.,=+/:` exits 2. kit sends a bash script
  wrapped in `{ ` and `}`, so bash reads it whole before it runs any of it: a command in it
  that reads stdin (`cat`, `ffmpeg`, `docker exec -i`) gets an empty stdin, and a script cut
  short in transfer fails as a syntax error instead of running in part. bash's errors and
  `$LINENO` keep the script's own line numbers. Because bash parses the script before any of
  its `shopt` lines run, kit turns extglob on itself, and an alias the script defines is not
  expanded in it: use a function instead. `python3 -` reads the whole script before it runs
  it too. BatchMode makes
  ssh fail at once where it would ask for a password or to accept a new host key.
- `-- PROGRAM [ARGS...]` sends `{ 'PROGRAM' 'ARG'... }` through stdin to `sh -s`, as
  `ssh read` sends its commands, with each word single-quoted and each `'` in it written `'\''`:
  sh reads every word back byte for byte, spaces, quotes, `$`, globs, newlines, bytes that are
  not UTF-8 and empty words included, and the login shell, which parses only `sh -s`, never sees
  them. No shell syntax applies to the words: for a pipe or `&&` pass `-- sh -c 'SCRIPT'`. A
  program that is not found exits 127 with sh's `not found`. The program's stdin is empty.
- `--dir DIR` runs the script or program in DIR on the host. A relative DIR, `~` and one
  starting with `~/` are in `$HOME`: kit makes each an absolute path (`cd -- "$HOME"/'DIR'`), so
  CDPATH never applies. `~USER` and `~USER/DIR`, such as `~deploy/app`, are in USER's home
  directory on the host; another DIR starting with `~`, such as `~0` or `~a@b`, an empty DIR
  and one holding a newline exit 2. kit puts `CDPATH= cd -- DIR || exit; ` before the rest,
  so a DIR that does not exist or cannot be entered fails with the host's error
  (`sh: 1: cd: can't cd to /x`) and its code before anything runs. A bash script gets it on
  its first line before `{ `, which bash parses with the script, so the line numbers stay. A
  Python script, which reads itself from stdin as without `--dir`, gets the cd in the remote
  command, `sh -c 'CDPATH= cd -- DIR || exit; exec python3 -'` (with the shebang's options
  before the `-`), which `interpreter` then shows. The login shell
  parses this command, DIR in it included, so a Python script with `--dir` needs a POSIX login
  shell. With `--sudo` the cd runs as root too, as part of what sudo runs (`sudo -n -- sh -c '…'` for Python): DIR may
  be one only root can enter, and `$HOME`, so a relative, `~` or `~/` DIR, is root's where sudo
  sets HOME, as its default `env_reset` does.
- stdout and stderr go to one file: `--out F`, a new file, else
  `ssh/ALIAS-YYYYMMDD-HHMMSS[-write][-sudo][-N].log` in kit's output directory, with ALIAS's runs of
  letters, digits and `_` joined by `-` (`deploy@web.example.com` gives
  `deploy-web-example-com`) and `-2`, `-3` added when the name is taken. kit replaces no file:
  an `--out` that exists, also as a directory, a symbolic link or the script itself, exits 2
  with `--out F: exists; kit writes only a new file, try F-2` (the next free name, `home-2.log`
  for `home.log`) before kit does anything else, and so does
  one that ends in `/` or has a file where a directory of its path would be. When ssh fails to
  start, kit removes the file it created, so the same `--out` works again. kit prints all
  the lines when there are at most `--lines`, else the first half and the last half around a
  line naming the file, each line cut to 200 characters without escape sequences (colours),
  then a summary line:

```
$ kit ssh run web check-nginx.sh --lines 4
/dev/vda2       394G  145G  229G  39% /
-- No entries --
[118 lines cut, all of them in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log]
GET /api/119 200
GET /api/120 200
web read exit 0 after 0.6s: 122 lines, 2 KB in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log
```

- ssh runs in a process group of its own. After `--timeout` seconds, or on Ctrl-C, SIGTERM or
  SIGHUP, kit kills the group with SIGKILL, ssh and a `ProxyCommand` it started together. The
  script on the host gets no signal (sshd sends SIGHUP only with a terminal): it goes on to its
  remaining lines and runs until it ends or writes to the closed connection, so check the host
  before running a `--write` script again. A timeout exits 1 with `ssh stopped after Ns`; a
  signal exits 128 + the signal. Once ssh has ended, kit puts the signals' handlers back, so a
  signal during the reading of a long log stops kit at once. On Linux ssh also dies with kit,
  so a kit killed with SIGKILL leaves no ssh behind. On the Mac such an ssh keeps running.
  For `ssh read`, `ssh diff` and `ssh run` without `--write` it has a pidfile
  `ssh-<kit pid>-<ssh pid>` in kit's state directory, and the next `kit ssh run`,
  `kit ssh read` or `kit ssh diff` that finds one whose kit is gone sends that ssh process alone SIGTERM, then SIGKILL after 5 s, and prints
  `kit: stopped ssh-…, pid N`; a ControlMaster or `ProxyCommand` in its group goes on. When
  that ssh has already ended (always on Linux), or kit could not record its start time, kit
  only removes the pidfile. The script on the host gets no signal from this either and runs
  until it ends or writes to the closed connection. A `--write` ssh gets no pidfile, so the
  next kit call does not stop a `--write` ssh that a killed kit left.
- The exit code is 0 when the script or program exits 0, else 1 with its code on stderr
  (`the script exited with N`, `the command exited with N`); ssh's 255 means no connection or
  login, or a script that exited 255 (see "A refused connection" below). When the host's shown
  output includes a remote kit's failure pointer (`kit [--project P] issue file --repo REPO
  --last ID`), `ssh run` keeps it as it came and prints a note on stderr saying that ID lives in
  ALIAS's journal and giving the command that files it there (`kit ssh run ALIAS [--dir DIR]
  [--sudo] -- kit [--project P] issue file --repo REPO --last ID`, with the call's `--dir` and
  `--sudo`). `--json` prints `host`, `script` or `command` (the quoted
  words of PROGRAM and ARGS), `dir` with `--dir`, `interpreter`, `write`, `sudo`, `exit`,
  `timed_out`, `seconds`, `output`, `lines`, `bytes` and the `shown` lines.
- `--sudo` runs the script or program as root: the remote command becomes
  `sudo -n -- bash -O extglob -s`, `sudo -n -- python3 -` or `sudo -n -- sh -s`. The summary line says
  `web write sudo exit 0 …` (or `read sudo`), `--json` has `sudo: true`, and the log name ends
  in `-sudo`. `-n` makes sudo fail rather than ask: when it needs a password, kit exits 1 with
  `HOST: sudo needs a password (sudo -n)`. kit knows that case by the English message as the
  output's last line, sudo's `a password is required` or sudo-rs's
  `interactive authentication is required`, after `sudo: ` or `sudo-rs: `; a host that prints it in another language
  fails as any script that exited 1, with sudo's line shown. `--sudo` says nothing
  about writing: pass `--write` as well when the script changes the host.

Reading is the default; `--write` declares that the script changes the host: files, packages,
services, users, data. It changes how kit runs nothing: kit cannot see what a script does. It
puts `write` instead of `read` in the summary line and in `--json`, and `-write` in the default
log name. The flag is for auto mode, which refused 80 commands, 37 of them on remote hosts.
box's auto-mode rules (`setup/files/claude/settings.json`) count `kit ssh run HOST FILE` as a
remote command with a visible payload when the session wrote FILE itself, and take a run
without `--write` for a read only when the script's content only reads, so an agent that
passes no `--write` for a script that writes misleads them. Read-Only Inspection does not cover
`kit ssh run`: on the owner's servers only Acme Server Operations does, once the owner has
allowed server work in the session, and it excludes a script that prints database rows, logs,
mail or other user data, which kit would keep in its log on box.

**`ssh read ALIAS (--unit U [--user] | --status U... [--user] | --container C | --file PATH |
--ls PATH [--depth N] | --disk[=PATH] | --ps | --containers) [--since T] [--until T]
[--grep REGEX] [-i] [--lines N] [--out F] [--timeout 60]`** prints the last lines of a
systemd unit's journal, a docker container's log or a file on a host, searches the files
under a directory, lists a directory, or prints the disks and memory, the state of units, the
processes or the docker containers. kit builds the remote command and quotes every value
itself, so a pattern or path with spaces and quotes needs no quoting of its own. `--lines`
is 50, or 5 journal entries for each `--status` unit:

- `--unit` runs `journalctl --no-pager -o short-iso [--user] --unit=U [--since] [--until]
  -n N`; `--user` reads the ssh user's own units, such as box's `box-bot`, and is taken only
  with `--unit` or `--status`. With `--grep`
  journalctl keeps the N newest entries that match `--grep=REGEX` (PCRE) and stops there,
  newest first with `-r`, since journalctl 255 prints `-n` with `-g` that way anyway, and kit
  turns them back to oldest first, without the `-- Boot ID --` lines; N counts entries, so an
  entry of several lines prints all of them. No entries, also for a unit that does not exist,
  print `-- No entries --` and exit 0; a bad pattern exits 1.
- `--container` runs `docker logs --timestamps --tail N [--since] [--until] -- C 2>&1`, stdout
  and stderr together. With `--grep` kit checks the container exists, then keeps the last N
  lines of `docker logs` through `grep -E`, which reads the whole log since `--since`.
- `--file` runs `tail -n N -- PATH`, or `grep -E -e REGEX -- PATH | tail -n N`. A relative
  path, or one starting with `~/`, is in the ssh user's home directory, and one starting with
  `~USER/` in USER's; the same holds for `--ls` and `--disk`. A directory with `--grep` runs
  `grep -rnIE -e REGEX -- DIR`, which skips binary files with GNU grep (BusyBox grep searches them too), and prints the first N matches, not the last, as `path:line: text`,
  then `(more matches; the first N shown)` when there were more; grep stops there. grep
  searches every filesystem below DIR, `/proc` and `/sys` too, which BusyBox grep cannot
  exclude, so pick a DIR below them rather than `/`. A directory without `--grep` prints
  `kit: PATH is a directory` and exits 2.
- `--ls PATH` prints a file's own line, or the entries of a directory (or of the one a link
  points to) down to `--depth` levels (1 to 10, default 1), sorted by name with `LC_ALL=C`:
  `-rw-r--r-- root:root 13 2026-10-30 18:42 hostname`, mode, owner and group, bytes,
  modification time to the minute, the path below PATH, and `-> TARGET` for a link. It runs
  `find . -xdev -mindepth 1 -maxdepth N -exec stat -c '%A %U:%G %s %y %N' {} +` in the
  directory, so it stays on PATH's filesystem.
- `--disk` prints a line `MOUNT SIZE USED FREE USE% TYPE` from `df -PTk` for each
  filesystem, sizes in K, M, G and T, leaving out tmpfs, devtmpfs, overlay, squashfs, proc,
  sysfs, cgroup, devpts, efivarfs, ramfs and nsfs and a second mount of the same source, then
  `memory TOTAL, USED used, AVAIL available; swap TOTAL, USED used` from `/proc/meminfo`.
  `--disk=PATH` (with `=`, so a `--disk` before ALIAS leaves ALIAS alone) prints the sizes of
  PATH and of the directories in it, biggest first, the first `--lines` of them, from
  `du -H -x -k -d 1`, which follows PATH when it is a link, as `--ls` does, and stays on
  PATH's filesystem. Sizes are rounded before the unit is
  chosen: `1.0M`, never `1024K`.
- `--grep` over a directory, `--ls` and `--disk` meet entries the ssh user cannot read. kit
  counts the `Permission denied`, `Operation not permitted` and `No such file or directory`
  (an entry removed during the walk) errors of grep, find, stat, du and df into one
  `(N entries unreadable)` line after the output, and exits 0 for them. These commands run
  with `LC_MESSAGES=C`, and an `LC_ALL` moves to `LC_CTYPE`, so the messages are English on
  any host while `grep -i` keeps the host's case rules. PATH itself must be there and, for a
  directory, readable and searchable: otherwise kit prints the host's message, or
  `kit: PATH: Permission denied`, and exits 1; a PATH gone by the end of the walk prints
  `kit: PATH: No such file or directory` and exits 1. Any other error, also of awk, sed or sort that
  shape the output, is printed and exits 1.
- `--status U`, repeated for more units, runs `systemctl [--user] show` once for all of them
  and prints a line for each unit: `nginx active (running) since 2026-10-30 07:00:01 CET, pid
  811, 42M, 0 restarts`, the ActiveState and SubState, since when (the time an active or
  reloading unit became active, or an inactive or failed one inactive, on the host's clock),
  the main pid, the memory, the restarts and a LoadState other than `loaded` (`masked`), each
  part only when systemd has it. A unit whose file was removed while it still runs or after
  it failed ends in ` (unit file gone)`; any other unit systemd does not know prints
  `nosuch not-found`. Under each known unit come its last N journal entries
  (`journalctl --no-pager -o short-iso [--user] --unit=U -n N`, N 5 unless `--lines` is
  given), indented by two spaces, without the `-- Boot ID --` lines. A unit is down when it is
  inactive, failed, deactivating, activating in `auto-restart` (waiting to restart after a
  failure) or not found; the other states count as up. When a unit is down, the host prints
  `kit: not active: a, b` last and exits 4, and kit exits 1 with `HOST: not active: a, b`. A
  name that systemctl refuses, such as a template's `getty@.service`, fails the call for all
  units, so kit then asks for each unit alone: the bad one prints systemctl's error, the
  others their lines, and kit exits 1, as for a failing journalctl. A name with `*`, `?` or
  `[` exits 2: systemctl would expand the pattern to units kit cannot pair with names.
- `--ps` lists the processes busiest first, from
  `ps -ww -eo pid,ppid,user,pcpu,pmem,etime,args --sort=-pcpu,-rss`: the header, then the
  first N rows with each command cut to 200 characters after `--grep` matched the whole row,
  then `(M more; the first N shown)` when there were more. kit hides its own `sh` and the processes it started; the sshd processes of
  its connection (`sshd: USER [priv]`, `sshd: USER@notty`), and a login shell that did not
  replace itself with `sh`, stay in the list. It needs the procps `ps`: on another, such as
  BusyBox's, it prints `kit: --ps needs the procps ps` and exits 1.
- `--containers` lists the docker containers, running or not, newest first, from
  `docker ps -a --format 'table {{.Names}}\t{{.Status}}\t{{.Image}}\t{{.RunningFor}}'`:
  the header `NAMES STATUS IMAGE CREATED`, the first N rows, then
  `(M more; the first N shown)`.
- With `--ps` and `--containers`, `--grep` keeps the rows that `grep -E [-i]` matches
  anywhere in the row, so `--grep '^ *[0-9]+ +[0-9]+ +postgres '` picks a user's processes
  and `--grep '^app-'` the containers whose name starts with `app-`; the header always
  stays.
- `--since` and `--until` take `15m`, `2h`, `1d` or `30s` ago, or `YYYY-MM-DD[ HH:MM[:SS]]`
  (also with `T`) on the host's clock; any other form, an impossible date or time such as
  `2026-02-30` or `24:00`, a date before 1970-01-02 (on a host east of UTC an earlier date can
  fall before the epoch), and either with `--status`, `--file`, `--ls`, `--disk`, `--ps` or
  `--containers`, exit 2, as do `--grep` with `--status`, `--ls` or `--disk`, `--user` without
  `--unit` or `--status`, and `--depth` without `--ls`. `-i` matches `--grep`
  regardless of case. A filter that matches nothing exits 0; a missing container or file
  fails with the host's message and its exit code (grep's 2 for a missing file with
  `--grep`). With `--grep` the exit code is grep's error, else that of a failing
  `docker logs`, else that of `tail`.

The output is saved and printed as `ssh run` does it, with the same ALIAS check, log name,
`--timeout` and signals; kit prints up to N + 20 lines (a journal's boot lines and errors),
for `--status` (N + 2) × units + 20, before it cuts the middle, and `--json` adds the `command` it ran. The remote side is
`sh -s` reading kit's own command in POSIX sh, so a host without bash, such as Alpine's
BusyBox, runs it too. The command only reads, so auto mode can take `ssh read` for a
read; what it reads stays in kit's log on box, so logs that hold user data on the owner's
servers still need the owner's go-ahead.

```
$ kit ssh read web --unit nginx --since 2h --grep "upstream timed out" -i --lines 2
2026-10-29T13:02:11+02:00 web nginx[811]: upstream timed out (110) while reading response
2026-10-29T14:15:40+02:00 web nginx[811]: upstream timed out (110) while reading response
web read exit 0 after 0.4s: 2 lines, 180 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log
$ kit ssh read web --disk
/ 492G 209G 258G 45% ext4
memory 7.8G, 1.5G used, 6.3G available; swap 4.0G, 588M used
web read exit 0 after 0.9s: 2 lines, 87 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-204728.log
$ kit ssh read web --status ssh --status nosuch --lines 1
ssh active (running) since 2026-10-15 04:39:53 CET, pid 381473, 22M, 0 restarts
  2026-10-30T20:28:48+0100 web sshd[1245126]: pam_unix(sshd:session): session opened for user deploy(uid=1000) by (uid=0)
nosuch not-found
kit: not active: nosuch
web read exit 4 after 0.9s: 4 lines, 254 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-212847.log
kit: web: not active: nosuch
$ kit ssh read web --ps --grep 'sshd: '
    PID    PPID USER     %CPU %MEM     ELAPSED COMMAND
    107       1 root      0.0  0.0       00:00 sshd: deploy [priv]
    113     107 deploy    0.0  0.0       00:00 sshd: deploy@notty
web read exit 0 after 0.2s: 3 lines, 182 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-212827.log
```

**`ssh put ALIAS LOCAL... REMOTE [--mode 0644] [--sudo] [--timeout 60]`** copies local files
to a host. It is a write by its name, so it takes no `--write`.

- Each LOCAL is a regular file, or a link to one; a directory exits 2 and points to
  `kit deploy`, which publishes a tree, and so does anything else that is not a file, a
  missing one, and two LOCALs with the same name. kit checks every LOCAL before the first one
  goes. With several LOCALs, REMOTE ends in `/`, else kit exits 2; a REMOTE ending in `/` is a
  directory on the host that takes each file under its own name. A relative REMOTE, or one
  starting with `~/`, is in the ssh user's home directory, and one starting with `~USER/` in
  USER's. A target that is a directory on the
  host fails, with a hint to end REMOTE with `/` when it does not. For a user other than root
  a REMOTE that is a link is followed, as scp does: kit replaces the file it points to and the
  link stays. Root, through `--sudo` or a root login (the script asks `id -u`), follows no
  link: when REMOTE or a directory on its path is a link, the file fails with
  `REMOTE goes through a link (to RESOLVED); as root kit writes only a path without links; name
  RESOLVED`, so no user can point root's write at a file of their choice. kit compares the
  path with what `readlink -f` makes of it, so a path with `..`, `//` or `.` in it fails the
  same way.
- Each file goes in one ssh call (`ssh -o BatchMode=yes -T`), its content on stdin to a POSIX
  sh script kit builds and quotes, so a host without bash runs it too. The script hashes the
  host's copy with `sha256sum` and compares it with the local SHA-256: when they match it
  writes nothing and kit prints `unchanged`. Otherwise it writes the content to
  `.NAME.kit-XXXXXX` from `mktemp` in the target's directory, checks that file's hash, so a
  transfer cut short or a local file changed while it went replaces nothing, gives it a mode
  and an owner, and renames it over the target with `mv -f`: a reader on the host sees the
  old file or the new one, never a part. A failure removes the temporary file, and so do
  SIGHUP, SIGINT and SIGTERM; a closed connection raises no SIGPIPE in the script. The new
  file is a new inode: the old file's extended attributes and ACLs are not copied, and a hard
  link to the old file keeps the old content. As root on a host where SELinux is on,
  `chcon --reference` copies the old file's label; when that fails, the file is replaced
  anyway and the line ends in `; SELinux label not copied`.
- The mode is `--mode` (3 or 4 octal digits; another value exits 2), else the replaced file's,
  else the local file's (without the setuid, setgid and sticky bits). A replaced file keeps its
  owner and group, also with `--sudo`; a new file belongs to the user who wrote it, root with
  `--sudo`. A user other than root who may not give the file its old owner or group still
  replaces it: kit keeps the group when the user may, clears the setuid, setgid and sticky
  bits, and the line ends in `; owner not kept (was UID:GID); use --sudo to keep it`, or
  `group not kept`, or `owner and group not kept` (`warning` in `--json`). As root a failed
  `chown` fails the file. `--mode` on a file whose content is unchanged sets the mode in place
  and prints `unchanged, mode 600 (was 644)`.
- `--sudo` runs the script through `sudo -n -- sh -c …`, as `ssh run --sudo` does, with the
  same `HOST: sudo needs a password (sudo -n)` exit 1.
- One line per file; the files go in order, and the first failure stops the run with exit 1
  and the host's error, such as `mktemp: … Permission denied` for a directory the user cannot
  write. When ssh exits 255, kit prints ssh's own error lines before `no connection or login`,
  and `--json` ends the array with the failed file's `host`, `local`, `remote`,
  `result: "failed"` and those lines as `errors`.
  `--timeout` bounds each file's ssh call; a timeout or a signal kills ssh's process group as
  `ssh run` does, and the host replaces the file only if it got the whole content.
  `--json` prints an array of `host`, `local`, `remote`, `result` (`new`, `written`,
  `unchanged`, or `mode` for a mode set on an unchanged file), `bytes`, `was_bytes`,
  `warning`, `mode`, `was_mode` and `seconds`, with the files done before a failure.

```
$ kit ssh put web nginx.conf verifio.conf /etc/nginx/ --sudo
web:/etc/nginx/nginx.conf: written, 4 KB (was 3 KB)
web:/etc/nginx/verifio.conf: new, 1 KB
$ kit ssh put web nginx.conf /etc/nginx/ --sudo
web:/etc/nginx/nginx.conf: unchanged
```

**`ssh diff ALIAS REMOTE [REF:]LOCAL [--lines 80] [--timeout 60]`** compares a file or
directory on a host with the working tree or a commit, file by file, by SHA-256. It only reads
on the host, so auto mode can take it for a read.

- LOCAL is a file or directory of the working tree; in a directory kit takes the regular files
  below it, leaving out `.git` and links. A LOCAL that does not exist but has a `:` is
  `REF:PATH`, a path of the commit or tree REF relative to the repository root, also from a
  sub-project, `HEAD:` for the whole tree. kit reads it from
  `git --literal-pathspecs archive --format=tar REF -- PATH`, as `kit deploy` ships it:
  `export-ignore`, `export-subst` and the `eol` attributes apply, and links and submodules
  are left out. A REF git does not know, a PATH not in it or with `..`, a file PATH that
  `export-ignore` leaves out or that is a link, and a LOCAL that is missing exit 2.
- REMOTE is a path on the host; a relative path, or one starting with `~/`, is in the ssh
  user's home directory, and one starting with `~USER/` in USER's. kit runs a POSIX sh script through `ssh -o BatchMode=yes -T`, so a
  host without bash runs it too. It only reads and tests each entry itself: for a directory
  it walks `find . -name .git -prune -o -type d -exec sh -c … \; -prune -o -type f -exec …`,
  so it leaves out `.git` and links, reports each directory the ssh user may not list or
  search and leaves out what is below it, reports each file the user may not read, and hashes
  the others with one `sha256sum` per batch of find through `xargs -0` (a name with a newline,
  a carriage return or `\` gets a call of its own); for a file it runs `sha256sum < REMOTE`.
  The answer is NUL-separated records, so any byte in a name comes through, and paths are
  compared as bytes. A file removed during the walk counts as missing on the host; a failure
  of find, or a file sha256sum cannot read, exits 1 with the host's message. A REMOTE that is
  missing makes
  every local file `missing on host`; a REMOTE below a directory the user may not search, or
  one it may not read, makes them `unreadable on host`. A REMOTE that is neither a file nor a
  directory, a file against a directory either way, also one the user may not read, and a
  host without `sha256sum` exit 1.
- kit prints the files that are not the same, sorted by path, as `differs PATH`,
  `missing on host PATH`, `only on host PATH` and `unreadable on host PATH`, the first
  `--lines` of them, then `(M more; the first N shown)`, then a summary line. The local files
  below an unreadable directory are `unreadable on host`, and so is the directory when no
  local file is below it. A name that is not UTF-8 or holds a newline or another control
  character is printed quoted, with `\xNN` and `\n` escapes.
- The exit code is 0 when every file is the same, else 1. `--json` prints `host`, `remote`,
  `local`, the counts `same`, `differ`, `missing`, `only_on_host` and `unreadable`, `seconds`
  and `files`, every file with its `path` (bytes that are not UTF-8 replaced) and `status`
  (`same`, `differs`, `missing`, `only-on-host`, `unreadable`). `--timeout` bounds the ssh
  call; a timeout or a signal kills ssh's process group, and its pidfile lets the next
  `kit ssh run`, `read` or `diff` stop an ssh a killed kit left, as for `ssh read`. When ssh exits 255, kit
  prints ssh's error lines before `no connection or login`.

```
$ kit ssh diff web /srv/app/current/server HEAD:server
differs index.js
missing on host lib/mail.js
only on host public/robots.txt
web:/srv/app/current/server vs HEAD:server: 40 same, 1 differ, 1 missing, 1 only on host
kit: web:/srv/app/current/server: 3 of 43 files not the same as HEAD:server
```

**`ssh get ALIAS REMOTE... [--out DIR|FILE] [--sudo] [--max-mb 100] [--timeout 60]`** copies
files from a host to here and writes nothing on the host, so auto mode can take it for a read.

- REMOTE is a file, a glob the host expands (quote it, so the local shell leaves it alone), or
  a directory, which comes whole with its tree. A relative REMOTE, or one starting with `~/`,
  is in the ssh user's home directory, also with `--sudo`. A word that names an existing path
  is that path even if it holds glob characters; otherwise it is a glob, expanded by the
  host's sh without word splitting, so a name with spaces or parentheses comes whole. A word
  that matches nothing fails with the host's `No such file or directory`. A socket, a pipe or
  another file that is neither a regular file nor a directory fails. A link named by REMOTE is
  followed; inside a directory links are left out, and so are empty directories. A word
  without glob characters under a directory the ssh user cannot search, or a glob in a
  directory the user may search but not read (mode 0711), fails with `Permission denied` and
  the `--sudo` hint, not `No such file or directory`.
- One ssh call (`ssh -o BatchMode=yes -T`) runs a POSIX sh script that kit builds and quotes,
  with `LC_MESSAGES=C` (and an `LC_ALL` moved to `LC_CTYPE`, so globs over multibyte names
  keep working) so kit reads the host's messages whatever its locale. The script expands the
  words and walks the directories with `find`, writes nothing, and prints a listing of the
  files with their sizes (NUL-ended records, so a name with a space, quote or newline comes
  through). kit answers on ssh's stdin with each file it wants once, and the SHA-256 of its
  local copy when it has one; `xargs -0` hands them to the script, which sends each file as a
  frame: a header line `f PATHLEN SIZE MODE`, the PATHLEN bytes of the path, exactly SIZE bytes
  of content and a line with the file's SHA-256. A file whose hash matches kit's is not sent:
  the host hashes it first and sends only `u` and the path. Otherwise the host hashes the file
  after sending it, or, when kit has a copy, before (it has hashed it already). Every length is
  declared, so the stream cannot slip out of step: a file that changes size while it is sent is
  cut or padded with zeros to SIZE, and its trailer hash then differs from the hash of what kit
  received. A sent file is read twice on the host, since the second read is what catches a
  change during the send. kit writes each file to a temporary file `.kit-PID-N.tmp` in the
  nearest directory of the target that exists inside `--out` (or `ssh/ALIAS/`, or the parent of
  an `--out` file), making that directory when none is, while it arrives; hashes what it
  received, and renames the file into place, making its directories then, only when the hash is
  the host's trailer: a skipped file leaves no empty directories below it. A directory kit
  cannot make fails each file below it with that first error, without another try. A file that
  changed while it was sent is not installed: for a file REMOTE names that is an error
  (`changed while copied; PATH is as it was`, exit 1 at the end of the run), for one a glob
  or a directory found a `warning:` line (`skipped, it changed while copied`), as for one that
  vanished between the listing and its frame. A file REMOTE names that is gone, that is no
  regular file any more (`not a regular file now`), or that the user may not read, fails the
  run at its end (exit 1), and so does any file the host has and cannot read, also one a glob
  or a directory found (an I/O error, a security module: `the host has it and could not read
  it`); a planned file the stream ended without a frame for is handled as
  gone; the other files still arrive and land.
  A stream cut short (the connection closed, or the timeout) fails with `the stream was cut
  short in …`; the temporary file goes, also on a signal, and the files that already landed
  stay and are listed. The ssh has a pidfile and the sweep of an ssh a killed kit left, as an
  `ssh read` has; a timeout or a signal kills its whole group.
- A file that a glob or a directory found and that vanishes before its frame, or while `find`
  walks, is skipped with a `warning:` line on stderr naming it, and so is a glob match that
  vanished between the expansion and its test. Any other listing error fails the run with the
  host's message before a byte of content is sent.
- The files go to `ssh/ALIAS/` in kit's output directory (`$CLAUDE_JOB_DIR/tmp/kit/`, else the
  project's `runtime/kit/`, else the system temporary directory), a file under its name, a
  directory under its name with its tree. With `--out` they go there instead: a directory (made
  if missing; a path ending in `/` is one), or the file itself when REMOTE is one word with no
  glob characters that names one file and `--out` is no existing directory. A glob always
  means a directory, however many files it matches. Without `--out` kit writes nothing under
  git. Two files for one local path, such as `/a/x.log` and `/b/x.log`, and a file and a
  directory for one place exit 2 before anything is copied; the same file named twice is
  copied once; the same file named for two places (`/etc/nginx/nginx.conf /etc/nginx`) is
  sent once and lands at both. On a Mac places are compared without regard to case, so `README` and `readme`
  of one host directory exit 2 too: on that file system they are one file.
- A local file with the host's content stays and is reported `unchanged` (the host compares
  it with kit's hash and does not send it). A local file whose size or mtime changed between
  kit's hash and the host's answer is fetched whole by a second ssh call, within the same
  `--timeout`; a local file kit cannot read gets no hash, and fails alone when kit cannot
  read it to replace it either. Another content replaces the file whole,
  which keeps its permissions; a new file gets the host's mode without setuid and setgid and with owner read
  and write added, so a root-only file of mode 000 or 200 stays readable here (owner and times
  are not copied, so a file that is private on the host is private here).
- A directory is listed before any content is sent. kit prints `HOST:PATH: directory, N files,
  SIZE` and refuses it, exit 2, when its files add up to more than `--max-mb` (100): the
  message names the count and size and says to raise `--max-mb` for the tree and `--timeout`
  for a large copy, and kit stops the ssh before the first byte of content is read. The limit
  covers each directory's tree, not files named or matched one by one.
- `--sudo` runs the script through `sudo -n -- sh -c …`, as `ssh put --sudo` does, with the
  same `HOST: sudo needs a password (sudo -n)` exit 1. Without it, a file the user may not
  read fails with the host's `Permission denied` and a hint to use `--sudo`, alone, also when
  a directory holds it and the host has no `stat`. A directory with
  an entry the user cannot list fails the listing, nothing is copied.
- One line per file, as `put` prints them, when the file lands, the paths as the host and
  kit's output directory have them (a name with a control character is quoted with escapes).
  A file that fails (gone, unreadable, changed) does not stop the others; the run exits 1 at
  its end with the first error, and prints the others on stderr. A listing error, a refusal or
  a local error (a destination that is no regular file, a full disk) stops it at once. When ssh
  exits 255, kit prints ssh's own error lines before `no connection or login`, also when the
  stream broke off in a way kit could not read; an error of kit's own (a refusal, a local
  error) is reported as itself. `--json` prints
  an array of `host`, `remote`, `local` (absolute, also for a relative `--out`), `result`
  (`new`, `written`, `unchanged`), `bytes`, `was_bytes` (the size of the file replaced),
  `sha256` and `seconds`, with the files done before a failure, and an entry of `host`,
  `remote`, `local` (absolute, left out when no place is known), `result` `failed` and `errors`
  (ssh's lines after a 255, or the reason for one file) for a failure; each planned file a
  failed call left unwritten gets such an entry with the call's error, one queued for the second
  call with `changed here meanwhile and was not fetched again`, and every failure of a
  file prints on stderr before the call's error. `--timeout` (60)
  bounds the whole run, the transfer included, as `put` bounds its call: on a timeout kit
  kills ssh's group, prints the files that landed, and exits 1 with `raise --timeout for a
  large copy` (an error of kit's own that stops ssh, such as a refusal, is reported as itself,
  not as a timeout); a signal does the same and exits 128 + N. The host needs a POSIX sh, `find`,
  `grep`, `head -c`, `xargs -0` and `sha256sum` or `shasum`: a host that lacks `xargs`, its
  `-0` or both hashers stops the script with a line and exit code of kit's own, and kit exits 3
  with that line (any other exit of the host is a plain failure, exit 1). `stat` takes `-c` or
  `-f`; with neither the size comes from `wc -c` and a new file gets mode 644. GNU, BusyBox and macOS
  tools do, and `put` needs a POSIX sh only.

```
$ kit ssh get box-root /srv/orbit/logs/latest.log '/srv/orbit/*.toml' --sudo
box-root:/srv/orbit/logs/latest.log -> runtime/kit/ssh/box-root/latest.log: new, 412 KB
box-root:/srv/orbit/orbit.toml -> runtime/kit/ssh/box-root/orbit.toml: written, 2 KB (was 2 KB)
$ kit ssh get box-root /srv/orbit/data
box-root:/srv/orbit/data: directory, 31 files, 8.2 MB
box-root:/srv/orbit/data/a.tsv -> runtime/kit/ssh/box-root/data/a.tsv: unchanged
```

## A refused connection

A read tries its ssh call once more, after 1.5 s and within its `--timeout`, when ssh exits 255,
nothing came on stdout, and ssh's stderr (the log of `ssh run`, where the two are one) holds only
lines of a connection that failed before the login: `Connection refused` or `No route to host`
on connect, nc's `connection failed, SOCKSv5 error:` through box's proxy, a
`kex_exchange_identification:` line (a reset or a closed connection), or a banner exchange that
timed out. The reads are `ssh run` without `--write`, `read`, `diff` and `get`, `sessions
--host`, `db query --host` (its first call), the check of box in `kit init` and the upload of
`test --on`. Any other line rules the retry out; the log of `ssh run` starts anew for the retry.
When the retry fails the same way, the error says `the host refused or dropped the connection
twice, before the command started; such a refusal often passes within a minute`: run the same
kit command again then, as plain ssh meets the same refusal. A read with no time left for the
retry says the same without `twice`.

A call that may write runs once, as its program's own output may look like ssh's lines: `ssh run
--write`, `ssh put`, the steps of `kit init` on box, the stages of `test --on` and `kit deploy`.
Such a refusal ends it with `the connection failed with a message like a refusal, yet the command
may have run on the host; such a refusal often passes within a minute`: check the host's state
(with `kit ssh read`, for one) before running it again. `wait --host` neither retries nor adds
the advice: a refused poll is one failed poll, and the wait polls again until its deadline. The
exit code stays 1.
