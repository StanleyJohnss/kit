# kit site

- `kit site check [localhost:PORT | URL | --serve] [--width W,...] [--page PATH]... [--max-pages N] [--live https://SITE [--resolve HOST:IP] [--cacert PEM] [--header 'NAME: VALUE']]`: every page at `[site] widths` for status, errors, overflow, dashes, forbidden words, duplicates, anchors, axe and the project's `[site] script`; `--live` checks redirects, TLS, robots.txt, the sitemap, noindex and Open Graph images.
- `--jobs N` on `kit site check`: views (page × width) at once, each a tab under a browser slot (default 4, 1 with `[page] setup`); the output is that of `--jobs 1`. With `--json` each page has `timings` per width and engine in ms.
- `kit site status URL... [--expect 200,410] [--resolve HOST:IP] [--method GET|HEAD] [--cacert PEM] [--header 'NAME: VALUE']`: final status after redirects, time, certificate and IP of each URL, instead of a `curl` loop.
- `--clock 2026-09-14[T12:00Z]`, `--timezone Europe/Moscow`, `--locale de-DE` and `--reduced-motion` on `kit shot`, `kit probe` and `kit site check`: a fixed `Date`, time zone, locale and reduced motion instead of a patching script; `[page]` keys set them per project, `=false` turns them off.
- `--engine chromium,webkit` on `kit shot`, `kit probe` and `kit site check`: the page in Playwright's WebKit too (files end in `-webkit`) for Safari layout and CSS, not codecs, fonts, safe areas or Low Power Mode; `pinch`, `probe --ax` and `--cls` are Chromium only.
- `kit site` takes no steps file: scenarios run through `kit shot URL --steps FILE.toml` (`kit skill steps`).
