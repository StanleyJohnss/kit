# kit ssh

- `kit ssh run ALIAS [--dir DIR] [--write] [--sudo] [--timeout 60] [--lines 80] SCRIPT | -- PROGRAM ARGS...`: a local bash or Python script, or a program with each ARG quoted, on a host, output saved and its head and tail printed; `--write` whenever it changes the host, `--sudo` for root through `sudo -n`.
- `kit ssh read ALIAS --unit U [--user] | --status U... | --container C | --file PATH | --ls PATH [--depth N] | --disk[=PATH] | --ps | --containers [--since 2h] [--until TIME] [--grep RE [-i | --ignore-case]] [--lines N]`: a journal, unit states, a docker log, a file (with `--grep` every file under a directory), a listing, disks and memory, processes or containers on a host, read only, instead of `journalctl`, `grep`, `ls`, `df`, `du`, `ps` or `docker ps` over ssh.
- `kit ssh put ALIAS LOCAL... REMOTE [--mode 0644] [--sudo]`: copies files to a host, each replaced whole, instead of `scp`; it is a write.
- `kit ssh diff ALIAS REMOTE [REF:]LOCAL [--lines N]`: which files on a host differ from the working tree or a commit, read only.
