# kit test — test selection

`kit test --changed | --all | --rerun-failed | --profile P | --stage NAME [--target T
[--enough REASON]] [--keep-going] [--jobs N] [--force] [--on ALIAS]` runs the project's test
stages from `kit.toml` and prints one line per stage as it ends: name, `ok` or `FAILED`,
seconds and the log, then a summary. A stage that already passed on the same code does not run
again (below). It exits 1 when a stage failed. `kit test --list [--profile P]` reads `kit.toml`
only, runs and writes nothing, and lists the configured stages (below). `kit test --plan` runs
no stage, only the stages' `plan` commands, and says what a run would do (below). `kit test --unaffected NAME
--reason REASON` runs nothing and records a decision for `kit pr merge` (below). `kit test`
without a choice of stages, or with stage names and test files as plain words (`kit test
backend tests/a.py`), exits 2 with the command to type: `kit test --changed`, or here
`kit test --stage backend --target tests/a.py` (a word with `/`, `.` or `:` goes after
`--target`), when that command parses; else clap's error stands. The
models are `~/dev/acme-dashboard/scripts/verify.py` (2,225 lines, 38 stages) and box's
`suite.sh` wrappers (flock, a log, an exit marker).

```toml
[test.unit]
command = "pytest -x tests/unit"
paths = ["api/**", "tests/unit/**"]
profiles = ["quick"]
targets = "pytest -x {targets}"
plan = "pytest --collect-only -qq tests/unit"

[test.build]
command = "pnpm build"
paths = ["site/**"]

[test.e2e]
command = "PORT={port} pnpm exec playwright test"
paths = ["site/**", "tests/**"]
needs = ["build"]
weight = 2
timeout = 1200
env = { CI = "1" }
home = "temp"

