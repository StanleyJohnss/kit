# kit issue — Gitea issues

Gitea goes through tea as [pr.md](pr.md) describes: the slug, the proxy stalls, the timeouts and the
process groups are the same for `kit issue`.

**`kit issue`** lists, shows, edits, opens and files issues; agents wrote `issue_edit.py` 53
times. Each write prints one line: the number, what it did, the URL and, for `edit`, what
changed, for `close --comment`, the comment's URL or, for `file`, the missing label's warning.
With `--json` it prints the same as an object whose `detail` holds that last field. A pull request number exits 2: Gitea serves pull
requests on the issue endpoints too, and kit would otherwise close or rewrite the PR.

```
#14 ticked http://gitea.example.com:3030/owner/toolkit/issues/14 - [x] run the tests
```

- `ls [--state open|closed|all] [--label L] [--query TEXT] [--limit N]` lists the issues on every
  page, newest first, one line each: the number, the title, the labels in brackets, the last
  update in the server's time zone and, when it is not open, the state. Pull requests are left
  out. Open is the default. `--limit N` keeps the newest N after the other filters (N is at least
  1) and, without `--query`, stops asking for pages once it has them. Gitea ignores a label it
  does not have and lists every issue, so kit looks the label up first (ignoring case) and exits
  2 without it. `--query` keeps the issues
  whose title, body or comments hold TEXT, together with `--state` and `--label`; an empty
  TEXT exits 2. Gitea's indexer matches several words as one phrase, in that order and next to
  each other, ignoring case and punctuation; it splits a camelCase word, so `ZebraFinch` does
  not find `zebrafinch`. The index lags a moment behind new issues and comments. `--json`
  prints the list with Gitea's field names. Agents ran `tea issues list` and `api issues?state`
  ~100 times, and `api issues?q` ~40.

```
$ kit issue ls --state all
#40 Follow-ups from kit steps 2-8 and items 10-14: unbuilt Next items and review findings (#11-#39)  2026-10-29 20:19
#30 kit issue file test, safe to ignore  2026-10-29 15:54 closed
```

- `show N [--comments] [--section HEADING]... [--max-bytes N]` prints the state, title and URL,
  then the body, and with `--comments` each comment under a line with its author, time and
  URL; `--json` gives each comment's `id`. Agents cut long issues by hand ~60 times
  (`| head -80`, `head -c 30000`, an `awk '/^## Tasks/,/^## Not code/'`), and the subagents of
  one session read a 14 KB issue 37 times, the whole of it or its first 80 lines.
  - `--section HEADING`, repeatable, prints only those sections of the body: the heading line
    through the next heading of the same or a higher level, subsections included, in the order
    given, each once (a section inside another one given prints as part of it). HEADING is
    matched as `kit docs show` matches a heading: `'## Tasks'` at that level, `Tasks` at any
    level, in any case and with or without its marks, or `#tasks`, an anchor, or a section
    number as one, `#7` for `## 7. Bonus` (an empty `#` exits 2). When several headings match,
    the first is meant (`#tasks-1` names the second). A heading the body lacks
    exits 2 and lists the body's headings with their sizes. Headings inside code fences and
    HTML comments are not headings.
  - `--max-bytes N` (16384 by default, as in `kit docs`) stops the printed text, body or
    sections and comments together, at a line end, with one line of text at least; `0` prints
    everything. The first line (state, title, URL) does not count.
  - Nothing is cut silently. When the limit cut the text, or `--section` printed a part of
    the body, the last line says so: `[cut at the 16.0 KB limit, 3.8 KB left; not shown: ###
    Wave 2 4.4 KB, partly shown, ## Not code 156 B: kit issue show 938 --section '### Wave 2'
    --section '## Not code']`, or `[sections only, 1.4 KB of the 19.8 KB body; not shown: …]`.
    It names the headings whose text is not all printed, outermost first, with their full
    sizes (a heading inside a section named is not named separately), the text outside every
    heading that is not printed (the text before the first heading, or the rest of a body
    without headings), and the comments that did not fit (`2 of 2 comments not shown`). Up to 8
    headings are named, then `and K more (N KB)`; the text outside every heading is named only
    when no heading is left. The command that prints the rest keeps `--comments` and
    `--project` as the call had them and always stays bounded: it never gives `--max-bytes 0`
    for the whole body. It gives `--section` for the first 8 headings left that can be named
    alone (by their line, else by their anchor), under the call's `--max-bytes`; the note says
    how many headings it leaves out for having no name of their own. A heading printed in part
    is not named again when all its own text (up to its first subheading) printed and it has
    unshown subsections: those are named instead (so a body under one H1 gets its `##`
    sections). A partly shown heading with own text left, or without such subsections, is named
    itself, with `--max-bytes` raised enough to reach its end. `--max-bytes 0` appears only when the
    text outside every heading is all that is left; when only comments are left, the limit is
    raised to the length of the whole text. `kit pr show` adds `--body` only when the call
    printed the body.
  - `--json` is never cut: `body` stays whole and `--section` adds `sections`, each with
    `heading`, `level` and `text`.
