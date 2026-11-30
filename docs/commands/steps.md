# kit shot --steps — scenarios

`kit shot TARGET --steps FILE` runs a scenario in one tab per width and scheme, prints its
checks and saves the captures the file names. `kit probe TARGET --steps FILE` runs the same file without
`shot` and `save-auth` steps and measures the page it leaves ([probe.md](probe.md)). With two engines it runs whole in each, and
every line names the engine after the view, `OK 390px webkit step 4 (…)`. The file is TOML:
an optional `on-open` script and a list of `[[steps]]` (or `[[step]]`; a file with both is a
TOML error), one action or check each. The example is the Mini App screens of a box review
session (the scratch `shoot.mjs` of job `6e09b2d3`, eleven screens in both themes, of which
three are here):

```toml
# kit shot http://localhost:5173/ --steps miniapp.toml --width 393 --height 852 --dpr 3
#   --mobile --scheme light,dark
on-open = """
document.documentElement.dataset.theme = kit.scheme;
Telegram.WebView.receiveEvent("safe_area_changed", { top: 59, bottom: 34, left: 0, right: 0 });
Telegram.WebView.receiveEvent("content_safe_area_changed", { top: 46, bottom: 0, left: 0, right: 0 });
"""

[[steps]]
open = "?scenario=main"

[[steps]]
open = "?s=chat"
[[steps]]
wait = 500
[[steps]]
shot = "chat"
[[steps]]
scroll = "bottom"
[[steps]]
shot = "chat-end"

[[steps]]
open = "?s=running"
[[steps]]
click-text = "Остановить шаг"
[[steps]]
wait = 300
[[steps]]
shot = "stopped"

[[steps]]
open = "?s=compose"
[[steps]]
fill = "textarea"
text = "Привет"
[[steps]]
dispatch = "input"
on = "textarea"
[[steps]]
click = ".send"
[[steps]]
wait = ".message.sent"
[[steps]]
shot = "sent"
```

The selectors of actions, `wait` and checks match in the document and in every open shadow
root, as Playwright's do, the document's matches first: a space, the descendant combinator,
and `>` cross from an element at the top of a shadow root to its host, so `x-form button`
finds a button in the shadow root of `x-form`, while `+` and `~` stay inside one tree.
`click-text` finds text in open shadow roots too.

`frame = "CSS"` runs a step in the document of the first iframe that matches, of the page's
origin or another: `js`, `wait = "CSS"`, the checks of elements and text, and the steps that act
on an element (`press` only with `on`). `frame = ["#app", "#editor"]` names a frame inside a
frame, one selector per level from the page down. The step waits, within its own limit, for the
frame to show up and commit and load its own document, and scrolls a frame that still shows the
blank document while it asks for another into view once, so a `loading="lazy"` one loads; the
step's selectors, its script and `kit` read the frame's document;
clicks, hovers, drags, swipes and pinches land on the page at the point the frame shows, and
fail when that point is off the screen or another element of a parent document covers it there,
`the frame's element stayed covered by div#modal`. A frame that does not show up fails the step,
`no frame with #editor showed up`, or for a check prints FAIL, and so does a frame of another
site that Chromium runs in a process of its own, which kit cannot reach; WebKit runs every frame
in the page's process. The output names the
frame, `step 3 (click "#save" frame "#app")`. A step whose frame loads a new document before the
step acted runs again in it.

The actions:

- `open = URL`: a URL relative to the target. The page is ready as in a plain capture: network
  idle, `--wait-for`, `--wait-js`, fonts and `--settle`. A URL that differs from the page's
  only by its `#fragment` (`open = "#/settings"` in a hash-routed app) stays in the same
  document: the page's `hashchange` handlers run, and there is no load or network wait. Then
  `on-open` runs.
  The steps before the first `open` run on the target, opened the same way; a file that starts
  with `open`, after its leading `clock` and `route` steps if any, does not load the target.
- `wait = MS` pauses; `wait = "CSS"` waits until an element is visible.
- `wait-response = "GLOB"`, with `status = N` (200 to 599) if the status matters, waits until a
  response of the page or the frames in its process whose URL matches GLOB, read as in
  `expect-url`, came after the step before it started, or since the page opened for a stage's
  first step; a redirect, such as a form POST's 303, and a response a `route` gives count, and a
  frame Chromium runs in a process of its own is not seen. So `click` and then
  `wait-response = "**/api/save"` waits for the request the click made, even one that answered
  before the wait began. It is a wait, not a check: a miss fails the step and names the last five
  responses, `no response with status 200 matched since the step before started; the last ones:
  http://localhost:4321/api/save 500`.
