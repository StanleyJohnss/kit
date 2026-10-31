# kit commands

The specification of `kit` commands. Output, exit codes, the output directory and the lookup of
the project root follow the design rules in [AGENTS.md](../AGENTS.md). The counts in this file
come from the transcript study described there.

## Common flags and files

- `--project DIR` finds the project from DIR instead of the current directory. `kit sessions`
  also takes a project's name: its `grep`, `cmds` and `scripts` read the transcripts of that
  project, else of the project around the current directory, and with `--all` (or outside any
  project) of every project. `--json` prints the results as JSON. Both go before or after the
  command, and for `kit run` before its program.
- The project root is the nearest directory with a `kit.toml` from the current directory up to
  the worktree root (`git rev-parse --show-toplevel`), else the worktree root, so a linked
  worktree is a project of its own and a folder of a monorepo, such as `landings/sundial`, can
  be one with its own `kit.toml`. A `kit.toml` git ignores, such as one in `runtime/`, does not
  count, and when `git check-ignore` fails, none below the worktree root counts: kit warns,
  naming the `kit.toml` it skipped, and uses the project at the worktree root.
  Outside git the root is the nearest directory with a `kit.toml`. The project name is `name`
  from `kit.toml`, else the directory of the main worktree, or a sub-project's own directory. What belongs to the repository works from the worktree root in a sub-project too:
  `kit pr`, `kit issue`, `kit task` (its worktrees, branches and `runtime/NAME/`), the tree
  state `kit pr` checks, and the transcripts `kit sessions` reads. The project's settings, the
  dev server's and test stages' directory and `runtime/kit/` are the sub-project's.
- Exit code 1 means a check found problems or the operation failed; the message is on stderr.
- `kit.toml` is TOML. A file that does not parse or has an unknown key stops every command with
  exit 2, except `kit doctor`, which reports it, `kit sessions`, which does not read it,
  `kit dev serve`, which does not look for a project, and the other commands that never read
  it, which print a warning, so a stray broken `kit.toml` in a folder does not stop them:
  `kit pr`, `kit issue`, `kit init`, `kit replace`, `kit img`, `kit gallery`, `kit run`,
  `kit ssh`, `kit wait`, `kit dev stop`, `kit dev ls` and `kit film`. Keys:
  - `name`: the project name, for the consent key among others;
  - `[page]`: how the browser commands open the project's pages. `kit shot` (`--steps`
    included), `kit probe` and `kit site check` put in place before the page's scripts run
    (`kit render` takes none of it, since a template is not one of the project's pages):
    - `consent`, the cookie consent item in `localStorage`, so the cookie banner stays hidden:
      by default `<project>:consent` = `essential`, `false` turns it off, and a table such as
      `{ key = "cookie-consent", value = "accepted" }` sets another item;
    - `storage`, more `localStorage` items, set after consent at the start of every document,
      so a page that changes them gets kit's values back on its next load;
    - `cookies`, session cookies with the path `/` for the origin of each http or https page
      kit opens, set before it loads, and Secure on https and loopback origins. Names that
      start with `__Secure-`, `__Host-` or `__Http-`, in any case, work only there: on another
      plain-http origin `kit shot`, `kit probe` and `kit site check` exit 2 before the browser
      starts (`__Host-sid needs https or a loopback host, not http://example.test`). Names
      that start with `__Http-` or `__Host-Http-` are HttpOnly, so the page's scripts don't
      see them;
    - `reduced_motion = true`, `prefers-reduced-motion: reduce`; the `--reduced-motion` flag of
      `kit shot`, `kit probe` and `kit site check` turns it on, `--reduced-motion=false` off;
    - `clock`, the moment the page's `Date` stands at, as Playwright's `clock.setFixedTime`
      fixes it: `2026-09-14`, `2026-09-14T12:00`, `2026-09-14T12:00:30.5` or the same with `Z`
      or an offset such as `+03:00`. A time without an offset, and a date alone at midnight,
      are local to the page's time zone. `Date.now()`, `new Date()` and `Intl.DateTimeFormat`
      without a date return that moment for good, while timers, `requestAnimationFrame` and
      `performance.now()` run on. The clock is Playwright 1.63's own script
      (`vendor/playwright-clock/`), installed in every document before its scripts. Workers
      and cross-site iframes keep the real clock. `kit site check` still reads the real
      response status. `--clock ISO` of `kit shot`, `kit probe` and `kit site check` overrides
      the key, `--clock=false` turns it off;
    - `timezone`, the page's time zone instead of the machine's, a name of the tz database
      such as `Europe/Moscow` or `UTC`, as Playwright's `timezoneId` sets it; `--timezone TZ`
      overrides it, `--timezone=false` turns it off. Unlike `TZ=`, it keeps the shared Chromium;
    - `locale`, the page's locale instead of the browser's, a BCP 47 tag such as `de-DE` or
      `ar`, as Playwright's `locale` sets it: `navigator.language` and `navigator.languages`,
      `Intl` and the `Accept-Language` header of the page's requests follow it, while the
      user agent and its client hints stay the browser's own. It covers the page and the
      frames in its process; cross-site iframes, workers and popups keep the machine's
      locale. `kit site check` sends the same `Accept-Language` from its HTTP client
      (robots.txt, sitemaps, `--live`). `--locale TAG` overrides it, `--locale=false` turns it
      off. Unlike `LANG=`, which starts a Chromium of its own, it keeps the shared Chromium;
    - `init`, the project's script, run in every document before the page's own scripts and
      after kit's (the clock, consent and `storage`), as the body of
      `((kit) => { INIT })({ scheme, width, height, mobile })`: `kit.scheme` is `light` or
      `dark` from `--scheme`, the rest is the view the tab opened at. Box's early theme script
      reads `localStorage.theme`, so `init = "localStorage.setItem('theme', kit.scheme)"`
      makes `kit shot … --scheme dark` show its dark theme. `init_file`, a path from the
      project root, holds the script instead; both, or a file kit cannot read, exit 2. An
      exception in it is a page error;
    - `setup`, a list run in the target's fresh tab before the target, on http and https
      targets only. A string is a path, relative to the
      target, or a URL that kit opens and waits for until the network is idle, without
      `--wait-for`, `--wait-js` or `--settle`, as acme Studio's `"/?studio=reset"`; kit
      follows up to three navigations the page starts by itself and reads the status of the
      page it lands on. Its load warnings and page errors print as warnings after
      `[page] setup: PATH:`, and `kit site check` counts them as warnings, not problems of the
      target. A table
      `{ request = "/api/v1/session/locale", method = "PATCH", body = "…", headers = { … } }`
      is a `fetch` kit runs in the page opened before it, to a path relative to the target,
      with the browser's cookies (`credentials: "include"`); `method` is `GET` by default. A
      request to another origin than that page's needs that server's CORS answer, credentials
      allowed, and its cookies count as third-party, so keep requests on the page's origin.
      An entry that is neither a path nor an http or https URL, and a first entry that is a
      request, which has no page to run in, exit 2 before the browser starts. A page or
      request answered outside 200 to 299 fails the capture with exit 1,
      `[page] setup: /reset: the server answered 500`, and so do a page that does not load or
      whose network is still busy at `--timeout`, and a request without an answer within it;
      the message gives the time the entry had, `no answer within 12s (--timeout 30s, less
      what came before)`. A page still navigating after three navigations is
      a reload. The target then opens with a new navigation, even when it differs from the
      last setup page only by its `#fragment`. `kit shot` runs the list before each capture's
      target, and with `--steps` once per tab before the first `open`; `kit probe` and
      `kit site check`, `--serve` included, before each page and width. When the page
      reloads and kit starts over in a fresh tab, up to three attempts, the list runs again,
      unless an attempt already sent a request other than `GET`, `HEAD` or `OPTIONS`: kit
      sends such a request once and fails the capture instead.

    A value in `storage` or `cookies` that is not a string exits 2 naming its key, and so does
    a cookie Chromium would refuse on any origin: `;` or an ASCII control character (a tab
    too) in its name or value, a space at their ends, `=` in its name, more than 4096 bytes of
    name and value, or an empty name with a value that is empty, holds `=` or starts with one
    of the prefixes above. So does a `clock` that is not such a date or time from
    1970-01-02 on. A `timezone` missing from `/usr/share/zoneinfo` (on the Mac also
    `/var/db/timezone/zoneinfo`) exits 2 only in the commands that use it, and so does a zone
    Chromium itself refuses, once the first page opens; `kit site check` stops there too. A
    `locale` that is not shaped as a language tag (2 to 8 letters, then subtags of 1 to 8
    letters or digits after `-`, so `th-TH-u-nu-thai` passes) or that Chromium refuses exits 2
    the same way:

    ```toml
    [page]
    storage = { "acme.locale" = "en", "verifio:lang" = "en" }
    cookies = { site_consent = "all" }
    reduced_motion = true
    clock = "2026-09-14T12:00Z"
    timezone = "Europe/Moscow"
    locale = "de-DE"
    init = "localStorage.setItem('theme', kit.scheme)"
    setup = [
      "/?studio=reset",
      { request = "/api/v1/session/locale", method = "PATCH", body = '{"locale":"en"}', headers = { "content-type" = "application/json" } },
    ]
    ```

    `hide` is a list of CSS selectors `kit shot` hides on every capture, as with `--hide`. `pages`
    lists the project's page paths, such as `["/", "/pricing/"]` or `["/?scenario=main"]`, for
    `kit site check` and `kit shot --pages`, or is `"sitemap"`, the pages of the site's
    sitemap; any other string exits 2. `pages` in `[dev.servers.NAME]` takes its place for that
    server;
  - `[shot]`: defaults and presets of `kit shot`;
  - `[dev]`: the dev server of `kit dev`, its `command` and `ready` path, and
    `[dev.servers.NAME]`, more servers of the same shape with their own `pages`;
  - `[deploy]`: the host, directory and checks of `kit deploy`;
  - `[db]`: the `container`, `host`, `os_user`, `database` and `user` of `kit db query`;
  - `[site]`: the settings of `kit site check`: `forbidden`, the words it reports in visible
    text, `allow`, the phrases they may stand in, `exclude`, the selectors whose text it skips,
    `dashes`, whether it reports dashes, `widths`, the widths it checks, `indexable`,
    whether search engines may index the live site (by default `true`), `skip`, the browser
    checks it leaves out, `script`, a project's own check run in each page, and
    `[[site.expect]]`, the status and headers paths of the live site must answer;
  - `[task]`: the branch prefix, sparse patterns, bootstrap, worktrees directory and, in a
    repository without an origin, the base branch of `kit task`;
  - `[test.NAME]`: the stages of `kit test`;
  - `[slots]`: `locks`, the lock files of the project's own scripts that `kit slots` lists,
    relative to the project root; a glob such as `runtime/locks/*.lock` matches files, and
    skips `.git`, `node_modules` and `target` directories its wildcards would enter.
- The browser commands share one Chromium per machine, one per executable, switches (the proxy
  among them) and rendering environment: `TZ`, `LANG`, `LANGUAGE`, `LC_*` and `FONTCONFIG_*`,
  which Chromium takes from the command that starts it, so a command with other values gets a
  Chromium of its own. Chromium gets no `TMPDIR`, which may lie in a job's directory that goes
  away while Chromium runs on. The hash is FNV-1a, so kit builds from any Rust release name the
  same browser. The first command starts it through the hidden `kit browser-keeper`, which
  skips the project lookup, leads a process group of its own with Chromium in it and has the
  pidfile `<state>/pids/browser-<hash>.json`. Chromium writes its DevTools endpoint into its
  profile, `<state>/browser/<hash>/profile/DevToolsActivePort`, and later commands connect
  there. They connect one at a time under the flock `<state>/browser/<hash>/launch.lock`, so
  two never start two browsers. A keeper that is gone, or a Chromium that does not answer, is
  replaced: kit stops its process group, Chromium with it, removes the profile and starts
  anew; a signal still stops the command while it waits for that. Chromium also dies with a
  keeper that was killed outright: on Linux at once, on the Mac within a second, through a
  watchdog the keeper forks into its group. A keeper whose Chromium exits removes the profile
  and its pidfile and exits too. It first writes Chromium's exit status into
  `<state>/browser/<hash>/exited`, so a command waiting for a Chromium that exits at start
  fails within a second with that status. Chromium's output is in
  `<state>/browser/<hash>/chromium.log`, which the keeper empties when it passes 16 MB.
- Each command works in browser contexts of its own, a fresh one per page, and disposes them
  when it ends; it never closes the shared Chromium. A command that is killed outright loses
  its connection, and Chromium disposes its contexts by itself.
- Idle shutdown: a command holds a shared flock on `<state>/browser/<hash>/use.lock` while it
  is connected and sets the file's time when it lets go. The keeper checks every second; when
  nobody holds that lock or `launch.lock` and the file's time is `KIT_BROWSER_IDLE` seconds
  old (default 120, read by the command that starts the keeper), it ends Chromium (SIGTERM,
  then SIGKILL after 5 s), removes the profile, the log, `use.lock` and its pidfile, and exits;
  the empty `launch.lock` stays, since a command may already hold it open. The next command
  starts a new Chromium, which takes about a second. An idle Chromium takes about 140 MB.
  A command that starts a Chromium also removes the other `<state>/browser/<hash>/`
  directories unused for 7 days: no keeper runs for them, nobody holds their `launch.lock`
  or `use.lock`, and neither the directory nor anything directly in it changed in that time.
  Under its `launch.lock` it renames each to `<hash>.removing-<pid>-<nanos>`, lets go of the
  lock and removes that; a command that opened that lock meanwhile sees the file gone once
  it gets the lock and makes the directory again. A leftover `.removing-` directory whose
  process is gone, or older than 7 days, goes at the next sweep. The sweep runs on a thread
  beside the start and never fails or delays the command.
- Commands that use the browser take one of the machine's browser slots, a flock on
  `<state>/slots/browser-N.lock`, which bounds the commands, and so the tabs, in the shared
  Chromium at once; `kit film render --jobs N` takes one per tab. There are `KIT_BROWSER_SLOTS` slots, by default half the cores and at
  least 2. A command that waits for a slot says so on stderr and gives up after its
  `--timeout`, exiting with 1.
- `kit film render`, `film web` and `film probe` take one of the machine's video slots,
  `<state>/slots/video-N.lock`, for their x264 encode or full decoding pass, and cap ffmpeg's
  decoder, filters (`-filter_threads`) and encoder at `-threads` of the cores divided by the
  slots. There are `KIT_VIDEO_SLOTS` slots, by default an eighth of the cores and at least 1
  (box: 2 slots of 8 threads). `render` takes its video slot before its browser slots, so no
  two commands hold one kind and wait for the other. `film look`, `music` and `sound` take
  none: they decode a frame or only audio.
- Chromium gets the proxy from the proxy variables without a user name and password, which it
  cannot use. On Ctrl-C, SIGTERM or SIGHUP a command disposes its browser contexts and exits
  with 128 + the signal.
- Chromium is `KIT_CHROMIUM`, else the newest Playwright build (the headless shell first),
  else the system Chrome. WebKit is `KIT_WEBKIT`, a build's `pw_run.sh`, else the newest
  complete `webkit-<build>` in the Playwright cache: `PLAYWRIGHT_BROWSERS_PATH`, else
  `~/.cache/ms-playwright` on Linux and `~/Library/Caches/ms-playwright` on the Mac. A
  `KIT_CHROMIUM` or `KIT_WEBKIT` that is not an executable file counts as missing.

## kit doctor

One line per program (Chromium, WebKit, ffmpeg, ffprobe, tea, git, psql, docker): version, path and, for
Chromium and WebKit, where the path came from. WebKit's version is the build number from its
directory's name, because running `pw_run.sh` starts a browser. Then the project (name, root,
Gitea slug, `kit.toml`; `sub-project of TOPLEVEL` and `sub_project_of` in `--json` for a
sub-project), the output directory and why it was chosen, the state directory and
the proxy. A missing program gets a line with what to install, and the command exits with 3.
WebKit, psql and docker are optional: a missing one gets `missing (optional)` and
`"optional": true` in `--json` but no exit 3; a command that needs it exits 3 itself.

## kit shot — screenshots

`kit shot TARGET [flags]` takes one screenshot per width and color scheme and prints one line
per file: path, width×height in pixels, size and warnings; `--json` prints an array of `path`,
`width`, `height`, `bytes` and `warnings`. It replaces `~/dev/appdock/scripts/shot.mjs` (the
vaultly copy differs only in the consent key) and starts Chromium with the switches, emulation
and full-page sizing of Playwright 1.64, so with the same settings its captures match the
script's. With `--engine webkit` it takes them in Playwright's WebKit build as well or instead.

The target is a URL, `host:port/path` (kit adds `http://`) or a local HTML file, opened as
`file://`, or over loopback with `--css` (29 scratch scripts shot logos and mockups that way, with Google fonts through the
proxy).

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
the server, kit waits until it answers and leaves it
running; otherwise it starts it as `kit dev start` does, waits up to 120 seconds for it, and
stops it when the command ends, after a failure, Ctrl-C, SIGTERM or SIGHUP too; kit then exits
with 128 + the signal. One line on stderr says which:

```
$ kit shot --pages --serve --out /tmp/pages
kit: web http://localhost:44451/ ready after 0.2s, kit stops it after the run
/tmp/pages/index-1440.png 1440x900 12 KB
/tmp/pages/pricing-1440.png 1440x900 13 KB
```

