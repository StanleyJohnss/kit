# kit wait

- `kit wait --url URL [--status N] | --port P | --file F [--nonempty] [--contains TEXT]... [--match REGEX]... [--quiet S] [--tail N] | --pid N | --gone REGEX | --changed PATH | --ref REF | --until -- PROGRAM ARGS [--host ALIAS]`: instead of `sleep`, `curl` retries and `until grep` loops; the first marker found ends the wait; `--ref origin/NAME` waits for a push, `--until` for a program to exit 0, `--host` waits on a server.
