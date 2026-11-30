# kit skill steps: the steps file of `kit shot --steps`

`kit shot URL --steps FILE.toml` runs a scenario in one tab per width, scheme and engine. The
file is TOML: an optional `on-open = "JS"`, run on every page kit opens or follows, and a list
of `[[steps]]` (or `[[step]]`, not both), one action or check per step with the keys it takes.
A mistake in the file exits 2 before the browser starts and names the step. `kit probe URL --steps FILE.toml` runs a file without
`shot` and `save-auth` steps and measures the page its last stage leaves.

Selectors are CSS only, and they reach into open shadow roots (`x-form button`). There is no
text selector (`text=`, `:has-text()`): click by text with `click-text = "..."`, and check text
with `expect-text = "..."`, narrowed with `in = "CSS"`.

## Keys on any step

- `frame = "CSS"`, or `frame = ["#app", "#editor"]` one selector per level: the step runs in an iframe's document.
- `timeout = MS`: the own limit of a step that waits for an element, a `wait-response` or a check; others wait up to `--timeout`, checks 5 seconds. `--timeout` counts seconds: 1000 or more exits 2 with the call in seconds.
- `[[steps]]` with no keys at the end of the file are ignored; an empty one between steps exits 2, `step 4 is empty`.

## Actions

- `open = "URL"`: a URL relative to the target, ready as in a plain capture; a URL that differs only by its `#fragment` stays in the document. Steps before the first `open` run on the target.
- `wait = MS` pauses; `wait = "CSS"` waits until an element is visible.
- `wait-response = "GLOB"`, with `status = N` if it matters: waits for a response whose URL matches, since the step before started.
- `js = "..."`: the body of an async function in the page, with `kit.scheme`, `kit.width`, `kit.height` and `kit.mobile`; a value other than `undefined` prints as JSON.
- `click = "CSS"`: clicks the middle of the first match once it is visible, enabled and not covered.
- `click-text = "..."`: clicks the innermost visible element whose text contains the string, ignoring case and runs of spaces.
- `hover = "CSS"`: moves the mouse there.
- `fill = "CSS"` with `text = "..."`: selects what the field holds and types the text over it; an empty text clears it.
- `press = "KEY"`, with `on = "CSS"` to focus first: a key or a combo (`Enter`, `Control+A`, `Shift+Tab`, `Meta+K`) in the focused element.
- `select = "CSS"` with `option = "..."`: picks the option whose value or label is the text.
- `check = "CSS"`, `uncheck = "CSS"`: clicks a checkbox or radio when its state differs.
- `dispatch = "EVENT"` with `on = "CSS"`: sends a bubbling event to the element.
- `swipe = "CSS"` with `to = "left"`, `"right"`, `"up"` or `"down"`, and `distance = PX`: a touch swipe; needs `--mobile`.
- `drag = "CSS"` with `to = "CSS"`: presses on the first element, moves to the second and lets go, HTML drag and drop included.
- `pinch = "CSS"` with `scale = F`: zooms the page by F (2 in, 0.5 out); Chromium only.
- `upload = "CSS"` with `files = ["PATH", ...]`: sets a file input's files, relative to the steps file.
- `clipboard = "..."`: writes the clipboard, which `press = "Control+V"` (`Meta+V` on the Mac) pastes.
- `save-auth = "FILE"` with `--save-auth` on the command line: saves the cookies of the browsed hosts, of their site family and the Domain cookies of their parent domains (HttpOnly too) and the page's localStorage, relative to the steps file and mode 0600, for `--auth FILE` on later calls; sign in through the form (`fill`, `click`, `wait = "CSS"` for the signed-in page), then `save-auth`, at one width in one engine. The file is written once the first view ends without a failure; FILE must be where git ignores it (`runtime/`), and no value prints. A steps file with save-auth holds the password, so it must sit where git ignores it, like the session file.
- `cookies = true`: lists the tab's cookies for the browsed hosts by name and security flags (`Secure`, `HttpOnly`, `SameSite`, `path`, `domain`, `host-only`), never values.
- `scroll = "top"` or `"bottom"`: scrolls the page and every scroller; `scroll = "CSS"` brings an element to the middle.
- `reload = true`, `back = true`, `forward = true`: reloads or moves in the history; `on-open` runs.
- `viewport = "390x844"`: resizes the view for the rest of the run.
- `clock = "ISO"`: fixes the page's `Date` from this step on; `clock` steps at the start of the file act as `--clock` for the run.
- `shot = "NAME"`, with `selector = "CSS"` for one element: a capture saved as `NAME.png` in `--out`, with `-WIDTH` and `-light` or `-dark` added when there are several.
- `route = "GLOB"`: answers the matching requests from this step on with a response (`status = N`, `body = "..."` or `body-file = "PATH"`, `content-type = "..."`, `headers = { NAME = "VALUE" }`), or `abort = true`, or `delay = MS` alone to slow them or before the answer.

