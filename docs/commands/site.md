# kit site check — site checks

`kit site check [TARGET | --serve[=NAME]] [--live URL [--resolve HOST:IP] [--cacert FILE]
[--header 'Name: value']...] [--page PATH]... [--max-pages N] [--width W,...] [--engine chromium,webkit] [--reduced-motion] [--clock ISO] [--timezone TZ] [--locale TAG] [--auth FILE] [--timeout 30] [--jobs N]` opens every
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
engines given, as in `kit shot`: Chromium by default, both one after the other, Chromium
first, each page at every width. The pages are listed once. A problem or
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
place, as in `kit shot`: the one this worktree runs, or one kit starts and keeps warm for the
next call. `--live` checks a production site over HTTP as well, or alone. The pages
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
`--reduced-motion`, `--clock`, `--timezone`, `--locale`, `--auth` and `--http-auth`, network idle, fonts, a
fresh start when the dev server reloads the page). `--auth FILE`'s session, described in
"Common flags and files" of docs/commands.md, goes to the browser's tabs alone, never to
kit's HTTP requests or to `--live`. `--http-auth FILE`, also described there, sends Basic Auth
in browser tabs, sitemap fetches and link, `og:image` and 404 HTTP requests to the target
origin (and `http` to `https` upgrade of the same host and port), never to foreign hosts,
proxies or `--live` alone. The problems, one line each, after the page's path:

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
- `page error`, `console error` and `csp violation`: what the browser's `pageerror`, `console`
  and enforced `securitypolicyviolation` events give, except the failed load of a page whose
  status is already reported (report-only CSP events print as `csp report-only:` warnings
  rather than problems);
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
- the link, image and 404 requests send `--http-auth` (or TARGET's user name and password) to
  TARGET's origin and to the same host and port upgraded from http to https, never to another
  host or port and never from https down to http. They send `[page] cookies` where the browser would:
  to TARGET's host at any scheme and port, and, when TARGET is https or a loopback host
  (where the cookies are Secure), only to https or loopback URLs on it. `[page] setup` is not
  replayed for these requests, so a link that needs the login a setup step makes gets the
  answer a guest gets. `--auth`'s session never goes with them either, so a link to
  `/logout` cannot end it. Under `--auth` kit does not ask the made-up page, and a link on a
  session host (the browsed host, its site family, or a host a kept parent-domain cookie reaches,
  as "Common flags and files" of docs/commands.md defines them) is a problem only when it answers
  404, 410 or 5xx or fails
  to load: any other status, such as a 401 or a 403 a guest gets, goes into one note on the
  first page, with a count and no URLs: `3 links on session hosts asked without the
  session: only 404, 410, 5xx and failures count`. A site that answers guests 404 for its
  signed-in pages shows them as broken links. Links to other hosts are asked as before. A
  GET that
  answers 5xx or 429, or fails to connect or send other than
  by a timeout, is asked a second time, since a busy site fails some of 8 requests at once;
  after a 5xx or 429 kit waits for its `Retry-After` when that is 5 seconds or less, else 1
  second;
- `script: TEXT` and `script error: …`: what `[site] script` found, below;
- `WIDTH ERROR`: the visit at that width failed, and the page's other widths are skipped. The
  error says why: `URL did not load in Ns` when the page did not open within `--timeout`,
  `URL: the page stopped answering: no answer in Ns` or `opening URL: the page stopped
  answering: no answer in Ns` when the tab hung while it opened (the same with `the call did
  not finish in Ns, though the page still answers` when it was only slow),
  `opening URL: net::ERR_...`, `the page reloaded during each of 3 attempts`, or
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
after the checks, or whose call there did not finish though the page still answers, so that a
reload could not be ruled out) print as `warning:` lines and
leave the exit code alone. Problems on any page exit 1. `--json` prints an array with one
object per page: `url`, `status`, `problems`, `warnings`, when there are any `notes`, and
for a `[[site.expect]]` rule `rule: true` and, other than GET, its `method`; `status` is
left out when the page
did not load at its first width or the browser does not know it, as for `file://`; `timings`
holds, for each width that loaded, its `width`, `engine` and the milliseconds of `kit shot`'s
`timings`, where `capture` is the checks and `encode` is 0. `--timeout`
bounds the browser slot, each sitemap and each page load.

`--jobs N` checks up to N views (a page at a width) at once, each in a tab under a browser slot
of its own, as `kit shot` does: 4 by default, 1 with `[page] setup`, whose page may change what
another view sees. The output is that of `--jobs 1`, which checks them in order: the widths of a
page after its error are not loaded, or, when already under way, stopped with their tabs closed
and left out with any mistake of the run they met, and a mistake of the run at a width
`--jobs 1` reaches, such as a setting the browser refuses, starts no more views, stops those
under way and exits 2.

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

## kit site status — a status sweep over URLs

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
