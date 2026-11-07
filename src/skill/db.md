# kit db

- `kit db query --sql SQL | --file F [--container C | --host ALIAS [--os-user U]] [--database D] [--user ROLE] [--lines N]`: read-only SQL through psql, locally, in a container or on a host, as `pg_read_all_data`, output saved, head and tail printed; on production only with the owner's go-ahead per call.
- With none of `--container`, `--host`, `--database` and `--user` and no `[db]` key, kit exits 2. `--container` and `--host` replace each other's `[db]` key and `--os-user`.
- `--sql` takes one statement or several separated by `;`; `--file F` reads them from a file, for a long query. Each statement runs in one read-only transaction; a write fails with `cannot execute DELETE in a read-only transaction`, and the first error ends the run.
- On a host kit logs in with ssh BatchMode and runs psql as the login, or as `--os-user U` through `sudo -n -u U` (peer authentication); the host's sudoers must let the login run `timeout` as U without a password.
- The output is unaligned rows with tabs between fields and no row count. It is saved to `--out FILE`, else `db/HOST-TIME.log`, `db/CONTAINER-TIME.log` or `db/local-TIME.log` in kit's output directory; `--lines N` prints the first and last half (80 by default); `--timeout S` (60) bounds the run and each statement.
- kit refuses with exit 2 anything that could leave the read-only transaction or the role: `\` commands, `BEGIN`, `COMMIT`, `SET ROLE`, `DO`, `CALL`, `VACUUM`, `COPY` to anything but `STDOUT`, `READ WRITE`, and the words `role`, `reset`, `discard` anywhere, so a column named `role` is refused too.

kit.toml:

- `[db]`: `container`, `host`, `os_user`, `database` and `user`; each flag overrides its key. `container` with `host`, or `os_user` without `host`, exits 2.

Invocations:

- `kit db query --sql "SELECT count(*) FROM users"`: with `[db]` set.
- `kit db query --container app-pg --user postgres --database app --sql "SELECT id, status FROM orders ORDER BY id DESC LIMIT 20"`
- `kit db query --host prod-db --os-user postgres --database app --file runtime/q.sql --lines 40`: a production read, only after the owner agrees to this call.
- `\d users` is refused, a `\` command being psql's own; ask the catalog: `kit db query --sql "SELECT column_name, data_type FROM information_schema.columns WHERE table_name = 'users'"`.

Mistakes:

- `psql -c` or `ssh HOST sudo -u postgres psql` by hand: they skip the read-only guard and the saved log.
- A pooler such as PgBouncer drops the role and settings kit sets at connection; kit exits 1 saying no statement ran. Connect to PostgreSQL itself.
- A write to fix data: kit is read only; use `kit ssh run --write` with the owner's go-ahead.
- Hundreds of statements in one call exceed the argument limit (exit 2); run fewer.