- `comment N --body TEXT | --body-file F [--edit ID]` adds a comment with the text, or with
  `--edit` replaces the text of your comment ID on #N, as `kit pr comment` does. `--file F` still works.
- `edit N --replace OLD NEW | --old-file OLD --new-file NEW | --body-file F | --tick TEXT` reads
  the issue first and sends its `content_version`, so a concurrent edit fails with 409 instead of
  being overwritten. `--replace` refuses with exit 2 an `OLD` that is empty, missing or repeated,
  as `kit pr update` does, and one that is an option of the command (`--tick`), which means NEW
  was left out. `--old-file OLD --new-file NEW` replaces the one occurrence of the first file's
  text with the second's under the same refusals (the files lose all their trailing newlines and
  carriage returns, as `$(cat FILE)` loses them), and each of the two needs the other. Line
  endings are handled as for `kit pr update`, for `--replace` too, and a refusal quotes only the
  first non-blank line of OLD, cut to 60 characters, and says when OLD starts with blank lines.
  `--body-file F` replaces the whole body with the file's text, as `kit pr update --body-file`
  does, and exits 2 on a blank file; so does a blank `--body-file` or `--comment` file of
  `kit issue new`, of the comment commands and of `close`.
  The four changes exclude each other. `--tick` checks the one unticked task list line that
  contains `TEXT`, marker included: a `[ ]` after a `-`, `*` or `+` bullet or a `1.` or `1)`
  number, at any indent. It exits 2 when no unticked line or several contain it, and says so
  when the matching item is already ticked.
- `close N [--comment F | --body TEXT]` comments first, then closes; an issue that is not open
  exits 1. The close sends no `content_version`: it changes only the state, and Gitea would
  refuse it with 409 after an edit made since the read, with the comment already posted. When
  the close fails after the comment, the error names the comment's URL: the comment stays, and
  the issue may still be open or, after a timeout or an unreadable answer, already closed
  (`kit issue show N` tells). `--body-file F` is another name for `--comment F`.
- `new --title T --body TEXT | --body-file F` opens an issue.

`kit pr` and `kit issue` also answer to the names agents guess, which `--help` does not list:
`pr list`, `view`, `create` and `edit` are `ls`, `show`, `open` and `update`, and `issue list`,
`view` and `create` are `ls`, `show` and `new`. Agents typed them 90 times, 87 in acme-dashboard,
mostly as `kit pr list 2>/dev/null | grep`, which hid the error.

**`kit issue file --title T --body TEXT | --body-file F [--repo NAME|OWNER/REPO] [--label L] [--to N | --new] [--last ID] [--timeout 100]`**
files a bug found outside the task: agents wrote about such bugs in ~78 sessions and filed an
issue in 26. The text comes from `--body TEXT` or `--body-file F`, exactly one of them (else
exit 2), so a worktree-isolated session, which cannot write a file with a heredoc, files in
one call. A text that is empty or only white space exits 2, as an empty title does.

```
$ kit issue file --title "kit issue file test, safe to ignore" --body-file body.md --repo toolkit --label bug
#30 created http://gitea.example.com:3030/owner/toolkit/issues/30 warning: owner/toolkit has no label "bug"
$ kit issue file --title "Safe to ignore: kit issue file test" --body-file body2.md
#30 2026-10-29 kit issue file test, safe to ignore
kit: similar open issues in owner/toolkit: 1; comment on one with --to N, or file anyway with --new
```