`--pages --serve --compare REF` shoots the pages of this worktree and of commit REF and compares
them, in place of acme-dashboard's `capture-app.sh` (98 runs) on two checkouts and
`compare.mjs` (~230 runs). kit adds a detached worktree of REF under its state directory, with
the `[task]` sparse patterns and bootstrap commands of `kit.toml` as `kit task start` does, and
starts the same server there, from this worktree's `kit.toml`, on a port of its own. It shoots
every page with the same flags into `OUT/current/` and `OUT/<REF>/` (REF as a file name:
`main~3` is `main-3`), after removing the PNG and JPEG files an earlier run left there and in
`OUT/diff/`. The two sides are shot at once in the one browser, a context per page, when two of
the machine's browser slots are free right away; otherwise kit waits for one, as other runs do,
and shoots the sides one after the other. It compares the two folders as
`kit img diff DIR_A DIR_B` does, with the pictures and `sheet.png` of the pages that differ in
`OUT/diff/`. It prints that comparison's lines instead of the captures, after
the lines of the captures that carry warnings, such as an HTTP 404 (with `--json` those go to
stderr as `kit: warning:` lines), and exits 1 when pages differ. When a capture fails, the
other side stops after the capture it is taking; kit lists the files both sides wrote, current
first, and exits with the error, and with the other side's error too when both failed,
comparing nothing. OUT is `--out`, by default `shot/compare-<REF>/` in the output directory.
kit then stops the servers it started and removes the worktree (`git worktree remove --force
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
server fails to start there, kit stops what it left running first; when that stop fails, they
stay with it and kit says so. This worktree's files and checkout stay as they were. A run
killed with SIGKILL leaves its worktree, `worktrees/HASH-PID` in kit's state directory, and the
server there. Each run holds a lock on `worktrees/HASH-PID.lock` while its worktree lives, and
the next `--compare` run, before it adds its own, sweeps each folder whose pid does not run, or
runs a process started after the run's files were written, and whose lock it takes at once (so
a run in another PID namespace keeps its own): it stops the bootstrap group the run recorded in
`worktrees/HASH-PID.group`, in case its leader is gone too, as kit ends it (SIGINT, SIGTERM at
3 s, SIGKILL at 5 s; a group kit may not signal, as with a sudo child, is left with a warning,
and one still there 2 s after SIGKILL keeps its record and its worktree for a later sweep),
stops the servers that run there, removes their logs and locks, and removes the worktree from the
repository its `.git` file names, or the folder when git cannot; a folder without a `.git` file
goes, with this repository's entry for it. `--compare` without `--pages` and `--serve`, with
`--sheet`, `--look` or `--slice`, whose images would be compared as pages, outside git, with a
REF that is not a commit or with kit's state directory inside the worktree exits with 2, as
other usage errors do, before kit makes the output folders or starts a server.

```
$ kit shot --pages --serve --compare main~4
kit: web http://localhost:34205/ ready after 7.0s, kit stops it after the run
kit: pnpm install --frozen-lockfile
kit: web at main~4 http://localhost:42939/ ready after 7.6s, kit stops it after the run
.../compare-main-4/diff/account-sign-in-1440-diff.png 1440x900 19 KB  261317 of 1296000 pixels (20.16%) differ by more than 24, box 0,14 1440x886; 885110 more by 24 or less
.../compare-main-4/current/pricing-1440.png = .../compare-main-4/main-4/pricing-1440.png: identical, 1440x900
...
.../compare-main-4/diff/sheet.png 2232x9906 2.8 MB
kit: 10 of 50 pairs differ, 0 files have no pair
```

While a command uses a server it started, other starts of that server in the worktree, `kit dev
start` and another `--serve`, wait for it to end, up to their `--timeout` (120 seconds for
`--serve`); a server a `kit` killed with SIGKILL left behind is reused by the next `--serve`
and stopped with `kit dev stop`. A target that is not a path on the server, such as one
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
  captures with the same engine's, and `--steps`). Both run one after the other under one
  browser slot, Chromium first: kit closes its contexts in the shared Chromium, which stays
  running under its keeper until it idles, and then starts WebKit. A failed capture or step in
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
  `--timezone TZ` sets its time zone, such as `Europe/Moscow`, as `clock` and `timezone` of
  `[page]` do, in every mode (`--pages`, `--serve`, `--compare` and `--steps` included);
  `--clock=false` and `--timezone=false` turn the keys off. Agents shot pages at a fixed date ~114 times
  with scratch scripts (`clockshot.mjs`): acme's member Studio at `2026-09-14T12:00Z` shows
  «14 сент.» where today's date shows «Сегодня».
- `--locale TAG` sets the page's locale, such as `de-DE` or `ar`, as `locale` of `[page]`
  does, in every mode: `navigator.language`, `Intl` and `Accept-Language` follow it, for
  pages that pick their language from the browser, such as verifio's Arabic redirect.
  `--locale=false` turns the key off.
- `--full` captures the whole page, `--selector CSS` the first element that matches.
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
    starts with `.`, such as `/.env` or `/.git/HEAD`, gets 404. Nothing is written beside the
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
  for network idle (a page with a long poll never gets there, and has a warning), then for
  fonts and `--settle`, before it hides, unsticks or scrolls anything. A frame drawn from the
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
  saves the captures it names; see "Steps" below.
- `--timeout S`, 30 by default, bounds the wait for a browser slot, the page load and network
  idle; `--wait-for` and `--wait-js` get at least 5 seconds more.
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
   CORS preflights has been in flight for 500 ms since it came. Favicons, event streams,
   WebSockets and the requests of workers do not count, and the requests of the documents
   it replaced end when it comes;
3. waits for `--wait-for`, `--wait-js`, `document.fonts.ready` and `--settle`, stops the
   page's scripts with `--freeze-scripts` and waits for network idle, fonts and `--settle`
   again, hides the text caret and the `--hide` elements, unsticks with `--unstick`, then for
   each screenshot scrolls to the match with `--selector`, freezes the animations with `--freeze` and takes it;
4. starts over, up to three times, when the dev server reloads the page in between.

The warnings on a file's line are page errors, console errors, horizontal overflow, a network
still busy at the timeout, fonts still loading then (kit gives them at least 5 seconds) and a
page that stopped answering after the captures, so that a reload could not be ruled out. A
page with no document by the timeout, a tab that stopped answering before the page opened
(`URL stopped answering in Ns`), a page that failed to load (with Chromium's network error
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

### Steps

`kit shot TARGET --steps FILE` runs a scenario in one tab per width and scheme, prints its
checks and saves the captures the file names. With two engines it runs whole in each, and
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
  function, and its exception fails the step. A value other than `undefined` prints on a line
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
- `drag = "CSS"` with `to = "CSS"` presses the mouse in the middle of the visible element once
  the second one can be reached, brings that one into view, moves there in ten moves and lets
  go, as Playwright's `dragTo` does; a move that fails lets go where the mouse got to. A
  `draggable` element's HTML drag goes on as `dragenter`, `dragover` and `drop` with the data
  its `dragstart` set.
- `pinch = "CSS"` with `scale = F` pinches at the middle of the visible element until the
  page's zoom changed by F (2 zooms in, 0.5 out), with or without `--mobile`. Chromium only:
  WebKit's protocol has no pinch gesture, so with `--engine webkit` it exits 2.
- `upload = "CSS"` with `files = ["PATH", ...]`, relative to the steps file, sets the files of
  a file input, shown or not, once it is enabled; the input gets its input and change events.
  Several files need its `multiple`, or the step fails.
- `clipboard = "..."` writes the text to the clipboard, which a paste then types:
  `press = "Control+V"` on Linux, `press = "Meta+V"` on the Mac. A file with `clipboard` or
  `expect-clipboard` lets its pages read and write the clipboard, as a user who allowed it
  would, and empties it at the start of each view. The browser has one clipboard for all its
  tabs, so another kit run in the same browser at the same time may overwrite it. WebKit lets
  only a script run from a user gesture use the clipboard, so there only `clipboard`,
  `expect-clipboard` and a `js` step or `on-open` whose script contains `clipboard` run as
  from one. A `dispatch` whose handler uses the clipboard does not; the page's own script can
  use it in the handler of a click.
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
only with `selector`), in a `wait-response` or in a check, sets its own limit. A mistake in the file exits with 2 before the browser starts and names the
step, `miniapp.toml: step 4: one action per step, not click and shot`, or for a key TOML does
not know its line; so do a key or combo `press` does not know, a blank `click-text` or
`expect-text`, a `clock` that is not such a date or time, a `timeout` on `open`, `wait = MS`,
`js`, `shot` without `selector`, `reload`, `back`, `forward`, `viewport`, `clock`, `route`,
`clipboard`,
`scroll = "top"`/`"bottom"` or a `press` without `on`, two captures that write one file, a
`swipe` without `--mobile` or with another `to`, a `distance` or `scale` not above 0, an
`upload` file kit cannot find, a blank `expect-clipboard` without `exact = true`, a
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
next `open`; the other stages and views go on, and kit lists the captures and exits with 1, one
line per failed stage: `393px dark, step 8 (click-text "Остановить шаг"): no element with the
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
ms for its navigation to start, so the steps that run before a later navigation starts see the
page it replaces, as a loading state does: before a `shot` of the new page, wait for it with
`wait = "CSS"` or `expect-url`.

`on-open` runs again on each page where kit's following stops, once per page, and not on the
pages of a chain that navigated on while kit waited for them. A navigation that is pending when
`on-open` returns is followed, and `on-open` runs on its page. A navigation kit cannot follow starts the
view over in a fresh tab, up to three times, and deletes the captures of the attempt it cut
short: one that cuts `on-open`'s own script short, one that starts while the page of an `open`
loads, and one that starts after the stage's last step and the wait for its navigation. The
line names the URL and when it came, `the page navigated to http://localhost:4321/ during
on-open after step 4 (click "a")`, and follows the stages that failed before it.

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

#### Checks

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

The lines come in the order of the run, captures among them; page errors and console errors
of a view follow its lines once each as `warning 1440px: page error: ...`. The last line counts
the checks, `4 OK, 1 FAIL`, and any FAIL makes kit exit with 1 after every view ran. `--json`
prints the captures and a `{result, view, step, action, text}` object per line, with `result`
`ok`, `fail`, `value` or `warning`, and `view` null for the unused-route warnings, which
follow every view's lines.

Acceptance: `kit shot` images match `shot.mjs` images on appdock and vaultly pages (1440 and
390, `--full`), compared with `kit img diff`.

## kit probe — layout measurements

`kit probe TARGET [flags]` opens the page at each width the way `kit shot` does (a fresh
browser context, the `[page]` setup, network idle, `--wait-for`, fonts, `--settle`,
a fresh start when the dev server reloads the page) and measures its layout with one script in
the page. It replaces 73 scratch copies of such measurements: `measure.mjs`, `overflow.mjs`,
`probe.mjs`, `px.mjs`.

Flags:

- `--width`: 360, 390, 768, 1024 and 1440 by default (agents measured these five 8 times,
  and 1440 with 390 26 times); a width given twice is measured once. `--height` is 900,
  `--mobile` emulates a phone, and the device pixel ratio is 2 under 600 px, as in `kit shot`.
  `--reduced-motion`, `--clock`, `--timezone` and `--locale` work as in `kit shot`.
- `--engine chromium,webkit`, comma-separated or repeated: the browser engines, as in `kit shot`.
  Chromium is the default; both run one after the other under one browser slot, Chromium
  first, each at every width. With both, each line names its engine after the width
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
- `--contrast CSS`, repeated for more selectors: the contrast of the shown text inside the
  elements that match, in open shadow roots too, text inside `[role=img]` included, which axe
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
- `--serve` (or `--serve=NAME`) measures a path on the project's dev server, as in `kit shot`:
  `kit probe --serve /pricing`.
- `--wait-for`, `--wait-js`, `--settle` and `--timeout` work as in `kit shot`. A `--select`,
  `--contrast` or `--ax-root` selector the browser cannot parse and an unknown `--style` property
  exit 2.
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
  with the warning `the page stopped answering after kit's work, so a reload could not be
  ruled out`.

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
prints `no problems`, and a warning about the page (page and console errors, a busy network) prints
once, at the first width that has it. The text output shows 10 findings of a kind per width;
`--json` prints all of them, as an array with one object per width and engine: `width`,
`engine` (`chromium` or `webkit`), with two engines on WebKit's objects `differs`, the text of
the width's `differs:` lines after the width, `overflow`,
`culprits`, `clipped`, `ellipsis`, `wraps`, `orphans`, `targets` (`element`, `text`,
`width`, `height`), `tiny` (`element`, `text`, `size`), `contrast` (one object per selector:
`selector`, `matched`, the count of elements it matches, `low`, with `element`, `text`,
`ratio` and `needs`, and `unmeasured`), `selected`, with `--ax` the whole tree as `ax` (`role`,
`name` uncut, `depth`, `states` and, when it has one, `value` uncut), `ax_cut: true` when
levels were left out, or the `--ax-root` selector that matches nothing as `ax_unmatched`, with
`--cls` the `cls` object (`score` and `shifts`, each with `value`, `at` in ms since the
navigation began, `phase`, `load`, `scroll` or `back`, `scroll`, the page's scroll in px or
`null` at load, and `sources`, the moved elements largest first), and `warnings`. With
`--crops` the findings the text shows have a `crop` field with the path.

## kit img — image operations

`kit img` reads PNG, JPEG, WebP and SVG and writes PNG, palette PNG (`png8`), JPEG or WebP
without Pillow, ImageMagick, sharp or `sips`: lossless WebP inside kit, lossy WebP through
ffmpeg's libwebp. Box has ~140 scratch copies of these operations
(vaultly alone has 53 different `split.py`), the Mac has ~98 more grid scripts, and box
transcripts hold 957 more inline Pillow snippets.

- `info FILE...`: width×height and size of each file.
- `crop FILE... --box X,Y,W,H` in pixels, or `--frac X,Y,W,H` in fractions of each image, cuts
  the same box out of every file into `NAME-crop`. Files of the same name in different folders
  take as many of their folders as tell them apart: `before/home.png` and `after/home.png` give
  `before-home-crop.png` and `after-home-crop.png`. A box outside any of the images exits with 2
  before anything is written, and so does an `--out` with an image extension for several files.
  `--sheet` also lays the crops out on `crop-sheet.png` beside them, each under its name
  (`home`, or `before/home`), at most 720 px wide and narrower until the sheet fits the pixel
  limit, as on the sheet of `diff DIR_A DIR_B`; a sheet that does not fit at 16 px is not
  written, with a warning on stderr. A sheet that would replace an input or a crop exits with 2
  before anything is written.
- `zoom FILE... --scale N` or `--width W[,W...]`: nearest-neighbour when it enlarges an image
  of up to 64 px, such as an icon of 16–48 px, and Lanczos otherwise; `--filter
  nearest|smooth` picks one. Lanczos works on colours premultiplied by alpha, so transparent
  edges get no dark fringe. Each width of a list is a result of its own, `-w16`, `-w32`…, and
  an SVG is drawn at each, which replaces `rsvg-convert -w`. `--bg COLOR` flattens the result
  onto a colour: `#rgb`, `#rrggbb`, `#rrggbbaa`, `white` or `black`; a colour that is not
  opaque leaves the result partly transparent.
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
- `diff DIR_A DIR_B` pairs the PNG, JPEG, WebP and SVG files of two folders and their
  subfolders by relative path, without following linked folders or walking into one folder
  when it sits inside the other. On a volume that ignores case or Unicode normalization, as
  the Mac's do, `Home.png` in A and `home.png` in B are a pair too. kit prints a line per pair
  as above, then a line per file without a pair and a line per `-diff.png` picture or
  `sheet.png` in `--out` that this run neither wrote nor named on a pair's `identical` line.
  That last check reads only the folders of `--out` that mirror a folder holding compared
  images, never the compared folders, and passes over a folder it cannot read. The pictures go
  to `--out`, a directory (by default `img/A-B-HASH-diff/` in the output directory, where A and
  B are the folders' names and HASH tells apart folders of the same names elsewhere), under
  the pair's relative path. A picture keeps its image's extension when another image in the
  folder has the same name without its extension, as `home.png` beside `home.svg` (on the Mac
  also `Home.svg`), or with it, as `home.png` beside `home.png.svg`: then it is
  `home.png-diff.png`. The pairs with red pixels go on `sheet.png` there, a row each: A, B and
  the difference under labels, with images at most 720 px wide, and narrower until the sheet
  fits the 100 million pixel limit; a sheet that still does not fit at 16 px is not written,
  with a warning on stderr. Red pixels in any pair or a file without a pair exit with 1; a
  path that does not exist, an `--out` inside either folder or that is a file, a file and a
  folder, or two folders without images exit with 2. `--json` prints the folders, every pair
  as above, `only_in_a`, `only_in_b`, the sheet (`null` when none is written) and
  `earlier_pictures`: the pictures of those "from an earlier run" lines.
- `convert FILE... --format png|png8|jpeg[:Q]|webp[:Q]`: JPEG at quality 80 by default, `png8`
  a PNG of 256 colours with Floyd-Steinberg dithering, as `kit render --preset og` writes.
  `webp` is lossless; `webp:Q` is lossy at quality Q, encoded by ffmpeg's libwebp at effort 6
  with transparency kept, as folio's sharp script did: a run with a file to encode exits with 3 before it
  writes anything when ffmpeg is missing or built without libwebp. `--width 960,1600,2400` writes
  `NAME-960`, `NAME-1600` and `NAME-2400` of each input; a width above a picture's own is
  skipped with a warning on stderr, while an SVG is drawn at every width; when every width
  of every input is skipped, nothing is written and kit exits with 1. `--bg COLOR`
  flattens as in `zoom`, and replaces the white under JPEG. `--fresh` keeps a result that is
  not older than its input and prints its line with `fresh, kept`, so a rerun over a folder
  of masters writes only what changed. It compares only the times: after a change of quality
  or `--bg`, run once without it. A `--fresh` whose `--out` names the input exits with 2.
- `sheet FILE... --cols N --width W --labels A,B --dark` lays images out in a grid, row by row,
  each under its label: before and after, light and dark themes, frames of a video, icons. The
  labels are the file names unless `--labels` gives one per image. `--cols` is one per image up
  to 4, `--width` scales every image to W px wide (icons up to 64 px with nearest-neighbour),
  and `--dark` puts the sheet on a dark background, for dark themes and light icons. A thin
  line frames each image, so a white page stays visible on white. The type grows with the
  images, so the labels stay readable when the sheet is shown smaller; a label wider than its
  column is set smaller, down to half the size, and cut beyond that. Labels use the first
  installed of Helvetica, Arial, Noto Sans, DejaVu Sans and Liberation Sans, or else the first
  system face that is not monospaced, emoji or symbols; on a machine without fonts the sheet
  has no labels and a warning says so.
- `stats FILE... --alpha N --bg COLOR --at X,Y --colors N` reads and writes nothing, in place
  of the probe and pixel scripts of brand-lab and acme-mascot. A line per file gives its size,
  `box X,Y,W,H` around the content (`box none` when there is none), the content's `coverage` of
  the image, the mean luma `yavg` and `colors`, the `--colors` (5) most common colours of the
  content with their share of it. Content is the pixels with alpha above `--alpha` (0), or
  with `--bg` the pixels that, laid over that opaque colour, differ from it by more than 24 in
  a channel, so `--bg white` gives a dark logo's box on a transparent PNG; their colours are
  then counted as they show over it, and a `--bg` that is not opaque exits with 2. `yavg` is
  the mean of 0.299 R + 0.587 G + 0.114 B with alpha ignored, as ffmpeg's
  `format=gray,signalstats` YAVG that folio's `normalize.sh` reads, and comes within 0.5 of it.
  A colour is the mean of the pixels that share their top 5 bits in each channel. A share
  never rounds to 0% or 100%: it shows as `<0.01%` or `>99.9%`. Each `--at X,Y` adds a line
  `X,Y #rrggbbaa` under the file's; a point outside any of the images exits with 2 before
  anything is printed. `--json` prints the same fields for each file.
- `level FILE... --mean-luma L --toward COLOR --width W` brings each image to the mean luma L,
  0 to 255, as folio's `normalize.sh` does, so a set of panels sits at one value. The luma is
  measured on the image scaled to 400 px wide, with each pixel weighted by its alpha: on an
  opaque image it is ffmpeg's YAVG, while `stats` and ffmpeg count every pixel, so on a
  transparent image `level` and `stats` give different values. A darker image is blended
  toward the opaque `--toward` (white; folio's paper is `#F3EFE6`), which keeps its hue and
  softens its contrast; the opacity is solved from the two lumas. A lighter one gets a gamma
  from 0.5 to 1 on its luma, as ffmpeg's `eq=gamma`, found by bisection on the 400 px copy:
  the gamma darkens the whites too (255 becomes about 234 at 0.5), and a channel clipped at 0
  can shift the hue. The change is then made at full size and `--width` scales the result
  with Lanczos. When the result misses L by more than 1, as fine halftone or hatching makes
  the 400 px copy mislead, up to three more amounts are tried on full-size results and the
  closest is kept. Transparency is kept, and a fully transparent image is written as it is,
  with a warning. When L lies above the luma of `--toward`, every image is measured before any
  is written, and one darker than L exits with 2. The line ends with
  `yavg 160.2 → 178.0 (lift 0.62)` or `(darken 0.81)`. Warnings say when even a gamma of 0.5
  leaves the image lighter than L (`out of reach`), when the result still misses L by more
  than 1 (`landed at X`), when a lift leaves less than 5% of the image, and when a grey or
  16-bit image is written as 8-bit RGB or RGBA. `--json` adds `yavg_before`, `yavg_after`,
  `mode` (`lift` or `darken`) and `amount`, the image's opacity or the gamma.

An SVG input is drawn through `resvg` at the size it declares, rounded to whole pixels, and
`zoom` and `sheet` draw it at their size, in the shape it declares, rather than scale a smaller
drawing. Its text uses the system fonts, and images it links to are looked up next to it. The
results of an SVG are PNG unless asked otherwise.

Results go to `img/` in the output directory, named after the input with a suffix: `-crop`,
`-x8` or `-w720`, `-part1`, `-part2`…, `-diff`, `-sheet` after the first image, `-level`, and
for `convert` none, or `-960` with `--width`. A `--out` with an image
extension is the file for a single input and a single width (for `slice`, the name the strips start with), and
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
- an `--out` directory that is a file or lies under one;
- a result with more than 100 million pixels, which kit could not read back, or more than
  WebP's 16384 (lossy 16383) or JPEG's 65535 px on a side;
- an SVG that would be drawn at more than 100 million pixels.

Results have 8 bits per channel. Each goes to a new temporary file that is then renamed, so a
failed write leaves the old file as it was. An existing file keeps its permissions without
set-id bits. A symlink of yours at the result is written where it points, also when that file
does not exist yet; somebody else's symlink is replaced. The files written before a failure are
listed before the error. `--json` prints the files, and for `diff` the sizes, the counts, the
box and the picture.

## kit gallery — options to choose from

`kit gallery FILE|DIR... [--title TEXT] [--meta FILE] [--css FILE]... [--out PATH]` puts images (PNG, JPEG, WebP, SVG) and
HTML fragments, or folders of them, on one HTML page that carries everything in itself, and
prints `PATH N options SIZE`. Show it to the owner with `show PATH`. ~40 times in nine projects
the owner asked for "10 variations… make a site with these variations, I'll look and pick". The
models are `design/brand/tools/{assemble.py,preview.mjs}` in appdock, vaultly and folio.

- Options are labelled A, B, C … (after Z come AA, AB …) in order: files as given, and a
  folder's images and HTML files by name, numbers counted (`v2` before `v10`), without kit's own
  gallery pages. An option is named by its file stem. Where stems repeat, each option is named
  by its path from the folder that holds them all (`kit gallery logos/*/mark.svg` gives
  `L01-thrown-bolt/mark`), with extensions when only those tell them apart.
- `meta.json` in the folder of the first option, or `--meta FILE`, describes the options. It
  holds an optional `title` and optional `options` keyed by files relative to it, each with any
  of `name` (for the card, and in the copied choice with the file:
  `Вариант B · Round seal (seal.svg)`), `notes` (text under the name, line breaks kept), `rank`
  (ranked options come first, ascending, then the rest in their order, before the letters are
  given), `swatches` (`#hex` colours shown as chips with their hex) and `wordmark` (`text`
  beside the mark, in the font file `font` relative to meta.json, a woff2, woff, ttf or otf
  that the page embeds). A key names a file by its exact path, case included on Linux; a
  symlink names its target, and an option given twice gets its meta on both cards. A file left
  off the page is passed over, so a few of a folder's options can be shown with its meta.json.
  A found meta.json that is JSON with neither `title` nor `options` is another tool's and is
  passed over with a warning. A meta.json that cannot be read or is not JSON, an unknown key, a
  key that names no file, a bad colour, or a font that cannot be read or whose bytes are not of
  its kind exits 2 naming the key. `--title` wins over meta.json's title; the title used must
  not be empty.

  ```json
  {
    "title": "AppDock marks",
    "options": {
      "seal.svg": {"name": "Round seal", "notes": "Works at 16 px.", "rank": 1,
                   "swatches": ["#1f5fd1", "#14161a"],
                   "wordmark": {"text": "AppDock", "font": "fonts/Inter-Bold.woff2"}}
    }
  }
  ```
- An image up to 128 px is an icon: large, and at 16, 24, 32 and 48 px, on light and on dark.
  An SVG draws `currentColor`, and the fill of a mark that sets none, in each background's ink.
  A larger SVG shows on light and on dark, a larger raster image as it is, and an HTML fragment
  in a frame as tall as its content. A fragment whose boxes grow or move with the frame's
  height, as a `100vh` hero or a bar fixed to the bottom does, or that has a fixed box that is
  not hidden, as a header, gets a frame 720 px tall to scroll in. A frame fits when it loads,
  once its fonts load and when the page's width changes. In between it grows with its content
  and takes the 720 px frame when a fixed box shows, as a dialog that opens; content that
  outgrows its fit by more than 720 px keeps the 720 px frame. A fragment carries its styles
  and images in itself, or takes a shared stylesheet from `--css FILE`, repeatable: each HTML
  option gets the files, in the order given, in a `<style>` right after its doctype. Its own
  rules come later in source order and win where specificity and layer are equal. Relative
  `url(...)` files are embedded as `kit shot --css` embeds them, and each option carries its
  own copy of the fonts. Images are unchanged, and `--css` without
  HTML options warns. A file that cannot be read exits 2.
- A card's button picks the option, and the bar at the bottom shows the choice as
  `Вариант B · L02-bitted-l/mark` with a button that copies it for the chat. The page keeps the
  choice when it reloads, for the same set of options, meta.json and `--css`, and follows the system's light or dark
  theme, with a button to switch.
- `--title` names the page, by default meta.json's title or the folder of the first option. The page goes to
  `gallery/TITLE.html` in kit's output directory, or to `--out`: an `.html` file, or a
  directory for `TITLE.html` (any other name, or one that ends in `/`). A page that would
  replace an option, also through a link, exits 2.

## kit render — assets from templates

`kit render TEMPLATE [--preset og|email|card|icons] [--param K=V]... [--batch JSON]` makes
images from an HTML or SVG template and prints one line per file: path, width×height, size, warnings and, at a
pixel ratio other than 1, the `<img width height>` to show it at.

```
$ kit render design/og/og.html --preset og --param 'headline=Pricing for teams and enterprises' --param image=../../public/images/art/feathers-1600.webp
…/kit/render/og-971afc17.png 1200x630 231 KB
$ kit render lockup.html --preset email --param name=AppDock
…/kit/render/lockup-43a01af0.png 276x100 5 KB  <img width="138" height="50">
…/kit/render/lockup-43a01af0-dark.png 276x100 4 KB  <img width="138" height="50">
$ kit render design/og/og.html --preset og --batch cards.json --out public/og
public/og/pricing.png 1200x630 182 KB
public/og/blog/first-post.png 1200x630 179 KB
```

- **HTML.** kit serves the template's repository on 127.0.0.1, from a server inside the
  command that stops with it, and Chromium opens the template there with the parameters in
  its query string and in `window.KIT_PARAMS`. The server serves the repository's root, so
  `../../assets/…` and `../../packages/…` links resolve, symlinks inside the repository
  included, and the template can read its linked stylesheets' rules and fetch its sibling
  files; outside a repository it serves the template's folder. The URL keeps the template's
  own path, so a symlinked template finds its links next to the link; a link to a file
  outside what kit serves exits 2. Paths with a part that starts with `.`, such as `.env` and
  `.git`, are not served, except the template's own folder and file. An HTML page gets a
  UTF-8 charset only when it is valid UTF-8, so a page in another encoding keeps its
  `<meta charset>`. A template the server answers outside 200 to 299 exits 1
  (`the template answered 404`). A page on `http://` cannot load `file://` URLs, so a
  template that links files by an absolute `file://` URL loses them; link them by a relative
  path. It waits for the network to go
  quiet, then for fonts, `window.ready` (a promise, or a function kit calls with the
  parameters) and the fonts it adds, all within `--timeout`; each of these waits gets at least 5 s, even when the network
  or a short `--timeout` has used the time up. Fonts still loading are a warning, and so is
  a page that stopped answering after the capture, so that a reload could not be ruled out. A
  `window.ready` that rejects or does not settle, for a headline longer than the card holds,
  fails the command. kit captures the viewport (`--width`, `--height`, `--dpr`) or the element
  `--selector` names, transparent where the template paints no background. `--scheme
  light,dark` renders each scheme once, the dark one as `NAME-dark`. The template gets none
  of `kit.toml`'s `[page]` settings (consent, `storage`, `cookies`, `reduced_motion`,
  `clock`, `timezone`, `locale`, `init`, `setup`): it opens with the browser's defaults.
- **SVG.** resvg draws it at its own size, or `--width` CSS pixels wide, times `--dpr`. Each
  `{{K}}` or `{{ K }}` in the source is replaced by the value of `--param K=V`, escaped for
  XML; values are not searched for placeholders again, and a `{{K}}` left without a value
  exits with 2. An `.svgz` template is read gunzipped. resvg skips `@media`, so kit applies the
  `@media (prefers-color-scheme: …)` rules of the source itself: the light version takes the
  light ones, and a source with such a rule also gets a dark version, `NAME-dark`, with the
  dark ones.
- `--param dark:K=V` sets a value for the dark version only, over the shared `--param K=V`,
  and adds that version to an SVG, and to an HTML template without `--scheme`. A `--scheme`
  without `dark` exits with 2.
- `--batch FILE` makes several images in one run, and an HTML template's in one browser, such
  as folio's cards for every page and post. FILE is a JSON array of objects: `out` is the
  file's name under `--out`, a directory, without an extension (`blog/first-post`), and the
  other keys are parameters, text or numbers, over the `--param` ones; `dark:K` keys work as
  in `--param`. A name with `..`, an extension or a second time exits with 2, and so does
  `--batch` with an image file as `--out` or with `--preset icons`. Two images that would land
  in one file, such as item `p`'s dark version and an item `p-dark`, or `Post` and `post` on
  the Mac's disk, exit with 2 before any file is written. An image that fails stops the run
  before any file is written, with its `out` in the message.
- The size limit: `--max-kb N` warns on every file larger than N KB and exits with 1 after
  printing them; `--max-kb 0` turns a preset's limit off.
- `--format png|png8|jpeg[:Q]|webp[:Q]`, or the extension of `--out`, picks the format.
  `png8` is a PNG of 256 colours that NeuQuant picks, with Floyd-Steinberg dithering. `webp`
  is lossless, and `webp:Q` lossy at quality Q, which Chromium encodes for an HTML template
  and ffmpeg's libwebp for an SVG one: without it, `--format webp:Q` exits with 3 and the
  `card` preset, also with a `.webp` `--out`, writes lossless WebP with a warning. JPEG has no transparency, so
  transparent pixels go on white; PNG and WebP keep them.
- Files go to `render/` in the output directory, named after the template (`render` when its
  name has no letters, digits or underscores) and, with `--param`, a hash of the parameters'
  values, such as `og-1a2b3c4d.png`, so renders with other values do not overwrite each
  other. Without `--param`, or with a `--out` directory, the name is `og.png`. A `--out` with
  an image extension is the file of a single image, and several images put their suffix
  (`-dark`) before its extension; any other `--out` is a directory. A template kit cannot
  read exits with 2. An image too large for its format exits with 2 before any file is
  written. A save that fails stops the command after the files already written are listed.

Presets set defaults that the flags override:

| Preset  | Viewport  | Ratio | Schemes     | Captures                 | Format    | Limit  |
|---------|-----------|-------|-------------|--------------------------|-----------|--------|
| none    | 1200×630  | 1     | light       | the viewport             | PNG       | none   |
| `og`    | 1200×630  | 1     | light       | the viewport             | `png8`    | 250 KB |
| `email` | 600×600   | 2     | light, dark | the body's first element | PNG       | none   |
| `card`  | 1080×1920 | 1     | light       | the body's first element | `webp:86` | none   |

- `og` warns about a file that is not 1200×630. It writes a palette PNG as folio does with
  sharp, so art cards keep under 250 KB (a 1200×630 gradient: 180 KB, 320 KB in full colour);
  `--format png` gives full colour and `--format jpeg:90` Sundial's JPEG.
- `card` writes lossy WebP at quality 86, as the projects' cards were, from an HTML or an SVG
  template; from an SVG without ffmpeg's libwebp it writes lossless WebP and warns.
- `icons` draws a square SVG, such as `favicon.svg`, at each side of `--sizes`, by default
  16,32,180,1024, and `--out` is their directory. The 180 px icon is `apple-touch-icon.png`,
  16, 32 and 48 are `favicon-N.png`, and the others `icon-N.png`. `--bg COLOR` (as in
  `kit img`) fills the square behind the mark, and `--pad RATIO`, from 0 up to but not
  including 0.5, leaves that share of the side on each edge, so the mark takes (1 − 2·pad) of
  it, centred. The names depend on the side alone, so icons of one side with other settings
  need their own `--out`: acme-dashboard's icons are `--sizes 180,192,512 --bg '#121314'
  --pad 0.19 --out icons` (mark 0.62), and its maskable one `--sizes 512 --bg '#121314'
  --pad 0.25 --out icons/maskable` (mark 0.5). An SVG with a
  `prefers-color-scheme` rule, or a `dark:` parameter, also gets the dark set,
  `favicon-16-dark.png` and so on. It warns once about an SVG that is not square and, unless
  an opaque `--bg` or JPEG fills them, about transparent pixels in the 180 px icon, which iOS
  shows black. `--width`, `--height`, `--dpr`, `--scheme` and `--selector` exit with 2, and
  so do `--sizes`, `--bg` and `--pad` without `--preset icons`.

Sources:

- `~/dev/folio/scripts/render-og.mjs`;
- `~/dev/appdock/scripts/render-email-assets.mjs`;
- `~/dev/polyshop/design/email/images*.mjs`;
- `~/dev/polyshop/design/logo/build.mjs`.

## kit film — video from an HTML scene

FILM is the film's directory (with `scene.html`), a scene's HTML file, or the `http://` or
`https://` URL of a page that draws frames, such as a dev server's route. The scene contract
of the four project renderers stays the default:

- `window.renderFrame(t)` draws the frame at `t` seconds as a pure function of time, and may
  return a promise; `window.assetsReady` is a promise kit awaits, once for a file scene and for
  a URL on each pass of its wait, so a route that sets it only after its stage and
  `renderFrame` exist may not be waited on; the frame is the box of `#stage`, which for
  `render` must sit on whole pixels and have the film's size;
- `film.json` next to the scene sets `width`, `height`, `duration`, `fps` (30 by default) and
  `scale` (1), and reaches the scene as `window.FILM` before its own scripts run;
- `window.CUES`, read once the assets are ready, lists the sound effects as
  `{ sfx, t, gain = 0.5 }`: the effect `sfx.json` names `sfx` peaks at film time `t`; a cue
  earlier than the effect's `peak` starts it at 0, so it peaks at `peak`. A negative `t` or
  `gain` exits with 2. kit takes the first `sfx.json` in the film's directory or above it, up
  to its repository, or outside a repository up to the film's parent directory. An entry
  `{ url | file, peak }` is a URL fetched once into `$XDG_CACHE_HOME/kit/sfx/` (`~/.cache/kit`)
  or a file next to sfx.json, and `peak` is the second of its peak. A download over 20 MB, or
  with no audio ffmpeg can decode, such as an HTML page served with 200, an image or a silent
  video, is an error that names the effect and is not cached. Ctrl-C, SIGTERM and SIGHUP stop
  the downloads and the mix too;
- film.json's `music` sets the cut: `file` (relative to the film's directory, else, in a git
  repository, to the project root, the nearest `kit.toml` git does not ignore, else to the
  repository root),
  `trackDrop`, the second of the drop in the audio file, which `kit film music` measures, and
  `drop`, the film's second it lands on, `fadeOut` (1.5 s), `gain` (1), `loudness`, `limit`
  (0.84) and `leadLowpass` (Hz).

`FILM` is film.json with the flags applied: `--no-captions` sets `FILM.captions = false`,
`--param KEY=VALUE` sets a dotted path such as `music.bpm=148` (the value is JSON when it parses,
else text), `--fps` sets `FILM.fps`. A scene without film.json gets its size and length from
`--param width=1920 --param height=1080 --param duration=30`. `--scale` draws at that device
pixel ratio. A missing scene, a film.json that is not an object, a film with only one of width
and height, and a film without a duration exit with 2.

Three flags fit a page with a contract of its own, such as folio's dev route
`/render/<id>/`; they work for files too:

- `--seek EXPR` draws the frame: a JavaScript expression with `t` in seconds that may give a
  promise, by default `window.renderFrame(t)`; folio's is
  `window.__octavoRender.seek(t * 1000)`;
- `--stage CSS` names the element each frame captures, by default `#stage`;
- `--duration EXPR` gives the length in seconds once the page has loaded, such as
  `window.__octavoRender.duration / 1000`, instead of film.json's or `--param`'s.

Within `--timeout` after the load kit waits for `assetsReady`, the stage with a size,
`window.renderFrame` when `--seek` is not given, and `--duration`'s finite number over 0. A
URL's page is asked again every 50 ms until all are there, each pass awaiting the
`assetsReady` there is then, so a route that builds its stage after it loads works; a file scene
fails at once on what is missing. Past the timeout kit exits with 1 and names what was missing.
Without width and height from film.json or `--param`, the page loads at 1920x1080, the film
takes the size of the stage's box, the view takes that size, and the stage must keep it and lie
inside the view (exit 2 otherwise). `render` measures the size and length in one tab first, so
it checks them and opens at most a tab per frame; the other commands measure in their one tab.
A URL has no film.json, so `FILM` holds the flags alone and the music comes from `--music` or
`--param music.file=…`; its NAME is the words of the URL's path, such as `render-abc` for
`/render/abc/`, with a hash of the query and the fragment when it has either
(`render-abc-1f2e3d4c`), and the music and sfx.json are looked up from the current directory.

**`kit film render FILM [--out F.mp4] [--fps N] [--crf 18] [--jobs N] [--scale S] [--param K=V]
[--seek EXPR] [--stage CSS] [--duration EXPR] [--no-captions] [--music F | --no-music]`**
renders the film with its soundtrack:

```
$ kit film render ~/dev/polyshop/design/video/films/mac-demo --param duration=3
/tmp/kit/film/mac-demo.mp4 1920x1080 1.2 MB
```

- for each frame `i` of `round(duration × fps)` it runs `--seek` with `t = i / fps`, waits for
  the images still loading and takes a JPEG q95 screenshot of the stage;
- the frames go through a pipe to `ffmpeg -f image2pipe -c:v mjpeg -i -` and libx264 with
  `-preset slow -crf 18 -pix_fmt yuv420p -profile:v high -fps_mode cfr -movflags +faststart`;
  `scale=out_color_matrix=bt709:out_range=tv,setparams=color_primaries=bt709:color_trc=bt709`
  with `-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709` turns the
  full-range BT.601 JPEG frames into the limited-range BT.709 video players assume for HD:
  ffmpeg 9 no longer converts the range by itself (6.1 did), and it takes the primaries and
  transfer from the frames rather than from the flags; with `--scale` other than 1, the scale
  is `scale=W:H:flags=lanczos:…` and also brings the video back to the film's size. There is
  no glob in `-i`, no `-vsync` and no `drawtext`;
- the video is written to a new hidden file `.kit-PID-N.tmp` next to `--out` and renamed over
  it when ffmpeg succeeds, keeping the old MP4's permissions, so a failed or interrupted render
  leaves the old MP4; the encoding ffmpeg runs in its own process group and is killed with it.
  The frames go to ffmpeg through an asynchronous pipe, so Ctrl-C, SIGTERM and SIGHUP stop the
  render also while ffmpeg is not reading, and after the last frame, while ffmpeg finishes; a
  signal while the soundtrack goes in stops the render when that stream copy ends. A kit killed
  with SIGKILL leaves the hidden file behind, since ffmpeg then sees the end of its input and
  finishes it;
- the render takes a video slot after the tab that measures a size or length the page gives,
  and before its browser slots, and holds it until the soundtrack is in, since ffmpeg encodes
  on after the last frame; the frames' decoder, the filters and libx264 get the slot's threads.
  It waits for the video slot up to `--timeout` or 600 s, whichever is longer, since the render
  ahead may encode for minutes; `--timeout` (60 s by default) bounds the wait for the browser
  slots and the scene's load. A slot that stays busy exits with 1;
- the soundtrack, when the film has music or cues, is mixed before the first frame is drawn,
  so a bad cue, effect or music file fails at once, into a temporary M4A; after the frames one
  more ffmpeg run copies the video and the soundtrack into the MP4:
  - the music starts at `trackDrop − drop` in the file, so its drop lands on the film's, with
    silence before it when `trackDrop` is less than `drop`; it fades in over 0.04 s and out over
    `fadeOut`, and with `leadLowpass` it is low-passed until the drop;
  - each cue's effect starts at `t − peak` through `adelay`, at its `gain`;
  - `amix normalize=0` over silence of the film's length, then `loudnorm I=-14 TP=-1.5 LRA=11`,
    or with `"loudness": "linear"` one gain measured first that brings the mix to -14 LUFS, so
    a quiet build stays quiet; then `alimiter` at `limit`, cut to the film's length;
  - AAC 192k at 48 kHz;
- `--music F` takes another audio file for the same cut, `--no-music` leaves the effects alone.
  A music file film.json names and nobody has fetched is a warning, and the film gets its
  effects only; a missing `--music` file, bad `music` values, a cue sfx.json does not name and
  cues without sfx.json exit with 2. Of the `music` values only `limit` is checked when no
  music plays, since the limiter finishes the effects too;
- `--jobs N` (1 to 32) draws the frames in N tabs of the shared browser side by side, each a
  scene loaded on its own and taking a browser slot; N is at most the machine's slots and the
  film's frames. Each tab takes the next frame nobody has drawn and waits while it is 48
  frames past the one the encoder takes next, so finished frames do not pile up in memory, and
  the frames reach ffmpeg in order. A tab draws a frame after a different run of frames than
  one tab would, so the video matches the one-tab render only for a scene `film check --pure`
  passes. Four tabs took mac-demo's first 4 s from 7.1 s to 4.2 s on the Mac; a scene that
  keeps no state rendered byte-identical. The page errors of all tabs are printed once each;
- the default output is `film/NAME.mp4` in kit's output directory, NAME being the film's
  directory, or `DIR-STEM` when FILM is an HTML file other than `scene.html`, STEM being its
  name without `.html`, so the scenes of one directory get files of their own, or a URL's path
  words; `--out` must end
  in `.mp4`, and the path is printed absolute. Every 300 frames kit prints the progress to stderr;
- missing ffmpeg exits with 3 before the browser starts; an odd width or height, and a stage
  whose box is not the film's width and height, exit with 2. The page's errors are printed as
  warnings after the file.

**`kit film stills FILM --at T1,T2… | --every S [--sheet] [--out DIR]`** takes the same scene
flags and saves PNG frames, `still-T.png` with T to two decimals, in `film/NAME/` of kit's
output directory or in `--out DIR`, NAME as for `render`; the paths are printed absolute.
`--every S` takes a frame every S seconds from 0 to the end, the end `--duration` reads from
the page when it is given. For folio's dev route:
`kit film stills http://localhost:3100/render/ID/ --seek 'window.__octavoRender.seek(t * 1000)'
--stage '[data-scene-stage]' --duration 'window.__octavoRender.duration / 1000' --at 0,1 --sheet`.
`--sheet` also lays them out on `sheet.png`, each under its time, through `kit img sheet`'s
code, scaled to at most 480 pixels wide. A call takes 200 stills at most, and two times that
give the same file name, such as 0.501 and 0.504, or 0 and -0, exit with 2. Stills do not
use the frame rate, so a film.json `fps` such as 29.97, which `render` refuses, does not stop
them. Two calls that write stills of one film at once, with different `--param` values,
need their own `--out`. This was the most
common run: 283 of 551 render runs in polyshop.

```
$ kit film stills ~/dev/polyshop/design/video/films/mac-demo --at 1,4.5,10 --sheet
/tmp/kit/film/mac-demo/still-1.00.png 1920x1080 728 KB
/tmp/kit/film/mac-demo/still-4.50.png 1920x1080 476 KB
/tmp/kit/film/mac-demo/still-10.00.png 1920x1080 663 KB
/tmp/kit/film/mac-demo/sheet.png 1496x326 317 KB
```

**`kit film check FILM --pure T1,T2… [--out DIR]`** takes the same scene flags and checks that
the scene draws the frame at each T the same whatever it drew before, which `render --jobs`
relies on. In one tab it draws the times in order, then ten frames spread over the film, then
the times again backwards, and compares each pair of PNG drawings pixel by pixel. A pure frame
prints `T: pure`; one that changed prints the count of changed pixels, their box and both
drawings, saved as `pure-T-first.png` and `pure-T-again.png` in `film/NAME/` of kit's output
directory or in `--out DIR`, for `kit img diff`, and kit exits with 1. Times follow the rules
of `stills`; `--json` prints `frames` (`t`, `pure`, `differing`, `box`, `drawings`) and
`warnings`.

```
$ kit film check ~/dev/polyshop/design/video/films/mac-demo --pure 2,3.5
2.00s: 8520 pixels changed, box 778,19 1090x912: /Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-2.00-first.png /Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-2.00-again.png
3.50s: 256050 pixels changed, box 57,172 1797x891: /Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-3.50-first.png /Users/me/.claude-2/jobs/3a7c91e5/tmp/kit/film/mac-demo/pure-3.50-again.png
kit: 2 of 2 frames changed when drawn again
```

The next three commands take a finished MP4, the film's or any other, and need ffmpeg and
ffprobe (exit 3 without them). A missing file and one ffprobe exits with an error on exit
with 2; ffprobe failing to start or killed by a signal (SIGTERM, SIGINT, SIGHUP or another)
exits with 1. `look` also takes a URL, `probe` and `web` read a local file and exit with 2 on
a URL. Like `render` and `sound`, they pass every file to ffmpeg as `file:PATH`, so a name
that starts with `-` or holds a colon stays a file name. The video's size is the picture's after the stream's rotation, as ffmpeg
decodes it, so a phone's portrait video is 1080x1920. Its length is the video stream's, up to
the end of its last frame, even when the sound runs longer. Interrupted by Ctrl-C, SIGTERM or
SIGHUP, kit kills ffmpeg's process group, removes its temporary file and exits with 128 plus
the signal. A signal ignored when kit started, under `nohup` or `trap '' HUP`, stays ignored,
and the encode goes on.

**`kit film look VIDEO --at T1,T2… | --every S [--crop X,Y,W,H] [--zoom F] [--sheet] [--timeout S] [--out DIR]`**
saves the frames at those times as `look-T.png` in `film/NAME/` of kit's output directory, NAME
being the file name without its extension, or in `--out DIR`. Each frame comes from its own
`ffmpeg -ss T -i VIDEO -frames:v 1` through a pipe, without a glob or `-vsync`; a time inside
the last frame's span gives that frame. `--crop` cuts a box in the video's pixels, `--zoom`
then scales by the factor with `kit img zoom`'s filters, and `--sheet` lays the frames out on
`look-sheet.png` like `stills --sheet`. Times follow the rules of `stills`; a time at or past
the end, a box outside the video and a frame over 16,384 pixels a side exit with 2.

VIDEO may be an `http://` or `https://` URL, in any case, passed to ffmpeg normalised: the
scheme and host lowercased, spaces and other such characters percent-encoded. With `-ss` before `-i`, ffmpeg fetches only the byte ranges it needs: a frame at
20 s of a 4K Apple Aerial `.mov` of several hundred MB took 11 s on box. NAME is then the
URL's last path segment without its extension and the query; a name of dots alone, or none,
is `video`. kit reads no packet list of a URL, which would fetch the whole video: its length
is the video stream's, or the container's when the stream has none, and its last frame starts
one frame before that. A container's length can run past the picture when the sound is
longer (WebM and MKV give no stream length): no frame there exits with 1, saying it is past
the end of the picture or giving ffmpeg's last error line.
ffmpeg gives up after `--timeout` seconds without the server's data (`-rw_timeout`; 60 by
default, 0.001 to 86400). ffmpeg takes its proxy only from `http_proxy`, for https too, and
only an `http://` one: when that variable is unset, kit sets it on ffmpeg from `HTTPS_PROXY`,
`ALL_PROXY` or their lowercase forms, and `no_proxy` from `NO_PROXY`, which ffmpeg follows
itself. Another proxy scheme exits with 3. Data that is no video ("Invalid data found" as
ffprobe's last line) and a 404 or 410 from the server exit with 2. Everything else exits with
1 and ffprobe's last line: other answers, a refused connection, a timeout and the proxy's own
refusals, such as a 407 or 403, or any code it answers to CONNECT, which ffprobe logs apart
from the server's answer.

```
$ kit film look /tmp/kit/film/mac-demo.mp4 --at 2 --crop 0,0,480,270 --zoom 2
/tmp/kit/film/mac-demo/look-2.00.png 960x540 97 KB
```

**`kit film probe MP4 [--sources PATH,…] [--timeout S]`** prints what a check of a finished
film needs:

```
$ kit film probe /tmp/kit/film/results.mp4
/tmp/kit/film/results.mp4 1080x1920 30 fps 3.00s h264 yuv420p 3.0 MB
audio: aac 48000 Hz 2 ch
loudness: -20.2 LUFS, range 20 LU, true peak -1.4 dBTP
black: none
frozen: none
```

- the size, frame rate, length, codec, pixel format and file size from ffprobe, and the first
  audio stream or `none`;
- one decoding pass of ffmpeg: `ebur128=peak=true` gives the integrated loudness, the
  loudness range and the true peak of the audio; `blackdetect=d=0.1:pix_th=0.1` the spans of
  black frames; `freezedetect=d=1` the spans where the picture stands still for a second or
  more. `tpad=stop=1:color=white` before them adds a white frame after the last, so a black or
  frozen span that runs to the end ends at the end of the last frame. The pass runs in a video
  slot with the decoder and the filters at the slot's threads, waiting for the slot up to
  `--timeout` seconds (600 by default) and exiting with 1 when it stays busy;
- a warning line when the video is full range (`yuvj420p` or `color_range=pc`), as
  `kit film render` wrote with ffmpeg 7 and later before #41: players that ignore the flag show
  crushed blacks and clipped whites, and `kit film web` re-encodes it in the limited range;
- `--sources` names the files and directories the video is made from. kit walks them,
  skipping hidden names, symlinked directories, dangling symlinks and the video itself, and
  prints `fresh` when every file is older than the video, or `stale` with the count and the
  newest file, and then exits with 1. A source that does not exist, and sources that hold no
  file, exit with 2.

Black and frozen spans, the loudness and the range warning are facts for the agent to judge,
since a fade from black or a held title card is often intended, so they do not change the exit
code.

**`kit film web MP4 --profile 16x9|9x16|clip | --size WxH [--crf N] [--poster T
[--poster-out F.jpg]] [--out F.mp4] [--timeout S]`** encodes the video for a site, the step
`site-files.sh` repeats in Sundial and polyshop:

```
$ kit film web /tmp/kit/film/mac-demo.mp4 --size 1280x720 --poster 1.5 --poster-out site/hero-poster.jpg
/tmp/kit/film/mac-demo-1280x720.mp4 1280x720 313 KB
site/hero-poster.jpg 1280x720 87 KB
```

- it takes exactly one of `--profile` and `--size`. The profiles are 16x9 at 1920×1080 and
  crf 26, 9x16 at 1080×1920 and crf 24, and clip at 720×1280 and crf 26; `--size WxH` gives
  any size with even sides up to 4096, such as Sundial's 1280x720, at crf 26; `--crf`
  overrides either;
- the video goes through `scale=W:H:flags=lanczos` with `render`'s conversion to
  limited-range BT.709 and its color flags, libx264 `-preset slow -pix_fmt yuv420p -movflags
  +faststart` and AAC 128k, so a full-range or BT.601 source comes out as limited-range
  BT.709. An untagged source is taken as BT.709 and only gets the tags. A BT.2020 or HDR (PQ,
  HLG) source is scaled with its own matrix and tags and a warning, as kit does not tone-map;
- `--poster T` also writes the frame at T seconds next to the MP4 with the extension `.jpg`,
  or to `--poster-out F`, through `-ss T -frames:v 1 -q:v 3` at the same size, like a frame of
  `look`;
- a video whose aspect ratio is not the profile's or the size's, an odd or malformed size, a
  poster time at or past the end, `--poster-out` without `--poster` or without `.jpg` or
  `.jpeg`, and an `--out` without `.mp4` exit with 2. So do, before the encode, an MP4 or
  poster path that is a directory, and a poster that is the input or the MP4 (through a
  symlink or a hard link, or where a write through the user's symlink would land). The MP4
  may be the input: both files are staged before the encode, which fails first when a
  directory cannot take them, and renamed into place after both are written. A smaller
  video is scaled up with a warning;
- the encode and the poster run in a video slot, the decoder, the filters and libx264 at the
  slot's threads; kit waits for the slot up to `--timeout` seconds (600 by default) and exits
  with 1 when it stays busy;
- the default output is `film/NAME-PROFILE.mp4` or `film/NAME-WxH.mp4` in kit's output
  directory. Each file is written to a new hidden file and renamed over it when ffmpeg
  succeeds and wrote something, as `kit img` writes: through the user's own symlink, keeping
  an existing file's permissions.

**`kit film sound FILM [--out F.m4a | --measure]`** takes the scene flags and `--music F |
--no-music`, opens the scene for its cues and mixes the soundtrack alone into `film/NAME.m4a` of
kit's output directory, NAME as for `render`. `--measure` mixes it to a temporary file and prints the loudness of what
the film would get, AAC encode included, which can push the true peak over the limiter's
ceiling. A film with no music and no cues exits with 2, and the message names film.json's music
file when it was not found.

```
$ kit film sound ~/dev/polyshop/design/video/films/results
/tmp/kit/film/results.m4a 12s 100 KB  music runtime/music/drake-idgaf.m4a not found: effects only
$ kit film sound ~/dev/polyshop/design/video/films/results --no-music --measure
-15.4 LUFS, true peak -1.4 dBTP, range 10.7 LU
```

**`kit film music AUDIO… [--near T]`** measures what film.json's `music` needs from an audio
file: the tempo (`bpm`), the second of the drop in the file (`trackDrop`) and `offset`, the
seconds from the drop to the drums' next beat when the slam is off their grid. It is the method
of polyshop's `runtime/music/analysis/pool_measure.py`, which started from a scout's guess of
the drop and the tempo; kit finds both itself. One line per file, then three more drop
candidates after `also`:

```
$ kit film music runtime/music/drake-21-savage-rich-flex.m4a runtime/music/travis-scott-dumbo.m4a
runtime/music/drake-21-savage-rich-flex.m4a bpm 153.2, drop 32.02 s (low +35.1 dB, mix +18.2 dB), offset 0.00 s; also 85.28 s (low +28.9 dB, mix +13.3 dB), 60.21 s (low +25.5 dB, mix +12.0 dB), 132.28 s (low +20.6 dB, mix +13.2 dB)
runtime/music/travis-scott-dumbo.m4a bpm 137, drop 13.74 s (low +45.1 dB, mix +15.3 dB), offset 0.22 s; also 176.00 s (low +16.6 dB, mix +6.7 dB), 225.05 s (low +12.3 dB, mix +6.1 dB), 77.68 s (low +11.1 dB, mix +2.7 dB)
```

- ffmpeg decodes the file to mono at 22,050 Hz. kit takes the power of the mix and of the band
  under 150 Hz (a 4th-order Butterworth run forwards and backwards) in 20 ms windows, and an
  onset curve: the rise of a log spectrum in 24 bands, a 23 ms window every 2.9 ms, whose
  peaks are the hits;
- the candidates: every 0.1 s from 1 s in, the 3 s after against the 3 s before, scored by the
  low band's jump (at most 40 dB) plus twice the mix's. The 3 s after must be within 9 dB of
  the track's loud level, and a mix 50 dB under it before is the file starting. The strongest
  is the drop; the others score 12 or more and lie 4 s apart;
- the slam: within 1 s of the candidate, the rise of the low band to within 6 dB of its level
  in the 2 s after, nearest the candidate, moved onto the strongest onset within 80 ms;
- the tempo: the grid from 88 to 176 BPM, at its best phase, that collects the most onset
  strength over up to 40 s after the slam, then a least-squares line through the onset peaks
  on its beats over 40 s and over up to 120 s. Both lines are kept when within 0.3 BPM of the
  grid's tempo, or 0.3 × 40 / S when the grid searched a span of S < 40 s (up to 3 BPM over
  4 s) and is coarser, so the tempo agrees with the grid of the drop and `offset`; a whole number when
  within 0.03 of one. The octave is fixed, so a track felt at 75 reads 150. Trap's kicks on dotted beats make
  the grid at 2/3 of the tempo nearly as strong as the real one, so of two tempos 3:2 apart the
  faster wins when it scores 75 % of the slower;
- the drop is the grid's beat when the slam is within 45 ms of one, and `offset` is 0.
  Otherwise the drop stays on the slam, lined up on the hits a whole number of beats after it,
  and `offset` is the time to the drums' next beat;
- `low` and `mix` are the power of the 2 s after the drop over the 2 s before;
- `--near T` measures the candidate nearest T instead of the strongest one, or, with none
  within 1 s of T, the low band's rise nearest T. A T past the end, a file ffmpeg exits with
  an error on, one under 8 s and a silent one exit with 2; ffmpeg failing to start, or
  stopped by a signal (killed by one such as SIGHUP, or exiting with 255 after SIGTERM or
  SIGINT, with no error logged or "received signal" last), exits with 1. With several files kit measures them all, prints the error of
  each one that fails on stderr (in the array with `--json`) and exits with the worst code;
- with under 5 s after the drop, or with hits on under 8 of the beats there (half of them when
  there are fewer than 16), the line says `no tempo`. A hit is an onset peak within 30 ms of
  the beat, at least a tenth as high as the 75th percentile of the onset peaks over those
  beats, so a slam far above the drums does not raise it, and above the flicker of a steady
  tone: a steady tone with one onset has one hit. The mix where a hit lies is at most 10 dB
  under its median over the beats: drums land on the music's level, while a pad of two tones
  a few Hz apart swells and fades, and its onset peaks lie in the nulls, 16 dB and more under
  it, so such a pad reads `no tempo`;
- `--json` prints an array: `path`, `duration`, `bpm` (null for `no tempo`), `drop`, `offset`,
  `low_db`, `mix_db` (both null for a drop in the first 0.25 s, `at the start` in the line) and
  `others`, each `{ drop, low_db, mix_db }`. A file that fails is `{ path, error }`;
- on the 31 tracks of polyshop's `pool.json` and `round2.json` (October 2026) every tempo
  came within 0.5 BPM of the record, and `--near` put 30 drops within 50 ms of it. The
  strongest candidate was the recorded drop in 22 tracks, and 7 more list it after `also`. A
  4-minute track takes about 1 s.

The film commands share a Chromium started with the switches of `kit shot` plus
`--allow-file-access-from-files` and `--font-render-hinting=none`. Every project renderer
(Sundial, polyshop, ratecard) passes the first, so a scene can read its sibling files; only
Sundial and polyshop pass the second, so ratecard's frames differ by a hair at glyph edges
from its own renderer's. In chrome-headless-shell on Linux a Sundial still matches render.mjs's
pixel for pixel; with system Chrome's new headless mode or on the Mac text may still be drawn
differently. `kit shot`, `kit probe` and `kit render` keep hinting, so `kit img diff` between a
film still and a shot of the same HTML shows differences at text edges.

Sources:

- `~/dev/Sundial/design/video/{render,soundtrack}.mjs` and `site-files.sh`;
- `~/dev/polyshop/design/video/*` and `runtime/music/analysis/pool_measure.py`;
- `~/dev/ratecard/design/video/render.mjs`;
- `~/dev/folio/scripts/render-scenes.mjs`.

## kit pr, kit issue, kit task — Gitea and the task lifecycle

Gitea goes only through `tea api --login selfhost --repo OWNER/REPO`, with the slug from
`git remote get-url origin` (`ssh://`, `git@host:` and `https://` forms); recipes and verified
endpoints are in `~/.codex/docs/gitea.md`. tea keeps the token, and kit never reads or prints
it. Without tea kit exits 3, outside git or without an origin 2. tea exits 0 on HTTP errors,
so kit reads the status line of `tea api -i` and fails with the status and Gitea's message;
when tea itself fails, kit prints what tea wrote. A tea call that has not finished after 60
seconds (a proxy stall) is killed. A GET is then tried once more, with a note on stderr, since a
plain rerun used to work. A second stall fails the command (`no answer in 60s, twice`), and so
does a stall of a write, which is never repeated because it may have gone through. A command's
`--timeout`, such as `kit pr merge`'s, bounds its own waits, not each Gitea call. tea stays in
kit's process group, so a Ctrl-C ends it with kit.
Request bodies go to tea as JSON on stdin, so a body keeps its newlines and stays text. There
is no CI, so the evidence of checks goes into the PR body: `--checks` builds it from the runs
`kit test` recorded (see `kit test`).

**`kit pr open --body-file F [--base main] [--title T] [--checks] [--template]`** opens the
current branch's PR:

- fetches the base and takes the title from the subject of the branch's first commit after
  `origin/BASE`; a branch with no such commit, a detached HEAD, the base itself and the
  repository's default branch, whatever `--base` names, exit 2;
- pushes the branch with `git push -u origin BRANCH`;
- looks through every page of open PRs for one from this repository with the same head and
  base, and updates its body (and the title, with `--title`) instead of opening a duplicate;
- with `--template`, fills Gitea's PR template with the body file (below), and without it warns
  when a template exists and the file has none of its `##` headings (Checks counts as shared
  with `--checks`);
- with `--checks`, puts into the body a `## Checks` section for the local HEAD (below);
- prints the number, what it did, the URL and the local head SHA:

```
#12 opened http://gitea.example.com:3030/owner/toolkit/pulls/12 81d9636f54c662e699a92c315b4cbb2621fa6984
```

`--template` reads the template at `origin/BASE`, the first file present in Gitea's order:
`PULL_REQUEST_TEMPLATE` and then `pull_request_template`, each with `.md`, `.yaml` and `.yml`, at
the root, then in `.gitea/`, then in `.github/` (Gitea itself takes them from the default
branch). A directory or submodule at one of those paths does not count. No template exits 2,
and so does one kit cannot fill: a `.yaml` or `.yml` form or a symlink. Without `--template` the
lookup is only advice: kit skips a form or a symlink silently, a git error reading the template
prints a warning, and the PR goes ahead either way. kit leaves out a YAML front matter as Gitea
does: from a first line of three or more `-`s after spaces only to the next such line. Gitea
strips it only when the lines between parse as the template's YAML mapping; kit has no YAML
parser and strips it only when each of those lines is blank, a `#` comment, a top-level `key:`
or `key: value` (the key of letters, digits, `_` and `-`) or indented with a space, and at least
one is a `key:` line. A top-level `- ` line, as in a checklist, keeps the text. The template and
the file are cut into sections at the `#` and `##`
headings outside code fences and HTML comments, as the Checks section is (below). Each `##`
section of the template becomes the file's first section
of the same title in any case, heading included, and the file's text before its first heading,
when not blank, takes the place of the template's. The file's other sections follow at the end,
after a blank line. Each template section the file lacks stays as it is, with
`kit: warning: no "## X" section in F: the template's stays`, except Checks with `--checks`,
which fills it next. Text from the file loses its trailing blank lines and takes the line ending
of the heading it replaces, or else of the template's last line; the template's other bytes stay.
`kit pr update N --body-file F --template` does the same with the template at the PR's base,
or the one `--base` names.

The `## Checks` section lists, from the runs `kit test` recorded on this machine for the
repository, each stage that passed, failed or was cut short by an error in kit (`error`) on the
head SHA in a run with a clean tree, its newest result, with the seconds, the UTC time and the
machine, and each stage that `kit test --all` runs, by the kit.toml of those runs, without such
a result, with the status it last had there (`skipped`, `interrupted` or `not run`, also when
no run lists it). A stage of a sub-project is named with its folder (`- web: lint ok …`),
and a stage name in two sub-projects is two stages. Runs on the
SHA with a dirty tree are counted in one line and nothing more; without any run the section
says so and names the machine (``No `kit test` run on SHA on box.``). The records stay on the
machine that ran the tests, so the section shows this machine's runs only: `--checks` on the
Mac replaces the section box wrote. A Checks heading already in the body, outside a code fence
and an HTML comment (from a line that starts with `<!--` to the first `-->`), is replaced up to
the next `#` heading of level 1 or 2 outside them; a heading underlined with `=` or `-`
does not end it. The rest of the body stays byte for byte. kit takes as the Checks heading
`##`, a space or tab, then `Checks` in any case, with closing `#`s or not (`## checks`,
`##  Checks ##`). Without one the section goes at the end, after a blank line. The section and
that blank line take the line ending of the heading they replace, or else of the body's last
line.

```
## Checks

`kit test` on 81d9636f54c662e699a92c315b4cbb2621fa6984, clean tree:

- fmt ok 0.4s, 2026-10-29 20:13 UTC on box
- test ok 31.0s, 2026-10-29 20:14 UTC on box
```

Agents assembled this by hand 262 times, 32 of them through JSON.

**`kit pr update N --title T | --body-file F [--template] | --replace OLD NEW | --base B |
--checks | --from-base`** reads the PR first and sends its `content_version`, so a concurrent edit fails instead of being
overwritten (only 65 of 157 edits by hand passed it). An empty `--title` exits 2. `--replace` refuses with
exit 2 an `OLD` that is empty, not in the body, or in it more than once, and a second
`--replace`. `OLD` and `NEW` may start with `-`, as a checklist item does (`--replace '- [ ]
tests' '- [x] tests'`), so an `OLD` or `NEW` that is one of the command's options (`--title`,
`--base`, `--body-file`, `--replace`, `--json`, also as `--base=B`) exits 2: it means NEW was
left out. `--title` and `--base` combine with each other and with either of the other two.
`--checks` puts the `## Checks` section for the head Gitea reports into the body, the new one
when `--body-file` or `--replace` gives it, and combines with every option but `--from-base`.
`--json` prints the updated PR's fields as `kit pr show --json` does, line counts and `draft`
included.