- `js = "..."`: the body of an async function run in the page, with `kit.scheme` (`light` or
  `dark`), `kit.width`, `kit.height` and `kit.mobile`; `on-open` is the same. The step waits for the
  function up to `--timeout`, and its exception fails the step. A value other than `undefined` prints on a line
  as JSON, `390px step 7 (js): {"rows":3}`, cut to 200 characters (whole with `--json`), so a
  step can act and then print what the page shows.
- `click = "CSS"` clicks the middle of the first match once it is visible, enabled, scrolled
  into view and neither covered by another element nor off the screen, as Playwright's click
  waits; a link that wraps onto two lines gets the middle of its first line. Enabled means
  that neither the element nor the button, checkbox or radio it sits in (across shadow roots)
  is `:disabled`, and when one of them is a native control or has a role that Playwright lets
  `aria-disabled` disable (button, link, checkbox, menuitem, option, tab, textbox, row, group
  and the rest of its list), that neither the element nor an ancestor has
  `aria-disabled="true"` (a nearer `aria-disabled="false"` ends the search).
  `click-text = "..."` clicks the innermost visible element whose text contains the string,
  ignoring case and runs of spaces. `hover = "CSS"` moves the mouse there the same way, and
  does not wait for an enabled element.
- `fill = "CSS"` with `text = "..."` focuses the field, selects what it holds and types the
  text over it, so the page gets its input events; an empty text clears the field.
- `press = "Enter"` presses a key (Enter, Tab, Escape, ArrowDown, a letter…) or a combo of
  Control, Shift, Alt and Meta with one, joined with `+` (`Control+A`, `Shift+Tab`, `Meta+K`),
  in the focused element, or in the element of `on = "CSS"` after focusing it. Shift with a
  letter or a symbol gives the shifted key of a US keyboard: `Shift+a` types `A`, `Shift+1`
  types `!`. On the Mac a key carries the editing commands of Playwright's macEditingCommands,
  as Chromium there edits text by them: `Meta+A` selects all, `Meta+Z` and `Shift+Meta+Z` undo
  and redo, `Meta+ArrowLeft` goes to the start of the line, `Alt+Backspace` deletes a word.
- `select = "CSS"` with `option = "..."` picks the option of a select whose value or label is
  the text, with input and change events, once the select is enabled and holds the option
  enabled. `check = "CSS"` and `uncheck = "CSS"` click a checkbox or radio (an input, an
  element with its role and `aria-checked`, or the label of such an input) only when its state
  differs and once it is enabled as `click` means it, and fail when the click did not change
  it within the step's `timeout = MS` from the click, 5 seconds by default, so a page that
  sets `aria-checked` after a request passes; a click that navigates, as on a checkbox whose
  change submits its form, is done.
- `dispatch = "input"` with `on = "CSS"` sends a bubbling event to the element.
- `swipe = "CSS"` with `to = "left"`, `"right"`, `"up"` or `"down"` touches the visible element
  and moves the finger that way in ten moves a frame apart, centred on its middle, over
  `distance = PX` (CSS pixels, at any zoom) or 3/4 of its width or height, kept inside the
  screen, then lifts it: touch and pointer events, as a carousel or a sheet takes them. It
  needs `--mobile`, which gives the page touch.
- `drag = "CSS"` with `to = "CSS"` brings the second element into view when it is shown (one
  the page shows only on the press need only exist), then the first one, presses the mouse in
  the middle of the first, finds the second again, moves there in ten moves and lets go, as
  Playwright's `dragTo` does; a move that fails lets go where the mouse got to. Each element
  scrolls only when its middle is off screen or covered, first to the nearest edge, then to
  the middle; inside a `frame` it scrolls to the middle. A page that scrolls under the pressed
  mouse starts no HTML drag, so when the second element, measured after the press, would
  scroll (off screen or covered, inside a `frame` also where the frame shows it, or not shown
  yet), the mouse first moves toward it 48 CSS pixels on the longer axis, past the 40 WebKit
  wants on one axis for a link, which it counts on the screen, so at a zoom below 1 the move
  is 48 screen pixels (120 CSS pixels for a phone page zoomed out to 0.4). When the edge of
  the screen is closer, the move goes toward the middle of the screen, then straight down,
  up, right or left; the direction is from the first element's middle measured after the
  press, which a scroll on the press may have moved. A `frame` that left the page after the
  press fails the step at once. That starts the drag, and only then the second element scrolls into view
  and the ten moves go to it. The press point is placed on the screen once, before the button
  goes down, and every later move and the release go from there, inside a `frame` too, so a
  step that fails after the press lets go where the mouse got to. A `draggable` element's HTML
  drag goes on as `dragenter`, `dragover` and `drop` with the data its `dragstart` set.
