# kit task — the task lifecycle

Gitea calls go through tea as [pr.md](pr.md) describes.

A task is NAME (letters, digits, `.`, `_`, `-`) on the branch PREFIX+NAME in its worktree,
`.claude/worktrees/NAME` of the main checkout unless `[task] worktrees` names another.
`[task]` in `kit.toml` sets it up:

```toml
[task]
branch_prefix = "agent/"        # default: none
sparse = ["/src/", "/*.toml"]   # git sparse-checkout set --no-cone; default: everything
bootstrap = ["pnpm install"]    # sh -c in the new worktree, in order
worktrees = "~/.codex/worktrees/{name}/app"   # default: ".claude/worktrees"
base = "trunk"                  # without an origin; default: main, else master
```

`worktrees` is relative to the main checkout, absolute or under `~/`; `{name}` in it stands for
NAME, and without one the worktree is `DIR/NAME`. It counts only in the `kit.toml` around the
current directory: a checkout without one uses `.claude/worktrees`, even when origin's
`kit.toml` sets another. `sync` and `land` look for the task's worktree there, so land keeps the
worktree of a task started before the setting changed. A path at the main checkout or above it
exits 2; paths are compared with symbolic links resolved. When land or `--drop` removes the
worktree, it also removes the folders of the path below the first part with `{name}` that this
leaves empty, such as `t1/` of `~/.codex/worktrees/t1/app`, unless the current directory is in
one.

In a sub-project (a folder with its own `kit.toml`) the task commands read the sub-project's
`[task]`, so run start, land and sync for its tasks from inside it: from the top they would
take the top's `branch_prefix` and `worktrees`. The task's worktree is still a worktree of the
whole repository, and `worktrees` stays relative to the main checkout. `sparse` patterns are
relative to the repository root, so a sub-project lists its own folder
(`/landings/sundial/`). `bootstrap` runs in the sub-project's folder of the new worktree. When
that folder is not in the new worktree, start exits 2 with the cause git gives: when the
commit lacks the folder (`git cat-file -e REF:FOLDER` fails), `landings/new is not in
origin/main: commit it (and push it, for a branch of origin), or pass another --from REF`,
else `the sparse patterns leave landings/new out`. It removes the worktree and the branch it
made. `kit task candidate` exits 2 the same way (`commit it`) and keeps its worktree, as its
other failures do, and `kit shot --compare` exits 2 (`... or compare another REF`) and removes
its temporary worktree. start and candidate print the sub-project's folder in the new
worktree, where its task commands run, on a line `project: FOLDER`, and as `project` in
`--json`. Each git call that reaches origin stops after 180 seconds, as in `kit pr`.

In a repository without an origin (`git remote get-url origin` fails) the task commands work
locally, at the top and in a sub-project alike. The base is the local branch `[task] base`
names, else `main`, else `master`, whatever the main checkout has checked out. A `[task] base`
that does not exist exits 2; when none of them exists, the commands that need the base (start
without `--from`, sync, `sync --check` and candidate without `--onto`, land) exit 2 asking for
`[task] base`. start branches from it without a fetch, takes `[task]` from the checkout, and
records the commit it started from in git's config as `branch.BRANCH.kitStart` (with an origin
too; a failure to record it removes the new worktree and branch). sync merges the base (git's
message `Merge branch 'main' into feat/x`) and moves `kitStart` along when the branch had no
commits of its own; `sync --check` and candidate default `--onto` to it. land needs no Gitea
and no PR: the task merged when its branch's tip, or without a branch its worktree's HEAD, is
in the base and differs from `kitStart` (a branch kit did not start has none). A task with no
commits of its own exits 1 with `t1 has no commits of its own; use --drop to remove it`, an
unmerged one deletes nothing and exits 1. land prints `skipped origin/BRANCH: no origin`,
removes the worktree when its HEAD is in the base and deletes the local branch, by the rules
below; with neither a branch nor a worktree it still removes `runtime/NAME/` and the
candidate and prints what it skipped, and without `runtime/NAME/` either it exits 1 with
`BRANCH has no branch or worktree to land`. `--drop` skips the PR and the remote branch with
`no origin`, and keeps a detached worktree only when its HEAD is outside the local branch;
when no base exists it drops only a branch kit started. An `origin/X` for `--from` or `--onto`
exits 2. `kit pr` and `kit issue` still exit 2 without an origin.

