//! `kit site check`: every page of a site, from `[page] pages` in kit.toml or the sitemap, at
//! several widths and checked the way the projects' smoke tests check them: the response, page
//! and console errors, sideways overflow, the text (dashes, forbidden words, identical blocks,
//! header links to missing anchors), accessibility by axe-core, the smoke checks (one h1, a
//! description, images, internal links, the Open Graph image, the 404 page) and the project's
//! own `[site] script`. `--live` checks a production site over HTTP, in `live.rs`. `kit site
//! status` sweeps URLs, in `status.rs`.

mod expect;
mod live;
mod status;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use flate2::read::MultiGzDecoder;
use reqwest::Method;
use reqwest::header::{
    ACCEPT_LANGUAGE, CONTENT_TYPE, COOKIE, HeaderMap, HeaderValue, LOCATION, RETRY_AFTER,
};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Ctx;
use crate::browser::{self, View};
use crate::output::{cut, is_usage, print_json, short, usage};
use crate::page::{self, Engine, Launch, Load, Setup, Stop, evaluate};
use crate::views::{self, Tabs, Timings, millis};
use crate::{dev, origin, probe, process, slot, tools};

/// The checks of one width: a function of `{forbidden, allow, exclude, dashes}` and
/// `probe::SRONLY` that returns `Checked`, or `{invalid}` for a setting it cannot use.
const CHECKS: &str = include_str!("site.js");

/// axe-core, run as an init script so it reaches the page's same-origin frames as well.
const AXE: &str = include_str!("../vendor/axe-core/axe.min.js");

/// axe's WCAG 2.2 A and AA rules outside `[role=img]` mockups and sandboxed frames, where axe
/// cannot run and its frame would hold the audit up, as appdock's `scripts/axe.mjs`. One line
/// per rule: the first element, how many more, and what is wrong with the first. A page that is
/// not HTML, such as a feed, has nothing to audit.
const AUDIT: &str = r#"(async () => {
  if (!['text/html', 'application/xhtml+xml'].includes(document.contentType)) return [];
  const { violations } = await axe.run(
    { exclude: ['[role="img"]', 'iframe[sandbox]'] },
    {
      runOnly: { type: 'tag', values: ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'] },
      resultTypes: ['violations'],
    },
  );
  return violations.map(({ id, help, nodes: [node, ...rest] }) => {
    const more = rest.length ? ` and ${rest.length} more` : '';
    const detail = (node.failureSummary ?? '').split('\n')[1]?.trim() || help;
    return `axe ${id}: ${node.target.flat().join(' ')}${more}: ${detail}`;
  });
})()"#;

/// Desktop and the two phone widths the projects' tests use.
const WIDTHS: [u32; 3] = [1440, 390, 360];

/// Whether an HTML page lacks `<meta name="viewport">`, so that a phone lays it out 980 pixels
/// wide and a page broken on phones looks fine.
const NO_VIEWPORT: &str = r#"['text/html', 'application/xhtml+xml'].includes(document.contentType)
  && !document.querySelector('meta[name="viewport" i]')"#;

/// The problem of a page without a viewport meta tag at phone widths.
const NO_VIEWPORT_LINE: &str =
    "viewport: no <meta name=\"viewport\">, so phones lay the page out 980 pixels wide";

/// The problems a page prints; `--json` has all of them.
const SHOWN: usize = 20;

/// Where kit looks for the pages without `[page] pages`: Astro writes the index only.
const SITEMAPS: [&str; 2] = ["/sitemap.xml", "/sitemap-index.xml"];

/// The most a sitemap may hold unpacked, the sitemap protocol's limit.
const SITEMAP_BYTES: u64 = 50 << 20;

/// The sitemap pages the browser checks by default: each costs a visit per width under one
/// browser slot.
pub(crate) const MAX_PAGES: usize = 100;

/// The most sitemaps of an index kit reads.
const MAX_SITEMAPS: usize = 1000;

/// The `site` group: a subcommand, or the hidden `--help-steps` that agents type on the group.
#[derive(clap::Args)]
pub struct Group {
    #[command(flatten)]
    help: crate::shot::HelpSteps,
    #[command(subcommand)]
    command: Option<Command>,
}

impl Group {
    /// Whether the call asks for the steps sheet: `kit site --help-steps` or `kit site check
    /// --help-steps`. The flag on the group in front of a subcommand is a usage error, since
    /// `site status` has no steps and no such flag, and `check` takes it after its name.
    pub fn wants_steps_help(&self) -> anyhow::Result<bool> {
        match &self.command {
            Some(Command::Status(_)) if self.help.help_steps => Err(crate::output::usage(
                "site status takes no --help-steps; the steps sheet is kit site check --help-steps",
            )),
            Some(Command::Check(_)) if self.help.help_steps => Err(crate::output::usage(
                "put --help-steps after check: kit site check --help-steps",
            )),
            Some(Command::Check(args)) => Ok(args.help.help_steps),
            Some(Command::Status(_)) => Ok(false),
            None => Ok(self.help.help_steps),
        }
    }
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// Check every page of a site: the response, errors, sideways overflow, the text,
    /// accessibility by axe, the h1, description, images, links, Open Graph image and 404 page;
    /// with --live, a production site over HTTP, alone or after TARGET.
    Check(Box<Args>),
    /// Each URL's final status after its redirects, the time, the certificate and the IP, 8
    /// URLs at a time; exit 1 when one did not load or answered outside --expect.
    Status(status::Args),
}

#[derive(clap::Args)]
#[command(mut_arg("resolve", |arg| arg.requires("live").help(
    "Reach --live's host directly at IP, the origin behind its CDN, such as \
     example.com:203.0.113.7, example.com:[2001:db8::7] or the bare IP; SNI, the certificate \
     and Host stay the host's. IP must be loopback or one NO_PROXY covers"
)))]
#[command(mut_arg("cacert", |arg| arg.requires("live").help(
    "A PEM file of CA certificates trusted beside the platform's for --live, such as a \
     Cloudflare Origin CA"
)))]
#[command(mut_arg("header", |arg| arg.requires("live").help(
    "A header sent to --live's host only, as 'Name: value'; repeat it for more"
)))]
pub struct Args {
    /// The site, such as localhost:4321 or https://example.com; optional with --live.
    #[arg(required_unless_present_any = ["live", "serve", "help_steps"], conflicts_with = "serve")]
    target: Option<String>,
    #[command(flatten)]
    help: crate::shot::HelpSteps,
    /// Check the project's dev server NAME of [dev.servers], web by default, in place of
    /// TARGET: the one this worktree runs, or one kit dev starts and kit stops after the run.
    #[arg(long, value_name = "NAME", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = dev::DEFAULT)]
    serve: Option<String>,
    /// A production site, such as https://example.com, to check over HTTP: redirects, TLS,
    /// robots.txt, the sitemap, noindex and Open Graph images.
    #[arg(long, value_name = "URL")]
    live: Option<String>,
    /// --live's origin mode.
    #[command(flatten)]
    origin: origin::Args,
    /// A page to check, a path or a URL on the site, in place of [page] pages and the sitemap;
    /// repeat it for more pages.
    #[arg(long, value_name = "PATH")]
    page: Vec<String>,
    /// The most pages of a sitemap to check, the first in its order [default: 100 in the
    /// browser, 1000 with --live]; not with --page or [page] pages, which are checked whole.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_pages: Option<u64>,
    /// Emulate prefers-reduced-motion: reduce in the browser. --reduced-motion=false turns off
    /// kit.toml's [page] reduced_motion.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    reduced_motion: Option<bool>,
    #[command(flatten)]
    time: page::clock::Time,
    #[command(flatten)]
    auth: page::auth::Flag,
    /// Viewport widths, comma-separated, a phone under 600 [default: [site] widths, else
    /// 1440,390,360].
    #[arg(long, value_delimiter = ',')]
    width: Vec<u32>,
    /// Browser engines, comma-separated or repeated: chromium, webkit or both, one after the
    /// other; with both a problem one engine alone found names it [default: chromium].
    #[arg(long, value_delimiter = ',', ignore_case = true)]
    engine: Vec<Engine>,
    /// Seconds to wait for a browser slot, a sitemap, and each page and its network idle.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Views (page × width) to check at once, each in a tab under a browser slot of its own; 1
    /// checks them in order [default: 4, or 1 with [page] setup].
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    jobs: Option<u64>,
}

/// `[site]` in kit.toml: the settings of `kit site check`; the pages are `[page] pages`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    /// Words the visible text must not hold, matched whole and in any case; one written
    /// `/…/flags` is a JavaScript regular expression.
    #[serde(default)]
    forbidden: Vec<String>,
    /// Phrases, matched whole and in any case, inside which a forbidden match is fine.
    #[serde(default)]
    allow: Vec<String>,
    /// CSS selectors whose text the dash, forbidden and duplicate checks leave out.
    #[serde(default)]
    exclude: Vec<String>,
    /// Whether search engines may index the live site; `false` until launch, when every page
    /// must say noindex.
    indexable: Option<bool>,
    /// Whether em and en dashes in the visible text are problems; `false` for sites that use
    /// them on purpose, in ranges and Russian punctuation.
    dashes: Option<bool>,
    /// The widths to check.
    #[serde(default, deserialize_with = "crate::shot::non_empty")]
    widths: Option<Vec<u32>>,
    /// `[[site.expect]]`: the status and headers paths of the live site must answer.
    #[serde(default)]
    expect: Vec<expect::Expect>,
    /// The browser checks to leave out.
    #[serde(default)]
    skip: Vec<Smoke>,
    /// The body of an async function of `kit` run in each page at each width, which returns
    /// the page's problems as strings.
    script: Option<String>,
}