- `pinch = "CSS"` with `scale = F` pinches at the middle of the visible element until the
  page's zoom changed by F (2 zooms in, 0.5 out), with or without `--mobile`. Chromium only:
  WebKit's protocol has no pinch gesture, so with `--engine webkit` it exits 2.
- `upload = "CSS"` with `files = ["PATH", ...]`, relative to the steps file, sets the files of
  a file input, shown or not, once it is enabled; the input gets its input and change events.
  Several files need its `multiple`, or the step fails.
- `clipboard = "..."` writes the text to the clipboard, which a paste then types:
  `press = "Control+V"` on Linux, `press = "Meta+V"` on the Mac. A file with `clipboard`,
  `expect-clipboard`, or a `js` step or `on-open` that reaches the clipboard (see `--jobs`
  below) lets its pages read and write it, as a user who allowed it would, and empties it at
  the start of each view. The browser has one clipboard for all its tabs, so another kit run in
  the same browser at the same time may overwrite it. WebKit lets
  only a script run from a user gesture use the clipboard, so there only `clipboard`,
  `expect-clipboard` and a `js` step or `on-open` whose script contains `clipboard` run as
  from one. A `dispatch` whose handler uses the clipboard does not; the page's own script can
  use it in the handler of a click.
- `save-auth = "FILE"`, relative to the steps file, saves the tab's session for `--auth` on
  later calls, and runs only when the command line has `--save-auth`, so a call that writes a
  session says so; a steps file with the step exits 2 without it. kit saves, as Playwright's
  storage state, the cookies of the session hosts, HttpOnly ones included, and the
  localStorage of the current page's origin, which it takes from the browser's URL of the
  tab. The session hosts are those `--auth` uses: the target, the pages the steps file opens
  and the current page, with their site family (docs/commands.md), so the cookies of
  `api.example.com` come along from `app.example.com`. Other sites' cookies, as a third-party
  frame's, and partitioned cookies but those kept under a session site, saved as plain
  cookies unless the same cookie is there unpartitioned too, are left out and counted. A
  session site is a session host's registrable domain by the Public Suffix List kit carries,
  as Chromium computes a site, so a name the list does not know falls under its last two
  labels (`app.corp.internal` under `corp.internal`); an IP address, `localhost` or a public
  suffix is its own site. The Domain cookies of the session hosts' parent domains that
  `--auth` takes, as an SSO sets on `example.com`, are saved too. kit
  keeps the session in memory until the view ends with every step and check passed in one
  tab, then writes a file of mode 0600 from its creation beside FILE and renames it over
  FILE, so a failed or restarted view, or one where a fresh tab without the session took the
  place of a tab that stopped answering, leaves the old FILE as it was, and no run leaves a
  half-written or readable file; such a view says why save-auth wrote nothing and fails
  (exit 1). A saved
  session prints `1440px step 5 (save-auth "session.json"): saved session to session.json: 4
  cookies for panel.example.com, localStorage of https://panel.example.com`, with no name or
  value. As with `--auth`, kit exits 2 (3 without git) inside a git repository that does not
  ignore FILE or kit's temporary file beside it (`.kit-PID-N.tmp`, so keep FILE in an ignored
  folder such as `runtime/`), and on a FILE that names a folder or no file. A steps file with
  save-auth holds the password, so it must sit where git ignores it, like the session file.
  With several views or engines only the first view of the first engine writes, and the
  others skip the step without a line; still, run a sign-in at one width in one engine, since
  each view signs in again and a site that ends earlier sessions at a new sign-in would end
  the saved one. A tab with no cookie or localStorage item fails the step, and so does a page
  whose localStorage cannot be read or that navigates while kit reads it: wait for the
  signed-in page before it. localStorage belongs to an origin, port included: `--auth` gives
  a loopback origin's items, as a dev server's, to the one loopback target of that host at
  another port, so a later `--serve` run gets them. A sign-in through a form, then a capture
  behind it:

  ```toml
  # kit shot https://panel.example.com/login --width 1440 --steps runtime/signin.toml --save-auth
  [[steps]]
  fill = "#email"
  text = "agent@example.com"

  [[steps]]
  fill = "#password"
  text = "..."

  [[steps]]
  click = "button[type=submit]"

  [[steps]]
  wait = "#dashboard"

  [[steps]]
  save-auth = "session.json"
  # kit shot https://panel.example.com/settings --auth runtime/session.json
  ```

  A session an API sign-in returns as `{name: value}` goes to `--auth` as it is.
