# kit probe — layout measurements

`kit probe TARGET [flags]` opens the page at each width the way `kit shot` does (a fresh
browser context, the `[page]` setup, network idle, `--wait-for`, fonts, `--settle`,
a fresh start when the dev server reloads the page) and measures its layout with one script in
the page. It replaces 73 scratch copies of such measurements: `measure.mjs`, `overflow.mjs`,
`probe.mjs`, `px.mjs`.

Flags:

- `--width`: 360, 390, 768, 1024 and 1440 by default (agents measured these five 8 times,
  and 1440 with 390 26 times); a width given twice is measured once. `--height` is 900,
  `--mobile` emulates a phone, and the device pixel ratio is 2 under 600 px, as in `kit shot`.
  `--reduced-motion`, `--clock`, `--timezone`, `--locale`, `--auth FILE` and `--http-auth FILE`
  work as in `kit shot`.
- `--scheme light,dark`: the color schemes, comma-separated, each measured at every width; the
  default is light, and `--scheme` alone is dark, also before the target
  (`--scheme https://…`); a word that is neither a scheme nor a target is refused. A run with a scheme other than a single light
  one names it after the width on each line (`390 dark contrast: …`), in `scheme` in the JSON
  and in the crops' names (`pricing-390-dark-1.png`).
- `--engine chromium,webkit`, comma-separated or repeated: the browser engines, as in `kit shot`.
  Chromium is the default; both run one after the other, Chromium first, each at every width. With both, each line names its engine after the width
  (`390 webkit wraps: …`), and a page warning both engines raised at a width prints once
  without one.
  `differs:` lines follow all of them, up to 20 per width and then `differs: 390 N more`. A
  finding and a `--select` match pair with the other engine's of the same kind and element
  (the first with the first), and a pair whose numbers differ prints both on one line:
  `differs: 390 target: a "Terms" chromium 18x16 webkit 20x22`, and for a match its box rounded
  to whole pixels, `differs: 390 .card: div.card chromium 16,320 328x210 webkit 16,322
  328x214`. A finding or match one engine lacks prints on its own:
  `differs: 390 chromium only: overflow 31px: div.table +31`. They leave the exit code alone.
  WebKit's crops end their name in `-webkit`
  (`pricing-390-webkit-3.png`). `--ax`, `--ax-root` and `--cls` work on Chromium only and exit
  with 2 with WebKit before any browser or server starts. A failed width in Chromium does not
  keep WebKit from running, unless the failure is a mistake of the run, such as a selector the
  page cannot parse; kit prints what both engines measured and exits with the first error that
  has an exit code of its own, else the first. A WebKit that fails to start ends the run after
  Chromium's lines, and a missing one exits with 3. Only the Linux WebKit build (2359, on box)
  has been tried; the Mac's is unverified.
- `--select CSS`, repeated for more selectors: the box of every element that matches, in page
  pixels, and with `--style font-size,padding` its computed styles.
- `--contrast CSS`, repeated for more selectors, or `--contrast` alone for `body`, all the
  page's text: alone before a flag, or before the target (a URL, `/path`, `./`, `../` or an
  existing file) when the call has no other target, as `--contrast https://…` or
  `--serve --contrast /pricing`. It measures the contrast of the shown text inside the elements that match, in open shadow roots too, text inside `[role=img]` included, which axe
  skips: mockups drawn in HTML. Each box's text colour (an SVG text's `fill` and
  `fill-opacity`) is measured against its background: the background colours of the box and
  the boxes around it painted over the canvas colour, which is white, or dark under
  `color-scheme: dark`, with each box's `opacity` fading what it holds. The ratio is WCAG's,
  and below 4.5:1, or 3:1 for text of 24 px and more or bold text of 18.66 px and more, is a
  problem. Text over a background image or gradient, drawn with a transparent colour (a
  gradient clipped to the text) or with a fill that is not a plain colour (an SVG gradient),
  is not measured, and one note counts it. Each box counts once over all the selectors. A box
  drawn over the text's background without being its ancestor, as a positioned badge over a
  sibling's picture or an SVG shape under SVG text, is not seen.