## Checks

A check waits up to 5 seconds until it holds, then prints `OK` or `FAIL`; a FAIL does not stop
the stage, and kit exits 1 once the views have run (a failed action stops the views after it).

- `expect-visible = "CSS"`: a match is visible.
- `expect-hidden = "CSS"`: no match is visible, or there is none.
- `expect-text = "..."`, with `in = "CSS"` and `exact = true`: the visible text of the page, or of the first match of `in`, contains the string ignoring case and runs of spaces, or with `exact` equals it.
- `expect-url = "GLOB"`: the whole URL matches; `*` within a path segment, `**` across `/`, `{a,b}` either; a relative GLOB (`#/settings`, `/search?q=x`) is resolved against the target.
- `expect-count = "CSS"` with `count = N`: the number of matches, hidden ones included.
- `expect-focus = "CSS"`: the focused element matches.
- `expect-attr = "CSS"` with `attr = "NAME"` and `value = "..."`: the first match's attribute equals the value; without `value` it exists.
- `expect-value = "CSS"` with `value = "..."`: the current value of the first match.
- `expect-clipboard = "..."`, with `exact = true`: the clipboard's text contains or equals the string.

## Runs

A failed action stops its stage, the steps up to the next `open`; the other stages go on, and
kit exits 1. The views after a view with a failed action are not run, as the same step would
fail in each after the same wait, and kit says so in one line; `kit shot --keep-going` runs
every view. `--jobs N` above 1 runs up to N views at once, each in its own tab, and every view
runs, with the output of `--jobs 1 --keep-going`: use it for scenarios that change nothing on
the server. A FAIL check stops no view.

kit follows every navigation: a step that already acted owns it, a step cut short before it
acted runs again on the new page, and `on-open` runs there. A dev server's reload shows as a later FAIL that names the navigation, so before a `shot` of a new page wait
with `wait = "CSS"` or `expect-url`. A file without `shot` steps writes no images.

## Mistakes and the form that works

kit does not translate Playwright's selectors or keys; an error names the form below, and its pointer is `kit skill steps`.
`kit shot --help-steps` prints this sheet.

- `click = "button:has-text('Save')"`, `text=Save`: write `click-text = "Save"`. Check text with `expect-text = "Saved"`, and `in = "#toast"` looks in one element. `click-text` takes no `in`: for one of several matches click a more specific CSS selector.
- `li >> nth=1`, `:nth-match(`: use `li:nth-child(2)` or a more specific selector such as `[data-id=second] button`.
- `:visible`: drop it, a step waits up to `--timeout` for its element to be visible.
- `role=button`, `xpath=`, `css=`, `internal:`, `>>`: use `[role=button]`, `#id`, `[data-testid=x]`, and `a b` for a descendant.
- `wait-text`, `contains`, `equals`: `expect-text = "..."`, with `exact = true` for equals; `wait-for` is `wait = "CSS"`.
- `pad`, `full`, `width`, `scheme`: options of the `kit shot` call (`--pad`, `--full`, `--scheme light,dark`), not keys of a step.
- `text` without `fill`, `value` without `expect-attr` or `expect-value`, two actions in one step: one action per step, so split it into steps.