`--from-base` merges the base into the PR's branch on the server, Gitea's
`pulls/N/update?style=merge` (`POST pulls/N/update` ran 40 times on box), after the other
options' changes. A PR that is not open exits 1 before any change. Also before any change,
kit fetches the base (the one `--base` names, if given) and the PR's head branch and asks git
whether the base's head is in the head the API reported, since Gitea recomputes the PR's merge
base in the background; a head branch that moved since counts as behind, and Gitea's update
decides. When the base's head is there, the update is skipped and kit prints
`#N updated URL up to date`, otherwise it reads the PR again after the update and prints
`#N updated URL head SHA`. `--json` adds `updated_head`, the new head SHA or `null` when up to
date. A conflict (Gitea's 409) exits 1 with the hint to merge in the task's worktree with
`kit task sync`, resolve and push. The new head is a merge nobody checked: test it before
`kit pr merge --head` takes it.

**`kit pr close N [--comment F]`** closes a PR without merging it, as `kit issue close` closes
an issue: the comment first, then a state change without `content_version`; when the close
fails after the comment, the error names the comment's URL. It prints `#N closed URL`, with the
comment's URL after it. A PR that is merged or closed exits 1, an issue number exits 2.
`--body-file F` is another name for `--comment F`. Agents
sent `PATCH pulls/N` 184 times on the Mac and 310 on box, closes among them.

**`kit pr ls [--state open|closed|all]`** lists the PRs on every page, newest first, one line
each: the number, head `->` base, the title, the author, the last update in the server's time
zone and, when it is not open, `merged` or `closed`. Open is the default. With `--json` each PR
is an object with `number`, `title`, `state` (`open`, `closed` or `merged`), `head`, `base`,
`user`, `updated_at` and `html_url`. Agents ran `tea pulls list` ~476 times and `api
pulls?state` ~117 times, mostly to find their branch's PR number or see the open PRs.

```
$ kit pr ls --state all
#64 adoption-baseline -> main Record the adoption baseline and the commands that repeat it  unknown 2026-10-29 20:13 merged
#62 kit40-deploy-features -> main kit deploy: lock the host, build before the upload, share files between releases, stop after on the host  unknown 2026-10-29 19:52
```

**`kit pr show [N] [--body] [--comments]`** prints one line: the state (`open mergeable`,
`open not mergeable`, `merged SHA`, `merged` when Gitea gives no merge commit, `closed`), the
head branch and SHA, the base branch and SHA, the line counts as `+A -D in N files` (`in 1
file`), the URL.
With `--json` it prints those fields with Gitea's names, and the title, `draft`, `additions`,
`deletions` and `changed_files`. Without N it shows the PR of the current branch, found as
`kit task land` finds it: the open PR from the branch in this repository, or else the most
recently updated one in any state. A detached HEAD and a branch with no PR exit 2. About 1,100
`GET pulls/N` calls ended in jq to read these fields or the body.

An open PR that is not mergeable gets the reason after the state: `open not mergeable:
conflicts in a.rs, b.rs`, or `open not mergeable: no conflict here, Gitea may still be
checking` (Gitea reports not mergeable while it checks). A draft or WIP PR, which Gitea reports
not mergeable either way, shows `open draft`, with `: conflicts in …` or `: no conflict here`.
kit predicts the merge of the head and base SHAs Gitea reports with `git merge-tree`, as `kit
task sync --check` does, which writes only objects; `--json` adds the files as `conflicts`.
`pr show` fetches nothing: when either commit is not in the local repository it prints the
plain state and, on stderr, ``kit: warning: run `git fetch origin` to see which files
conflict``. When git cannot predict the merge (git older than 2.38) it prints a warning on
stderr and the plain state.

`--body` prints the PR's description under the line after a blank line, as `kit issue show`
does, and `--json` adds it as `body`. `--comments` prints each comment under a line with its
author, time and URL, after the body, as `kit issue show --comments` does; `--json` adds them
as `comments`.

```
$ kit pr show 128
#128 open not mergeable: conflicts in src/page/clock.rs, src/probe.rs  head scratch-task-gitea-06-conflict f165f8af89236c56ba662d84c30f3583e1a93621  base main 03da8e501a6543b1ba1a702edc94f919d4f79349  +2 -1 in 2 files  http://gitea.example.com:3030/owner/toolkit/pulls/128
```

**`kit pr comment N --body-file F [--edit ID]`** adds a comment with the file's text and prints
`#N commented URL`. `--body-file` is the name `kit pr open` and `kit issue new` take too, and
`--file F`, the older name, still works. With `--edit ID` it replaces the text of comment ID,
the number after `#issuecomment-` in the comment's URL, and prints `#N edited URL`. kit reads
the comment first and exits 2 when it is missing, is not on #N, is not a plain comment (Gitea
answers a review comment with no body), or was posted by someone other than the token's user:
Gitea lets anyone with write access edit any comment, so kit edits only your own and names the
poster. It exits 2 too when it cannot read that user (`GET user`, which a token without the
`read:user` scope is refused). Agents read and posted PR comments through `issues/N/comments`
~100 times on the Mac and ~480 on box, and sent `PATCH issues/comments/ID` 22 times;
`kit issue comment` refuses a PR number. Every `kit pr` command given an issue number exits 2.

**`kit pr merge N --head FULLSHA [--update] [--wait] [--timeout 120]`**

- accepts only a full 40-character hex SHA, the one the agent's own checks ran on, and kit
  never fills it in from the server: 8 times the SHA was read again from the server in the
  same command, which defeated the guard, and one merge failed on an 8-character SHA. A short
  or non-hex SHA exits 2; a PR whose head on the server differs is refused with exit 1;
- with `--update`, when git does not find the base's head in the PR's head, as
  `kit pr update --from-base` checks, calls `/pulls/N/update?style=merge`, which merges the
  base into the branch; a conflict exits 1 with the same hint. kit accepts the new
  head only when it is a merge commit whose first parent is FULLSHA and whose second parent is
  the base's head; anything else (another push, a rebase) carries changes nobody checked, and
  kit stops. The merge then goes in at that merge commit;
- waits for `mergeable` up to `--timeout` seconds with `--wait` or `--update` (Gitea reports
  not mergeable while it checks); without them a PR that is not mergeable is refused at once.
  A head that moves while kit waits stops it;
- prints `kit: warning: kit test on FULLSHA with a clean tree has not passed every stage of
  --all` on stderr, before the head check, and merges anyway, unless the runs `kit test`
  recorded on FULLSHA with a clean tree add up to a pass: the newest result of every stage
  `--all` runs is `ok`, and no stage's newest result is a failure or an `error`. A subset run
  (`--changed`, `--profile`, `--rerun-failed`) counts with the others. The `## Checks`
  section of the SHA shows the same newest results and the required stages without one. With
  `--update` the warning and the section still cover FULLSHA, the commit the agent tested: the
  merge commit Gitea's update makes was never tested, and kit accepts it only as a merge of
  FULLSHA and the base's head;
- merges in the repository's default merge style with `head_commit_id`, so Gitea refuses a
  head that changed in between;
- reads `merged` and `merge_commit_sha` back, fetches the base into `origin/BASE` and checks
  the commit is in it, then prints `#N merged SHA into BASE`.

28 PRs needed several attempts.

A task is NAME (letters, digits, `.`, `_`, `-`) on the branch PREFIX+NAME in its worktree,
`.claude/worktrees/NAME` of the main checkout unless `[task] worktrees` names another.
`[task]` in `kit.toml` sets it up:

```toml
[task]
branch_prefix = "agent/"        # default: none
sparse = ["/src/", "/*.toml"]   # git sparse-checkout set --no-cone; default: everything
bootstrap = ["pnpm install"]    # sh -c in the new worktree, in order
worktrees = "~/.codex/worktrees/{name}/app"   # default: ".claude/worktrees"
base = "trunk"                  # without an origin; default: main, else master
```

`worktrees` is relative to the main checkout, absolute or under `~/`; `{name}` in it stands for
NAME, and without one the worktree is `DIR/NAME`. It counts only in the `kit.toml` around the
current directory: a checkout without one uses `.claude/worktrees`, even when origin's
`kit.toml` sets another. `sync` and `land` look for the task's worktree there, so land keeps the
worktree of a task started before the setting changed. A path at the main checkout or above it
exits 2; paths are compared with symbolic links resolved. When land or `--drop` removes the
worktree, it also removes the folders of the path below the first part with `{name}` that this
leaves empty, such as `t1/` of `~/.codex/worktrees/t1/app`, unless the current directory is in
one.

In a sub-project (a folder with its own `kit.toml`) the task commands read the sub-project's
`[task]`, so run start, land and sync for its tasks from inside it: from the top they would
take the top's `branch_prefix` and `worktrees`. The task's worktree is still a worktree of the
whole repository, and `worktrees` stays relative to the main checkout. `sparse` patterns are
relative to the repository root, so a sub-project lists its own folder
(`/landings/sundial/`). `bootstrap` runs in the sub-project's folder of the new worktree. When
that folder is not in the new worktree, start exits 2 with the cause git gives: when the
commit lacks the folder (`git cat-file -e REF:FOLDER` fails), `landings/new is not in
origin/main: commit it (and push it, for a branch of origin), or pass another --from REF`,
else `the sparse patterns leave landings/new out`. It removes the worktree and the branch it
made. `kit task candidate` exits 2 the same way (`commit it`) and keeps its worktree, as its
other failures do, and `kit shot --compare` exits 2 (`... or compare another REF`) and removes
its temporary worktree. start and candidate print the sub-project's folder in the new
worktree, where its task commands run, on a line `project: FOLDER`, and as `project` in
`--json`.

In a repository without an origin (`git remote get-url origin` fails) the task commands work
locally, at the top and in a sub-project alike. The base is the local branch `[task] base`
names, else `main`, else `master`, whatever the main checkout has checked out. A `[task] base`
that does not exist exits 2; when none of them exists, the commands that need the base (start
without `--from`, sync, `sync --check` and candidate without `--onto`, land) exit 2 asking for
`[task] base`. start branches from it without a fetch, takes `[task]` from the checkout, and
records the commit it started from in git's config as `branch.BRANCH.kitStart` (with an origin
too; a failure to record it removes the new worktree and branch). sync merges the base (git's
message `Merge branch 'main' into feat/x`) and moves `kitStart` along when the branch had no
commits of its own; `sync --check` and candidate default `--onto` to it. land needs no Gitea
and no PR: the task merged when its branch's tip, or without a branch its worktree's HEAD, is
in the base and differs from `kitStart` (a branch kit did not start has none). A task with no
commits of its own exits 1 with `t1 has no commits of its own; use --drop to remove it`, an
unmerged one deletes nothing and exits 1. land prints `skipped origin/BRANCH: no origin`,
removes the worktree when its HEAD is in the base and deletes the local branch, by the rules
below; with neither a branch nor a worktree it still removes `runtime/NAME/` and the
candidate and prints what it skipped, and without `runtime/NAME/` either it exits 1 with
`BRANCH has no branch or worktree to land`. `--drop` skips the PR and the remote branch with
`no origin`, and keeps a detached worktree only when its HEAD is outside the local branch;
when no base exists it drops only a branch kit started. An `origin/X` for `--from` or `--onto`
exits 2. `kit pr` and `kit issue` still exit 2 without an origin.

**`kit task start NAME [--from REF] [--sparse PATTERN]...`**

- refuses with exit 2 when the worktree lies inside the main checkout and git does not ignore
  it (with the hint to add its first folder, such as `.claude/`, to `.gitignore`), when the
  worktree directory or the branch exists; it checks the worktree before it reaches origin,
  and the branch too with a `kit.toml`;
- reads origin's default branch from `git ls-remote --symref origin HEAD`, fetches it and
  creates the worktree on a new branch from `origin/DEFAULT`, without upstream (`kit pr open`
  sets it when it pushes); git creates the folders above the worktree;
- with `--from REF`, branches from REF instead: `origin/X` is fetched first (exit 2 when origin
  answers without a branch X), `origin/HEAD` is origin's default branch, anything else is a
  local branch, a tag or a SHA (exit 2 when it names no commit);
- in a checkout without `kit.toml`, takes `[task]` from `origin/DEFAULT:kit.toml`, except
  `worktrees`, with `--from` too, since the checkout may predate it (box's main checkout named
  a task `kit-adoption` instead of `feat/kit-adoption`), and the defaults when origin has none
  either;
- with `sparse` or `--sparse` patterns (the option adds to the setting, for this worktree
  only), adds the worktree with `--no-checkout`, runs `sparse-checkout set --no-cone` with the
  patterns and then checks the branch out, as acme needs; when either fails, it removes the new
  worktree and branch, so a rerun can start afresh, and exits 1 (2 when the sub-project's
  folder is missing);
- runs the `bootstrap` commands with their output on stderr; a failing one exits 1 and leaves
  the worktree in place;