/// A check `[site] skip` turns off, by the name it has there.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Smoke {
    H1,
    Description,
    Images,
    Links,
    #[serde(rename = "404")]
    NotFound,
    OgImage,
}

/// The page asked for to see the site's 404, with a random end.
const NO_SUCH_PAGE: &str = "/kit-no-such-page-";

/// Links, Open Graph images and the 404 page fetched at once.
const FETCHES: usize = 8;

/// The `[site] script` hatch at one view: its problems as `script: …` lines, nothing for null
/// or undefined, and `script error: …` when it throws.
fn hatch(body: &str, view: View) -> String {
    format!(
        "(async (kit) => {{\n{body}\n}})({}).then(
  (value) => (Array.isArray(value) ? value : [value])
    .filter((line) => line != null)
    .map(String)
    .filter((line) => line.trim())
    .map((line) => `script: ${{line}}`),
  (error) => [`script error: ${{error}}`],
)",
        view.kit()
    )
}

/// The script's answer: what it finds at one width, or exit 2 for `{invalid}`, a setting it
/// could not use.
fn checked(answer: serde_json::Value) -> Result<Checked, Stop> {
    if let Some(invalid) = answer.get("invalid").and_then(serde_json::Value::as_str) {
        return Err(Stop::Failed(usage(invalid.to_owned())));
    }
    serde_json::from_value(answer)
        .map_err(|error| Stop::Failed(anyhow!("unexpected script result: {error}")))
}

/// What the script finds at one width.
#[derive(Deserialize)]
struct Checked {
    /// 0 when the browser does not know it.
    status: u16,
    /// Where the page ended up after redirects, without the fragment.
    url: String,
    problems: Vec<String>,
    /// The same-origin links as [href, the link as a problem names it].
    links: Vec<(String, String)>,
    /// The Open Graph image, empty for none; None when not asked or not an HTML page.
    og: Option<String>,
    /// The origins of the page's canonical link and og:url, its production site.
    home: Vec<String>,
}

/// What a page's widths give to fetch after the browser run: each link with the first link
/// to it, the Open Graph image, the origins the page names as its production site, the URLs
/// it answered at with 2xx or an unknown status, which resolve, and where it ended up, after
/// a redirect to another origin too.
#[derive(Default)]
struct Found {
    links: Vec<(String, String)>,
    og: Option<String>,
    home: Vec<String>,
    loaded: Vec<String>,
    at: Option<Url>,
}

/// An init script that records the images whose current source failed to load, by the error
/// events that reach the window in the capture phase; a later load takes one off.
const FAILED_IMAGES: &str = r#"(() => {
  const failed = (globalThis[Symbol.for('kit.failed-images')] ??= new WeakSet());
  const image = (event) => event.target instanceof HTMLImageElement && event.target;
  addEventListener('error', (event) => image(event) && failed.add(event.target), true);
  addEventListener('load', (event) => image(event) && failed.delete(event.target), true);
})()"#;

/// One page and what its widths found, each problem and warning once.
#[derive(Serialize)]
struct Report {
    url: String,
    /// Whether the report is a `[[site.expect]]` rule's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rule: bool,
    /// The method of a `[[site.expect]]` rule other than GET.
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    problems: Vec<String>,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
    /// How long each width that loaded took in the browser, in each engine.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    timings: Vec<Took>,
}

impl Report {
    fn new(url: &str) -> Report {
        let (problems, warnings, notes, timings) = (vec![], vec![], vec![], vec![]);
        let (rule, method, status) = (false, None, None);
        Report { url: url.to_owned(), rule, method, status, problems, warnings, notes, timings }
    }
}

/// How long the browser took over a page at one width in one engine, in milliseconds;
/// `capture` is the checks and `encode` is 0.
#[derive(Clone, Copy, Serialize)]
struct Took {
    width: u32,
    engine: Engine,
    #[serde(flatten)]
    timings: Timings,
}

pub fn run(ctx: &Ctx, group: Group) -> Result<()> {
    let args = match group.command {
        Some(Command::Check(args)) => *args,
        Some(Command::Status(args)) => return status::run(ctx, args),
        // `--help-steps` alone ended in main, before the project lookup.
        None => return Err(usage("kit site needs a subcommand: check or status")),
    };
    let target = args.target.as_deref().map(site_url).transpose()?;
    let live = args.live.as_deref().map(|live| {
        let url = Url::parse(live).ok().filter(|url| url.scheme() == "https");
        url.ok_or_else(|| usage(format!("--live {live}: not an https:// URL")))
    });
    let live = live.transpose()?;
    let origin = live.as_ref().map(|live| args.origin.origin(live)).transpose()?;
    let browsed = target.is_some() || args.serve.is_some();
    if !args.width.is_empty() && !browsed {
        return Err(usage("--width goes with TARGET or --serve"));
    }
    if args.auth.auth.is_some() && !browsed {
        return Err(usage("--auth goes with TARGET or --serve: it signs in the browser's tabs"));
    }
    if args.auth.http_auth.is_some() && !browsed {
        return Err(usage(
            "--http-auth goes with TARGET or --serve: it signs in the browser's tabs and site requests",
        ));
    }
    let config = ctx.project.as_ref().map(|project| &project.config);
    let listed = config.map_or(&[][..], |config| config.page.pages.listed());
    // `--serve=NAME` takes the server's pages, else `[page] pages`.
    let project = ctx.project.as_ref();
    let (served_listed, served_from) = match (&args.serve, project) {
        (Some(name), Some(project)) => {
            let (pages, from) = dev::pages(project, name);
            (pages.listed(), from)
        }
        _ => (listed, "[page] pages".into()),
    };
    // Everything is checked before a server starts or a page loads.
    let locale = page::locale(ctx.project.as_ref(), &args.time)?;
    let sites: Vec<&Url> = target.iter().chain(&live).collect();
    let paths = page_paths(&args.page, &sites)?;
    if args.max_pages.is_some() && !paths.is_empty() {
        return Err(usage("--max-pages caps a sitemap's pages: these come from --page"));
    }
    // The note only when no site checked reads a sitemap: the server takes its own list with
    // --serve, TARGET and --live take `[page] pages`.
    let served_lists = args.serve.is_none() || !served_listed.is_empty();
    let others_list = (target.is_none() && live.is_none()) || !listed.is_empty();
    let any = args.serve.is_some() || target.is_some() || live.is_some();
    if args.max_pages.is_some() && any && served_lists && others_list {
        let from = if args.serve.is_some() { served_from.as_str() } else { "[page] pages" };
        eprintln!("kit: --max-pages left out: {from} lists the pages, all checked");
    }
    let target_pages = target.as_ref().map(|base| pages_on(base, &paths, listed)).transpose()?;
    let live_pages = live.as_ref().map(|live| pages_on(live, &paths, listed)).transpose()?;
    if let Some(name) = &args.serve {
        dev::served_project(ctx, name)?;
        // The server's paths start with a slash, as `--serve`'s targets do elsewhere.
        for (page, path) in args.page.iter().zip(&paths) {
            dev::stand_in(path)
                .map_err(|_| usage(format!("--page {page}: with --serve a path such as /a/")))?;
        }
        pages_on(&Url::parse(&dev::stand_in("/")?)?, &paths, served_listed)?;
    }
    let timeout = Duration::from_secs(args.timeout);
    let most = |default| args.max_pages.map_or(default, |most| most as usize);
    let mut browsing = browsed.then(|| Browsing::new(ctx, &args, timeout)).transpose()?;
    // A visit's error becomes a page's problem, so a cookie an engine refuses on the browsed
    // pages, and a session file kit refuses, exit 2 here, before a browser or server starts
    // or a sitemap is fetched. A sitemap's pages are moved onto the base; a served site is on
    // localhost, as the stand-in is. The session goes to the browsed site's host, the
    // server's once it starts; never to --live's, which is checked as crawlers see it.
    let mut auth = page::auth::read(&args.auth)?;
    let mut http_auth = page::auth::read_http_auth(&args.auth)?;
    if let Some(browsing) = &browsing {
        let browsed: Vec<String> = match &args.serve {
            Some(_) => vec![dev::stand_in("/")?],
            None => {
                target.iter().chain(target_pages.iter().flatten()).map(Url::to_string).collect()
            }
        };
        for &(engine, _) in &browsing.browsers {
            page::check_cookies(&browsing.setup, engine, browsed.iter().map(String::as_str))?;
        }
        if let Some(auth) = &mut auth {
            let engines: Vec<Engine> =
                browsing.browsers.iter().map(|(engine, _)| *engine).collect();
            auth.bind(browsed.first().map(String::as_str), &engines)?;
        }
        if let Some(http_auth) = &mut http_auth {
            http_auth.bind(browsed.first().map(String::as_str))?;
        }
        browsing.check_settings()?;
    }
    // Kept until the browser checks end, when a server kit started stops.
    let served = args.serve.as_deref().map(|name| dev::serve(ctx, name, "/")).transpose()?;
    let base = match &served {
        Some(served) => {
            let base = Url::parse(&served.url)?;
            let pages = pages_on(&base, &paths, served_listed)?;
            Some((base, pages))
        }
        None => target.zip(target_pages),
    };
    if let Some(browsing) = &mut browsing {
        if let Some(mut auth) = auth {
            let engines: Vec<Engine> =
                browsing.browsers.iter().map(|(engine, _)| *engine).collect();
            auth.bind(base.iter().map(|(base, _)| base.as_str()), &engines)?;
            browsing.setup.auth = Some(auth.ready());
        }
        if let Some(mut http_auth) = http_auth {
            http_auth.bind(base.iter().map(|(base, _)| base.as_str()))?;
            browsing.setup.http_auth = Some(http_auth.ready());
        }
    }
    let (mut groups, mut failure) = (Vec::new(), None);
    if let Some(((base, listed), browsing)) = base.zip(browsing) {
        let reports;
        (reports, failure) = browse(browsing, &base, listed, most(MAX_PAGES), live.as_ref())?;
        groups.push((base, reports));
    }
    drop(served);
    // An engine that failed ends the run after the reports, without the live checks.
    if failure.is_none()
        && let Some(((live, listed), origin)) = live.zip(live_pages).zip(origin)
    {
        // A signal caught while the server ran ends the run before and between live checks.
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let most = most(live::MAX_PAGES);
        let locale = locale.as_ref();
        let none = SiteConfig::default();
        let settings = config.map_or(&none, |config| &config.site);
        let reports = live::check(&live, &origin, &listed, settings, most, timeout, locale)?;
        groups.push((live, reports));
    }
    print(ctx.json, &groups)?;
    if let Some(error) = failure {
        return Err(error);
    }
    let reports = groups.iter().flat_map(|(_, reports)| reports);
    let failing = reports.clone().filter(|report| !report.problems.is_empty()).count();
    if failing > 0 {
        bail!("problems on {failing} of {} pages", reports.count());
    }
    Ok(())
}