- `--ax` prints the accessibility tree Chromium builds for the page, read over CDP, and
  `--ax-root CSS` (which implies `--ax`) the part of it for the first element that matches,
  its own shadow roots included. The selector matches as `--wait-for`'s does: a descendant
  combinator or `>` crosses open shadow roots (`x-form button`), and a selector kit cannot
  split is searched in the document alone, with a note on its no-match line. One line per
  node with its role, name and states, indented two spaces per level
  (`390 ax:   heading "Цены" level=2`). Ignored nodes (hidden, `aria-hidden`, an image with
  `alt=""`), nameless `generic` and `none` nodes without a state, Chromium's inline text boxes
  and a text that repeats the name or value of the node above it are left out, and their
  children move up; a nameless `generic` node that is focusable, focused, disabled, expanded,
  checked or pressed stays (`generic focusable`, a `div` with a `tabindex`). The states are
  `focused`, `disabled`, `expanded`, `checked`, `selected`, `pressed`, `required` and
  `invalid`, then `level=N` and `value="…"`; `expanded`, `checked` and `pressed` print when
  false or mixed too (`expanded=false`, `checked=mixed`). A name and a value print on one line
  and cut to 80 characters, the `…` included, and a value of only whitespace is left out. The
  tree prints after the width's findings, up to 200 nodes and
  then `ax: N more nodes`; a width whose tree is the same as an earlier one's prints
  `ax: as at 360`, and a match with no node in the tree, as a hidden element, `ax: no nodes`.
  kit follows 256 levels below the tree's top, and a tree nested deeper ends with
  `ax: deeper levels left out`. An iframe is one node, without the tree of its document. The
  tree leaves the exit code alone.
- `--cls` measures layout shifts after the measurements at each width: a `PerformanceObserver`
  installed before the page's own scripts keeps the `layout-shift` entries since the
  navigation began, and kit reads them. Then it scrolls the page to the top, also one that
  opened scrolled to a `#fragment`, down one viewport at a time, 100 ms per step, until it
  moves no further, and back to the top, reading the new entries after each step and 100 ms
  after the return. With `--crops` the shifts at load are read before the crops and the
  scroll comes after them; the shifts from the load read until the scroll starts are left
  out, the relayouts the crops cause and the page's own shifts during the crops alike. Shifts
  after input (`hadRecentInput`) are left out. The score is the cumulative layout
  shift as web-vitals counts it: the largest session window of shifts less than 1 s apart and
  within 5 s of the window's first. The line gives the score, the sums of the shifts at load
  and on the scroll, then each shift's largest moved element with where it came, summed per
  element and place, largest first, 10 and then `and N more`: `at load`, `at 900px` for the
  scroll position, `back at the top` after the return
  (`390 cls 0.15 (load 0, scroll 0.15): div.after 0.15 at 900px`); a page without shifts
  prints `cls 0`. Values print with two decimals (three, or `<0.001`, under 0.01), and the
  problem check takes the score as printed, so `cls 0.10` is a note and `cls 0.11` a problem.
  Entry times come from the performance timeline, so a fake `--clock` does not change them.
  Each read gets what is left of `--timeout`, and kit takes no scroll step with less than
  350 ms left (the 100 ms pause and 250 ms for the read). A scroll that `--timeout` stops, as
  an endless feed's, ends with one more read without a scroll, so the last step's shifts
  count, and a warning (`--cls: --timeout ran out at 27000px of 28832px`, or that the scroll
  back to the top was skipped). The read at load, and that last read, get up to 0.5 s more
  when `--timeout` has run out, so `--cls` may end that much past it. A page whose browser has no `layout-shift` entries gets the warning
  `--cls: the page has no layout-shift entries` and no `cls` line. Frame pacing is not
  measured: headless Chromium has no display vsync, so its frame times say nothing about a
  device.
