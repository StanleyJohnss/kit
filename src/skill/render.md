# kit render

- `kit render TEMPLATE.html|.svg [--preset og|email|card|icons] [--param K=V]... [--batch JSON] [--selector CSS] [--width W] [--height H] [--dpr N] [--scheme light,dark] [--format png|png8|jpeg|webp[:Q]] [--max-kb KB] [--sizes 16,32,180] [--bg COLOR] [--pad RATIO]`: link previews, email images, cards and icon sets, the last three flags for icons.
- One line per file: path, width×height, size, warnings, and at a pixel ratio other than 1 the `<img width height>` to show it at. `--out FILE|DIR` sets the destination; `--timeout S` (30) covers the browser slot, the page and `window.ready`.
- A template is served from its repository on 127.0.0.1 with the parameters in the query string and in `window.KIT_PARAMS`; relative links work, `file://` links do not. kit waits for the network, fonts and `window.ready` (a promise, or a function called with the parameters), so a template that draws late sets `window.ready`.
- `--param K=V` repeats; `dark:K=V` sets it for the dark version only. `--scheme light,dark` writes the dark one as `NAME-dark`. `--batch JSON` takes an array of objects, each with `out` (file name without extension) and its parameters. `--selector CSS` captures that element instead of the viewport.
- Presets set sizes, schemes, format and limits: `og` 1200×630, `email`, `card`, `icons`. `--max-kb KB` exits 1 for a larger file (0 turns the preset's limit off). Icons: `--sizes` (16,32,180,1024 by default), `--bg` behind the mark, `--pad` the margin as a share of the side (under 0.5).
- `[page]` settings do not apply: a template is not a page of the project.

Invocations:

- `kit render design/og/og.html --preset og --param 'headline=Pricing for teams' --param image=../../public/art.webp`
- `kit render lockup.html --preset email --param name=AppDock --scheme light,dark`
- `kit render design/og/og.html --preset og --batch cards.json --out public/og`
- `kit render logo.svg --preset icons --sizes 16,32,180,512 --bg '#14161a' --pad 0.1`

Mistakes:

- A one-off Playwright script for an Open Graph image: pass the template and `--preset og`.
- A headline too long for the card with `window.ready` rejecting: shorten it, or have the template shrink the text.
- A template that links assets by absolute `file://` path loses them; link by relative path.
- Looking at the result unseen: read the PNG, or `kit img sheet` several.