/// TARGET as a URL: localhost:4321 gets http://.
pub(crate) fn site_url(target: &str) -> Result<Url> {
    let url = Url::parse(&page::target_url(target)?).ok();
    let url = url.filter(|url| matches!(url.scheme(), "http" | "https"));
    url.ok_or_else(|| usage(format!("{target}: not an http:// or https:// URL")))
}

/// The widths in their first order, each once.
fn distinct(mut widths: Vec<u32>) -> Vec<u32> {
    let mut seen = HashSet::new();
    widths.retain(|&width| seen.insert(width));
    widths
}

/// The `--page` values as paths: a URL on the origin of one of `sites` gives its path, query
/// and fragment, which go onto every site checked, as a sitemap's URLs do.
fn page_paths(given: &[String], sites: &[&Url]) -> Result<Vec<String>> {
    // A path stays on every site or on none, so any base checks it; a relative one, such as
    // `pricing` or `?x=1`, resolves against each site's URL later.
    let stand_in = Url::parse(&dev::stand_in("/")?)?;
    let path = |page: &String| {
        let url = Url::parse(page).ok();
        let url = url.filter(|url| sites.iter().any(|site| site.origin() == url.origin()));
        let path = url.as_ref().map_or(page.as_str(), |url| &url[url::Position::BeforePath..]);
        page::on_site(&stand_in, path).map(|_| path.to_owned()).ok_or_else(|| {
            let sites: Vec<String> =
                sites.iter().map(|site| site.origin().ascii_serialization()).collect();
            match sites.is_empty() {
                true => usage(format!("--page {page}: not a path such as /pricing/")),
                false => {
                    usage(format!("--page {page}: not a path or a URL on {}", sites.join(" or ")))
                }
            }
        })
    };
    given.iter().map(path).collect()
}

/// The pages of `paths` on `base`, each once, else `[page] pages` there; none leaves the
/// sitemap. The paths join to `base`, so a user name and password in it stay.
fn pages_on(base: &Url, paths: &[String], listed: &[String]) -> Result<Vec<Url>> {
    let mut urls = match paths.is_empty() {
        true => joined(base, listed)?,
        // page_paths has checked that each is a path, which stays on any site.
        false => paths.iter().map(|path| base.join(path)).collect::<Result<_, _>>()?,
    };
    let mut seen = HashSet::new();
    urls.retain(|url| seen.insert(url.clone()));
    Ok(urls)
}

/// What the browser checks need, made before a dev server starts: the widths, the engines with
/// their browsers in the order they run, the page setup and the check script.
struct Browsing {
    widths: Vec<u32>,
    browsers: Vec<(Engine, tools::Found)>,
    setup: Setup,
    script: String,
    timeout: Duration,
    skip: Vec<Smoke>,
    /// The body of `[site] script`.
    hatch: Option<String>,
    /// The views checked at once.
    jobs: usize,
}

impl Browsing {
    fn new(ctx: &Ctx, args: &Args, timeout: Duration) -> Result<Browsing> {
        let config = ctx.project.as_ref().map(|project| &project.config);
        let widths = Some(args.width.clone()).filter(|widths| !widths.is_empty());
        let widths = widths.or_else(|| config.and_then(|config| config.site.widths.clone()));
        let widths = distinct(widths.unwrap_or_else(|| WIDTHS.to_vec()));
        browser::check_sizes(&widths, 900)?;
        let site = config.map(|config| &config.site);
        let forbidden = site.map_or(&[][..], |site| &site.forbidden);
        let allow = site.map_or(&[][..], |site| &site.allow);
        let exclude = site.map_or(&[][..], |site| &site.exclude);
        // An empty word would match beside every punctuation mark; the page refuses a regular
        // expression that matches the empty string.
        if forbidden.iter().any(|word| word.trim().is_empty()) {
            return Err(usage("[site] forbidden: an empty word"));
        }
        if allow.iter().any(|phrase| phrase.trim().is_empty()) {
            return Err(usage("[site] allow: an empty phrase"));
        }
        let dashes = site.and_then(|site| site.dashes).unwrap_or(true);
        let skip = site.map_or(vec![], |site| site.skip.clone());
        let options = serde_json::json!({
            "forbidden": forbidden, "allow": allow, "exclude": exclude, "dashes": dashes,
            "skip": skip,
        });
        let script = format!("({CHECKS})({options}, {})", probe::SRONLY);
        let hatch = site.and_then(|site| site.script.clone());
        if hatch.as_ref().is_some_and(|body| body.trim().is_empty()) {
            return Err(usage("[site] script: empty"));
        }
        let setup = page::setup(ctx.project.as_ref(), args.reduced_motion, &args.time)?;
        let engines = page::engines(&args.engine);
        let phone = |width| View::new(width, 900, None, width < browser::PHONE, false);
        let views = widths.iter().map(|&width| phone(width)).collect();
        page::check(&engines, &page::Asks { views, ..Default::default() })?;
        let browsers = page::browsers(&engines)?;
        let jobs = views::jobs(args.jobs, &setup);
        Ok(Browsing { widths, browsers, setup, script, timeout, skip, hatch, jobs })
    }

    /// Runs the checks once on a blank page, before a server starts or a sitemap is fetched, so
    /// a pattern or selector the page cannot use exits 2 with nothing listening, and a browser
    /// that does not start ends the check with its error. Any other failure is a warning and
    /// leaves the settings to the pages. Each engine runs them, so a setting only one refuses,
    /// as a time zone, exits 2 as well.
    fn check_settings(&self) -> Result<()> {
        for (engine, found) in &self.browsers {
            self.check_in(*engine, found)?;
        }
        Ok(())
    }