- `--cookie-flags` lists the tab's cookies for the browsed hosts (the target, pages a steps
  file opens, the current page and their site family plus kept parent-domain cookies) by name
  and security flags only (`Secure`, `HttpOnly`, `SameSite=…`, `path=…`, `domain=…`,
  `host-only`), sorted by name, domain and path; cookie values are never read, stored or
  printed. It works in Chromium and WebKit, prints each cookie after the width's findings
  (`390 cookie: session (Secure, HttpOnly, SameSite=Lax, path=/, domain=panel.example.com, host-only)`),
  prints `cookies: none` when none match or `cookies: as at 360` when a later width matches an
  earlier one, and leaves the exit code alone.
- `--serve` (or `--serve=NAME`) measures a path on the project's dev server, as in `kit shot`:
  `kit probe --serve /pricing`.
- `--steps FILE` runs a steps file at each width in each engine, with the runner and grammar
  of `kit shot --steps` ([steps.md](steps.md)), and measures the page its last stage's steps
  leave: a `route` step with `body-file` answers the app's API requests from a fixture, so
  `--contrast` and the layout checks run on that state of an app without its backend. A
  `shot` or `save-auth` step exits 2. The steps' check, value and warning lines print first,
  then the findings, those of the widths whose lines print; `--json` prints
  `{"steps": [...], "probes": [...]}`, where each width's `timings` has only `capture`, as the
  steps run the visit. Every width runs, one at a time when the steps use a route or the
  clipboard, else up to `--jobs N` (1 by default). A width is measured at the size its
  `viewport` steps leave; its lines and crops keep the `--width` value, and a size the steps
  changed follows it, `390 (measured 1024x800) wraps: …`, as `measured` in `--json`. A
  width whose last stage has a failed step is not measured, one whose run fails after the
  measuring, as by a reload, lists no findings and keeps none of its crops, and a failed step
  or check exits 1; a bad `--select`, `--contrast`, `--ax-root` or `--style` stops the run
  with exit 2. `--cls` counts the shifts since the last page load, the steps' included.
- `--wait-for`, `--wait-js`, `--settle`, `--timeout` (in seconds, under 1000) and `--jobs N`
  work as in `kit shot`: up to N widths are measured at once, 4 by default and 1 with `[page] setup` or `--steps`,
  and the lines are those of `--jobs 1`, but for the widths a failure finds under way, which
  are listed too. A `--select`, `--contrast` or `--ax-root` selector the browser cannot parse
  and an unknown `--style` property exit 2.
- `--crops` saves a PNG of each finding line after the measurements, so that an agent sees the
  element without a full-page shot to search: the part of the element's box that its
  scrolling and clipping containers show and 24 CSS px around it, inside the page, up to
  800×600 CSS px at the probe's device pixel ratio, taken beyond the viewport where needed.
  The overflow line gets the first of its first 10 culprits that the page shows, a crop too
  wide for the limit keeps the edge of the viewport or of the clipping container in view, and
  a box wholly outside the page or hidden by its containers, as an item scrolled out of view
  in a list or a box translated above the page, gets none. Crops of a rotated container, and
  the scrollbar side of a right-to-left page, are approximate. Files go to
  `probe/PAGE-WIDTH-N.png` in the output directory, or to `--out DIR` (one that cannot be
  created exits 2), PAGE being the URL's name as `kit shot` makes it, query included
  (`/?tab=2` is `index-tab-2`), and each path ends its line:
  `390 wraps: a.btn "Скачать для Mac" on 2 lines …/probe/pricing-390-3.png`. Each width this run
  measures first removes the `PAGE-WIDTH-N.png` files an earlier run left for that width, also
  those of another URL with the same PAGE and the `.png.part` files of a run killed while it
  wrote, so its crops in the directory are current; crops of other widths stay. When one of
  them cannot be removed, the width gets no crops and a warning says why, so old and new crops
  never mix. Crops end at `--timeout`, and the first crop that fails ends them for its width:
  the lines from it on have no path, a warning counts every finding shown without a crop,
  those with no box included, as `no crop for 4 of 6 findings at 390px, from a.btn on: …`, and
  the width's measurements stay. A page that stops answering after the crops keeps them too,
  with a warning that says why kit could not tell the document, such as `after kit's work,
  the page stopped answering: no answer in 6s, so a reload could not be ruled out`.

