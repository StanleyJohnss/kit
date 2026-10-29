# kit commands

The specification of `kit` commands. Output, exit codes, the output directory and the lookup of
the project root follow the design rules in [AGENTS.md](../AGENTS.md). The counts in this file
come from the transcript study described there.

## Common flags and files

- `--project DIR` finds the project from DIR instead of the current directory; `--json` prints
  the results as JSON. Both go before or after the command.
- The project root is `git rev-parse --show-toplevel`, so a linked worktree is a project of its
  own; outside git it is the nearest directory with a `kit.toml`. The project name is `name`
  from `kit.toml`, else the directory of the main worktree.
- Exit code 1 means a check found problems or the operation failed; the message is on stderr.
- `kit.toml` is TOML. A file that does not parse or has an unknown key stops every command with
  exit 2. Keys:
  - `name`: the project name, for the consent key among others;
  - `[page]`: how the browser commands open the project's pages. `consent` is the cookie
    consent kit puts in `localStorage` before the page's scripts run, so the cookie banner
    stays hidden: by default `<project>:consent` = `essential`, `false` turns it off, and a
    table such as `{ key = "cookie-consent", value = "accepted" }` sets another item;
  - `[shot]`: defaults and presets of `kit shot`.
- Commands that start a browser take one of the machine's browser slots, a flock on
  `<state>/slots/browser-N.lock`, so parallel agents take turns. There are `KIT_BROWSER_SLOTS`
  slots, by default half the cores and at least 2. A command that waits for a slot says so on
  stderr and gives up after its `--timeout`.
- Chromium gets the proxy from the proxy variables without a user name and password, which it
  cannot use. On Ctrl-C, SIGTERM or SIGHUP kit closes Chromium, removes its profile and exits
  with 128 + the signal.

## kit doctor

One line per program (Chromium, ffmpeg, ffprobe, tea, git): version, path and, for Chromium,
where the path came from. Then the project (name, root, Gitea slug, `kit.toml`), the output
directory and why it was chosen, the state directory and the proxy. A missing program gets a
line with what to install, and the command exits with 3.

## kit shot — screenshots

`kit shot TARGET [flags]` takes one screenshot per width and color scheme and prints one line
per file: path, width×height in pixels, size and warnings; `--json` prints an array of `path`,
`width`, `height`, `bytes` and `warnings`. It replaces `~/dev/appdock/scripts/shot.mjs` (the
vaultly copy differs only in the consent key) and starts Chromium with the switches, emulation
and full-page sizing of Playwright 1.64, so with the same settings its captures match the
script's.

The target is a URL, `host:port/path` (kit adds `http://`) or a local HTML file, opened as
`file://` (29 scratch scripts shot logos and mockups that way, with Google fonts through the
proxy).

Flags, with what agents used in ~480 scratch scripts:

- `--width 1440,390`: viewport widths, 1440 by default. The most common widths are 1440, 390,
  1024 and 360. `--height` is 900 by default.
- `--dpr N`: by default 2 for widths under 600, else 1.
- `--mobile`: isMobile and touch (47 scripts).
- `--scheme light,dark`: `prefers-color-scheme` of each capture (31 scripts), light by default.
- `--full` captures the whole page, `--selector CSS` the first element that matches.
  `--full=false` and `--mobile=false` turn off a `full` or `mobile` from `kit.toml`.
- `--wait-for CSS` waits until an element is visible: a box that is not empty and no
  `visibility: hidden`.
- `--settle MS` is the pause after the fonts load, 400 by default (by hand, agents waited 300
  and 1500 ms most often).
- `--format png|jpeg[:Q]`: PNG, or JPEG at quality Q, 80 by default. A `.jpg` or `.jpeg`
  `--out` means JPEG. polyshop shoots its screens in JPEG q66–70
  (`~/dev/polyshop/design/qa/*.mjs`). WebP comes from `kit img convert`.
- `--slice PX` also cuts each capture taller than PX into strips of PX pixels, like
  `kit img slice`: they are listed after the capture, named `<capture>-part1`, `-part2`… and
  keep its format. A JPEG capture to slice comes from Chromium as a PNG, and kit compresses the
  capture and each strip once. kit's JPEG keeps colour at full resolution and is about 1.4 times
  larger than Chromium's at the same quality.
- `--preset NAME` takes defaults from `[shot.preset.NAME]` in `kit.toml`.
- `--timeout S`, 30 by default, bounds the wait for a browser slot, the page load and network
  idle; `--wait-for` gets at least 5 seconds more.
