# kit test

- `kit test --changed [--base REF] | --all | --rerun-failed | --profile P [--jobs N] [--keep-going] [--force] [--on ALIAS]`: the `[test.NAME]` stages the change touches, one line and a log per stage, with `--on` on a host in a temporary git copy of HEAD; runs are recorded per commit for `kit pr open --checks` and `kit pr merge`.
- A stage that passed on the same code (the worktree's content as git would commit it, plus the stage's definition in kit.toml) does not run again: `unit passed at 14:02 on this code (log …)`, `reused` in `--json`. A failed stage always runs, and so do the stages it needs and those that need it.
- A pass carries to newer code when nothing the stage's `paths` match changed and its definition is the same: `unit passed on 3f2a1c9 at 14:02; nothing under its paths changed since`, `carried` in `--json`. A stage without `paths` never carries.
- `--force` runs every picked stage even where a pass stands for it: after a tool upgrade (node, Rust) or for a flaky suite, since the key leaves out the machine's tools.
- A second `kit test` of the same stage on the same code, from another agent or worktree, waits for the first within `--timeout` and reports its result.
- Mistake: `until ! pgrep -f 'kit test --changed'; do sleep 15; done` before your own run: just run `kit test --changed`, which waits for a parallel run of the same stages and reuses its result.
- Mistake: avoiding a rerun of `kit test` to see whether it still passes, or after a docs-only edit: a rerun on the same or an unaffected code costs nothing, so run it instead of guessing, and add `--force` only when the tools changed.
