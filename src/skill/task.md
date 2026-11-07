# kit task

- `kit task start NAME [--from REF] [--sparse PATTERN]`: the worktree `.claude/worktrees/NAME` on a new branch from origin's default branch, or REF, with `[task]` bootstrap.
- `kit task sync [NAME]`: merges origin's default branch into the task's branch; `kit task sync --check [BRANCH...] [--onto REF]` only says whether each merges cleanly, instead of `git merge-tree`.
- `kit task candidate [NAME] [--onto REF]`: HEAD merged with origin's default branch, or REF, in a detached worktree, to test what the PR would merge.
- `kit task land NAME [--drop]`: after the PR merged, from outside the worktree, deletes the branches, the worktree and `runtime/NAME/` where safe; `kept` lines say why not. `--drop` closes the PR and deletes the work unmerged, only when the owner chose that.
