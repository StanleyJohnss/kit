# kit pr

Gitea commands go through tea, with the repository from origin and no `--login` or `--repo` flag.

- `kit pr open --body-file F [--base main] [--title T] [--checks] [--template]`: pushes the branch and opens its PR, or updates the open one; prints number, URL and head SHA; `--checks` puts the `kit test` results on HEAD into its "## Checks".
- `kit pr update N --title T | --body-file F [--template] | --replace OLD NEW | --base B | --checks | --from-base`: edits guarded by `content_version`; `--from-base` merges the base into the branch on the server, leaving an unchecked head.
- `kit pr show [N] [--body] [--comments]`: open or merged, mergeable or the conflicting files, head and base SHAs, URL; without N the current branch's PR.
- `kit pr ls [--state open|closed|all]`: PRs, newest first.
- `kit pr comment N --body TEXT | --body-file F [--edit ID]`: a PR comment, or your comment ID rewritten.
- `kit pr close N [--body TEXT | --comment F]`: closes a PR unmerged.
- `kit pr merge N --head FULLSHA [--wait] [--update]`: FULLSHA is the 40-character head your own checks ran on, never one read back from the server; it warns, but merges, unless `kit test` runs on it passed the `--all` stages the diff needs. A pass on the head's code from another commit or a dirty tree counts (`- unit ok, reused from 3f2a1c9, …`), and so does a pass carried from older code with the same kit.toml where nothing under the stage's paths changed (`- unit ok, carried from 3f2a1c9, …`), so a docs fix on a tested commit needs no new run for stages whose paths it misses; `kit pr open --checks` lists them the same way.
