# kit ssh

- `kit ssh run ALIAS [--dir DIR] [--write] [--sudo] [--timeout 60] [--lines 80] SCRIPT | -- PROGRAM ARGS...`: a local bash or Python script, or a program with each ARG quoted, on a host, output saved and its head and tail printed; `--write` whenever it changes the host, `--sudo` for root through `sudo -n`.
- `kit ssh read ALIAS --unit U [--user] | --status U... | --container C | --file PATH | --ls PATH [--depth N] | --disk[=PATH] | --ps | --containers [--since 2h] [--until TIME] [--grep RE [-i | --ignore-case]] [--lines N]`: a journal, unit states, a docker log, a file (with `--grep` every file under a directory), a listing, disks and memory, processes or containers on a host, read only, instead of `journalctl`, `grep`, `ls`, `df`, `du`, `ps` or `docker ps` over ssh.
- `kit ssh put ALIAS LOCAL... REMOTE [--mode 0644] [--sudo]`: copies files to a host, each replaced whole, instead of `scp`; it is a write.
- `kit ssh get ALIAS REMOTE... [--out DIR|FILE] [--sudo] [--max-mb 100]`: copies files, quoted globs or whole directories from a host to `ssh/ALIAS/` in kit's output directory (or `--out`), each file whole or not at all, instead of `scp`, `rsync` or a tarball made on the host; read only.
- `kit ssh diff ALIAS REMOTE [REF:]LOCAL [--lines N]`: which files on a host differ from the working tree or a commit, read only.
- ALIAS is a host from `~/.ssh/config` or `USER@HOST`; login is BatchMode with a key, no password prompt. Output goes to `--out FILE`, else `ssh/ALIAS-TIME.log` in kit's output directory, and its path is printed. Every subcommand has `--timeout S` (60).
- `ssh run`: a script with a `python` or `python3` shebang, or a `.py` file, runs under `python3 -`; anything else under bash, which must exist on the host. Without `--write` the run declares it only reads. `--dir DIR` runs in DIR (relative or `~/` is the home, root's with `--sudo`). Flags go before `--`; after it every word is the program's, quoted by kit, with no shell: use `-- sh -c 'A | B'` for a pipe. A script reads no stdin on the host. A remote kit's `--last ID` pointer prints as it came, followed by a stderr note naming `kit ssh run ALIAS [--dir DIR] [--sudo] -- kit [--project P] issue file --repo REPO --last ID` to file it from that host's journal.
- `ssh read`: `--lines N` keeps the last N lines after `--grep` (50 by default; 5 entries per `--status` unit); `--since` and `--until` take `15m`, `2h`, `1d` or `YYYY-MM-DD[ HH:MM]`; `--grep` is PCRE for a journal and extended regex for files, `--ps` and `--containers`; `--disk=PATH` needs the `=` and lists the biggest directories in PATH; `--user` reads the ssh user's own units.
- `ssh put`: LOCAL are files, not directories; a REMOTE ending in `/` is a directory; `--mode` is octal and defaults to the replaced file's. `ssh diff` compares by SHA-256 and prints which files differ, not their contents; `REF:PATH` reads a commit (`HEAD:` is the whole tree).
- `ssh get`: quote a glob (`'/var/log/app/*.log'`) so the host expands it; a directory comes with its tree under its name and is refused above `--max-mb`; a local file with the same content is `unchanged` and is not sent again; `--out` is a file only for one REMOTE word with no glob characters that names one file; `--timeout` bounds the whole run (raise it for a large copy); `--sudo` reads root-only files; a file the host has and cannot read (an I/O error) fails the run.
- A read whose connection was refused or reset before the login is tried once more by kit itself, after 1.5 s; when that fails too, the error says the refusal often passes within a minute: run the same kit command again later, not plain ssh, which meets the same refusal. A write (`run --write`, `put`) runs once, and its error says the command may have run on the host: check the host's state with `kit ssh read` before running it again.
- On a production host the box rules decide which reads need the owner's go-ahead (`ssh read --ps` and `--grep`).

Invocations:

- `kit ssh read web --unit nginx --since 2h --grep "upstream timed out" -i --lines 20`
- `kit ssh read web --status nginx --status app --user`
- `kit ssh read web --file /var/log/app/error.log --lines 100`
- `kit ssh read web --file /etc/nginx --grep server_name`: every file under the directory.
- `kit ssh read web --disk` and `kit ssh read web --disk=/var --lines 10`
- `kit ssh run web --write --sudo fix.sh`: a script that changes the host, as root.
- `kit ssh run web --sudo check.py`: a Python script that reads as root, replacing `ssh HOST sudo python3 -`.
- `kit ssh run web -- docker compose ps`: a program, no local file.
- `kit ssh get box-root /srv/orbit/logs/latest.log '/srv/orbit/*.toml' --sudo`, then read the files at the printed paths.
- `kit ssh put web nginx.conf /etc/nginx/conf.d/app.conf --sudo --mode 0644`, then `kit ssh diff web /etc/nginx/conf.d/app.conf nginx.conf` to confirm.

Mistakes:

- `ssh HOST tail -n 100 FILE`, `ssh HOST journalctl -u U` and `ssh HOST 'docker logs C'` have exact forms above, with the output saved.
- `ssh HOST python3 - <<EOF` (84 calls on the Mac, 16 on box): write the script to a file and pass it to `kit ssh run ALIAS --sudo FILE`; `--sudo` replaces `sudo python3 -`.
- `kit ssh run web "systemctl restart app"`: a quoted command line is read as a script file name. Use `kit ssh run web --write --sudo -- systemctl restart app`: kit's flags go before `--`.
- Leaving out `--write` on a run that changes the host breaks the read-only label the permission rules rely on; adding it to a pure read asks for an approval you do not need.
- `kit ssh read web --disk /var`: write `--disk=/var`.
