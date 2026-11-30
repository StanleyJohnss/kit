# kit shot — screenshots

`kit shot TARGET [flags]` takes one screenshot per width and color scheme and prints one line
per file: path, width×height in pixels, size and warnings; `--json` prints an array of `path`,
`width`, `height`, `bytes` and `warnings`, and on each capture (not its strips) `timings` in
milliseconds: `slot`, the wait for the call's first browser slot and then for a tab to free
up, so with fewer tabs than views it takes in the views before; `load`, the tab, `[page]
setup` and the navigation, an attempt a dev server's reload ended included; `quiet`, network
idle; `settle`, the element and expression to wait for, fonts and the pause; `capture`, kit's
changes to the page and the screenshot; `encode`, writing the file and its strips. It replaces `~/dev/appdock/scripts/shot.mjs` (the
vaultly copy differs only in the consent key) and starts Chromium with the switches, emulation
and full-page sizing of Playwright 1.64, so with the same settings its captures match the
script's. With `--engine webkit` it takes them in Playwright's WebKit build as well or instead.

The target is a URL, `host:port/path` (kit adds `http://`) or a local HTML file, opened as
`file://`, or over loopback with `--css` (29 scratch scripts shot logos and mockups that way, with Google fonts through the
proxy).

Several targets in one call (`kit shot a.html b.html`, or `kit shot /a /b --serve`) are shot
as `--pages` shoots its paths: in one browser, with the same flags for each, their files named
as each target alone would name them, in one directory, one line per file. Two targets that
would make one file exit 2 before anything is shot, and so do `--out` with a file name, `--css`
and `--steps`, which take one target.

`kit shot --pages --base URL` takes no target: it shoots every page of `pages` in `[page]` of
`kit.toml`, the list `kit site check` reads, on the site at URL, page after page in one
browser, with the same flags and settings for each. The pages are paths joined to URL as in
`kit site check`, and their files are named as a target with the page's URL would name them,
query included, all in one directory, so `/?scenario=a` and `/?scenario=b` make
`index-scenario-a-1440.png` and `index-scenario-b-1440.png`. With `pages = "sitemap"` kit
reads the site's `/sitemap.xml`, else `/sitemap-index.xml`, as `kit site check` does, and
shoots the first `--max-pages N` pages it lists (100 by default), moved onto the site, with
the same note on stderr when it lists more; `--max-pages` with listed pages is left out with
a note, and without `--pages` exits 2. A site without a sitemap exits 1. A sitemap page whose
name an earlier one has, such as `/a` after `/a.html`, gets `-2`, `-3`… after the name, with
a note on stderr; on the Mac, whose disk ignores letter case, so does `/About` after
`/about`:

```
$ kit shot --pages --base localhost:4321 --width 1440,390 --out /tmp/main
/tmp/main/index-1440.png 1440x900 11 KB
/tmp/main/index-390.png 780x1800 19 KB
/tmp/main/pricing-1440.png 1440x900 11 KB
/tmp/main/pricing-390.png 780x1800 20 KB
```