- `--out`: a `.png`, `.jpg` or `.jpeg` path is the file of a single capture. Any other `--out`
  is a directory; without `--out` it is `shot/` in the output directory. Several captures to a
  file name, and every capture in a directory, get `-WIDTH` before the extension, then `-dark`
  for a dark capture and `-light` for a light one when there are several schemes. In a
  directory the name starts with the URL's path: `/` at 1440 is `index-1440.png`,
  `/docs/intro/` is `docs-intro-1440.png`, and a local `my report.v2.html` is
  `my-report-v2-1440.png`. Letters, digits and underscores stay, other runs become a dash, and
  the name before the width is cut to 60 characters. Captures and strips are written like the
  results of `kit img`: through a temporary file, keeping the old file's permissions, and
  through your own symlinks only.

Each capture:

1. opens the target in a fresh browser context; cookie consent is in `localStorage` before the
   page's scripts run, so the cookie banner stays hidden;
2. waits for network idle: no requests for 500 ms in the document now shown;
3. waits for `--wait-for`, `document.fonts.ready` and `--settle`, hides the text caret and takes
   the screenshot;
4. starts over, up to three times, when the dev server reloads the page in between.

The warnings on a file's line are page errors, console errors, horizontal overflow, a network
still busy at the timeout and fonts still loading then (kit gives them at least 5 seconds). A
page with no document by the timeout, a `--wait-for` element that does not show up and a
`--selector` with no match or no size are errors: kit lists the captures already taken and
exits with 1.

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

Next, in separate PRs:

- `--clip x,y,w,h` (29 scripts) and `--all` for every match of the selector (agents iterated
  over the `[role=img]` mockups).
- `--hide SEL`, `--unstick` for a sticky header, `--freeze` and `--at MS` to freeze animations
  at a chosen moment.
- `--steps FILE` for clicks and typing step by step. The example is the Mini App scenario below.
- `--serve`, which starts the project through `kit dev`.

