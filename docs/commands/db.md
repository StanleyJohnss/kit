# kit db query — read-only SQL

**`db query (--sql SQL | --file F) [--container C | --host H [--os-user U]] [--database D]
[--user U] [--out F] [--timeout 60] [--lines 80]`** runs SQL with psql against PostgreSQL, on
this machine, in a docker container or on a host over ssh, saves its whole output and prints
its first and last lines, as `kit run` does. `--sqlite PATH` reads a SQLite file the same way
([below](#kit-db-query---sqlite--sqlite-read-only)).

- `--project` picks the `kit.toml` that `[db]` is read from; psql still runs in the
  current directory, not in the `--project` one.
- `[db]` in `kit.toml` gives `container`, `host`, `os_user`, `database` and `user`, `sqlite`
  for `--sqlite` and `scratch_image` for `kit db scratch` (below); each flag overrides its key, and `--container` or `--host` overrides `container`, `host` and
  `os_user`, which only `--os-user` then gives. With neither a key nor one of `--container`,
  `--host`, `--database` and `--user` kit exits 2, and so does an empty value, a container or
  system user name that starts with `-`, a host ssh would not take as one, `--os-user` without
  a host, and, whatever the flags, `[db]` with both `container` and `host` or with `os_user`
  but no `host`, naming the flag or the key (`kit.toml: [db] database`). `--container C` runs
  `docker exec C timeout ... SECONDS psql ...`; `--host H` runs psql on H (below); without
  either kit runs the `psql` on PATH, with the `PG*` variables of kit's environment. kit needs
  psql 9.6 or newer (versions such as `18beta1` count), and `timeout` in a container or on a
  host: it runs `psql --version` first, the way the query will run it, and exits 3 when psql,
  docker, ssh or `timeout` is missing or psql is older, naming what to install. A container
  docker cannot run in exits 1 with docker's message (`No such container: C`). `kit doctor`
  lists psql and docker. The database and the role go into psql's connection string quoted,
  so a name with spaces or quotes stays a name.
- **On a host** kit runs `ssh -o BatchMode=yes -T -- H 'sh -s'`, as `kit ssh read` does, so
  `H` is an alias from `~/.ssh/config` or `USER@HOST` and a key without a passphrase prompt
  logs in, and feeds sh its commands through stdin: `cd /`, then `exec` with
  `sudo -n -u U --` for `--os-user U`, `timeout ... SECONDS` and psql's words, each quoted once
  in single quotes, with stdin from `/dev/null`. The login shell only starts `sh -s`, so the SQL
  reaches psql as kit split it whatever quotes, `$(...)`, backticks or `;` it holds, and `cd /`
  keeps psql run as `U` from warning that it cannot enter the login's home. No password or
  other secret goes on any command line: psql connects with what the host gives the login
  user, or `U` through sudo, such as peer authentication over the local socket, `~/.pgpass` or
  the `PG*` variables of the login's environment.
- **`--os-user U` needs sudo for `timeout`.** sudo runs the `timeout`s as `U`, so they may
  signal psql, which runs as `U` too: a `timeout` run as the login could not, and sudo does
  not pass on signals from its own process group. So the host's sudoers must let the login
  user run `timeout` as `U` without a password, and since `timeout` runs any program, that
  amounts to running any command as `U`; a rule that allows only psql as `U` no longer works.
  sudo that wants a password fails at once (`-n`), and kit exits 1 with `H: sudo needs a
  password to run timeout and psql as U (sudo -n): let the login user run any command as U
  without one, as timeout needs, or leave out os_user`.
- **The first ssh login does kit's checks in one go.** sh prints the host's `getconf ARG_MAX`
  and the size of its environment, for the limit on psql's arguments below, then runs
  `psql --version`, bounded by 5 s at most, and, when that exits 0, the role's session
  (below), bounded by what is left of `--timeout` after it, each with its own `timeout`s. kit
  reads the answers from stdout, and what went wrong from the last line of that step's own
  stderr, which sh marks, the last MiB kept: an ssh that cannot connect or log in exits 1 with
  `H: ssh exited with 255: no connection or login: ` and ssh's last line; a missing psql,
  `timeout` or sudo exits 3 with `psql not found on H: ` (or `timeout`, `sudo`) and the host's
  message, in the query's run too; a role session that fails exits 1 with psql's error, such
  as `app: psql could not connect or read the role: psql: error: ... FATAL:  database "app"
  does not exist`; limits that are no numbers or leave no room exit 1 with
  `H: sh printed limits kit cannot use: ...`. kit times the login, until sh prints its limits,
  and kills ssh's process group, a ProxyCommand with it, only after both steps' `timeout`s had
  their time from then, plus 4 s. The query runs in a second login.
- **The role is the boundary.** The connection takes the role `pg_read_all_data` from its
  start (`options='-c role=pg_read_all_data'`), so it is the session's own role, which
  `RESET ROLE` returns to; `SET ROLE NONE` would give the connecting role back, so kit refuses
  `role`, `reset` and `discard` in the SQL (below). `pg_read_all_data` (PostgreSQL 14 and
  newer) may read every table, view and sequence and write none, and a superuser that takes it
  loses its superuser rights: rows that row-level security hides, settings only a superuser may
  read and other sessions' query texts in `pg_stat_activity` stay hidden. kit first asks, in a
  psql session of its own, whether the connecting role is a superuser and whether it can take
  `pg_read_all_data`:
  - it can (a superuser, or a member of the role, on PostgreSQL 14 or newer): the SQL runs as
    `pg_read_all_data`, and the summary says `read as pg_read_all_data`. A `$user` entry of
    `search_path` is replaced with the connecting role's name, quoted, so its own schema is
    found as before;
  - it cannot and is a superuser (PostgreSQL 13 and older): kit exits 2 with
    `the role is a superuser and the server has no pg_read_all_data for it to take: kit needs
    PostgreSQL 14 or newer, or a role that is not a superuser`;
  - it cannot and is no superuser: kit warns
    `kit: warning: postgres: the role cannot take pg_read_all_data, so the SQL runs with its own
    privileges`, and the role's privileges are the boundary.
- **psql does not read the SQL.** kit splits the SQL into statements at the `;` outside strings
  and comments and gives psql each one in a `-c` of its own, which psql sends to the server as
  one message without reading it: no statement can hold a psql command, and nothing in one
  changes how the server reads the rest of it. A statement may hold up to 128 KiB (Linux's
  limit for one argument), and all of psql's arguments, with about 150 bytes of kit's own for
  each statement, must fit the system's limit together with kit's environment
  (`getconf ARG_MAX`, often 2 MiB on Linux, 1 MiB on macOS), on a host the host's limit
  together with the environment its sh passes on: kit exits 2 on more, so run fewer or shorter
  statements at a time. The SQL shows in `ps` while psql runs, on a host too. psql runs with no
  `~/.psqlrc` and no password prompt (`-X -w`) and prints rows unaligned with tabs between the
  fields and no row count. The connection reads UTF-8, makes every transaction read-only by
  default, sets `statement_timeout` to `--timeout` and keeps `\` literal in plain strings.
- **One read-only transaction.** kit's own steps run after `BEGIN READ ONLY`, so a pooler that
  hands out a server per transaction keeps them on the server the statements run on: the
  `search_path` above, the check below, prepared, and a `SELECT` that sets a setting named for
  the run, which the SQL cannot know; the `SELECT` gives the transaction its snapshot, so
  `SET TRANSACTION READ WRITE` fails. An `INSERT`, `UPDATE`, `DELETE`, DDL, `nextval` or a
  function that writes fails with `ERROR:  cannot execute DELETE in a read-only transaction`.
  psql stops at the first error, its own ones such as a failed write of `COPY` output included,
  so the error is the last line and no further statement runs. kit's check runs before the
  first statement and after each, and stops psql unless the setting is still there, the
  transaction and the default for new ones are still read-only, `statement_timeout` is still
  `--timeout`, the role is still the one above and the client encoding and
  `standard_conforming_strings` are still kit's:
  - before the first statement, kit exits 1 with `the connection did not get the role and
    settings kit puts in its startup options, so no statement ran`, as through a pooler such
    as PgBouncer that drops them (`ignore_startup_parameters`): connect to PostgreSQL itself;
  - after a statement, kit exits 1 with `a statement left kit's read-only transaction, or
    changed the role or how the server reads SQL, so psql stopped after it`.

  A statement that left kit's transaction and then failed in the same message, which would
  take a split kit's lexer got wrong, ends with its error, and every transaction after it is
  read-only by default. A `ROLLBACK` comes last.
- Before psql starts, kit refuses with exit 2 what is most likely a mistake, a filter in front
  of the role and the read-only transaction:
  - anywhere in the SQL, in strings and comments too, so no difference between kit's reading
    and the server's can hide them: `role`, `reset`, `discard`, `authorization`,
    `session_authorization` and `set_config`, which could give the session its own role back;
    `standard_conforming_strings`, `backslash_quote`, `client_encoding` and `NAMES` after
    `SET`, `LOCAL` or `SESSION`, which change how the server reads SQL; `READ WRITE`; and
    `U&'...'` and `U&"..."`. A pair matches with whitespace and comments between its words;
  - outside strings and comments, read as PostgreSQL reads them (`'...'`, `E'...'` and the
    strings each continues into across a newline, `$tag$...$tag$`, `--` and nested `/* */`
    comments, `"..."` identifiers as the words they spell): a `\`, which psql would run as one
    of its commands at the start of a `-c`; a `/*` comment that does not end; a statement that
    starts with `BEGIN`, `START`, `COMMIT`, `ROLLBACK`, `END`, `ABORT`, `PREPARE TRANSACTION`,
    `DO`, `CALL`, `LOCK`, `ANALYZE`, `VACUUM`, `CLUSTER`, `REINDEX`, `CHECKPOINT` or `LOAD`; a
    `COPY` that writes anywhere but `TO STDOUT`; and, except in a `SHOW`, `commit`,
    `rollback`, `abort`, `savepoint`, `release`, `prepare`, `execute`, `END WORK`,
    `END TRANSACTION`, `SESSION CHARACTERISTICS`, the read-only and timeout settings, the
    functions that run SQL text (`query_to_xml` and its kin, `cursor_to_xml`, `ts_stat`,
    `ts_rewrite`, `connectby`, every `crosstab*`, `dblink*` and `pg_background*`) and those,
    named one by one, that signal backends, reload the configuration, rotate the log, switch
    or replay the WAL, manage replication slots and origins or backups, reset statistics, or
    write files.

  So `t.end`, `'front-end'`, `CASE ... END`, `name ~ '\d'`, `SHOW transaction_read_only` and
  `current_setting('default_transaction_read_only')` pass, while a column named `role` is
  refused.
- The output, stdout and stderr in order, goes to `--out F`, a new file, else
  `db/HOST-YYYYMMDD-HHMMSS[-N].log` on a host, `db/CONTAINER-…` in a container, `db/local-…`
  otherwise, in kit's output directory. kit prints all the lines when there are at most
  `--lines`, else the first half and the last half around a line naming the file, then a
  summary line named by the database, else the host, else the container:

```
$ kit db query --container kit-pg --user postgres --database postgres --sql 'SELECT current_user'
current_user
pg_read_all_data
postgres read as pg_read_all_data exit 0 after 0.1s: 2 lines, 30 B in $CLAUDE_JOB_DIR/tmp/kit/db/kit-pg-20261031-020141.log
$ kit db query --host sshbox --os-user postgres --database app --sql 'SELECT session_user, current_user'
session_user	current_user
postgres	pg_read_all_data
app read as pg_read_all_data exit 0 after 0.3s: 2 lines, 52 B in $CLAUDE_JOB_DIR/tmp/kit/db/sshbox-20261031-035556.log
$ kit db query --container kit-pg --user postgres --sql 'SET ROLE postgres'
kit: kit runs only reads: role could change the role or how the SQL is read; kit refuses it anywhere in the SQL, strings and comments too
```

- `--timeout` bounds each statement on the server and the whole run, kit's first two psql
  calls (`psql --version` and the role's session) included; each psql runs in a process group
  of its own, and at the end of `--timeout` or on Ctrl-C, SIGTERM or SIGHUP kit kills those two
  at once and prints `psql stopped after 60s, before the SQL ran` or exits with 128 + the
  signal. On a host the two run in one ssh login, whose process group kit kills at the stop
  above or at once on a signal, with the same message. The query's psql has a pidfile, as
  `kit run`'s program does; at the end of `--timeout`, or on Ctrl-C, SIGTERM or SIGHUP, kit
  sends it SIGINT, on which psql cancels the query on the server, a second SIGINT 0.5 s later, since psql lets one that comes between two
  statements pass and cancels the next statement on the second, SIGTERM 0.5 s after that and
  SIGKILL 2 s later. In a container two `timeout`s get the seconds left of `--timeout` when
  psql starts: they send psql SIGINT then, a second SIGINT 1 s later and SIGKILL 2 s after the
  first, and kit stops docker itself 4 s after the end of `--timeout`. Ctrl-C, SIGTERM or
  SIGHUP stop only docker: psql in the container runs on until `timeout` or the server's
  `statement_timeout` ends it. On a host the same two `timeout`s run after sudo, as `U`, so
  their signals reach psql; they get the seconds left of `--timeout` when kit starts the
  query's ssh, and their clock starts when sh runs them, after ssh logged in. The query's ssh
  has a pidfile, by which the next `kit db query` stops an ssh a killed kit left, by its pid,
  as `kit ssh read` does. kit kills ssh's process group, a ProxyCommand such as `nc` with it,
  as `kit ssh read` does, 4 s after the end of `--timeout` plus the time the first login took,
  so the `timeout`s on the host finish first, and at once on Ctrl-C, SIGTERM or SIGHUP; psql
  on the host runs on until `timeout` or the server's `statement_timeout` ends it.
- The exit code is 0 when psql exits 0, else 1 with `kit: postgres: psql exited with 1` (or
  `docker exited with 1`, or `psql on H exited with 1`) on stderr; on a host ssh's 255 exits 1
  with `ssh exited with 255: no connection or login to H`, and a psql, `timeout` or sudo gone
  since the first login exits 3, as there. A run that `timeout` stopped (GNU's exit 124), or
  that failed after `--timeout` seconds (busybox's `timeout`, in Alpine images, passes on
  psql's exit), prints `stopped after 60s` in the summary and exits 1. `--json` prints
  `database`, `user`, `container`, `host`, `os_user`, `role` (`pg_read_all_data` or null),
  `exit`, `timed_out`, `seconds`, `output`, `lines`, `bytes` and the `shown` lines.

# kit db query --sqlite — SQLite, read-only

**`db query --sqlite PATH (--sql SQL | --file F) [--host H [--os-user U]] [--out F] [--timeout
60] [--lines 80]`** reads a SQLite database as `db query` reads PostgreSQL: kit splits the SQL
into statements at the `;` outside strings and comments, runs them in one read-only
transaction (a `COMMIT` or `ROLLBACK` in the SQL ends it, and the rest runs on its own), stops
at the first error, saves the whole output and prints its first and last lines and the summary
line:

```
$ kit db query --sqlite data/bot.db --sql "SELECT status, count(*) FROM jobs GROUP BY 1; PRAGMA table_info(jobs)"
status	count(*)
done	2
new	1
cid	name	type	notnull	dflt_value	pk
0	id	INTEGER	0		1
1	status	TEXT	0		0
bot.db read exit 0 after 0.0s: 6 lines, 98 B in $CLAUDE_JOB_DIR/tmp/kit/db/bot-db-20261108-022225.log
$ kit db query --host acme-panel --os-user app --sqlite /var/lib/private/app/state.db --sql 'UPDATE s SET v = 1'
Error: statement 1: attempt to write a readonly database
state.db read on acme-panel with python3 exit 1 after 0.3s: 1 lines, 57 B in $CLAUDE_JOB_DIR/tmp/kit/db/acme-panel-state-db-20261108-022624.log
kit: state.db: python3 on acme-panel exited with 1
```

- The file is `--sqlite PATH`, else `sqlite` in `[db]`, unless `--container`, `--database`,
  `--user` or `--scratch` asks for PostgreSQL. `--sqlite` with one of those flags exits 2, and
  so does `[db] sqlite` next to `container`, `database` or `user` for every `kit db query`
  without `--scratch`. A relative `--sqlite` starts at the current directory, a relative
  `[db] sqlite` at the project's root. `--host H` reads the file on H (below), with
  `--os-user`; `host` and `os_user` in `[db]` apply only with `[db] sqlite`, so an explicit
  `--sqlite` is read on this machine unless `--host` is given, even where `[db]` names a
  PostgreSQL host. On a host the path must be absolute. A path that is empty, missing, no file
  or unreadable exits 2, on a host too.
- **The output matches psql's:** for each statement that has columns a header line of their
  names, then its rows, tabs between the fields, no row count. NULL is empty, integers are
  decimal, reals are written as Python's `repr` writes them (`0.30000000000000004`, `1e+16`),
  text as it is and a blob as `\x` and its hex digits, as psql writes bytea. A failure ends the
  output with `Error: statement 2: ` and SQLite's message, and kit exits 1 with
  `kit: bot.db: statement 2 failed: ...` (on a host `python3 on H exited with 1`). The sqlite3
  shell on a host writes its own way: reals with 15 digits (`0.3`, `1.0e+16`), blobs raw, no
  header for a result without rows, and `Runtime error near line 3: ...`.
- **Nothing can write**, in three layers:
  - before anything runs, kit refuses with exit 2 what could open or write another file, load
    code or set the read-only switch back. Outside strings and comments, read as SQLite reads
    them (`'...'` strings, `"..."`, `` `...` `` and `[...]` names as the words they spell, `--`
    and `/* */` comments, any case): `ATTACH`, `DETACH`, `VACUUM` (`VACUUM INTO` writes a new
    file even from a read-only connection); a `PRAGMA` with a value (`= V` or `(V)`) except
    those whose value names what they read (`table_info`, `table_xinfo`, `table_list`,
    `index_info`, `index_xinfo`, `index_list`, `foreign_key_list`, `foreign_key_check`,
    `integrity_check`, `quick_check`), and `wal_checkpoint`, `optimize` (`pragma_optimize` too)
    and `incremental_vacuum` with none; `load_extension` and `fts3_tokenizer`, which load code.
    A NUL byte anywhere, and a string, quoted name or `/*` comment that does not end, are
    refused too. When the host's sqlite3 shell reads, kit also refuses, after the first login,
    the shell's functions that touch files or run SQL text (`readfile`, `writefile`, `edit`,
    `fsdir`, `zipfile`, `zipfile_cds`, `sha3_query`, `eval`) outside strings and comments, and,
    strings and comments too, a line, or a statement after its `;`, that starts with `.`, which
    the shell runs as its own command (`.shell`, `.system`, `.output`). So a column named `edit`
    is refused there, quoted or not, and passes on this machine and with python3;
  - the file opens read-only (`SQLITE_OPEN_READONLY`; on a host `file://PATH?mode=ro`, the path
    percent-encoded), never as immutable, with `PRAGMA query_only=1` before the SQL, so an
    `INSERT`, `UPDATE`, `DELETE`, DDL or `BEGIN IMMEDIATE` fails with
    `attempt to write a readonly database` and the file stays byte for byte as it was;
  - SQLite's authorizer, which sees each statement as SQLite parsed it, denies `ATTACH`,
    `DETACH`, the pragmas and the functions above (`not authorized`), the limit on attached
    databases is 0, which stops the `ATTACH` inside `VACUUM INTO` as well, and the connection
    makes no checkpoint when it closes.
- **Beside an application that writes**, kit reads as the application's other connections do,
  never as immutable, which can return a torn state: in WAL mode the read sees the last commit
  and does not wait for the writer; with a rollback journal a writer's lock makes kit wait, and
  kit's read delays the writer's commit until it ends. A wait for a lock counts toward
  `--timeout`, and one that outlasts it exits 1 with `kit: bot.db: the database stayed locked
  past --timeout (60s), at statement 1: another connection holds its lock`. A WAL database may
  keep the `-wal` and `-shm` files a reader opened next to it.
- **On this machine** kit reads with its built-in SQLite and needs no program. `--timeout` stops
  a statement at its end (`stopped after 60s` in the summary, `kit: bot.db: the read stopped
  after 60s, at statement 1`); Ctrl-C, SIGTERM or SIGHUP stop it at once, in a wait for a lock
  too, and kit exits with 128 + the signal.
- **On a host** kit logs in twice with `ssh -o BatchMode=yes -T -- H 'sh -s'`, as for psql. The
  first login runs, as the read will (`cd /`, `sudo -n -u U --` for `--os-user U`, then the two
  `timeout`s, bounded by 5 s), a check for `python3` with its `sqlite3` module, else a
  `sqlite3` shell that takes `-safe` (3.37 and newer); with neither kit exits 3 with `H: kit
  reads SQLite there with python3 and its sqlite3 module, or with sqlite3 3.37 or newer (for
  -safe), and found neither`. The second runs the reader with the SQL in a quoted heredoc of
  sh's stdin, so no SQL reaches a command line (`ps` shows `python3 -I -`, or `sh -c` checking
  the path and the sqlite3 shell's words, each quoted once). Both readers first check the path
  as kit does on this machine, as the user they read as, and kit exits 2 with the same message:
  - `python3 -I -` reads kit's program and its arguments, the path and the statements as base64
    JSON, and does what kit does on this machine: `mode=ro`, `query_only`, the authorizer, the
    attached limit and a stop at the end of `--timeout`. Its SQLite must be 3.8.0 or newer, for
    `query_only`; an older one exits 3 with `H: the host's SQLite 3.7.17 is older than 3.8.0`;
  - `sqlite3 -safe -readonly -batch -bail -header` with a tab separator, `.timeout`,
    `PRAGMA query_only=1` and `BEGIN` in `-cmd`s reads the statements, each ended by `;` on a
    line of its own. Safe mode refuses `ATTACH`, and so `VACUUM INTO`, and `readfile`,
    `writefile`, `edit`, `load_extension` and `zipfile`; kit's check before covers `fsdir`, which
    safe mode leaves, and the dot-commands.

  The reader's lock wait and stop end a second before the `timeout`s send SIGINT; python3 sets
  each statement's lock wait to the time left, and its stop at that end reads as a timeout
  (`stopped after 60s`), as on this machine. `--os-user U` reads a file only U may, such as one
  under `/var/lib/private`, and needs the sudoers rule psql needs. An ssh that cannot log in, a
  sudo that wants a password and a missing `timeout` or `sudo` exit as for psql; a reader that
  fails exits 1 with `kit: state.db: python3 on H exited with 1`, its error the last line
  shown. kit names a lock only when the reader exited with 1 and SQLite's message in its own
  error line is the lock's (`Error: statement N: database is locked`, the shell's `Runtime
  error near line N: database is locked (5)` or `Parse error ...`), so a row or a message that
  quotes those words does not count. On a production host every call needs the owner's
  go-ahead, as `kit db query --host` does.
- The output goes to `--out F`, else `db/FILE-YYYYMMDD-HHMMSS[-N].log`, on a host
  `db/HOST-FILE-…`, in kit's output directory (FILE the file name's letters and digits:
  `bot-db`). `--json` prints `sqlite` (the path read, absolute on this machine), `host`,
  `os_user`, `reader` (`kit`, `python3` or `sqlite3`), `exit` (kit's 0 or 1 on this machine),
  `timed_out`, `seconds`, `output`, `lines`, `bytes` and the `shown` lines.

# kit db scratch — throwaway PostgreSQL

**`db scratch start [NAME] [--image IMAGE] [--user ROLE] [--database D] [--keep 4h] [--fresh]
[--timeout 60]`** starts an empty PostgreSQL in docker for the current worktree and prints its
URL once the server takes connections:

```
$ kit db scratch start
scratch db: postgresql://postgres@127.0.0.1:36557/postgres ready after 1.2s, goes at 16:40 (kit db scratch stop db)
$ kit db scratch start mig --image postgres:18.6-alpine --user acme --database acme --keep 30m
scratch db: postgresql://acme@127.0.0.1:40575/acme ready after 1.5s, goes at 14:39 (kit db scratch stop mig)
```

- NAME, `db` by default, is a letter or digit, then letters, digits, `_`, `.` or `-`, 32 at
  most, and belongs to the worktree (the repository root, else the current directory, links
  resolved), so agents in different worktrees never share or collide; the container is
  `kit-scratch-HASH-NAME`, HASH that of the worktree's path. Starting a running base again
  keeps it and its data, renews its lifetime from now and prints `running, renewed`; an
  `--image`, `--user` or `--database` it does not run with exits 2 asking for `--fresh`, which
  replaces the base with an empty one. A base whose container no longer runs, or whose time is
  up, is replaced. A start, a stop and `kit task land` hold the base's lock
  (`scratch/CONTAINER.lock` in kit's state directory) while they change it, so two of them
  never race on one base; one that waits longer than its `--timeout` for another exits 1. A
  land holds the locks until the worktree is gone, so a start that waited for one exits 1 with
  `its worktree ... is gone` before it runs a container.
- The image is `--image`, else `scratch_image` in `[db]`, else `postgres:18-alpine`. A missing
  image is pulled (`docker pull`); a failed pull exits 1 with docker's message.
- The port is a free loopback port leased under kit's port lock, as `kit port` leases one,
  until the base's end, which a renewal moves, and published on 127.0.0.1 only; the lease's
  record names the base's container, and removing the base ends the lease only while that
  record is the base's. The server trusts every connection
  (`POSTGRES_HOST_AUTH_METHOD=trust`), so the URL carries no password. `--user` and
  `--database` (`postgres` and `postgres` by default; letters, digits and `_`, not starting with
  a digit) are the superuser role and the database the image creates. The image's data volumes
  (`/var/lib/postgresql` from PostgreSQL 18 on, `/var/lib/postgresql/data` before; else its
  `PGDATA`) are tmpfs of 2 GB each, so nothing of the data reaches the disk and a base that
  fills it fails with `No space left on device` instead of taking the machine's memory.
- Ready means a session over TCP on the published port reaches ReadyForQuery: the image's
  first-start server, which creates the role and the database, listens only on its unix
  socket, so it never counts. kit tries every 0.1 s and checks every second that the container
  still runs; `--timeout` bounds the whole start, a pull included. Only `the database system is
  starting up` (SQLSTATE 57P03), `too many clients` (53300) and a refused or dropped connection
  count as not yet, and a start that runs out of time names the last of those two messages;
  any other error from the server exits 1 at once with its message. A container that exits, a
  server that refuses the session or takes none in time, a worktree gone once the server took
  a session (a `kit task land` that stopped waiting for the start removed it), or a later step
  that fails,
  exits 1 after the
  container's last 20 log lines on stderr, and the container is removed.
- A base goes `--keep` after its last start (`30m`, `4h`, `1d`, `1h30m`; 1m to 7d). `start`,
  `sql` and `stop` first remove the machine's bases whose time is up, with a line
  `kit: removed expired scratch db NAME of WORKTREE` each on stderr; a base another command
  holds the lock of stays, and one docker cannot remove gets a line `kit: warning: expired
  scratch db NAME of WORKTREE stays: MESSAGE; finish with docker rm -f -v ID` and the command
  goes on. `ls` and `kit db query --scratch` read and remove nothing. `kit task land` and
  `--drop` remove the bases of the worktree they remove. A start writes the worktree's mark
  (`scratch/worktree-HASH` in kit's state directory) and holds the mark's lock only while it
  makes the base's lock file; it waits for the base's lock without the mark, so a start a busy
  base holds up keeps no other start of the worktree waiting. Land asks docker only when the
  mark is there, and reads the names of the worktree's lock files under the mark's lock
  (waiting up to 10 s for it), so it finds the lock file of every start that wrote the mark.
  Only a stop, a land or a start whose worktree went removes the mark, under its lock, once no
  other command holds a lock of the worktree's bases and docker lists none of them.

**`db scratch sql [NAME] (--sql SQL | --file F) [--out F] [--timeout 60] [--lines 80]`** runs SQL
in the base as its superuser, through `docker exec -i ... psql -X -w -v ON_ERROR_STOP=1`, the
SQL on psql's stdin: psql's commands (`\d t`) work, each statement commits on its own, and the
first error stops the run (psql exits 3). The output, in psql's aligned format with its command
tags, goes to `--out F`, else `db/scratch-NAME-TIME.log` in kit's output directory, and kit
prints its first and last lines and `scratch db NAME exit 0 after 0.1s: 25 lines, 832 B in
PATH`. `timeout` in the container stops psql at `--timeout` with SIGINT, which cancels the
statement, and kit stops docker 4 s later. A psql that fails exits 1 with
`kit: NAME: psql exited with 3`. Only a running base kit started as scratch in this worktree,
whose time is not up, is taken; any other NAME exits 2 (`no scratch db NAME in WORKTREE: start
one with kit db scratch start NAME`), so this write path never reaches another database. A
base another agent's start is still bringing up is waited for, within the same `--timeout`.

**`db query --scratch NAME`** reads the base through `db query`'s read-only path, as
`--container` with the base's role and database (`--database` and `--user` still override
them); `[db]` is not read, and `--container`, `--host` and `--os-user` conflict with it. A base
whose time is up counts as missing. The SQL is checked first, and one `--timeout` bounds the
wait for the server and the read.

**`db scratch ls`** lists the machine's bases, `NAME WORKTREE URL age 12m, goes at 16:40`, with
`goes: expired` in place of the time for one whose time is up, `(not running)` after one whose
container stopped, or `no scratch dbs`. **`db scratch stop [NAME] [--timeout 60]`** removes the
worktree's base, its container and its data, `removed scratch db NAME`; a NAME with no base
prints `no scratch db NAME in WORKTREE` and exits 0, and when no lock file of the base is there
either, as for a mistyped NAME, takes no lock of the base and leaves none; it takes the mark's
lock only to remove a stale mark, when its docker listing has no base of the worktree.
`--timeout` bounds the wait for another command that holds the base.

- kit marks each container with the labels `kit.scratch=NAME`, `kit.worktree=PATH`,
  `kit.expires`, `kit.created` (seconds since the epoch), `kit.port`, `kit.user`,
  `kit.database` and `kit.image` (the image as given, which `--image` is checked against once
  its tag has moved), finds bases by them and removes a container by its id (`docker rm -f -v`),
  never one by its name: a container named like a base that kit did not mark stays, and a start
  that collides with its name exits 1 with docker's `Conflict` message. Labels are fixed when a
  container is created, so a renewed end goes to `scratch/ID` in kit's state directory, which
  wins over `kit.expires`. `--json` prints `name`, `container`, `worktree`, `url`, `host`,
  `port`, `user`, `database`, `image`, `ready_after` (seconds from `docker run`, or the check
  of a running base; null in `ls`), `reused`, `running`, `created` and `expires`.
- docker missing exits 3; a daemon that does not answer exits 1 with docker's message, after
  30 s for a listing or a removal.
