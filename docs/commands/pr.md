# kit pr, kit issue — Gitea

Gitea goes only through `tea api --login selfhost --repo OWNER/REPO`, with the slug from
`git remote get-url origin` (`ssh://`, `git@host:` and `https://` forms); recipes and verified
endpoints are in `~/.codex/docs/gitea.md`. tea keeps the token, and kit never reads or prints
it. Without tea kit exits 3, outside git or without an origin 2. tea exits 0 on HTTP errors,
so kit reads the status line of `tea api -i` and fails with the status and Gitea's message;
when tea itself fails, kit prints what tea wrote. A tea call that has not finished after 60
seconds (a proxy stall) is killed. A GET is then tried once more, with a note on stderr, since a
plain rerun used to work. A second stall fails the command (`no answer in 60s, twice`), and so
does a stall of a write, which is never repeated because it may have gone through. A command's
`--timeout`, such as `kit pr merge`'s, bounds its own waits, not each Gitea call. tea stays in
kit's process group, so a Ctrl-C ends it with kit. The git calls that reach origin here and in
`kit task` (fetch, push, ls-remote) never prompt (ssh gets `-o BatchMode=yes` unless
GIT_SSH_COMMAND, GIT_SSH or core.sshCommand names another ssh) and stop with their process
group, ssh included, after 180 seconds in all: `git fetch -q origin …: no answer in 180s
(FIRST ERROR LINE), stopped`, exit 1, also for a transfer that was still moving; push such a
one with git itself. After a call cut short, the run's later calls to origin fail at once
(`not run, origin gave no answer in 180s before`), and a branch deletion cut short is
reported as kept with a note that it may have gone through. They run
in a group of their own: a SIGINT, SIGTERM or SIGHUP to kit stops it and exits 128 + the
signal, and on Linux they die with kit.
Request bodies go to tea as JSON on stdin, so a body keeps its newlines and stays text. There
is no CI, so the evidence of checks goes into the PR body: `--checks` builds it from the runs
`kit test` recorded (see `kit test`).

**`kit pr open --body-file F [--base main] [--title T] [--checks] [--template]`** opens the
current branch's PR:

- a blank `F` exits 2 before anything runs (it would wipe the body of a PR already open), with
  `--template` too;
- fetches the base and takes the title from the subject of the branch's first commit after
  `origin/BASE`; a branch with no such commit, a detached HEAD, the base itself and the
  repository's default branch, whatever `--base` names, exit 2;
- pushes the branch with `git push -u origin BRANCH`;
- looks through every page of open PRs for one from this repository with the same head and
  base, and updates its body (and the title, with `--title`) instead of opening a duplicate;
- with `--template`, fills Gitea's PR template with the body file (below), and without it warns
  when a template exists and the file has none of its `##` headings (Checks counts as shared
  with `--checks`);
- with `--checks`, puts into the body a `## Checks` section for the local HEAD (below);
- prints the number, what it did, the URL and the local head SHA:

```
#12 opened http://gitea.example.com:3030/owner/toolkit/pulls/12 81d9636f54c662e699a92c315b4cbb2621fa6984
```

`--template` reads the template at `origin/BASE`, the first file present in Gitea's order:
`PULL_REQUEST_TEMPLATE` and then `pull_request_template`, each with `.md`, `.yaml` and `.yml`, at
the root, then in `.gitea/`, then in `.github/` (Gitea itself takes them from the default
branch). A directory or submodule at one of those paths does not count. No template exits 2,
and so does one kit cannot fill: a `.yaml` or `.yml` form or a symlink. Without `--template` the
lookup is only advice: kit skips a form or a symlink silently, a git error reading the template
prints a warning, and the PR goes ahead either way. kit leaves out a YAML front matter as Gitea
does: from a first line of three or more `-`s after spaces only to the next such line. Gitea
strips it only when the lines between parse as the template's YAML mapping; kit has no YAML
parser and strips it only when each of those lines is blank, a `#` comment, a top-level `key:`
or `key: value` (the key of letters, digits, `_` and `-`) or indented with a space, and at least
one is a `key:` line. A top-level `- ` line, as in a checklist, keeps the text. The template and
the file are cut into sections at the `#` and `##`
headings outside code fences and HTML comments, as the Checks section is (below). Each `##`
section of the template becomes the file's first section
of the same title in any case, heading included, and the file's text before its first heading,
when not blank, takes the place of the template's. The file's other sections follow at the end,
after a blank line. Each template section the file lacks stays as it is, with
`kit: warning: no "## X" section in F: the template's stays`, except Checks with `--checks`,
which fills it next. Text from the file loses its trailing blank lines and takes the line ending
of the heading it replaces, or else of the template's last line; the template's other bytes stay.
`kit pr update N --body-file F --template` does the same with the template at the PR's base,
or the one `--base` names.