The Mini App scenario (box review session, the scratch `shoot.mjs` of job `6e09b2d3`): a
393×852 viewport at DPR 3 with isMobile and touch, both themes, eleven named screens. For each
screen and theme it opens `BASE/?scenario=main`, then `BASE/?s=<id>` until `networkidle`, and
runs a function in the page that sets `document.documentElement.dataset.theme`, sends
Telegram's insets (`Telegram.WebView.receiveEvent("safe_area_changed", {top: 59, bottom: 34,
left: 0, right: 0})` and `"content_safe_area_changed"` with `top: 46`) and draws a fixed layer
with the 9:41 clock and the «‹ Назад» and «⌄ ⋯» pills. Then it waits for fonts and 500 ms and
may act: click a text («Остановить шаг», «Сообщение Claude»), fill the `textarea` and click
`.send`, dispatch `input`, then wait 300–600 ms. After 200 ms more it saves `<name>-<theme>.png`;
a screen without an action is also scrolled to the bottom and saved as `<name>-<theme>-end.png`.
Errors are printed per screen.

Acceptance: `kit shot` images match `shot.mjs` images on appdock and vaultly pages (1440 and
390, `--full`), compared with `kit img diff`.

Next, with `kit img diff` of two folders: `--pages` shoots the page list of `kit.toml` (`pages`
in the `[page]` table, shared with `kit site check`) against the base URL from `--base` (later
from `kit dev`), at the widths and schemes of the settings, with today's file names, into one
folder. The scenario: shoot on main, change, shoot on the branch, diff the two folders; with
`--serve` kit starts and stops the server. It replaces acme-dashboard's `capture-app.sh` (98
runs), which stopped Studio with `pkill -f`, and `compare.mjs` (~230 runs).

## kit probe — layout measurements

`kit probe TARGET [flags]` opens the page at each width the way `kit shot` does (a fresh
browser context, cookie consent from `[page]`, network idle, `--wait-for`, fonts, `--settle`,
a fresh start when the dev server reloads the page) and measures its layout with one script in
the page. It replaces 73 scratch copies of such measurements: `measure.mjs`, `overflow.mjs`,
`probe.mjs`, `px.mjs`.

Flags:

- `--width`: 360, 390, 768, 1024 and 1440 by default (agents measured these five 8 times,
  and 1440 with 390 26 times). `--height` is 900, `--mobile` emulates a phone, and the device
  pixel ratio is 2 under 600 px, as in `kit shot`.
- `--select CSS`, repeated for more selectors: the box of every element that matches, in page
  pixels, and with `--style font-size,padding` its computed styles.
- `--wait-for`, `--settle` and `--timeout` work as in `kit shot`. A selector the browser
  cannot parse and an unknown `--style` property exit 2.

Each finding is a line that starts with its width:

```
390 overflow 31px: section.pricing +31, div.table +15
390 clipped: button.cta "Попробовать бесплатно" by 14px
390 wraps: a.btn "Скачать для Mac" on 2 lines
390 ellipsis: span.name "Очень длинное имя пользователя" by 40px
390 orphan: h2.title "Ваш ассистент для работы с кодом" ends with "кодом"
390 .card: div.card 16,320 328x210  font-size: 16px; padding: 24px
1440 no problems
```

Problems make `kit probe` exit 1:

- overflow: `scrollWidth − clientWidth` of the page, as in the warning of `kit shot`, with the
  outermost boxes and runs of text past the end edge of the viewport and how far they go,
  largest first (`p "https://…" +334` is a long URL). Fixed boxes do not count, nor does the
  content of a container that scrolls or clips sideways, except an absolutely positioned box
  whose containing block is outside it, which escapes the clip. The body's `overflow-x` belongs
  to the viewport, so `overflow-x: hidden` on `body` alone still shows the overflow.
- cut off: with no sideways scroll, because `overflow-x` on both `html` and `body` clips the
  page, the visible boxes past the edge that hold content: text, an image, a video, a frame, a
  form control or a labelled graphic (`[role=img]`, `svg[aria-label]`)
  (`cut off by overflow-x on html and body: table +210`). Decoration (an `<svg>` or `<canvas>`
  without a label, an image with `alt=""`), hidden boxes and text, and `aria-hidden` ones are
  left out.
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
- a `--select` selector that matches nothing.

Notes leave the exit code alone:

- ellipsis: clipped text on the lines of a container with `text-overflow: ellipsis`, which
  draws the ellipsis there (in a flex item inside it the text is clipped);
- orphan: a heading whose last line holds one word under a line of several. Only the last
  word's block counts, since a block inside the heading starts lines of its own (an inline
  block of one line sits on the heading's lines, one that wraps has lines of its own), and a
  heading with a `<br>` is broken on purpose.

The checks follow the page as drawn, open shadow roots and slots included. The text checks
leave out text inside `[role=img]` (mockups drawn in HTML) and `[inert]`, hidden text, and
text in a clipped box under 2 px, which is for screen readers. A width without problems prints
`no problems`, and a warning about the page (page and console errors, a busy network) prints
once, at the first width that has it. The text output shows 10 findings of a kind per width;
`--json` prints all of them, as an array with one object per width: `width`, `overflow`,
`culprits`, `clipped`, `ellipsis`, `wraps`, `orphans`, `selected` and `warnings`.

## kit img — image operations

`kit img` reads PNG, JPEG, WebP and SVG and writes PNG, JPEG or lossless WebP without Pillow,
ImageMagick or `sips`. Box has ~140 scratch copies of these operations (vaultly alone has 53
different `split.py`), the Mac has ~98 more grid scripts, and box transcripts hold 957 more
inline Pillow snippets.

- `info FILE...`: width×height and size of each file.
- `crop FILE --box X,Y,W,H` in pixels, or `--frac X,Y,W,H` in fractions of the image. A box
  outside the image exits with 2.
- `zoom FILE... --scale N` or `--width W`: nearest-neighbour when it enlarges an image of up to
  64 px, such as an icon of 16–48 px, and Lanczos otherwise; `--filter nearest|smooth` picks
  one. Lanczos works on colours premultiplied by alpha, so transparent edges get no dark
  fringe.
- `slice FILE... --height 2400 --overlap N --scale F`: strips of 2400 px were the most common,
  and pages reach ~17,000 px. A strip repeats the last `--overlap` pixels of the one before,
  and `--scale` resizes each strip. Strips that a longer image left in the same place earlier
  get a warning on the last line.
- `diff A B --threshold 24` compares pixels as they show: by their largest channel difference,
  with colours weighed by alpha, so transparent pixels match whatever colour they hide.
  Identical images print `A = B: identical`, with a warning when a picture of an earlier run
  lies where this one would go. Otherwise kit writes a picture of the difference: red where a
  pixel differs by more than the threshold, amber where it differs by that much or less, and A
  in light grey elsewhere. Images of different sizes lie over each other from the top left
  corner, and the pixels only one of them has are red. The line gives the sizes when they
  differ, the counts, their share of the pixels and the box around the red pixels. Red pixels
  exit with 1.
- Next, `diff DIR_A DIR_B` pairs the files of two folders by relative path, prints a line per
  pair as above, lists the files without a pair, and builds a sheet of the changed pairs: A, B
  and the difference under labels. Differences or unpaired files exit with 1.
- `convert FILE... --format png|jpeg[:Q]|webp`: JPEG at quality 80 by default, WebP lossless.
- `sheet FILE... --cols N --width W --labels A,B --dark` lays images out in a grid, row by row,
  each under its label: before and after, light and dark themes, frames of a video, icons. The
  labels are the file names unless `--labels` gives one per image. `--cols` is one per image up
  to 4, `--width` scales every image to W px wide (icons up to 64 px with nearest-neighbour),
  and `--dark` puts the sheet on a dark background, for dark themes and light icons. A thin
  line frames each image, so a white page stays visible on white. The type grows with the
  images, so the labels stay readable when the sheet is shown smaller. Labels use the first
  installed of Helvetica, Arial, Noto Sans, DejaVu Sans and Liberation Sans, or else the first
  system face that is not monospaced, emoji or symbols; on a machine without fonts the sheet
  has no labels and a warning says so.

An SVG input is drawn through `resvg` at the size it declares, rounded to whole pixels, and
`zoom` and `sheet` draw it at their size, in the shape it declares, rather than scale a smaller
drawing. Its text uses the system fonts, and images it links to are looked up next to it. The
results of an SVG are PNG unless asked otherwise.

Results go to `img/` in the output directory, named after the input with a suffix: `-crop`,
`-x8` or `-w720`, `-part1`, `-part2`…, `-diff`, `-sheet` after the first image, and none for
`convert`. A `--out` with an image
extension is the file for a single input (for `slice`, the name the strips start with), and
its extension sets the format; any other `--out` is a directory. The picture of `diff` and
the sheet are PNG unless `--out` names another format, and `--out` may name none of their
inputs. Without such
an `--out` a result keeps the input's format, and a JPEG input is written at quality 90. JPEG
has no transparency, so transparent pixels go on white.

kit checks every input and result before it writes a result, and exits with 2 for:

- an input that is missing or is not an image, or a path with `..` after a directory that does
  not exist;
- a result that would replace an input, also through a symlink, a hard link or, on the Mac,
  another case of the name, unless `--out` names the single input itself;
- two results with one name, or two names that turn out to be one file;
- a result with more than 100 million pixels, which kit could not read back, or more than
  WebP's 16384 or JPEG's 65535 px on a side;
- an SVG that would be drawn at more than 100 million pixels.

Results have 8 bits per channel. Each goes to a new temporary file that is then renamed, so a
failed write leaves the old file as it was. An existing file keeps its permissions without
set-id bits. A symlink of yours at the result is written where it points, also when that file
does not exist yet; somebody else's symlink is replaced. The files written before a failure are
listed before the error. `--json` prints the files, and for `diff` the sizes, the counts, the
box and the picture.

## kit gallery — options to choose from

`kit gallery FILE|DIR... [--title TEXT] [--out PATH]` puts images (PNG, JPEG, WebP, SVG) and
HTML fragments, or folders of them, on one HTML page that carries everything in itself, and
prints `PATH N options SIZE`. Show it to the owner with `show PATH`. ~40 times in nine projects
the owner asked for "10 variations… make a site with these variations, I'll look and pick". The
models are `design/brand/tools/{assemble.py,preview.mjs}` in appdock, vaultly and folio.

- Options are labelled A, B, C … (after Z come AA, AB …) in order: files as given, and a
  folder's images and HTML files by name, numbers counted (`v2` before `v10`), without kit's own
  gallery pages. An option is named by its file stem. Where stems repeat, each option is named
  by its path from the folder that holds them all (`kit gallery logos/*/mark.svg` gives
  `L01-thrown-bolt/mark`), with extensions when only those tell them apart.
- An image up to 128 px is an icon: large, and at 16, 24, 32 and 48 px, on light and on dark.
  An SVG draws `currentColor`, and the fill of a mark that sets none, in each background's ink.
  A larger SVG shows on light and on dark, a larger raster image as it is, and an HTML fragment
  in a frame as tall as its content. A fragment whose boxes grow or move with the frame's
  height, as a `100vh` hero or a bar fixed to the bottom does, or that has a fixed box that is
  not hidden, as a header, gets a frame 720 px tall to scroll in. A frame fits when it loads,
  once its fonts load and when the page's width changes. In between it grows with its content
  and takes the 720 px frame when a fixed box shows, as a dialog that opens; content that
  outgrows its fit by more than 720 px keeps the 720 px frame. A fragment carries its styles
  and images in itself.
- A card's button picks the option, and the bar at the bottom shows the choice as
  `Вариант B · L02-bitted-l/mark` with a button that copies it for the chat. The page keeps the
  choice when it reloads, for the same set of options, and follows the system's light or dark
  theme, with a button to switch.
- `--title` names the page, the folder of the first option by default. The page goes to
  `gallery/TITLE.html` in kit's output directory, or to `--out`: an `.html` file, or a
  directory for `TITLE.html` (any other name, or one that ends in `/`). A page that would
  replace an option, also through a link, exits 2.

## kit render — assets from templates

The scheme: an HTML or SVG template, a screenshot of an element after `fonts.ready` (or
`window.ready`) or a rasterized SVG, then PNG, JPEG or WebP and a check of the size limit.

Presets:

- **OG 1200×630.** In folio it is a palette PNG up to 250 KB and an error when the title is
  longer than four lines; in Sundial it is JPEG q90.
- **Email images:** 2x PNG with light and dark versions, the dimensions for `<img>` printed.
- **Cards:** WebP q86.
- **Icons:** favicon.svg with a dark scheme, 16 and 32 px, apple-touch 180, 1024.

Sources:

- `~/dev/folio/scripts/render-og.mjs`;
- `~/dev/appdock/scripts/render-email-assets.mjs`;
- `~/dev/polyshop/design/email/images*.mjs`;
- `~/dev/polyshop/design/logo/build.mjs`.

## kit film — video from an HTML scene

The scene contract of the four project renderers stays:

- `window.renderFrame(t)` draws the frame at `t` seconds as a pure function of time, and may
  return a promise; `window.assetsReady` is a promise kit awaits once; the frame is the box of
  `#stage`, which for `render` must sit on whole pixels and have the film's size;
- `film.json` next to the scene sets `width`, `height`, `duration`, `fps` (30 by default) and
  `scale` (1), and reaches the scene as `window.FILM` before its own scripts run;
- `window.CUES` and `sfx.json` set the sounds (not used yet).

`FILM` is film.json with the flags applied: `--no-captions` sets `FILM.captions = false`,
`--param KEY=VALUE` sets a dotted path such as `music.bpm=148` (the value is JSON when it parses,
else text), `--fps` sets `FILM.fps`. A scene without film.json gets its size and length from
`--param width=1920 --param height=1080 --param duration=30`. `--scale` draws at that device
pixel ratio. A missing scene, a film.json that is not an object and a film without width,
height or duration exit with 2.

**`kit film render FILM [--out F.mp4] [--fps N] [--crf 18] [--scale S] [--param K=V]
[--no-captions]`**, where FILM is the film's directory (with `scene.html`) or a scene's HTML
file, renders the film without sound:

```
$ kit film render ~/dev/polyshop/design/video/films/mac-demo --param duration=3
/Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo.mp4 1920x1080 1.2 MB
```

- for each frame `i` of `round(duration × fps)` it calls `renderFrame(i / fps)`, waits for the
  images still loading and takes a JPEG q95 screenshot of `#stage`;
- the frames go through a pipe to `ffmpeg -f image2pipe -c:v mjpeg -i -` and libx264 with
  `-preset slow -crf 18 -pix_fmt yuv420p -profile:v high -fps_mode cfr -movflags +faststart`;
  with `--scale` other than 1, `scale=W:H:flags=lanczos` brings the video back to the film's
  size. There is no glob in `-i`, no `-vsync` and no `drawtext`;
- the video is written to a hidden file next to `--out` and renamed over it when ffmpeg
  succeeds, so a failed or interrupted render leaves the old MP4; ffmpeg runs in its own
  process group and is killed with it;
- the default output is `film/NAME.mp4` in kit's output directory, NAME being the film's
  directory; `--out` must end in `.mp4`. Every 300 frames kit prints the progress to stderr;
- missing ffmpeg exits with 3 before the browser starts; an odd width or height, and a `#stage`
  whose box is not the film's width and height, exit with 2. The page's errors are printed as
  warnings after the file.

**`kit film stills FILM --at T1,T2… | --every S [--sheet] [--out DIR]`** takes the same scene
flags and saves PNG frames, `still-T.png` with T to two decimals, in `film/NAME/` of kit's
output directory or in `--out DIR`. `--every S` takes a frame every S seconds from 0 to the end.
`--sheet` also lays them out on `sheet.png`, each under its time, through `kit img sheet`'s
code, scaled to at most 480 pixels wide. A call takes 200 stills at most, and two times that
give the same file name, such as 0.501 and 0.504, exit with 2. This was the most
common run: 283 of 551 render runs in polyshop.

```
$ kit film stills ~/dev/polyshop/design/video/films/mac-demo --at 1,4.5,10 --sheet
/Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/still-1.00.png 1920x1080 728 KB
/Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/still-4.50.png 1920x1080 476 KB
/Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/still-10.00.png 1920x1080 663 KB
/Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/sheet.png 1496x326 317 KB
```

Next, in separate PRs:

- **`--jobs N`**: several tabs drawing frames side by side with a reordering window, as
  polyshop does. polyshop starts a browser per job, because screenshots of pages in one
  browser queue behind one another; this waits for the shared browser.
- **Sound**: `--music F|--no-music` and `sound [--measure]`. AAC 192k, 48 kHz; the music is cut
  so that `trackDrop` falls on the film's drop; the cues are laid on with `adelay` and
  `amix normalize=0`, then `loudnorm I=-14 TP=-1.5` and `alimiter 0.84`.
- `check --pure t,…`: the frame at time t does not change when rendered again.
- `look MP4 --at|--every [--crop --zoom --sheet]`.
- `probe MP4`: ffprobe, R128 loudness, black and frozen frames, freshness against the sources.
- `web MP4 --profile 16x9|9x16|clip --poster t`: sizes 1920:1080, 1080:1920 and 720:1280, crf
  24–28, AAC 128k, the poster through `-ss t -frames:v 1 -q:v 3`.
- Music analysis (BPM, drops).

kit launches Chromium with the switches of `kit shot` plus `--allow-file-access-from-files`,
which the Sundial, polyshop and ratecard renderers pass so that a scene can read its sibling
files. polyshop and Sundial also pass `--font-render-hinting=none`, which kit does not, so
glyph edges may differ by a hair from their renders.

Sources:

- `~/dev/Sundial/design/video/{render,soundtrack}.mjs` and `site-files.sh`;
- `~/dev/polyshop/design/video/*`;
- `~/dev/ratecard/design/video/render.mjs`;
- `~/dev/folio/scripts/render-scenes.mjs`.

## kit pr, kit issue, kit task — Gitea and the task lifecycle

Gitea goes only through `tea api --login selfhost --repo OWNER/REPO`, with the slug from
`git remote get-url origin` (`ssh://`, `git@host:` and `https://` forms); recipes and verified
endpoints are in `~/.codex/docs/gitea.md`. tea keeps the token, and kit never reads or prints
it. Without tea kit exits 3, outside git or without an origin 2. tea exits 0 on HTTP errors,
so kit reads the status line of `tea api -i` and fails with the status and Gitea's message.
Request bodies go to tea as JSON on stdin, so a body keeps its newlines and stays text. There
is no CI, so the evidence of checks goes into the PR body.

**`kit pr open --body-file F [--base main] [--title T]`** opens the current branch's PR:

- fetches the base and takes the title from the subject of the branch's first commit after
  `origin/BASE`; a branch with no such commit, a detached HEAD and the base itself exit 2;
- pushes the branch with `git push -u origin BRANCH`;
- looks through every page of open PRs for one from this repository with the same head and
  base, and updates its body (and the title, with `--title`) instead of opening a duplicate;
- prints the number, what it did, the URL and the local head SHA:

```
#12 opened http://gitea.example.com:3030/owner/toolkit/pulls/12 81d9636f54c662e699a92c315b4cbb2621fa6984
```

Agents assembled this by hand 262 times, 32 of them through JSON.

**`kit pr update N --body-file F | --replace OLD NEW | --base B`** reads the PR first and
sends its `content_version`, so a concurrent edit fails instead of being overwritten (only 65
of 157 edits by hand passed it). `--replace` refuses with exit 2 an `OLD` that is empty, not
in the body, or in it more than once, and a second `--replace`. `OLD` and `NEW` may start with
`-`, as a checklist item does (`--replace '- [ ] tests' '- [x] tests'`). `--base` combines with
either of the other two.

**`kit pr show N`** prints one line: the state (`open mergeable`, `open not mergeable`,
`merged SHA`, `closed`), the head branch and SHA, the base branch and SHA, the URL. With
`--json` it prints those fields with Gitea's names.

**`kit pr merge N --head FULLSHA [--update] [--wait] [--timeout 120]`**

- accepts only a full 40-character hex SHA, the one the agent's own checks ran on, and kit
  never fills it in from the server: 8 times the SHA was read again from the server in the
  same command, which defeated the guard, and one merge failed on an 8-character SHA. A short
  or non-hex SHA exits 2; a PR whose head on the server differs is refused with exit 1;
- with `--update`, when the base has moved past the PR's merge base, calls
  `/pulls/N/update?style=merge`, which merges the base into the branch. kit accepts the new
  head only when it is a merge commit whose first parent is FULLSHA and whose second parent is
  the base's head; anything else (another push, a rebase) carries changes nobody checked, and
  kit stops. The merge then goes in at that merge commit;
- waits for `mergeable` up to `--timeout` seconds with `--wait` or `--update` (Gitea reports
  not mergeable while it checks); without them a PR that is not mergeable is refused at once.
  A head that moves while kit waits stops it;
- merges in the repository's default merge style with `head_commit_id`, so Gitea refuses a
  head that changed in between;
- reads `merged` and `merge_commit_sha` back, fetches the base into `origin/BASE` and checks
  the commit is in it, then prints `#N merged SHA into BASE`.

28 PRs needed several attempts.

**`task start NAME`** creates a worktree (sparse checkout by the patterns in `kit.toml`; for
acme `--no-checkout` and the patterns from its AGENTS.md), sets the branch prefix and runs the
project's bootstrap (`uv sync`, `pnpm install`).

**`task land`**

- checks that the PR is merged, runs `fetch --prune`;
- deletes the remote branch only if it still exists: 13 times the deletion failed because the
  server had already deleted it;
- removes a clean worktree without `--force`, and not from inside it: 6 times that broke the
  cwd;
- deletes the local branch after checking that it is in the base, and the `runtime/<task>`
  folder.

General cleanup stays with `box-hygiene`.

**`issue`**: `show N [--comments]`, `comment N --file F`, `edit N --replace OLD NEW | --tick
TEXT`, `close N [--comment F]`, `new --title T --body-file F`. Agents wrote `issue_edit.py` 53
times.

**`issue file --title T --body-file F [--repo NAME|OWNER/REPO] [--label bug] [--to N | --new]`**
files a bug found outside the task: agents wrote about such bugs in ~78 sessions and filed an
issue in 26.

- `--repo toolkit` means `owner/toolkit`; without `--repo` the repository comes from origin.
- kit first searches the open issues by the title's words. With none similar it creates the
  issue and prints `#N created URL`. With similar ones it writes nothing, prints the candidates
  (number, title, date) and exits 1; the agent repeats with `--to N`, a comment on N, or
  `--new`.
- It sets the label when the repository has it, else warns, and appends to the body where the
  bug was found: the slug and SHA of the current project.

The auto-mode rules in `~/dev/box/setup/files/claude/settings.json` ("Solo Gitea Merges",
"Read-Only Inspection", "Finished Branch Cleanup") are written for `tea` and `git`. `kit` needs
rules of its own, in a separate box PR.

## kit dev, kit wait — local runs

**`dev start [NAME]`**

- takes the command from `kit.toml`: astro dev, next dev, vite `--strictPort`,
  `python -m http.server`;
- picks a free port under a lock and writes the log into the state directory;
- waits until the server answers over HTTP and prints the URL. `--open` opens it through
  `show --port`;
- a second `start` returns the server this worktree already runs.

**`dev stop [NAME]`** and **`dev ls`** stop and list the servers.

Today 46 of 87 background starts never checked readiness. Agents waited 486 times with `curl`
and 296 times with an `until grep` loop over a log.

**`kit wait`** waits for one thing, checking again every 200 ms, and gives up after `--timeout S`
seconds (30 by default):

- `--url U [--status N]`: the URL answers with status N (200 by default), after redirects. The
  request goes through the proxy variables like curl, and `NO_PROXY` keeps localhost direct;
- `--port P`: 127.0.0.1 or ::1 accepts a TCP connection on P;
- `--file F [--contains TEXT]`: the file exists, and holds the text;
- `--pid N`: the process has exited; a zombie counts as exited.

A request or connection attempt takes at most 5 seconds. When the thing is ready, kit prints
one line with what it saw and how long it took:

```
$ kit wait --url http://localhost:4321/
http://localhost:4321/ answered 200 OK after 2.2s
$ kit wait --file runtime/dev.log --contains "ready in" --timeout 5
kit: runtime/dev.log: gave up after 5s: no "ready in" in 2 KB
```

On timeout it exits with 1 and names the last thing it saw: the status that came back, the
connection error, a missing file or a process still running. When the deadline cuts the last
request short and it times out, kit names what the attempt before it saw. `--json` prints
`target`, `ready`, `seconds` and `last` in both cases. `--status` without `--url` and
`--contains` without `--file` exit with 2.

## kit site check — site checks

Walks the pages from the sitemap or from `kit.toml`. For each page it checks:

- a 200 response;
- no `pageerror` and no console errors;
- no horizontal scroll at 360 and 390;
- accessibility by axe WCAG 2.2 AA, without the `[role=img]` mockups and sandboxed frames, as
  in `~/dev/appdock/scripts/axe.mjs`. axe-core is embedded in the binary and runs in the page;
- texts: dashes, forbidden words from `kit.toml` («бета», «демо», «макет»), identical blocks on
  a page, the header links of a one-page site.

`--live URL` also checks noindex and robots, the sitemap, OG images, TLS and redirects. The
model tests are `~/dev/appdock/tests/{smoke,a11y}.spec.ts`.

## kit test --changed — test selection

Stages are a table in `kit.toml`: command, path glob, profile, weight. The stages whose paths
the changes against the base touch are run. Also:

- `--all`, `--rerun-failed`, `--keep-going`;
- a summary and logs on disk;
- a flock slot.

Models: `~/dev/acme-dashboard/scripts/verify.py` (2,225 lines, 38 stages) and box's `suite.sh`
wrappers (flock, a temporary HOME, a log, an exit marker).

## kit sessions — transcripts

`kit sessions` only reads: it searches and counts the transcripts of Claude Code and Codex.
About 4,000 commands in ~500 sessions read transcripts, ~1,300 of them inline Python that wrote
a parser again.

- **`sessions grep PATTERN [--since 14d] [--project NAME] [--in prompts|replies|commands|output]`**
  prints the matches newest first, one line each: time, project, short session id, role and a
  fragment of ~160 characters. It prints 50 lines by default, then the count of the rest.
- **`sessions cmds [--since] [--project] [--match REGEX]`** groups shell commands by program and
  subcommand (`git diff`, `tea api`, `kit shot`) with their count, share of errors and output
  size. With `--match` it prints the matching commands per day and project, and three examples.
- **`sessions scripts [--since] [--project]`** lists the agents' scratch scripts, written with
  Write or a heredoc into `/tmp`, a scratchpad, `runtime/` or a job folder, grouped by name
  without digits (`shot`, `split`, `crop`, `measure`), with their run counts: the second half of
  the adoption check.

The sources are every `*.jsonl` under `projects/` of each Claude Code folder (`~/.claude`,
`~/.claude-2`, `CLAUDE_CONFIG_DIR`), session subfolders included and a file reached through
symlinks counted once, and `~/.codex/sessions/**/*.jsonl` and `.jsonl.zst`. The Mac holds
9.6 GB of Claude transcripts and 1 GB of Codex, box 7.5 GB and 153 MB. Token usage is left out:
box has it (`claude-usage`, usage in `box-info`), design rule 14.

The formats:

- Claude puts `tool_use` (`id`, `name`, `input`) in assistant lines and `tool_result`
  (`tool_use_id`, `content`, `is_error`) in user lines, and a `timestamp` on every line. After
  a resume the same line can appear in several files, so a call counts once by its id.
- Codex lines are `{"type":"response_item","payload":...}`. Shell is a `function_call` named
  `exec_command` (JSON arguments `cmd` and `workdir`), with its output in
  `function_call_output` ("Process exited with code N", "Wall time"). Newer sessions wrap calls
  in a `custom_tool_call` named `exec` whose input is JS with one or more
  `tools.exec_command({"cmd": ...})`, and `custom_tool_call_output` has no exit code. Files
  created by `apply_patch` show as `*** Add File: PATH`.

## kit replace — text in files

`kit replace` changes multi-line text in files without a heredoc, `sed -i` or a scratch script.
`sed -i` and `perl -i` appear in ~8,900 commands, ~270 scratch scripts have `edit` in their
name, and box's worktree isolation refused `sed` with a computed value 76 times.

- **`kit replace PATH... (--old TEXT | --old-file F) (--new TEXT | --new-file F) [--count N]
  [--regex]`** replaces the old text with the new; `--regex` reads the old text as a regular
  expression.
- **`kit replace DOC.md --section '## Heading' --new-file F`** replaces the section from the
  heading to the next heading of the same or a higher level.

A PATH is a file, a folder (only its files under git) or a quoted glob that kit expands itself,
since zsh fails on a glob without matches.

All or nothing: kit checks every file first. When the matches are not as many as expected
(`--count N` for all files together; without it, at least one in each named file), it writes
nothing, prints the count per file and exits 1. Otherwise it prints `path: N` per changed file
and a total, and writes each file through a temporary file that keeps its permissions, like
`kit img`.

## kit ssh run, kit deploy

**`ssh run ALIAS SCRIPT [--out F] [--timeout S]`**

- only reads by default;
- changes go through `--write` or a separate subcommand, so that auto mode can tell them
  apart: the classifier refused 80 commands, 37 of them on remote hosts;
- the script goes through stdin (`bash -s`, `python3 -`) with `BatchMode=yes`, and the output is
  saved.

`ssh run` is built and merged on its own, before `deploy`.

**`deploy`**:

1. an archive of what is committed (`git archive`);
2. upload and unpack into `releases/<stamp>-<sha>`;
3. an atomic switch (`current.next` and `mv -Tf`);
4. a health check;
5. the last N releases kept, and a rollback.

Models: `~/dev/ratecard/deploy/deploy.sh`, `~/dev/verifio/docs/deployment.md`,
`~/dev/box/setup/push-to-server`. Only the owner runs a deploy; a merge needs a review at
`xhigh` first.
