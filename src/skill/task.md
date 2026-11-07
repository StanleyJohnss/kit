# kit task

- `kit task start NAME [--from REF] [--sparse PATTERN]`: the worktree `.claude/worktrees/NAME` on a new branch from origin's default branch, or REF, with `[task]` bootstrap.
- `kit task sync [NAME]`: merges origin's default branch into the task's branch; `kit task sync --check [BRANCH...] [--onto REF]` only says whether each merges cleanly, instead of `git merge-tree`.
- `kit task candidate [NAME] [--onto REF]`: HEAD merged with origin's default branch, or REF, in a detached worktree, to test what the PR would merge.
- `kit task land NAME [--drop]`: after the PR merged, from outside the worktree, deletes the branches, the worktree and `runtime/NAME/` where safe; `kept` lines say why not. `--drop` closes the PR and deletes the work unmerged, only when the owner chose that.
- `kit task ls [--all]` (alias `list`): the task worktrees, a line each: name, branch, `+AHEAD -BEHIND` against origin's default branch, `clean` or `N uncommitted`, the last commit's UTC time and subject, the branch's PR (`#N open mergeable`, `merged`, `closed`, or `no PR`). `--all` adds the main checkout and other worktrees; a worktree whose folder is gone shows `stale`; `--json` prints the same, so filter with it instead of `grep`. Use it to see what each lane did and what is left, instead of `git -C .claude/worktrees/X log` or `status` loops.