The `## Checks` section lists, from the runs `kit test` recorded on this machine for the
repository, each stage that passed, failed or was decided on the head's code (the head SHA
with a clean tree, or a run whose code is the head's tree, below), the result that decides it,
with the seconds, the UTC time and the machine, and each stage the PR needs without such a
result, with the status it last had there (`skipped`, `interrupted` or `not run`, also when no
run lists it). The stages a PR needs are
those `kit test --all` runs, by the kit.toml of those runs, that `kit test --changed` picks
for the files the PR changes (`git diff --name-only` from the merge base of `origin/BASE` and
the head, both names of a rename, a sub-project's files taken below its folder): those whose
`paths` match one, every stage of a project whose kit.toml changed, and the stages these
need. Stages without `paths` and with `paths = []` are always needed, although `--changed`
leaves the second kind to `--all`. Runs on other commits or with a dirty tree count as runs on
the head when their code (see `kit test`) is the head's tree: `- unit ok, reused from 3f2a1c9,
passed 2026-11-07 14:02 UTC on box`. A stage without a result on the head's code takes a pass
carried from older code: the newest result of the stage in a run on code where the project's
kit.toml is the head's, when it passed, the stage has `paths` and none of the files changed
since matches them: `- unit ok, carried from 3f2a1c9, passed 2026-11-07 14:02 UTC on box`; when
that result failed, the stage the PR needs shows as `- unit FAILED on 3f2a1c9, 2026-11-07 14:02
UTC`, also when a run on the head's code skipped it or did not run it. A failure on the head's code
from another commit reads `- unit FAILED 3.2s on 3f2a1c9, 2026-11-07 14:02 UTC on box`. Such
runs also supply the stages a PR needs. kit compares the head with the 40 newest other codes at
most. A pass `kit test` itself reused or carried shows the pass it stands on the same way. The
agent's decisions (see `kit test`) count as results and carry the same way: a pass on targets
with `--enough`, `- backend ok on tests/test_export.py 3.1s, 2026-11-07 14:02 UTC on box;
enough: only the export serializer changed`, and `--unaffected`, `- docs unaffected,
2026-11-07 14:02 UTC on box: Rust comments only` (`unaffected, carried from 3f2a1c9, decided
…` from older code). A pass on targets without `--enough` is no result: `- backend passed only
its targets, with no --enough`. kit weighs a stage's records in time order, those on the head's
code first: a failure there undoes the passes and decisions before it, a full pass counts and
clears it, and a decision counts while no failure stands since the last full pass. A record
carried from older code never overrides a full pass on the head's code, and a carried failure
with no full pass on the head's code after it stands over a decision there, which shows as that
failure. Without a pass, failure or decision on the head's code, the carried ones decide by the
same rule; they speak only for the stages `--all` runs, so another stage keeps the line its
records on the head's code give it. An `error`, a stage an error in kit cut short, says nothing
of the code: kit leaves it out of all this, and when the head's code has no other record of the
stage, adds a note, `- unit: kit error at 14:02 UTC, rerun; log PATH`, which stands for the
stage's line when nothing else decides it. Each
line ends with the log of the run it names, ` (log PATH)`, where there is one. The others that
have no result go on one line,
`Not needed by the diff: fmt, clippy, test.` A `--changed` run that matched no stage records
the stages it did not need, so a diff that needs none shows that line after
`` `kit test` on SHA's code: the diff needs no stage. `` A record from before kit wrote
the paths needs every stage `--all` runs, and so does a PR whose files kit cannot list, after
the warning `kit: warning: cannot list the PR's files: REASON; every stage counts` (the base
cannot be fetched, or the head is not in the local repository). The runs know only the
projects that ran, so kit also reads the projects at the head from its tracked kit.toml files
(the root only with its own) and gives each file the PR changes to its deepest project: a
project with `[test.NAME]` stages that a file falls in and that has no run on the SHA's code,
nor one whose passes can carry to it, gets the line `- no kit test run in web` (`at the root` for the root). A file in no project,
or in one without stages, needs nothing more. A stage of a sub-project is
named with its folder (`- web: lint ok …`), and a stage name in two sub-projects is two
stages. Runs on the SHA with uncommitted changes, on code other than the SHA's tree, are
counted in one line and nothing more; without
any run the section says so and names the machine (``No `kit test` run on SHA on box.``). The
records stay on the machine that ran the tests, so the section shows this machine's runs
only: `--checks` on the Mac replaces the section box wrote. A Checks heading already in the
body, outside a code fence and an HTML comment (from a line that starts with `<!--` to the
first `-->`), is replaced up to the next `#` heading of level 1 or 2 outside them; a heading
underlined with `=` or `-` does not end it. The rest of the body stays byte for byte. kit
takes as the Checks heading `##`, a space or tab, then `Checks` in any case, with closing `#`s
or not (`## checks`, `##  Checks ##`). Without one the section goes at the end, after a blank
line. The section and that blank line take the line ending of the heading they replace, or
else of the body's last line.

