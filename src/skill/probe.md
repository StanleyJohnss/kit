# kit probe

- `kit probe URL|FILE [--width 360,390,768,1024,1440] [--height H] [--mobile] [--scheme light,dark] [--select CSS --style P,...] [--contrast [CSS]] [--ax | --ax-root CSS] [--cls] [--cookie-flags] [--serve] [--crops] [--steps FILE]`: overflow, clipped text, wrapping buttons, ellipses and orphan words, with `--crops` a small image of each finding; text contrast, the accessibility tree, layout shift and cookie security flags on request; exits 1 on problems.
- `--jobs N` on `kit shot` and `kit probe`: views (target × width × scheme) at once, each a tab under a browser slot (default 4, 1 with `[page] setup` or `--steps`); the output is that of `--jobs 1`. With `--json` each capture has `timings` in ms: `slot`, `load`, `quiet`, `settle`, `capture`, `encode`; a probe with `--steps` has only `capture`.
- `--wait-for CSS`, `--wait-js EXPR` and `--settle MS` on `kit shot` and `kit probe`: wait for an element, an expression or a fixed pause after the fonts; without `--settle` kit waits until animations end and the layout holds still for two frames, 400 ms at most, and `--settle 0` waits for nothing; content drawn later from a timer, on a canvas, in SVG or inside a shadow root or iframe needs `--settle MS` or `--wait-js`.
- `--clock 2026-09-14[T12:00Z]`, `--timezone Europe/Berlin`, `--locale de-DE` and `--reduced-motion` on `kit shot`, `kit probe` and `kit site check`: a fixed `Date`, time zone, locale and reduced motion instead of a patching script; `[page]` keys set them per project, `=false` turns them off.
- `--engine chromium,webkit` on `kit shot`, `kit probe` and `kit site check`: the page in Playwright's WebKit too (files end in `-webkit`) for Safari layout and CSS, not codecs, fonts, safe areas or Low Power Mode; `pinch`, `probe --ax` and `--cls` are Chromium only.
- `--auth FILE` on `kit shot`, `kit probe` and `kit site check`, in every mode: open the pages signed in, from a JSON object of cookie names and values (host cookies of the target's host), Playwright's storage state (cookies and localStorage) or a Netscape cookie file (`curl -c`); keep FILE where git ignores it (`runtime/`, the job's tmp), as kit exits 2 on one git would commit, and kit prints none of its values. Only the browser tabs get it, and only the cookies and localStorage of the browsed hosts and their site family, plus the Domain cookies of their parent domains the browser sends them (an SSO's): site check's HTTP requests and `--live` never do, and site check counts only 404, 410, 5xx and failures of links on those hosts. Every tab starts from the file, so a site that rotates refresh tokens needs a file whose access token is still valid.
- `--http-auth FILE` on `kit shot`, `kit probe` and `kit site check`: send HTTP Basic Auth from a single `user:password` line in a mode-0600 (or 0400) git-ignored file, only to the target origin (and http-to-https upgrade of the same host and port), never to foreign hosts or proxies, and never printed or journaled; works in Chromium and WebKit and combines with `--auth`. CSP `securitypolicyviolation` events print as warnings (`csp violation:` or `csp report-only:`).
- One line per finding, prefixed by the width: `390 overflow 31px: section.pricing +31`, `390 clipped: …`, `390 wraps: a.btn "Buy" on 2 lines`, `390 ellipsis: …`, `390 orphan: …`, `390 contrast: span.badge "Paid" 2.9:1, needs 4.5:1`; some lines (`target`, `tiny text`) are notes, and exit 1 means a problem. `--crops` appends each finding's PNG path, and `--out DIR` sets the crops' directory (`probe/` in kit's output directory).
- `--select CSS` (repeatable) measures the matching elements; `--style P,...` adds their computed styles (`font-size,padding`). `--contrast CSS` (repeatable) checks the text inside the matches against WCAG; `--contrast` alone checks all the page's text (`body`): before a flag, or before the target (a URL, `/path`, `./`, `../` or an existing file) when the call has no other target, including `--serve --contrast /pricing`. `--ax` prints the accessibility tree per width, `--ax-root CSS` only the part under the first match. `--cls` scrolls the page and prints the cumulative layout shift; above 0.1 is a problem. `--cookie-flags` lists cookies by name and security flags (`Secure`, `HttpOnly`, `SameSite`, `path`, `domain`, `host-only`), never values.
- `--width` is a comma list (default 360,390,768,1024,1440), `--height` 900, `--mobile` emulates a phone with touch. `--scheme light,dark` measures each width in each color scheme, its lines prefixed `390 dark`; `--scheme` alone is dark, and the default light. `--serve[=NAME]` measures a path on the worktree's dev server, `kit probe --serve /pricing`. `--timeout S` (30, in seconds: 1000 or more exits 2 with the call in seconds) covers the browser slot and each width's load.
- `--steps FILE` runs a `kit shot --steps` file at each width (routes with `body-file`, clicks, checks; no `shot` or `save-auth` steps) and measures the page its last stage leaves: `--contrast` and the layout checks on an app state that fixtures answer. A width a `viewport` step resized prints as `390 (measured 1024x800)`. The steps' lines print first; `--json` prints `{"steps": [...], "probes": [...]}`.
- `--settle MS` is a fixed pause after the fonts load instead of the wait for a still page (400 ms at most); `--wait-js 'window.ready'` waits for an app that renders late.

kit.toml:

- `[page]`: `consent`, `storage`, `cookies`, `clock`, `timezone`, `locale`, `reduced_motion`, `init`/`init_file` and `setup` apply to the page before its own scripts, as for `kit shot`. `[dev]` supplies `--serve`'s server.

Invocations:

- `kit probe http://localhost:4321/ --width 360,390 --crops`
- `kit probe /pricing --serve --contrast '.hero, .card' --cls`
- `kit probe page.html --select '.btn' --style font-size,padding,line-height`
- `kit probe URL --ax-root 'nav' --width 390`
- `kit probe URL --engine chromium,webkit --width 390`: Safari layout beside Chromium.
- `kit probe /app/ --serve --steps shots/app/empty.toml --contrast main`: the screen a `route` fixture answers.

Mistakes:

- A hand-written Playwright script that measures `scrollWidth`: `kit probe` already finds overflow, clipping and wraps at five widths.
- Reading findings from a full-size `kit shot` instead of `kit probe --crops`: the crop shows the element.
- Probing before the app has drawn: add `--wait-for CSS` or `--wait-js EXPR`, not a `sleep`.
- A cookie banner covering the page: set `[page] consent` rather than clicking it away.