- `cookies = true` lists the tab's cookies for the browsed hosts (the target, pages the steps
  file opens, the current page and their site family plus kept parent-domain cookies, as in
  `save-auth`) by name and security flags only (`Secure`, `HttpOnly`, `SameSite=…`, `path=…`,
  `domain=…`, `host-only`), sorted by name, domain and path. Cookie values are never read,
  stored or printed. It is read-only, works in Chromium and WebKit and in `kit probe --steps`,
  prints one line per cookie (`1440px step 3 (cookies): session (Secure, HttpOnly, SameSite=Lax, path=/, domain=panel.example.com, host-only)`)
  or `no cookies`, and exits 2 on `cookies = false`.
- `reload = true`, `back = true` and `forward = true` reload the page or move in its history;
  the new page is ready as after `open`, and `on-open` runs. A move within the document, such
  as back to a `#fragment`, waits for no load.
- `viewport = "390x844"` resizes the view for the rest of the run: later captures, `kit.width`
  and `kit.height` take the new size.
- `scroll = "bottom"` or `"top"` scrolls the page and every element that scrolls vertically;
  `scroll = "CSS"` brings a visible element to the middle of the viewport. Scrolls and the
  scroll of a click happen at once, also on pages with `scroll-behavior: smooth`.
- `shot = "NAME"` takes a capture the way `kit shot` does (`--full`, `--selector`, `--pad`,
  `--clip`, `--format` and `--slice` apply; `--all`, `--hide`, `--unstick`, `--freeze`, `--at`
  and `--freeze-scripts` do not go with `--steps`) and saves `NAME.png` in the `--out`
  directory. Several widths add `-WIDTH` and several schemes `-light` or `-dark`, so the
  example writes `chat-light.png`, `chat-dark.png`, `chat-end-light.png` and so on. With
  `selector = "CSS"` the step waits until the document's first match is visible, then
  captures it in place of `--selector` and `--clip`, so one
  page load gives shots of different elements (Sundial's design/ui/shoot.mjs took ~20).
- `clock = "ISO"` fixes the page's `Date` from this step on, as `--clock` does and with its
  formats. The `clock` steps at the start of the file, before any other step, act as
  `--clock` for the whole run, the last one winning, so the first page already sees the
  moment; with `--clock` or `[page] clock` also set, kit prints `kit: warning: the steps
  file's leading clock replaces --clock` (or `[page] clock`). A later `clock` step sets the
  moment at once in the current document and its same-origin frames (a frame whose content
  security policy refuses `eval` keeps its clock), and in every later document of the tab,
  where its script runs after kit's own (the clock, consent and `storage`) and before the
  page's; it replaces the moment of an earlier `clock` step, and a failure to remove the
  earlier step's script is a warning line. On a document that has no clock yet, because
  neither `--clock` nor a leading `clock` step set one, the step installs the clock there:
  `performance.now()` and the timestamps of `requestAnimationFrame` start again from 0, and
  the timers the page set before the step can no longer be cleared by the page. A leading
  `clock` step or `--clock` avoids that. When kit starts the view over in a fresh tab, the
  steps run again.
- `route = "GLOB"` answers the tab's requests whose URL matches GLOB, from this step on and
  across later opens, as Playwright's `page.route` does; GLOB reads as in `expect-url`. Of the
  routes that match a request the newest answers, and a request no route matches goes to the
  network. The `route` steps at the start of the file, before any other step, are in the tab
  before its first page and `[page] setup` load. The answer:
  - a response, with any of `status = N` (200 to 599, 200 by default), `body = "..."` or
    `body-file = "PATH"` (relative to the steps file, read when kit reads the file),
    `content-type = "..."` and `headers = { NAME = "VALUE" }`. The Content-Type is
    `content-type`, else the type of `body-file`'s extension (`application/json` for
    `.json`), else a `Content-Type` in `headers`; a body gets a `Content-Length` unless
    `headers` holds one. A cross-origin response needs the route's own CORS headers, such as
    `Access-Control-Allow-Origin`;
  - `abort = true`: a network error, `net::ERR_FAILED`;
  - `delay = MS` alone: the request goes to the network after the pause. With a response or
    `abort`, the pause comes before it.

  A delayed request does not keep the network busy while it waits, so the page is ready, and
  a `shot` takes its loading state, without waiting for it; a request the load event waits
  for, such as an image in the HTML, still holds up the load. Once a tab has a route, kit
  turns its cache off, as Playwright does, so cached requests reach the routes too. kit
  answers a CORS preflight itself only when the newest route matching its URL mocks or aborts:
  a 204 that allows the origin, method and headers it asks for, and the request after it then
  meets the route. The server answers every other preflight, such as one no route matches or
  one a `delay`-only route matches. data: and blob: URLs, requests a service worker answers
  and the rare request or preflight Chromium pauses without a network id, which network idle
  could not count, never reach a route. After every view, kit prints
  `warning: step 3 (route "**/api/feed"): answered no request` once for each
  `route` step that ran but answered or delayed no request, with `view` null in `--json`
  (`answered no request in webkit` per engine when two run); a
  route step that a failed step before it kept from running gets no warning, and the requests
  of an attempt that kit started over in a fresh tab do not count. A loading state:

  ```toml
  [[steps]]
  route = "**/api/feed"
  delay = 5000
  [[steps]]
  open = "/feed"
  [[steps]]
  shot = "feed-loading"
  ```