```
## Checks

`kit test` on 81d9636f54c662e699a92c315b4cbb2621fa6984's code:

- fmt ok 0.4s, 2026-10-29 20:13 UTC on box
- test ok 31.0s, 2026-10-29 20:14 UTC on box
```

Agents assembled this by hand 262 times, 32 of them through JSON.

**`kit pr update N --title T | --body-file F [--template] | --replace OLD NEW | --old-file OLD
--new-file NEW | --base B | --checks | --from-base`** reads the PR first and sends its
`content_version`, so a concurrent edit fails instead of being overwritten (only 65 of 157 edits
by hand passed it). An empty `--title` exits 2. The body has three sources, which exclude each
other (exit 2): `--body-file F` replaces the whole body with the file's text (a blank file exits
2, `--template` too, so a stray empty file does not wipe the body), `--replace OLD NEW` changes
one place, and `--old-file OLD --new-file NEW` does the same with the text of two files, for text
too long or too multi-line for an argument. Each of the two files needs the other (exit 2). Both
forms refuse with exit 2 an `OLD` that is empty, not in the body, or in it more than once, and a
second `--replace`; the message quotes only the first non-blank line of `OLD`, cut to 60
characters, says when `OLD` starts with blank lines, and for a miss on a multi-line `OLD` says on
which line of the body its first line stands. The body's line ending is CRLF when it holds a
`\r\n` (one edited in the web editor) and LF otherwise; `OLD` and `NEW` are given that ending, and
only the matched bytes change. A body with mixed endings may not match a multi-line `OLD`. The files lose all their
trailing newlines and carriage returns, as `$(cat FILE)` loses them. `OLD` and `NEW` of
`--replace` may start with `-`, as a checklist item does (`--replace '- [ ] tests' '- [x]
tests'`), so an `OLD` or `NEW` that is one of the command's options (`--base`, `--body-file`,
`--template`, `--checks`, `--from-base`, `--title`, `--replace`, `--tick`, `--old-file`,
`--new-file`, `--json`, `--project`, `--help`, also as `--base=B`) exits 2: it means NEW was left
out; text read from files is not checked so.
`--title`, `--base` and `--checks` combine with any of the three sources and with each other;
`--template` needs `--body-file`. `--checks` puts the `## Checks` section for the head
Gitea reports, against the base (the one `--base` names, if given, fetched once with
`--template`; a fetch that fails counts every stage, with the warning above), into the body,
the new one when a body source gives it, and combines with every option but
`--from-base`. When that fetch fails, `--template` takes the template from the last fetch of
`origin/BASE` with a warning, and exits 1 only without one. `--json` prints the updated PR's
fields as `kit pr show --json` does, line counts and `draft` included.

