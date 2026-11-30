# kit commands

The specification of `kit` commands: this file holds what they share, and each command has its
own file below. Output, exit codes, the output directory and the lookup of the project root
follow the design rules in [AGENTS.md](../AGENTS.md). The counts in these files come from the
transcript study AGENTS.md describes.

| Command | Specification |
| --- | --- |
| `kit doctor`: what kit finds | [doctor.md](commands/doctor.md) |
| `kit skill`: the skill text for agents | [skill.md](commands/skill.md) |
| `kit shot`: screenshots | [shot.md](commands/shot.md) |
| `kit shot --steps`: scenarios | [steps.md](commands/steps.md) |
| `kit probe`: layout measurements | [probe.md](commands/probe.md) |
| `kit img`: image operations | [img.md](commands/img.md) |
| `kit gallery`: options to choose from | [gallery.md](commands/gallery.md) |
| `kit render`: assets from templates | [render.md](commands/render.md) |
| `kit film`: video from an HTML scene | [film.md](commands/film.md) |
| `kit pr`: Gitea pull requests | [pr.md](commands/pr.md) |
| `kit issue`: Gitea issues | [issue.md](commands/issue.md) |
| `kit task`: the task lifecycle | [task.md](commands/task.md) |
| `kit init`: a new project | [init.md](commands/init.md) |
| `kit dev`, `kit wait`, `kit port`, `kit slots`: local runs | [dev.md](commands/dev.md) |
| `kit site check`, `kit site status`: site checks | [site.md](commands/site.md) |
| `kit run`: builds and tests with their whole output | [run.md](commands/run.md) |
| `kit test`: test selection | [test.md](commands/test.md) |
| `kit test --detach`, `kit run --detach`, `kit wait --run`: background runs | [detach.md](commands/detach.md) |
| `kit sessions`: transcripts | [sessions.md](commands/sessions.md) |
| `kit sessions cmds`, `scripts`, `gaps`: counts | [sessions-counts.md](commands/sessions-counts.md) |
| `kit sessions cost`, `chains`: token usage | [sessions-cost.md](commands/sessions-cost.md) |
| `kit replace`: text in files | [replace.md](commands/replace.md) |
| `kit docs`: sections of a project's docs | [docs.md](commands/docs.md) |
| `kit code show`, `find`: line ranges of source files and the code at matches | [code.md](commands/code.md) |
| `kit json`: values of JSON and TOML | [json.md](commands/json.md) |
| `kit ssh run`, `read`, `put`, `diff`, `get`: servers | [ssh.md](commands/ssh.md) |
| `kit deploy`: releases on a host | [deploy.md](commands/deploy.md) |
| `kit db query`, `kit db scratch`: read-only SQL, throwaway PostgreSQL | [db.md](commands/db.md) |

## Common flags and files

- `--project DIR|NAME` finds the project from DIR instead of the current directory. A value
  that is no directory is a project name, a folder of `~/dev` or else of `~/Documents/Codex`:
  `--project toolkit` works from anywhere. A name found in neither exits 2 with the closest
  names. `kit sessions` also takes the name of a project with no folder: its `grep`, `cmds`, `scripts`, `gaps`, `cost` and `chains` read the transcripts of that
  project, else of the project around the current directory, and with `--all` (or outside any
  project) of every project. `--json` prints the results as JSON. Both go before or after the
  command, and for `kit run` before its program.