`--base` is an `http://` or `https://` site, and `--out` is a directory; `--steps` does not go
with `--pages`. A `--base` that is not such a site, a `kit.toml` without `pages`, a page that
is not a path (an absolute URL or `//host` names a host, even the base's) and two pages that
would write the same file, such as `/a/` and `/a.html`, or on the Mac `/About` and `/about`,
exit with 2 before any directory is made. A page that fails stops the run as a failing
capture does, with the page's URL in the error. A page that
answers with an HTTP error status such as 404 does not fail: kit captures what the server
sent, and Chromium's console error about the status is the line's warning.

`--serve` shoots the project's dev server, `web` (the `[dev]` server of `kit dev`), or with
`--serve=NAME` the server of `[dev.servers.NAME]`: the target is a path on it such as
`/pricing`, `/` when there is none, and `--pages --serve` takes the server as the base, with
the server's `pages` in `[dev.servers.NAME]` when it has them, else `[page] pages`; the
sitemap is read once the server answers, so its pages are checked only then. NAME
needs the `=`, so `--serve /pricing` still names the target. When the worktree already runs
the server, kit checks that it answers and uses it at once; otherwise it starts it as `kit dev
start` does and waits up to 120 seconds for it. A server it starts stays up after the command,
so the next `--serve` in the worktree skips the start: it stops once no kit command has used
it for 10 minutes (`KIT_DEV_IDLE` seconds, 600 by default), on `kit dev stop`, and on `kit task
land` or `--drop` of the worktree. Commands running at the same time share it. A server that
no longer accepts connections, or whose `[dev]` command changed in kit.toml, starts again.
docs/commands/dev.md has the details. One line on stderr says which:

```
$ kit shot --pages --serve --out /tmp/pages
kit: web http://localhost:44451/ ready after 2.2s, stays up 10m after its last use (kit dev stop)
/tmp/pages/index-1440.png 1440x900 12 KB
/tmp/pages/pricing-1440.png 1440x900 13 KB
$ kit shot --serve /pricing --out /tmp/pages
kit: web http://localhost:44451/ already up
/tmp/pages/pricing-1440.png 1440x900 13 KB
```

`--pages --serve --compare REF` shoots the pages of this worktree and of commit REF and compares
them, in place of acme-dashboard's `capture-app.sh` (98 runs) on two checkouts and
`compare.mjs` (~230 runs). kit adds a detached worktree of REF under its state directory, with
the `[task]` sparse patterns and `[task] bootstrap` commands of `kit.toml` as `kit task start`
does, and starts the same server there, from this worktree's `kit.toml`, on a port of its own. It shoots
every page with the same flags into `OUT/current/` and `OUT/<REF>/` (REF as a file name:
`main~3` is `main-3`), after removing the PNG and JPEG files an earlier run left there and in
`OUT/diff/`. The pages of both sides are views of one run, current first, shot at once up to
`--jobs` in the one browser, a context per page. It compares the two folders as
`kit img diff DIR_A DIR_B` does, with the pictures and `sheet.png` of the pages that differ in
`OUT/diff/`. It prints that comparison's lines instead of the captures, after
the lines of the captures that carry warnings, such as an HTTP 404 (with `--json` those go to
stderr as `kit: warning:` lines), and exits 1 when pages differ. When a capture fails, the
other side stops after the capture it is taking; kit lists the files both sides wrote, current
first, and exits with the error, and with the other side's error too when both failed,
comparing nothing. OUT is `--out`, by default `shot/compare-<REF>/` in the output directory.
kit then stops the server it started there and removes the worktree (`git worktree remove --force
--force`, which also takes the lock an interrupted add leaves; when git cannot
remove the folder, kit removes it and has git drop the entry; it also drops the entries of its
earlier temporary worktrees whose folders are gone and whose kit no longer runs, and other
worktrees' entries stay), also after an error, Ctrl-C, SIGTERM or SIGHUP. The bootstrap
commands run in one process group of their own, so what they leave running in the background
lives as long as the run: before it removes the worktree, and at once on a signal during the
bootstrap, kit sends that group SIGINT, as a Ctrl-C would send, SIGTERM at 3 s and SIGKILL at
5 s, so a cleanup has to fit in those 3 s or handle SIGTERM too; in that window bash, the
Mac's sh, may run the rest of a bootstrap command when a child ends after cleaning up on
SIGINT. A kit that dies otherwise, as by SIGKILL, closes a pipe the group's leader reads, and
the leader then kills the group with SIGKILL. A signal between two commands starts no further
one. The server's log and start lock in kit's state directory go with the worktree. When the
server fails to start there (its command exits, which ends the wait at once, or it does not
answer within 120 s), kit prints the last lines of its log, and its error names the bootstrap that ran, or says that `kit.toml` has no
`[task] bootstrap`, so REF's worktree has no dependencies (such as `node_modules`) until the
key installs them (`bootstrap = ["pnpm install"]`). It stops what the server left running
first; when that stop fails, they stay with it and kit says so. This worktree's files and checkout stay as they were. A run
killed with SIGKILL leaves its worktree, `worktrees/HASH-PID` in kit's state directory, and the
server there. Each run holds a lock on `worktrees/HASH-PID.lock` while its worktree lives, and
the next `--compare` run, before it adds its own, sweeps each folder whose pid does not run, or
runs a process started after the run's files were written, and whose lock it takes at once (so
a run in another PID namespace keeps its own): it stops the bootstrap group the run recorded in
`worktrees/HASH-PID.group`, in case its leader is gone too, as kit ends it (SIGINT, SIGTERM at
3 s, SIGKILL at 5 s; a group kit may not signal, as with a sudo child, is left with a warning,
and one still there 2 s after SIGKILL keeps its record and its worktree for a later sweep),
stops the servers that run there (one that may still run keeps the folder, with a warning, for a
later sweep), removes their logs and locks, and removes the worktree from the
repository its `.git` file names, or the folder when git cannot; a folder without a `.git` file
goes, with this repository's entry for it. `--compare` without `--pages` and `--serve`, with
`--sheet`, `--look` or `--slice`, whose images would be compared as pages, outside git, with a
REF that is not a commit or with kit's state directory inside the worktree exits with 2, as
other usage errors do, before kit makes the output folders or starts a server.

```
$ kit shot --pages --serve --compare main~4
kit: web http://localhost:34205/ ready after 7.0s, stays up 10m after its last use (kit dev stop)
kit: pnpm install --frozen-lockfile
kit: web at main~4 http://localhost:42939/ ready after 7.6s, kit stops it after the run
.../compare-main-4/diff/account-sign-in-1440-diff.png 1440x900 19 KB  261317 of 1296000 pixels (20.16%) differ by more than 24, box 0,14 1440x886; 885110 more by 24 or less
.../compare-main-4/current/pricing-1440.png = .../compare-main-4/main-4/pricing-1440.png: identical, 1440x900
...
.../compare-main-4/diff/sheet.png 2232x9906 2.8 MB
kit: 10 of 50 pairs differ, 0 files have no pair
```

While kit starts a server, other starts of it in the worktree, `kit dev start` and another
`--serve`, wait for the start, up to their `--timeout` (120 seconds for `--serve`); the server
of `--compare REF` is stopped after the run, also after a failure, Ctrl-C, SIGTERM or SIGHUP,
and kit then exits with 128 + the signal. A server a `kit` killed with SIGKILL left before it
answered is checked by the next `--serve` and kept until `kit dev stop`. A target that is not a path on the server, such as one
starting with `//` or `/\`, which URL parsing reads as another host, `--serve` with `--base`,
an unknown NAME and `--serve` outside a project exit with 2, before anything starts. So do the
other mistakes of the run (the steps file, the pages, `--out`, what `--engine webkit` cannot
do), and a missing Chromium or WebKit exits with 3: kit checks them all on a stand-in URL
before it starts the server, since a start can take up to 120 seconds. `capture-app.sh` stopped
Studio with `pkill -f`.

Flags, with what agents used in ~480 scratch scripts:

- `--width 1440,390`: viewport widths, 1440 by default. The most common widths are 1440, 390,
  1024 and 360. `--height` is 900 by default.
- `--dpr N`: by default 2 for widths under 600, else 1.
- `--mobile`: isMobile and touch (47 scripts).
- `--scheme light,dark`: `prefers-color-scheme` of each capture (31 scripts), light by default.
  A width or scheme listed twice exits with 2, from the flags or from `kit.toml`.
- `--engine chromium,webkit`, comma-separated or repeated: the browser engines, Chromium by
  default, in every mode (`--pages`, `--serve`, `--compare`, which compares each engine's
  captures with the same engine's, and `--steps`). Both run one after the other, Chromium
  first, each with its views at once up to `--jobs`: kit closes its contexts in the shared
  Chromium, which stays running under its keeper until it idles, and then starts WebKit, which
  holds several pages at once as Chromium does. A failed capture or step in
  Chromium does not keep WebKit from running; kit lists both engines' files and lines and exits
  with the first error that has an exit code of its own, else the first, after printing the
  other on stderr. A WebKit that fails to start ends the run after Chromium's results.
  WebKit's files end their name in `-webkit`. Firefox is not an engine (the owner's decision of
  2026-10-30), and like any other name exits with 2. WebKit is Playwright's build, found as
  Common flags say (`KIT_WEBKIT` or the Playwright cache); a missing one exits with 3 and the
  hint `npx playwright install webkit`. Each run starts a WebKit of its own and stops it at the
  end. `--engine webkit` answers layout and CSS questions; codecs, fonts, safe areas and Low
  Power Mode differ from Safari on a device, so check those there. With WebKit these exit with
  2 before any browser or server starts: a `--clip` in fractions of a CSS pixel or of a device
  pixel, a view or clip wider or taller than 32767 device pixels on Linux, a `route` step with a
  3xx status, and a `pinch` step, which only Chromium runs: WebKit's protocol has no pinch
  gesture. Every other step runs in both. A full page past
  32767 device pixels is known only after the load and fails that capture. So does a cookie of
  `[page] cookies` named `__Secure-`, `__Host-` or `__Http-` on a plain `http://` page, even on
  localhost, which Chromium trusts with them. Only the Linux build (2359, on box) has been
  tried; the Mac's is unverified.
- `--reduced-motion`: `prefers-reduced-motion: reduce` (agents' scripts emulated it 389
  times); `--reduced-motion=false` turns off `reduced_motion` of `[page]`.
- `--clock ISO` fixes the page's `Date` at a moment, such as `2026-09-14T12:00Z`, and
  `--timezone TZ` sets its time zone, such as `Europe/Berlin`, as `clock` and `timezone` of
  `[page]` do, in every mode (`--pages`, `--serve`, `--compare` and `--steps` included);
  `--clock=false` and `--timezone=false` turn the keys off. Agents shot pages at a fixed date ~114 times
  with scratch scripts (`clockshot.mjs`): acme's member Studio at `2026-09-14T12:00Z` shows
  «14 сент.» where today's date shows «Сегодня».
- `--auth FILE` opens the pages signed in, in every mode, from a session file of cookies and
  localStorage, as "Common flags and files" in docs/commands.md describes. Agents loaded
  acme's panel session into six Playwright scripts with `context.addCookies` before it
  (#286).
- `--http-auth FILE` sends HTTP Basic Auth from a mode-`0600` (or `0400`) git-ignored
  `user:password` file in every mode (`--steps`, `--serve`, `--pages`, `--compare`), scoped
  to the target origin and compatible with `--auth` and `--save-auth`, as "Common flags and
  files" in docs/commands.md describes.
- `--locale TAG` sets the page's locale, such as `de-DE` or `ar`, as `locale` of `[page]`
  does, in every mode: `navigator.language`, `Intl` and `Accept-Language` follow it, for
  pages that pick their language from the browser, such as verifio's Arabic redirect.
  `--locale=false` turns the key off.
- `--full` captures the whole page, `--selector CSS` the first element that matches. Before
  taking a `--full`, `--selector` or `--clip` capture, kit loads and decodes rendered
  `<img loading="lazy">` elements (including inside `<picture>`, open shadow roots and
  same-origin iframes) in the captured region within `--timeout`, restoring any `loading`
  attribute afterward; an image still loading at the deadline adds a warning and does not hang
  the run.
  `--full=false` and `--mobile=false` turn off a `full` or `mobile` from `kit.toml`.
- `--all` with `--selector` captures every match with a size, one file each (agents iterated
  over the `[role=img]` mockups); a match with no size is skipped.
- `--name-attr ATTR` with `--all` names each match's file after its attribute, as appdock's
  and vaultly's previews name each card after its `data-id`: `--name-attr data-id` writes
  `index-1440-hero.png` for `data-id="hero"`. A match without the attribute, with a value of
  no letters or digits, or with one an earlier match took gets its number, or the next number
  no other match took.
- `--pad PX` grows each `--selector` capture, and that of a `shot` step with `selector`, by PX
  CSS pixels on each side, to show the frame around the element (verifio padded
  `[data-report]` by 28). The padding stops at the page's edges. Without either selector it
  exits with 2.
- `--clip X,Y,W,H` captures a box of the page in CSS pixels from its top left corner, at the
  device pixel ratio: `--clip 0,0,300,200 --dpr 2` is 600×400 pixels (29 scripts). It wins
  over `--full` and does not go with `--selector`. A malformed box, a negative corner or an
  empty box exits with 2; a box that reaches outside the page is an error.
- `--hide CSS`, repeatable, and `hide` in `[page]` give elements `visibility: hidden`: they
  keep their space, so the layout does not move. A selector the browser does not parse exits
  with 2 once the page has loaded. Both `--hide` and `--unstick` reach the document and its open
  shadow roots, not the documents of frames.
- `--css FILE`, repeatable, styles a local `.html` or `.htm` target with shared stylesheets,
  as folio's design/brand fragments need `base.css`.
  - **Serving:** kit serves the project's root over loopback with its static server, inside
    the run, or the target's folder when the target is outside the project or under a folder
    whose name starts with `.`. A link to `../` therefore resolves as it does on disk. It
    opens the target there, so `location` is `http://127.0.0.1:PORT/PATH`; an `expect-url`
    pattern by file name, such as `**/card.html`, still matches. A path with a part that
    starts with `.`, such as `/.env` or `/.git/HEAD`, gets 404, and a target whose own name,
    after symbolic links, starts with `.` exits 2. Nothing is written beside the
    target, and the server ends with the run. A UTF-8 page is sent as UTF-8, and a page in
    another encoding without a charset, so its own `<meta charset>` decides.
  - **Splicing:** each HTML page the server sends, the target and pages it links to or steps
    open, is read when it is requested. It gets the files, in the order given, in one
    `<style>`. The `<style>` goes after leading comments and the doctype, or without a doctype
    right after `<head>` or `<html>`, so the page keeps its mode. The stylesheets apply before
    the page's scripts run. They come first in source order, so the page's own rules win only
    where specificity and cascade layer are equal.
  - **Reading:** files are read as UTF-8, with other bytes replaced. Each relative
    `url(...)`, and each string right inside `image-set()` or `-webkit-image-set()` (not one in
    `type(…)`), is resolved from the
    file's folder, with percent-encoding and CSS escapes decoded. It becomes a data: URI of a
    woff2, woff, ttf, otf, SVG, PNG, JPEG, WebP or GIF file, so the stylesheet works wherever
    it lands. A relative file kit cannot embed becomes its absolute `file://` URL, with a
    warning. Other URLs, `/…` and `#…` stay as written. A `url(` or `/*` inside another CSS
    string or a comment is left alone. `@import` is not followed and gets a warning.
  - **Errors:** these exit with 2: a URL or another kind of file as the target, `--pages` or
    `--serve`, or a target or `--css` file that cannot be read.
- `--unstick` keeps sticky and fixed elements from covering content when the page is captured
  beyond the viewport or scrolled to a `--selector` match. Sticky elements become static and
  stay where they are in the flow. Fixed elements in the viewport become absolute with their
  width and height and without transitions, as far from the left of the page as from the left
  of the viewport: one whose middle is in the upper half of the viewport or at its middle, as
  in a full-height sidebar, goes as far from the top of the page as it was from the top of the
  viewport, the others as far from the bottom of the page as from the bottom of the viewport.
  A full-page capture then has the header once at
  the top and a bottom bar once at the end. A fixed element with a size parked outside the
  viewport, such as a closed drawer or bottom sheet, is hidden; a fixed wrapper with no size,
  such as a container of toasts, moves like the others.
- `--freeze` pauses every animation in `document.getAnimations()`: CSS animations, CSS
  transitions and Web Animations, just before each capture. `--at MS` implies it and sets
  every animation to MS milliseconds from its start, so two captures with the same `--at` are
  identical; a scroll-driven animation keeps its scroll position. With `--selector` the
  animations stop before kit scrolls to the match and measures it. The text caret is always
  hidden, also on pages whose CSP refuses inline styles: kit adds a constructed stylesheet,
  which a CSP does not govern.
- `--freeze-scripts` also stops animation driven by scripts, such as a canvas drawn in
  `requestAnimationFrame` or a spinner on `setInterval` (box's running-session spinner and
  folio's scenes differed between captures). It implies `--freeze`, and installs Playwright's
  clock as `--clock` does, running in real time: the timers, `requestAnimationFrame`, `Date`,
  `performance`, `Event.timeStamp` and `AbortSignal.timeout` all read it. The clock stubs
  `performance`, so the page's `performance` entries and marks are empty. Once the page is
  ready, kit pauses the clock and moves it on to 10 s of the page's script time, as
  Playwright's `clock.pauseAt` does: each timer, interval and animation frame due by then runs
  once, at that moment, and none runs after. An exception one of them throws is a
  `page error:` warning. Since those timers may start requests, kit then waits up to 3 s more
  for no request to be in flight for 500 ms counted from when the clock moved (a page with a
  long poll never gets there, and has a warning), then for fonts and `--settle`, before it
  hides, unsticks or scrolls anything. A frame drawn from the
  `requestAnimationFrame` timestamp or `performance.now()`, which read 10000, is then the same
  in every run, and with `--clock` so is one drawn from `Date`. A frame that counts its
  callbacks still depends on how long the page took to load. A page or same-origin frame
  whose load and waits took longer than 10 s stops where it is, with the warning
  `--freeze-scripts: the page ran past 10s of script time…` (or `the frame URL`). A page that
  the timers navigate is followed and captured with its scripts running, with the warning
  `--freeze-scripts: the page navigated when its clock moved on to 10s…`. The document and
  its same-origin frames stop; workers and frames of other origins run on. It does not go
  with `--steps`.
- `--wait-for CSS` waits until a match, in the document or an open shadow root as the selectors
  of steps find it, is visible: a box that is not empty and no `visibility: hidden`, or for an
  element with `display: contents`, a visible child element or text.
- `--wait-js EXPR` waits, after `--wait-for`, until a JavaScript expression is truthy, checking
  every 100 ms and awaiting a promise it gives: `--wait-js window.ready` for a canvas or WebGL
  page (terryim's PixiJS game) that sets the flag once it has drawn. A plain function with no
  parameters, such as `window.ready = async () => drawn`, is called and its result awaited;
  a class or a function with parameters, such as `window.Chart`, counts as a truthy value, as
  does a function whose call throws. A trailing `;` is dropped. An expression that throws is an error at once, `--wait-js EXPR: script failed: …`;
  one still false at the timeout, or a promise still pending then, is the error
  `--wait-js EXPR stayed false`. Steps files wait for it on each `open` as for `--wait-for`.
- WebGL: kit starts Chromium with `--enable-unsafe-swiftshader`, as Playwright does, so the
  headless shell on box, which has no GPU, renders WebGL in software, and the Mac may render it
  on its GPU, so a WebGL capture can differ between the machines.
  `Math.random` has no seed in kit: a page that draws from it differs between runs unless it
  takes a seed of its own, such as from the URL.
- `--settle MS` is a fixed pause after the fonts load, and `--settle 0` none. Without it, kit
  waits until the page holds still, 400 ms at most (the fixed pause kit made before; by hand,
  agents waited 300 and 1500 ms most often), as step 3 of "Each capture" below describes, with
  the pages that need `--settle MS` or `--wait-js`. `settle` in `[shot]` or a preset is a
  fixed pause too. `kit render` keeps the fixed 400 ms pause before `window.ready`.
- `--format png|jpeg[:Q]`: PNG, or JPEG at quality Q, 80 by default. A `.jpg` or `.jpeg`
  `--out` means JPEG. polyshop shoots its screens in JPEG q66–70
  (`~/dev/polyshop/design/qa/*.mjs`). WebP comes from `kit img convert`.
- `--slice PX` also cuts each capture taller than PX into strips of PX pixels, like
  `kit img slice`: they are listed after the capture, named `<capture>-part1`, `-part2`… and
  keep its format. A JPEG capture to slice comes from Chromium as a PNG, and kit compresses the
  capture and each strip once. kit's JPEG keeps colour at full resolution and is about 1.4 times
  larger than Chromium's at the same quality.
- `--sheet` and `--look` make images an agent reads whole. Claude Code's Read keeps an image
  as it is up to 2000 px a side and 4784 patches of 28 px, Codex's image view up to 2048 px and
  2500 patches of 32 px, and Claude Code recompresses a PNG over about 3 MB (read from Claude
  Code 2.1.312 and Codex 0.159.2 on 2026-10-29). kit keeps within 1568 px a side and 2400
  patches of 32 px: a 1440 wide image may be 1568 tall (2205 patches). Agents looked at 4 to 8
  separate images per check, and at full pages shrunk until the text was unreadable.
- `--sheet` adds one PNG after a target's captures, `<name>-sheet.png` next to them, with every
  capture under its label, the width and, unless the only scheme is light, the scheme: widths
  across, schemes down, each scaled by one factor of its CSS pixels so the widths compare, the
  sheet within the budget. A capture taller than its cell shows its top, and a second line of
  its label says how much in CSS pixels: `top 878 of 17192 px`. With `--pages` each page gets
  its sheet. With two engines the sheet comes after WebKit's captures and puts each width's
  pair side by side, labelled `390 chromium` and `390 webkit`, for each page whose captures
  both engines took; a page Chromium failed gets a `sheet left out` line on stderr instead.
  With WebKit alone it is `<name>-sheet-webkit.png`. `--sheet` does not go with `--all` or
  `--steps`.
- `--look` takes the captures at device pixel ratio 1 and lists strips within the budget
  instead of a capture that exceeds it: a capture wider than 1568 px is scaled down to 1568,
  then cut as `--slice` cuts it, 1568 rows at 1440 wide and 1536 at 1568. The capture stays on
  disk under the name its strips start with; one within the budget is listed itself.
  `--look` with `--dpr` or `--slice` exits with 2.

  ```
  $ kit shot localhost:4329/pricing --width 1440,390 --scheme light,dark --full --look --sheet
  .../pricing-1440-light-part1.png 1440x1568 133 KB
  ...
  .../pricing-390-dark-part6.png 390x931 43 KB
  .../pricing-sheet.png 1567x1536 536 KB
  ```
- `--preset NAME` takes defaults from `[shot.preset.NAME]` in `kit.toml`.
- `--steps FILE` runs a scenario of opens, clicks, typing and checks, prints the checks and
  saves the captures it names; see "Steps" below. A view with a failed step keeps the views
  after it from running, unless `--keep-going` runs every view.
  `--save-auth` lets its `save-auth` steps write the session files they name.
- `--timeout S`, 30 by default, bounds the wait for a browser slot, the page load and network
  idle; `--wait-for` and `--wait-js` get at least 5 seconds more. It counts seconds, while a
  step's `timeout = MS` counts milliseconds, so 1000 or more exits with 2 and gives the call
  with the value in seconds: `--timeout is in seconds: kit shot URL --steps a.toml --timeout 20`.
- `--jobs N` captures up to N views at once, a view being the target, or a page of `--pages`,
  at one width and scheme, each in a tab under a browser slot of its own (see the browser slots
  in docs/commands.md). It is 4 by default, and 1 when `[page] setup` is set or with `--steps`,
  since a setup page such as `/?studio=reset` or a scenario changes server state another view
  would see in the middle of its capture; give `--jobs` to run such views at once anyway. With
  `--steps` a `--jobs` above 1 also runs every view, as `--keep-going` does (see "Steps"). The
  files, lines, warnings and exit codes are those of `--jobs 1`, which takes the views in
  order. A failure, a `--sheet` that fails included, starts no more views: the captures under
  way beside it finish and are listed, in the views' order, and kit exits with the first
  failure, printing on stderr those beside it whose cause differs. With two engines a page
  gets its sheet, or its `sheet left out` line, as with `--jobs 1`: a Chromium capture that ran
  beside a failure counts as not taken.
- `--out`: a `.png`, `.jpg` or `.jpeg` path is the file of a single capture. Any other `--out`
  is a directory; without `--out` it is `shot/` in the output directory. Several captures to a
  file name, and every capture in a directory, get `-WIDTH` before the extension, then `-dark`
  for a dark capture and `-light` for a light one when there are several schemes. In a
  directory the name starts with the URL's path: `/` at 1440 is `index-1440.png`,
  `/docs/intro/` is `docs-intro-1440.png`, and a local `my report.v2.html` is
  `my-report-v2-1440.png`. The query's words follow the path's, the fragment stays out:
  `/?scenario=main` is `index-scenario-main-1440.png` and `/history?studio=empty#top` is
  `history-studio-empty-1440.png`. Letters, digits and underscores stay, other runs become a dash, and
  the name before the width is cut to 60 characters. With `--all` each match adds `-1`, `-2`…
  in document order after that name, before the strips' `-part1`: `index-1440-1.png`, or
  `cards-1.png` for `--out cards.png`. With `--name-attr` a match adds the words of its value
  instead, cut to 60 bytes, or fewer to keep the file name within 255 (`data-id="Alpha One"` is `index-1440-Alpha-One.png`), or its
  number; with `--slice` or `--look` a value whose words end in `-part` and digits gets a
  number too, since a strip of another match has that name. The last match warns about the
  numbered files an earlier run left that this one did not write: those up to the last number,
  and the one after it with the later ones. WebKit's captures add `-webkit` at the end of that
  name, before the matches' and strips' parts: `index-390-webkit.png`, `index-390-webkit-2.png`,
  `index-390-webkit-part1.png`, `card-webkit.png` for `--out card.png`, and a steps file's
  `shot` names the same way. With both engines a `shot` whose WebKit capture or strip has the
  file name of another's Chromium one, such as `a` beside `a-webkit` with one view, or beside
  `a-webkit-part1` with `--slice`, exits with 2. Captures and strips are written like the
  results of `kit img`: through a temporary file, keeping the old file's permissions, and
  through your own symlinks only.

Each capture:

1. opens the target in a fresh browser context with the `[page]` setup in place before the
   page's scripts run: the clock, consent and `storage` in `localStorage`, `init`, `cookies`,
   reduced motion, the time zone, the locale, after the pages and requests of `setup`;
2. waits for network idle, which kit counts by Playwright's rule: the document now shown has
   fired its load event, or failed to load, and no request of the page's frames or their
   CORS preflights has been in flight for 500 ms since it came, counted from the end of the
   last request even when that came before kit began to wait. Favicons, event streams,
   WebSockets and the requests of workers do not count, the requests of the documents it
   replaced end when it comes, and in Chromium a `fetch` or XHR ends once as many body bytes
   as its Content-Length came, since Chromium reports its end only when the page reads its
   body; an unread compressed or chunked response, which has no such length, keeps the
   network busy;
3. waits for `--wait-for`, `--wait-js`, `document.fonts.ready` and a still page (or the
   `--settle` pause), stops the page's scripts with `--freeze-scripts` and waits for network
   idle, fonts and a still page again, hides the text caret and the `--hide` elements,
   unsticks with `--unstick` (after loading lazy images on a `--full` capture), then for
   each screenshot loads and decodes lazy images in the captured region (`--full`, `--selector`,
   `--clip`), scrolls to the match with `--selector`, freezes the animations with `--freeze` and
   takes it.
   A still page is one where, for two frames in a row, no finite animation or transition on
   the document's timeline runs, no element or text of the document changes, the window does
   not scroll and no HTML element's offset box moves or resizes, nor the document's scroll
   size. An infinite animation, a scroll-driven one and a transform do not hold the wait by
   themselves, but an infinite one that moves layout boxes, such as one of `width` or `top`,
   holds it to the 400 ms bound. A wait that fails in the page gets the fixed 400 ms pause
   instead. The wait sees none of these, so a page with them needs `--settle MS` or a
   `--wait-js` expression that is true once it is drawn: content a timer, an idle callback or
   a worker adds after the page held still; what draws without moving an HTML box (a canvas,
   WebGL, video, SVG geometry and SMIL animations, style sheet rules a script changes); the
   scrolling of an element inside the page; and
   changes inside shadow roots or iframes, of which only the host's or frame's box counts;
4. starts over, up to three times, when the dev server reloads the page in between.

The warnings on a file's line are page errors, console errors, CSP `securitypolicyviolation`
events (`csp violation:` and `csp report-only:`), horizontal overflow, a network
still busy at the timeout, fonts still loading then (kit gives them at least 5 seconds), lazy
images still loading at the deadline and a
page that stopped answering after the captures, or whose call there did not finish though
the page still answers, so that a reload could not be ruled out. A page with no document by
the timeout, a tab that stopped answering while the page opened (`URL: the page stopped
answering: no answer in Ns` or `opening URL: the page stopped answering: no answer in Ns`, or
the same with `the call did not finish in Ns, though the page still answers` for one that was
only slow) or later (`the page stopped
answering: no answer in Ns`), a page that failed to load (with Chromium's network error
such as `net::ERR_EMPTY_RESPONSE`), a `--wait-for` element that does not show up, a
`--wait-js` expression that throws or stays false, a
`--selector` with no match or no size and a `--clip` box outside the page are errors: kit lists
the captures already taken and exits with 1 (2 for a `--hide` selector the browser does not
parse).

`[shot]` in `kit.toml` sets defaults for every capture and `[shot.preset.NAME]` a preset. Flags
win over the preset, the preset over `[shot]`:

```toml
[shot]
width = [1440, 390]
scheme = ["light", "dark"]

[shot.preset.phone]
width = [390]
dpr = 3
mobile = true
full = true
```

The keys are `width`, `height`, `dpr`, `mobile`, `scheme`, `full`, `settle` and `format`, in a
preset too; `width` and `scheme` need at least one value.

Acceptance: `kit shot` images match `shot.mjs` images on appdock and vaultly pages (1440 and
390, `--full`), compared with `kit img diff`.