**`kit task ls [--all] [--timeout SECONDS]`** (`kit task list`) shows the repository's task
worktrees, the paths `[task] worktrees` (`.claude/worktrees/NAME` by default) would give a task,
in place of a loop of `git -C .claude/worktrees/X log` and `status`. It only reads: it runs no
`git fetch` or `ls-remote`. `--all` adds the other worktrees of the repository, the main
checkout first. A line each:

```
NAME  BRANCH  +AHEAD -BEHIND  clean|N uncommitted  2026-11-07 12:24 +0200 SUBJECT  #12 open mergeable
```

- NAME is the task's name, taken from the worktree's path by the shape of `[task] worktrees`
  (`NAME` for `.claude/worktrees/NAME`, `NAME-wt` for `../{name}-wt`, `NAME/app` for
  `wt/{name}/app`); a worktree whose path does not have that shape is no task's and is listed
  only with `--all`, under its folder's name. The main checkout carries `(main checkout)`.
  BRANCH is `(detached)` on a detached HEAD.
- `+AHEAD -BEHIND` counts the commits of HEAD that origin's default branch lacks, and those it
  has that HEAD lacks, against the ref the last fetch left: `origin/HEAD`, else origin's
  `[task] base`, `main` or `master`. Without an origin the base is the local one (`[task] base`,
  `main`, `master`). With no such ref the line above the worktrees says so and the counts are
  left out; run `git fetch` (or any `kit task` command that fetches) to get them.
- `N uncommitted` is the number of files `git status` lists: modified, staged and untracked.
- The time is the last commit's, in the machine's local time with its UTC offset, then its
  subject cut to 72 characters. (`kit pr ls` prints Gitea's times in the server's time zone.)
- The PR is the branch's PR from this repository (not a fork's): the open one, else the most
  recently updated: `#N open mergeable`, `#N open not mergeable`, `#N merged` or `#N closed`.
  kit reads the 50 most recently updated open PRs and, only when a branch has no open PR there,
  the 50 most recently updated closed and merged ones (over several pages when the server lists
  fewer on one), so a branch whose PR closed long ago and fell out of those shows `no recent
  PR`, not a certain "none" (`git log` or `kit pr show` finds the older one). With 50 or more
  open PRs kit warns once on stderr, `50 or more open PRs: only the newest 50 read`, and a branch
  with no open PR in what it read shows `PR unknown`, or its closed PR followed by `(open PR
  unknown)`, since its open PR may lie beyond. The base branch (origin's default branch, the
  configured `[task] base`, `main` and `master`) is not looked up and shows nothing in that
  column; a detached HEAD and a repository without an origin show nothing either, and when no
  branch needs a lookup kit asks Gitea nothing (and needs no tea). `--timeout` (30 s) bounds the
  PR lookup only, not the git reads of each worktree: it is checked before the open and before
  the closed PRs are asked for, and each request to Gitea ends when the time left runs out. If
  the time runs out or Gitea cannot be asked, kit warns on stderr and shows the PRs it has; a
  branch the failed request could have answered for shows `PR unknown`, while one matched by an
  open PR keeps it.
- A worktree git still lists whose folder is gone shows `stale: the folder is gone` and its PR;
  `git worktree prune` removes it.
- No worktree to list prints `no task worktrees in DIR` (`[]` in `--json`).

`--json` prints a list of `{name, path, branch, main, stale, ahead, behind, uncommitted,
committed, subject, pr, pr_looked_up, pr_recent_only, pr_unknown}`, where `pr` is
`{number, state, mergeable}` or null. `pr_looked_up` is false where Gitea was not asked about
the branch (see above), `pr_recent_only` is true where the branch was looked up and has no PR
among the 50 open and 50 closed and merged ones read, so an older closed one may exist, and
`pr_unknown` is true where the branch has no open PR in what was read but a request failed or 50
or more PRs are open, so `pr`, null or a closed one, may be wrong. The counts, `committed` and `subject` are null where they could
not be read.

**`kit task start NAME [--from REF] [--sparse PATTERN]...`**

- refuses with exit 2 when the worktree lies inside the main checkout and git does not ignore
  it (with the hint to add its first folder, such as `.claude/`, to `.gitignore` or git's
  `info/exclude`; a rule for the worktree itself, ending in `/`, counts too), when the
  worktree directory or the branch exists; it checks the worktree before it reaches origin,
  and the branch too with a `kit.toml`;