`--from-base` merges the base into the PR's branch on the server, Gitea's
`pulls/N/update?style=merge` (`POST pulls/N/update` ran 40 times on box), after the other
options' changes. A PR that is not open exits 1 before any change. Also before any change,
kit fetches the base (the one `--base` names, if given) and the PR's head branch and asks git
whether the base's head is in the head the API reported, since Gitea recomputes the PR's merge
base in the background; a head branch that moved since counts as behind, and Gitea's update
decides. When the base's head is there, the update is skipped and kit prints
`#N updated URL up to date`, otherwise it reads the PR again after the update and prints
`#N updated URL head SHA`. `--json` adds `updated_head`, the new head SHA or `null` when up to
date. A conflict (Gitea's 409) exits 1 with the hint to merge in the task's worktree with
`kit task sync`, resolve and push. The new head is a merge nobody checked: test it before
`kit pr merge --head` takes it.

**`kit pr close N [--comment F | --body TEXT]`** closes a PR without merging it, as `kit issue
close` closes an issue: the comment first, then a state change without `content_version`; when the close
fails after the comment, the error names the comment's URL. It prints `#N closed URL`, with the
comment's URL after it. A PR that is merged or closed exits 1, an issue number exits 2.
`--body-file F` is another name for `--comment F`, and `--body TEXT` gives the comment inline.
Agents sent `PATCH pulls/N` 184 times on the Mac and 310 on box, closes among them.

**`kit pr ls [--state open|closed|all] [--limit N]`** lists the PRs on every page, newest first,
one line each: the number, head `->` base, the title, the author, the last update in the server's
time zone and, when it is not open, `merged` or `closed`. Open is the default. `--limit N` keeps
the newest N (N is at least 1) and stops asking for pages once it has them. With `--json` each PR
is an object with `number`, `title`, `state` (`open`, `closed` or `merged`), `head`, `base`,
`user`, `updated_at` and `html_url`. Agents ran `tea pulls list` ~476 times and `api
pulls?state` ~117 times, mostly to find their branch's PR number or see the open PRs.

```
$ kit pr ls --state all
#64 adoption-baseline -> main Record the adoption baseline and the commands that repeat it  unknown 2026-10-29 20:13 merged
#62 kit40-deploy-features -> main kit deploy: lock the host, build before the upload, share files between releases, stop after on the host  unknown 2026-10-29 19:52
```

**`kit pr show [N] [--body] [--comments]`** prints one line: the state (`open mergeable`,
`open not mergeable`, `merged SHA`, `merged` when Gitea gives no merge commit, `closed`), the
head branch and SHA, the base branch and SHA, the line counts as `+A -D in N files` (`in 1
file`), the URL.
With `--json` it prints those fields with Gitea's names, and the title, `draft`, `additions`,
`deletions` and `changed_files`. Without N it shows the PR of the current branch, found as
`kit task land` finds it: the open PR from the branch in this repository, or else the most
recently updated one in any state. A detached HEAD and a branch with no PR exit 2. About 1,100
`GET pulls/N` calls ended in jq to read these fields or the body.

An open PR that is not mergeable gets the reason after the state: `open not mergeable:
conflicts in a.rs, b.rs`, or `open not mergeable: no conflict here, Gitea may still be
checking` (Gitea reports not mergeable while it checks). A draft or WIP PR, which Gitea reports
not mergeable either way, shows `open draft`, with `: conflicts in …` or `: no conflict here`.
kit predicts the merge of the head and base SHAs Gitea reports with `git merge-tree`, as `kit
task sync --check` does, which writes only objects; `--json` adds the files as `conflicts`.
`pr show` fetches nothing: when either commit is not in the local repository it prints the
plain state and, on stderr, ``kit: warning: run `git fetch origin` to see which files
conflict``. When git cannot predict the merge (git older than 2.38) it prints a warning on
stderr and the plain state.

`--body` prints the PR's description under the line after a blank line, as `kit issue show`
does, and `--json` adds it as `body`. `--comments` prints each comment under a line with its
author, time and URL, after the body, as `kit issue show --comments` does; `--json` adds them
as `comments`.

```
$ kit pr show 128
#128 open not mergeable: conflicts in src/page/clock.rs, src/probe.rs  head scratch-task-gitea-06-conflict f165f8af89236c56ba662d84c30f3583e1a93621  base main 03da8e501a6543b1ba1a702edc94f919d4f79349  +2 -1 in 2 files  http://gitea.example.com:3030/owner/toolkit/pulls/128
```

**`kit pr comment N --body TEXT | --body-file F [--edit ID]`** adds a comment with the text,
given inline or in a file, and prints `#N commented URL`. `--body-file` is the name `kit pr
open` and `kit issue new` take too, and `--file F`, the older name, still works. On every
command that takes it, `--body` exits 2 before any write when it is blank or is a lone
`--flag`, the next option standing where its value was forgotten. With `--edit ID` it replaces
the text of comment ID, the number after `#issuecomment-` in the comment's URL, and prints
`#N edited URL`. kit reads the comment first and exits 2 when it is missing, is not on #N, is not a plain comment (Gitea
answers a review comment with no body), or was posted by someone other than the token's user:
Gitea lets anyone with write access edit any comment, so kit edits only your own and names the
poster. It exits 2 too when it cannot read that user (`GET user`, which a token without the
`read:user` scope is refused). Agents read and posted PR comments through `issues/N/comments`
~100 times on the Mac and ~480 on box, and sent `PATCH issues/comments/ID` 22 times;
`kit issue comment` refuses a PR number. Every `kit pr` command given an issue number exits 2.

