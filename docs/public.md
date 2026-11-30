# The public copy

kit is developed in the maintainer's own Gitea. `github.com/StanleyJohnss/kit` is a published
copy of its `main`, and this page holds the rules that keep the copy clean and its texts
consistent.

## Publishing

The maintainer's `kit-publish` script rebuilds the whole history for GitHub: every commit gets
the GitHub account's no-reply address and UTC time, and every private name in file contents
and commit messages is replaced by a neutral one from a table kept outside this repository.
The rewrite gives the same commit ids on every run, so a publication only adds new commits.
`kit-publish` builds and verifies the copy; `kit-publish --push` also pushes it, and the owner
decides when.

On GitHub `.github/workflows/ci.yml` checks each published head: formatting, lints and tests
on the Rust version the file names. The folder `.gitea/workflows` holds no workflow and has to
stay: without it Gitea reads the GitHub workflow and queues jobs that no runner takes.

What this asks of everyone who commits here:

- Keep private details out of files, commit messages and PR titles, which become merge commit
  messages: the maintainer's other projects, hosts and addresses, home directories, account
  names, and the ids of real sessions and jobs. Everything committed is published.
- An example that needs such a detail uses a neutral one: a project named `acme` or `folio`,
  the host `gitea.example.com`, the repository `owner/toolkit`, the path `/Users/me`.
- When `kit-publish` reports text left in the history, or a tree that differs from Gitea's,
  a row goes into its table and the same replacement into the tree here, in that order of
  merging: the copy must come out with the tree of `main`.
- Never push this repository's history to GitHub directly, and never force-push there.

## Copy rules

These rules cover the text an outside reader sees: README.md, docs/install.md and the
repository description.

- **Reader of the README:** a developer who already works with coding agents (Claude Code,
  Codex) and watches their limits or token bill. They give the page half a minute to decide
  whether to install kit.
- **Reader of docs/install.md:** the coding agent that does the install. It reads every word
  and follows it literally, so it gets exact commands, a check for each step and the places
  where it must stop and ask its user.
- **Language:** English.
- **Tone of the README** (owner's decision, 2026-11-30): selling. The savings in tokens and
  time come first. Paragraphs are one to three sentences. Claims are bold and in plain words,
  and each rests on a fact from the transcript study or the code: no invented numbers or
  guarantees, no emoji, no words such as "blazing" or "supercharge". The limits (platforms,
  Gitea only, the version) go into one short block at the end. The README does not say where
  kit is developed or that the repository is a copy (owner's decision, 2026-12-01).
- **Numbers:** the README's "Measured" section quotes docs/measured.md, which holds the adoption
  count and the A/B run with their method and what each does not show. A new number goes into
  docs/measured.md first.
- **Address:** the reader is "you", their agent is "your agent", the project is "kit" in
  lower case and never "we".
- **Headline:** "One command where your coding agent used to write a script". The banner
  carries the slogan "Fewer commands. Fewer tokens. Fewer wrong results."
- **Banner:** assets/banner.png is rendered from assets/banner.html. To change it, edit the
  HTML, delete the PNG and run
  `kit render assets/banner.html --width 1600 --height 480 --dpr 2 --out assets/banner.png`.