- reads origin's default branch from `git ls-remote --symref origin HEAD`, fetches it and
  creates the worktree on a new branch from `origin/DEFAULT`, without upstream (`kit pr open`
  sets it when it pushes); git creates the folders above the worktree;
- with `--from REF`, branches from REF instead: `origin/X` is fetched first (exit 2 when origin
  answers without a branch X), `origin/HEAD` is origin's default branch, anything else is a
  local branch, a tag or a SHA (exit 2 when it names no commit);
- in a checkout without `kit.toml`, takes `[task]` from `origin/DEFAULT:kit.toml`, except
  `worktrees`, with `--from` too, since the checkout may predate it (box's main checkout named
  a task `kit-adoption` instead of `feat/kit-adoption`), and the defaults when origin has none
  either;
- with `sparse` or `--sparse` patterns (the option adds to the setting, for this worktree
  only), adds the worktree with `--no-checkout`, runs `sparse-checkout set --no-cone` with the
  patterns and then checks the branch out, as acme needs; when either fails, it removes the new
  worktree and branch, so a rerun can start afresh, and exits 1 (2 when the sub-project's
  folder is missing);
- runs the `bootstrap` commands with their output on stderr; a failing one exits 1 and leaves
  the worktree in place;
- prints the worktree's path and the branch, with `--from` the base and its short SHA, and in
  a sub-project a line `project:` with its folder in the worktree (`--json` has `path`, the
  base, REF or origin's default branch, the head SHA, and `project` in a sub-project):

```
/home/me/dev/app/.claude/worktrees/demo ag/demo
/home/me/dev/app/.claude/worktrees/fix ag/fix from origin/release f3ca107
/home/me/dev/site/.claude/worktrees/hero lp/hero
project: /home/me/dev/site/.claude/worktrees/hero/landings/sundial
```

**`kit task sync [NAME]`** merges origin's default branch into the task's branch, in the
task's worktree or by default the current one. On box agents merged origin/main
into task branches by hand 354 times and worked through conflicts in 368 commands; marker greps,
`resolve.py` and `git merge-tree` ran ~530 times. It

- refuses with exit 2 on a detached HEAD, on origin's default branch, when a merge is already
  in progress, or when NAME has no worktree; with tracked changes (`git diff HEAD`) it exits 1
  listing them, and never stashes;
- reads origin's default branch from `git ls-remote --symref origin HEAD`, as `start` does,
  fetches it and merges the fetched commit with `git merge --no-edit` and git's usual message (`Merge remote-tracking branch 'origin/main' into feat/x`); a branch
  without commits of its own fast-forwards. It never rebases, since the branch is published,
  and never pushes;
- prints `up to date` when the branch has every commit already, or one line with the count of
  commits merged and of files the merge changed;
- on conflicts leaves the merge in progress to resolve, prints one line per unmerged file with
  the line ranges of its conflict markers (as long as the file's `conflict-marker-size`
  attribute, 7 by default), or the kind of conflict where it has none
  (`deleted by them`, `added by us`, a binary file's `both modified`), and exits 1;
- `--json` prints `branch`, `onto`, the full `sha`, `commits`, `files` and `conflicts` (`path`,
  `kind`, `lines` as `[start, end]` pairs).

```
merged origin/main 3f2a9c1 into feat/x: 12 commits, 30 files
conflict src/app.rs: 40-52, 300-310
conflict docs/old.md: deleted by them
```

**`kit task sync --check [BRANCH...] [--onto REF]`** predicts the same merge without making it:
for the current branch, or each BRANCH, `git merge-tree --write-tree` (git 2.38+) merges it with
origin's default branch, fetched, or REF. BRANCH is a branch, any commit, or a task NAME: a
BRANCH that names no commit stands for `branch_prefix` + NAME, the prefix taken as `start`
takes it (the `kit.toml` around the current directory, else origin's). `origin/X` as REF is fetched
first, and `origin/HEAD` is origin's default branch; a branch origin lacks exits 2, a fetch that
fails otherwise (network, access) exits 1 with git's error. It writes only objects, so the
worktree, the index, HEAD and the branches stay as they were. It prints one line per branch:
the conflicted files, `clean` with how many commits it is behind, or `error:` with git's one-line
reason for a branch git refuses to merge (unrelated histories), and goes on with the others.
It exits 1 when any branch conflicts or fails; an unknown BRANCH or REF exits 2, a git older
than 2.38 exits 1 once, naming the version it needs. `--json` prints an array of
`branch`, `onto`, `behind`, `conflicts` and `error`.

```
feat/x clean, 3 behind origin/main
feat/y conflicts with origin/main: src/app.rs, docs/old.md
```

**`kit task candidate [NAME] [--onto REF]`** builds what the task's PR would merge into, to
test it before the merge, without touching the task's branch or worktree: acme's
`candidate_merge.py` ran ~245 times in 45 days. It merges origin's default branch, fetched, or
REF (taken as `sync --check` takes it) into the current worktree's HEAD with
`git merge-tree --write-tree`, commits the merged tree with `git commit-tree` (two parents, no
ref, kit's identity, no signature) and checks the commit out on a detached HEAD at
`<state>/candidate/HASH/NAME`, where `<state>` is kit's state directory and HASH that of the
git directory the repository's worktrees share: outside every worktree, one folder per
repository, the same path from any of its worktrees and jobs. It uses the `[task]` sparse
patterns and bootstrap commands of the `kit.toml` around the current directory, as `start`
does. NAME is by default the current branch without its `branch_prefix`, with `/` turned into
`-` (`feat/x` gives `x`, `fix/x` gives `fix-x`); on a detached HEAD it is required. A candidate
is kit's scratch: kit replaces and removes it by force, with what was changed or added in it.
It

- takes HEAD only, and warns on stderr when `git status --porcelain` lists changes or untracked
  files;
- on conflicts, or a merge git refuses (unrelated histories), prints the line `sync --check`
  prints (`--json`: its object), builds nothing and exits 1; a previous candidate stays as it
  was;
- replaces kit's previous candidate at the same path, a detached worktree of this repository,
  with `git worktree remove --force --force`, after stopping its dev servers (a line on stderr
  for each; one that does not stop keeps it, and kit exits 1); it refuses with exit 2, removing nothing, when
  the current directory is inside it, or when the folder there is no worktree of this
  repository or has a branch checked out;
- a failing bootstrap command exits 1 and leaves the candidate in place;
- prints the path, the branch and HEAD, REF and its commit, and the merged tree, and in a
  sub-project a line `project:` with its folder in the candidate; `--json` has `path`,
  `project` in a sub-project, `branch`, the full `head`, `onto`, `onto_sha`, `tree` and
  `commit`.

```
/home/me/.local/state/kit/candidate/3f9c0a1e2b4d5c6f/x candidate of feat/x a2afc32 + origin/main 546495d: tree 8ce96e8
```

`kit task land NAME` and `--drop` remove the task's candidate, the detached worktree at that
path for NAME, by force, when they remove the task's worktree or it has none, after its dev
servers stop as the task's worktree's do (a server that does not stop keeps it), and print
`deleted candidate PATH`; when the task's worktree stays, or the current directory is inside
the candidate, they print `kept candidate PATH` with the reason. A candidate of a task whose
worktree went outside kit stays until `git worktree remove --force` or the next candidate of
that NAME.

**`kit task land NAME`** cleans up after the task's PR merged. The task's branch is the one
checked out in the task's worktree, or on a detached HEAD the `branch_prefix` of that
worktree's `kit.toml` (only that key is read) plus NAME; only without those does the `kit.toml`
around the current directory count, or origin's when that directory has none, as in `start`,
because a main
checkout that predates a `kit.toml` the task added would look for the PR from NAME instead of
`feat/NAME`. land checks for an open PR from the branch in this repository first, else every
merged PR from the branch (so a branch with a second merged PR lands cleanly even if an earlier
PR was updated more recently), else the most recently updated closed PR, and

- runs from the main checkout, the first worktree git lists, when the current directory is
  inside the task's worktree (a harness may refuse `cd` there): it changes its own directory
  before anything else, so nothing depends on the folder it removes, though the calling shell
  stays in it, and its last line is `removed the current directory DIR: work from the main
  checkout ROOT` once that folder has gone (`--json`: `cwd_removed` and `work_from`); NAME is
  still required there;
- refuses with exit 2 when the branch is origin's default branch or the one the main checkout
  is on (checked before naming a missing local base when there is no origin and no
  `main`/`master`), and with exit 1, deleting nothing (the remote branch also stays until you
  unlock the worktree and land again), when the PR is not merged or, after the checks that exit
  2, when the task's worktree is locked (`git worktree lock`), which kit never unlocks or
  forces. Claude Code locks an agent's worktree with `claude agent NAME (pid N start S)`, where
  N is the session's process, shared by all its agents, and keeps a worktree with commits
  locked for the session's life. When pid N is kit's ancestor the message says the calling
  session holds it for agent NAME and kit cannot tell whether that agent still works there: once
  it has finished, `git worktree unlock PATH` (shell-quoted when needed) and land (or drop, for
  `--drop`) again; while pid N runs elsewhere, to land (or drop) it from that session or once it
  ends; when pid N no longer runs or, on Linux, where S is the start in clock ticks since boot,
  is another process now, that the session has ended and `git worktree unlock PATH` frees it. A
  start kit cannot read (hidepid, another user's process) counts as the session's. Any other
  lock quotes its reason and says `kit leaves locked worktrees alone`;
- lands a branch with no PR (a checkout made only to deploy or check a commit, `kit task start
  deploy-SHA --from origin/main`) when its tip, or without a local branch its worktree's HEAD,
  is in origin's default branch once fetched: then that branch stands in for the PR's head and
  base below, and the remote branch goes only at a commit in it; a branch with commits outside
  it gets one line `kept branch BRANCH: no PR, and SHA is not in origin/BASE: nothing deleted`
  and exit 1, and one with no branch and no worktree exits 1 with `BRANCH has no PR`;
- runs `git fetch --prune origin` after a merged PR;
- deletes the remote branch only when `git ls-remote --heads` still shows it (13 times the
  deletion failed because the server had already deleted it), and only at any merged PR's head
  or a commit in the base; the push carries `--force-with-lease` at the SHA it checked, so a
  push in between keeps the branch;
- removes the task's worktree (a detached HEAD too), and no other,
  only when its HEAD, as git records it, is in `origin/BASE` (the base of any merged PR or
  origin's default branch) or in any merged PR's head; one whose folder was deleted by
  hand, which `git worktree list` shows as prunable, is the task's too and loses only git's
  entry, so the worktree of a later task with the same name
  stays once it has commits of its own (one started from a base that fast-forwarded to the
  PR's head, with no commits yet, is removed); a merged PR head missing locally
  (Gitea's merge commit from `kit pr merge --update`) is fetched from `refs/pull/N/head`;
  `git worktree remove` runs without `--force`, so changes and untracked files keep it, but
  ignored files in it (`.env`, `runtime/`, `node_modules/`) are deleted with it;
- stops, once nothing else it can check keeps the worktree (it has no changes or untracked
  files, which `git worktree remove` would refuse), the dev servers that
  run in it or a folder of it (`kit dev start` or `--serve`, warm or kept), as `kit dev stop`
  does, and removes their logs and locks, with a line `stopped dev server NAME pid PID` each.
  First it takes the start flock of each server whose lock file names a project root in the
  worktree (a start writes its root there), waiting up to 120 seconds for a start in progress,
  then of each server it finds by pidfile, and holds them until the worktree has gone, so no
  `--serve` starts one meanwhile; a server whose flock it could not take is not waited for
  again, and the logs and locks of a server that may still run stay. When
  `git worktree remove` still fails after that, the worktree stays with its servers stopped. A server kit could not stop, or one whose
  pidfile it cannot read (named by its pidfile, `dev-HASH-NAME`, when HASH is that of the
  worktree's project root), gets a `kept` line saying how to stop it, and keeps the worktree;
  a worktree that stays for any reason keeps its servers;
- stops, once its servers stopped, the detached runs of `kit test --detach` and `kit run
  --detach` that go on in the worktree by their process groups, SIGTERM and SIGKILL 10 seconds later, with a line
  `stopped detached run ID` each, or `kept detached run ID: MESSAGE` for a group that outlives
  SIGKILL, which keeps the worktree as a server kit could not stop does ([detach.md](detach.md));
- removes, once those servers stopped, the worktree's scratch dbs (`kit db scratch`), found by
  the labels kit marked them with, under their locks (waiting up to 60 s in all for the starts
  and stops of them), with a line `stopped scratch db NAME` each; one land cannot remove gets a
  line `stays scratch db NAME: another kit db scratch command holds it` or `stays scratch db
  NAME: MESSAGE; finish with docker rm -f -v ID` (in `--json` a step `stays` with `id` when
  docker listed it), which neither keeps the worktree nor makes the command fail, and its
  `--keep` ends it later. docker is asked only when the worktree's mark, which a start writes
  before it creates a base, is in kit's state directory; without docker or an answering daemon
  there are none;
- keeps any other worktree with the branch checked out, at whatever path, with a `kept` line
  naming it, and then keeps the local branch and `runtime/NAME/` too;
- deletes the local branch only after `git merge-base --is-ancestor` finds it in
  `origin/BASE`, so the branch of a squash merge stays;
- removes `runtime/NAME/` when it exists, git ignores it, and land removed the task's worktree
  or there was none; keeps it when that worktree stays for any reason (it may belong to a
  later task) or another one has the branch, when it holds a git checkout (a `.git` up to two
  levels down, such as a worktree or clone an agent made there, or a worktree of the repository
  at any depth), when the current directory is inside it, or when
  it or `runtime/` is a symbolic link, and never deletes `runtime/kit/`, kit's own output
  directory, which a task named `kit` keeps (on macOS, which ignores case, `KIT` too);
- prints one line per item, `deleted`, `stopped`, `skipped` (nothing there), `stays` (a scratch
  db) or `kept` with the reason, and exits 1 when something was kept; `--json` prints
  `{steps, cwd_removed, work_from}`, each step `{action, what, reason}` (plus `id`, for a
  `stays` scratch db step when docker listed its container), the last two fields of the top
  object only when it removed the current directory:

```
skipped origin/kit-pr: not on origin
stopped dev server web pid 274530
stopped scratch db db
deleted /home/me/dev/toolkit/.claude/worktrees/kit-pr
deleted branch kit-pr
deleted runtime/kit-pr/
```

**`kit task land NAME --drop`** removes a task whose work was dropped (an option the owner
turned down, a PR closed unmerged), unmerged as it is. It throws work away, so run it only after
the owner chose to drop that work. The task's branch is PREFIX+NAME as `start` named it, by
the `kit.toml` around the current directory, else origin's, whatever the worktree has checked
out or its own `kit.toml` says. Before it closes or deletes anything it decides what refuses
and what stays; a worktree whose folder is gone holds nothing to lose. It

- runs from the main checkout when the current directory is inside the task's worktree, as
  `land` does;
- refuses, deleting nothing, as `land` does when the branch is origin's default branch or the
  main checkout's (exit 2) or the task's worktree is locked (exit 1), when the
  task's worktree has another branch checked out (exit 2), and when that worktree has changes
  or untracked files, which it lists (exit 1); ignored files go with the worktree, as in
  `land`;
- closes the open PR from the branch, if there is one, as `kit pr close` does, and prints
  `closed #N URL`; a merged or closed PR stays as it is;
- deletes the remote branch at the SHA `git ls-remote` showed, with `--force-with-lease`, so a
  push in between keeps it;
- removes the task's worktree with `git worktree remove`, without `--force`; a detached HEAD
  goes only when it is in the local branch or the remote tip it deletes (fetched first when it
  is not here), and the line names its SHA; any other detached HEAD keeps the worktree, and with it `runtime/NAME/`, since it
  may hold a later task with the same name; the worktree's dev servers stop and its scratch
  dbs go first, as in `land`;
- deletes the local branch with `git branch -D`;
- keeps another worktree with the branch checked out, and then the local branch and
  `runtime/NAME/`, and treats `runtime/NAME/` by `land`'s rules otherwise;
- names each deleted branch's tip, so `git push origin SHA:refs/heads/BRANCH` or `git branch
  BRANCH SHA` restores it, and exits 1 when something was kept:

```
closed #12 http://gitea.example.com:3030/owner/toolkit/pulls/12
deleted origin/option-b at 4f1c2e0a9b8d7c6e5f4a3b2c1d0e9f8a7b6c5d4e
deleted /home/me/dev/toolkit/.claude/worktrees/option-b
deleted branch option-b at 4f1c2e0a9b8d7c6e5f4a3b2c1d0e9f8a7b6c5d4e
deleted runtime/option-b/
```

General cleanup stays with `box-hygiene`.