    /// `check_settings` in one engine.
    fn check_in(&self, engine: Engine, found: &tools::Found) -> Result<()> {
        let probe = || -> Result<Result<Checked>> {
            let _slot = slot::browser(self.timeout)?;
            page::run(Launch::new(engine, found, self.timeout), async |browser| {
                let view = View::new(self.widths[0], 900, None, false, false);
                let deadline = Instant::now() + self.timeout;
                page::retry(browser, view, &self.setup, deadline, async |page| {
                    // The hatch is compiled, not run: a blank page has nothing it looks for.
                    if let Some(body) = &self.hatch {
                        let compiled =
                            format!("(() => {{ async (kit) => {{\n{body}\n}}; return true; }})()");
                        // A reload goes back to page::retry, which opens the page again.
                        match evaluate::<bool>(page, compiled).await {
                            Err(Stop::Failed(error)) => {
                                let error = format!("{error:#}");
                                let error = error.trim_start_matches("script failed: ");
                                return Err(Stop::Failed(match error.starts_with("SyntaxError") {
                                    true => usage(format!("[site] script: {error}")),
                                    false => anyhow!("[site] script: {error}"),
                                }));
                            }
                            Err(reloaded) => return Err(reloaded),
                            Ok(_) => {}
                        }
                    }
                    checked(evaluate(page, self.script.clone()).await?)
                })
                .await
            })
        };
        // A browser that does not start, or no slot, fails the pages too, so it ends the check
        // here, before a server starts.
        match probe()? {
            Err(error) if is_usage(&error) => Err(error),
            Err(error) => {
                let tag = page::engine_tag(&self.browsers, engine);
                eprintln!("kit: [site] settings not checked on a blank page{tag}: {error:#}");
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }
}

/// Every page of the site at `base` in the browser, at each width; `live` is the production
/// site of `--live`. An engine after the first that fails leaves the reports of those before
/// it, with its error to exit with once they print.
fn browse(
    browsing: Browsing,
    base: &Url,
    listed: Vec<Url>,
    most: usize,
    live: Option<&Url>,
) -> Result<(Vec<Report>, Option<anyhow::Error>)> {
    let Browsing { widths, browsers, setup, script, timeout, skip, hatch, jobs } = browsing;
    let (urls, notes) =
        pages(base, listed, most, timeout, setup.locale.as_ref(), setup.http_auth.as_deref())?;
    // The production site's origin of --live, beside those each page names.
    let live: Vec<String> =
        live.map(|live| live.origin().ascii_serialization()).into_iter().collect();
    // A page's load, built for each view that loads it, so that only the views under way hold
    // a copy of the axe source.
    let load = |url: &Url, audit: bool| {
        let mut load = Load {
            url: url.to_string(),
            wait_for: None,
            wait_js: None,
            settle: page::SETTLE,
            timeout,
            setup: setup.clone(),
        };
        load.setup.scripts.extend(audit.then(|| AXE.to_owned()));
        load.setup.scripts.push(FAILED_IMAGES.to_owned());
        load
    };
    // One engine's reports and what its pages give to fetch; axe audits when `audit`. The views,
    // each page at each width, run as many at once as `tabs` allows and fold in their order as
    // they finish, so the reports are those of one view after the other.
    let check = |launch: Launch<'_>, engine: Engine, audit: bool, tabs: &Tabs| {
        page::run(launch, async |browser| {
            let count = urls.len() * widths.len();
            // The first width at which each page failed, if any: its views of later widths load
            // nothing, and those under way stop.
            let failed: Vec<Cell<usize>> = urls.iter().map(|_| Cell::new(usize::MAX)).collect();
            let fold =
                RefCell::new(Fold { seen: (0..count).map(|_| None).collect(), ..<_>::default() });
            // Wakes the views that wait for the fold to reach their page's earlier phone widths.
            let folded = tokio::sync::Notify::new();
            let results = views::run(tabs, count, async |index, waited| {
                let (at, nth) = (index / widths.len(), index % widths.len());
                // A width after the page's error loads nothing, and the fold passes it by.
                if failed[at].get() < nth {
                    return Ok(());
                }
                // A view under way when an earlier width of its page fails, or when a mistake of
                // the run stops the fold, stops there and closes its tab; the fold drops what it
                // gives.
                let stop = async || {
                    page::when(&folded, || failed[at].get() < nth || fold.borrow().stopped).await
                };
                let seen = {
                    let width = widths[nth];
                    let phone = width < browser::PHONE;
                    let view = View::new(width, 900, None, phone, false);
                    let hatch = hatch.as_deref().map(|body| self::hatch(body, view));
                    let load = load(&urls[at], audit);
                    let visit = page::visit_until(browser, &load, view, stop, async |page| {
                        let started = Instant::now();
                        let checked = checked(evaluate(page, script.clone()).await?)?;
                        let overflow = probe::overflow(page).await?;
                        // A phone width asks about the viewport tag as one view after the other
                        // does: when none of the page's earlier phone widths was usable. It waits
                        // here, holding its tab, until the fold has passed them. A view waits only
                        // for views before it, which started before it and never wait for it, so
                        // the fold always moves on and the wait ends.
                        let (mut ask, mut waited, waiting) = (false, false, Instant::now());
                        if phone {
                            ask = loop {
                                let next = folded.notified();
                                if let Some(ask) = fold.borrow().asks(index, &widths) {
                                    break ask;
                                }
                                waited = true;
                                next.await;
                            };
                        }
                        // The checks keep the rest of their --timeout, as if they had not waited.
                        let wait = if waited { waiting.elapsed() } else { Duration::ZERO };
                        if waited {
                            let left = timeout.saturating_sub(started.elapsed() - wait);
                            page.bound(Instant::now() + left, timeout);
                        }
                        let no_viewport =
                            ask && evaluate::<bool>(page, NO_VIEWPORT.to_owned()).await?;
                        // A failed audit, such as the page's own axe-core already running, is one
                        // problem and keeps what the width found.
                        let axe: Vec<String> = match audit {
                            false => vec![],
                            true => match evaluate(page, AUDIT.to_owned()).await {
                                Err(Stop::Failed(error)) => vec![format!("{AXE_FAILED}{error:#}")],
                                axe => axe?,
                            },
                        };
                        let own: Vec<String> = match &hatch {
                            Some(hatch) => evaluate(page, hatch.clone()).await?,
                            None => vec![],
                        };
                        Ok((checked, overflow, no_viewport, axe, own, started.elapsed() - wait))
                    });
                    match visit.await {
                        Ok(visit) => {
                            let timings = Timings::new(waited, visit.timings);
                            let timings = Timings { capture: millis(visit.value.5), ..timings };
                            Seen::Loaded(Box::new(visit), Took { width, engine, timings })
                        }
                        Err(error) => {
                            if !is_usage(&error) {
                                failed[at].set(failed[at].get().min(nth));
                            }
                            Seen::Failed(error)
                        }
                    }
                };
                let drained = {
                    let mut fold = fold.borrow_mut();
                    // A view the fold already passed by, after its page's error, is dropped.
                    if index >= fold.next {
                        fold.seen[index] = Some(seen);
                    }
                    fold.drain(&urls, &widths, &live)
                };
                folded.notify_waiters();
                drained
            })
            .await;
            // A setting an engine refused, such as the time zone, is no problem of the page and
            // stops the check with exit 2.
            if let Some(error) = results.into_iter().find_map(Result::err) {
                return Err(error);
            }
            let Fold { reports, founds, .. } = fold.into_inner();
            anyhow::Ok((reports, founds))
        })
    };
    // The engines check every page one after the other under the same slots, Chromium first,
    // and axe audits in the first alone. One that fails, to start or with a mistake of the run,
    // ends the checks after what those before it found.
    let tabs = Tabs::take(jobs, timeout)?;
    let (mut runs, mut failure) = (Vec::new(), None);
    for (index, &(engine, ref found)) in browsers.iter().enumerate() {
        match check(Launch::new(engine, found, timeout), engine, index == 0, &tabs)
            .and_then(|run| run)
        {
            Ok(run) => runs.push((engine, run)),
            Err(error) if runs.is_empty() => return Err(error),
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    drop(tabs);
    let (mut reports, found) = merge(runs);
    fetched(base, &mut reports, found, &skip, &setup, timeout)?;
    if let Some(first) = reports.first_mut() {
        first.warnings.extend(notes);
    }
    Ok((reports, failure))
}

/// One engine's reports and what its pages give to fetch, one of each per page.
type Pages = (Vec<Report>, Vec<Found>);

/// What the checks of one width give: the script's findings, the overflow, whether a phone
/// width's HTML page lacks a viewport tag, the axe lines, the hatch's and how long they took.
type Checks = (Checked, Option<String>, bool, Vec<String>, Vec<String>, Duration);

/// One view, a page at a width, as it ended.
enum Seen {
    Loaded(Box<page::Visit<Checks>>, Took),
    /// The view's error, the page's or a mistake of the run.
    Failed(anyhow::Error),
}

/// The views of one engine's run folded in their order as they finish, into one report and
/// one `Found` per page.
#[derive(Default)]
struct Fold {
    /// The views that ended and wait for those before them.
    seen: Vec<Option<Seen>>,
    /// The first view not folded yet.
    next: usize,
    page: Option<Folding>,
    reports: Vec<Report>,
    founds: Vec<Found>,
    /// A mistake of the run ended it.
    stopped: bool,
}

impl Fold {
    /// Whether the phone width `index` asks about the viewport tag as one view after the other
    /// does, once the fold has passed the page's earlier phone widths; None until then. A view
    /// of a page that failed before it, or of a run that stopped, is dropped and asks nothing.
    fn asks(&self, index: usize, widths: &[u32]) -> Option<bool> {
        let start = index - index % widths.len();
        let last = widths[..index - start].iter().rposition(|&width| width < browser::PHONE);
        match last {
            _ if self.stopped || self.next > index => Some(false),
            Some(last) if self.next <= start + last => None,
            // The fold is inside the page or at its start, so a `page` past its start is its own.
            _ => Some(
                !(self.next > start && self.page.as_ref().is_some_and(|page| page.viewport_asked)),
            ),
        }
    }

    /// Folds the views that ended, in order, up to the first still under way; the widths after
    /// a page's error need none. A mistake of the run that one view after the other would have
    /// met ends the run with it.
    fn drain(&mut self, urls: &[Url], widths: &[u32], live: &[String]) -> Result<()> {
        while !self.stopped && self.next < self.seen.len() {
            let (at, nth) = (self.next / widths.len(), self.next % widths.len());
            let page = self.page.get_or_insert_with(|| Folding::new(&urls[at], live));
            // What ended of a width after the page's error is dropped.
            let seen = self.seen[self.next].take();
            if !page.ended {
                let Some(seen) = seen else { break };
                if let Err(error) = page.add(widths[nth], seen) {
                    self.stopped = true;
                    return Err(error);
                }
            }
            self.next += 1;
            if nth + 1 == widths.len()
                && let Some(page) = self.page.take()
            {
                let (report, found) = page.end();
                self.reports.push(report);
                self.founds.push(found);
            }
        }
        Ok(())
    }
}

/// One page's widths folded in their order.
struct Folding {
    url: String,
    report: Report,
    found: Found,
    /// Each axe line with the widths that found it, and the widths audited.
    axe: Vec<(String, Vec<u32>)>,
    audited: Vec<u32>,
    /// The viewport tag is asked about once, at the first usable phone width.
    viewport_asked: bool,
    /// A width failed: one view after the other loads none after it.
    ended: bool,
}

impl Folding {
    fn new(url: &Url, live: &[String]) -> Folding {
        Folding {
            url: url.to_string(),
            report: Report::new(bare(url).as_str()),
            found: Found { home: live.to_vec(), ..Found::default() },
            axe: Vec::new(),
            audited: Vec::new(),
            viewport_asked: false,
            ended: false,
        }
    }

    /// Adds what the page gave at `width`, the next of its widths, before any error of the
    /// page; a mistake of the run comes back as the error.
    fn add(&mut self, width: u32, seen: Seen) -> Result<()> {
        // One view after the other asks about the viewport tag here, and a failed question
        // fails the view.
        let ask_viewport = width < browser::PHONE && !self.viewport_asked;
        let (visit, took) = match seen {
            Seen::Loaded(visit, took) => (*visit, took),
            Seen::Failed(error) => return self.fail(width, error),
        };
        let (report, found, url) = (&mut self.report, &mut self.found, &self.url);
        report.timings.push(took);
        let (mut checked, overflow, no_viewport, axe, script, _) = visit.value;
        for (href, link) in checked.links.drain(..) {
            if !found.links.iter().any(|(known, _)| *known == href) {
                found.links.push((href, link));
            }
        }
        found.og = found.og.take().or(checked.og.take());
        if found.at.is_none() {
            found.at = Url::parse(&checked.url).ok();
        }
        for origin in checked.home.drain(..) {
            once(&mut found.home, origin);
        }
        // A page that answered 404 is no link that resolves; status 0 is unknown.
        if checked.status == 0 || (200..300).contains(&checked.status) {
            once(&mut found.loaded, report.url.clone());
            once(&mut found.loaded, checked.url.clone());
        }
        if report.status.is_none() && checked.status != 0 {
            report.status = Some(checked.status);
            if checked.status != 200 {
                report.problems.push(format!("status {}", checked.status));
            }
        }
        // A page that is missing or failing logs its own load as a console error too, with the
        // URL it ended up at after redirects.
        let own = [format!("({url})"), format!("({})", checked.url)];
        let failed = report.status.is_some_and(|status| status != 200);
        let errors = visit.errors.into_iter().filter(|error| {
            !failed
                || !error.starts_with("console error:")
                || !own.iter().any(|own| error.ends_with(own.as_str()))
        });
        let overflow = overflow.map(|line| format!("{width} {line}"));
        for problem in errors.chain(checked.problems).chain(overflow).chain(script) {
            once(&mut report.problems, problem);
        }
        for warning in visit.warnings {
            once(&mut report.warnings, warning);
        }
        // A missing or failing page, such as a bare 404, needs no viewport tag, and a later
        // phone width asks again; status 0 is unknown, as for file://.
        let usable = checked.status == 0 || (200..300).contains(&checked.status);
        self.viewport_asked |= ask_viewport && usable;
        if ask_viewport && no_viewport && usable {
            once(&mut report.problems, NO_VIEWPORT_LINE.to_owned());
        }
        if !axe.iter().any(|line| line.starts_with(AXE_FAILED)) {
            self.audited.push(width);
        }
        // One line per rule, with the first width's elements: the count of elements and the
        // first of them often differ between widths.
        for line in axe {
            match self.axe.iter_mut().find(|(found, _)| group(found) == group(&line)) {
                Some((_, at)) if at.last() != Some(&width) => at.push(width),
                Some(_) => {}
                None => self.axe.push((line, vec![width])),
            }
        }
        Ok(())
    }

    /// The page's error at `width`, which ends its widths, or a mistake of the run, such as a
    /// setting an engine refused, which comes back.
    fn fail(&mut self, width: u32, error: anyhow::Error) -> Result<()> {
        if is_usage(&error) {
            return Err(error);
        }
        self.report.problems.push(format!("{width} {error:#}"));
        self.ended = true;
        Ok(())
    }

    fn end(mut self) -> (Report, Found) {
        for (line, at) in self.axe {
            once(&mut self.report.problems, at_widths(line, &at, &self.audited));
        }
        (self.report, self.found)
    }
}

/// One report and one `Found` per page from the engines' runs, each in the pages' order. A
/// problem or warning every engine found prints as it is, one only some found once per engine
/// with its name (`390 webkit overflow …`, `webkit status 500`); axe audited in the first
/// engine alone, so its lines stay as they are.
fn merge(runs: Vec<(Engine, Pages)>) -> Pages {
    let mut runs = runs.into_iter();
    let Some((first, (mut reports, mut founds))) = runs.next() else {
        return (Vec::new(), Vec::new());
    };
    let others: Vec<_> = runs.collect();
    if others.is_empty() {
        return (reports, founds);
    }
    let tagged = |lists: Vec<(Engine, Vec<String>)>| {
        let mut lines = Vec::new();
        for (engine, list) in &lists {
            for line in list {
                let shared =
                    line.starts_with("axe ") || lists.iter().all(|(_, other)| other.contains(line));
                once(&mut lines, if shared { line.clone() } else { tag(line, *engine) });
            }
        }
        lines
    };
    for (index, report) in reports.iter_mut().enumerate() {
        let theirs = |of: fn(&Report) -> &Vec<String>| {
            others.iter().map(move |(engine, (reports, _))| (*engine, of(&reports[index]).clone()))
        };
        let problems = std::mem::take(&mut report.problems);
        report.problems =
            tagged([(first, problems)].into_iter().chain(theirs(|r| &r.problems)).collect());
        let warnings = std::mem::take(&mut report.warnings);
        report.warnings =
            tagged([(first, warnings)].into_iter().chain(theirs(|r| &r.warnings)).collect());
        for (_, (reports, _)) in &others {
            report.status = report.status.or(reports[index].status);
            report.timings.extend(&reports[index].timings);
        }
    }
    for (_, (_, theirs)) in others {
        for (found, other) in founds.iter_mut().zip(theirs) {
            for (href, link) in other.links {
                if !found.links.iter().any(|(known, _)| *known == href) {
                    found.links.push((href, link));
                }
            }
            found.og = found.og.take().or(other.og);
            for origin in other.home {
                once(&mut found.home, origin);
            }
            // A page resolves as a link only when every engine loaded it.
            found.loaded.retain(|url| other.loaded.contains(url));
            found.at = found.at.take().or(other.at);
        }
    }
    (reports, founds)
}

/// A problem line with `engine` after its width, else before it.
fn tag(line: &str, engine: Engine) -> String {
    match line.split_once(' ') {
        Some((width, rest)) if width.parse::<u32>().is_ok() => {
            format!("{width} {} {rest}", engine.name())
        }
        _ => format!("{} {line}", engine.name()),
    }
}

/// The start of the line of a failed audit.
const AXE_FAILED: &str = "axe failed: ";

/// What an axe line is grouped by across widths: its rule, `axe RULE`, or the whole line of a
/// failed audit, so a different failure prints too.
fn group(line: &str) -> &str {
    match line.starts_with(AXE_FAILED) {
        true => line,
        false => line.split_once(": ").map_or(line, |(rule, _)| rule),
    }
}

/// An axe line as it is when every audited width found its rule, else with the widths that did
/// after the rule: `axe target-size (390,360): …`.
fn at_widths(line: String, at: &[u32], audited: &[u32]) -> String {
    if at == audited {
        return line;
    }
    let at = at.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    match line.split_once(": ") {
        Some((rule, rest)) => format!("{rule} ({at}): {rest}"),
        None => format!("{line} ({at})"),
    }
}

/// What each request after the browser run asks.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Fetch {
    /// A link must resolve: HEAD, or GET when HEAD answers 4xx or 5xx.
    Link,
    /// An Open Graph image must load as an image.
    Image,
    /// A made-up page must answer 404.
    Missing,
}

/// The checks over HTTP once the browser is done, FETCHES requests at a time: each distinct
/// link the pages did not load, on the origin each page has, as a problem of each page that
/// has it; each Open Graph image; and a made-up page on `base`, whose report goes last. An
/// image on the page's production site (the origins of its canonical link, og:url and
/// --live), or on any origin when the page names none, moves onto the origin the page has, as
/// a sitemap's URLs do. `base`'s user name and password go to its origin and to the same host
/// and port upgraded from http to https; the `[page]` cookies go where the browser sends them,
/// and `--auth`'s session never goes. Under `--auth` the made-up page is not asked, and a link
/// on a session host (`Auth::bound`), asked as a guest, is a problem only for 404, 410, 5xx
/// or a failure; the first report gets a note that counts the ones with another status.
fn fetched(
    base: &Url,
    reports: &mut Vec<Report>,
    found: Vec<Found>,
    skip: &[Smoke],
    setup: &Setup,
    timeout: Duration,
) -> Result<()> {
    let loaded: HashSet<&str> =
        found.iter().flat_map(|found| found.loaded.iter().map(String::as_str)).collect();
    // Never another host, and never from https down to http.
    let credentialed = |url: &Url| {
        let upgraded = base.scheme() == "http" && url.scheme() == "https";
        let same = url.host() == base.host() && url.port() == base.port();
        url.origin() == base.origin() || (upgraded && same)
    };
    // The cookies were set for base's host, so the browser sends them there at any scheme and
    // port; set on an origin it trusts (https or loopback) they are Secure, sent only to one.
    let cookied = |url: &Url| {
        url.host() == base.host() && (!page::trusted_origin(base) || page::trusted_origin(url))
    };
    // A URL with base's user name and password where they may go.
    let on_site = |href: &str| {
        let mut url = Url::parse(href).ok()?;
        if credentialed(&url) {
            let _ = url.set_username(base.username());
            let _ = url.set_password(base.password());
        }
        Some(url)
    };
    // Each page's Open Graph image as it is fetched, or its problem when it cannot be.
    let images: Vec<Option<Result<Url, String>>> = found
        .iter()
        .map(|found| {
            let og = found.og.as_deref().filter(|og| !og.is_empty())?;
            let not_url = || format!("og:image {og}: not a URL");
            let Some(url) = on_site(og) else { return Some(Err(not_url())) };
            if !matches!(url.scheme(), "http" | "https") {
                return Some(Err(format!("og:image {}: not an http(s) URL", cut(og, 60))));
            }
            let site = found.at.as_ref().filter(|at| at.origin() != base.origin()).unwrap_or(base);
            let home = &found.home;
            let production = home.is_empty() || home.contains(&url.origin().ascii_serialization());
            Some(match production && url.origin() != site.origin() {
                true => {
                    moved(site, og).ok().and_then(|url| on_site(url.as_str())).ok_or_else(not_url)
                }
                false => Ok(url),
            })
        })
        .collect();
    let (mut jobs, mut seen) = (Vec::new(), HashSet::new());
    let mut add = |url: Url, fetch| {
        if seen.insert((url.clone(), fetch)) {
            jobs.push((url, fetch));
        }
    };
    for (found, image) in found.iter().zip(&images) {
        let links = found.links.iter().filter(|(href, _)| !loaded.contains(href.as_str()));
        for url in links.filter_map(|(href, _)| on_site(href)) {
            add(url, Fetch::Link);
        }
        if let Some(Ok(url)) = image {
            add(url.clone(), Fetch::Image);
        }
    }
    if !skip.contains(&Smoke::NotFound) && setup.auth.is_none() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let random = nanos.unwrap_or_default().subsec_nanos() ^ std::process::id();
        add(base.join(&format!("{NO_SUCH_PAGE}{random:08x}"))?, Fetch::Missing);
    }
    // `--auth`'s session never goes with these requests: a link to /logout would end it.
    let cookies = setup.cookies.iter().map(|(name, value)| format!("{name}={value}"));
    let cookies = cookies.collect::<Vec<_>>().join("; ");
    let cookies = (!cookies.is_empty()).then(|| HeaderValue::from_str(&cookies)).transpose()?;
    let client = http(timeout, setup.locale.as_ref())?
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let answers = parallel(&jobs, |(url, fetch)| {
        ask(&client, url, *fetch, setup.http_auth.as_deref(), |hop| {
            cookies.as_ref().filter(|_| cookied(hop))
        })
    });
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let answers: HashMap<&(Url, Fetch), _> = jobs.iter().zip(answers).collect();
    let answer = |url: &Url, fetch| answers.get(&(url.clone(), fetch)).cloned();
    // A path on base's origin, as the output prints pages; another origin's URL in full.
    let shown = |url: &Url| match url.origin() == base.origin() {
        true => url[url::Position::BeforePath..].to_owned(),
        false => bare(url).to_string(),
    };
    // Under --auth a session host's pages answer kit's guest requests as a guest: only a page
    // that is gone or failing counts.
    let session = |url: &Url| {
        let auth = setup.auth.as_ref();
        auth.is_some_and(|auth| url.host_str().is_some_and(|host| auth.session_host(host)))
    };
    let counted = |status: Option<u16>| {
        status.is_none_or(|status| matches!(status, 404 | 410) || status >= 500)
    };
    let mut guest = HashSet::new();
    for ((report, found), image) in reports.iter_mut().zip(&found).zip(&images) {
        for (href, link) in &found.links {
            let Some(url) = on_site(href).filter(|_| !loaded.contains(href.as_str())) else {
                continue;
            };
            let Some((status, Some(problem))) = answer(&url, Fetch::Link) else { continue };
            if session(&url) && !counted(status) {
                guest.insert(url);
                continue;
            }
            report.problems.push(format!("link: {link} -> {}: {problem}", shown(&url)));
        }
        match image {
            None if found.og.as_deref() == Some("") => {
                report.problems.push("og:image: none".into())
            }
            None => {}
            Some(Err(problem)) => report.problems.push(problem.clone()),
            Some(Ok(url)) => {
                if let Some((_, Some(problem))) = answer(url, Fetch::Image) {
                    report.problems.push(format!("og:image {}: {problem}", shown(url)));
                }
            }
        }
    }
    if let (false, Some(first)) = (guest.is_empty(), reports.first_mut()) {
        let (count, s) = (guest.len(), if guest.len() == 1 { "" } else { "s" });
        let why = "only 404, 410, 5xx and failures count";
        first
            .notes
            .push(format!("{count} link{s} on session hosts asked without the session: {why}"));
    }
    if let Some((url, _)) = jobs.iter().find(|(_, fetch)| *fetch == Fetch::Missing) {
        let mut report = Report::new(bare(url).as_str());
        if let Some((status, problem)) = answer(url, Fetch::Missing) {
            report.status = status;
            report.problems.extend(problem);
        }
        reports.push(report);
    }
    Ok(())
}

/// Maximum redirects followed hop-by-hop by `send_following`, matching reqwest's default limit.
const MAX_REDIRECTS: usize = 10;

/// Failure from `send_following`, keeping retryable transport errors distinct from redirect errors.
enum SendError {
    Reqwest(reqwest::Error),
    Redirect(&'static str),
}

impl SendError {
    fn transient(&self) -> bool {
        match self {
            Self::Reqwest(error) => {
                (error.is_connect() || error.is_request()) && !error.is_timeout()
            }
            Self::Redirect(_) => false,
        }
    }
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reqwest(error) => write!(f, "{error}"),
            Self::Redirect(why) => f.write_str(why),
        }
    }
}