- `--field PATH` (repeatable, global like `--json`, which it implies) prints only what PATH
  picks from the command's JSON, as text, in place of a `--json | python3 -c` pass. PATH is
  dotted keys, `[N]` (`[-1]` the last element) and `[]` for every element, with an optional
  leading `.`; `"a.b"` names a key with `.` or `[` in it, and `.` alone is the whole value:
  `kit pr show 128 --field body`, `kit pr show --field head.sha`, `kit dev ls --field '[].url'`,
  `kit probe URL --field '[0].targets[].text'`. With one `--field` and no `[]` a string prints
  raw, so a body prints as Markdown; otherwise a string prints as a JSON string, so a line
  break cannot split a value. A number, bool, null, object or array prints as compact JSON.
  Each value takes a line, every element of a `[]` too; with more than one `--field` each line
  is `PATH: value`, in the order of the flags, and PATH is the concrete path
  (`stages[2].targets`) when any of them has `[]`, so a line names its element. After a `[]` an element the rest of the path
  does not fit, such as an object without the key, is skipped: `--field '[].detail'` prints
  the elements that have one. A malformed path exits 2 before the command runs. A path that
  reaches nothing in the JSON, a key the command leaves out when empty included, prints none of the fields, lets the command finish (`kit pr open --field number`
  still opens the PR, `kit deploy` still records its outcome) and then exits 1, naming where
  it stopped and what is there (`no key "nme" at checks[0]; keys: name, ok`;
  `no [3] at checks: 2 items`); a command that failed keeps its own error and exit code, and
  the field's message follows it. A command that succeeds without printing JSON exits 2. A
  path starting with `body` or `comments` makes `kit pr show` and `kit issue show` fetch them,
  as `--body` and `--comments` do, and `kit sessions … --host` narrows the other machine's
  JSON here, whatever it exited with.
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
  A usage error (exit 2), clap's or kit's, ends with `kit: see kit skill CMD`, the sheet of
  the command typed (`kit steps` points to `kit skill steps`), or `kit: see kit skill` when
  kit knows no such command. An error that says there is no project here, or about
  `--project` or a `kit.toml` that cannot be read or does not parse, has no pointer; an error
  about a setting or about stages keeps it. An unknown subcommand or argument clap suggests no
  similar name for, a panic and an error that can only be kit's own end with one more line, the
  command that files the call with `kit issue file --repo REPO --last ID`, when the machine
  settings name the repository of kit's bugs, `[reports] repo` ([issue.md](commands/issue.md)).
  When the reader of stdout goes away (`kit … | head`), kit ends quietly by SIGPIPE, as `grep`
  does: status 141 in the shell.
- `kit.toml` is TOML. A file that does not parse or has an unknown key stops every command with
  exit 2, except `kit doctor`, which reports it, `kit sessions`, which does not read it,
  `kit dev serve` and `kit skill`, which do not look for a project, and the other commands that
  never read it, which print a warning, so a stray broken `kit.toml` in a folder does not stop
  them:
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
      or an offset such as `+01:00`. A time without an offset, and a date alone at midnight,
      are local to the page's time zone. `Date.now()`, `new Date()` and `Intl.DateTimeFormat`
      without a date return that moment for good, while timers, `requestAnimationFrame` and
      `performance.now()` run on. The clock is Playwright 1.63's own script
      (`vendor/playwright-clock/`), installed in every document before its scripts. Workers
      and cross-site iframes keep the real clock. `kit site check` still reads the real
      response status. `--clock ISO` of `kit shot`, `kit probe` and `kit site check` overrides
      the key, `--clock=false` turns it off;
    - `timezone`, the page's time zone instead of the machine's, a name of the tz database
      such as `Europe/Berlin` or `UTC`, as Playwright's `timezoneId` sets it; `--timezone TZ`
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
      reloads and kit starts over in a fresh tab, up to three attempts, or a `--steps` stage
      opens in a fresh tab after the page stopped answering, the list runs again, unless an
      earlier tab already sent a request other than `GET`, `HEAD` or `OPTIONS`: kit sends
      such a request once and fails the capture instead.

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
    timezone = "Europe/Berlin"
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
  - `[db]`: the `container`, `host`, `os_user`, `database`, `user` and `sqlite` of
    `kit db query`, and `scratch_image`, the image of `kit db scratch start`;
  - `[site]`: the settings of `kit site check`: `forbidden`, the words it reports in visible
    text, `allow`, the phrases they may stand in, `exclude`, the selectors whose text it skips,
    `dashes`, whether it reports dashes, `widths`, the widths it checks, `indexable`,
    whether search engines may index the live site (by default `true`), `skip`, the browser
    checks it leaves out, `script`, a project's own check run in each page, and
    `[[site.expect]]`, the status and headers paths of the live site must answer;
  - `[task]`: the branch prefix, sparse patterns, bootstrap, worktrees directory and, in a
    repository without an origin, the base branch of `kit task`;
  - `[test.NAME]`: the stages of `kit test`;
  - `[docs]`: `paths`, the files and folders that hold the project's docs, `exclude`, the
    globs `kit docs` leaves out, `max_file` and `max_section`, the limits `kit docs check`
    holds them to, and `[[docs.rule]]`, the sections `kit docs for` ties to path globs;
  - `[slots]`: `locks`, the lock files of the project's own scripts that `kit slots` lists,
    relative to the project root; a glob such as `runtime/locks/*.lock` matches files, and
    skips `.git`, `node_modules` and `target` directories its wildcards would enter.