- prints the worktree's path and the branch, with `--from` the base and its short SHA, and in
  a sub-project a line `project:` with its folder in the worktree (`--json` has `path`, the
  base, REF or origin's default branch, the head SHA, and `project` in a sub-project):

```
/home/me/dev/app/.claude/worktrees/demo ag/demo
/home/me/dev/app/.claude/worktrees/fix ag/fix from origin/release f3ca107
/home/me/dev/site/.claude/worktrees/hero lp/hero
project: /home/me/dev/site/.claude/worktrees/hero/landings/sundial
```

**`kit task sync [NAME]`** merges origin's default branch into the task's branch, in the
task's worktree or by default the current one. On box agents merged origin/main
into task branches by hand 354 times and worked through conflicts in 368 commands; marker greps,
`resolve.py` and `git merge-tree` ran ~530 times. It

- refuses with exit 2 on a detached HEAD, on origin's default branch, when a merge is already
  in progress, or when NAME has no worktree; with tracked changes (`git diff HEAD`) it exits 1
  listing them, and never stashes;
- reads origin's default branch from `git ls-remote --symref origin HEAD`, as `start` does,
  fetches it and merges the fetched commit with `git merge --no-edit` and git's usual message (`Merge remote-tracking branch 'origin/main' into feat/x`); a branch
  without commits of its own fast-forwards. It never rebases, since the branch is published,
  and never pushes;
- prints `up to date` when the branch has every commit already, or one line with the count of
  commits merged and of files the merge changed;
- on conflicts leaves the merge in progress to resolve, prints one line per unmerged file with
  the line ranges of its conflict markers (as long as the file's `conflict-marker-size`
  attribute, 7 by default), or the kind of conflict where it has none
  (`deleted by them`, `added by us`, a binary file's `both modified`), and exits 1;
- `--json` prints `branch`, `onto`, the full `sha`, `commits`, `files` and `conflicts` (`path`,
  `kind`, `lines` as `[start, end]` pairs).

```
merged origin/main 3f2a9c1 into feat/x: 12 commits, 30 files
conflict src/app.rs: 40-52, 300-310
conflict docs/old.md: deleted by them
```

**`kit task sync --check [BRANCH...] [--onto REF]`** predicts the same merge without making it:
for the current branch, or each BRANCH, `git merge-tree --write-tree` (git 2.38+) merges it with
origin's default branch, fetched, or REF. BRANCH is a branch, any commit, or a task NAME: a
BRANCH that names no commit stands for `branch_prefix` + NAME, the prefix taken as `start`
takes it (the `kit.toml` around the current directory, else origin's). `origin/X` as REF is fetched
first, and `origin/HEAD` is origin's default branch; a branch origin lacks exits 2, a fetch that
fails otherwise (network, access) exits 1 with git's error. It writes only objects, so the
worktree, the index, HEAD and the branches stay as they were. It prints one line per branch:
the conflicted files, `clean` with how many commits it is behind, or `error:` with git's one-line
reason for a branch git refuses to merge (unrelated histories), and goes on with the others.
It exits 1 when any branch conflicts or fails; an unknown BRANCH or REF exits 2, a git older
than 2.38 exits 1 once, naming the version it needs. `--json` prints an array of
`branch`, `onto`, `behind`, `conflicts` and `error`.

```
feat/x clean, 3 behind origin/main
feat/y conflicts with origin/main: src/app.rs, docs/old.md
```

**`kit task candidate [NAME] [--onto REF]`** builds what the task's PR would merge into, to
test it before the merge, without touching the task's branch or worktree: acme's
`candidate_merge.py` ran ~245 times in 45 days. It merges origin's default branch, fetched, or
REF (taken as `sync --check` takes it) into the current worktree's HEAD with
`git merge-tree --write-tree`, commits the merged tree with `git commit-tree` (two parents, no
ref, kit's identity, no signature) and checks the commit out on a detached HEAD at
`<state>/candidate/HASH/NAME`, where `<state>` is kit's state directory and HASH that of the
git directory the repository's worktrees share: outside every worktree, one folder per
repository, the same path from any of its worktrees and jobs. It uses the `[task]` sparse
patterns and bootstrap commands of the `kit.toml` around the current directory, as `start`
does. NAME is by default the current branch without its `branch_prefix`, with `/` turned into
`-` (`feat/x` gives `x`, `fix/x` gives `fix-x`); on a detached HEAD it is required. A candidate
is kit's scratch: kit replaces and removes it by force, with what was changed or added in it.
It

- takes HEAD only, and warns on stderr when `git status --porcelain` lists changes or untracked
  files;
- on conflicts, or a merge git refuses (unrelated histories), prints the line `sync --check`
  prints (`--json`: its object), builds nothing and exits 1; a previous candidate stays as it
  was;
- replaces kit's previous candidate at the same path, a detached worktree of this repository,
  with `git worktree remove --force --force`; it refuses with exit 2, removing nothing, when
  the current directory is inside it, or when the folder there is no worktree of this
  repository or has a branch checked out;
- a failing bootstrap command exits 1 and leaves the candidate in place;
- prints the path, the branch and HEAD, REF and its commit, and the merged tree, and in a
  sub-project a line `project:` with its folder in the candidate; `--json` has `path`,
  `project` in a sub-project, `branch`, the full `head`, `onto`, `onto_sha`, `tree` and
  `commit`.

```
/home/me/.local/state/kit/candidate/3f9c0a1e2b4d5c6f/x candidate of feat/x a2afc32 + origin/main 546495d: tree 8ce96e8
```

`kit task land NAME` and `--drop` remove the task's candidate, the detached worktree at that
path for NAME, by force, when they remove the task's worktree or it has none, and print
`deleted candidate PATH`; when the task's worktree stays, or the current directory is inside
the candidate, they print `kept candidate PATH` with the reason. A candidate of a task whose
worktree went outside kit stays until `git worktree remove --force` or the next candidate of
that NAME.

**`kit task land NAME`** cleans up after the task's PR merged. The task's branch is the one
checked out in the task's worktree, or on a detached HEAD the `branch_prefix` of that
worktree's `kit.toml` (only that key is read) plus NAME; only without those does the `kit.toml`
around the current directory count, or origin's when that directory has none, as in `start`,
because a main
checkout that predates a `kit.toml` the task added would look for the PR from NAME instead of
`feat/NAME`. land finds the open PR from the branch in this repository, or else the most
recently updated one in any state, and

- refuses with exit 2 when the current directory is inside the task's worktree (6 times
  removing it broke the cwd) or when the branch is origin's default branch or the one the main
  checkout is on, and with exit 1, deleting nothing, when the PR is not merged;
- runs `git fetch --prune origin`;
- deletes the remote branch only when `git ls-remote --heads` still shows it (13 times the
  deletion failed because the server had already deleted it), and only at the PR's merged head
  or a commit in the base; the push carries `--force-with-lease` at the SHA it checked, so a
  push in between keeps the branch;
- removes the task's worktree (a detached HEAD too), and no other,
  only when its HEAD, as git records it, is in the PR's head; one whose folder was deleted by
  hand, which `git worktree list` shows as prunable, is the task's too and loses only git's
  entry, so the worktree of a later task with the same name
  stays once it has commits of its own (one started from a base that fast-forwarded to the
  PR's head, with no commits yet, is removed); a PR head missing locally
  (Gitea's merge commit from `kit pr merge --update`) is fetched from `refs/pull/N/head`;
  `git worktree remove` runs without `--force`, so changes and untracked files keep it, but
  ignored files in it (`.env`, `runtime/`, `node_modules/`) are deleted with it;
- keeps any other worktree with the branch checked out, at whatever path, with a `kept` line
  naming it, and then keeps the local branch and `runtime/NAME/` too;
- deletes the local branch only after `git merge-base --is-ancestor` finds it in
  `origin/BASE`, so the branch of a squash merge stays;
- removes `runtime/NAME/` when it exists, git ignores it, and land removed the task's worktree
  or there was none; keeps it when that worktree stays for any reason (it may belong to a
  later task) or another one has the branch, when the current directory is inside it, or when
  it or `runtime/` is a symbolic link, and never deletes `runtime/kit/`, kit's own output
  directory, which a task named `kit` keeps (on macOS, which ignores case, `KIT` too);
- prints one line per item, `deleted`, `skipped` (nothing there) or `kept` with the reason,
  and exits 1 when something was kept:

```
skipped origin/kit-pr: not on origin
deleted /home/me/dev/toolkit/.claude/worktrees/kit-pr
deleted branch kit-pr
deleted runtime/kit-pr/
```

**`kit task land NAME --drop`** removes a task whose work was dropped (an option the owner
turned down, a PR closed unmerged), unmerged as it is. It throws work away, so run it only after
the owner chose to drop that work. The task's branch is PREFIX+NAME as `start` named it, by
the `kit.toml` around the current directory, else origin's, whatever the worktree has checked
out or its own `kit.toml` says. Before it closes or deletes anything it decides what refuses
and what stays; a worktree whose folder is gone holds nothing to lose. It

- refuses, deleting nothing, as `land` does when the current directory is inside the task's
  worktree or the branch is origin's default branch or the main checkout's (exit 2), when the
  task's worktree has another branch checked out (exit 2), and when that worktree has changes
  or untracked files, which it lists (exit 1); ignored files go with the worktree, as in
  `land`;
- closes the open PR from the branch, if there is one, as `kit pr close` does, and prints
  `closed #N URL`; a merged or closed PR stays as it is;
- deletes the remote branch at the SHA `git ls-remote` showed, with `--force-with-lease`, so a
  push in between keeps it;
- removes the task's worktree with `git worktree remove`, without `--force`; a detached HEAD
  goes only when it is in the local branch or the remote tip it deletes (fetched first when it
  is not here), and the line names its SHA; any other detached HEAD keeps the worktree, and with it `runtime/NAME/`, since it
  may hold a later task with the same name;
- deletes the local branch with `git branch -D`;
- keeps another worktree with the branch checked out, and then the local branch and
  `runtime/NAME/`, and treats `runtime/NAME/` by `land`'s rules otherwise;
- names each deleted branch's tip, so `git push origin SHA:refs/heads/BRANCH` or `git branch
  BRANCH SHA` restores it, and exits 1 when something was kept:

```
closed #12 http://gitea.example.com:3030/owner/toolkit/pulls/12
deleted origin/option-b at 4f1c2e0a9b8d7c6e5f4a3b2c1d0e9f8a7b6c5d4e
deleted /home/me/dev/toolkit/.claude/worktrees/option-b
deleted branch option-b at 4f1c2e0a9b8d7c6e5f4a3b2c1d0e9f8a7b6c5d4e
deleted runtime/option-b/
```

General cleanup stays with `box-hygiene`.

**`kit issue`** lists, shows, edits, opens and files issues; agents wrote `issue_edit.py` 53
times. Each write prints one line: the number, what it did, the URL and, for `edit`, what
changed, for `close --comment`, the comment's URL or, for `file`, the missing label's warning.
With `--json` it prints the same as an object whose `detail` holds that last field. A pull request number exits 2: Gitea serves pull
requests on the issue endpoints too, and kit would otherwise close or rewrite the PR.

```
#14 ticked http://gitea.example.com:3030/owner/toolkit/issues/14 - [x] run the tests
```

- `ls [--state open|closed|all] [--label L] [--query TEXT]` lists the issues on every page,
  newest first, one line each: the number, the title, the labels in brackets, the last update
  in the server's time zone and, when it is not open, the state. Pull requests are left out.
  Open is the default. Gitea ignores a label it does not have and lists every issue, so kit
  looks the label up first (ignoring case) and exits 2 without it. `--query` keeps the issues
  whose title, body or comments hold TEXT, together with `--state` and `--label`; an empty
  TEXT exits 2. Gitea's indexer matches several words as one phrase, in that order and next to
  each other, ignoring case and punctuation; it splits a camelCase word, so `ZebraFinch` does
  not find `zebrafinch`. The index lags a moment behind new issues and comments. `--json`
  prints the list with Gitea's field names. Agents ran `tea issues list` and `api issues?state`
  ~100 times, and `api issues?q` ~40.

```
$ kit issue ls --state all
#40 Follow-ups from kit steps 2-8 and items 10-14: unbuilt Next items and review findings (#11-#39)  2026-10-29 20:19
#30 kit issue file test, safe to ignore  2026-10-29 15:54 closed
```

- `show N [--comments]` prints the state, title and URL, then the body, and with `--comments`
  each comment under a line with its author, time and URL; `--json` gives each comment's `id`.
- `comment N --body-file F [--edit ID]` adds a comment with the file's text, or with `--edit`
  replaces the text of your comment ID on #N, as `kit pr comment` does. `--file F` still works.
- `edit N --replace OLD NEW | --tick TEXT` reads the issue first and sends its
  `content_version`, so a concurrent edit fails with 409 instead of being overwritten.
  `--replace` refuses with exit 2 an `OLD` that is empty, missing or repeated, as `kit pr
  update` does, and one that is an option of the command (`--tick`), which means NEW was left
  out. `--tick` checks the one unticked task list line that contains `TEXT`, marker included: a
  `[ ]` after a `-`, `*` or `+` bullet or a `1.` or `1)` number, at any indent. It exits 2 when
  no unticked line or several contain it, and says so when the matching item is already ticked.
- `close N [--comment F]` comments first, then closes; an issue that is not open exits 1. The
  close sends no `content_version`: it changes only the state, and Gitea would refuse it with
  409 after an edit made since the read, with the comment already posted. When the close fails
  after the comment, the error names the comment's URL: the comment stays, and the issue may
  still be open or, after a timeout or an unreadable answer, already closed (`kit issue show N`
  tells). `--body-file F` is another name for `--comment F`.
- `new --title T --body-file F` opens an issue.

**`kit issue file --title T --body-file F [--repo NAME|OWNER/REPO] [--label L] [--to N | --new] [--timeout 100]`**
files a bug found outside the task: agents wrote about such bugs in ~78 sessions and filed an
issue in 26.

```
$ kit issue file --title "kit issue file test, safe to ignore" --body-file body.md --repo toolkit --label bug
#30 created http://gitea.example.com:3030/owner/toolkit/issues/30 warning: owner/toolkit has no label "bug"
$ kit issue file --title "Safe to ignore: kit issue file test" --body-file body2.md
#30 2026-10-29 kit issue file test, safe to ignore
kit: similar open issues in owner/toolkit: 1; comment on one with --to N, or file anyway with --new
```

- `--repo toolkit` takes the owner of origin's slug, so it means `owner/toolkit`, and needs
  an origin; `--repo OWNER/REPO` works outside a project too. Without `--repo` the repository
  is origin's. A part made only of dots (`..`) exits 2.
- Without `--to` or `--new` kit first looks for similar open issues. It lists every open issue
  (the listing reads Gitea's database, so it sees an issue filed a moment ago, which a search
  through the indexer may not) and scores each by its title: the shared words (lowercase,
  three letters or more, common words such as "the" and "with" left out) over the words of
  the shorter title. An issue is similar when it shares at least half of them, and at least
  two unless the shorter title has one word. With similar issues kit writes nothing, prints
  them (number, creation date, title; with `--json` an array with the URL and the score), most
  similar first, and exits 1; the agent repeats with `--to N` or `--new`. A title with no such
  words finds nothing.
- With none similar, or with `--new`, it opens the issue and prints `#N created URL`.
  `--label L` puts the repository's label of that name (any case) on it by id; when the
  repository has no such label the issue goes in without one and the line ends with a
  warning, which `--json` gives as `detail`.
- The title's white space, newlines included, is collapsed to single spaces for the new issue,
  the search and the comment of `--to` alike.
- A run that may open an issue holds the repository's `issue-file-owner--repo` slot (the slug
  in lower case, `/` as `--`, any other byte outside `a-z`, `0-9`, `.`, `_` and `-` as `%XX`)
  in the user's state directory (`<state>/slots`) from the listing to the create, waiting up
  to `--timeout` seconds (100 by default) while another run holds it, so two runs of one user
  for the same bug cannot both find none similar and both open one. Runs of other users or on
  other machines are not serialized. When the slot stays busy, kit lists and files nothing and
  exits 1 with `another kit issue file for OWNER/REPO is still running`. Rerun the same
  command: with `--new` it would skip the check and could file the other run's bug a second
  time.
- `--to N` adds the text as a comment on N instead, under the title in bold (Markdown marks
  escaped) and a blank line, and prints `#N commented URL`; it takes neither `--label` nor
  `--timeout`.
- The issue or comment ends with a footer that says where the bug was found: `Filed with kit
  issue file from OWNER/REPO at SHA.`, with the current project's slug (its name without an
  origin) and the full SHA of its HEAD; `Filed with kit issue file from NAME.` in a project
  that is not a git repository or has no commits; or `Filed with kit issue file outside any
  project.`

The auto-mode rules in `~/dev/box/setup/files/claude/settings.json` ("Solo Gitea Merges",
"Read-Only Inspection", "Finished Branch Cleanup") are written for `tea` and `git`. `kit` needs
rules of its own, in a separate box PR.

## kit init — a new project

**`kit init NAME [--dir DIR] [--public]`** starts a project: the folder `~/dev/NAME` (or DIR),
a git repository on `main`, a first commit, a Gitea repository of the selfhost login's user as
its origin, and NAME's line in `~/.local/share/claude-launchers/projects`. NAME is up to 100
ASCII letters, digits, `-`, `_` and `.`, starts with a letter, digit or `_`, and does not end
with `.git`, `.wiki`, `.rss` or `.atom` in any case. The repository is private unless `--public`.

kit checks everything that can refuse before it writes anything; each refusal exits 2:

- a bad NAME;
- DIR is a file, or lies inside another git repository (DIR itself or its nearest existing
  parent is checked with `git rev-parse --show-toplevel`);
- DIR is a repository whose HEAD is not `main`;
- Gitea already has OWNER/NAME with commits that local `main` lacks (the head of its default
  branch is not an ancestor of `main`): clone it instead;
- DIR's origin names another OWNER/NAME or another host than Gitea's (the host of `ssh_url` or
  `clone_url`, or an ssh alias whose `ssh -G` hostname is one, so `gitea-ssh:OWNER/NAME.git`,
  `ssh://` with or without `.git`, http and https all pass), or DIR has an origin and Gitea
  has no OWNER/NAME.

Without tea kit exits 3; a tea without the selfhost login fails with what tea said. The owner
is the login of `GET user`.

Then come the steps, one line each, `created`, `added` or `exists` for what was already there,
so a rerun finishes a run that stopped halfway and a folder with files and no origin gets the
rest:

```
created /home/me/dev/folio
created git repository, branch main
created AGENTS.md
created CLAUDE.md
created kit.toml
created .gitignore
committed 92e3e4a44f4915ddd26e097987c94d684794d998
created owner/folio http://gitea.example.com:3030/owner/folio
added origin ssh://git@gitea.example.com:2222/owner/folio.git
pushed main 92e3e4a44f4915ddd26e097987c94d684794d998
added folio to /home/me/.local/share/claude-launchers/projects
```

- The folder and `git init -b main`, unless DIR is a repository already.
- AGENTS.md (`# NAME`, that Codex and Claude Code read it, a pointer to `kit`), CLAUDE.md
  (`@AGENTS.md`), kit.toml (a header comment only) and .gitignore (`.claude/` and `runtime/`).
  A file that exists is never overwritten; an existing .gitignore only gets the two lines it
  lacks, with or without their slashes, appended (`added .gitignore: runtime/`). A file git
  ignores is skipped (`skipped kit.toml: ignored by git`).
- `git add` of the files kit wrote now and of those HEAD lacks; a file in HEAD with edits of
  the user's is not added. Then a commit `Start NAME: FILES` of the four whose staged content
  differs from HEAD, so one a failed commit left staged goes in on the rerun; FILES lists them.
  Other staged files stay out of it.
- `POST user/repos` unless Gitea has OWNER/NAME; origin set to its `ssh_url` unless DIR has
  one; `git push -u origin main`.
- NAME appended to the launchers' list unless a line holds it. With a DIR other than
  `~/dev/NAME` (both resolved through symlinks) kit skips it and says so (`skipped NAME in …`): the launchers open a name as
  `~/dev/NAME`.

`--json` prints the steps as an array of `{action, what}` at the end.

## kit dev, kit wait, kit port, kit slots — local runs

**`kit dev start [NAME]`** starts the project's dev server on a free port, waits until it
answers and prints its URL:

```
$ kit dev start
web http://localhost:38367/ ready after 0.2s, pid 274530, log /Users/me/.local/state/kit/logs/dev-fa7cc30fec1ddc98-web.log
$ kit dev start
web http://localhost:38367/ already running, pid 274530, log /Users/me/.local/state/kit/logs/dev-fa7cc30fec1ddc98-web.log
```

- The command comes from `[dev]` in `kit.toml`: `command` is a shell command with `{port}`
  where the port goes, `ready` the path that answers 200 once the server is ready (`/` by
  default). `[dev.servers.NAME]` adds servers of the same shape, started as `kit dev start
  NAME`; `[dev]` itself is `web`. A server's `pages`, a list of paths or `"sitemap"` as in
  `[page]`, are the pages `kit shot --pages --serve=NAME` and `kit site check --serve=NAME`
  take in place of `[page] pages`; an empty `pages = []` exits 2. A command without `{port}`
  or an unknown key exits with 2.
  ```toml
  [dev]
  command = "pnpm astro dev --port {port} --ignore-lock"
  ready = "/"
  [dev.servers.api]
  command = "uv run uvicorn app:app --port {port}"
  ready = "/health"
  [dev.servers.studio]
  command = "pnpm studio --port {port}"
  pages = ["/?scenario=main", "/history?studio=empty"]
  ```
- Without `[dev] command` kit guesses from the project: a package.json `dev` script that runs
  `astro` gets `--port {port} --ignore-lock` (Astro 7 moves itself to the background when it
  detects an agent, and `--ignore-lock` keeps it in the foreground), `next` gets
  `--port {port} --hostname 127.0.0.1` (Next listens on every interface by default), `vite`
  gets `--port {port} --strictPort`. It runs through pnpm, yarn or bun when their lock file is
  there, else `npm run dev --`. A folder with `index.html` gets
  `'<path of kit>' dev serve . --port {port}`, with the path of the running kit. A missing
  package manager exits with 3. kit guesses only when it has to start the server, so a
  running one is found even when the guess would fail now.
- The port is a free loopback port, held under a flock on `<state>/slots/port-N.lock` that the
  server inherits and holds as long as it runs, so two worktrees starting at once never pick
  the same one, even when the start that picked it is cut off. A port `kit port` leased stays
  out until its lease ends. Each start removes the port lock files nobody holds and no lease
  keeps any more.
- The server runs through `sh -c` in its own process group, with the project root as its
  directory. Its pidfile is `<state>/pids/dev-<root hash>-NAME.json` and its log
  `<state>/logs/dev-<root hash>-NAME.log`, emptied at each start. The root hash is a hash of
  the project root: the worktree root, or in a sub-project its folder, so each sub-project of
  a worktree has servers of its own.
- kit waits until `http://localhost:PORT<ready>` answers 200, checking every 200 ms, for
  `--timeout S` seconds (120 by default). A request may take all the time left, since a page
  compiled on its first request can take longer than `kit wait`'s 5 seconds. When the server
  exits first or the time runs out, kit prints the last 20 lines of the log, stops the group and
  exits with 1. A timeout too large for the clock exits with 2 before anything starts.
- Starts of the same server in the same worktree take turns under a flock, which `--serve` also
  holds while it uses a server it started. kit prints a line when it has to wait for the flock,
  waits up to `--timeout` seconds for it and exits with 1 after that; the start's own `--timeout`
  counts from the moment it gets the flock. A second `start` waits the same way until the running
  server answers and prints its URL, so a start that was cut off before it answered is never
  reported as ready. When the server never answered, kit stops it as above. When it answered
  once (the pidfile records `"ready": true`), kit prints the log (except after a signal)
  and exits with 1 but leaves it
  running, since an agent may be using it and a compile error can fail its page for a while.
- `--open` puts the server in front of the owner through box's `show --port PORT`; where `show`
  is missing or fails, kit prints a warning and still exits with 0.
- `kit shot --serve` and `kit probe --serve` start `web`, and `--serve=NAME` the server NAME,
  the same way and stop it when they end, unless it was already running.

**`kit dev stop [NAME]`** sends SIGTERM to the server's process group, SIGKILL after 5 seconds,
and removes its pidfile. It never matches processes by name.

**`kit dev ls`** lists the servers of every worktree on the machine, one line each: name,
worktree, URL, pid, uptime and log. It removes the pidfiles of servers that have ended, under
the flock that starts take, and leaves the pidfile of a server a start is busy with; it never
signals a process. `--all` adds a line for every TCP listener a connection to loopback reaches
(on 127.0.0.0/8, ::1, 0.0.0.0 or ::; `::ffff:127.0.0.1` shows as 127.0.0.1), by port and
address, and then removes nothing: `4321 127.0.0.1 pid 777 node astro dev in /home/u/dev/appdock (kit dev web)`. The
command line and directory are the lowest pid's of those that hold the socket, and the
directory is shown as the nearest folder above it with `.git`, as it is when there is none,
and as `/path (deleted)` when it was removed. The mark in parentheses is `kit dev NAME` when
the process's group is that of a dev server, `kit browser`, `kit test`, `kit run` or `kit ssh`
when it is that of another running process with a kit pidfile, `kit port lock` when kit's lock
on the port is held by a process of the listener's group or of a kit group, as for a
container's port proxy of a dev server (on Linux, from `/proc/locks`; kit never takes the lock
to find out), `kit port lease` when
the port has a `kit port` lease that has not ended, and `not kit` otherwise. A socket of
another user's process has the pid `-` and neither command nor folder. On Linux kit reads
`/proc/net/tcp` and `tcp6` and finds the pids through the `socket:[INODE]` links of its own
processes' descriptors; on the Mac it runs `lsof`, which lists only the user's own sockets,
and exits 3 without it (unverified on a Mac). `--json` prints the results of all three
commands as structured data; for `start` it adds `started` (whether this call started the
server) and `ready_after` (the seconds it took to answer, null when it was already running),
and `ls --all` prints `{servers, listeners}` with `port`, `address`, `pid`, `command`,
`worktree` and `kit` (null for `not kit`) for each listener, while plain `ls` keeps its array
of servers.

**`kit dev serve DIR --port P`** serves the folder DIR the way static hosting does, in the
foreground until a signal. It is meant for `[dev] command` (`kit dev serve dist --port {port}`)
and the guess above, so start it through `kit dev start`, which picks the port, logs and stops
it. Projects kept their own servers for this (appdock's `serve.mjs`, folio's `serve-out.mjs`,
Sundial's `serve.py`, written because `http.server`'s listen backlog of 5 dropped connections).

- It listens on 127.0.0.1:P and on [::1]:P where the machine has IPv6, with a backlog of 128,
  and prints `serving DIR at http://localhost:P/` once, then one line per request
  (`GET /a/ 200 3 KB`), which `kit dev start` sends to the log. It does not read kit.toml.
- HTTP/1.1 GET and HEAD with keep-alive, each connection on a thread of its own; any other
  method gets 405. A connection silent for 5 seconds is closed. A request head over 16 KiB
  gets 431 and a malformed one 400. After an error or a request with a body, the server
  answers, stops sending and reads what the client still sends for up to a second before it
  closes, so the client gets the answer.
- Paths are percent-decoded; a NUL or a `..` segment gets 400. A path that resolves, through
  symlinks too, outside DIR gets 404. A directory without the trailing slash gets a 301 to
  `path/` with the query kept, and `path/` serves `path/index.html`. An unknown path gets
  `DIR/404.html` with status 404, or a plain `Not found`.
- Every answer has `Cache-Control: no-store` and a Content-Length. Content-Type comes from the
  extension (HTML, CSS, JS, JSON, CSV, source maps, SVG, PNG, JPEG, WebP, AVIF, GIF, icons,
  fonts, MP4, WebM, MOV, MP3, M4A, Ogg, WAV, WebAssembly, PDF; `application/octet-stream`
  otherwise). A single `Range: bytes=A-B` gets 206 with that part, so videos seek; a range
  that starts past the end gets 416, and several ranges, another unit or bad syntax get the
  whole file.
- A DIR that is not a folder exits with 2, a port that cannot be bound on 127.0.0.1 or on
  [::1] with 1.

Today 46 of 87 background starts never checked readiness. Agents waited 486 times with `curl`
and 296 times with an `until grep` loop over a log. In two weeks of October 2026 they wrote 947
poll loops (`until` or `while` with `sleep`) in 33 sessions on box (acme-dashboard 543, vaultly
203) and 106 on the Mac, most of them waiting for a log to show one of several markers, such as
a ready line or an error.

**`kit wait`** waits for one thing, checking again every 200 ms, and gives up after `--timeout S`
seconds (30 by default):

- `--url U [--status N]`: the URL answers with status N (200 by default), after redirects; a
  3xx status is checked on the first answer, without following the redirect. The request goes
  through the proxy variables like curl, and `NO_PROXY` keeps localhost direct;
- `--port P`: 127.0.0.1 or ::1 accepts a TCP connection on P;
- `--file F [--contains TEXT]... [--match REGEX]...`: the file or directory exists; with
  markers, a line of the file holds one of the texts or matches one of the regular expressions
  (Rust `regex` syntax). Both flags repeat, and the wait ends at the first marker found, the
  earliest line first, then the order `--contains` before `--match`. A line ends at `\n`,
  `\r\n` or `\r`, and the unfinished last line counts once it holds a character, so an empty
  file has no lines. The first check reads the whole file, a later one only what it gained,
  and the whole file again when it shrank, another file took its name or the first or last 64
  bytes the checks read changed, as when a log is cut and written again past its old end; a
  rewrite that keeps both goes unseen. A header rewritten in place has the whole file read
  again once per change, so a log that rewrites its header on every write is read whole at
  every check. A check reads for at most 5 seconds, in 1 MiB chunks, and the next one goes on
  where it stopped without the 200 ms pause, though never twice in a row, so a huge log takes
  several checks. A line still unfinished at a check is kept for the next one up to its last
  64 KiB, so a regular expression may miss a match that spans more of a longer line, and `^`
  does not match where the kept part starts; such a line prints with `…` in front. A marker
  that was already there before the wait ends it at once;
- `--file F --quiet S`: F exists and has kept its size, mtime and inode for S seconds, counted
  from its mtime or from the check that saw them change, whichever is later, as when a job
  stops writing its log; an mtime in the future counts from the first check. A file already
  quiet when the wait starts ends it at once; to wait for
  the next write to a file that is old at the start, use `--changed`. With markers, both run in
  every check and the first to fire ends the wait, the markers once they have read the whole
  file; the line says which (`quiet for 5s: 48 KB, last line: …`, or the marker);
- `--file F --nonempty`: F holds at least a byte, or a directory an entry (`not empty: 28 B`;
  `empty` while it does not). It combines with markers, which a non-empty file needs anyway,
  and with `--quiet`, which then also needs a byte;
- `--file F --tail N` (1 to 200): after the result line, ready or not, kit prints the file's
  last N lines, read from at most its last 64 KiB per line, each cut to 200 characters; when
  kit gives up they come before its error line on stderr;
- `--pid N`: the process has exited; a zombie counts as exited;
- `--gone REGEX`: no process of this user has a command line matching REGEX, anywhere in it
  as `pgrep -f` matches (on Linux the real uid from `/proc/*/status`, then that user's
  `/proc/*/cmdline`, the arguments joined by spaces; on the Mac
  `ps -axww -o pid=,ppid=,uid=,command=`, whose `ww` keeps long command lines whole). kit, the
  parents it had when the wait started and its `ps` never count,
  so the shell that runs `kit wait --gone 'sleep 30'` does not match itself; a pipeline
  neighbour such as `| grep sleep` does. It only reads. While one matches, kit saw `pid 123
  still runs: sleep 30`; then `no process matches /sleep 30/`;
- `--until -- PROGRAM [ARGS]`: the hatch for any other condition, in place of an `until …;
  do sleep 1; done` loop. kit runs the program, without a shell (`sh -c '…'` gives one), in
  the current directory, at most once a second, until it exits with 0. Each run starts in a
  process group of its own with a pidfile, `wait-<kit pid>-<pid>`, in kit's state directory,
  its stdout and stderr go to a log, `wait/until-<kit pid>-…` in the output directory, which
  kit removes at the end, and it may take the time left; the first run always starts, a later
  one not with less than 100 ms left. At `--timeout`, on Ctrl-C, SIGTERM or SIGHUP (kit then exits with 128 + the signal)
  and right after the program exits, kit kills its group with SIGKILL, so nothing it started
  outlives the run. The next `--until` stops what a kit killed with SIGKILL left and removes
  its log. The line names the run and its last output line (`exit 0 on run 3, last line: call
  3`); a run the deadline cut short follows the run before it (`exit 1 on run 4, …; run 5
  stopped at the deadline after 0.4s`). A program that is not found exits with 3 before the
  first run. When the first run cannot start, for any reason (a missing `#!` interpreter, no
  execute permission), kit exits with 3 at once, after the `--json`
  object with `ready` false and the error as `last`; a later run that cannot start, as while
  its binary is relinked, is a failed run and kit goes on;
- `--changed PATH`: the file or directory changed since the wait started. kit keeps a file's
  size, mtime, inode and, for a regular file up to 1 MiB, a hash of its content, or a
  directory's own entries (not their contents) with their type, size, mtime and inode. A
  check hashes the file again when its size, mtime or inode changed, else at most once a
  second; a FIFO, socket or device is never opened. The line says what changed:
  `created`, `removed`, `size 1 KB → 3 KB`, `content changed`, `modified` (only the time or
  the inode), `replaced by a directory`, or for a directory `added a, b; removed c; changed d`,
  with at most 5 names and then `and N more`;
- `--ref REF`: the git ref points at another commit than at the first check, appeared or went,
  in the project's checkout (exit 2 outside one). A local ref is read with `git rev-parse`
  every second; `origin/NAME` asks origin with `git ls-remote origin refs/heads/NAME` every 5
  seconds and fetches nothing. git never prompts (`GIT_TERMINAL_PROMPT=0`, and ssh runs with
  `BatchMode=yes` unless `GIT_SSH_COMMAND`, `GIT_SSH` or `core.sshCommand` names another). A
  git call that takes longer than 15 seconds or the time left is stopped with its process
  group. A failed call shows git's first error line, and so does a stopped one before git
  ever answered; after an answer, a stopped call leaves the last answer as what kit saw;
- `--host ALIAS` with `--url`, `--port`, `--file` (with its markers, `--nonempty` and
  `--tail`), `--pid` or `--gone`: the same check runs on the host (an alias from
  `~/.ssh/config`, or `USER@HOST`) every 2 seconds, as POSIX sh that kit builds and quotes and
  feeds to `sh -s` over ssh, as `kit ssh read` does; it only reads. Each ssh call runs with
  `BatchMode=yes` in a process group of its own, is bounded by the time left and connects
  within `ConnectTimeout` of at most 10 seconds; after an answer, none starts with less than
  a second left. The checks share one connection: the first ssh starts a master
  (`ControlMaster=auto`, its socket in `/tmp/kit-UID-ssh/`, one per wait) that ends when the
  wait does (`ssh -O exit`, stopped after 5 seconds), or 10 seconds after its last check. A
  check cut short by the time left or a signal kills its ssh alone, so the master and its
  ProxyCommand stay; an ssh killed by a signal kit did not send is one failed check. The
  checks write no pidfile: the wait first stops the ssh of reads a killed kit left.
  The host needs curl for `--url` (sent as given, with `-g`; a request takes at most 5
  seconds), bash's `/dev/tcp` or `nc -z` for `--port` (its 127.0.0.1 or ::1; nc also when
  bash was built without `/dev/tcp`), awk, `tail`, `head`, `wc` and `cksum` for markers,
  `tail` and `cut` for `--tail`, and `pgrep` with `-a`, `-f` and `-u` for `--gone`; a host
  without one exits 3. `--file` alone tests `-e` and `-s`; the size it prints comes from
  `stat -c`, and markers fall back to `wc -c` without it. There `--match` and `--gone` are
  POSIX extended regular expressions (awk's and `pgrep -f`'s), and a pattern the host rejects
  exits 2. A line ends at `\n` (a `\r` before it is dropped); a check reads at most 64 MiB,
  and the next one goes on at once; a file that shrank, got another inode, or whose 64 bytes
  before where the last check stopped changed is read again from its start. `--tail` prints
  at most 2 KiB of each line. `--gone` matches the ssh user's processes, without the check's
  own shell and its parent, sshd's session. What ssh says when it fails, such as a refused
  connection, is what kit saw, and the wait goes on. `--until`, `--changed`, `--ref` and
  `--quiet` with `--host` exit 2, and so does an alias that is empty, starts with `-` or holds
  whitespace.
  The line and `target` in `--json` start with `ALIAS: `, and `--json` adds `host`.

