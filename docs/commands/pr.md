# kit pr — Gitea pull requests

Gitea goes only through `tea api --repo OWNER/REPO`, with the slug from
`git remote get-url origin` (`ssh://`, `git@host:` and `https://` forms), and with
`--login NAME` when the machine settings set `[gitea] login`, else tea's default login
([commands.md](../commands.md), "Common flags and files"). tea keeps the token, and kit never
reads or prints it. Without tea kit exits 3, outside git or without an origin 2. tea exits 0 on HTTP errors,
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
stage's line when nothing else decides it, also over a later `skipped`, `interrupted` or
`not run`. Each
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
characters (an `OLD` of only blank lines whole), says when `OLD` starts with blank lines, and for
a miss on a multi-line `OLD` says on which line of the body its first line stands. A line break
of `OLD` matches the body's whether that is CRLF (a body edited in the web editor) or LF, also in
a body with both; `NEW` takes the ending of the first line break at or after the match, else of
the last one before it, and only the matched bytes change. The files lose all their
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

**`kit pr show [N] [--body] [--comments] [--section HEADING]... [--max-bytes N]`** prints one line: the state (`open mergeable`,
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

`--section HEADING`, repeatable, prints only those sections of the description and implies
`--body`; `--max-bytes N` (16384 by default, `0` for all) stops the printed text after the
first line at a line end, and the last line says what the limit or the sections left out and
which command prints it. Both work as in `kit issue show` (see [issue.md](issue.md)); `--json`
is never cut, and `--section` adds `sections`.

`kit pr show N` on an issue prints the line `#N is an issue:` and then the issue as `kit issue
show N` does, `--comments`, `--section` and `--max-bytes` carried over; `--body` adds nothing,
since an issue prints its body anyway. With `--json` the line goes to stderr. The other `kit
pr` commands exit 2 on an issue.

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
  `kit pr update --from-base` checks, kit first checks whether incoming commits on `origin/BASE`
  since the merge base with FULLSHA touch any `paths` of the stages checked on FULLSHA (or a
  project's `kit.toml`, a checked stage without `paths` or with `paths = []`, or a need of a
  checked stage). When they do, kit refuses with exit 1 before calling `/pulls/N/update` so
  nothing is updated on the server, lists the stale stages, and hints to run `kit task sync`,
  `kit test`, push, and merge again. When incoming commits touch no file covered by the checked
  stages, kit calls `/pulls/N/update?style=merge`, which merges the base into the branch; a
  conflict exits 1 with the same hint. kit accepts the new head only when it is a merge commit
  whose first parent is FULLSHA and whose second parent is the base's head (and re-checks
  incoming files before merging if `base` moved on Gitea during the update); anything else
  (another push, a rebase) carries changes nobody checked, and kit stops. The merge then goes in
  at that merge commit;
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
  check and the section still cover FULLSHA, the commit the agent tested, and `--update` only
  proceeds when incoming commits on the base do not touch any checked stage's paths (above);
  otherwise kit refuses before updating the branch and names the stale stages to sync and retest;
- merges in the repository's default merge style (read once per call) with `head_commit_id`,
  so Gitea refuses a head that changed in between;
- reads `merged` and `merge_commit_sha` back, fetches the base into `origin/BASE` and checks
  the commit is in it, then prints `#N merged SHA into BASE`.

28 PRs needed several attempts.

The auto-mode rules in box's Claude Code settings ("Solo Gitea Merges",
"Read-Only Inspection", "Finished Branch Cleanup") are written for `tea` and `git`. `kit` needs
rules of its own, in a separate box PR.