A step waits up to `--timeout` for its element to be visible; `dispatch` and `upload` only for
it to exist. `timeout = MS` in a step that waits for an element (`press` only with `on`, `shot`
only with `selector`), in a `wait-response` or in a check, sets its own limit. `[[steps]]`
tables with no keys at the end of the file are ignored; one between steps exits with 2,
`a.toml: step 4 is empty`. A mistake in the file exits with 2 before the browser starts and names the
step, `miniapp.toml: step 4: one action per step, not click and shot`, or for a key TOML does
not know its line; so do a key or combo `press` does not know, a blank `click-text` or
`expect-text`, a `clock` that is not such a date or time, a `timeout` on `open`, `wait = MS`,
`js`, `shot` without `selector`, `reload`, `back`, `forward`, `viewport`, `clock`, `route`,
`clipboard`, `save-auth`, `cookies`,
`scroll = "top"`/`"bottom"` or a `press` without `on`, two captures that write one file, a
`swipe` without `--mobile` or with another `to`, a `distance` or `scale` not above 0, an
`upload` file kit cannot find, a `save-auth` FILE in a missing folder, one git would commit or no file name, a blank `expect-clipboard` without `exact = true`, a
`route` GLOB that `expect-url` would refuse, a `route` with no answer, `abort` with a response
key, `body` with `body-file`, a `body-file` kit cannot read, a status outside 200 to 599, a
header name that is not a token, a control character other than tab in a header value or
`content-type`, a response key without `route` (`status` goes with `wait-response` too), a
`wait-response` GLOB that `expect-url` would refuse, a `frame` on a step that takes none, a blank
frame selector or `frame = []`, `selector` without `shot`, a `--timeout` too long for the
stages, an `--out` file name and a target that is not a
URL. A selector the browser cannot parse exits with 2 once the browser has started, before any
step runs: `menu.toml: step 3: div!: not a valid CSS selector`. A file with no `shot` step writes
no images and needs no `--out`. Names that
differ only in case write one file on the Mac, and with `--slice` and one view the capture
`a-part1` and the first strip of `a` do. A step that fails stops its stage, the steps up to the
next `open`; the other stages go on, and kit lists the captures and exits with 1, one
line per failed stage. The views run one after another, and the views after one with a failed
step (a FAIL check is a finding and does not count) are not run: a step that could not act fails
the same way, after the same wait, in the next width or scheme. kit lists them after that view's
lines as `390px light, 390px dark: not run after the failure at 1440px light (--keep-going runs
every view)` (each view's lines name its scheme, light too, when the run has both; `--json`: one `skipped` line per view
with its own `view`), and the run exits with 1. `--keep-going` runs every view.

