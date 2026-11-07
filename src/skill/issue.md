# kit issue

Gitea commands go through tea, with the repository from origin; they take no `--login`, and only `kit issue file` takes `--repo NAME|OWNER/REPO`, to file in another repository such as `toolkit`.

- `kit issue ls [--state S] [--label L] [--query TEXT]`: issues, newest first.
- `kit issue show N [--comments]`: state, title, URL, body and comments.
- `kit issue comment N --body TEXT | --body-file F [--edit ID]`: a comment, or your comment ID rewritten.
- `kit issue edit N --replace OLD NEW | --tick TEXT`: one change to the body, or a checklist item ticked.
- `kit issue close N [--body TEXT | --comment F]`: closes, after a comment.
- `kit issue new --title T --body TEXT | --body-file F`: a new issue.
- `kit issue file --title T --body TEXT | --body-file F [--repo NAME|OWNER/REPO] [--label L] [--to N | --new] [--last ID]`: a bug found outside the task, unless similar open issues exist; adds kit's build and host for toolkit; `--last` alone lists your last three failed kit calls, `--last ID` adds one.
