# kit pr

Gitea commands go through tea, with the repository from origin and no `--login` or `--repo` flag; tea's login is `[gitea] login` of the machine settings (`~/.config/kit/config.toml`), else tea's default.

- `kit pr open --body-file F [--base main] [--title T] [--checks] [--template]`: pushes the branch and opens its PR, or updates the open one; prints number, URL and head SHA; `--checks` puts the `kit test` results on HEAD into its "## Checks".
- `kit pr update N --title T | --body-file F [--template] | --replace OLD NEW | --old-file OLD --new-file NEW | --base B | --checks | --from-base`: edits guarded by `content_version`; `--from-base` merges the base into the branch on the server, leaving an unchecked head.
- `--old-file OLD --new-file NEW` replaces the one occurrence of OLD's text in the body with NEW's text, as `--replace OLD NEW` does, for text too long or too multi-line for an argument; the files lose all their trailing newlines, as `$(cat FILE)` does, and a body kept with CRLF line endings still matches; it excludes `--replace` and `--body-file`, and each file needs the other. A blank `--body-file` exits 2.
- `kit pr show [N] [--body] [--comments] [--section HEADING]... [--max-bytes N]`: open or merged, mergeable or the conflicting files, head and base SHAs, URL; without N the current branch's PR; `--section` prints only those sections of the description (implies `--body`) and `--max-bytes` limits the text as in `kit issue show`. On an issue it prints `#N is an issue:` and the issue as `kit issue show N` does. `--field body`, `--field head.sha`, `--field number` print one field as text (a body as Markdown), with no `--json | python3`.
- `kit pr ls [--state open|closed|all] [--limit N]`: PRs, newest first; `--limit N` keeps the newest N.
- `kit pr comment N --body TEXT | --body-file F [--edit ID]`: a PR comment, or your comment ID rewritten.
- `kit pr close N [--body TEXT | --comment F]`: closes a PR unmerged.
- `kit pr merge N --head FULLSHA [--wait] [--update]`: FULLSHA is the 40-character head your own checks ran on, never one read back from the server; it refuses (exit 1) unless each `--all` stage the diff needs has, on its code, a pass, a targeted pass with `--enough`, or `--unaffected`, and names the `kit test` command that settles each one missing; it only warns in a repository without stages. A pass on the head's code from another commit or a dirty tree counts (`- unit ok, reused from 3f2a1c9, …`), and so does a pass carried from older code with the same kit.toml where nothing under the stage's paths changed (`- unit ok, carried from 3f2a1c9, …`), so a docs fix on a tested commit needs no new run for stages whose paths it misses; `kit pr open --checks` lists them the same way.
- `kit pr merge --wait` or `--update` on a PR with a real conflict exits 1 at once, naming the files: run `kit task sync NAME` in the task's worktree, resolve, push, check, merge again. A draft (WIP title) PR exits 1 at once, before any update. A PR someone else merged at FULLSHA while it waited counts as merged (exit 0).

Mistakes:

- `kit pr list`, `pr view`, `pr create` and `pr edit` work as hidden names; type `pr ls`, `pr show`, `pr open`, `pr update`. `kit pr list 2>/dev/null | grep X` hides every error: use `kit pr ls --limit 5`.
- A body built with `$(cat old.txt)` in a script: use `kit pr update N --old-file old.txt --new-file new.txt`.