`--jobs N` above 1 runs up to N views at once, each in a tab of its own under a browser slot
(see `--jobs` in shot.md), for scenarios that change nothing on the server: one `--steps` run
makes the same requests in each view, so a scenario that logs in, posts or resets state would
see the views' changes in the middle of its steps. Every view runs then, as with `--keep-going`,
and the lines, files, warnings and exit code are those of `--jobs 1 --keep-going`, in the
views' order. The views that start together each check the selectors first, so a bad one
stops them before any writes a capture. An error that stops the run, as a bad selector, ends
the list before its view, as with `--jobs 1 --keep-going`: the views after it that are under
way stop and close their tabs, and kit deletes the captures of those that ran beside it, which
the list leaves out, with a warning naming a file it could not delete. Without `--jobs` the
views take turns, as `--jobs 1`. Steps that use the clipboard, which the tabs share, take their
views one at a time and still run every view, with a note on stderr: a `clipboard` step, an
`expect-clipboard` check, a `press` that copies, cuts or pastes (Control or Meta with C, V or X,
Shift or Control with Insert, Shift with Delete), and a `js` step or `on-open` that names
`clipboard` (as `navigator.clipboard`) or calls `execCommand` with `copy`, `cut` or `paste`. A
page's copy button or own script, `--wait-js` or `[page] init` reaches the clipboard without
such a step: give such a scenario `--jobs 1`. Each view counts its own route hits, so `route`
steps run at once too.

Two engines run each in turn, and a failure in the first does not keep the second from
running. Failed stages read: `393px dark, step 8 (click-text "Остановить шаг"): no element with the
text "Остановить шаг" showed up`, or `... is there but stayed hidden` for an element that
exists; a failed `on-open` names the open it followed, `393px, on-open after step 5 (open
"/chat")`.

kit follows every navigation of the main frame during the steps, whether a link, a form, a
script or a dev server started it: a step that already acted (clicked, hovered, typed, pressed,
dispatched, selected, checked, swiped, dragged, pinched, uploaded, ran its `js` or moved in the
history) owns the navigation, and kit
waits until the new page is ready as after `open`, runs `on-open` and goes on with the next step,
while a step cut short before it acted, such as a check, `wait = "CSS"` or a click still waiting
for its element, runs again on the new page; so does a step that fails before it acted while a
navigation is pending, such as a capture the navigation broke off. A page that navigates again
while kit waits for it is followed too, and `on-open` runs only on the page where it stops; more
than five navigations in a row, or five that cut one step short before it acted, fail the step
with their URLs. A dev server's reload that loses the page's state therefore shows up as a later
check or step that fails, and its message ends with the last navigation of the stage: `FAIL
390px step 6 (expect-text "Saved"): the text is "Draft" (after the page navigated to
http://localhost:4321/ during step 5 (click "button.save"))`, and a failed step the same way,
`390px, step 6 (click "#send"): no element with #send showed up (after the page navigated to
... during step 5 (...))`. A navigation that brings no page, such as a `mailto:` link, changes
nothing: a step it cut short runs again on the same page. After a step that acts, kit waits 50
ms for its navigation to start, and with WebKit up to 2 s more while the page has announced it
is leaving (its `beforeunload` still running), so the steps that run before a later navigation
starts see the page it replaces, as a loading state does: before a `shot` of the new page, wait
for it with `wait = "CSS"` or `expect-url`.

`on-open` runs again on each page where kit's following stops, once per page, and not on the
pages of a chain that navigated on while kit waited for them. A navigation that is pending when
`on-open` returns is followed, and `on-open` runs on its page. A navigation kit cannot follow starts the
view over in a fresh tab, up to three times, and deletes the captures of the attempt it cut
short: one that cuts `on-open`'s own script short, one that starts while the page of an `open`
loads, and one that starts after the stage's last step and the wait for its navigation. The
line names the URL and when it came, `the page navigated to http://localhost:4321/ during
on-open after step 4 (click "a")`, and follows the stages that failed before it.

A page that stopped answering (see "Common flags and files" in docs/commands.md) fails the step
or `open` that found it, and the next stage opens in a fresh tab instead of waiting on the hung
one. That tab gets the routes the old one had, `clipboard`, the last `clock` step's moment and
`[page] setup` again, but not the cookies and storage the stages before left, and a warning
says so: `warning 390px: step 5 (open "/feed"): the page stopped answering, so kit opened this
in a fresh tab, without the cookies and storage of the stages before`.

In the example appdock's invite form moves to the code page once its API answers:

```toml
# kit shot "localhost:4321/account/invite/?token=sample-invite-token" --steps invite.toml
[[steps]]
fill = "#invite-password"
text = "sample-password-1"
[[steps]]
press = "Enter"
[[steps]]
expect-url = "**/account/verify/"
[[steps]]
back = true
[[steps]]
expect-visible = "#invite-form"
# OK 1440px step 5 (expect-visible "#invite-form"): form#invite-form.acct-form "Work email…"
```

## Checks