impl std::fmt::Debug for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Reqwest(error) => Some(error),
            Self::Redirect(_) => None,
        }
    }
}

/// Builds one HTTP hop for `url`, attaching `--http-auth` Basic Auth only when
/// `http_auth.allows_url(url)` holds (stripping URL userinfo when `--http-auth` is active) and
/// attaching cookies only when `cookies_for(url)` permits them for that hop.
fn request_for<'a>(
    client: &reqwest::blocking::Client,
    method: Method,
    url: &Url,
    http_auth: Option<&page::auth::HttpAuth>,
    cookies_for: impl Fn(&Url) -> Option<&'a HeaderValue>,
) -> reqwest::blocking::RequestBuilder {
    let mut target = url.clone();
    if http_auth.is_some() {
        let _ = target.set_username("");
        let _ = target.set_password(None);
    }
    let mut request = client.request(method, target);
    if let Some(cookies) = cookies_for(url) {
        request = request.header(COOKIE, cookies.clone());
    }
    if let Some(auth) = http_auth.filter(|auth| auth.allows_url(url)) {
        request = request.basic_auth(auth.username(), Some(auth.password()));
    }
    request
}

/// Sends `method` to `url` with a no-redirect `client` and follows up to `MAX_REDIRECTS`
/// redirects (301/302/303/307/308) hop-by-hop, re-evaluating `http_auth.allows_url` and
/// `cookies_for` on every hop so allowed `http -> https` upgrades attach Basic Auth while foreign
/// hosts, different ports, and `https -> http` downgrades never receive credentials.
fn send_following<'a>(
    client: &reqwest::blocking::Client,
    method: Method,
    url: &Url,
    http_auth: Option<&page::auth::HttpAuth>,
    cookies_for: impl Fn(&Url) -> Option<&'a HeaderValue>,
) -> std::result::Result<reqwest::blocking::Response, SendError> {
    let mut current = url.clone();
    for hop in 0..=MAX_REDIRECTS {
        // reqwest's errors name the URL with its password.
        let response = request_for(client, method.clone(), &current, http_auth, &cookies_for)
            .send()
            .map_err(|error| SendError::Reqwest(error.without_url()))?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        let Some(location) = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|loc| !loc.is_empty())
        else {
            return Ok(response);
        };
        if hop == MAX_REDIRECTS {
            return Err(SendError::Redirect("too many redirects"));
        }
        let mut next =
            current.join(location).map_err(|_| SendError::Redirect("invalid redirect location"))?;
        if !matches!(next.scheme(), "http" | "https") {
            return Err(SendError::Redirect("redirect to non-http(s) URL"));
        }
        next.set_fragment(None);
        current = next;
    }
    Err(SendError::Redirect("too many redirects"))
}

