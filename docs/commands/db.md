# kit db query — read-only SQL

**`db query (--sql SQL | --file F) [--container C | --host H [--os-user U]] [--database D]
[--user U] [--out F] [--timeout 60] [--lines 80]`** runs SQL with psql against PostgreSQL, on
this machine, in a docker container or on a host over ssh, saves its whole output and prints
its first and last lines, as `kit run` does.

- `--project` picks the `kit.toml` that `[db]` is read from; psql still runs in the
  current directory, not in the `--project` one.
- `[db]` in `kit.toml` gives `container`, `host`, `os_user`, `database` and `user`; each flag
  overrides its key, and `--container` or `--host` overrides `container`, `host` and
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