A check waits up to 5 seconds (or its `timeout = MS`) until it holds, then prints one line,
`OK` or `FAIL`, with the view, the step and what kit saw. A failing check does not stop its
stage. Selectors of checks reach into open shadow roots as those of actions do, and visible
means what `wait = "CSS"` waits for: a box wider and taller than zero and no `visibility:
hidden`, or for an element with `display: contents`, which has no box, a visible child element
or text, as Playwright decides.

- `expect-visible = "CSS"`: a match is visible. FAIL says `no match` or `2 matches, all
  hidden`.
- `expect-hidden = "CSS"`: no match is visible, or there is none. FAIL names the visible one,
  `button.inner "Save" in the shadow root of x-form`.
- `expect-text = "..."`, with `in = "CSS"` for the first match instead of the page: the visible
  text contains the string, ignoring case and runs of spaces as `click-text` does; with
  `exact = true` the whole visible text, runs of spaces as one and case kept, equals it. The
  text of open shadow roots follows the element's own in both forms, not where its host
  stands (`Total due 12 €` for `Total <x-price> due` with `12 €` in its shadow root), and a
  hidden `in` element has none. FAIL prints the first 120 characters of the text searched.
- `expect-clipboard = "..."`: the clipboard's text contains the string, or with
  `exact = true` equals it, as `expect-text` compares; a copy button's text, a `clipboard`
  step's or a cut's. FAIL prints the first 120 characters of the clipboard.
