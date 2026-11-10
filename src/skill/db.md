# kit db

- `kit db query --sql SQL | --file F [--container C | --host ALIAS [--os-user U]] [--database D] [--user ROLE] [--lines N]`: read-only SQL through psql, locally, in a container or on a host, as `pg_read_all_data`, output saved, head and tail printed; on production only with the owner's go-ahead per call.
- With none of `--container`, `--host`, `--database` and `--user` and no `[db]` key, kit exits 2. `--container` and `--host` replace each other's `[db]` key and `--os-user`.
- `--sql` takes one statement or several separated by `;`; `--file F` reads them from a file, for a long query. Each statement runs in one read-only transaction; a write fails with `cannot execute DELETE in a read-only transaction`, and the first error ends the run.
- On a host kit logs in with ssh BatchMode and runs psql as the login, or as `--os-user U` through `sudo -n -u U` (peer authentication); the host's sudoers must let the login run `timeout` as U without a password.
- The output is unaligned rows with tabs between fields and no row count. It is saved to `--out FILE`, else `db/HOST-TIME.log`, `db/CONTAINER-TIME.log` or `db/local-TIME.log` in kit's output directory; `--lines N` prints the first and last half (80 by default); `--timeout S` (60) bounds the run and each statement.
- kit refuses with exit 2 anything that could leave the read-only transaction or the role: `\` commands, `BEGIN`, `COMMIT`, `SET ROLE`, `DO`, `CALL`, `VACUUM`, `COPY` to anything but `STDOUT`, `READ WRITE`, and the words `role`, `reset`, `discard` anywhere, so a column named `role` is refused too.
- `kit db query --sqlite PATH --sql SQL | --file F [--host ALIAS [--os-user U]]`: the same read of a SQLite file, read-only (`query_only`, an authorizer), never immutable, so it is safe beside the application that writes it; a write fails with `attempt to write a readonly database`. A lock that outlasts `--timeout` exits 1 naming it. On a host, only with `--host` or with `[db] sqlite` next to `[db] host`, the path is absolute and kit uses the host's `python3`, else `sqlite3 -safe`, the SQL on stdin; `--os-user U` reads a root-only file such as `/var/lib/private/...` through `sudo -n -u U`. kit refuses with exit 2 `ATTACH`, `DETACH`, `VACUUM`, a `PRAGMA` with a value (except `table_info(t)` and the other reading ones) and `load_extension`, and when the host's sqlite3 shell reads also `readfile`, `writefile`, `fsdir`, `edit` and lines starting with `.`.
- `kit db query --scratch NAME --sql SQL`: the same read of a scratch base of this worktree, with its role and database.
- `kit db scratch start [NAME] [--image IMAGE] [--user ROLE] [--database D] [--keep 4h] [--fresh] [--timeout 60]`: an empty PostgreSQL in docker for this worktree (NAME `db` by default), on a free 127.0.0.1 port, trust auth, data on tmpfs (2 GB); prints `scratch db: postgresql://postgres@127.0.0.1:PORT/postgres ready after 1.2s, goes at 16:40`. Ready means the final server took a session over TCP, so no `pg_isready` loop or `sleep`. Starting it again keeps its data and renews `--keep`; `--fresh` replaces it with an empty one.
- `kit db scratch sql [NAME] --sql SQL | --file F [--out F] [--lines N] [--timeout S]`: SQL with full rights, as `psql -v ON_ERROR_STOP=1` (psql's `\d` works, the first error stops it), output saved, head and tail printed. Only a base kit started in this worktree; anything else exits 2.
- `kit db scratch ls`: the machine's bases with worktree, URL, age and end.
- `kit db scratch stop [NAME] [--timeout S]`: removes the base and its data, waiting up to S (60) for another start or stop of it.
- Expired bases go at the next `start`, `sql` or `stop` (`ls` shows `goes: expired`, `kit db query --scratch` treats one as missing); `kit task land` removes the worktree's bases. kit removes only containers it labelled `kit.scratch`, by id.

kit.toml:

- `[db]`: `container`, `host`, `os_user`, `database` and `user`; each flag overrides its key. `sqlite`: the SQLite file to read instead, relative to the project root, on `host` (as `os_user`) when set; not with `container`, `database` or `user`. An explicit `--sqlite` ignores `host` and `os_user`. `scratch_image`: the image of `kit db scratch start` (`postgres:18-alpine` without it; acme-dashboard pins `postgres:18.6-alpine`). `container` with `host`, or `os_user` without `host`, exits 2.

Invocations:

- `kit db query --sql "SELECT count(*) FROM users"`: with `[db]` set.
- `kit db query --container app-pg --user postgres --database app --sql "SELECT id, status FROM orders ORDER BY id DESC LIMIT 20"`
- `kit db query --host prod-db --os-user postgres --database app --file runtime/q.sql --lines 40`: a production read, only after the owner agrees to this call.
- `kit db query --host acme-panel --sqlite /opt/tools-bot/data/bot.db --sql "SELECT name, sql FROM sqlite_master; SELECT status, count(*) FROM jobs GROUP BY 1"`: a production SQLite read, also only with the owner's go-ahead.
- `\d users` is refused, a `\` command being psql's own; ask the catalog: `kit db query --sql "SELECT column_name, data_type FROM information_schema.columns WHERE table_name = 'users'"`.
- `kit db scratch start --user acme --database acme`, then `PGHOST=127.0.0.1 PGPORT=PORT PGUSER=acme PGDATABASE=acme uv run alembic upgrade head`: migrations against a scratch base.
- `kit db scratch sql --file schema.sql`, then `kit db query --scratch db --sql "SELECT conname, convalidated FROM pg_constraint"`.

Mistakes:

- `psql -c` or `ssh HOST sudo -u postgres psql` by hand: they skip the read-only guard and the saved log.
- `kit ssh run HOST -- python3 -c 'sqlite3.connect("file:...?mode=ro")...'` or `sqlite3 -readonly` by hand, and `immutable=1` on a file an application has open (it can read a torn state): use `kit db query --sqlite`.
- A pooler such as PgBouncer drops the role and settings kit sets at connection; kit exits 1 saying no statement ran. Connect to PostgreSQL itself.
- A write to fix data: kit is read only; use `kit ssh run --write` with the owner's go-ahead.
- Hundreds of statements in one call exceed the argument limit (exit 2); run fewer.
- `docker run -d postgres` with `pg_isready` and `sleep` loops for a throwaway base, and `docker rm -f` by name: use `kit db scratch start` and `stop`.
