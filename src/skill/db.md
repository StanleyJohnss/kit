# kit db

- `kit db query --sql SQL | --file F [--container C | --host ALIAS [--os-user U]] [--database D] [--user ROLE] [--lines N]`: read-only SQL through psql, locally, in a container or on a host, as `pg_read_all_data`, output saved, head and tail printed; on production only with the owner's go-ahead per call.