- `expect-url = "GLOB"`: the page's whole URL matches GLOB as Playwright's `page.route` and
  `waitForURL` read it. `*` matches within a path segment, `**` across `/`, `**/` any number
  of whole segments and `{a,b}` either word; `\` escapes the next character, and `?` and the
  rest are literal. A GLOB that starts with `*` or names an about:, data:, chrome:, edge: or
  file: scheme stays as it is (`**/checkout?step=*`); any other is resolved against the target
  with its glob characters kept and its literal text, inside `{a b,c}` and `\ ` too,
  percent-encoded as the browser does, so `expect-url = "#/settings"` checks a hash route,
  `./*/edit` a page under the target's folder and `/search?q=hello world` the encoded URL. An
  escaped `\?` still starts the query. Only GLOB's own text is a glob: braces or backslashes in
  the target's URL match themselves. These exit 2:
  - a nested or unmatched brace;
  - a GLOB the target cannot resolve, such as any relative GLOB on `about:blank`, where
    Playwright would match the text as it is;
  - a `{…}` group or escape that reaches from the host into the path, or holds `?` or `#` in
    the path or `#` in the query;
  - non-ASCII text in a host with glob characters (write it in punycode).

  FAIL prints the URL.
- `expect-count = "CSS"` with `count = N`: the number of matches, hidden ones included, as in
  Playwright's `toHaveCount`. FAIL prints the count.
- `expect-focus = "CSS"`: the focused element matches, looking through open shadow roots and
  same-origin frames; a shadow host or frame that holds the focus matches too. FAIL describes
  the focused element, or says nothing is focused.
- `expect-attr = "CSS"` with `attr = "NAME"` and `value = "..."`: the first match's attribute
  equals the value; without `value` the attribute exists. `expect-value = "CSS"` with
  `value = "..."`: the current value of the first match, a form control, or as text a number
  such as an `li`'s.

The example checks vaultly's header menu, which appdock's scratch `interact.mjs` checked by
printing `isVisible()`, `aria-expanded` and `document.activeElement`:

```toml
# kit shot http://127.0.0.1:4329/ --steps menu.toml --width 1440
[[steps]]
click = "[aria-controls=menu-product]"
[[steps]]
expect-attr = "[aria-controls=menu-product]"
attr = "aria-expanded"
value = "true"
[[steps]]
expect-visible = "#menu-product"
[[steps]]
press = "Escape"
[[steps]]
expect-hidden = "#menu-product"
[[steps]]
expect-focus = "[aria-controls=menu-product]"
# OK 1440px step 6 (expect-focus "[aria-controls=menu-product]"): button.nav-trigger "Product"
```

The lines come in the order of the run, captures among them; page errors, console errors and
CSP `securitypolicyviolation` events of a view follow its lines once each as
`warning 1440px: page error: ...` (or `csp violation: ...` / `csp report-only: ...`). With one view at a
time and no `--json`, as `--steps` runs by default, each step's lines print as the step ends, so
a later failure or an outer kill leaves those of the steps before it; a reload that makes kit
run the view again voids them with `warning 1440px: the page reloaded, so the 2 lines above from
it do not count`, one per reload with the lines that reload voided, an error that stops the
run ends them with `warning 1440px: the run failed, so the 2 lines above from it do not count`,
and a `save-auth` line that the view's end leaves unwritten
prints again as its `save-auth wrote nothing` warning. The last line counts
the checks, `4 OK, 1 FAIL`, and any FAIL makes kit exit with 1, after every view ran unless a failed step stopped the views after it. `--json`
prints the captures and a `{result, view, step, action, text}` object per line, with `result`
`ok`, `fail`, `value`, `warning`, `skipped`, `saved` (a `save-auth` line) or `cookie` (a
`cookies` line, with a `cookie` object of `name`, `domain`, `host_only`, `path`, `secure`,
`http_only`, optional `same_site` and `session`, never a value), and `view` null for the unused-route warnings, which
follow every view's lines.

## Errors that name the form that works

Agents arrive with Playwright's selectors and keys, and kit does not translate them: an error in
a steps file says what the file wrote and what kit takes in its place. Every one exits with 2
before the browser starts, except a selector the browser cannot parse, and its usage pointer is
`kit: see kit skill steps`, not the sheet of the command typed. An unknown key names its step
by the table that holds it (`[[steps]]`, comments and spaces in the header allowed) and its
line; a key in a stray top-level table after the steps, such as `[page]`, is named by its line
alone.

- **Playwright's selector syntax** in any selector of a step (`click`, `wait`, `frame`, `in`, a
  check's selector): `:has-text(`, `:text(`, `:text-is(`, `:text-matches(`, `:contains(`,
  `text=`, `internal:text`; `nth=` and `:nth-match(`; `:visible`; `role=`, `id=`, `css=`,
  `xpath=`, `data-testid=`, `internal:`, a leading `//` and `>>`. The check reads the
  selector with what is inside its quotes blanked, so `[title="a >> b"]` and `[role=button]`
  are CSS and pass. The error names the selector and the step that takes its place:
  `click-text = "Save"` for a click by text and `expect-text = "Saved"` with `in = "CSS"` for
  a text check (`click-text` has no `in`: to pick one of several matches, click a more
  specific CSS selector); the Nth match is a CSS structural selector such as
  `.row:nth-child(2) button` or a more specific one; `:visible` needs nothing, since every
  step waits up to `--timeout` for its element to be visible.
- **An unknown key** reports the step and line, `a.toml: step 3 (line 12): unknown key
  `wait-text`. Use expect-text = "…", which waits for the text`. The keys agents write have a
  known equivalent: `wait-text` and `contains` for `expect-text`, `equals` for `expect-text`
  with `exact = true`, `wait-for` and `wait-selector` for `wait = "CSS"`, `sleep` for
  `wait = MS`, `goto` and `visit` for `open`, `type` and `input` for `fill` with `text`,
  `screenshot` for `shot`, `eval` for `js`, `assert` and `exists` for `expect-visible`,
  `expect-gone` for `expect-hidden`, `key` and `enter` for `press` (`enter` with `on`), `focus` for
  `click`, since `expect-focus` only checks. `pad`, `full`, `width`, `dpr`,
  `mobile` and `scheme` are options of the `kit shot` call, which the error says. For any
  other key the closest known key within a few edits is offered (`clik`: `click`), and a key
  spelled with an underscore (`click_text`) is told its dash form. A top-level key other than
  `on-open` and `steps` gets the same answer. `[[step]]` is read as `[[steps]]`.
- **A pairing error** (`text goes with fill`, `fill needs text`, `value goes with expect-attr
  and expect-value`, `in`, `exact`, `count`, `option`, `to`, `files`, `scale`, `selector`,
  `on`) adds a step that works, in a few lines of TOML. `text` without `fill` also says that a
  click by text is `click-text` and a text check `expect-text`. `one action per step` and `no
  action` end with a two-step example.

`kit steps` and `kit shot-steps` are not commands: they exit with 2 and name
`kit shot URL --steps FILE.toml`; `--help` and `-h` on them print the same hint. `kit shot
--help-steps`, `kit site --help-steps` and `kit site check --help-steps` (hidden, also
`--steps-help`, with `--json` as `kit skill steps --json`; `kit site` takes no steps file) print
the steps sheet of `kit skill`, the grammar in one page. The flag goes right after `site` or
after `check`: `kit site --help-steps check URL` and `kit site status --help-steps` exit with 2.
The hint and the sheet need no project: a broken kit.toml around the directory does not stop
them.
