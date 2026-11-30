# Copy rules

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
  Gitea only, the version) go into one short block at the end.
- **Address:** the reader is "you", their agent is "your agent", the project is "kit" in
  lower case and never "we".
- **Headline:** "One command where your coding agent used to write a script". The banner
  carries the slogan "Fewer commands. Fewer tokens. Fewer wrong results."
- **Banner:** assets/banner.png is rendered from assets/banner.html. To change it, edit the
  HTML, delete the PNG and run
  `kit render assets/banner.html --width 1600 --height 480 --dpr 2 --out assets/banner.png`.