A request or connection attempt takes at most 5 seconds. When the thing is ready, kit prints
one line with what it saw and how long it took:

```
$ kit wait --url http://localhost:4321/
http://localhost:4321/ answered 200 OK after 2.2s
$ kit wait --file runtime/dev.log --contains "ready in" --match '(?i)\berror\b' --timeout 10
runtime/dev.log matches /(?i)\berror\b/ on line 7: Error: listen EADDRINUSE :::4321 after 1.8s
$ kit wait --file runtime/job.log --quiet 5 --timeout 600
runtime/job.log quiet for 5s: 48 KB, last line: done in 212s after 214.3s
$ kit wait --changed dist --timeout 60
dist added app.css, app.js; removed old.js after 3.1s
$ kit wait --ref origin/main --timeout 900
origin/main moved 50db54c → 1a2b3c4 after 312.4s
$ kit wait --file runtime/out.log --nonempty --tail 2
runtime/out.log not empty: 28 B after 1.0s
five
six
$ kit wait --gone 'sleep 30' --timeout 40
/sleep 30/ no process matches /sleep 30/ after 27.1s
$ kit wait --timeout 60 --until -- sh -c 'curl -fsS localhost:8080/health'
sh -c curl -fsS localhost:8080/health exit 0 on run 3, last line: ok after 2.2s
$ kit wait --host web --url http://127.0.0.1:8080/health --timeout 60
web: http://127.0.0.1:8080/health answered 200 OK after 4.1s
```

