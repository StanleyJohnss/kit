# kit test

- `kit test --changed [--base REF] | --all | --rerun-failed | --profile P [--jobs N] [--keep-going] [--on ALIAS]`: the `[test.NAME]` stages the change touches, one line and a log per stage, with `--on` on a host in a temporary git copy of HEAD; runs are recorded per commit for `kit pr open --checks` and `kit pr merge`.