/// The status of a request after redirects, when it answered, and what is wrong with it.
/// `cookies_for` returns the Cookie header for each hop URL when the browser would send one.
fn ask<'a>(
    client: &reqwest::blocking::Client,
    url: &Url,
    fetch: Fetch,
    http_auth: Option<&page::auth::HttpAuth>,
    cookies_for: impl Fn(&Url) -> Option<&'a HeaderValue>,
) -> (Option<u16>, Option<String>) {
    let send = |method| send_following(client, method, url, http_auth, &cookies_for);
    // A busy site, such as astro.build's on-demand pages 8 at a time, answers some with a
    // passing 500 or 429 or drops a connection, so GET asks once more after a server error, a
    // 429 (after its Retry-After of up to 5 seconds, else 1) or a transient failure; a request
    // that timed out has had its time.
    let get = || match send(Method::GET) {
        Ok(response) if response.status().is_server_error() || response.status() == 429 => {
            let after = response.headers().get(RETRY_AFTER).and_then(|value| value.to_str().ok());
            let after = after.and_then(|after| after.trim().parse::<u64>().ok());
            std::thread::sleep(Duration::from_secs(after.filter(|&after| after <= 5).unwrap_or(1)));
            send(Method::GET)
        }
        Err(error) if error.transient() => send(Method::GET),
        response => response,
    };
    // Some servers refuse HEAD, answer it wrongly or hang on it, so GET follows a HEAD that
    // failed or answered 4xx or 5xx, and its answer counts.
    let response = match fetch {
        Fetch::Link => match send(Method::HEAD) {
            Ok(response)
                if response.status().is_success() || response.status().is_redirection() =>
            {
                Ok(response)
            }
            _ => get(),
        },
        Fetch::Image | Fetch::Missing => get(),
    };
    let response = match response {
        Ok(response) => response,
        Err(error) => return (None, Some(format!("did not load: {:#}", anyhow!(error)))),
    };
    let status = response.status().as_u16();
    let problem = match fetch {
        Fetch::Missing => (status != 404).then(|| format!("status {status}, not 404")),
        Fetch::Image => image_problem(&response),
        Fetch::Link => (!response.status().is_success()).then(|| format!("status {status}")),
    };
    (Some(status), problem)
}

/// What is wrong with the answer for an Open Graph image, if anything: it should load with an
/// `image/*` type.
fn image_problem(response: &reqwest::blocking::Response) -> Option<String> {
    if !response.status().is_success() {
        return Some(format!("status {}", response.status().as_u16()));
    }
    let kind = response.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok());
    match kind.unwrap_or("no type") {
        kind if kind.starts_with("image/") => None,
        kind => Some(format!("{kind}, not an image")),
    }
}

