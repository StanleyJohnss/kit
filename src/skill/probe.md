# kit probe

- `kit probe URL|FILE [--width 360,390,768,1024,1440] [--height H] [--mobile] [--select CSS --style P,...] [--contrast CSS] [--ax | --ax-root CSS] [--cls] [--serve] [--crops]`: overflow, clipped text, wrapping buttons, ellipses and orphan words, with `--crops` a small image of each finding; text contrast, the accessibility tree and layout shift on request; exits 1 on problems.
- `--wait-for CSS`, `--wait-js EXPR` and `--settle MS` on `kit shot` and `kit probe`: wait for an element, an expression or quiet time after the fonts.
- `--clock 2026-09-14[T12:00Z]`, `--timezone Europe/Moscow`, `--locale de-DE` and `--reduced-motion` on `kit shot`, `kit probe` and `kit site check`: a fixed `Date`, time zone, locale and reduced motion instead of a patching script; `[page]` keys set them per project, `=false` turns them off.
- `--engine chromium,webkit` on `kit shot`, `kit probe` and `kit site check`: the page in Playwright's WebKit too (files end in `-webkit`) for Safari layout and CSS, not codecs, fonts, safe areas or Low Power Mode; `pinch`, `probe --ax` and `--cls` are Chromium only.