Each finding is a line that starts with its width, and with two engines the engine:

```
390 overflow 31px: section.pricing +31, div.table +15
390 clipped: button.cta "Попробовать бесплатно" by 14px
390 wraps: a.btn "Скачать для Mac" on 2 lines
390 ellipsis: span.name "Очень длинное имя пользователя" by 40px
390 contrast: span.badge "Paid" 2.9:1, needs 4.5:1
390 orphan: h2.title "Ваш ассистент для работы с кодом" ends with "кодом"
390 target: a.terms "Terms" 18x16
390 tiny text: p.legal "Все права защищены" 11px
390 cls 0.14 (load 0.09, scroll 0.05): div.hero 0.09 at load, img.banner 0.05 at 1800px
390 .card: div.card 16,320 328x210  font-size: 16px; padding: 24px
1440 no problems
```

Problems make `kit probe` exit 1:

- overflow: `scrollWidth − clientWidth` of the page, as in the warning of `kit shot`, with the
  outermost boxes and runs of text past the end edge of the viewport and how far they go,
  largest first (`p "https://…" +334` is a long URL). Fixed boxes do not count, nor does the
  content of a container that scrolls or clips sideways, except an absolutely positioned box
  whose containing block is outside it, which escapes the clip. The body's `overflow-x` belongs
  to the viewport, so `overflow-x: hidden` on `body` alone still shows the overflow. A
  `::before` or `::after` that runs past the edge from a box inside it, with no child of the
  box past it, is named after the box (`div.card::before +40`), from the box's scroll extent
  in the box's own direction, and its crop shows the box. When both pseudo-elements are drawn,
  the one without which the box no longer passes the edge is named, and `::before/::after`
  when neither alone does; with neither drawn the box is named alone.
- cut off: with no sideways scroll, because `overflow-x` on both `html` and `body` clips the
  page, the visible boxes past the edge that hold content: text, an image, a video, a frame, a
  form control or a labelled graphic (`[role=img]`, `svg[aria-label]`)
  (`cut off by overflow-x on html and body: table +210`). Decoration (an `<svg>` or `<canvas>`
  without a label, an image with `alt=""`, a `::before` or `::after` whose content is an empty
  string or that is hidden), hidden boxes and text, and `aria-hidden` ones are left out. A
  pseudo-element counts by its own content, not by its box's text or the other one's.
- clipped: text partly cut off by the nearest container with `overflow-x: hidden` or `clip`:
  it starts inside and runs past an edge, as a nowrap link in a flex row that does not fit.
  One line per container. A box that moves between the text and the container is cut on
  purpose: a box with a running animation of its place, as a ticker, or a track of items side
  by side with a `transform` or `will-change: transform` that holds more than the container
  shows, an item wholly outside it, as a carousel. A transform on any other box (a centring
  `translate`, a `scale` for hover) does not count, nor does an animation that has finished.
  Text wholly outside the container is cut on purpose too.
- wraps: a button whose label of up to five words wraps within one run of text: a `button`, a
  `[role=button]`, or a link drawn as a button (not inline, with a background or a border all
  around). Longer text, as a question in a FAQ or a card that is a link, may wrap, and a `<br>`
  breaks a label on purpose.
- contrast: text inside a `--contrast` match under its ratio, with the ratio rounded down
  (`contrast: span.badge "Paid" 2.9:1, needs 4.5:1`). One line per box, the first 10 of all
  the selectors together.
- cls: with `--cls`, a cumulative layout shift over 0.1 as printed, Google's limit of a good
  one.
- a `--select` selector that matches nothing, and a `--contrast` or `--ax-root` one
  (`contrast .mock: no element matches`, `ax-root .menu: no element matches`).

Notes leave the exit code alone:

- ellipsis: clipped text on the lines of a container with `text-overflow: ellipsis`, which
  draws the ellipsis there (in a flex item inside it the text is clipped);