The line names the marker found, with its line number and text; kit exits with 0 for any
marker, so the agent reads which one it was. On timeout it exits with 1 and names the last thing
it saw: the status that came back, the connection error, a missing file, a process still
running, or for markers all of them with the bytes read and the last line that was not blank
(`no "ready in" or /(?i)\berror\b/ in 114 B, last line: compiling module 6`), with `so far`
after the size when part of the file was left unread; `--quiet` adds the size and how long
ago the file was written, `--changed` says `unchanged` or `missing`, `--ref` the commit it
points at (`at 50db54c`), `missing`, or git's error. When the deadline cuts the last
request short and it times out, kit names what the attempt before it saw. `--json` prints
`target`, `ready`, `seconds` and `last` in both cases, and `marker`, `kind` and `line`: the
marker found (the text as given, or `/REGEX/`), `text` or `regex`, and its line number, all
null when no marker ended the wait. It also prints `changes`, the list of what `--changed` saw
change (`added a`, `size 1 KB → 3 KB`), empty otherwise, and `from` and `to`, the full SHAs of
`--ref` at the first check and at the end, null for a missing ref, and `to` also when the wait
gave up; `exit`, the exit code of `--until`'s last run, or of the run before one the deadline
cut short (null without `--until` and after a run a signal killed), and `tail`, the lines `--tail` printed, empty otherwise.
`--status` without `--url`, `--contains`, `--match`, `--quiet`, `--nonempty` or `--tail`
without `--file`, a `--match` or `--gone` that does not parse (kit prints the last line of the
parser's error, such as `error: unclosed group`), a `--contains` with a line break and a
`--changed` PATH kit cannot read exit with 2, and so does a `--timeout` too large for the
clock.

**`kit port [--hold S] | kit port --release PORT`** leases a free loopback port to a server kit
does not start, such as one a script or a test harness runs, and prints the port alone
(`41234`), so a script can take it from the output. When the system's ephemeral range
(`/proc/sys/net/ipv4/ip_local_port_range` on Linux, `net.inet.ip.portrange.first` on the Mac)
starts at 21000 or above, kit picks the port at random from 20000 up to the range's start;
otherwise the port is one the system gives to a bind to port 0, so it lies in the ephemeral
range. kit takes a port that nothing listens on at 127.0.0.1, ::1, 0.0.0.0 or `::`, under the
same lock as `kit dev start`, and writes a record with the lease's end, now plus `--hold S`
seconds (600 by default, 1 to 86400), into `<state>/slots/port-N.lock`. The lease outlives
kit: until it ends, `kit dev start`, test stages that use `{port}` and other `kit port` calls
skip the port, though no process holds its lock, and below the ephemeral range the system does
not hand it out either. A program that picks a port number itself can still take a leased
port, and so can the system in the ephemeral range. The next call that takes a port removes
the files of ended leases. `--release PORT` ends a lease early and prints `released PORT`. It
waits up to 2 seconds for the lock, which a call taking a port holds for a moment, and exits
with 1 for a port with no lease (`port 41234 has no lease`) or one whose lock stays held
(`port 41234 is in use by pid 5555`, or `port 41234 is in use: its lock is held` when the
record names no running process). `--json` prints `port` and `until`, in seconds since the
epoch, or `released`. A `--hold` out of range exits with 2.

**`kit slots`** shows what the machine is busy with, so an agent can tell a wait for a slot
from a hang. It only reads and exits with 0:

- the first line: the load averages, the cores, the memory available and the swap free
  (`load 3.2 2.9 2.1 on 8 cores, memory 5.1 GB available of 16.0 GB, swap 1.0 GB free of 2.0
  GB`), from `/proc/meminfo` on Linux and on the Mac from the host's page counts, where the
  free (speculative included) and inactive pages count as available;
- the browser, test and video slots held of their capacity (`browser 1/4 held, test 0/4 held,
  video 0/1 held`);
- a line per held lock in `<state>/slots/`: `browser-0 pid 1234 2m kit shot … in /path`, a
  port of a dev server as `port-41234 pid 5555 3h web dev server in /path`, and the project
  lock of test stages, the `kit replace` and `kit issue file` locks and a `-turn` lock, which
  a command holds while it takes its slots, the same way. A command that takes slots writes
  this record, one JSON line, into their lock files and empties them when it lets go; `kit dev
  start` writes the server's pid instead of its own once the server answers, also when it
  finishes a start that was cut off. A lock without a record shows its holder from
  `/proc/locks` on Linux and `held` on the Mac. A holder that no longer runs, or a pid another
  process now has (its start time differs from the record's, or on Linux none of its
  descriptors holds the lock), shows as `pid 1234 gone kit shot … in /path`; on Linux, when a
  process it started still holds the lock through an inherited descriptor, as a dev server or
  a test stage does after its kit was killed, as `pid 1234 gone kit dev start … in /path, held
  by pid 5678 3h … in /path`;
- a line per lease of `kit port` that has not ended, whose lock nobody holds once its kit has
  ended: `port-41234 leased for 9m more, kit port in /path`;
- a line per lock of `[slots] locks` in kit.toml, by its path from the project root: its
  holder as above, `held`, or `free`.

On Linux kit tells a held lock from `/proc/locks` (flock, POSIX and open file description
locks), matched by the file's device and inode, without touching the lock; a file with no entry
is free. The Mac lists no locks, so there kit takes a lock without waiting for a moment and lets
go at once when it gets it; a command that tries the same lock in that moment finds it busy.
Linux falls back to the same probe for a file when `/proc/locks` cannot be read, and when an
entry has the file's inode on another device, as on btrfs and overlayfs, which list the file
system's device there. `--json` prints `load`,
`cores`, `memory` (`total`, `available`, `swap_total` and `swap_free` in bytes), `kinds`
(`kind`, `held`, `capacity`) and `locks` (`path`, `kind`, `held`, `pid`, `running`,
`command`, `cwd`, `since`, in seconds since the epoch, and `held_by`, the process that holds
the lock for a gone holder, with `pid`, `command`, `cwd` and `since`, and `until`, the end of a
lease of `kit port`, in seconds since the epoch), with the free project locks and the leases,
whose `held` is false, among them.

## kit site check — site checks

`kit site check [TARGET | --serve[=NAME]] [--live URL [--resolve HOST:IP] [--cacert FILE]
[--header 'Name: value']...] [--page PATH]... [--max-pages N] [--width W,...] [--engine chromium,webkit] [--reduced-motion] [--clock ISO] [--timezone TZ] [--locale TAG] [--timeout 30]` opens every
page of a site at each width and checks it the way `~/dev/appdock/tests/smoke.spec.ts` and
`tests/a11y.spec.ts` do. The widths are `--width`, else `widths` in `[site]` of `kit.toml`, else 1440, 390 and 360,
each once in its first order; a width outside 1 to 10000 and an empty `widths` exit 2, and so
does `--width` without TARGET or `--serve`. A width under 600 emulates a phone: isMobile and
touch at device pixel ratio 2, and in WebKit the iPhone user agent as well. A page without `<meta name="viewport">` then lays out 980 pixels
wide, as on a phone, and gets the problem `viewport: no <meta name="viewport">, …`. A phone-only
site, such as box's Mini App, takes its own width:

```toml
[site]
widths = [393]
dashes = false
```

`--engine chromium,webkit`, comma-separated or repeated, checks the pages in the browser
engines given, as in `kit shot`: Chromium by default, both one after the other under one
browser slot, Chromium first, each page at every width. The pages are listed once. A problem or
warning both engines found prints once as it is; one that only one engine found names it after
the width when the line has one (`/ 390 webkit overflow 28px: div +28`), else first
(`/about/ webkit console error: …`), so a problem whose text differs between the engines prints
once for each, as does a status only one engine got (`/ webkit status 500`). axe-core audits in
the first engine alone, Chromium when both run, and its lines name no engine. The blank-page
check of the settings runs in each engine, so a setting only WebKit refuses, such as a time
zone, exits with 2 and a WebKit that does not start ends the check with its error, both before
a server starts. The link, Open Graph and 404 requests go over HTTP once, for the links either
engine saw; a listed page counts as a link that resolves only when every engine loaded it. A
missing WebKit exits with 3 and another engine name with 2. A WebKit that fails later, or stops
the check with a mistake of the run, ends it after Chromium's reports, which print without the
`--live` checks, and kit exits with its error. Only the Linux WebKit build (2359, on box) has
been tried; the Mac's is unverified.

TARGET is a site such as `localhost:4321` or `https://example.com`. `--serve[=NAME]` checks the
project's dev server NAME of `[dev.servers]` (`web`, the `[dev]` command, by default) in its
place, as in `kit shot`: the one this worktree runs, or one kit starts and stops after the
results have printed. `--live` checks a production site over HTTP as well, or alone. The pages
are, in order:

- `--page PATH`, repeated for more pages, on TARGET, the dev server and `--live` alike, each
  page once: a path such as `/account/?state=trial`, a relative one such as `pricing` or `?x=1`
  that resolves against the site's URL, or a URL on the origin of TARGET or `--live`, whose
  path goes onto each site checked. A URL on another host, and with `--serve` a path without a
  leading slash, exit 2 before a server starts or a page loads;
- `pages` in `[page]` of `kit.toml`, paths on TARGET, and with `--serve=NAME` the server's
  `pages` in `[dev.servers.NAME]` when it has them; `pages = "sitemap"` goes on to the
  sitemap;
- the pages of TARGET's `/sitemap.xml`, else of `/sitemap-index.xml` and the sitemaps it lists,
  with their production host replaced by TARGET's; a gzipped sitemap is read unpacked. A
  sitemap over 50 MB, packed or unpacked (the sitemap protocol's limit), one that is not valid
  gzip, and a listed sitemap that is missing or is not a sitemap stop the check with exit 1.
  Each page costs a visit per width, so only the first `--max-pages N` (100 by default) are
  checked, in the sitemap's order. A sitemap that lists more prints
  `kit: the sitemap of https://astro.build/ lists 344 pages: checking the first 100; --max-pages raises it`
  on stderr, and the same line is a warning on the first page's report, so `--json` has it. An
  index's sitemaps are read in order until `--max-pages` pages are in, and then the line says
  `lists at least N pages`; an index that lists more than 1,000 sitemaps gets the warning
  `URL lists N sitemaps: reading the first 1000`. `--max-pages` exits 2 with `--page`. Listed
  pages are checked whole, so `--max-pages` caps only the sites that read a sitemap: with
  `--serve` and `--live`, when one lists pages and the other reads a sitemap, it applies to
  the sitemap's. When no site checked reads a sitemap, it is left out with a note on stderr;
- TARGET alone, with a note on stderr.

Each page opens as in `kit probe` (a fresh browser context, the `[page]` setup with
`--reduced-motion`, `--clock`, `--timezone` and `--locale`, network idle, fonts, a fresh start
when the dev server reloads the page). The problems, one line each, after the page's path:

```
/ dash: span "…tickets during April–September 2025 than…"
/customers/ dash: span "…e: 2 days, July 2025–June 2026, versus 1…"
/integrations/ duplicate: p.int-text "Route AppDock app requests for approval." 2 times
/ forbidden "beta": p "This is a beta release of the dashboard …"
/ anchor: a "Pricing" -> #pricing: no such element
/ h1: 2 (h1.hero "Ship apps to every device", h1.x "Pricing")
/about/ description: none
/ img: img.logo /a/logo.png did not load
/ link: a "Docs" -> /docs/old/: status 404
/blog/ og:image /og/blog.png: status 404
/ script: no pricing table
/ 360 overflow 28px: div +28
/ console error: analytics failed to load
/ axe color-contrast: main > p and 2 more: Element has insufficient color contrast of 1.91 (…
/gone.html status 404
/about.html no problems
/kit-no-such-page-5f3a91c2 status 200, not 404
kit: problems on 4 of 22 pages
```

- `status N`: a response other than 200;
- `page error` and `console error`: what Playwright's `pageerror` and `console` events give,
  except the failed load of a page whose status is already reported;
- overflow at any width, the line of `kit probe` after the width;
- `dash`: an em or en dash in visible text, unless `dashes = false` in `[site]`, for sites that
  use them on purpose, in ranges such as 50–199 and in Russian punctuation;
- `forbidden "WORD"`: a word of `forbidden` in `[site]` of `kit.toml`, matched whole and in any
  case, such as `forbidden = ["бета", "демо", "макет"]`. An entry written `/…/` or
  `/…/FLAGS` is a JavaScript regular expression, as `"/beta\\d+/"`; FLAGS come from `i`, `m`,
  `s` and `u`, and `i` and `u` are always on. Any other entry, such as `/admin/login`, is a
  plain word. A zero-width match, such as a lone lookahead's, is never reported. kit runs the patterns in the page, so one that
  backtracks catastrophically holds the page until `--timeout`. A match that lies inside a
  phrase of `allow` in the same text node is fine: with `allow = ["Request a demo"]`, "demo"
  is reported in "Book a demo" only. `allow` phrases match whole and in any case, a space
  matching any white space, and overlapping occurrences each count. An empty word or phrase
  exits 2, and so do an invalid regular expression and a pattern that matches the empty
  string;
- `duplicate`: a paragraph, heading, quote, caption or `dd` of 40 characters or more that the
  page shows more than once;
- the `dash`, `forbidden` and `duplicate` checks leave out the text inside the CSS selectors of
  `exclude` in `[site]`, such as `exclude = ["[data-scene]", "pre", "code"]` for mockups and
  code samples. A block with excluded elements inside is compared without their text. A
  selector that is invalid alone or in the list exits 2. The browser checks the patterns and
  selectors once on a blank page before a server starts or a sitemap is fetched, so a bad one
  exits 2 with nothing listening; when that check itself fails, a warning on stderr says so
  and the pages check them;
- `anchor`: a link in `header`, `nav` or their roles to `#id` on the same page that no element
  has, by `id` or as an `<a name>` (`#top` is fine), as on a one-page site whose section was
  renamed;
- `axe RULE`: a violation of axe-core's WCAG 2.2 A and AA rules at each width, one line per
  rule: the first element, how many more there are, and what is wrong with the first, as the
  first width that found the rule saw them. A rule every width that ran axe found prints as it
  is; one only some found names them after the rule, as `axe target-size (390,360): …`.
  axe-core 4.13.0 is embedded in the binary (`vendor/axe-core/`) and runs in the page and its same-origin
  frames. Like `~/dev/appdock/scripts/axe.mjs`, it leaves out `[role=img]` mockups and
  sandboxed frames, where axe cannot run and would hold the audit up. A page that is not HTML,
  such as a feed, is not audited;
- `viewport`: an HTML page without `<meta name="viewport">`, checked once at the first width
  under 600 where it answered 2xx or with a status the browser does not know;
- `axe failed`: the audit itself failed, such as when the page's own axe-core is running, one
  line per message with the widths it failed at, as `axe failed (390): …`; the width's other
  checks stand;
- `h1: none`, and `h1: N (h1.hero "…", h1.x "…")` with the first three when there are more:
  an HTML page must render one h1 outside `[role=img]` mockups. A screen-reader h1 counts, an
  h1 in a hidden box (a form's other states) does not;
- `description: none`: an HTML page without `<meta name="description">` with content;
- `img: img.logo /a/logo.png did not load`: an image whose current source fired an error
  event and shows nothing. An SVG with only a `viewBox`, which loads with no natural width, an
  image without a source and a lazy image that has not started loading are left out. A URL on
  the page's origin prints as its path. On a page that replaced kit's record of failed loads,
  a non-SVG image that finished with no natural width counts instead;
- `link: a "Docs" -> /docs/old/: status 404`: a link (`a` or `area`, outside `[role=img]`
  mockups, hidden or not) to the page's own origin, without its fragment, that does not
  resolve, on each page that has it. After the browser run kit asks each distinct link once
  over HTTP, 8 at a time, following redirects: HEAD, and GET after a HEAD that failed (a
  timeout too) or answered 4xx or 5xx, since some servers refuse, mishandle or hang on HEAD;
  the last answer must be 2xx. The pages the
  browser opened with 2xx or a status it does not know, and the URLs they ended at, count as
  links that resolve; a listed page that answered 404 or failed to open does not, so the pages
  that link to it say so too. A page that redirected to another origin has its links checked
  there, and they print as full URLs. A failed request prints `did not load: …`;
- `og:image: none` and `og:image /og/card.png: status 404`, or `text/html, not an image`: an
  HTML page's `<meta property="og:image">` must name an image that loads with an `image/*`
  type. An image on the page's production site, the origin of `--live` or of that page's
  `<link rel="canonical">` or `og:url`, has its path and query moved onto the origin the page
  has, TARGET's unless it redirected, as a sitemap's URLs are, so the card a local build will
  publish is checked there; so does an image on any origin when the page names no production
  site and there is no `--live`. Otherwise an image on another origin, such as a CDN, is
  fetched as it is. Each image is fetched once. An image that is not an http(s) URL, such as
  a `data:` URL, gets `og:image data:image/png;base64,…: not an http(s) URL`, the value cut
  to 60 characters;
- the link, image and 404 requests send TARGET's user name and password to TARGET's origin
  and to the same host and port upgraded from http to https, never to another host or port
  and never from https down to http. They send `[page] cookies` where the browser would:
  to TARGET's host at any scheme and port, and, when TARGET is https or a loopback host
  (where the cookies are Secure), only to https or loopback URLs on it. `[page] setup` is not
  replayed for these requests, so a link that needs the login a setup step makes gets the
  answer a guest gets. A GET that answers 5xx or 429, or fails to connect or send other than
  by a timeout, is asked a second time, since a busy site fails some of 8 requests at once;
  after a 5xx or 429 kit waits for its `Retry-After` when that is 5 seconds or less, else 1
  second;
- `script: TEXT` and `script error: …`: what `[site] script` found, below;
- `WIDTH ERROR`: the visit at that width failed, and the page's other widths are skipped. The
  error says why: `URL did not load in Ns` when the page did not open within `--timeout`,
  `URL stopped answering in Ns` when the tab hung before it, `opening URL: net::ERR_...`, `the page reloaded during each of 3 attempts`, or
  `script failed: ...` when a check's script threw.

After the pages, kit asks TARGET for `/kit-no-such-page-` and 8 random hex digits, which must
answer 404 after redirects: a site that answers every path with 200, as a single-page app's
fallback does, gets the report `/kit-no-such-page-5f3a91c2 status 200, not 404`. The report
prints and counts as a page, with `no problems` when the site answers 404.

`skip` in `[site]` leaves out the checks it names: `h1`, `description`, `images`, `links`,
`404` and `og-image`; another name exits 2. `--live` keeps its own Open Graph check.

`script` in `[site]` is a project's own check without a scratch script: the body of an async
function, as a steps file's `js`, run in each page at each width after kit's checks, with
`kit` holding the view (`scheme`, `width`, `height`, `mobile`). It returns the page's
problems: a string, an array of them, or nothing (`null`, `undefined`, an empty array);
each becomes a `script: TEXT` line, and empty strings and `null` items are left out. A script
that throws gives `script error: TypeError: …` on that page. kit compiles it on the blank
page first, so a syntax error exits 2 before a server starts, and so does an empty script:

```toml
[site]
skip = ["og-image"]
script = """
const price = document.querySelector('[data-price]');
if (location.pathname === '/pricing/' && !price) return 'no price on the pricing page';
return kit.mobile && document.querySelector('.desktop-menu:not([hidden])') ? 'desktop menu on a phone' : [];
"""
```

The text checks read the visible text of the document: text inside `[role=img]` mockups,
`[inert]` and `aria-hidden` boxes, hidden text, text in a box under 2 px and screen-reader
text, as `kit probe` tells it, are left out. Unlike `kit probe`, they do not
enter shadow roots. A user name and password in TARGET reach the browser and stay out of the
output. Each problem prints once per page, 20 at most, and a page without problems prints
`no problems`. Warnings (a busy network, fonts still loading, a page that stopped answering
after the checks, so that a reload could not be ruled out) print as `warning:` lines and
leave the exit code alone. Problems on any page exit 1. `--json` prints an array with one
object per page: `url`, `status`, `problems`, `warnings`, when there are any `notes`, and
for a `[[site.expect]]` rule `rule: true` and, other than GET, its `method`; `status` is
left out when the page
did not load at its first width or the browser does not know it, as for `file://`. `--timeout`
bounds the browser slot, each sitemap and each page load.

`--live URL` takes an `https://` URL and checks the site as search engines and link previews
meet it, with plain HTTP requests and no browser, as `Mozilla/5.0 (compatible; kit/VERSION)`.
The certificate is checked on every request: an expired one, or one for another host, shows as
`did not load`. Redirects are followed by hand, 10 at most: a longer chain is `did not load:
more than 10 redirects`, and a redirect without a `Location` header `did not load: status 301
at URL without a Location`. The results come after TARGET's, one per URL, with paths on URL:

```
$ kit site check --live https://verifio.example
http://verifio.example/ no problems
https://www.verifio.example/ no problems
/robots.txt no Sitemap line
/sitemap.xml no sitemap, here or at /sitemap-index.xml
/ noindex: X-Robots-Tag "noindex, nofollow, noarchive, nosnippet, noimageindex"
kit: problems on 3 of 5 pages
```

- `http://HOST/` and the www twin (`www.HOST`, or HOST without `www.`, when its name resolves;
  `www.HOST` only when a made-up name under HOST does not, as under the wildcards of github.io
  and netlify.app) must reach URL's origin over https with 200, in at most 2 redirects, each
  permanent; a 302, 303 or 307 is reported as `temporary redirect`. Each name gets
  `--timeout` to resolve, and a www twin left out under a wildcard gets a note on stderr;
- `/robots.txt` must answer 200, name the sitemap in a `Sitemap:` line and not
  `Disallow: /` for `User-agent: *`. When the site is not indexable, a missing robots.txt and
  sitemap are fine;
- the sitemaps robots.txt names, else the first of `/sitemap.xml` and `/sitemap-index.xml`
  that is one: it must answer 200, list pages, and list only pages on URL's origin. An index's
  sitemaps are checked in its report, those it reads: after `--max-pages` pages are in, the
  rest are left unread and unchecked, with a warning there that counts them, and a sitemap
  that is itself an index is `not a sitemap`. Without a `Sitemap:` line, a usual path that does not
  load at all is reported with its error;
- every page, from `--page`, else `[page] pages`, else the first `--max-pages` of the sitemap
  (1,000 by default, with the note of the browser check and its warning on the first page's
  report; the 1,000 sitemaps cap of an index is a warning on the index's report), else URL
  alone, must answer 200 without a redirect. With `indexable` (the default) neither `X-Robots-Tag` nor `<meta name="robots">`
  may say `noindex` or `none`; with `indexable = false` one of them must. Its
  `og:image` must be an absolute URL that loads with an `image/*` type; each image is fetched
  once;
- each `[[site.expect]]` rule of `kit.toml`, after the pages, one after another in the
  file's order, since a POST or a rate limit may change what the next rule meets: its `path` on URL (a query allowed) is asked once with its `method` (`GET`, the
  default, `HEAD`, `POST` with an empty body, or `OPTIONS`, in any case), through origin
  mode's pin and headers, and no redirect is followed, so a 301 and its `Location` can be
  checked too. The answer must have `status`, when the rule gives one; each header of
  `headers` must be present and hold every token of its value. Tokens are the parts between
  commas and semicolons, trimmed and in any case, and their order does not matter; several
  lines of one header, such as two `Set-Cookie`, are joined with `, ` first. So
  `max-age=31536000` matches `max-age=31536000; includeSubDomains`, `private, no-store`
  matches `no-store, private` and `text/html` matches `text/html; charset=utf-8`, but
  `max-age=3` does not match `max-age=31536000`. An empty value asks only that the header be
  present. Each header of `absent` must be missing. A rule prints and counts as a report of its own, its method first when it is not
  GET: `/login status 200, expected 401`, `/login header cache-control "public", expected
  "no-store"`, `/x header x-powered-by present`, `HEAD /app/ header
  strict-transport-security missing, expected "max-age=31536000"`. When robots.txt does not
  load, neither the pages nor the rules are asked, and its report has the warning
  `N pages and M rules not checked (robots.txt did not load)`, counting the pages of
  `--page` or `[page] pages`; a sitemap's pages are unknown then.

Each rule is checked when `kit.toml` is read, so a mistake exits 2 before any request, with
`[[site.expect]] PATH:` before the reason: an unknown key or method, a `path` that does not
start with `/`, holds a `#` or a control character, or names a host (`//host`, `/\host`), a
`status` outside 100 to 599, a name that is not a header name or a value that is not a
string, a header both in `headers` and `absent`, and a rule that checks nothing. A
`status` alone checks a 403, 404 or 405; acme's gated app must refuse a guest uncached,
vaultly's security.txt must be plain text, and the site must keep HSTS for a year:

```toml
[[site.expect]]
path = "/app/"
status = 401
headers = { "cache-control" = "no-store" }

[[site.expect]]
path = "/.well-known/security.txt"
status = 200
headers = { "content-type" = "text/plain" }
absent = ["x-powered-by"]

[[site.expect]]
path = "/"
headers = { "strict-transport-security" = "max-age=31536000" }
```

A certificate that expires within 14 days is a warning, which leaves the exit code alone, on the
first report of an `https://` URL on its host: the www twin's on its own line, URL's host's on
`/robots.txt`. Automatic renewal starts with 30 days left, so by then it has been failing.
kit's TLS verifier is the platform's, as reqwest's is, and records each host's certificate as
it checks it, through the proxy tunnel too. Hosts without a report of their own, such as an
image CDN or a redirect's target off the site, get no warning:

```
/robots.txt warning: certificate for verifio.example expires on 2026-11-08, in 10 days
```

A sitemap over 50 MB packed or unpacked and a page over 15 MB, Googlebot's limit on HTML, are
the problem `over N MB` of their report. Of a robots.txt over 500 KiB only the lines in the
first 500 KiB count, as for Google, with a warning. When `/robots.txt` does not load at all,
the live check stops there. Pages are fetched 8 at a
time and print in sitemap order: the 344 pages of astro.build take about 15 seconds.

Origin mode checks the server behind a CDN, before DNS points at it or past the CDN's cache.
`--resolve HOST:IP` (IPv6 in brackets, as `example.com:[2001:db8::7]`, or the bare IP for URL's
host) connects to IP directly for URL's host, the `http://HOST/` entry included, on the port
of each URL, else 443 or 80; HOST must be URL's host, a host name. SNI, the certificate check
and the `Host` header stay HOST's, and the www twin, images and other hosts go through the
proxy as before. A proxy picks the address by the host's name, whatever IP it is asked for,
so IP must be one kit reaches without it: loopback, or one that no proxy variable covers, as
when `NO_PROXY` lists it. Any other IP exits 2 before a request, naming the variable that
applies (`HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY`, in the case it is set in):
`--resolve HOST:IP: kit pins only a loopback address or one NO_PROXY already covers; through
the proxy (HTTPS_PROXY) the address is picked by name`. `--cacert FILE` trusts
the PEM file's CA certificates beside the platform's, such as a Cloudflare Origin CA.
`--header 'Name: value'`, repeated for more, goes to `https://` URLs on HOST only, so it never
travels in the clear. Each of the three needs `--live`; a bad value, a CA file that cannot be
read or holds no certificate, and HOST with another name exit 2. The first report has the
note `origin HOST at IP`, a `note:` line and `notes` in `--json`:

```
$ kit site check --live https://kit.test:8443 --resolve kit.test:127.0.0.1 --cacert ca.pem
http://kit.test/ did not load: error sending request for url (http://kit.test/): …
http://kit.test/ note: origin kit.test at 127.0.0.1
/robots.txt no problems
/sitemap.xml no problems
/ no problems
kit: problems on 1 of 4 pages
```

### kit site status — a status sweep over URLs

`kit site status URL... [--resolve HOST:IP] [--cacert FILE] [--header 'Name: value']...
[--method GET|HEAD] [--expect 200,410] [--timeout 10]` asks each URL once, follows its
redirects and prints one line per URL in the order given, 8 URLs at a time, in place of a
`curl -w` loop with `openssl` and `dig` beside it:

```
$ kit site status https://example.com http://astro.build https://expired.badssl.com/
https://example.com/ 200 0.37s cert 2026-12-25 (56 days) 172.66.147.243
http://astro.build/ 301 -> https://astro.build/ 200 0.59s cert 2027-01-16 (77 days) 104.18.0.156
https://expired.badssl.com/ did not load: error sending request for url (https://expired.badssl.com/): …
kit: 1 of 3 URLs did not load or answered 400 or above
```

A URL is `http://` or `https://`, or a host and port such as `localhost:4321/x`, which gets
`http://`; anything else exits 2. The line holds each redirect's status and the URL it leads
to, up to 10 redirects, then the final status, the seconds until its headers arrived, the
final host's certificate over https with its expiry day and the days left, and the final
host's IP. The certificate is that of the final host and port. The IP is the pinned one of
`--resolve`, else the first address the local resolver gives within `--timeout`, looked up
once per host name in a sweep: through the proxy, the proxy resolves the name for itself and
may reach another address. A URL that does not load prints the redirects it followed, then
`did not load:` and why: the request's error, `more than 10 redirects`, or `status 301 at URL
without a Location`; `--json` keeps those redirects in `hops`. The requests are those of
`kit site check --live`: its client and user agent, the platform's certificate check, so an
expired certificate or one for another host does not load, and no body read. Each URL gets a
client of its own that opens a connection with a full handshake for each request, so each
certificate is known to belong to its host and port. `--method HEAD` sends HEAD to every hop.
`--timeout` bounds each request and each address lookup; a lookup that timed out leaves the
IP out for every URL that ends on the host.

Redirects are always followed, so `--expect` lists final statuses, such as `200,410` for a
sweep where removed pages must answer 410; a 301 never ends a chain. A URL that did not load,
and a final status outside `--expect` (any status below 400 without it), exit 1 after every
line has printed. A certificate that expires within 14 days, on the final host or a host a
redirect passed through, is a `warning:` line after the first URL that reached that host and
port, which leaves the exit code alone.
`--resolve`, `--cacert` and `--header` work as in origin mode: HOST is one of the URLs' hosts,
a bare IP pins the first URL's host, and the headers go to `https://` URLs on HOST, else on
the first URL's host. `--json` prints an array with one object per URL: `url`, `status`, `hops`
(`[{status, url}]`, each redirect and the URL that gave it), `final`, `seconds`,
`certificate` (`{expires, days}`), `ip` and `error`, each `null` when it is unknown, and
`certificates` (`[{host, expires, days}]`), the certificate of each https host the URL and
its redirects reached, HOST:PORT on a port other than 443. A user name and password in a URL
stay out of the output.

## kit run — builds and tests with their whole output

**`run [--out F] [--timeout 540] [--lines 80] -- PROGRAM [ARGS...]`** runs a program, such as
a build, a linter or a test suite, saves its whole output and prints its first and last lines.
It replaces `cargo build 2>&1 | tail -40`, whose cut drops the errors in the middle and sends
the agent to run the build again.

- PROGRAM runs directly, without a shell, with kit's environment unchanged and stdin from
  `/dev/null`. A name without `/` is looked up on PATH, a path is taken from the directory the
  program runs in, and kit starts the file it found, with PROGRAM as given for its name. The
  directory is the current one, or DIR with `--project DIR`, for sessions that refuse `cd`,
  the same DIR kit finds the project and its `kit.toml` from; a DIR that is gone by the start
  exits 2.
  Pipes, `&&` and redirections need `-- sh -c '...'`. Everything after `--` goes to the
  program, its options too.
- stdout and stderr go, in the order the program wrote them, to one file: `--out F`, a new
  file, else `run/PROGRAM-YYYYMMDD-HHMMSS[-N].log` in kit's output directory, named the way
  `ssh run` names its logs (`./target/debug/kit` gives `kit-…`). kit replaces no file: an
  `--out` that exists, also as a directory or a symbolic link, exits 2 with
  `--out F: exists; kit writes only a new file` before the program starts, and so does one
  that ends in `/` or has a file where a directory of its path would be. When the program
  fails to start, kit removes the file it created, so the same `--out` works again. kit prints all
  the lines when there are at most `--lines`, else the first half and the last half around a
  line naming the file, each line cut to 200 characters, then a summary line. When the
  program failed (an exit other than 0, a signal or the timeout), kit prints under the line
  that names the file the cut lines that report an error, with their line numbers in the file
  (`  1234: error[E0425]: ...`), at most a quarter of `--lines` and at least 10, then
  `[N more error lines in FILE]` for the rest. kit strips terminal colour codes from them
  before it matches and prints them. The patterns cover cargo and rustc (`error:`,
  `error[E…]:`, the `--> file:line` right after one, `panicked at`), Python (`Traceback`,
  `…Error:`, pytest's `E   ` and `FAILED`), Jest and Playwright (indented `Error:`), go
  (`--- FAIL:`, `file.go:line:col:`), tsc (`error TS…:`), eslint, gcc and clang
  (`: error:`), and the `FAIL` and `ERROR` lines of test runners:

```
$ kit run --lines 10 -- cargo clippy --all-targets -- -D warnings
   Compiling unicode-ident v1.0.27
    Checking cfg-if v1.0.5
    Checking memchr v2.8.3
    Checking once_cell v1.21.4
    Checking stable_deref_trait v1.2.1
[202 lines cut, all of them in $CLAUDE_JOB_DIR/tmp/kit/run/cargo-20261030-164412.log]
    Checking tower-http v0.6.11
    Checking reqwest v0.13.5
    Checking chromiumoxide v0.9.1
    Checking kit v0.1.0 (/Users/me/dev/toolkit)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 55.70s
cargo exit 0 after 55.8s: 212 lines, 7 KB in $CLAUDE_JOB_DIR/tmp/kit/run/cargo-20261030-164412.log
```

- The program runs in a process group of its own, with a pidfile in kit's state directory.
  After `--timeout` seconds, or on Ctrl-C, SIGTERM or SIGHUP, kit sends the group SIGINT, as
  a Ctrl-C would send, SIGTERM at 3 s and SIGKILL to what is left at 5 s. When the program
  exits by itself, background processes it left keep running, such as the sccache server a
  `cargo build` starts. The `--timeout` clock starts with the program. A timeout prints `cargo stopped after 540s`
  in the summary and exits 1; a signal exits 128 + the signal. The default of 540 seconds
  fits builds and test suites and stays within the 10 minutes Claude Code gives a foreground
  command. On Linux the program itself dies with kit, but only the program: a kit killed with
  SIGKILL leaves what it started running, also on Linux, and so does a setuid program, which
  drops that link. The next `kit run` stops such a group. One it cannot stop, such as a sudo
  child's, and a pidfile it cannot read, it reports once and forgets, and runs the program
  anyway.
- The exit code is 0 when the program exits 0, else 1 with `kit: cargo exited with 101` (or
  `killed by signal 9`) on stderr. A program that is not found, or whose `#!` line names an
  interpreter that is missing, exits 3; one that cannot start for another reason, such as a
  file without execute permission, exits 1. `--json` prints `program`, `args`, `cwd`, `exit`,
  `signal` (the one that killed the program), `timed_out`, `seconds`, `output`, `lines`,
  `bytes`, the `shown` lines (without the error lines) and the cut middle's `errors` (`line`,
  `text`).

## kit test — test selection

`kit test --changed | --all | --rerun-failed | --profile P [--keep-going] [--jobs N] [--on ALIAS]`
runs the project's test stages from `kit.toml` and prints one line per stage as it ends: name,
`ok` or `FAILED`, seconds and the log, then a summary. It exits 1 when a stage failed. The models are
`~/dev/acme-dashboard/scripts/verify.py` (2,225 lines, 38 stages) and box's `suite.sh` wrappers
(flock, a log, an exit marker).

```toml
[test.unit]
command = "cargo test"
paths = ["src/**", "Cargo.*"]
profiles = ["quick"]

[test.build]
command = "pnpm build"
paths = ["site/**"]

[test.e2e]
command = "PORT={port} pnpm exec playwright test"
paths = ["site/**", "tests/**"]
needs = ["build"]
weight = 2
timeout = 1200
env = { CI = "1" }
home = "temp"

[test.containers]
command = "tests/containers.sh"
manual = true
profiles = ["full"]
```

```
$ kit test --all --jobs 3
unit ok 41.2s runtime/kit/test/20261029-200418/unit.log
build ok 63.0s runtime/kit/test/20261029-200418/build.log
e2e ok 95.4s runtime/kit/test/20261029-200418/e2e.log
3 ok, 0 failed in 158.6s, logs in runtime/kit/test/20261029-200418
```

- A stage is `[test.NAME]`, run in the order of the file, except that a stage moves after the
  stages it needs. The name takes ASCII letters,
  digits, `-` and `_`, and two names that differ only in case exit 2, since their logs would
  be one file on the Mac. `command` is a shell line, run with `sh -c` at the project root, so
  `&&`, variables and redirections work as in the scripts it replaces. `paths` are globs
  relative to the root: `*` stays within a directory, `**` crosses them, `{a,b}` picks one.
  Unlike in .gitignore, a pattern without a slash matches from the root: `*.md` takes only
  top-level files, `**/*.md` takes them all.
  Without `paths` any change picks the stage, and `paths = []` leaves it to `--all`.
  `profiles` name the groups `--profile` picks from. `weight`, 1 by default, is how many test
  slots the stage takes.
- `timeout = S` replaces the default of `--timeout` for the stage. `env` adds variables to its
  environment; values are literal: `$PATH` is not expanded; use the command for that. Every
  stage also gets `KIT_TEST_MODE` (`changed`, `all` or `rerun-failed`), `KIT_TEST_PROFILE`
  with `--profile`, and with `--changed` `KIT_TEST_BASE`, the merge-base commit kit diffed
  against, so a stage that wraps a planner of its own can pick the same way: diff against
  `KIT_TEST_BASE`. kit removes the ones the run does not set from the environment it was
  given, and the stage's `env` wins over all three.
  `home = "temp"` gives it a new HOME under the system temporary directory, as box's `suite.sh`
  does, removed after the stage, after kit gives back write permission to directories the
  stage made read-only, as Go's module cache is; a kit killed with SIGKILL leaves it there.
  `XDG_CONFIG_HOME` and `XDG_DATA_HOME` then point to `.config` and `.local/share` in it,
  while caches and state stay the machine's (kit's slots, Playwright's browsers):
  `XDG_CACHE_HOME` and `XDG_STATE_HOME` keep kit's values, or without them point to `.cache`
  and `.local/state` in the real HOME. A variable the stage's `env` sets stays as it sets it.
  `{port}` in `command` or an `env` value takes a free loopback port under kit's port lock, as
  `kit dev` does, so stages in two worktrees get different ports; the stage gets it as
  `{port}` and as `KIT_TEST_PORT`, and holds it until its group has ended. The log's first
  lines name the port, and the HOME with the XDG variables kit set.
- `needs = ["build"]` names stages that must pass earlier in the same run: picking a stage, by
  `--changed`, `--rerun-failed` or `--profile`, picks what it needs, and a stage whose need
  failed prints `skipped  needs build`. An unknown name or a cycle exits 2.
- `manual = true` keeps a stage, such as a container suite of 30 minutes, out of `--all`,
  `--changed` and `--rerun-failed`: it runs only through a `--profile` that lists it, or as
  the need of a picked stage. When every stage is manual, a run without `--profile` says so
  and runs nothing.
- `--changed` takes the files changed since the merge base with origin's default branch
  (`origin/HEAD`, else `origin/main` or `origin/master`, or `--base REF`): commits, staged and
  unstaged changes, both names of a rename, and untracked files that git does not ignore. In a
  sub-project only the changes in its own folder count, relative to it as stage paths are, so
  a change to a shared file at the root selects none of its stages. It runs the stages whose
  paths match one of them; without changes or matches it says so and exits 0.
- `--all` runs every stage. `--rerun-failed` runs the stages that failed or were skipped in the
  project's runs and have not passed since, kept in `<state>/test/<root hash>.json` (the hash
  of the project root, as `kit dev` names its files, so a sub-project keeps its own): each
  run records the stages it ran, also when an error or a signal cuts it short, with the stage
  it cut short as failed, and keeps the earlier record of the others. `--profile P` keeps the
  stages of profile P; alone it means `--all --profile P`, and a profile no stage has exits 2.
  A run needs one of the four, or exits 2.
- `--jobs N` runs up to N stages at once, 1 by default. A stage starts when a job is free and
  the stages it needs have passed, the first such in run order; it still waits for its weight
  of test slots, so the slots bound the run as they bound runs in other worktrees. Lines print
  as stages end; the summary and `--json` keep the run order.
- A failure starts no new stage: the running ones finish, and the stages not started print
  `skipped`, with `needs X` when a stage X they need failed; `--keep-going` runs them. After an
  error in kit itself, not a stage's failure, no new stage starts either: the running ones
  finish, and kit exits 1 with the error.
- Each stage runs in its own process group with its output in `test/<run>/<stage>.log` in
  kit's output directory, or under `--out DIR`, where `<run>` is the local time, with `-N`
  when a run of that name exists. When that
  directory is `$CLAUDE_JOB_DIR/tmp/kit/` or the system temporary directory, which other
  projects and worktrees share, the runs go in `test/<project>-<root hash>/` instead; run
  folders an older kit left directly in `test/` there are not pruned, so remove them by hand.
  The log ends
  with `kit: exit N after S s`, or `timed out` or `interrupted` in place of `exit N`, where S
  counts up to the exit, the timeout or the signal; a stage whose slots stayed busy ends it
  with that, and reports the seconds it waited. When the stage's shell exits, kit kills what it
  left running in its group.
- Each run removes the oldest run directories of its folder, or of `--out DIR`, beyond the newest
  `KIT_TEST_KEEP`, 20 by default; a value that is not a positive number exits 2. Run
  directories are the names kit gives them, `YYYYMMDD-HHMMSS[-N]`, ordered by when the
  directory was last modified (made, or a stage's log created in it), then by name, so a clock
  that went back or a directory named in the future does not make the newest runs look old, that
  hold nothing but `.log` files; other files and directories there stay. The current run's directory stays, and so does one
  that another run still holds, by a shared flock on the directory for the length of the run.
  A run makes and locks its directory, and prunes, under the exclusive flock `.kit-dirs.lock`
  in the folder, so no prune takes a run's directory before its run holds it. It waits for
  that flock up to 60 s, printing `kit: waiting for another kit test's run
  folders`, and exits 1 naming the file when the time runs out. A kit built before #77 holds no such locks and its running runs can be
  pruned, so update kit on every machine that writes to the folder.
- While a stage runs, its group has the pidfile
  `<state>/pids/test-<root hash>-<kit pid>-<stage>.json`. When kit itself is killed with a
  signal it cannot catch, such as SIGKILL, the next `kit test` in the project, also one that
  finds nothing to run, stops the groups whose kit is gone, as `kit dev stop` does, and prints
  a line for each.
- A stage takes `weight` of the machine's test slots, flocks on `<state>/slots/test-N.lock`,
  all at once. Waiters poll, so they get no fixed order, but one that waits for several slots
  is not overtaken by stages that need fewer. There are `KIT_TEST_SLOTS` slots, by default half
  the cores and at least 2; a heavier stage takes them all. A `KIT_TEST_SLOTS` that is not a
  positive number exits 2.
- `lock = "project"` lets one such stage run at a time across the repository's worktrees, for
  suites whose containers or databases have fixed names (box's `suite.sh` lock). The stage
  takes the project's test lock, shared by every worktree of the repository (or by the root
  alone without git), before its test slots and waits for it like the slots, both within its
  timeout. Its processes inherit the lock, so it lasts until they have all ended, also after
  kit was killed with SIGKILL. A run starts its `lock = "project"` stages one at a time, and a
  lock that stayed busy ends the stage as busy slots do, naming the lock. Any other value
  exits 2.
- `--timeout S` bounds a stage's wait for slots and then its run. An explicit `--timeout` wins
  over a stage's `timeout`; without it the stage's `timeout` holds, else 600. A stage that
  runs out of time fails: its group gets SIGINT, as a Ctrl-C would send, SIGTERM at 3 s and
  SIGKILL at 5 s, so a cleanup has to fit in those 3 s or handle SIGTERM too. In that window bash, the Mac's sh, may start the stage's next command when a
  child ends after cleaning up on SIGINT. On Ctrl-C, SIGTERM or SIGHUP kit ends every running
  stage's group the same way and exits with 128 + the signal; a signal during that grace,
  between stages or while a stage waits for its slots ends the run too, and no further stage
  starts. A timeout too large for the clock exits with 2 before anything starts, as it does in
  `kit shot` and `kit probe`.
- `--on ALIAS` runs the stages on another host, an `~/.ssh/config` alias or `USER@HOST`. kit
  streams `git archive` of HEAD into a new folder `${TMPDIR:-/tmp}/kit-test-XXXXXX/tree` there
  within `--timeout`, prints `uploaded HEAD <sha12> to ALIAS:<folder>`, and runs each stage
  over its own ssh in the project's folder of that tree, its output in the local log. Output
  of the host's shell startup files lands in the logs too and does not disturb the upload.
  Uncommitted changes stay here, with a warning, and the tree has no `.git`, so
  `KIT_TEST_BASE` names a local commit only. Each stage runs in a session of its own, so the
  host needs util-linux's `setsid -w` and `flock -w` (busybox's lack `-w`) and procps'
  `pkill` and `pgrep`; the upload checks for `pkill`, `pgrep` and `setsid -w` and exits 3
  naming the one missing. When the stage's shell exits, what it left anywhere in its session,
  also in a process group of its own, gets SIGTERM, and SIGKILL if it is still there a second
  later; then the shell writes the stage's status next to its pidfile. The stage's status is
  the shell's: a stage killed by a signal reads `exit 137` and the like. After an ssh exit of
  255, a dropped connection, kit asks the host once: a status written there is the stage's
  result, and no pidfile and no status mean it never started. Otherwise, and on a timeout or
  a signal, a second ssh sends the whole session SIGINT, SIGTERM at 3 s and SIGKILL at 5 s,
  each while something of it is left, and the stage's shell leaves that to it. When the
  session wrote no pidfile within 15 s, or that ssh or its pkill fails, kit warns that the
  stage may still run and leaves the folder on the host with a warning naming it. Remote
  stages take no test slots
  here; `--jobs` still bounds them. `home = "temp"` makes `home-NAME` in the folder, with
  `XDG_CACHE_HOME` and `XDG_STATE_HOME` from the host's environment or its real HOME. `lock =
  "project"` runs the stage under `flock -w TIMEOUT` on `${TMPDIR:-/tmp}/kit-test-<hash>.lock`
  on the host, and a lock that stays busy fails it with flock's exit 1. A picked stage with
  `{port}`, `--on` outside git and an ALIAS ssh would read as an option exit 2; no ssh exits 3.
  After the run kit removes the folder with `rm -rf`, only a path that is absolute and ends in
  a `kit-test-` folder; a kit killed with SIGKILL leaves the folder and its running stages on
  the host. The run's record names ALIAS as its `machine`, with the tree `clean`.
- Under a failed stage's line kit prints the first 10 lines of its log that report an error,
  found by the patterns of `kit run`, as `  LINE: text`, each cut to 200 characters. A
  stage that timed out prints them too; a log kit cannot read prints none.
- `--json` prints the run directory and per stage `name`, `status` (`ok`, `failed`, `skipped`),
  `seconds`, `log`, `note` and, for a failed stage with error lines, `errors` (`line`,
  `text`).
- In git, each run that ran a stage adds a JSON line to `<state>/test/runs-<hash>.jsonl`, keyed
  by the repository's common git directory, so every worktree on the machine writes to one
  file, under a flock: `time` (UTC), `machine`, `project` (the sub-project's folder below the
  worktree root, empty at the top), the full `head` SHA, `tree` (`clean`, or
  `dirty` with a fingerprint of the changed and untracked files git does not ignore, or
  `dirty, changed during the run` when HEAD or the files moved while the stages ran), the
  `selection` (`pick`: `changed`, `all` or `rerun-failed`, `profile`, `base`), `required` (the
  stages `--all` runs by the kit.toml of the run, or when every stage is manual those of the
  run's `--profile`, with the stages they need, before `--changed` or `--rerun-failed` narrows
  them: what `kit pr merge` checks) and per picked stage `name`, `status` and `seconds`.
  The status is `ok`, `failed` or `skipped` as printed, except that a stage a signal cut short
  is `interrupted` and one whose slots stayed busy or that did not start before the run ended
  is `not run`, neither of which counts as a result of the code; one an error in kit cut short
  is `error`, which leaves the stage unproven, so it undoes an earlier `ok` on the SHA. A
  stage belongs to its `project`: `lint` in `web` and `lint` in `api` are two stages, and a
  merge needs the required stages of every project that ran on the SHA. Past 1 MiB the next
  run drops the file's older half. A failure to write it is a warning. `kit pr open --checks`,
  `kit pr update --checks` and `kit pr merge` read it.

## kit sessions — transcripts

`kit sessions` only reads: it searches, counts and shows the transcripts of Claude Code and Codex.
About 4,000 commands in ~500 sessions read transcripts, ~1,300 of them inline Python that wrote
a parser again.

`grep`, `cmds` and `scripts` read the entries of one project: `--project`'s, else the project
around the current directory. Outside any project (`~/dev`, a Claude job folder) and with
`--all` they read every project; `--all` with `--project` exits 2. A Codex file of another
project is left at its `session_meta` line. The last line names the scope and counts the files
read, which are all the files of the `--since` window whatever the scope; `--json` adds
`project` (the name, or `null` for every project), `seen` (whether the files read hold an entry
of the project, of any age and whether or not it matches, `null` for every project) and `read`
(the files read). Each machine keeps only its own transcripts (box's sessions on box, the Mac's
on the Mac), so a project worked on only on the Mac (verifio, folio) has no entries on box.
When the files read hold no entry of the project, the last line says `no entries of project
verifio in 1151 files read on this machine (transcripts are per machine; check the name)`, and
kit exits 0.

```
$ kit sessions grep 'kit shot' --since 3d --project acme-dashboard --in commands --limit 2
2026-10-29 11:37 acme-dashboard 26326807 command/Bash: …/me/dev/acme-dashboard/.claude/worktrees/fu-select && kit shot http://127.0.0.1:5291/history?studio=ready --width 390 --out runtime/fu-select/probe-member…
2026-10-29 11:34 acme-dashboard 26326807 command/Bash: …/me/dev/acme-dashboard/.claude/worktrees/fu-select && kit shot --help 2>&1 | head -50; grep -n -i 'studio' docs/development/setup.md | head -30; grep -n '…
2 matches in 612 files read, project acme-dashboard; --all for every project; 2 more: narrow with --since, --project or --in, or raise --limit
```

**`sessions grep PATTERN [--since 14d] [--project NAME | --all] [--in PART,...] [--limit 50]`**
prints the transcript entries that hold PATTERN, newest first:

- PATTERN is literal and case-sensitive.
- One line per match: the UTC time to the minute, the project, the first 8 characters of the
  session id, the role (`prompt`, `reply`, `command/TOOL`, `output`) and ~160 characters around
  the match with whitespace and control characters (so no escape sequence reaches the terminal)
  folded into spaces. Matches of the same time sort by file, part and call or line id. The last
  line counts the matches printed and, past `--limit`, the rest; `--json` prints `matches`
  (with the full session id and the file) and `rest`.
- `--since` takes `14d`, `12h` or a UTC date (`2026-10-20`). Files modified earlier are not
  opened, and entries older than that are left out.
- `--project` takes a project's name, or a folder. A transcript's project is the folder under
  `~/dev` of its working directory (each Claude line's top-level `cwd`, a Codex session's
  `session_meta`; an empty one is no project), else the last folder; a worktree under
  `.claude/worktrees/` belongs to its repository. A folder is named by the same rule, from the
  repository root of the project kit finds there, also in a sub-project, else from the folder
  itself; the current directory, from its repository root.
- `--in` limits the search to `prompts` (what the user or the launching agent typed),
  `replies` (the agent's text), `commands` (a shell call's command, or the text arguments of
  another tool, such as Write's path and content) and `output` (what a call returned). A Codex
  `exec` call, JavaScript that runs shell commands, is searched as its commands, unescaped and
  one per line, when each `cmd` is a lone string literal. A `cmd` built another way
  (`"cat "+p`, a template literal, a variable) leaves the whole JavaScript to search. kit reads
  the JavaScript literal by literal and passes over `//` and `/* */` comments and regular
  expressions (`s.replace(/'/g, "")`), so `cmd` inside a string or a comment is not a key. Each literal that starts with `*** Begin Patch`, passed to
  `tools.apply_patch` directly or through a variable, is searched on its own, unescaped, as an
  `apply_patch` command, and is cut out of the JavaScript, so a patch prints once. A template
  with `${...}` and the first part of a concatenation stay in the JavaScript.
- An entry repeated in several files (a resumed or forked session) prints once: a call and its
  output by the call id, text by the line's id. The copy kept is the newest, then the first by
  file path. While it reads, `grep` keeps only the first `--limit` matches and the ids of the
  rest.

On box, `kit sessions grep 'kit shot' --since 14d` reads 2,150 files and 7.3 GB, nearly all of
it, in ~1.5 s from the page cache on 16 cores (release build, 56 MB of memory), and in ~10 s
when a build has pushed the files out of the cache.

```
$ kit sessions cmds --since 7d --project acme-dashboard --limit 3
   count  errors  avg bytes  command
   15409    1.1%       2239  head
   10137    1.4%       1797  grep
    9026    0.7%       4282  sed
82275 commands in 22386 calls, 1390 files read, project acme-dashboard; --all for every project; 359 more rows, raise --limit
```

**`sessions cmds [--since 14d] [--project NAME | --all] [--limit 50]`** counts shell commands by
program and subcommand, most frequent first, with the share of errors and the average output
in bytes:

- Shell calls are Claude's Bash, Codex's `exec_command` and the commands of an `exec` call; an
  `exec` whose `cmd` is not a string literal is left out.
- A call is split into simple commands at `|`, `||`, `&&`, `;`, `&`, parentheses and newlines,
  outside quotes, and each one counts by its program: `cd x && git diff | head` counts
  `git diff` and `head`. Heredoc bodies and the commands inside `$(...)`, `<(...)`, `>(...)`
  and backticks are not counted, and an array assignment `a=(x y)` is an assignment.
- The program is the first word after assignments (`A=1`), `sudo`, `env`, `time`, `nohup`,
  `exec`, `command`, `nice`, `timeout DURATION` with their options and the options' values
  (`env -u NAME`, `nice -n 10`, `sudo -u USER`, `sudo -nu USER`, `timeout -s KILL`), and
  keywords such as `if`, `then` and `do`, without its folder (`target/debug/kit` is `kit`).
  `command -v X` and `command -pv X` count as `command`. `cd`, `pushd`, `popd`, `for`, `case` and block ends (`fi`, `done`, `}`) are not
  counted.
- The subcommand is the next word when it is lowercase letters, digits, `-`, `_` and `:`
  (`git diff`, `tea api`, `kit shot`); git's `-C DIR` and `-c NAME=VALUE` before it are
  skipped. A program is split by subcommand only when at least two in three of its commands
  have one, so `head -50` and `grep foo` stay `head` and `grep`.
- A call is an error when Claude marks its result `is_error`, or Codex reports "Process exited
  with code N", an `exec` "Script failed" or "Script error", or an `"exit_code"` that is not 0.
  A call's error and output size count for every command in it, so `head` after a failing
  command shares its error.
- The last line gives the commands, the calls, the files read and the scope; `--json` prints `commands`
  (with `count`, `errors` and the total output `bytes`), `calls`, `total` and `rest`.

```
$ kit sessions cmds --match '^tea api' --since 10d --limit 3 --all
day          count  errors  project
2026-10-29      34    8.8%  acme-dashboard
2026-10-29      14   21.4%  box
2026-10-29      11    0.0%  toolkit
2026-10-29 16:25 toolkit a5a71fe7: tea api --login selfhost --repo owner/toolkit repos/owner/toolkit/pulls/37
2026-10-29 16:12 toolkit a5a71fe7: tea api --login selfhost repos/owner/vaultly/pulls/4
2026-10-29 16:09 toolkit a5a71fe7: tea api -i --login selfhost --repo owner/toolkit repos/{owner}/{repo}/pulls/999999
408 commands in 289 calls, 732 files read, all projects; 18 more rows, raise --limit
```

**`sessions cmds --match REGEX`** counts only the commands the regular expression finds (Rust
`regex` syntax, case-sensitive; an invalid one exits 2), per UTC day and project:

- It runs on the commands counted above, each one's words joined by single spaces with the
  quotes gone, the wrappers and the program's folder kept: `'^tea api'` misses `env X=1 tea
  api`, and `(^|/)kit shot` finds `target/debug/kit shot`.
- Rows go newest day first, then by count. A call's error counts for every command it found.
- After the rows come three examples: the newest three different commands, ~160 characters
  around the match, with the time, the project and the session as in `grep`.
- `--json` prints `days` (`day`, `project`, `count`, `errors`), `examples` (`time`, `project`,
  the full `session`, `command`), `calls`, `total` and `rest`.

```
$ kit sessions scripts --since 7d --limit 3 --all
 files   runs  name  newest
    74     74  edit  /Users/me/.claude-2/jobs/3a7c91e5/tmp/toolkit-kit-shot-serve/edit.py
    59    150  probe  /tmp/review-fu-966df6e2/bin/probe.py
    41     85  split  /Users/me/dev/acme-dashboard/.claude/worktrees/brand-horned-star/runtime/codex-brand-horned-star/scripts/split.py
2168 scripts run 5420 times, 1393 files read, all projects; 1160 more names, raise --limit
```

**`sessions scripts [--since 14d] [--project NAME | --all] [--limit 50]`** counts the scratch scripts
agents wrote, the second half of the adoption check:

- A script is a file with the extension `.py`, `.js`, `.mjs`, `.cjs`, `.ts`, `.mts`, `.sh`,
  `.bash`, `.zsh`, `.rb` or `.pl` written with Claude's Write, a heredoc (`cat > F <<EOF`,
  `tee F <<EOF`, `cat <<EOF | tee F`) or apply_patch's `*** Add File: F` into a scratch folder: `/tmp`, the Mac's
  `/var/folders`, a `scratchpad/`, a `runtime/` at the root of a project or worktree (or a
  relative `runtime/...` or `./runtime/...`), a Claude job folder (`~/.claude*/jobs/`), `$TMPDIR` or
  `$CLAUDE_JOB_DIR`.
- Scripts group by file name without the extension and digits: `shot2.mjs` and `shot-390.mjs`
  are `shot`. The newest one's path is printed.
- A file counts once per agent: a Claude subagent has a file of its own (in `subagents/` or a
  workflow's folder under it), else the session. Files that share a call are one agent: a
  resumed or forked session repeats earlier calls under its own id, and a subagent's file can
  sit in two folders. Each call counts once.
- A file's runs are the agent's shell commands that name its file name. A command that writes
  or patches a script of that name (a heredoc, `*** Add File:`, `*** Update File:`) counts only
  when it names it twice. A file name run from two folders counts each command once, and a
  committed script with the same name (`scripts/shot.mjs`) counts as well.
- `--json` prints `scripts` (`name`, `files`, `runs`, `example`), `files`, `runs` and `rest`.

```
$ kit sessions show 8d41f0a7 --from 763 --tail 3
session 8d41f0a7-5e3b-4c26-9a1d-6f20b7c4e913, project toolkit, 774 entries: /Users/me/.claude/projects/-Users-me-dev-toolkit--claude-worktrees-orchestrator/8d41f0a7-5e3b-4c26-9a1d-6f20b7c4e913.jsonl
#763 2026-10-30 15:42:57 command/Bash
  git merge-base origin/main origin/ssh-run-04
#764 2026-10-30 15:42:57 output
  The file /Users/me/.claude/jobs/8d41f0a7/tmp/leftovers.md has been updated successfully. (file state is current in your context — no need to Read it back)
#765 2026-10-30 15:42:57 command/Bash
  git status -sb
762 earlier entries: --from 760
9 later entries: --from 766
```

**`sessions show SESSION [--tail 50 | --from N|TIME | --entry N] [--in PART,...] [--subagents]`**
prints one transcript's entries in file order, so an agent reads a session without a parser of
its own:

- SESSION is a session id or a prefix of it (a Claude file's name, the uuid at the end of a
  Codex `rollout-<time>-<uuid>`), a subagent's `agent-<id>` or a prefix of it, or the path of a
  `.jsonl` or `.jsonl.zst` file (Codex's when its name starts with `rollout-`, it is compressed
  or its first line is a `session_meta`). kit looks for it by file name among the sources below
  without reading them, in every project: `--project` does not apply. A whole id wins over the
  longer ids it starts. No file, several, or a folder exits 2; several are listed, five at most.
  A file that cannot be read exits 1 with the error.
- The entries are the ones `grep` searches, numbered from 1 in file order. Each prints a header,
  `#57 2026-10-29 11:37:02 command/Bash` (the UTC time to the second and the role as `grep`
  prints it, `error` for an output that reports a failure), then its text indented two spaces
  with control characters other than newline and tab removed. An output shows its first and
  last 10 lines, any other entry its first 40, and a line such as `… 340 lines cut: --entry 57`
  stands for the rest. A line longer than 300 characters is cut with `…`, and `… lines cut at
  300 characters: --entry 57` follows when no lines were cut.
- The first line names the session, a subagent's `agent-<id>` after its parent session, the
  project, the entries and the file. By default the last
  50 entries print, `--tail N` sets how many. `--from` starts at an entry's number or at a UTC
  time as `grep` prints it (`2026-10-29 11:37`, with a space or `T`, to the hour, minute or
  second) and prints `--tail` entries from there. `--in` keeps only some parts, numbered as
  before. The last lines count the entries left out before and after, with the `--from` that
  shows them. `--entry N` prints one entry whole and takes no `--tail`, `--from` or `--in`.
- `--subagents` lists a Claude session's subagents instead: one line per file under
  `<session>/subagents/` (workflows' folders included) in the order they started, with its id,
  the `agentType` and `description` of its `agent-<id>.meta.json`, its entries and its first
  prompt, ~100 characters each. A Codex session has none.
- `--json` prints `session`, `agent` (`null` for a session), `project`, `file`, `total` and
  `entries` (`n`, `time`, `role`,
  `tool`, `key`, `error` and the whole `text`), with `earlier` and `later`; with `--subagents`,
  `subagents` (`id`, `type`, `description`, `entries`, `prompt`, `file`) in place of the
  entries.

`cmds` and `scripts` parse every line of the scope. On box, over all 2,500 files and 7.7 GB, each takes ~9 s
in a debug build on 16 cores; `cmds --since 7d` takes 2 s and 105 MB of memory.

The sources are every `*.jsonl` under `projects/` of each Claude Code folder (`~/.claude`,
`~/.claude-2`, `CLAUDE_CONFIG_DIR`), session subfolders (`subagents/`) included and a file or
folder reached through symlinks read once (box's `~/.claude-2/projects` is a symlink to
`~/.claude/projects`), and `~/.codex/sessions/**/*.jsonl` and `.jsonl.zst`, decoded in Rust
(box has no `.zst` files, the Mac has). The files are read on every core, largest first, and a
line is parsed only when it holds the longest piece of the pattern without `"`, `\` and control
characters, which JSON escapes, as is or with each character outside ASCII as a `\uXXXX`
escape. With a project, a Claude line is parsed only when it also holds the project's name,
which its `cwd` does when it is the project's: its top-level `cwd` is read until an entry of the
project is found, and its other fields only when the pattern is there too. A Codex file is read
to its `session_meta` line, and further only when that names the project. The Mac holds 9.6 GB of Claude transcripts and 1 GB of Codex,
box 7.5 GB and 153 MB. Token usage is left out: box has it (`claude-usage`, usage in
`box-info`), design rule 14.

The formats, as of October 2026:

- Claude's conversation lines start with `{"parentUuid":` and have `type` `user` or
  `assistant`, `uuid`, `sessionId`, `cwd` and `timestamp`. Lines that start with
  `{"type":"...` (`api-request-blob`, which repeats the whole request, `queue-operation`,
  `last-prompt` and others) hold no conversation and are skipped unparsed, and so are user lines
  with `isMeta` or `isCompactSummary`. A prompt is `message.content` as a string or `text`
  blocks. Assistant lines hold `text` and `tool_use` (`id`, `name`, `input`), user lines
  `tool_result` (`tool_use_id`, `content` as a string or blocks, `is_error`). After a resume the
  same line can appear in several files.
- Codex lines are `{"timestamp":...,"ordinal":N,"type":...,"payload":...}`. The first
  `session_meta` gives the session `id` and `cwd`; a forked session repeats its parent's after
  its own. Conversation is in `response_item`: a `message` with `role` `user`, `assistant` or
  `developer` and `input_text` or `output_text` blocks. Developer messages, and user messages
  that start with `# AGENTS.md instructions`, `<environment_context>` or `<user_instructions>`,
  are injected instructions and skipped. Shell is a `function_call` named `exec_command` (`arguments` is a JSON string with
  `cmd` and `workdir`), with its output in `function_call_output` ("Process exited with code
  N", "Wall time"). Newer sessions wrap calls in a `custom_tool_call` named `exec` whose
  `input` is JS with one or more `tools.exec_command({cmd:"..."})`, unquoted keys, and
  `custom_tool_call_output` has `input_text` blocks: the first starts with "Script completed",
  "Script failed" or "Script error", and each command's result follows as JSON with its
  `"exit_code"` (`{"chunk_id":...,"exit_code":0,"output":...}`). The same JS calls
  `tools.apply_patch("...")` with the patch as a string literal. Files created by
  `apply_patch` show as `*** Add File: PATH`, changed ones as `*** Update File: PATH`.

## kit replace — text in files

`kit replace` changes multi-line text in files without a heredoc, `sed -i` or a scratch script.
`sed -i` and `perl -i` appear in ~8,900 commands, ~270 scratch scripts have `edit` in their
name, and box's worktree isolation refused `sed` with a computed value 76 times.

- **`kit replace PATH... (--old TEXT | --old-file F) (--new TEXT | --new-file F) [--count N]
  [--regex] [--timeout 60]`** replaces every match of the old text with the new, byte for
  byte, so files that are not UTF-8 work too; a long old text, such as an `--old-file` of
  hundreds of KB, works as well. `--regex` reads the old text as a regular expression (Rust `regex` syntax;
  `(?m)` makes `^` and `$` match at lines), and the new text may then use `$1`, `${name}` and
  `$$` for a dollar sign. A group name runs as far as letters, digits and `_` go, so `$1_x` is
  the group `1_x`: write `${1}_x`. An empty old text, and a `$` reference to a group the regex
  does not have, `${}` included, exit 2.
- **`kit replace DOC.md --section '## Heading' (--new TEXT | --new-file F)`** replaces the
  section from the heading line to the last line that is not blank before the next heading of
  the same or a higher level, or the end of the file. The new text replaces the heading too,
  so it starts with the heading, kept or renamed; its trailing blank lines are dropped and the
  file keeps the blank lines it had before the next heading. Lines in fenced code blocks are
  not headings; a fence closes only with a bare line of its own character, at least as long,
  so a three-backtick example inside a four-backtick block stays inside it. In a file with
  CRLF line endings the new text gets CRLF too. A named file that is not UTF-8 exits 2; one
  that a folder or glob brings in has no sections. `--section` takes neither `--regex` nor
  `--count`.

A PATH is a file, a folder or a quoted glob that kit expands itself, since zsh fails on a glob
without matches. A folder and a glob cover only regular files under git (`git ls-files`, so no
build output, symlinks or submodules); a glob follows git's glob pathspec, where `*` stays
within a folder and `**/` crosses folders. A folder name is taken literally, so `app/[id]`
is that folder only, and so is a leading part of a glob that names an existing folder:
`app/[id]/*.ts` covers `app/[id]/` and not `app/i/`. git runs in the folder, or for a glob in
the folder before its first part with a wildcard, so a path into another repository or
worktree uses that repository. Paths are relative to the current directory. A folder or glob
without files under git, a missing or unreadable file and a folder outside git exit 2. A file
named twice is edited once.

All or nothing: kit reads every file and applies the change in memory first. The matches must
be as many as expected: `--count N` for all files together; without it, at least one in each
named file and in all files together; with `--section`, one heading per file and at least one
in each named file. Otherwise kit writes nothing, prints the count of each named file and each
file with matches, and exits 1:

```
$ kit replace a.txt b.txt --old alpha --new ALPHA
a.txt: 2
b.txt: 0
total: 2 in 1 file
kit: nothing written: b.txt: no match
```

On success it prints `path: N` per changed file and a total. kit writes every changed file to a
temporary file next to it, as `kit img` does, and renames them over the files only when all
are written; a write that fails, such as a read-only folder or a full disk, removes the
temporary files, writes nothing and exits 1, and so does a failure of the first rename. If a
rename fails after others, kit lists the files it wrote before the error. `--json` prints the
files with their counts, the total and whether kit wrote them; bytes of a file name that are
not UTF-8 show as U+FFFD.

The rename makes each changed file a new file of the user who runs kit. It keeps the old
file's permission bits without set-id bits, its other hard links keep the old text, a symlink
of yours is followed and somebody else's symlink is replaced with a regular file.

kit replace calls of one user on one machine take turns, so two of them on one file both land.
A call waits for the one before it up to `--timeout` seconds, says so on stderr, and exits 1
when the time runs out. Before the first rename kit compares each changed file's size,
modification time and text with what it read; a file that another program changed stops the
run, kit writes nothing and exits 1. Right before each rename kit checks the size and time once
more; a change found then stops the run, and kit lists the files it wrote before it. A write
that lands between that last check and the rename is lost.

## kit ssh run, kit ssh read, kit ssh put, kit ssh diff, kit deploy

**`ssh run ALIAS SCRIPT [--write] [--sudo] [--out F] [--timeout 60] [--lines 80]`** runs a local script
on a host. ALIAS is a host from `~/.ssh/config` or `USER@HOST`; one that is empty, starts with
`-` or holds a space exits 2, so it cannot pass an ssh option.

- The script goes through stdin to `ssh -o BatchMode=yes -T -- ALIAS bash -O extglob -s`, or
  `python3 -` for a `python` or `python3` shebang (`#!/usr/bin/env python3`) or a `.py` file
  without a shebang. The shebang decides over the extension: a `bash` or `sh` shebang runs with
  bash, also in a `.py` file, and so does a script with neither. Any other shebang, `python2`
  and `node` among them, and a script that cannot be read, exit 2. A shell script, also
  one with a `#!/bin/sh` shebang, needs bash on the host, which Alpine lacks unless installed.
  The shebang's options go before the `-s` or `-`: `#!/bin/bash -e` runs
  `bash -O extglob -e -s`, `#!/usr/bin/env -S bash -euo pipefail` runs
  `bash -O extglob -euo pipefail -s`, `#!/usr/bin/python3 -u` runs `python3 -u -`; an option
  with characters other than letters, digits and `-_.,=+/:` exits 2. kit sends a bash script
  wrapped in `{ ` and `}`, so bash reads it whole before it runs any of it: a command in it
  that reads stdin (`cat`, `ffmpeg`, `docker exec -i`) gets an empty stdin, and a script cut
  short in transfer fails as a syntax error instead of running in part. bash's errors and
  `$LINENO` keep the script's own line numbers. Because bash parses the script before any of
  its `shopt` lines run, kit turns extglob on itself, and an alias the script defines is not
  expanded in it: use a function instead. `python3 -` reads the whole script before it runs
  it too. BatchMode makes
  ssh fail at once where it would ask for a password or to accept a new host key.
- stdout and stderr go to one file: `--out F`, a new file, else
  `ssh/ALIAS-YYYYMMDD-HHMMSS[-write][-sudo][-N].log` in kit's output directory, with ALIAS's runs of
  letters, digits and `_` joined by `-` (`deploy@web.example.com` gives
  `deploy-web-example-com`) and `-2`, `-3` added when the name is taken. kit replaces no file:
  an `--out` that exists, also as a directory, a symbolic link or the script itself, exits 2
  with `--out F: exists; kit writes only a new file` before kit does anything else, and so does
  one that ends in `/` or has a file where a directory of its path would be. When ssh fails to
  start, kit removes the file it created, so the same `--out` works again. kit prints all
  the lines when there are at most `--lines`, else the first half and the last half around a
  line naming the file, each line cut to 200 characters, then a summary line:

```
$ kit ssh run web check-nginx.sh --lines 4
/dev/vda2       394G  145G  229G  39% /
-- No entries --
[118 lines cut, all of them in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log]
GET /api/119 200
GET /api/120 200
web read exit 0 after 0.6s: 122 lines, 2 KB in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log
```

- ssh runs in a process group of its own. After `--timeout` seconds, or on Ctrl-C, SIGTERM or
  SIGHUP, kit kills the group with SIGKILL, ssh and a `ProxyCommand` it started together. The
  script on the host gets no signal (sshd sends SIGHUP only with a terminal): it goes on to its
  remaining lines and runs until it ends or writes to the closed connection, so check the host
  before running a `--write` script again. A timeout exits 1 with `ssh stopped after Ns`; a
  signal exits 128 + the signal. Once ssh has ended, kit puts the signals' handlers back, so a
  signal during the reading of a long log stops kit at once. On Linux ssh also dies with kit,
  so a kit killed with SIGKILL leaves no ssh behind. On the Mac such an ssh keeps running.
  For `ssh read`, `ssh diff` and `ssh run` without `--write` it has a pidfile
  `ssh-<kit pid>-<ssh pid>` in kit's state directory, and the next `kit ssh run`,
  `kit ssh read` or `kit ssh diff` that finds one whose kit is gone sends that ssh process alone SIGTERM, then SIGKILL after 5 s, and prints
  `kit: stopped ssh-…, pid N`; a ControlMaster or `ProxyCommand` in its group goes on. When
  that ssh has already ended (always on Linux), or kit could not record its start time, kit
  only removes the pidfile. The script on the host gets no signal from this either and runs
  until it ends or writes to the closed connection. A `--write` ssh gets no pidfile, so the
  next kit call does not stop a `--write` ssh that a killed kit left.
- The exit code is 0 when the script exits 0, else 1 with the script's code on stderr; ssh's
  255 means no connection or login, or a script that exited 255. `--json` prints `host`,
  `script`, `interpreter`, `write`, `sudo`, `exit`, `timed_out`, `seconds`, `output`, `lines`,
  `bytes` and the `shown` lines.
- `--sudo` runs the script as root: the remote command becomes
  `sudo -n -- bash -O extglob -s` or `sudo -n -- python3 -`. The summary line says
  `web write sudo exit 0 …` (or `read sudo`), `--json` has `sudo: true`, and the log name ends
  in `-sudo`. `-n` makes sudo fail rather than ask: when it needs a password, kit exits 1 with
  `HOST: sudo needs a password (sudo -n)`. kit knows that case by the English message as the
  output's last line, sudo's `a password is required` or sudo-rs's
  `interactive authentication is required`, after `sudo: ` or `sudo-rs: `; a host that prints it in another language
  fails as any script that exited 1, with sudo's line shown. `--sudo` says nothing
  about writing: pass `--write` as well when the script changes the host.

Reading is the default; `--write` declares that the script changes the host: files, packages,
services, users, data. It changes how kit runs nothing: kit cannot see what a script does. It
puts `write` instead of `read` in the summary line and in `--json`, and `-write` in the default
log name. The flag is for auto mode, which refused 80 commands, 37 of them on remote hosts.
box's auto-mode rules (`setup/files/claude/settings.json`) count `kit ssh run HOST FILE` as a
remote command with a visible payload when the session wrote FILE itself, and take a run
without `--write` for a read only when the script's content only reads, so an agent that
passes no `--write` for a script that writes misleads them. Read-Only Inspection does not cover
`kit ssh run`: on the owner's servers only Acme Server Operations does, once the owner has
allowed server work in the session, and it excludes a script that prints database rows, logs,
mail or other user data, which kit would keep in its log on box.

**`ssh read ALIAS (--unit U [--user] | --status U... [--user] | --container C | --file PATH |
--ls PATH [--depth N] | --disk[=PATH] | --ps | --containers) [--since T] [--until T]
[--grep REGEX] [-i] [--lines N] [--out F] [--timeout 60]`** prints the last lines of a
systemd unit's journal, a docker container's log or a file on a host, searches the files
under a directory, lists a directory, or prints the disks and memory, the state of units, the
processes or the docker containers. kit builds the remote command and quotes every value
itself, so a pattern or path with spaces and quotes needs no quoting of its own. `--lines`
is 50, or 5 journal entries for each `--status` unit:

- `--unit` runs `journalctl --no-pager -o short-iso [--user] --unit=U [--since] [--until]
  -n N`; `--user` reads the ssh user's own units, such as box's `box-bot`, and is taken only
  with `--unit` or `--status`. With `--grep`
  journalctl keeps the N newest entries that match `--grep=REGEX` (PCRE) and stops there,
  newest first with `-r`, since journalctl 255 prints `-n` with `-g` that way anyway, and kit
  turns them back to oldest first, without the `-- Boot ID --` lines; N counts entries, so an
  entry of several lines prints all of them. No entries, also for a unit that does not exist,
  print `-- No entries --` and exit 0; a bad pattern exits 1.
- `--container` runs `docker logs --timestamps --tail N [--since] [--until] -- C 2>&1`, stdout
  and stderr together. With `--grep` kit checks the container exists, then keeps the last N
  lines of `docker logs` through `grep -E`, which reads the whole log since `--since`.
- `--file` runs `tail -n N -- PATH`, or `grep -E -e REGEX -- PATH | tail -n N`. A relative
  path, or one starting with `~/`, is in the ssh user's home directory; the same holds for
  `--ls` and `--disk`. A directory with `--grep` runs `grep -rnIE -e REGEX -- DIR`, which
  skips binary files with GNU grep (BusyBox grep searches them too), and prints the first N matches, not the last, as `path:line: text`,
  then `(more matches; the first N shown)` when there were more; grep stops there. grep
  searches every filesystem below DIR, `/proc` and `/sys` too, which BusyBox grep cannot
  exclude, so pick a DIR below them rather than `/`. A directory without `--grep` prints
  `kit: PATH is a directory` and exits 2.
- `--ls PATH` prints a file's own line, or the entries of a directory (or of the one a link
  points to) down to `--depth` levels (1 to 10, default 1), sorted by name with `LC_ALL=C`:
  `-rw-r--r-- root:root 13 2026-10-30 18:42 hostname`, mode, owner and group, bytes,
  modification time to the minute, the path below PATH, and `-> TARGET` for a link. It runs
  `find . -xdev -mindepth 1 -maxdepth N -exec stat -c '%A %U:%G %s %y %N' {} +` in the
  directory, so it stays on PATH's filesystem.
- `--disk` prints a line `MOUNT SIZE USED FREE USE% TYPE` from `df -PTk` for each
  filesystem, sizes in K, M, G and T, leaving out tmpfs, devtmpfs, overlay, squashfs, proc,
  sysfs, cgroup, devpts, efivarfs, ramfs and nsfs and a second mount of the same source, then
  `memory TOTAL, USED used, AVAIL available; swap TOTAL, USED used` from `/proc/meminfo`.
  `--disk=PATH` (with `=`, so a `--disk` before ALIAS leaves ALIAS alone) prints the sizes of
  PATH and of the directories in it, biggest first, the first `--lines` of them, from
  `du -H -x -k -d 1`, which follows PATH when it is a link, as `--ls` does, and stays on
  PATH's filesystem. Sizes are rounded before the unit is
  chosen: `1.0M`, never `1024K`.
- `--grep` over a directory, `--ls` and `--disk` meet entries the ssh user cannot read. kit
  counts the `Permission denied`, `Operation not permitted` and `No such file or directory`
  (an entry removed during the walk) errors of grep, find, stat, du and df into one
  `(N entries unreadable)` line after the output, and exits 0 for them. These commands run
  with `LC_MESSAGES=C`, and an `LC_ALL` moves to `LC_CTYPE`, so the messages are English on
  any host while `grep -i` keeps the host's case rules. PATH itself must be there and, for a
  directory, readable and searchable: otherwise kit prints the host's message, or
  `kit: PATH: Permission denied`, and exits 1; a PATH gone by the end of the walk prints
  `kit: PATH: No such file or directory` and exits 1. Any other error, also of awk, sed or sort that
  shape the output, is printed and exits 1.
- `--status U`, repeated for more units, runs `systemctl [--user] show` once for all of them
  and prints a line for each unit: `nginx active (running) since 2026-10-30 09:00:01 MSK, pid
  811, 42M, 0 restarts`, the ActiveState and SubState, since when (the time an active or
  reloading unit became active, or an inactive or failed one inactive, on the host's clock),
  the main pid, the memory, the restarts and a LoadState other than `loaded` (`masked`), each
  part only when systemd has it. A unit whose file was removed while it still runs or after
  it failed ends in ` (unit file gone)`; any other unit systemd does not know prints
  `nosuch not-found`. Under each known unit come its last N journal entries
  (`journalctl --no-pager -o short-iso [--user] --unit=U -n N`, N 5 unless `--lines` is
  given), indented by two spaces, without the `-- Boot ID --` lines. A unit is down when it is
  inactive, failed, deactivating, activating in `auto-restart` (waiting to restart after a
  failure) or not found; the other states count as up. When a unit is down, the host prints
  `kit: not active: a, b` last and exits 4, and kit exits 1 with `HOST: not active: a, b`. A
  name that systemctl refuses, such as a template's `getty@.service`, fails the call for all
  units, so kit then asks for each unit alone: the bad one prints systemctl's error, the
  others their lines, and kit exits 1, as for a failing journalctl. A name with `*`, `?` or
  `[` exits 2: systemctl would expand the pattern to units kit cannot pair with names.
- `--ps` lists the processes busiest first, from
  `ps -ww -eo pid,ppid,user,pcpu,pmem,etime,args --sort=-pcpu,-rss`: the header, then the
  first N rows with each command cut to 200 characters after `--grep` matched the whole row,
  then `(M more; the first N shown)` when there were more. kit hides its own `sh` and the processes it started; the sshd processes of
  its connection (`sshd: USER [priv]`, `sshd: USER@notty`), and a login shell that did not
  replace itself with `sh`, stay in the list. It needs the procps `ps`: on another, such as
  BusyBox's, it prints `kit: --ps needs the procps ps` and exits 1.
- `--containers` lists the docker containers, running or not, newest first, from
  `docker ps -a --format 'table {{.Names}}\t{{.Status}}\t{{.Image}}\t{{.RunningFor}}'`:
  the header `NAMES STATUS IMAGE CREATED`, the first N rows, then
  `(M more; the first N shown)`.
- With `--ps` and `--containers`, `--grep` keeps the rows that `grep -E [-i]` matches
  anywhere in the row, so `--grep '^ *[0-9]+ +[0-9]+ +postgres '` picks a user's processes
  and `--grep '^app-'` the containers whose name starts with `app-`; the header always
  stays.
- `--since` and `--until` take `15m`, `2h`, `1d` or `30s` ago, or `YYYY-MM-DD[ HH:MM[:SS]]`
  (also with `T`) on the host's clock; any other form, an impossible date or time such as
  `2026-02-30` or `24:00`, a date before 1970-01-02 (on a host east of UTC an earlier date can
  fall before the epoch), and either with `--status`, `--file`, `--ls`, `--disk`, `--ps` or
  `--containers`, exit 2, as do `--grep` with `--status`, `--ls` or `--disk`, `--user` without
  `--unit` or `--status`, and `--depth` without `--ls`. `-i` matches `--grep`
  regardless of case. A filter that matches nothing exits 0; a missing container or file
  fails with the host's message and its exit code (grep's 2 for a missing file with
  `--grep`). With `--grep` the exit code is grep's error, else that of a failing
  `docker logs`, else that of `tail`.

The output is saved and printed as `ssh run` does it, with the same ALIAS check, log name,
`--timeout` and signals; kit prints up to N + 20 lines (a journal's boot lines and errors),
for `--status` (N + 2) × units + 20, before it cuts the middle, and `--json` adds the `command` it ran. The remote side is
`sh -s` reading kit's own command in POSIX sh, so a host without bash, such as Alpine's
BusyBox, runs it too. The command only reads, so auto mode can take `ssh read` for a
read; what it reads stays in kit's log on box, so logs that hold user data on the owner's
servers still need the owner's go-ahead.

```
$ kit ssh read web --unit nginx --since 2h --grep "upstream timed out" -i --lines 2
2026-10-29T13:02:11+02:00 web nginx[811]: upstream timed out (110) while reading response
2026-10-29T14:15:40+02:00 web nginx[811]: upstream timed out (110) while reading response
web read exit 0 after 0.4s: 2 lines, 180 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261029-141616.log
$ kit ssh read web --disk
/ 492G 209G 258G 45% ext4
memory 7.8G, 1.5G used, 6.3G available; swap 4.0G, 588M used
web read exit 0 after 0.9s: 2 lines, 87 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-204728.log
$ kit ssh read web --status ssh --status nosuch --lines 1
ssh active (running) since 2026-10-15 06:39:53 MSK, pid 381473, 22M, 0 restarts
  2026-10-30T22:28:48+0300 web sshd[1245126]: pam_unix(sshd:session): session opened for user deploy(uid=1000) by (uid=0)
nosuch not-found
kit: not active: nosuch
web read exit 4 after 0.9s: 4 lines, 254 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-212847.log
kit: web: not active: nosuch
$ kit ssh read web --ps --grep 'sshd: '
    PID    PPID USER     %CPU %MEM     ELAPSED COMMAND
    107       1 root      0.0  0.0       00:00 sshd: deploy [priv]
    113     107 deploy    0.0  0.0       00:00 sshd: deploy@notty
web read exit 0 after 0.2s: 3 lines, 182 B in $CLAUDE_JOB_DIR/tmp/kit/ssh/web-20261030-212827.log
```

**`ssh put ALIAS LOCAL... REMOTE [--mode 0644] [--sudo] [--timeout 60]`** copies local files
to a host. It is a write by its name, so it takes no `--write`.

- Each LOCAL is a regular file, or a link to one; a directory exits 2 and points to
  `kit deploy`, which publishes a tree, and so does anything else that is not a file, a
  missing one, and two LOCALs with the same name. kit checks every LOCAL before the first one
  goes. With several LOCALs, REMOTE ends in `/`, else kit exits 2; a REMOTE ending in `/` is a
  directory on the host that takes each file under its own name. A relative REMOTE, or one
  starting with `~/`, is in the ssh user's home directory. A target that is a directory on the
  host fails, with a hint to end REMOTE with `/` when it does not. For a user other than root
  a REMOTE that is a link is followed, as scp does: kit replaces the file it points to and the
  link stays. Root, through `--sudo` or a root login (the script asks `id -u`), follows no
  link: when REMOTE or a directory on its path is a link, the file fails with
  `REMOTE goes through a link (to RESOLVED); as root kit writes only a path without links; name
  RESOLVED`, so no user can point root's write at a file of their choice. kit compares the
  path with what `readlink -f` makes of it, so a path with `..`, `//` or `.` in it fails the
  same way.
- Each file goes in one ssh call (`ssh -o BatchMode=yes -T`), its content on stdin to a POSIX
  sh script kit builds and quotes, so a host without bash runs it too. The script hashes the
  host's copy with `sha256sum` and compares it with the local SHA-256: when they match it
  writes nothing and kit prints `unchanged`. Otherwise it writes the content to
  `.NAME.kit-XXXXXX` from `mktemp` in the target's directory, checks that file's hash, so a
  transfer cut short or a local file changed while it went replaces nothing, gives it a mode
  and an owner, and renames it over the target with `mv -f`: a reader on the host sees the
  old file or the new one, never a part. A failure removes the temporary file, and so do
  SIGHUP, SIGINT and SIGTERM; a closed connection raises no SIGPIPE in the script. The new
  file is a new inode: the old file's extended attributes and ACLs are not copied, and a hard
  link to the old file keeps the old content. As root on a host where SELinux is on,
  `chcon --reference` copies the old file's label; when that fails, the file is replaced
  anyway and the line ends in `; SELinux label not copied`.
- The mode is `--mode` (3 or 4 octal digits; another value exits 2), else the replaced file's,
  else the local file's (without the setuid, setgid and sticky bits). A replaced file keeps its
  owner and group, also with `--sudo`; a new file belongs to the user who wrote it, root with
  `--sudo`. A user other than root who may not give the file its old owner or group still
  replaces it: kit keeps the group when the user may, clears the setuid, setgid and sticky
  bits, and the line ends in `; owner not kept (was UID:GID); use --sudo to keep it`, or
  `group not kept`, or `owner and group not kept` (`warning` in `--json`). As root a failed
  `chown` fails the file. `--mode` on a file whose content is unchanged sets the mode in place
  and prints `unchanged, mode 600 (was 644)`.
- `--sudo` runs the script through `sudo -n -- sh -c …`, as `ssh run --sudo` does, with the
  same `HOST: sudo needs a password (sudo -n)` exit 1.
- One line per file; the files go in order, and the first failure stops the run with exit 1
  and the host's error, such as `mktemp: … Permission denied` for a directory the user cannot
  write. When ssh exits 255, kit prints ssh's own error lines before `no connection or login`,
  and `--json` ends the array with the failed file's `host`, `local`, `remote`,
  `result: "failed"` and those lines as `errors`.
  `--timeout` bounds each file's ssh call; a timeout or a signal kills ssh's process group as
  `ssh run` does, and the host replaces the file only if it got the whole content.
  `--json` prints an array of `host`, `local`, `remote`, `result` (`new`, `written`,
  `unchanged`, or `mode` for a mode set on an unchanged file), `bytes`, `was_bytes`,
  `warning`, `mode`, `was_mode` and `seconds`, with the files done before a failure.

```
$ kit ssh put web nginx.conf verifio.conf /etc/nginx/ --sudo
web:/etc/nginx/nginx.conf: written, 4 KB (was 3 KB)
web:/etc/nginx/verifio.conf: new, 1 KB
$ kit ssh put web nginx.conf /etc/nginx/ --sudo
web:/etc/nginx/nginx.conf: unchanged
```

**`ssh diff ALIAS REMOTE [REF:]LOCAL [--lines 80] [--timeout 60]`** compares a file or
directory on a host with the working tree or a commit, file by file, by SHA-256. It only reads
on the host, so auto mode can take it for a read.

- LOCAL is a file or directory of the working tree; in a directory kit takes the regular files
  below it, leaving out `.git` and links. A LOCAL that does not exist but has a `:` is
  `REF:PATH`, a path of the commit or tree REF relative to the repository root, also from a
  sub-project, `HEAD:` for the whole tree. kit reads it from
  `git --literal-pathspecs archive --format=tar REF -- PATH`, as `kit deploy` ships it:
  `export-ignore`, `export-subst` and the `eol` attributes apply, and links and submodules
  are left out. A REF git does not know, a PATH not in it or with `..`, a file PATH that
  `export-ignore` leaves out or that is a link, and a LOCAL that is missing exit 2.
- REMOTE is a path on the host; a relative path, or one starting with `~/`, is in the ssh
  user's home directory. kit runs a POSIX sh script through `ssh -o BatchMode=yes -T`, so a
  host without bash runs it too. It only reads and tests each entry itself: for a directory
  it walks `find . -name .git -prune -o -type d -exec sh -c … \; -prune -o -type f -exec …`,
  so it leaves out `.git` and links, reports each directory the ssh user may not list or
  search and leaves out what is below it, reports each file the user may not read, and hashes
  the others with one `sha256sum` per batch of find through `xargs -0` (a name with a newline,
  a carriage return or `\` gets a call of its own); for a file it runs `sha256sum < REMOTE`.
  The answer is NUL-separated records, so any byte in a name comes through, and paths are
  compared as bytes. A file removed during the walk counts as missing on the host; a failure
  of find, or a file sha256sum cannot read, exits 1 with the host's message. A REMOTE that is
  missing makes
  every local file `missing on host`; a REMOTE below a directory the user may not search, or
  one it may not read, makes them `unreadable on host`. A REMOTE that is neither a file nor a
  directory, a file against a directory either way, also one the user may not read, and a
  host without `sha256sum` exit 1.
- kit prints the files that are not the same, sorted by path, as `differs PATH`,
  `missing on host PATH`, `only on host PATH` and `unreadable on host PATH`, the first
  `--lines` of them, then `(M more; the first N shown)`, then a summary line. The local files
  below an unreadable directory are `unreadable on host`, and so is the directory when no
  local file is below it. A name that is not UTF-8 or holds a newline or another control
  character is printed quoted, with `\xNN` and `\n` escapes.
- The exit code is 0 when every file is the same, else 1. `--json` prints `host`, `remote`,
  `local`, the counts `same`, `differ`, `missing`, `only_on_host` and `unreadable`, `seconds`
  and `files`, every file with its `path` (bytes that are not UTF-8 replaced) and `status`
  (`same`, `differs`, `missing`, `only-on-host`, `unreadable`). `--timeout` bounds the ssh
  call; a timeout or a signal kills ssh's process group, and its pidfile lets the next
  `kit ssh run`, `read` or `diff` stop an ssh a killed kit left, as for `ssh read`. When ssh exits 255, kit
  prints ssh's error lines before `no connection or login`.

```
$ kit ssh diff web /srv/app/current/server HEAD:server
differs index.js
missing on host lib/mail.js
only on host public/robots.txt
web:/srv/app/current/server vs HEAD:server: 40 same, 1 differ, 1 missing, 1 only on host
kit: web:/srv/app/current/server: 3 of 43 files not the same as HEAD:server
```

**`deploy [--timeout 60]`** publishes HEAD to the host in `[deploy]` of `kit.toml` as a new
release; **`deploy rollback [RELEASE] [--timeout 60]`** points the host back at an earlier one,
**`deploy list`** prints the releases, oldest first, with ` live` after the live one and
` rollback` after the one a bare rollback goes back to, and
**`deploy unlock`** removes the lock that a deploy or rollback left on the host when it was
stopped before its switch started, or that a switch which ended without a result left. It
refuses while a switch still runs on the host. A release is a directory in `releases/` with
a name kit gives, `YYYYMMDDTHHMMSSZ-SHA`: `list`, `rollback` and pruning see no other.
Every `kit deploy` command exits 2 in a sub-project (a folder below the git toplevel with its
own `kit.toml`): it runs from a project at the git toplevel.

```toml
[deploy]
host = "web"                    # an alias from ~/.ssh/config, or USER@HOST
path = "/srv/app"               # holds releases/, shared/, runs/, current, history, deploy.lock
paths = ["server", "package.json"]  # the paths of the commit to publish; all of it by default
build = "pnpm build"            # run locally in the project root before the upload
# publish = "dist"              # instead of paths: this directory's files make the release
shared = [".env", "data"]       # links in each release to the same paths in shared/
keep = 5                        # releases kept, the default
after = "systemctl reload app"  # run on the host in current after a switch
health = "https://app.example/health"
# health_resolve = "127.0.0.1"  # check on the host, app.example pinned to this IP as the host sees it
# health_cacert = "origin-ca.pem"  # CA file beside the platform's; pinned, curl may trust it alone
```

```
$ kit deploy
built in 6.2s
web:/srv/app/releases/20261029T141616Z-442bf4d: 358 B in 0.4s
web:/srv/app/current -> 20261029T141616Z-442bf4d, was 20261028T090102Z-b484e48
https://app.example/health: answered 200 OK
removed old release 20261027T110312Z-0c9a7e1
```

1. kit takes the host's lock: it makes the directory `deploy.lock` and writes into it which
   machine, pid and time hold it. The host answers which release is live, read under the lock
   it took, or when it refuses the lock. A lock that exists stops the deploy, or a rollback,
   with that line, and only `deploy list` runs past it. Under the lock kit removes the
   `releases/*.partial` directories that an interrupted upload or a failed removal left, each
   renamed first to `releases/.NAME.partial.dead.PID` (step 3), and the
   `releases/.*.partial.dead.*` ones earlier removals left. One it cannot remove stays, with a
   warning in the log, and the deploy goes on. Until the switch
   starts (step 4), kit lets the lock go when the deploy ends, also after a failure or a
   signal, and when taking it fails partway, ssh dropping among the causes; from then on the
   host lets it go. With `build` set, changes that are not committed, untracked files among
   them, stop the deploy before the lock.
2. `build`, when set, runs under the lock, so a second deploy cannot rewrite the files this one
   packs, with `sh -c` in the project root, its output in the log. A build that fails stops the
   deploy with the build's last line. kit runs it to the end: `--timeout` does not bound it.
3. `git archive --format=tar.gz HEAD -- PATHS` goes to the host over ssh; uncommitted changes
   and untracked files under PATHS that git does not ignore stay out, and kit says so
   (`uncommitted` in `--json`). With `publish`, the files of that directory of the working tree
   go instead, under their paths in it, through `git archive --add-file`: a link goes as the
   file it points to, a link to a directory stops the deploy, and a `publish` that is not a
   directory after the build exits 2. Each file is an argument of git, so a `publish` of more
   than about 10,000 files can exceed the system's limit on arguments. On the host the archive
   unpacks into `releases/NAME.partial`, which is renamed to `releases/NAME`, where NAME is the
   UTC time and the short SHA, so names sort by the time of the deploy, and the live release is
   recorded in `releases/NAME.previous`. kit stops no process on the host: ssh may leave an
   unpack running after kit stopped a stalled upload, so a removal renames `NAME.partial` to
   `.NAME.partial.dead.PID` in one step before it deletes it. The unpack then writes on into the
   renamed directory, and renames `NAME.partial` to `NAME` only while that name still exists, so
   it never puts in a release; what stays of it, the next lock removes. Before the rename each
   path in `shared` becomes a link
   to `BASE/shared/PATH`, replacing what the archive has there; a shared path missing on the
   host, or one below a link in the release, stops the deploy, so create `shared/.env` and the
   like on the host first. A name that exists, or an archive that fails, stops the deploy with
   the live release untouched, and the error quotes the host's side first; a release the host
   unpacked from an archive that failed partway, or while ssh dropped, is removed. A path in
   `paths` that HEAD lacks exits 2 before kit reaches the host; kit leaves globs and pathspec
   magic (`:!docs`) to git. `paths` and `publish` together exit 2, and so does a `publish` or
   `shared` path that is absolute or holds `.` or `..`.
4. The switch is a transaction that runs on the host on its own. kit starts it with one call,
   and the host runs it detached from the connection: in a background subshell that ignores
   SIGHUP, as `nohup` does, with stdin from `/dev/null` and its output in `runs/ID.out`, where
   ID is kit's start time, pid and a count. Each step goes into `runs/ID.state`; a new transaction
   removes the files of earlier ones, but for the newest, whose kit may still read them, and
   those of one that still runs. Its heartbeat, `runs/ID.beat`, holds the host's time: it is
   written before the switch, and the call that starts the transaction returns only once it is
   there; when the first beat cannot be written, the start fails and leaves no state. Then the
   transaction's parent rewrites it every 2 seconds while the transaction lives and its state
   is there, so the beat stops when either dies; one the parent saw end without the final line
   gets the beat 0, which kit takes as ended at once. The parent checks the transaction with
   `kill -0` on its pid, so in theory a process that the system gives that pid within 2 seconds
   of the transaction's death keeps the beat fresh while it lives. A transaction runs while
   its state has no final line and its heartbeat is less than 30 seconds old; one whose
   heartbeat went stale without the final line ended without a result, killed or with the
   host rebooted. The transaction holds the lock until it ends: while it
   runs, a deploy or rollback stops with the heartbeat's path and `deploy unlock` refuses. A
   state without a heartbeat, which a start call stopped before the first beat leaves, stops
   neither. A host that stalls for 30 seconds or more, suspended or starved under load, makes
   a transaction that goes on afterwards look ended meanwhile: a deploy's lock error and
   `deploy unlock` then treat it as ended, so an unlock removes its lock, but kit, which
   follows it, waits for its final line until its own deadline. The heartbeat follows the wall
   clock, so a clock that jumps misleads it too: one set forward 30 seconds or more makes a
   running transaction look ended until its next beat, and one set back makes an ended one
   look running for as long as it went back; remove `runs/ID.beat` by hand once no switch
   runs, then run `deploy unlock`. The transaction:
   - makes `current.next`, a relative link to the release, and renames it over `current`
     (`mv -Tf`, `mv -hf` on macOS): a reader sees the old release or the new one. A `current`
     that is a directory rather than a link stops it, and the release is removed, so a
     rollback cannot pick a release that was never live;
   - runs `after`, when set, with `sh -c` in `current`, in a process group of its own made
     with `setsid` (util-linux, BusyBox) or else perl's `setpgrp` (macOS has perl). Past
     `--timeout` seconds (up to one more, as the host counts whole seconds) the group, the
     children of `after` among them, gets SIGTERM, and SIGKILL 3 seconds later, and `after`
     counts as failed (`after did not finish in Ns and was stopped`). With `after` set, a host
     with neither refuses a deploy or a rollback at the lock call (step 1), before the build,
     since signals to the `sh -c` of `after` alone would leave its children running beside the
     release switched back to: it takes no lock, `current` stays as it was, and kit exits 3
     with `after needs setsid or perl on the host to stop it past --timeout`. What `after` leaves
     running when it ends in time, such as a server it starts, stays; give it a log of its
     own, since what it prints goes to `runs/ID.after`, which a later deploy removes. `after` and what it
     starts run with SIGINT, SIGQUIT and SIGHUP ignored: the host's shell starts them in the
     background, and no shell (dash, bash, BusyBox) can undo that. So start a server through
     its service manager, such as `systemctl restart app`, rather than with `&` from `after`.
     The state records the exit code of `after` and the last line of its own output that is
     not blank, found in that output's last 4 KiB, so what a server an earlier `after` started
     prints stays out of it. That output stays in `runs/ID.after` (`runs/ID.back-after` for
     the release switched back to) until the next deploy, so what a process `after` started
     prints later reaches kit's log too. A failed switch records the last line of its error;
   - once `after` passed, records `ready` and waits up to `--timeout` + 60 seconds for kit's
     verdict, the file `runs/ID.verdict`;
   - on `ok`, keeps the release, writes the history (below) and keeps `keep` releases, never
     fewer than the new one and the one live before it, picked in this order: those two, the
     history newest first, then the other releases newest first. A release rolled back from
     thus goes before an older one that stayed good. Only directories with names kit gives
     (`YYYYMMDDTHHMMSSZ-SHA`) count and go, oldest first. A removal renames
     the release to `NAME.partial` first, so a delete that fails partway leaves no half release
     in the list;
   - on `abort`, a failed `after` or no verdict in time, switches `current` back to the release
     that was live, runs `after` for it and removes the new release. On a first deploy there is
     nothing to go back to: the release stays live. An `abort` written before the switch
     leaves `current` alone and removes the release;
   - in every case lets the lock go and writes the final line, `done`, with the outcome and the
     release live at the end. A lock that is no longer this deploy's, another deploy's after
     someone ran `deploy unlock`, or one without an owner yet that another deploy is taking,
     stays, and kit says so without naming `deploy unlock`.
5. kit follows the state with short calls, each waiting on the host up to 10 seconds for a new
   line, and prints the switch, quoting the last line the host recorded for a failed `after`.
   A stale heartbeat does not end the following: kit asks until the final line or its
   deadline, writes its verdict when the host gets ready, and reports a transaction that ended
   without a result only when its heartbeat is still stale at the end. kit stops at once when
   the host knows the transaction ended (beat 0) or its state is gone. Once the transaction has
   ended, kit appends `runs/ID.out` and then each non-empty `after` output under a header of its
   own line, `== kit deploy after output` or `== kit deploy back-after output`, to its log with
   one call; when that call fails, kit warns that the output stays in `runs/ID.out`, `.after`
   and `.back-after` on the host until a later deploy, on stderr and in the log, and when kit
   stops following without it, its message names those files. Once the host is
   ready, the health URL must answer with a 2xx status, asked every 200 ms until `--timeout`,
   following redirects. Without `health_resolve`, kit asks it from its own machine through
   the proxy, as `kit wait` does; `health_cacert` (a PEM file, relative to the project root,
   under `~/` or absolute) then adds its CA certificates to the platform's, such as a
   Cloudflare Origin CA. `health_resolve` (an IPv4 or IPv6 address, IPv6 bare or in
   brackets) checks an origin behind a CDN: a proxy picks the address by the host's name,
   and from box it covers every public IP, so the deploy host asks instead, over ssh, with
   `curl --connect-to HOST::IP:` (IP for HOST on any port); an ssh call that fails is tried
   again after 200 ms, doubling up to 2 s, until `--timeout`. The IP is the origin as the host sees it: `127.0.0.1`
   is the host's own server. An answer counts only from IP on the port of the URL it came
   from: a proxy that the host's environment sets, which curl follows, or a redirect to
   another host fails the check at once, `curl reached 127.0.0.1 port 3128, not the pinned
   IP (a proxy on the host, or a redirect to another host)`, and the host switches back as
   for any failed check: redirects must stay on the pinned host. With `health_cacert` too, kit sends the CA file to the host, which
   keeps it in a temporary file for curl's `--cacert` until the check ends. Some curl builds
   (OpenSSL's among them) then trust that file alone instead of the default bundle, so it
   must hold every root the pinned host's chain needs. The
   line, the log and `health` in `--json` then start with
   `origin HOST at IP (on the host)`:
   `https://app.example/health: origin app.example at 127.0.0.1 (on the host): answered 200`.
   A host without curl 7.49 or newer, the first with `--connect-to`, refuses a pinned deploy
   or rollback at the lock call (step 1), before the build, and kit exits 3 with
   `health_resolve needs curl 7.49 or newer on the host, …; it has curl 7.29`. When kit.toml is
   read, a `health` that is not an http(s) URL, a `health_resolve` that is not an IP or whose
   URL has an IP for a host, either key without `health` and `health_cacert` with an
   `http://` URL exit 2; a CA file that cannot be read, holds no certificate or a bad one
   exits 2 when a deploy or rollback starts, before any step, and `deploy list` and
   `deploy unlock` never read it. kit then
   writes `ok`, or `abort` when the check
   failed, and `ok` without a `health` URL; a write that fails is tried again every second
   while the host waits for it, and one whose connection dropped after the host took it
   counts as written. Then kit waits for the final line and prints what the host did: the
   host's final state is what kit reports, also in `--json`. kit waits for `ready` as long
   as `after` and `after` for the release switched back to may take, each `--timeout` and 5
   seconds, and one call's bound more (below); past that it writes `abort`, which the host follows once `after`
   ends. A good deploy exits 0, a release that did not stay live exits 1.
6. Ctrl-C, SIGTERM and SIGHUP never leave the host half deployed. The build and each ssh call
   run in a process group of their own, so a signal reaches kit alone. A signal kit catches
   stops the whole group; on Linux the build's `sh -c` and each ssh also die with a kit killed
   with SIGKILL, but what the build started may run on.
   - Before the transaction started, kit kills the build or the upload under way; the host's
     side of an interrupted upload removes `releases/NAME.partial`. kit removes a complete
     release that was never live and lets the lock go, each call bounded (below), so
     `current` stays as it was. A second signal stops these calls: the release and the lock
     stay, and kit says to run `deploy unlock` once nothing deploys.
   - After the transaction started, kit writes `abort` with one call and waits for the final
     line, which it prints. The host follows the `abort` once `after` has ended; after the
     health check passed and kit wrote `ok`, a signal changes nothing on the host.
   - A second signal or a kit killed with SIGKILL leave the transaction to the host, and so
     does an `abort` kit could not write: the host switches back when its wait for the verdict
     runs out. kit says so, names `deploy list` and prints `"settled": false` in `--json`.

   A SIGTERM or SIGHUP right after a SIGTERM or SIGHUP belongs to the same stop, which often
   sends several (GNU `timeout` signals kit and then its group, a closing terminal sends two
   hangups, systemd SIGTERM and then SIGHUP); every other signal after the first is a second
   signal: a SIGINT, Ctrl-C pressed again, and any signal after a SIGINT, as a supervisor that
   sends SIGINT, then SIGTERM, then SIGKILL (GitHub's runner) escalates. A wrapper that
   forwards Ctrl-C, such as `npm run`, delivers two SIGINTs, so run kit deploy directly. kit
   then prints the outcome, with `--json` too, writes its last line to the log
   as well, and exits with 128 + the signal (130, 143, 129). A signal kit ignored at start,
   such as SIGINT in a script's background job, stays ignored.

```
$ kit deploy        # SIGTERM during the health check; exit 143
web:/srv/app/releases/20261029T181147Z-891cc13: 418 B in 0.4s
web:/srv/app/current -> 20261029T181147Z-891cc13, was 20261029T181110Z-291003b
interrupted by SIGTERM
web:/srv/app/current -> 20261029T181110Z-291003b, was 20261029T181147Z-891cc13
removed 20261029T181147Z-891cc13
kit: interrupted by SIGTERM; 20261029T181110Z-291003b is live again; log in runtime/kit/deploy/web-20261029-201147-deploy.log
```

Every failure after kit reached the host ends with the outcome, also in `--json`, and a last
line that says which release is live. One before the switch, under the lock, a failed build,
upload or start, or a bare `rollback` with no record of the release before the live one, is the
`failure`; `current` is unchanged, `previous` and `live` name the release the host answered was
live when kit took the lock, and the last line is the failure and that release:

```
$ kit deploy        # exit 1
kit: build exited with 3: broken; 20261029T141616Z-442bf4d is live; log in runtime/kit/deploy/web-20261029-201147-deploy.log
```

It says `current is unchanged` instead when nothing is live. A lock call that fails, refused
because another deploy, rollback or switch holds the lock, or with no answer, as when ssh
cannot reach the host, gives `"settled": false` and `"live": null`, since whoever holds the
lock may change what is live: `previous` and the last line name the release the host answered
was live (`NAME was live when kit asked`), or the line says `kit cannot tell what is live`.
A signal that came meanwhile puts `interrupted by SIGNAL` before the failure, and kit exits
with 128 + the signal. Bad
settings exit 2 and a missing program 3, without the outcome; so does `rollback RELEASE` with
a RELEASE the host lacks. When switching back, `after` for the release switched back to, a
removal or the unlock fails on the host, kit still prints the outcome, and the error says
which release is live. When the call that starts the transaction fails after ssh started,
ssh dropping among the causes, kit asks the host's
state whether it started, and takes it as not started only when the host has no state for
it; when it cannot tell, a state without a heartbeat among the causes, kit says so, leaves the
release and names `deploy list` and `deploy unlock`. When the transaction's heartbeat goes
stale without its final line, killed or with the host rebooted, kit says so once its wait for
the final line runs out, or at once when the host knows it ended, and names `deploy list`
and `deploy unlock`. Each switch the host keeps writes `history` in the host's directory, in
one rename: the releases that went live and were not rolled back from, oldest first, one per
line, the last the release kit left live, without the releases that are gone. A history whose
last line is not the release that was live, as when there is none or the host cannot read it,
or after a switch by hand or by an older kit, starts again from the chain of
`releases/NAME.previous` back from the release that was live. Then a deploy appends its
release. A rollback cuts the lines after the last RELEASE, the release rolled back from among
them, or appends RELEASE when the history lacks it, so a bare rollback after a rollback by name
to a newer release returns to the release that was live. A switch back leaves the history
as it was. `rollback` without RELEASE picks the line before the live one in the history, when
its last line is the live one; else the one live before the live one was deployed
(`releases/LIVE.previous`), the line before it once the chain restarts the history. When that
names no release that exists, it fails with `HOST: no record of the release before LIVE: name
one (kit deploy list)`; with no `current`, `HOST: nothing is live: name a release (kit deploy
list)`; with `current` pointing elsewhere, `HOST: current points at "NAME", not at a release
kit lists: name one (kit deploy list)`. kit never picks by name, since the newest older
release may be the one rolled back from. So each bare rollback goes one release further back.
It runs the same transaction with that
release: a failed
`after` or health check, or a signal, switches back to the release that was live and keeps the
one it tried, and exits 1, or 128 + the signal. Every call is `ssh -o BatchMode=yes -o
ConnectTimeout=15 -o ServerAliveInterval=15 -T -- HOST sh -c SCRIPT kit ACTION ...` with kit's
script and its arguments quoted for the host's shell. The host needs nothing of kit, but it
needs:

- a Bourne-style login shell (`sh`, `bash`, `dash`, `zsh`): the quoted script spans several
  lines, which csh and tcsh refuse, and fish reads backslashes inside single quotes;
- a POSIX `sh` (dash, bash and BusyBox `sh` are tested), `tar`, `gzip`, `readlink`, `sleep`,
  `date +%s`, `wc -c` and `tail -c`, which GNU coreutils, BusyBox and macOS have;
- `mv -T`, which GNU coreutils and BusyBox have and BSD `mv` lacks, except on macOS, where kit
  uses `mv -h`;
- `setsid` (util-linux, BusyBox) or perl when `after` is set, to stop `after` past
  `--timeout`;
- curl 7.49 or newer when `health_resolve` is set, to ask the pinned health URL;
- processes that outlive the ssh session: sshd leaves them, but systemd-logind with
  `KillUserProcesses=yes` kills the transaction with the session, and kit then reports that it
  ended without a result.

`--timeout`, up to 86400 seconds (a day), bounds `after` and the health check; with 60
seconds more it bounds the host's wait for the verdict. Each call to the host, of `deploy
list` and `deploy unlock` too, is bounded by `--timeout` or 60 seconds, whichever is longer,
so ssh has the time to connect; so is a poll of the state, past its 10 seconds of waiting on
the host. The build runs to the end. The upload stops when no byte went into ssh for that
bound, or the host has not finished that long after the last: kit then removes the release
(step 3), lets the lock go and fails with
`HOST: the upload stalled for Ns`, and `current` stays as it was. The bound counts from kit's
last write into ssh's pipe, and ssh and TCP hold a few megabytes besides, so a link that
needs longer than the bound to send them can trip it: raise `--timeout` on a slow link. ssh's
keepalives end a dead connection too. The build's output, the host's stderr, the transaction's output with `after`'s
among it, and kit's last line go to `deploy/HOST-YYYYMMDD-HHMMSS-deploy.log`
(`-rollback.log`) in kit's output directory, named in local time with `-2`, `-3` added for a
second run in the same second, and an error quotes its last line. `--json` prints, also when
the deploy fails before the switch, `release` (null before kit named one), `bytes`,
`uncommitted`, `previous`, `health`, `failure`, `live` (null when kit cannot tell, or nothing
is live), `rolled_back`, `removed` (the old releases, or the failed one after a switch back),
`error`, `interrupted` (the signal's name, or null), `settled` (false when kit left the
transaction to the host, or the lock call failed) and `log`; for `rollback`, `release`
(null when it picked none), `previous`, `health`, `failure`, `live`, `rolled_back`, `error`,
`interrupted`, `settled` and `log`; for `list`, `live`, `rollback` (the release a bare rollback picks, or null), `history`
(oldest first) and `releases`; for `unlock`,
`unlocked`. Settings missing or wrong exit 2.

Only the owner runs a deploy; a merge needs a review at `xhigh` first.

## kit db query — read-only SQL

**`db query (--sql SQL | --file F) [--container C | --host H [--os-user U]] [--database D]
[--user U] [--out F] [--timeout 60] [--lines 80]`** runs SQL with psql against PostgreSQL, on
this machine, in a docker container or on a host over ssh, saves its whole output and prints
its first and last lines, as `kit run` does.

- `[db]` in `kit.toml` gives `container`, `host`, `os_user`, `database` and `user`; each flag
  overrides its key, and `--container` or `--host` overrides `container`, `host` and
  `os_user`, which only `--os-user` then gives. With neither a key nor one of `--container`,
  `--host`, `--database` and `--user` kit exits 2, and so does an empty value, a container or
  system user name that starts with `-`, a host ssh would not take as one, `--os-user` without
  a host, and, whatever the flags, `[db]` with both `container` and `host` or with `os_user`
  but no `host`, naming the flag or the key (`kit.toml: [db] database`). `--container C` runs
  `docker exec C timeout ... SECONDS psql ...`; `--host H` runs psql on H (below); without
  either kit runs the `psql` on PATH, with the `PG*` variables of kit's environment. kit needs
  psql 9.6 or newer (versions such as `18beta1` count), and `timeout` in a container or on a
  host: it runs `psql --version` first, the way the query will run it, and exits 3 when psql,
  docker, ssh or `timeout` is missing or psql is older, naming what to install. A container
  docker cannot run in exits 1 with docker's message (`No such container: C`). `kit doctor`
  lists psql and docker. The database and the role go into psql's connection string quoted,
  so a name with spaces or quotes stays a name.
- **On a host** kit runs `ssh -o BatchMode=yes -T -- H 'sh -s'`, as `kit ssh read` does, so
  `H` is an alias from `~/.ssh/config` or `USER@HOST` and a key without a passphrase prompt
  logs in, and feeds sh its commands through stdin: `cd /`, then `exec` with
  `sudo -n -u U --` for `--os-user U`, `timeout ... SECONDS` and psql's words, each quoted once
  in single quotes, with stdin from `/dev/null`. The login shell only starts `sh -s`, so the SQL
  reaches psql as kit split it whatever quotes, `$(...)`, backticks or `;` it holds, and `cd /`
  keeps psql run as `U` from warning that it cannot enter the login's home. No password or
  other secret goes on any command line: psql connects with what the host gives the login
  user, or `U` through sudo, such as peer authentication over the local socket, `~/.pgpass` or
  the `PG*` variables of the login's environment.
- **`--os-user U` needs sudo for `timeout`.** sudo runs the `timeout`s as `U`, so they may
  signal psql, which runs as `U` too: a `timeout` run as the login could not, and sudo does
  not pass on signals from its own process group. So the host's sudoers must let the login
  user run `timeout` as `U` without a password, and since `timeout` runs any program, that
  amounts to running any command as `U`; a rule that allows only psql as `U` no longer works.
  sudo that wants a password fails at once (`-n`), and kit exits 1 with `H: sudo needs a
  password to run timeout and psql as U (sudo -n): let the login user run any command as U
  without one, as timeout needs, or leave out os_user`.
- **The first ssh login does kit's checks in one go.** sh prints the host's `getconf ARG_MAX`
  and the size of its environment, for the limit on psql's arguments below, then runs
  `psql --version`, bounded by 5 s at most, and, when that exits 0, the role's session
  (below), bounded by what is left of `--timeout` after it, each with its own `timeout`s. kit
  reads the answers from stdout, and what went wrong from the last line of that step's own
  stderr, which sh marks, the last MiB kept: an ssh that cannot connect or log in exits 1 with
  `H: ssh exited with 255: no connection or login: ` and ssh's last line; a missing psql,
  `timeout` or sudo exits 3 with `psql not found on H: ` (or `timeout`, `sudo`) and the host's
  message, in the query's run too; a role session that fails exits 1 with psql's error, such
  as `app: psql could not connect or read the role: psql: error: ... FATAL:  database "app"
  does not exist`; limits that are no numbers or leave no room exit 1 with
  `H: sh printed limits kit cannot use: ...`. kit times the login, until sh prints its limits,
  and kills ssh's process group, a ProxyCommand with it, only after both steps' `timeout`s had
  their time from then, plus 4 s. The query runs in a second login.
- **The role is the boundary.** The connection takes the role `pg_read_all_data` from its
  start (`options='-c role=pg_read_all_data'`), so it is the session's own role, which
  `RESET ROLE` returns to; `SET ROLE NONE` would give the connecting role back, so kit refuses
  `role`, `reset` and `discard` in the SQL (below). `pg_read_all_data` (PostgreSQL 14 and
  newer) may read every table, view and sequence and write none, and a superuser that takes it
  loses its superuser rights: rows that row-level security hides, settings only a superuser may
  read and other sessions' query texts in `pg_stat_activity` stay hidden. kit first asks, in a
  psql session of its own, whether the connecting role is a superuser and whether it can take
  `pg_read_all_data`:
  - it can (a superuser, or a member of the role, on PostgreSQL 14 or newer): the SQL runs as
    `pg_read_all_data`, and the summary says `read as pg_read_all_data`. A `$user` entry of
    `search_path` is replaced with the connecting role's name, quoted, so its own schema is
    found as before;
  - it cannot and is a superuser (PostgreSQL 13 and older): kit exits 2 with
    `the role is a superuser and the server has no pg_read_all_data for it to take: kit needs
    PostgreSQL 14 or newer, or a role that is not a superuser`;
  - it cannot and is no superuser: kit warns
    `kit: warning: postgres: the role cannot take pg_read_all_data, so the SQL runs with its own
    privileges`, and the role's privileges are the boundary.
- **psql does not read the SQL.** kit splits the SQL into statements at the `;` outside strings
  and comments and gives psql each one in a `-c` of its own, which psql sends to the server as
  one message without reading it: no statement can hold a psql command, and nothing in one
  changes how the server reads the rest of it. A statement may hold up to 128 KiB (Linux's
  limit for one argument), and all of psql's arguments, with about 150 bytes of kit's own for
  each statement, must fit the system's limit together with kit's environment
  (`getconf ARG_MAX`, often 2 MiB on Linux, 1 MiB on macOS), on a host the host's limit
  together with the environment its sh passes on: kit exits 2 on more, so run fewer or shorter
  statements at a time. The SQL shows in `ps` while psql runs, on a host too. psql runs with no
  `~/.psqlrc` and no password prompt (`-X -w`) and prints rows unaligned with tabs between the
  fields and no row count. The connection reads UTF-8, makes every transaction read-only by
  default, sets `statement_timeout` to `--timeout` and keeps `\` literal in plain strings.
- **One read-only transaction.** kit's own steps run after `BEGIN READ ONLY`, so a pooler that
  hands out a server per transaction keeps them on the server the statements run on: the
  `search_path` above, the check below, prepared, and a `SELECT` that sets a setting named for
  the run, which the SQL cannot know; the `SELECT` gives the transaction its snapshot, so
  `SET TRANSACTION READ WRITE` fails. An `INSERT`, `UPDATE`, `DELETE`, DDL, `nextval` or a
  function that writes fails with `ERROR:  cannot execute DELETE in a read-only transaction`.
  psql stops at the first error, its own ones such as a failed write of `COPY` output included,
  so the error is the last line and no further statement runs. kit's check runs before the
  first statement and after each, and stops psql unless the setting is still there, the
  transaction and the default for new ones are still read-only, `statement_timeout` is still
  `--timeout`, the role is still the one above and the client encoding and
  `standard_conforming_strings` are still kit's:
  - before the first statement, kit exits 1 with `the connection did not get the role and
    settings kit puts in its startup options, so no statement ran`, as through a pooler such
    as PgBouncer that drops them (`ignore_startup_parameters`): connect to PostgreSQL itself;
  - after a statement, kit exits 1 with `a statement left kit's read-only transaction, or
    changed the role or how the server reads SQL, so psql stopped after it`.

  A statement that left kit's transaction and then failed in the same message, which would
  take a split kit's lexer got wrong, ends with its error, and every transaction after it is
  read-only by default. A `ROLLBACK` comes last.
- Before psql starts, kit refuses with exit 2 what is most likely a mistake, a filter in front
  of the role and the read-only transaction:
  - anywhere in the SQL, in strings and comments too, so no difference between kit's reading
    and the server's can hide them: `role`, `reset`, `discard`, `authorization`,
    `session_authorization` and `set_config`, which could give the session its own role back;
    `standard_conforming_strings`, `backslash_quote`, `client_encoding` and `NAMES` after
    `SET`, `LOCAL` or `SESSION`, which change how the server reads SQL; `READ WRITE`; and
    `U&'...'` and `U&"..."`. A pair matches with whitespace and comments between its words;
  - outside strings and comments, read as PostgreSQL reads them (`'...'`, `E'...'` and the
    strings each continues into across a newline, `$tag$...$tag$`, `--` and nested `/* */`
    comments, `"..."` identifiers as the words they spell): a `\`, which psql would run as one
    of its commands at the start of a `-c`; a `/*` comment that does not end; a statement that
    starts with `BEGIN`, `START`, `COMMIT`, `ROLLBACK`, `END`, `ABORT`, `PREPARE TRANSACTION`,
    `DO`, `CALL`, `LOCK`, `ANALYZE`, `VACUUM`, `CLUSTER`, `REINDEX`, `CHECKPOINT` or `LOAD`; a
    `COPY` that writes anywhere but `TO STDOUT`; and, except in a `SHOW`, `commit`,
    `rollback`, `abort`, `savepoint`, `release`, `prepare`, `execute`, `END WORK`,
    `END TRANSACTION`, `SESSION CHARACTERISTICS`, the read-only and timeout settings, the
    functions that run SQL text (`query_to_xml` and its kin, `cursor_to_xml`, `ts_stat`,
    `ts_rewrite`, `connectby`, every `crosstab*`, `dblink*` and `pg_background*`) and those,
    named one by one, that signal backends, reload the configuration, rotate the log, switch
    or replay the WAL, manage replication slots and origins or backups, reset statistics, or
    write files.

  So `t.end`, `'front-end'`, `CASE ... END`, `name ~ '\d'`, `SHOW transaction_read_only` and
  `current_setting('default_transaction_read_only')` pass, while a column named `role` is
  refused.
- The output, stdout and stderr in order, goes to `--out F`, a new file, else
  `db/HOST-YYYYMMDD-HHMMSS[-N].log` on a host, `db/CONTAINER-…` in a container, `db/local-…`
  otherwise, in kit's output directory. kit prints all the lines when there are at most
  `--lines`, else the first half and the last half around a line naming the file, then a
  summary line named by the database, else the host, else the container:

```
$ kit db query --container kit-pg --user postgres --database postgres --sql 'SELECT current_user'
current_user
pg_read_all_data
postgres read as pg_read_all_data exit 0 after 0.1s: 2 lines, 30 B in $CLAUDE_JOB_DIR/tmp/kit/db/kit-pg-20261031-020141.log
$ kit db query --host sshbox --os-user postgres --database app --sql 'SELECT session_user, current_user'
session_user	current_user
postgres	pg_read_all_data
app read as pg_read_all_data exit 0 after 0.3s: 2 lines, 52 B in $CLAUDE_JOB_DIR/tmp/kit/db/sshbox-20261031-035556.log
$ kit db query --container kit-pg --user postgres --sql 'SET ROLE postgres'
kit: kit runs only reads: role could change the role or how the SQL is read; kit refuses it anywhere in the SQL, strings and comments too
```

- `--timeout` bounds each statement on the server and the whole run, kit's first two psql
  calls (`psql --version` and the role's session) included; each psql runs in a process group
  of its own, and at the end of `--timeout` or on Ctrl-C, SIGTERM or SIGHUP kit kills those two
  at once and prints `psql stopped after 60s, before the SQL ran` or exits with 128 + the
  signal. On a host the two run in one ssh login, whose process group kit kills at the stop
  above or at once on a signal, with the same message. The query's psql has a pidfile, as
  `kit run`'s program does; at the end of `--timeout`, or on Ctrl-C, SIGTERM or SIGHUP, kit
  sends it SIGINT, on which psql cancels the query on the server, a second SIGINT 0.5 s later, since psql lets one that comes between two
  statements pass and cancels the next statement on the second, SIGTERM 0.5 s after that and
  SIGKILL 2 s later. In a container two `timeout`s get the seconds left of `--timeout` when
  psql starts: they send psql SIGINT then, a second SIGINT 1 s later and SIGKILL 2 s after the
  first, and kit stops docker itself 4 s after the end of `--timeout`. Ctrl-C, SIGTERM or
  SIGHUP stop only docker: psql in the container runs on until `timeout` or the server's
  `statement_timeout` ends it. On a host the same two `timeout`s run after sudo, as `U`, so
  their signals reach psql; they get the seconds left of `--timeout` when kit starts the
  query's ssh, and their clock starts when sh runs them, after ssh logged in. The query's ssh
  has a pidfile, by which the next `kit db query` stops an ssh a killed kit left, by its pid,
  as `kit ssh read` does. kit kills ssh's process group, a ProxyCommand such as `nc` with it,
  as `kit ssh read` does, 4 s after the end of `--timeout` plus the time the first login took,
  so the `timeout`s on the host finish first, and at once on Ctrl-C, SIGTERM or SIGHUP; psql
  on the host runs on until `timeout` or the server's `statement_timeout` ends it.
- The exit code is 0 when psql exits 0, else 1 with `kit: postgres: psql exited with 1` (or
  `docker exited with 1`, or `psql on H exited with 1`) on stderr; on a host ssh's 255 exits 1
  with `ssh exited with 255: no connection or login to H`, and a psql, `timeout` or sudo gone
  since the first login exits 3, as there. A run that `timeout` stopped (GNU's exit 124), or
  that failed after `--timeout` seconds (busybox's `timeout`, in Alpine images, passes on
  psql's exit), prints `stopped after 60s` in the summary and exits 1. `--json` prints
  `database`, `user`, `container`, `host`, `os_user`, `role` (`pg_read_all_data` or null),
  `exit`, `timed_out`, `seconds`, `output`, `lines`, `bytes` and the `shown` lines.