- `--repo toolkit` takes the owner of origin's slug, so it means `owner/toolkit`, and needs
  an origin; `--repo OWNER/REPO` works outside a project too. Without `--repo` the repository
  is origin's. A part made only of dots (`..`) exits 2.
- Without `--to` or `--new` kit first looks for similar open issues. It lists every open issue
  (the listing reads Gitea's database, so it sees an issue filed a moment ago, which a search
  through the indexer may not) and scores each by its title: the shared words (lowercase,
  three letters or more, common words such as "the" and "with" left out) over the words of
  the shorter title. An issue is similar when it shares at least half of them, and at least
  two unless the shorter title has one word. With similar issues kit writes nothing, prints
  them (number, creation date, title; with `--json` an array with the URL and the score), most
  similar first, and exits 1; the agent repeats with `--to N` or `--new`. A title with no such
  words finds nothing.
- With none similar, or with `--new`, it opens the issue and prints `#N created URL`.
  `--label L` puts the repository's label of that name (any case) on it by id; when the
  repository has no such label the issue goes in without one and the line ends with a
  warning, which `--json` gives as `detail`.
- The title's white space, newlines included, is collapsed to single spaces for the new issue,
  the search and the comment of `--to` alike.
- A run that may open an issue holds the repository's `issue-file-owner--repo` slot (the slug
  in lower case, `/` as `--`, any other byte outside `a-z`, `0-9`, `.`, `_` and `-` as `%XX`)
  in the user's state directory (`<state>/slots`) from the listing to the create, waiting up
  to `--timeout` seconds (100 by default) while another run holds it, so two runs of one user
  for the same bug cannot both find none similar and both open one. Runs of other users or on
  other machines are not serialized. When the slot stays busy, kit lists and files nothing and
  exits 1 with `another kit issue file for OWNER/REPO is still running`. Rerun the same
  command: with `--new` it would skip the check and could file the other run's bug a second
  time.
- `--to N` adds the text as a comment on N instead, under the title in bold (Markdown marks
  escaped) and a blank line, and prints `#N commented URL`; it takes neither `--label` nor
  `--timeout`.
- The issue or comment ends with a footer that says where the bug was found: `Filed with kit
  issue file from OWNER/REPO at SHA.`, with the current project's slug (its name without an
  origin) and the full SHA of its HEAD; `Filed with kit issue file from NAME.` in a project
  that is not a git repository or has no commits; or `Filed with kit issue file outside any
  project.`