- Machine settings, what differs per machine rather than per project, live in
  `$XDG_CONFIG_HOME/kit/config.toml`, else `~/.config/kit/config.toml` (a relative
  `XDG_CONFIG_HOME` is ignored). The file is optional, TOML and as strict as `kit.toml`: an
  unknown key is an error. kit reads it when a command first needs it, so a broken file stops
  with exit 2 only the commands that need it, those that call tea; the others warn where they
  would read it and go on with the defaults. `kit doctor` prints its path and whether it was
  found, or why it could not be read, and exits 2 on a broken file. Keys, all unset by default:
  - `[gitea] login`: the tea login every `tea` call of kit names with `--login`; unset, kit
    passes no `--login` and tea uses its default login;
  - `[reports] repo`: `OWNER/REPO`, the Gitea repository where kit's own bugs are filed.
    Unset, kit names no tracker for them: a failed call prints no `kit issue file` line,
    `kit issue file` appends kit's build and host to no issue ([issue.md](commands/issue.md)),
    and `kit skill` leaves out where to file what a hatch covered;
  - `[init] launchers`: a file of project names, one per line, that `kit init` appends NAME to,
    absolute or `~/PATH` and not a folder, such as `~/.local/share/launcher/projects`;
  - `[init] remote`: the ssh alias of a dev server, such as `box`, where `kit init` clones the
    project into `~/dev/NAME`;
  - `[init] trust`: a shell command that makes Claude Code trust the new folder, run by `sh -c`
    on `remote` after the clone, or on this machine without `remote`, with `KIT_INIT_NAME` set
    to the project's name and `KIT_INIT_DIR` to its folder on the machine it runs on; it prints
    a line for each change and exits non-zero on a problem
    ([init.md](commands/init.md)).