**`kit pr merge N --head FULLSHA [--update] [--wait] [--timeout 120]`**

- accepts only a full 40-character hex SHA, the one the agent's own checks ran on, and kit
  never fills it in from the server: 8 times the SHA was read again from the server in the
  same command, which defeated the guard, and one merge failed on an 8-character SHA. A short
  or non-hex SHA exits 2; a PR whose head on the server differs is refused with exit 1;
- with `--update`, when git does not find the base's head in the PR's head, as
  `kit pr update --from-base` checks, calls `/pulls/N/update?style=merge`, which merges the
  base into the branch; a conflict exits 1 with the same hint. kit accepts the new
  head only when it is a merge commit whose first parent is FULLSHA and whose second parent is
  the base's head; anything else (another push, a rebase) carries changes nobody checked, and
  kit stops. The merge then goes in at that merge commit;
- waits for `mergeable` up to `--timeout` seconds with `--wait` or `--update` (Gitea reports
  not mergeable while it checks); without them a PR that is not mergeable is refused at once.
  Right after a push Gitea still reports the old head's `mergeable` for a moment and answers
  the merge with 405 "Please try again later" while it checks the new head, so kit reads the
  PR again and retries the merge on that answer, every 2 seconds; any other refusal fails at
  once. No merge goes out after `--timeout`: the error names the state of the last read
  (mergeable, or not) and, if Gitea refused a merge meanwhile, its last answer, such as the
  405. A draft (WIP title) PR, which Gitea never finds mergeable, exits 1 at once, before any
  update, naming the draft; `--wait` does not wait for the prefix to be removed, and a PR
  that turns draft while kit waits stops it too. While Gitea reports not mergeable, kit
  predicts the merge with `git merge-tree`, as `kit pr show` does. For each pair of head and
  base it tries once to fetch what is missing here, whatever the outcome: the base's branch,
  and the head as `refs/pull/N/head`, which Gitea keeps for forks and deleted branches; no
  fetch starts after `--timeout`. When a fetch fails, kit warns with its cause and waits
  without a prediction for that pair. A moved head ends the wait, so the prediction is made
  again only when the base moves. A real conflict exits 1 at once, naming the files and the
  way out: `kit task sync NAME` in the task's worktree, resolve, push, check, merge again.
  Only "no conflict here" keeps waiting, and so does a prediction kit cannot make (git older
  than 2.38, a commit it cannot fetch), after a warning, once per reason. A head that moves,
  or a PR closed, while kit waits stops it. A PR someone else merged at FULLSHA meanwhile
  counts as
  merged: kit says so on stderr and goes on to the read-back below;