- An issue or comment for kit's own repository (the slug `owner/toolkit`, any case: `--repo
  toolkit` under that owner, `--repo owner/toolkit`, or origin's in a toolkit checkout;
  `--to N` too) gets a list above the footer, so its reader knows which kit hit the bug
  without reproducing it: `kit:` the version line of `kit --version` (the commit kit was built
  from, `dirty` when its sources differed; [doctor.md](doctor.md)), `system:` the OS and
  architecture, `host:` the host name and `project:` the name and root of the project the call
  ran in, or `none`. Any other repository, another owner's `toolkit` included, gets no list at
  all. kit prints it after the result line as `appended: kit …; system …; host …; project …`,
  and `--json` adds it as the `appended` object.
- `kit issue file --last`, without an ID, files nothing: it prints the three newest entries of
  the current project on this machine, kit calls that failed (exited other than 0) and the
  events of `kit hook` alike, newest first (within one second the hook's events before the
  calls, and in each file the later entry first), each
  as the issue would hold it and followed by `--last ID`, then `nothing filed: check the text,
  then add --last ID of the call to file it`, and exits 0. Three, so a kit bug stays in reach
  after a check or two that failed since. It needs neither `--title` nor a text and ignores the
  other flags; `--json` prints an array of the `appended.last` objects below, each with
  `markdown`, the text. The ID is the first 8 hex digits of the text's SHA-256.
- `--last ID` adds, above that list, the project's failed call whose text has that ID, so the
  issue gets the text the preview showed, even after newer failures. When no call has it (the
  journal dropped it, or another kit build renders it differently), kit exits 2 and files
  nothing. The text is a line with the project, the local time the call ended and the exit
  code, and a `text` block with `$ kit ARGS` and the call's last stderr lines. When the journal
  shortened the command line, the line says it is shortened at `…`, so the command is not
  taken as runnable. An argument that starts with a character outside
  `[A-Za-z0-9_./-]` (zsh expands a leading `=`) or holds other than `[A-Za-z0-9_./:=@%+,-]` is
  single-quoted. kit prints `appended: the failed call kit ARGS (exit N at TIME, N stderr
  lines)`, and `--json` adds `appended.last` (`id`, `command`, `exit`, `time`, `root`,
  `stderr`). Outside a project, or with no failed call or hook event recorded, `--last` exits
  2.
- A hook event's text is a line with the project, the local time and the event (`a command of
  the denied class [sleep] ran as it was`, `a command of the hinted class [docs-range] came
  again`, `kit hook failed (ERROR)`) and the sentence `The command is shown by its shape: …`,
  a `text` block with `$ ` and the shape of the agent's command line, and `The kit form the
  hook named: …`; a form cut at 2000 characters is said to be shortened at `…`. kit prints
  `appended: the hook event EVENT at TIME on SHAPE`, one line, since the shape has none, and
  `appended.last` adds `hook`, the event (`ran`, `again` or `error`), with `exit` 0 and the
  error's shape, if any, as `stderr`.
- A failed call that may be kit's own gap or bug ends with a line that gives the command
  filing it, with the ID of its journal entry, so the agent files it in one call at the
  failure; kit sends nothing by itself. After an unknown subcommand or argument it follows the
  `kit: see kit skill CMD` pointer: `kit: if kit lacks what you needed, file it: kit issue file
  --repo toolkit --last ID --title "…" --body "…"`. After a panic, and after an error that can
  only be kit's own, such as a `kit test` stage's thread that panicked or a PR Gitea accepted
  to merge but did not merge: `kit: this is a bug in kit; file it: …`. When the current
  directory is in another project than the call's, or in none, the command starts with
  `kit --project ROOT`, the call's project root. No line follows an unknown name clap
  suggests a similar one for (`tip: a similar argument exists`), which is likelier a typo;
  any other error, which is likelier the agent's or the environment's (a program `kit run`
  ran, a page that did not answer, a remote exit code, a text `replace` did not find); a
  check's findings; exits 0, 2 from kit's own code and 3; an interrupted call; and a call the
  journal leaves out or fails to write. The line goes to the call's stderr, so the entry and
  its ID do not hold it, and it changes neither stdout nor the exit code. `kit hook` builds the
  same command, with `--project ROOT` when the agent's `cwd` is not in the entry's project,
  for its own events ([hook.md](hook.md)).
- The hook's events go to `<state>/hook-journal.jsonl` (mode 0600), a file of their own, so
  they never push failed calls out: one JSON line per event with the time, the project, the
  event, the classes, the kit form (cut to 2000 characters; [hook.md](hook.md) says which
  forms are kept by their shape) and the shape of the command line, never its text. The shape
  is built in this order:
  1. the first line only, and ` … (+N lines)` when there are more, so heredoc bodies and
     everything after the first line break never reach the file;
  2. every quoted string, single or double, as `'…'`, whatever its length, so one-line
     `-c` and `-e` scripts, JSON bodies and header values go; a backslash escapes a quote
     outside quotes, in double quotes and in `$'…'`, and an unclosed quote runs to the end;
  3. what the list below masks, and in the line also: the next word after an option, and the
     value of `NAME=value`, `NAME: value` or `NAME = value`, whose name holds `token`,
     `secret`, `pass`, `pwd`, `api_key`, `access_key`, `auth`, `credential`, `private_key`
     or `private-key`, or `pw` as a whole word between separators (`--pass X`, `--pw X`,
     `DB_PW=X`, `PASS=X`); the word after a name that joins one of those to another word with
     `_`, `.` or `-` (`aws configure set aws_secret_access_key X`); a `-H` or `--header`
     value, also glued (`-HAuthorization:X`); curl's `-u` and `--user` value, glued or
     spaced; the `-p` value of `mysql`, `mysqldump`, `mysqladmin`, `mariadb`, `mariadb-dump`,
     `psql`, `pg_dump` and `sshpass`, glued or spaced; what `echo` or `printf` pipes into a
     `--password-stdin`; a here-string's word (`<<< X`); and tokens by their shape wherever
     they stand: a JWT (three base64url parts starting `eyJ`), `ghp_`, `gho_`, `ghs_`,
     `ghu_`, `ghr_` and `github_pat_` tokens, `sk-` keys of 20 characters or more, `xoxa-`,
     `xoxb-`, `xoxp-`, `xoxr-` and `xoxs-` tokens, `AKIA` and 16 capitals or digits, and any
     word of 32 or more hex or base64url characters (a commit SHA or a long test name too);
  4. cut to 300 characters, the count of lines included.

  Over-masking is the price of a shape that leaks nothing. An error, such as a panic's
  message, is kept by steps 2 to 4 on its first line, cut to 200 characters. `--last` shapes
  the line and the error again and masks the form again as it renders them. It keeps the
  newest 50 events within 64 KiB, dropping the oldest as the journal does, under the same
  lock, which the hook waits for at most 200 ms; a hook journal kit cannot read (a directory
  in its place, no permission) leaves `--last` the failed calls alone.
- The calls come from kit's journal, `<state>/journal.jsonl` (mode 0600), which keeps only
  failed calls: a call that exits 0 neither reads nor writes it, and the failures of one
  project survive the successes of every other on the machine. One JSON line per failure
  holds its first 100 arguments (300 characters each at most, then `…`; past 100, a last
  `…N more`), exit code, the time it ended,
  project (name, root and origin's slug) and last 20 lines of stderr, 400 characters each at
  most. Before it cuts an argument or line and before it writes the journal, kit masks the
  secrets below, case-insensitively. It misses others, such as a quoted value
  (`password='x'`, `"token": "x"`), `curl -u user:pass` or `mysql -pX`, which the agent
  catches in the preview. The masked ones are:
  - a URL's user info, from `scheme://` to the last `@` before white space or a quote
    (`https://user:pass@host` as `https://***@host`; a path's `@` may be masked too);
  - the value of each `-H` or `--header` argument, its name kept (`Name: ***`);
  - credential headers anywhere: `Authorization:`, `Proxy-Authorization:`, `Cookie:`,
    `Set-Cookie:`, any name holding `secret`, `password`, `passwd`, `pwd`, `api_key`, `api-key`
    or `access_key` (`Api-Key:`, `X-Api-Key:`), and any name that joins `token` or `auth` to
    another word with `-` or `_` (`X-Auth-Token:`, `auth_token:`), the value to the end of the
    line; a lone `token:` or `authentication:` stays, so a message such as `reading the tea
    token: …` keeps its cause;
  - `NAME=value` where NAME holds `token`, `secret`, `password`, `passwd`, `pwd`, `api_key`,
    `api-key`, `access_key` or `auth`, in arguments, environment words and URL queries, the
    value to white space or a quote (`?token=abc&b=2` as `?token=***`);
  - the argument after an option named with one of those words (`--password X`, `--token X`).
- A project is matched by its slug and name when the entry and the project both have a slug,
  so two repositories' sub-projects named alike stay apart and a repository's worktrees, named
  after its main worktree, share their failures; else by its root. Past 100 entries or 256 KiB
  kit drops the oldest down to three quarters of that, under the flock `<state>/journal.lock`;
  a kit that cannot take it in 2 s, or cannot lock the file at all, leaves its entry out. A journal that is not valid UTF-8,
  such as one a kit killed mid-write left, is read with the bad bytes replaced, so it stays
  bounded. `kit issue file` itself, `kit hook` (whose events have their own file), the hidden browser keeper, `kit dev keep`, a
  call kit cannot place in a
  project (outside any, or with a kit.toml it cannot read), which `--last` could never show,
  and calls that clap refuses (`--help`, `--version`, a missing or bad value) stay out. A call
  clap refuses for an unknown subcommand or argument (the agent guessed a name kit does not
  have) is in with exit 2 and clap's error as its stderr; kit places it from `--project DIR`
  or the current directory, and a `--project` that names no directory leaves it out. A call
  that panics is in with exit 101 and the panic's message; an interrupted
  call is in with its exit code, 128 plus the signal. The stderr lines are those kit itself
  writes with `eprintln!`, which main.rs replaces for every module so it also keeps the line,
  its final error among them. Lines kit writes with `writeln!` to stderr (`kit: interrupted`
  and some warnings) and the stderr of programs it runs are not kept: kit never redirects its
  own stderr, so a server, browser or ssh master it leaves running holds no pipe of kit's.
  Writing the journal never changes kit's output or exit code.