[test.containers]
command = "tests/containers.sh"
manual = true
profiles = ["full"]
```

```
$ kit test --all --jobs 3
unit ok 41.2s runtime/kit/test/20261029-200418/unit.log
build ok 63.0s runtime/kit/test/20261029-200418/build.log
e2e ok 95.4s runtime/kit/test/20261029-200418/e2e.log
3 ok, 0 failed in 158.6s, logs in runtime/kit/test/20261029-200418
```

- A stage is `[test.NAME]`, run in the order of the file, except that a stage moves after the
  stages it needs. The name takes ASCII letters,
  digits, `-` and `_`, and two names that differ only in case exit 2, since their logs would
  be one file on the Mac. `command` is a shell line, run with `sh -c` at the project root, so
  `&&`, variables and redirections work as in the scripts it replaces. `paths` are globs
  relative to the root: `*` stays within a directory, `**` crosses them, `{a,b}` picks one,
  and an empty alternate counts too (`vite{,.studio}.config.ts` takes `vite.config.ts`).
  Unlike in .gitignore, a pattern without a slash matches from the root: `*.md` takes only
  top-level files, `**/*.md` takes them all.
  Without `paths` any change picks the stage, and `paths = []` leaves it to `--all`. A change
  to the project's `kit.toml` picks every stage but those with `paths = []`, since it may
  change a stage's command.
  `profiles` name the groups `--profile` picks from. `weight`, 1 by default, is how many test
  slots the stage takes.
- `timeout = S` replaces the default of `--timeout` for the stage. `env` adds variables to its
  environment; values are literal: `$PATH` is not expanded; use the command for that. Every
  stage also gets `KIT_TEST_MODE` (`changed`, `all`, `rerun-failed` or `stage`), `KIT_TEST_PROFILE`
  with `--profile`, and with `--changed` `KIT_TEST_BASE`, the merge-base commit kit diffed
  against, so a stage that wraps a planner of its own can pick the same way: diff against
  `KIT_TEST_BASE`. kit removes the ones the run does not set from the environment it was
  given, and the stage's `env` wins over all three.
  `home = "temp"` gives it a new HOME under the system temporary directory, as box's `suite.sh`
  does, removed after the stage, after kit gives back write permission to directories the
  stage made read-only, as Go's module cache is; a kit killed with SIGKILL leaves it there.
  `XDG_CONFIG_HOME` and `XDG_DATA_HOME` then point to `.config` and `.local/share` in it,
  while caches and state stay the machine's (kit's slots, Playwright's browsers):
  `XDG_CACHE_HOME` and `XDG_STATE_HOME` keep kit's values, or without them point to `.cache`
  and `.local/state` in the real HOME. A variable the stage's `env` sets stays as it sets it.
  `{port}` in `command` (in `targets` on a run on targets, the targets themselves left as
  given) or an `env` value takes a free loopback port under kit's port lock, as
  `kit dev` does, so stages in two worktrees get different ports; the stage gets it as
  `{port}` and as `KIT_TEST_PORT`, and holds it until its group has ended. The log's first
  lines name the port, and the HOME with the XDG variables kit set.
- `needs = ["build"]` names stages that must pass earlier in the same run: picking a stage, by
  `--changed`, `--rerun-failed` or `--profile`, picks what it needs, and a stage whose need
  failed prints `skipped  needs build`. An unknown name or a cycle exits 2.
- `manual = true` keeps a stage, such as a container suite of 30 minutes, out of `--all`,
  `--changed` and `--rerun-failed`: it runs only through a `--profile` that lists it, or as
  the need of a picked stage. When every stage is manual, a run without `--profile` says so
  and runs nothing.
- `targets = "CMD"` is how the stage runs part of itself, the command a run with `--target`
  runs instead of `command`: a shell line with `{targets}` once, for a runner that takes a
  list (`pytest -x {targets}`), or `{targets FLAG}` for a runner that takes a flag before each
  target (`scripts/verify.py {targets --pytest-target}`). kit puts each target in as a shell
  word, quoted when it holds a character a shell reads, and with `{targets FLAG}` FLAG before
  each: `--target a.py --target 'b c.py'` makes `scripts/verify.py --pytest-target a.py
  --pytest-target 'b c.py'`. Any other `{targets…}`, or a second one, exits 2. It is part of
  the stage's definition when set.
- `plan = "CMD"` is a hatch for a runner's own dry run, such as `pytest --collect-only -qq` or
  a runner's `--dry-run`: `kit test --plan` runs it, for each stage a run would run, locally
  at the project root also with `--on`, with the variables a stage gets and the stage's `env`
  but values with `{port}`. kit reads its output to the end and shows its first 10 lines that
  are not blank, each cut to 200 characters, with `kit: plan ended with exit N` or `kit: plan
  timed out after Ns` after them, so keep its exit status: no `| tail -1`. Up to `--jobs`
  plan commands run at once, 4 by default, those of stages with `lock` one at a time, and each
  gets 60 s, or `--timeout`; one that runs out gets SIGINT, SIGTERM at 3 s and SIGKILL at 5 s,
  as a stage does. kit stops reading once the plan's shell exits: it kills what the shell left in
  its group and shows only what the pipe already holds, so a helper that keeps the pipe open
  does not hold the plan. A plan kit cannot start shows `kit: plan failed: …` under its stage,
  and the others still show. A plan command must write
  nothing and build nothing: it is the one thing `--plan` runs. It is not part of the stage's
  definition.
- `--changed` takes the files changed since the merge base with origin's default branch
  (`origin/HEAD`, else `origin/main` or `origin/master`, or `--base REF`); in a repository
  without an origin, with the base `kit task` uses: `[task] base` (a branch it names that does
  not exist exits 2), else the local `main` or `master`: commits, staged and unstaged changes,
  both names of a rename, and untracked files that git does not ignore. In a
  sub-project only the changes in its own folder count, relative to it as stage paths are, so
  a change to a shared file at the root selects none of its stages. It runs the stages whose
  paths match one of them; without changes or matches it says so and exits 0, and without
  matches it records a run with no stages, so `kit pr merge` knows the diff needs none; with
  `--on` it uploads nothing and records HEAD as clean on that host, as a run there would.
  With `--on` the files are those of the commit it uploads, read with HEAD before anything
  else, since its merge base: uncommitted and untracked files pick no stage, and the merge
  base is the `KIT_TEST_BASE` the stages get.
- `--all` runs every stage. `--rerun-failed` runs the stages that failed or were skipped in the
  project's runs and have not passed since, kept in `<state>/test/<root hash>.json` (the hash
  of the project root, as `kit dev` names its files, so a sub-project keeps its own): each
  run records the stages it ran, also when an error or a signal cuts it short, with the stage
  it cut short as failed, and keeps the earlier record of the others. A stage whose newest
  failure was a run on targets reruns on those targets, through its `targets` command, unless
  another stage of the rerun needs it, which makes it run fully as under `--stage`; once a pass
  on targets covers them, it reruns fully.
  `--profile P` keeps the stages of profile P; alone it means `--all --profile P`, and a profile
  no stage has exits 2.
  A run needs one of the four, `--stage`, `--unaffected`, `--plan` or `--list`, or exits 2.
- `--list` (read-only) reads `kit.toml` only, runs nothing (not even `plan` commands), touches
  neither git nor state files and lists every configured stage in run order, `manual = true`
  stages included; with `--profile P`, only the stages of profile P (exits 2 when none matches).
  Each line prints `NAME: COMMAND` followed by any non-default settings (`manual`, `profiles`,
  `needs`, `paths`, `targets`, `reuse`, `lock`, `home`, `weight`, `timeout`). With `--json`,
  prints `stages` with `name`, `command`, `paths` (null when unset), `profiles`, `needs`,
  `manual`, `targets`, `plan`, `weight`, `timeout`, `home`, `lock` and `reuse`. Conflicts with
  every run flag except `--profile`, `--project`, `--json` and `--field`.
- `--plan` runs no stage: it runs only the `plan` commands of the stages a run would run
  (above), which must write nothing. It uploads nothing with `--on`, makes no run folder,
  records nothing and stops no orphaned group; alone it means `--changed`, and it takes the
  other picks and `--force` as a run does. It prints the files changed since the base, their
  count and top folders (`14 files changed since origin/main (merge base a1b2c3d4e5f6): api/
  9, docs/ 4, kit.toml`; without `--changed` those since origin's default branch, where git
  tells them), then a line per stage of kit.toml, manual ones too:

  ```
  unit: runs; matches api/export.py, api/users.py, tests/unit/test_export.py and 6 more; usually 41 s; failed at 13:50 on this code (log …); takes targets: pytest -x {targets}
    tests/unit/test_export.py: 12
    tests/unit/test_users.py: 31
  build: reuses its pass; needed by e2e; usually 63 s; passed at 14:02 on this code (log …)
  docs: skipped; no file under its paths changed; no history; never ran on this code
  ```

  What a run would do: `runs`, `reuses its pass`, `carries its pass`, `skipped`, or `blocked`
  with `--on` for a stage the host cannot run (`{port} cannot be reserved on ALIAS, so a run
  exits 2`), and then every other stage a run would run, reuse or carry is `blocked` too (`e2e is
  blocked, so a run exits 2 before any stage starts`) and no plan command runs; and why, where the matches don't say it: `any change picks it`, `needed by e2e`,
  `manual: …`, `not in profile P`, `no file under its paths changed` (`no file changed` for a
  stage without `paths`), `paths = []: only --all runs it`, `tied by needs to a stage that
  runs` or `--force` for a stage with a pass that runs anyway. Then the
  first 3 changed files its paths match, kit.toml included, and how many more; its usual
  duration, the median of its last 10 full passes that ran on this machine (with `--on`, on that
  host), or `no history`; its state on this code from its newest result with its definition
  (as reuse finds it, plus a newer targeted pass with `--enough` superseding an earlier failure
  from another code): `passed … on this code`, a pass that carries (`passed on 3f2a1c9 at …;
  nothing under its paths changed since`), a pass on targets worded as a
  run words it (`tests/a.py passed at …`, with `; enough: REASON` when accepted), `failed`, on
  this code or on older code, `never
  ran on this code`, or `code unknown` when git cannot write the code; and its `targets`
  form. Under a stage a run would run come the lines of its `plan` command. With `--json`:
  `base`, `merge_base`, `files` (null without a change list), `folders` (`folder`, `files`),
  and per stage `name`, `action` (`runs`, `reused`, `carried`, `skipped`, `blocked`), `why`, `matched`,
  `matches`, `usual_seconds`, `state` (`passed`, `carried`, `failed`, `never`, `unknown`),
  `on_this_code`, `time` (UTC), `head` and `log` of that result, `passed_targets` for a pass on
  targets, `reason` for an accepted `--enough` pass, `targets` and `plan`.
- A stage that passed on the same code does not run: kit prints `unit passed at 14:02 on this
  code (log …)`, with the date when it was not today, and the stage counts as passed, `reused`
  in `--json` and the summary (`3 ok (2 reused), 0 failed`). The same code is the worktree's
  content as git would commit it, HEAD with every staged, unstaged and untracked file git does
  not ignore (the git tree `git add -A` would write, built in a copy of the index, so the real
  index stays as it is), together with the stage's definition: its `command`, `paths`, `env`,
  `home`, `lock`, `needs` and `targets`. Another worktree with the same content shares the pass,
  unless the stage sets `reuse = "worktree"` (below). A pass
  also carries to newer code when nothing the stage's `paths` match changed since and its
  definition is the same, so a docs fix after a backend run leaves the backend alone: `unit
  passed on 3f2a1c9 at 14:02; nothing under its paths changed since (log …)`, `carried` in
  `--json`. A stage without `paths`, or with `paths = []`, never carries. kit takes the newest
  result of the stage with that definition, on this code or on code it carries from, among the
  runs this machine recorded (with `--on`, those on that host): when it failed, or there is
  none, the stage runs. A stage stands on a pass only when every stage it needs and every stage
  that needs it does too: a stage that a stage which runs needs runs too, since it may make what
  that one uses, and a stage that needs one which runs runs after it, skipped when it fails.
  When git cannot write the code, as with an untracked file it cannot read, kit prints
  `kit: warning: git add -A: …; the run counts as one on a dirty tree and no stage is reused`,
  every stage runs and the run is recorded as dirty. With `--on` the code is HEAD's tree, the
  one uploaded, and local changes are not read. When no stage runs, kit makes no run folder, and with `--on` uploads nothing.
  The key leaves out the machine's tools, such as a new node or Rust, the environment and
  `KIT_TEST_BASE`: `--force` runs every picked stage itself, neither reusing an earlier pass nor
  waiting on another in-flight run. The log a reused pass names goes when its
  run folder is pruned.
- `reuse = "worktree"` keeps a stage's passes, carries and parallel-run waits inside the
  worktree that ran it, for stages whose effect is state in the worktree (such as installing
  dependencies). Another worktree on the same code runs the stage itself without reusing or
  waiting on the first worktree's run; on `--on`, where every upload is a fresh temporary
  directory, the stage never reuses or shares a wait either. It is not part of the stage's
  definition; any other value exits 2.
- When another kit runs the same stage on the same code, in this worktree or another (in this
  worktree alone for `reuse = "worktree"`), kit without `--force`
  prints `kit: unit: another kit test runs it on this code; waiting for its result`, waits for
  it within the stage's timeout, before its slots, and reports its result: a pass as `reused`,
  a failure as `FAILED` with that run's log. A run that gave no result of the code (cut short
  by a signal or an error in kit, or `not run`, as with busy slots) leaves the stage to this
  one, which gets what is left of the timeout after its wait. With less than 1 s or 5% of the
  timeout left it does not start the stage, and when the stage runs out of that remainder
  after a wait of at least 5% of the timeout it is cut by the wait: both are `not run`, which
  says nothing of the code and is not handed to runs still waiting, and so is a wait that runs
  out. A timeout after a shorter wait is a failure, as in any run. The runs meet in `<state>/test/turns/`, a
  lock and a small result file per stage and code; files older than a week go, a lock only
  when no run holds it.
- `--jobs N` runs up to N stages at once, 1 by default. A stage starts when a job is free and
  the stages it needs have passed, the first such in run order; it still waits for its weight
  of test slots, so the slots bound the run as they bound runs in other worktrees. Lines print
  as stages end; the summary and `--json` keep the run order.
- A stage that usually takes 30 s or more, by the median `--plan` shows, prints `e2e starts,
  usually 11 min` as it starts. A stage with `targets` that already ran fully with its current
  definition on this branch, on a commit since the merge base (`--changed`'s, else the one
  with origin's default branch), in any of the repository's recorded runs of the project, adds
  `e2e ran fully 3 times on this branch since 13:10; to check a fix, pass its targets: kit test
  --stage e2e --target T`, or `once on this branch, at 13:10`. Runs on targets count for
  neither. Both print once the stage starts, after a wait for another kit test, so a stage
  that takes that run's result prints neither; neither prints with `--json`.
- `--stage NAME`, repeated for more, runs the named stages, manual ones too, with the stages
  they need, which run fully, a named stage another named stage needs too; a name kit.toml
  lacks exits 2. With `--target T`, repeated for more, each named stage runs its `targets`
  command with the targets in it. Their order means nothing to kit: it sorts them and drops
  repeats as it reads the flags, and that one list goes to the command, the record, the reuse,
  the wait on another kit, `--plan` and the Checks section. `--target` on a named stage that
  runs on them without `targets` exits 2 with the command to type. When other named stages that
  are not needed by another named stage have `targets`, a first line keeps the targets and
  `--enough` for them and drops the stages without (and stages pulled in by `needs`, so no need
  runs twice), and a second runs the stages without whole, without `--target` and `--enough`;
  otherwise that second call alone, "run the whole stage" or "stages". A run on targets takes the slots, port, env, HOME,
  lock, log, output and timeout of a full run, prints `unit ok 3.1s LOG  on tests/a.py`, and
  is recorded with its targets as `targeted` when it passed, `failed` when not. A full pass on
  this code, or one that carries to it, stands for it, and so does a pass on the same targets
  on this code: `unit tests/a.py passed at 14:02 on this code`. A pass on targets stands for
  no full run, does not take the stage off `--rerun-failed`'s list (a failure on targets puts
  it there with them, see `--rerun-failed`) and is left out of the usual
  duration; a failure on targets makes the next full run run. `--plan --stage NAME --target T`
  plans that run.
- Two decisions let `kit pr merge` take a stage as checked without a full run, recorded on the
  current code (the same code as above) and shown in the PR's Checks section (see `kit pr`):
  - `--enough "REASON"`, with `--target`: once the targets pass, the stage counts as checked on
    this code: `backend ok 3.1s LOG  on tests/test_export.py; enough: only the export serializer
    changed`. A failure records no decision.
  - `kit test --unaffected NAME --reason "REASON"`, repeated for more stages with one reason,
    runs nothing and records that the stage needs no run on this code: `docs unaffected on this
    code: Rust comments only`. It needs git and a code git can write; it takes no other flag
    but `--project` and `--json`. When a failure of the stage stands, from any machine, `--on`
    hosts included, on this code with no full pass after it, or, for a stage the merge requires
    and with no full pass on this code, on code that carries to it, kit warns that the merge
    counts it over the decision: `kit: warning: docs: failed at 14:02 on this code (box); …`.

  A decision carries to newer code as a pass does: while nothing its stage's `paths` match
  changes and kit.toml stays the same; a stage without `paths` never carries one. It counts
  only for `kit pr merge` and `--checks`: `kit test` still runs the full stage, while `--plan`
  shows an accepted targeted pass with its reason. The merge weighs a stage's records in time
  order, those on this code first: a failure there undoes the passes and decisions before it, a
  full pass counts and clears it, a decision counts while no failure stands on this code since
  the last full pass. An `error`, kit's own, says nothing of the code, on this code or older,
  and the merge leaves it out. A record carried from older code never overrides a full pass on
  this code; a carried failure with no full pass on this code after it still stands over
  `--unaffected` (and over a decision that ran before it), while a newer targeted pass with
  `--enough` on newer code supersedes an earlier carried failure (and carries cleanly to later
  commits too). Without a pass, failure or decision on this code, the carried ones decide by
  the same rule.
- The flow for a change: `kit test --plan` shows the touched stages, what each costs and takes.
  For each touched stage decide: targets that cover the change, a full run, or `--unaffected`
  with a reason. While fixing, rerun only the targets that failed (`--stage NAME --target T`),
  not the whole stage. On the final commit give each touched stage its pass or decision:
  `--stage NAME --target T --enough "WHY"`, `--unaffected NAME --reason "WHY"`, or
  `--changed` for the rest, which reuses or carries the passes it has. Then `kit pr open
  --checks` and `kit pr merge`. A full run is for a change judged broad, or for a project rule
  that asks for one, such as before a deploy.
- A failure starts no new stage: the running ones finish, and the stages not started print
  `skipped`, with `needs X` when a stage X they need failed; `--keep-going` runs them. After an
  error in kit itself, not a stage's failure, no new stage starts either: the running ones
  finish, and kit exits 1 with the error.
- Each stage runs in its own process group with its output in `test/<run>/<stage>.log` in
  kit's output directory, or under `--out DIR`, where `<run>` is the local time, with `-N`
  when a run of that name exists. When that
  directory is `$CLAUDE_JOB_DIR/tmp/kit/` or the system temporary directory, which other
  projects and worktrees share, the runs go in `test/<project>-<root hash>/` instead; run
  folders an older kit left directly in `test/` there are not pruned, so remove them by hand.
  The log ends
  with `kit: exit N after S s`, or `timed out` or `interrupted` in place of `exit N`, where S
  counts up to the exit, the timeout or the signal; a stage whose slots stayed busy ends it
  with that, and reports the seconds it waited. When the stage's shell exits, kit kills what it
  left running in its group.
- Each run removes the oldest run directories of its folder, or of `--out DIR`, beyond the newest
  `KIT_TEST_KEEP`, 20 by default; a value that is not a positive number exits 2. Run
  directories are the names kit gives them, `YYYYMMDD-HHMMSS[-N]`, ordered by when the
  directory was last modified (made, or a stage's log created in it), then by name, so a clock
  that went back or a directory named in the future does not make the newest runs look old, that
  hold nothing but `.log` files; other files and directories there stay. The current run's directory stays, and so does one
  that another run still holds, by a shared flock on the directory for the length of the run.
  A run makes and locks its directory, and prunes, under the exclusive flock `.kit-dirs.lock`
  in the folder, so no prune takes a run's directory before its run holds it. It waits for
  that flock up to 60 s, printing `kit: waiting for another kit test's run
  folders`, and exits 1 naming the file when the time runs out. A kit built before #77 holds no such locks and its running runs can be
  pruned, so update kit on every machine that writes to the folder.
- While a stage runs, its group has the pidfile
  `<state>/pids/test-<root hash>-<kit pid>-<stage>.json`. When kit itself is killed with a
  signal it cannot catch, such as SIGKILL, the next `kit test` in the project, also one that
  finds nothing to run, stops the groups whose kit is gone, as `kit dev stop` does, and prints
  a line for each.
- A stage takes `weight` of the machine's test slots, flocks on `<state>/slots/test-N.lock`,
  all at once. Waiters poll, so they get no fixed order, but one that waits for several slots
  is not overtaken by stages that need fewer. There are `KIT_TEST_SLOTS` slots, by default half
  the cores and at least 2; a heavier stage takes them all. A `KIT_TEST_SLOTS` that is not a
  positive number exits 2.
- `lock = "project"` lets one such stage run at a time across the repository's worktrees, for
  suites whose containers or databases have fixed names (box's `suite.sh` lock). The stage
  takes the project's test lock, shared by every worktree of the repository (or by the root
  alone without git), before its test slots and waits for it like the slots, both within its
  timeout. Its processes inherit the lock, so it lasts until they have all ended, also after
  kit was killed with SIGKILL. A run starts its `lock = "project"` stages one at a time, and a
  lock that stayed busy ends the stage as busy slots do, naming the lock. Any other value
  exits 2.
- `--timeout S` bounds a stage's wait for slots and then its run. An explicit `--timeout` wins
  over a stage's `timeout`; without it the stage's `timeout` holds, else 600. A stage that
  runs out of time fails: its group gets SIGINT, as a Ctrl-C would send, SIGTERM at 3 s and
  SIGKILL at 5 s, so a cleanup has to fit in those 3 s or handle SIGTERM too. In that window bash, the Mac's sh, may start the stage's next command when a
  child ends after cleaning up on SIGINT. On Ctrl-C, SIGTERM or SIGHUP kit ends every running
  stage's group the same way and exits with 128 + the signal; a signal during that grace,
  between stages or while a stage waits for its slots ends the run too, and no further stage
  starts. A timeout too large for the clock exits with 2 before anything starts, as it does in
  `kit shot` and `kit probe`.
- `--on ALIAS` runs the stages on another host, an `~/.ssh/config` alias or `USER@HOST`. kit
  streams a git pack into a new repository `${TMPDIR:-/tmp}/kit-test-XXXXXX/tree` there and
  checks HEAD out in it, all within `--timeout` (an upload whose ssh was refused before the
  login is tried once more, docs/commands/ssh.md, "A refused connection"), prints `uploaded HEAD <sha12> to
  ALIAS:<folder>`, and runs each stage over its own ssh in the project's folder of that tree,
  its output in the local log. Output of the host's shell startup files lands in the logs too
  and does not disturb the upload. Uncommitted and untracked changes stay here: before
  anything else, with `--plan` and an empty diff too, kit warns `uncommitted changes stay
  here: commit them to test them on ALIAS` on stderr. The repository
  is a shallow copy at the real HEAD SHA, on HEAD's branch (detached when HEAD is), with
  origin's URL unless it holds a password, or a login in a URL with a scheme other than ssh,
  which may be a token. It holds HEAD and, for `--base` and origin's default branch, whichever
  resolve and also without `--changed`, their ref (`origin/main`, and `origin/HEAD` when the
  local one points there), their merge bases with HEAD (every best one, as a criss-cross
  history has several) and every commit since that descends from them on both sides, each
  with its whole tree; a history merged in that does not descend from
  the merge base, an unrelated one or a branch forked before it, ships only the commits where
  it joins. `.git/shallow` cuts the history below the merge bases, at those joins and where a
  local shallow clone ends. So `git diff origin/main...HEAD`, `git log` down to the merge
  base, `git rev-parse HEAD` and `KIT_TEST_BASE` work there. The pack is about HEAD's tree plus what both
  sides changed since the merge base: for acme-dashboard 315 MB, where `git archive` was 365 MB;
  a branch far behind origin's default branch also ships what the default branch changed since.
  The host's git checks HEAD out, with its own filters, so `export-ignore` and `export-subst` do
  not apply and LFS files need git-lfs there. Each stage runs in a session of its own, so the
  host needs util-linux's `setsid -w` and `flock -w` (busybox's lack `-w`) and procps' `pkill`
  and `pgrep`; the upload checks for `pkill`, `pgrep`, `setsid -w` and `git` and exits 3 naming
  the one missing. When the stage's shell exits, what it left anywhere in its session, also in a
  process group of its own, gets SIGTERM, and SIGKILL if it is still there a second later; then
  the shell writes the stage's status next to its pidfile. The stage's status is the shell's: a
  stage killed by a signal reads `exit 137` and the like. After an ssh exit of 255, a dropped
  connection, kit asks the host once: a status written there is the stage's result, and no
  pidfile and no status mean it never started. Otherwise, and on a timeout or a signal, a second
  ssh sends the whole session SIGINT, SIGTERM at 3 s and SIGKILL at 5 s, each while something of
  it is left, and the stage's shell leaves that to it. When the session wrote no pidfile within
  15 s, or that ssh or its pkill fails, kit warns that the stage may still run and leaves the
  folder on the host with a warning naming it. Remote stages take no test slots here; `--jobs`
  still bounds them. `home = "temp"` makes `home-NAME` in the folder, with `XDG_CACHE_HOME` and
  `XDG_STATE_HOME` from the host's environment or its real HOME. `lock = "project"` runs the
  stage under `flock -w TIMEOUT` on `${TMPDIR:-/tmp}/kit-test-<hash>.lock` on the host, and a
  lock that stays busy fails it with flock's exit 1. A picked stage with `{port}`, `--on`
  outside git, a HEAD with no commit yet and an ALIAS ssh would read as an option exit 2; no
  ssh exits 3. After the run kit removes the folder with `rm -rf`, only a path that is
  absolute and ends in a `kit-test-` folder; a kit killed with SIGKILL leaves the folder and its running stages on the host. The
  run's record names ALIAS as its `machine`, with the tree `clean`.
- Under a failed stage's line kit prints the first 10 errors of its log, found by the
  patterns of `kit run`, as `  LINE: text`, each with the `-->` location that follows it as a
  line of its own that the 10 do not count, each line cut to 200 characters. Style findings
  take only the room the others leave. kit reads at most the first 200,000 lines and the
  location after them, and stops once 10 errors other than style findings are listed, or
  after 10,000 style findings past theirs, in either case after the line that decides a
  finding other than a style one still open there. A last line names the errors past the
  10: `  [N more error lines in LOG]` when kit read the whole log, `  [N more error lines up
  to line M of LOG, not checked past it]` when it stopped before the end, also on a full
  list with errors past it, and `  [not checked for errors past line M of LOG]` when it
  stopped at line 200,000 or on the style findings with none past the 10. There is no last
  line when kit listed every error it checked and stopped on a full list or at the end of
  the log. A stage that timed out prints them too; a log kit cannot read prints none.
- `--json` prints the run directory (null when no stage ran) and per stage `name`, `status`
  (`ok`, `reused`, `carried`, `failed`, `skipped`, and `unaffected` from `--unaffected`, its
  reason in `note`), `seconds`, `log` (for a reused or carried stage the log of the pass it
  stands on), `note`, for a run on targets `targets`, and for a failed stage with error lines
  `errors` (`line`, `text`), `more_errors` when it counted more and `scanned_to`, the last
  line checked, when it stopped early.
- In git, each run that ran a stage, and a `--changed` run that matched none, adds a JSON line
  to `<state>/test/runs-<hash>.jsonl`, keyed by the repository's common git directory, so
  every worktree on the machine writes to one file, under a flock: `time` (UTC), `machine`,
  `project` (the sub-project's folder below the worktree root, empty at the top), `worktree`
  (hash of the worktree's canonical root for local runs, omitted for `--on`), the full
  `head` SHA (the commit HEAD moved to while the stages ran when that commit left the code as
  it was, as when the tested files are committed during the run, so `kit pr merge` and
  `--plan` count the run for it), `tree` (`clean`, or
  `dirty` with the start of `code`, or
  `dirty, changed during the run` when the files changed while the stages ran, or when git
  could not hash the tree after them, unless it could not before them either and HEAD did not
  move), `code`
  (the git tree of the same code, above; left out for a tree that changed during the run), the
  `selection` (`pick`: `changed`, `all`, `rerun-failed`, `stage` or `unaffected`, `profile`,
  `base`), `required` (the
  stages `--all` runs by the kit.toml of the run, or when every stage is manual those of the
  run's `--profile`, with the stages they need, before `--changed` or `--rerun-failed` narrows
  them: what `kit pr merge` checks), `rules` (each required stage's `paths`, null without
  them, and `needs`, so `kit pr merge` asks only for the stages the PR's files pick) and per
  picked stage `name`, `status`, `seconds`, `def` (a hash of its definition), `log` and, for a
  reused or carried pass, recorded as `ok`, `via` (`kind`, and the `time`, `head`, `log` and
  `targets` of the pass it stands on); for a run on targets `targets`, and for a decision
  `reason`. A pass on targets is `targeted`, a stage `--unaffected` names `unaffected`.
  The status is `ok`, `failed` or `skipped` as printed, except that a stage a signal cut short
  is `interrupted` and one whose slots stayed busy or that did not start before the run ended
  is `not run`, neither of which counts as a result of the code; one an error in kit cut short
  is `error`, which says nothing of the code either: the merge leaves it out, and the Checks
  section notes it for a rerun. A
  stage belongs to its `project`: `lint` in `web` and `lint` in `api` are two stages, and a
  merge needs the required stages of every project that ran on the SHA that the PR's files
  pick, with what they need (see `kit pr`). Past 1 MiB the next run drops the file's older
  half. A failure to write it is a warning. `kit pr open --checks`,
  `kit pr update --checks` and `kit pr merge` read it.