/// `work` on each item, FETCHES at a time, the answers in the items' order; a caught signal
/// leaves the rest unasked, with R's default.
fn parallel<T: Sync, R: Send + Default>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let worker = || {
            let mut done = Vec::new();
            while process::interrupted() == 0 {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(item) = items.get(at) else { break };
                done.push((at, work(item)));
            }
            done
        };
        let workers: Vec<_> = (0..FETCHES.min(items.len())).map(|_| scope.spawn(worker)).collect();
        let joined = workers.into_iter().map(|worker| worker.join());
        joined
            .flat_map(|done| done.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    });
    let mut answers: Vec<R> = (0..items.len()).map(|_| R::default()).collect();
    for (at, answer) in done {
        answers[at] = answer;
    }
    answers
}

fn once(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// The pages to check: `[page] pages`, else the first `most` of the sitemap's pages moved onto
/// `base`, else `base` alone; and the warnings of what the caps left out, printed on stderr
/// too.
fn pages(
    base: &Url,
    listed: Vec<Url>,
    most: usize,
    timeout: Duration,
    locale: Option<&page::Locale>,
    http_auth: Option<&page::auth::HttpAuth>,
) -> Result<(Vec<Url>, Vec<String>)> {
    if !listed.is_empty() {
        return Ok((listed, vec![]));
    }
    if let Some(found) = sitemap(base, most, timeout, locale, http_auth)? {
        return Ok(found);
    }
    let sitemap = bare(&base.join(SITEMAPS[0])?);
    eprintln!("kit: no sitemap at {sitemap}: checking {} alone", bare(base));
    Ok((vec![base.clone()], vec![]))
}

/// The first `most` of the pages of the sitemap of `base`, moved onto it, and the warnings of
/// what the caps left out, printed on stderr too; `None` when the site has no sitemap.
pub(crate) fn sitemap(
    base: &Url,
    most: usize,
    timeout: Duration,
    locale: Option<&page::Locale>,
    http_auth: Option<&page::auth::HttpAuth>,
) -> Result<Option<(Vec<Url>, Vec<String>)>> {
    let client = http(timeout, locale)?.redirect(reqwest::redirect::Policy::none()).build()?;
    let fetch = |url: &Url| -> Result<Option<String>> {
        let response = send_following(&client, Method::GET, url, http_auth, |_| None)
            .with_context(|| format!("fetching {}", bare(url)))?;
        if !response.status().is_success() {
            return Ok(None);
        }
        Ok(Some(sitemap_text(response).with_context(|| bare(url).to_string())?))
    };
    for path in SITEMAPS {
        let sitemap = base.join(path)?;
        let Some(xml) = fetch(&sitemap)? else { continue };
        // A site that answers every path with its HTML page has no sitemap there.
        if !xml.contains("<urlset") && !xml.contains("<sitemapindex") {
            continue;
        }
        let (mut urls, mut seen, mut notes, mut early) = (vec![], HashSet::new(), vec![], false);
        let mut add = |locs: Vec<String>| -> Result<usize> {
            for loc in locs {
                let url = moved(base, &loc)?;
                if seen.insert(url.clone()) {
                    urls.push(url);
                }
            }
            Ok(seen.len())
        };
        // An index lists sitemaps, which list the pages; reading stops once `most` are in.
        if xml.contains("<sitemapindex") {
            let found = locs(&xml);
            notes.extend(sitemaps_cut(&bare(&sitemap), found.len()));
            let (mut found, mut gathered) = (found.into_iter().take(MAX_SITEMAPS), 0);
            for loc in found.by_ref() {
                let url = moved(base, &loc)?;
                let xml =
                    fetch(&url)?.ok_or_else(|| anyhow!("{}: no sitemap there", bare(&url)))?;
                if !xml.contains("<urlset") {
                    bail!("{}: not a sitemap", bare(&url));
                }
                gathered = add(locs(&xml))?;
                if gathered >= most {
                    break;
                }
            }
            early = gathered >= most && found.next().is_some();
        } else {
            add(locs(&xml))?;
        }
        if urls.is_empty() {
            bail!("{} lists no pages", bare(&sitemap));
        }
        notes.extend(capped(&mut urls, most, early, &bare(base)));
        for note in &notes {
            eprintln!("kit: {note}");
        }
        return Ok(Some((urls, notes)));
    }
    Ok(None)
}

/// The warning when an index lists more sitemaps than kit reads.
fn sitemaps_cut(index: &Url, listed: usize) -> Option<String> {
    (listed > MAX_SITEMAPS)
        .then(|| format!("{index} lists {listed} sitemaps: reading the first {MAX_SITEMAPS}"))
}

/// Keeps the first `most` of the pages of the sitemap of `site`, and returns the warning when it
/// lists more, or `early`, when its index was read only until `most` were in, at least as many.
fn capped(urls: &mut Vec<Url>, most: usize, early: bool, site: &Url) -> Option<String> {
    if urls.len() <= most && !early {
        return None;
    }
    let least = if early { "at least " } else { "" };
    let warning = format!(
        "the sitemap of {site} lists {least}{} pages: checking the first {most}; --max-pages \
         raises it",
        urls.len()
    );
    urls.truncate(most);
    Some(warning)
}

/// Up to `limit` bytes of `reader`, and whether it holds more, which is left unread.
fn read(reader: impl Read, limit: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut body = Vec::new();
    reader.take(limit + 1).read_to_end(&mut body)?;
    let over = body.len() as u64 > limit;
    body.truncate(limit as usize);
    Ok((body, over))
}

/// The body of a response, `limit` bytes at most: a larger one fails `over N MB` without being
/// read further.
fn body(response: impl Read, limit: u64) -> Result<Vec<u8>> {
    let (body, over) = read(response, limit).context("reading the body")?;
    if over {
        bail!("over {} MB", limit >> 20);
    }
    Ok(body)
}

/// A sitemap's text, unpacked when it is a gzip file, such as sitemap-1.xml.gz, and
/// SITEMAP_BYTES at most either way, so a gzip bomb stops there.
fn sitemap_text(response: impl Read) -> Result<String> {
    let mut body = body(response, SITEMAP_BYTES)?;
    if body.starts_with(&[0x1f, 0x8b]) {
        let unpacked = read(MultiGzDecoder::new(&body[..]), SITEMAP_BYTES);
        let (unpacked, over) = unpacked.map_err(|error| anyhow!("not valid gzip: {error}"))?;
        if over {
            bail!("over {} MB unpacked", SITEMAP_BYTES >> 20);
        }
        body = unpacked;
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// `url` without a user name and password, which stay out of the output.
pub(crate) fn bare(url: &Url) -> Url {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url
}

/// `[page] pages` on `base`.
fn joined(base: &Url, listed: &[String]) -> Result<Vec<Url>> {
    let join = |path: &String| {
        base.join(path).map_err(|_| usage(format!("[page] pages: {path} is not a path")))
    };
    listed.iter().map(join).collect()
}

/// An HTTP client with ring, a smaller build than reqwest's default provider, aws-lc. reqwest
/// takes the proxy from the proxy variables and leaves out the hosts in NO_PROXY. It names
/// itself as crawlers do: sites such as wikipedia.org answer 403 to a request without a
/// User-Agent. With a locale it sends the Accept-Language the browser's pages send.
fn http(
    timeout: Duration,
    locale: Option<&page::Locale>,
) -> Result<reqwest::blocking::ClientBuilder> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent = concat!("Mozilla/5.0 (compatible; kit/", env!("CARGO_PKG_VERSION"), ")");
    let mut headers = HeaderMap::new();
    if let Some(locale) = locale {
        headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_str(&locale.tag)?);
    }
    Ok(reqwest::blocking::Client::builder()
        .timeout(timeout)
        .user_agent(agent)
        .default_headers(headers))
}

/// The `<loc>` values of a sitemap.
fn locs(xml: &str) -> Vec<String> {
    let values = xml.split("<loc>").skip(1).filter_map(|part| part.split_once("</loc>"));
    values
        .map(|(loc, _)| {
            let loc = loc.trim();
            let data = loc.strip_prefix("<![CDATA[").and_then(|data| data.strip_suffix("]]>"));
            data.unwrap_or(loc).replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
        })
        .collect()
}

/// A sitemap URL, which names the production host, with the path and query on `base` instead.
fn moved(base: &Url, loc: &str) -> Result<Url> {
    let loc = Url::parse(loc).map_err(|_| anyhow!("{loc}: not a URL in the sitemap"))?;
    let mut url = base.join(loc.path())?;
    url.set_query(loc.query());
    Ok(url)
}

/// Each page's problems, the first SHOWN of them, and its warnings, with paths on the site the
/// page belongs to; or JSON, one array of all pages.
fn print(json: bool, groups: &[(Url, Vec<Report>)]) -> Result<()> {
    if json {
        return print_json(&groups.iter().flat_map(|(_, reports)| reports).collect::<Vec<_>>());
    }
    for (base, report) in
        groups.iter().flat_map(|(base, reports)| reports.iter().map(move |report| (base, report)))
    {
        // Paths are shorter than URLs; a page on another host keeps its URL.
        let page = report.url.strip_prefix(base.origin().ascii_serialization().as_str());
        let page = page.filter(|path| path.starts_with('/')).unwrap_or(&report.url);
        let page = match &report.method {
            Some(method) => format!("{method} {page}"),
            None => page.to_owned(),
        };
        for problem in report.problems.iter().take(SHOWN) {
            println!("{page} {}", short(problem));
        }
        if report.problems.len() > SHOWN {
            println!("{page} and {} more problems", report.problems.len() - SHOWN);
        }
        if report.problems.is_empty() {
            println!("{page} no problems");
        }
        for warning in &report.warnings {
            println!("{page} warning: {}", short(warning));
        }
        for note in &report.notes {
            println!("{page} note: {note}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use reqwest::Method;
    use reqwest::header::{AUTHORIZATION, HeaderValue};
    use url::Url;

    use super::{Fetch, ask, http, request_for, sitemap};
    use crate::page::auth::{Flag, HttpAuth, read_http_auth};

    const SECRET: &str = "s3cr3t:pass";

    #[derive(Clone, Debug)]
    struct Seen {
        method: String,
        path: String,
        auth: Option<String>,
        cookie: Option<String>,
    }

    struct LocalServer {
        port: u16,
        seen: Arc<Mutex<Vec<Seen>>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl LocalServer {
        fn start(
            handler: impl Fn(&Seen) -> (u16, Vec<(String, String)>, String) + Send + Sync + 'static,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let seen_bg = seen.clone();
            let stop_bg = stop.clone();
            let thread = std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    if stop_bg.load(Ordering::Relaxed) {
                        break;
                    }
                    let Ok(mut reader) = stream.try_clone().map(BufReader::new) else { continue };
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_owned();
                    let path = parts.next().unwrap_or_default().to_owned();
                    let (mut auth, mut cookie) = (None, None);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((name, value)) = trimmed.split_once(':') {
                            if name.eq_ignore_ascii_case("authorization") {
                                auth = Some(value.trim().to_owned());
                            } else if name.eq_ignore_ascii_case("cookie") {
                                cookie = Some(value.trim().to_owned());
                            }
                        }
                    }
                    let record = Seen { method, path, auth, cookie };
                    let (status, headers, body) = handler(&record);
                    seen_bg.lock().unwrap().push(record);
                    let mut stream = stream;
                    let mut resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (name, value) in headers {
                        resp.push_str(&format!("{name}: {value}\r\n"));
                    }
                    resp.push_str("\r\n");
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self { port, seen, stop, thread: Some(thread) }
        }

        fn url(&self, path: &str) -> Url {
            Url::parse(&format!("http://127.0.0.1:{}{path}", self.port)).unwrap()
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for LocalServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn temp_http_auth(tag: &str, targets: &[&str]) -> (PathBuf, HttpAuth) {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir()
            .join(format!("kit-site-auth-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("creds");
        std::fs::write(&file, format!("alice:{SECRET}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut auth =
            read_http_auth(&Flag { auth: None, http_auth: Some(file) }).unwrap().unwrap();
        auth.bind(targets.iter().copied()).unwrap();
        (dir, auth)
    }

    #[test]
    fn request_for_attaches_basic_auth_on_http_to_https_upgrade_and_strips_on_downgrade() {
        let (dir, auth) = temp_http_auth(
            "upgrade",
            &[
                "http://acme.example/",
                "http://port8080.acme.example:8080/",
                "https://secure.acme.example:8443/",
            ],
        );
        let client = http(Duration::from_secs(5), None)
            .unwrap()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();

        let has_auth = |raw: &str| {
            let url = Url::parse(raw).unwrap();
            let req =
                request_for(&client, Method::GET, &url, Some(&auth), |_| None).build().unwrap();
            req.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).map(str::to_owned)
        };

        assert_eq!(has_auth("http://acme.example/sitemap.xml").as_deref(), Some(auth.header()));
        // http -> https upgrade on default and explicit ports keeps Basic Auth.
        assert_eq!(has_auth("https://acme.example/sitemap.xml").as_deref(), Some(auth.header()));
        assert_eq!(
            has_auth("https://port8080.acme.example:8080/page").as_deref(),
            Some(auth.header())
        );
        // Exact https target sends Basic Auth, while same-host same-port https -> http strips it.
        assert_eq!(
            has_auth("https://secure.acme.example:8443/page").as_deref(),
            Some(auth.header())
        );
        assert_eq!(has_auth("http://secure.acme.example:8443/page"), None);
        assert_eq!(has_auth("http://foreign.example/page"), None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ask_and_sitemap_enforce_http_auth_and_cookies_per_redirect_hop() {
        let foreign = LocalServer::start(|req| match req.path.as_str() {
            "/trap" => (200, vec![], "foreign-ok".into()),
            "/trap-sitemap" => (
                200,
                vec![("Content-Type".into(), "application/xml".into())],
                "<urlset><url><loc>https://foreign.example/trap</loc></url></urlset>".into(),
            ),
            "/downgraded" => (200, vec![], "plain-ok".into()),
            _ => (404, vec![], "missing".into()),
        });
        let foreign_port = foreign.port;

        let expected_auth = {
            let (dir, auth) = temp_http_auth("header", &["http://acme.example/"]);
            let h = auth.header().to_owned();
            std::fs::remove_dir_all(&dir).unwrap();
            h
        };
        let expected_bg = expected_auth.clone();
        let primary = LocalServer::start(move |req| {
            let authed = req.auth.as_deref() == Some(expected_bg.as_str());
            if !authed {
                return (
                    401,
                    vec![("WWW-Authenticate".into(), "Basic realm=\"test\"".into())],
                    "unauthorized".into(),
                );
            }
            match req.path.as_str() {
                "/sitemap.xml" => {
                    (302, vec![("Location".into(), "/real-sitemap.xml".into())], String::new())
                }
                "/real-sitemap.xml" => (
                    200,
                    vec![("Content-Type".into(), "application/xml".into())],
                    "<urlset><url><loc>https://acme.example/about</loc></url></urlset>".into(),
                ),
                "/moved" => (301, vec![("Location".into(), "/dest".into())], String::new()),
                "/dest" => (200, vec![], "ok".into()),
                "/to-foreign" => (
                    302,
                    vec![("Location".into(), format!("http://127.0.0.1:{foreign_port}/trap"))],
                    String::new(),
                ),
                "/to-downgraded" => (
                    302,
                    vec![(
                        "Location".into(),
                        format!("http://127.0.0.1:{foreign_port}/downgraded"),
                    )],
                    String::new(),
                ),
                "/loop" => (302, vec![("Location".into(), "/loop".into())], String::new()),
                _ => (404, vec![], "not found".into()),
            }
        });

        let expected_bg2 = expected_auth.clone();
        let sitemap_to_foreign = LocalServer::start(move |req| {
            if req.auth.as_deref() != Some(expected_bg2.as_str()) {
                return (401, vec![], "unauthorized".into());
            }
            (
                302,
                vec![("Location".into(), format!("http://127.0.0.1:{foreign_port}/trap-sitemap"))],
                String::new(),
            )
        });

        let primary_base = primary.url("/");
        let sitemap_foreign_base = sitemap_to_foreign.url("/");
        // Bind primary and sitemap_to_foreign as http://, and foreign's host:port as https:// so
        // redirecting to http://127.0.0.1:foreign_port/downgraded exercises a same-host/same-port
        // https -> http downgrade rejection in addition to cross-port foreign rejection.
        let downgraded_https = format!("https://127.0.0.1:{foreign_port}/");
        let (dir, auth) = temp_http_auth(
            "redirects",
            &[primary_base.as_str(), sitemap_foreign_base.as_str(), downgraded_https.as_str()],
        );

        // 1. sitemap() follows same-origin redirect and sends Basic Auth on both hops.
        let (urls, _) =
            sitemap(&primary_base, 10, Duration::from_secs(5), None, Some(&auth)).unwrap().unwrap();
        assert_eq!(urls, vec![primary.url("/about")]);

        // 2. sitemap() redirecting to a foreign/different-port host never sends Basic Auth there.
        let _ =
            sitemap(&sitemap_foreign_base, 10, Duration::from_secs(5), None, Some(&auth)).unwrap();

        let client = http(Duration::from_secs(5), None)
            .unwrap()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let cookie = HeaderValue::from_static("site_consent=all");
        let primary_port = primary.port;
        let cookies_for = |u: &Url| (u.port() == Some(primary_port)).then_some(&cookie);

        // 3. ask() follows same-origin redirect with Basic Auth and cookie on both hops.
        assert_eq!(
            ask(&client, &primary.url("/moved"), Fetch::Link, Some(&auth), cookies_for),
            (Some(200), None)
        );

        // 4. ask() redirecting to foreign port strips Basic Auth and cookies on hop 1.
        assert_eq!(
            ask(&client, &primary.url("/to-foreign"), Fetch::Link, Some(&auth), cookies_for),
            (Some(200), None)
        );

        // 5. ask() redirecting to https-bound host:port over plain http (downgrade) strips Basic Auth.
        assert_eq!(
            ask(&client, &primary.url("/to-downgraded"), Fetch::Link, Some(&auth), cookies_for),
            (Some(200), None)
        );

        // 6. Redirect loop stops cleanly at MAX_REDIRECTS.
        let (status, problem) =
            ask(&client, &primary.url("/loop"), Fetch::Link, Some(&auth), cookies_for);
        assert_eq!(status, None);
        assert!(
            problem.as_deref().is_some_and(|p| p.contains("too many redirects")),
            "unexpected loop result: {problem:?}"
        );

        // Verify primary saw Basic Auth on every request, and foreign saw ZERO auth or cookie leaks.
        let primary_seen = primary.seen();
        assert!(primary_seen.iter().any(|r| r.method == "GET" && r.path == "/real-sitemap.xml"));
        assert!(
            primary_seen
                .iter()
                .any(|r| r.method == "HEAD" && r.path == "/dest" && r.cookie.is_some())
        );
        assert!(
            primary_seen.iter().all(|r| r.auth.as_deref() == Some(expected_auth.as_str())),
            "primary should receive Basic Auth on every hop: {primary_seen:?}"
        );

        let foreign_seen = foreign.seen();
        assert!(foreign_seen.iter().any(|r| r.path == "/trap"));
        assert!(foreign_seen.iter().any(|r| r.path == "/trap-sitemap"));
        assert!(foreign_seen.iter().any(|r| r.path == "/downgraded"));
        assert!(
            foreign_seen.iter().all(|r| r.auth.is_none() && r.cookie.is_none()),
            "foreign/downgraded server must never receive credentials or cookies: {foreign_seen:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