- orphan: a heading whose last line holds one word under a line of several. Only the last
  word's block counts, since a block inside the heading starts lines of its own (an inline
  block of one line sits on the heading's lines, one that wraps has lines of its own), and a
  heading with a `<br>` is broken on purpose.
- target, at widths under 600: a shown interactive element under 24×24 CSS px, WCAG 2.5.8's
  minimum, with its text or `aria-label` and its size: `a[href]`, `button`, `input` but a
  hidden one, `select`, `textarea`, `summary`, `[role=button]`, `[role=link]`,
  `[role=checkbox]`, `[role=tab]`, `[role=menuitem]` and any element with a `tabindex` of 0 or
  more. A checkbox or radio button takes the largest of its box and its shown labels' boxes,
  the `<label>` around it and those whose `for` names it. An inline target inside a run of
  text is left out, as WCAG's exception has it: a link in a sentence, with words outside any
  target on its own lines or on the line just before or after it in its block, as a link
  that wraps with only a full stop after it. Words in an inline block or a block inside the
  target's block do not count. A row of links with only `·` or `|` between them is not such a
  run. The spacing exception (a small target with 24 px free around it) is not checked.
- tiny text, at widths under 600: shown text drawn under 12 px, one line per box: the
  computed `font-size` times the smaller of the horizontal and vertical `transform` and
  `scale` of the box and the boxes around it (an inline box takes none). Text inside an
  `<svg>`, which its `viewBox` scales, is left out.
- cls: with `--cls`, a cumulative layout shift of 0.1 or less, and `cls 0` without shifts.
- contrast: how many texts inside the `--contrast` matches were not measured (`contrast: 1
  text not measured (background image, gradient, transparent or non-plain fill)`).

The checks follow the page as drawn, open shadow roots and slots included. The text checks,
the tap targets among them, leave out what is inside `[role=img]` (mockups drawn in HTML) and
`[inert]`, except `--contrast`, which measures `[role=img]`. All of them leave out hidden text and
screen-reader text: text in a box that clips its content and shows none of it, being under
2 px, cut to no area by `clip: rect(...)` (an sr-only class's `rect(0, 0, 0, 0)`, also on a
padded `<caption>`), or by a `clip-path: inset(...)` of 50% or more. `<html>` and `<body>`
never are, as an app shell's of no height with `overflow: hidden`. A width without problems
prints `no problems`, and a warning about the page (page and console errors, CSP
`securitypolicyviolation` events, a busy network) prints
once, on one line that names every width that has it (`360,390 warning: …`; with two
engines, `360,390 webkit warning: …` for one raised by one engine alone; with schemes,
`360 dark, 390 dark warning: …`). The text output shows 10 findings of a kind per width;
`--json` prints all of them, as an array with one object per width, scheme and engine:
`width`, with `--scheme` other than a single light one `scheme`, `engine` (`chromium` or `webkit`), with two engines on WebKit's objects `differs`, the text of
the width's `differs:` lines after the width, `overflow`,
`culprits`, `clipped`, `ellipsis`, `wraps`, `orphans`, `targets` (`element`, `text`,
`width`, `height`), `tiny` (`element`, `text`, `size`), `contrast` (one object per selector:
`selector`, `matched`, the count of elements it matches, `low`, with `element`, `text`,
`ratio` and `needs`, and `unmeasured`), `selected`, with `--ax` the whole tree as `ax` (`role`,
`name` uncut, `depth`, `states` and, when it has one, `value` uncut), `ax_cut: true` when
levels were left out, or the `--ax-root` selector that matches nothing as `ax_unmatched`, with
`--cls` the `cls` object (`score` and `shifts`, each with `value`, `at` in ms since the
navigation began, `phase`, `load`, `scroll` or `back`, `scroll`, the page's scroll in px or
`null` at load, and `sources`, the moved elements largest first), with `--cookie-flags`
`cookies` (`name`, `domain`, `host_only`, `path`, `secure`, `http_only`, optional
`same_site` and `session`, never values), `warnings`, and `timings` in
milliseconds as in `kit shot`, where `capture` is the measuring and `encode` is 0. With
`--crops` the findings the text shows have a `crop` field with the path.