- refuses with exit 1, before the head check and any update, unless what `kit test` recorded
  on FULLSHA's code, with passes and decisions carried to it (above), checks every stage the
  PR needs (above, with the files FULLSHA changes against the fetched base): its newest result
  is a pass (full, reused or carried), a pass on targets with `--enough`, or `--unaffected`, no
  stage's deciding result is a failure (an `error` counts for nothing: a stage with only one is
  unchecked, `test error: kit test --stage test`), and every project with stages the PR
  touches has a run on its code or one that carries to it. The refusal names each with the
  command that settles it, to run at the repository root, and the two decisions:

  ```
  kit: #12: kit test has not checked FULLSHA's code; settle each, at the repository root:
    test not run: kit test --stage test
    fmt FAILED: fix it, then kit test --stage fmt
    no kit test run in web: kit test --project web --changed
    or decide: kit test --stage NAME --target T --enough "WHY" for a stage the targets cover, kit test --unaffected NAME --reason "WHY" for one the change cannot reach
  ```

  When the records require no stage and no project with stages the PR touches lacks a run,
  as in a repository without `[test.NAME]` stages, kit only warns (`no kit test run on
  FULLSHA's code`, or, for runs from a kit that did not record the stages a merge needs, to run
  `kit test` again) and merges; so it does when it cannot read the records. A subset run
  (`--changed`, `--profile`, `--rerun-failed`, `--stage`) counts with the others, so a docs PR
  whose `kit test --changed` passed the docs stage merges, and so does one whose `--changed`
  matched no stage, unless a stage has `paths = []`. The `## Checks` section of the SHA shows
  the same newest results and the needed stages and projects without one. With `--update` the
  check and the section still cover FULLSHA, the commit the agent tested: the
  merge commit Gitea's update makes was never tested, and kit accepts it only as a merge of
  FULLSHA and the base's head;
- merges in the repository's default merge style (read once per call) with `head_commit_id`,
  so Gitea refuses a head that changed in between;
- reads `merged` and `merge_commit_sha` back, fetches the base into `origin/BASE` and checks
  the commit is in it, then prints `#N merged SHA into BASE`.

28 PRs needed several attempts.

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

- `show N [--comments]` prints the state, title and URL, then the body, and with `--comments`
  each comment under a line with its author, time and URL; `--json` gives each comment's `id`.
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
- `kit issue file --last`, without an ID, files nothing: it prints the three newest kit calls
  that failed (exited other than 0) in the current project on this machine, newest first, each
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
  `stderr`). Outside a project, or with no failure recorded, `--last` exits 2.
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
  bounded. `kit issue file` itself, the hidden browser keeper, a call kit cannot place in a
  project (outside any, or with a kit.toml it cannot read), which `--last` could never show,
  and calls that clap refuses (bad arguments, `--help`, `--version`) stay out, and so does a call that panics; an interrupted
  call is in with its exit code, 128 plus the signal. The stderr lines are those kit itself
  writes with `eprintln!`, which main.rs replaces for every module so it also keeps the line,
  its final error among them. Lines kit writes with `writeln!` to stderr (`kit: interrupted`
  and some warnings) and the stderr of programs it runs are not kept: kit never redirects its
  own stderr, so a server, browser or ssh master it leaves running holds no pipe of kit's.
  Writing the journal never changes kit's output or exit code.

The auto-mode rules in `~/dev/box/setup/files/claude/settings.json` ("Solo Gitea Merges",
"Read-Only Inspection", "Finished Branch Cleanup") are written for `tea` and `git`. `kit` needs
rules of its own, in a separate box PR.