- `--auth FILE` (also `--cookies` and `--storage-state`) on `kit shot`, `kit probe` and
  `kit site check` opens the pages signed in, in every mode (`--steps`, `--serve`, `--pages`,
  both sides of `--compare`), in both engines and in every browser tab of a call. kit tells
  three formats apart by content:
  - a JSON object of cookie names and values, as acme's `login_helper.py` writes it: host cookies
    of the target's host (the server's with `--serve`), sent to it at every port, path `/`,
    HttpOnly, and Secure on https and loopback (https alone under WebKit); kit never sets
    them on another host, even when a scenario opens one;
  - Playwright's storage state: `cookies` as given (domain, path, expires, httpOnly, secure,
    sameSite), set as Playwright's `addCookies` sets them, a domain with a leading dot for
    its subdomains too and one without it for that host alone, and the `localStorage` of
    `origins` (entries of one origin merge, a later item winning), set before the page's
    scripts, `[page] init` included, in the first top document of each origin a tab shows,
    after a redirect or a click to another origin too; a value the page renews or clears
    later, at a logout, stays as the page left it. A first document that cannot run the
    script, such as one a CSP sandbox keeps from storage, uses it up all the same;
  - a Netscape cookie file as `curl -c` or Python's `MozillaCookieJar` writes it,
    `#HttpOnly_` lines included; an expiry of 0 or none is a session cookie.

  Stored cookies and localStorage go only to the session hosts: the browsed hosts (the
  target, the servers of `--serve` and `--compare`, every page a steps file opens) and their
  site family: the hosts that are its parent (the host without its first label) or under
  that parent and have its registrable domain by the Public Suffix List kit carries. So
  `app.example.com` takes cookies of `example.com` and `api.example.com`, and `example.com`
  those of `www.example.com`, while `myapp.vercel.app`, `user.github.io` and
  `www.amazonaws.com` share nothing with `other.vercel.app`, `github.io` or
  `bucket.s3.amazonaws.com`. A name the list does not know falls under its last label, so
  `a.b.localhost` takes cookies of `b.localhost`, and `app.localhost` those of
  `x.app.localhost`. An IP address, `localhost`, a public suffix and a name with an empty
  label stand alone. Trailing dots are set aside to find the family, but the browser keeps
  `app.example.com.` apart from `app.example.com`, so a host joins only with the same
  trailing dots. A cookie goes in when its domain, without the leading dot, is in that set.
  A Domain cookie (one whose domain has a leading dot) of a parent domain of a session host
  goes in too when both have one registrable domain, as an SSO sets on `example.com` for
  `a.b.example.com`: kit keeps it because the browser sends it to the session host, and the
  browser then sends it to every host under that domain, as it would in a real session. A
  host-only cookie of a host above the family, as one of `example.com` for
  `a.b.example.com`, stays out, and so does a cookie of a public suffix. An origin's
  localStorage goes in when its host is in the set. kit leaves out the other stored cookies
  and localStorage origins with one warning that counts them.

  Each tab gets the cookies once, before its first page, so a cookie the site renews stays
  renewed in that tab. Within one call every new tab starts again from the file, so a site
  that rotates refresh tokens (each refresh replaces the token and revokes the old one) may
  sign the session out once the first tab refreshes it, and the later tabs fail; running
  them one at a time does not help. For such a site take a file whose access token is
  still valid, so that no tab needs to refresh. The cookies win over `[page] cookies` of the
  same name on the same host. Only the browser tabs get the session: `kit site check`'s
  HTTP requests go without it, so a link to `/logout` cannot end it, and `--live` checks
  production as crawlers see it, signed out; `--auth` without TARGET or `--serve` exits 2.
  Expired cookies are dropped with one warning that counts them. A malformed file exits 2
  naming its line (Netscape), an index such as `cookies[3]`, or "one of its keys", and so
  does a cookie the browser would refuse: a `__Secure-` or `__Http-` name without Secure,
  `__Http-` or `__Host-Http-` without HttpOnly, `__Host-` without Secure, the path `/` and
  a host-only domain. A target that is a file exits 2 too: a session needs an http or https
  page. Session files hold secrets: kit prints none of their values or cookie names, in
  text, `--json`, errors or warnings. A FILE inside a git repository that git does not
  ignore exits 2, and so does one kit cannot ask git about (a broken `.git`, dubious
  ownership, a name that is not UTF-8); without git it exits 3. kit asks git in the file's
  folder, across filesystems and without the variables of its environment that point git at
  a repository (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`…) or stop
  its search (`GIT_CEILING_DIRECTORIES`); `GIT_CONFIG_*` settings still apply. Only git's
  "not a git repository" lets a file through unasked. Keep it in `runtime/` or the job's tmp folder. A loopback
  origin's localStorage that no target or step opens goes to the one loopback target of the same
  host at another port, as a `--serve` run takes a free port; with several, kit leaves it
  out with a warning. A `save-auth` step of `kit shot --steps --save-auth` writes the
  storage state of a sign-in through a form (docs/commands/steps.md).
- `--http-auth FILE` on `kit shot`, `kit probe` and `kit site check` sends HTTP Basic Auth
  from a single `user:password` line in FILE (split on the first `:`, so passwords may hold
  `:`; one trailing `\n` or `\r\n` is stripped). FILE must be a regular file with mode `0600`
  or `0400` and, inside a git repository, ignored by git, under the same git check as
  `--auth`; an inline `user:password` value, wider permissions, an empty username, control
  characters, NUL bytes or extra lines exit 2 without echoing the credentials, and a file
  target exits 2. Credentials go as `Authorization: Basic …` in both Chromium and WebKit,
  including through `HTTPS_PROXY`, only to the target's exact origin and to an `http` to
  `https` upgrade of the same host and port: never to foreign third-party hosts, different
  ports, `https` to `http` downgrades, CORS `OPTIONS` preflights or proxy `407` challenges,
  and never replacing an `Authorization` header the page or a `route` step already sets.
  `--http-auth` works in every mode (`--steps`, `--serve`, `--pages`, `--compare`), combines
  with `--auth` and `--save-auth` (a saved session writes only cookies and localStorage,
  never basic-auth credentials), keeps read-only commands read-only, and never writes
  credentials to URLs, stdout, stderr, `--json` or the failure journal. On `kit site check`
  it applies to browser tabs, sitemap fetches and link, `og:image` and 404 HTTP requests on
  allowed origins, and exits 2 with `--live` alone (without TARGET or `--serve`).
- Content Security Policy `securitypolicyviolation` events are captured from document load
  start in both Chromium and WebKit. Enforced violations format as
  `csp violation: DIRECTIVE blocked BLOCKED` (followed by ` (SOURCE:LINE)` when known, with
  URL userinfo stripped) and report-only ones as `csp report-only: …`. `kit shot`,
  `kit shot --steps` and `kit probe` report both as warnings; `kit site check` counts
  enforced violations as problems (exit 1) and report-only ones as warnings.
- The browser commands share one Chromium per machine, one per executable, switches (the proxy
  among them) and rendering environment: `TZ`, `LANG`, `LANGUAGE`, `LC_*` and `FONTCONFIG_*`,
  which Chromium takes from the command that starts it, so a command with other values gets a
  Chromium of its own. On Linux Chromium also starts with `--font-render-hinting=none` so glyph
  advances keep subpixel precision matching macOS/iOS and WebKit instead of rounding to whole
  pixels; macOS keeps its default. Chromium gets no `TMPDIR`, which may lie in a job's directory that goes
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
- Each call kit makes to a page in Chromium or WebKit, such as a script, a capture or an input
  event, gets what is left of the deadline of the part of the visit that makes it: the load,
  the work after it (captures, checks, scripts), each `--timeout` long, or a step with its own
  limit; while kit sets up a fresh tab, before its page opens, 10 seconds. A call gets at least
  `--timeout`, and no less than 5 seconds, plus 1 second, so a page whose renderer hangs costs
  a command little more than its `--timeout`, or twice it when the hang comes after work that
  overran its deadline. A call that runs out fails: with `the call
  did not finish in Ns, though the page still answers` when the page answers a trivial script
  within 1 more second, and otherwise with `the page stopped answering: no answer in Ns`, which
  every later call to that tab repeats at once. After a call that ran out on a page that still
  answers, kit undoes what it may have left (keys and the mouse button let go, a touch lifted,
  request interception turned off). Each of those calls gets up to `--timeout`, and no less
  than 5 seconds, plus 1 second again, and 1 more second for the trivial script when it runs
  out; turning WebKit's interception back off gets a fixed 10 seconds, and taking back a
  script WebKit added to only some of its targets 2 seconds.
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
- Commands that use the browser take a browser slot per tab they run at once, a flock on
  `<state>/slots/browser-N.lock`, which bounds the tabs in the shared Chromium and WebKit at
  once. A command waits for its first slot, says so on stderr after a second and gives up
  after its `--timeout`, exiting with 1. `kit shot` and `kit probe` run up to `--jobs N` views
  at once (4 by default, 1 with `[page] setup`), each a target at one width, scheme and engine
  in a tab of its own: they take more slots only while they are free and no other command
  waits for its turn, run on those they got, start the next view as a tab frees up and let go
  of the slots the remaining views no longer need; `--jobs 1` is the old order. `kit film
  render --jobs N` waits for one slot per tab. There are `KIT_BROWSER_SLOTS` slots, by default
  half the cores and at least 2.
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
