# kit issue

Gitea commands go through tea, with the repository from origin; they take no `--login`, and only `kit issue file` takes `--repo NAME|OWNER/REPO`, to file in another repository such as `toolkit`.

- `kit issue ls [--state S] [--label L] [--query TEXT] [--limit N]`: issues, newest first; `--limit N` keeps the newest N after the other filters.
- `kit issue show N [--comments] [--section HEADING]... [--max-bytes N]`: state, title, URL, body and comments; `--section '## Tasks'` (repeatable) prints only those sections of the body, and the text stops at 16384 bytes unless `--max-bytes N` (`0` for all); the last line names what is not shown and the command for it. Use it instead of `| head -80` or `awk` on a long issue. On a pull request it prints `#N is a pull request:` and the PR as `kit pr show N --body` does. `--field body` or `--field 'comments[].body'` prints that field raw, with no `--json | python3`.
- `kit issue comment N --body TEXT | --body-file F [--edit ID]`: a comment, or your comment ID rewritten.
- `kit issue edit N --replace OLD NEW | --old-file OLD --new-file NEW | --body-file F | --tick TEXT`: exactly one change, under the `content_version` guard: one place replaced (the files hold OLD and NEW, for text too long for an argument; the files lose all their trailing newlines, as `$(cat FILE)` does, and CRLF bodies still match), the whole body replaced by the file (exit 2 on a blank file, as for `issue new --body-file`), or a checklist item ticked.
- `kit issue close N [--body TEXT | --comment F]`: closes, after a comment.
- `kit issue new --title T --body TEXT | --body-file F`: a new issue.
- `kit issue file --title T --body TEXT | --body-file F [--repo NAME|OWNER/REPO] [--label L] [--to N | --new] [--last ID]`: a bug found outside the task, unless similar open issues exist; adds kit's build and host for toolkit; `--last` alone lists your last three failed kit calls and `kit hook` events, `--last ID` adds one; an unknown subcommand or argument with no similar one, a panic or a failure that is plainly kit's own prints that command with its ID as its last line, and `kit hook` hands it over when you went around its kit form or it failed. A hook event holds no character of your command: only its skeleton, words of a fixed vocabulary (of its first line the operators, keywords, a known program and its subcommand, everything else as `…`, the count of later lines, 300 characters at most), and the class ids, event, time and project; describe the command in `--body`.

Mistakes:

- `kit issue list`, `issue view` and `issue create` work as hidden names; type `issue ls`, `issue show`, `issue new`.
- `tea api ... --data @epic.md.json` to rewrite or open an issue from a file: use `kit issue edit N --body-file epic.md` or `kit issue new --title T --body-file epic.md`.
- `$(cat old.txt)` inside a script for a one-place edit: use `kit issue edit N --old-file a.txt --new-file b.txt`.
