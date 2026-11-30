//! Opening a page and waiting until it is ready, the same way for every browser command:
//! network idle, an element to wait for, fonts and a still layout, and a fresh start when the dev
//! server reloads the page.

use std::cell::Cell;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chromiumoxide::error::CdpError;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::browser::{self, View};
use crate::output::usage;
use crate::project::{Project, absolute};
use crate::{tools, webkit};

pub mod auth;
pub mod bound;
pub mod cdp;
pub mod clock;
pub mod glob;
pub mod input;
pub mod net;
pub mod route;

use net::{Listening, Net};
use route::{Route, Routing};

/// What a page waits for once fonts have loaded, unless a command is told otherwise.
pub const SETTLE: Settle = Settle::Still;

/// The longest `Settle::Still` waits, and the fixed pause kit used to make.
pub const PAUSE: Duration = Duration::from_millis(400);

/// The wait once fonts have loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settle {
    /// Until the page's finite animations and transitions have ended and its layout has held
    /// still for two frames, `PAUSE` at most.
    Still,
    /// A fixed pause, as `--settle MS` asks.
    Pause(Duration),
}

impl Settle {
    /// `--settle MS`.
    pub fn ms(ms: u64) -> Settle {
        Settle::Pause(Duration::from_millis(ms))
    }
}

/// How long a step waits for the document request of a page that announced it is leaving: a
/// `beforeunload` that runs longer, or a leave that never sends one, no longer holds it.
const LEAVING: Duration = Duration::from_secs(2);

/// A browser engine kit drives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    Chromium,
    Webkit,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Engine::Chromium => "chromium",
            Engine::Webkit => "webkit",
        }
    }

    /// What a capture's name gets for the engine: Chromium's names stay as they are.
    pub fn suffix(self) -> &'static str {
        match self {
            Engine::Chromium => "",
            Engine::Webkit => "-webkit",
        }
    }
}

/// `[page]` in kit.toml: how the browser commands open the project's pages.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageConfig {
    /// `false` turns consent off; a table sets the localStorage key and value.
    consent: Option<ConsentSetting>,
    /// localStorage items put in place before the page's scripts run.
    #[serde(default, deserialize_with = "strings")]
    storage: Vec<(String, String)>,
    /// Cookies for the target's origin, set before it loads.
    #[serde(default, deserialize_with = "cookies")]
    cookies: Vec<(String, String)>,
    /// prefers-reduced-motion: reduce, unless a command's --reduced-motion=false says otherwise.
    #[serde(default)]
    reduced_motion: bool,
    /// The moment the page's Date stands at, unless a command's --clock says otherwise.
    #[serde(default, deserialize_with = "clock::config")]
    clock: Option<clock::Clock>,
    /// The page's time zone, unless a command's --timezone says otherwise.
    timezone: Option<String>,
    /// The page's locale, unless a command's --locale says otherwise.
    locale: Option<String>,
    /// A script run before the page's own in every document, after the storage items, with
    /// `kit` holding the view: scheme, width, height and mobile.
    init: Option<String>,
    /// The file, from the project root, whose script `init` holds otherwise.
    init_file: Option<std::path::PathBuf>,
    /// The pages kit opens and the requests it sends in the target's tab before the target.
    #[serde(default)]
    setup: Vec<Before>,
    /// CSS selectors of the elements `kit shot` hides.
    #[serde(default)]
    hide: Vec<String>,
    /// The paths of the project's pages: `kit site check` takes them instead of the sitemap's,
    /// and `kit shot --pages` shoots them.
    #[serde(default)]
    pub pages: Pages,
}

/// `pages` in `[page]` or `[dev.servers.NAME]`: a list of paths, or `"sitemap"`, the pages of
/// the site's sitemap.
#[derive(Debug)]
pub enum Pages {
    List(Vec<String>),
    Sitemap,
}

impl Default for Pages {
    fn default() -> Pages {
        Pages::List(Vec::new())
    }
}

impl Pages {
    /// The listed paths; none for the sitemap, which `kit site check` reads without a list.
    pub fn listed(&self) -> &[String] {
        match self {
            Pages::List(paths) => paths,
            Pages::Sitemap => &[],
        }
    }
}

impl<'de> Deserialize<'de> for Pages {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged, expecting = "a list of paths or \"sitemap\"")]
        enum Raw {
            List(Vec<String>),
            Word(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::List(paths) => Ok(Pages::List(paths)),
            Raw::Word(word) if word == "sitemap" => Ok(Pages::Sitemap),
            Raw::Word(word) => Err(serde::de::Error::custom(format!(
                "pages = {word:?}: a list of paths or \"sitemap\""
            ))),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "true, false or a table with key and value")]
enum ConsentSetting {
    Enabled(bool),
    Item(ConsentItem),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsentItem {
    key: String,
    value: String,
}

/// An entry of `[page] setup`: a path or URL kit opens as a page, or a request it sends with
/// `fetch` from the page opened before it.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged, expecting = "a path or URL, or a table with request, method, body and headers")]
pub enum Before {
    Visit(String),
    Request(Request),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    request: String,
    #[serde(default = "get")]
    method: String,
    body: Option<String>,
    #[serde(default, deserialize_with = "strings")]
    headers: Vec<(String, String)>,
}

fn get() -> String {
    "GET".to_owned()
}

impl Before {
    /// The entry in messages: its path, with the method for a request.
    fn label(&self) -> String {
        match self {
            Before::Visit(path) => path.clone(),
            Before::Request(request) => format!("{} {}", request.method, request.request),
        }
    }
}

/// A table of strings in the file's order; a value of another type is an error that names
/// its key.
fn strings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    let table = toml::Table::deserialize(deserializer)?;
    table
        .into_iter()
        .map(|(key, value)| match value {
            toml::Value::String(value) => Ok((key, value)),
            other => Err(serde::de::Error::custom(format!(
                "{key}: the value must be a string, not {}",
                other.type_str()
            ))),
        })
        .collect()
}

/// The name prefixes, in any case, of the cookies Chromium takes only as Secure.
pub(crate) const SECURE_PREFIXES: [&str; 3] = ["__Secure-", "__Host-", "__Http-"];

/// The name prefixes, in any case, of the cookies Chromium takes only as HttpOnly.
const HTTP_ONLY_PREFIXES: [&str; 2] = ["__Http-", "__Host-Http-"];

/// Whether `text` starts with one of `prefixes`, in any case, as Chromium compares them.
pub(crate) fn prefixed(text: &str, prefixes: &[&str]) -> bool {
    let starts = |prefix: &&str| {
        text.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    prefixes.iter().any(starts)
}

/// The table of `strings`, with the names and values Chromium's `Network.setCookies` accepts
/// on any origin, as Chromium 1248 answered: no `;` or ASCII control character (a tab
/// included), no space at the ends, no `=` in a name, 4096 bytes at most together, and a value
/// without a name that is neither empty, nor holds `=`, nor starts with a Secure prefix.
/// Other Unicode controls and spaces, U+0085 and U+00A0 among them, pass.
fn cookies<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(String, String)>, D::Error> {
    let cookies = strings(deserializer)?;
    for (name, value) in &cookies {
        if let Some(problem) = cookie_problem(name, value) {
            let name = if name.is_empty() { "\"\"" } else { name };
            return Err(serde::de::Error::custom(format!("{name}: {problem}")));
        }
    }
    Ok(cookies)
}

/// What Chromium's `Network.setCookies` refuses in a cookie's name and value on any origin,
/// as `cookies` describes; the message never quotes the value.
pub(crate) fn cookie_problem(name: &str, value: &str) -> Option<&'static str> {
    let bad = |text: &str| {
        text.contains(';')
            || text.chars().any(|char| char.is_ascii_control())
            || text.starts_with(' ')
            || text.ends_with(' ')
    };
    Some(if bad(name) || name.contains('=') {
        "the name must have no `=`, `;`, ASCII control characters or spaces at its ends"
    } else if bad(value) {
        "the value must have no `;`, ASCII control characters or spaces at its ends"
    } else if name.len() + value.len() > 4096 {
        "the name and value must fit in 4096 bytes"
    } else if name.is_empty() && value.is_empty() {
        "a cookie without a name needs a value"
    } else if name.is_empty() && (value.contains('=') || prefixed(value, &SECURE_PREFIXES)) {
        "a cookie without a name needs a value without `=` that does not start with __Secure-, __Host- or __Http-"
    } else {
        return None;
    })
}

/// What the project's pages get before their own scripts run.
#[derive(Clone, Default)]
pub struct Setup {
    /// Scripts that run before the scripts of every document.
    pub scripts: Vec<String>,
    /// Cookies, name and value, for the origin of each http or https page opened.
    pub cookies: Vec<(String, String)>,
    /// prefers-reduced-motion: reduce instead of no-preference.
    pub reduced_motion: bool,
    /// The moment the page's Date stands at.
    pub clock: Option<clock::Clock>,
    /// The page's time zone instead of the machine's.
    pub timezone: Option<clock::Zone>,
    /// The page's locale instead of the browser's: `navigator.language`, `Intl` and the
    /// Accept-Language header.
    pub locale: Option<Locale>,
    /// `--freeze-scripts`: the clock is installed even with no moment, so that kit can stop the
    /// page's timers and animation frames before a capture.
    pub freeze_scripts: bool,
    /// `[page] init`: the project's script, run after `scripts` with the view as `kit`.
    pub init: Option<String>,
    /// `[page] setup`: what kit opens and sends before an http or https target.
    pub before: Vec<Before>,
    /// `--auth FILE`: the session each tab starts with, bound to the run's targets.
    pub auth: Option<Arc<auth::Auth>>,
    /// `--http-auth FILE`: HTTP basic auth credentials, bound to the run's targets.
    pub http_auth: Option<Arc<auth::HttpAuth>>,
}

/// The page's locale, a BCP 47 tag, and where it was set, for messages.
#[derive(Clone, Debug)]
pub struct Locale {
    pub tag: String,
    pub from: &'static str,
}

/// `--locale`'s value: a tag, or `false`, which turns kit.toml's key off.
fn locale_flag(text: &str) -> Result<clock::Flag<String>, String> {
    if text == "false" { Ok(clock::Flag::Off) } else { tag(text).map(clock::Flag::At) }
}

/// `text` if it has the shape of a BCP 47 tag: a language of 2 to 8 letters, then subtags of 1
/// to 8 letters or digits after `-`, such as de-DE, zh-Hant-TW or th-TH-u-nu-thai. Chromium
/// judges the rest.
fn tag(text: &str) -> Result<String, String> {
    let mut parts = text.split('-');
    let language = parts.next().unwrap_or_default();
    let shaped = (2..=8).contains(&language.len())
        && language.bytes().all(|byte| byte.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
    if !shaped {
        return Err(format!("{text}: expected a language tag such as de, de-DE or zh-Hant-TW"));
    }
    Ok(text.to_owned())
}

/// The page's locale: `--locale`, else `[page] locale`. A key that is not shaped as a language
/// tag exits 2.
pub fn locale(project: Option<&Project>, time: &clock::Time) -> Result<Option<Locale>> {
    let config = project.and_then(|project| project.config.page.locale.as_deref());
    Ok(match (&time.locale, config) {
        (Some(clock::Flag::Off), _) | (None, None) => None,
        (Some(clock::Flag::At(tag)), _) => Some(Locale { tag: tag.clone(), from: "--locale" }),
        (None, Some(text)) => {
            let from = "[page] locale in kit.toml";
            let tag = tag(text).map_err(|error| usage(format!("{from}: {error}")))?;
            Some(Locale { tag, from })
        }
    })
}

/// The setup of the project's pages from `[page]`: consent and storage items, cookies, reduced
/// motion, the clock, the time zone and the locale, which a command's flags override. A
/// `[page] timezone` the machine's tz database lacks, or a `[page] locale` that is not shaped
/// as a language tag, exits 2 here, in the commands that use it.
pub fn setup(
    project: Option<&Project>,
    reduced_motion: Option<bool>,
    time: &clock::Time,
) -> Result<Setup> {
    let config = project.map(|project| &project.config.page);
    let clock = match &time.clock {
        Some(clock::Flag::Off) => None,
        Some(clock::Flag::At(clock)) => Some(clock.clone()),
        None => config.and_then(|config| config.clock.clone()),
    };
    let from = "[page] timezone in kit.toml";
    let timezone = match (&time.timezone, config.and_then(|config| config.timezone.as_deref())) {
        (Some(clock::Flag::Off), _) | (None, None) => None,
        (Some(clock::Flag::At(name)), _) => {
            Some(clock::Zone { name: name.clone(), from: "--timezone" })
        }
        (None, Some(name)) => {
            let name = clock::zone(name).map_err(|error| usage(format!("{from}: {error}")))?;
            Some(clock::Zone { name, from })
        }
    };
    let locale = locale(project, time)?;
    let init = match project {
        Some(project) => init(project)?,
        None => None,
    };
    let before = config.map(|config| config.setup.clone()).unwrap_or_default();
    check_before(&before)?;
    Ok(Setup {
        scripts: project.and_then(storage_script).into_iter().collect(),
        cookies: config.map(|config| config.cookies.clone()).unwrap_or_default(),
        reduced_motion: reduced_motion
            .or(config.map(|config| config.reduced_motion))
            .unwrap_or(false),
        clock,
        timezone,
        locale,
        freeze_scripts: false,
        init,
        before,
        auth: None,
        http_auth: None,
    })
}

/// `[page] init`, or the script of `[page] init_file`. Both, or a file kit cannot read, exit 2.
fn init(project: &Project) -> Result<Option<String>> {
    let config = &project.config.page;
    match (&config.init, &config.init_file) {
        (Some(_), Some(_)) => Err(usage("[page] init and init_file: give one of them")),
        (Some(script), None) => Ok(Some(script.clone())),
        (None, Some(file)) => {
            let path = project.root.join(file);
            let script = std::fs::read_to_string(&path)
                .map_err(|error| usage(format!("[page] init_file: {}: {error}", path.display())))?;
            Ok(Some(script))
        }
        (None, None) => Ok(None),
    }
}

/// Refuses, with exit 2, a `[page] setup` that starts with a request, which has no page to
/// send it from, and an entry that is neither a path nor an http or https URL.
fn check_before(before: &[Before]) -> Result<()> {
    if let Some(first @ Before::Request(_)) = before.first() {
        return Err(usage(format!(
            "[page] setup: {}: a request needs a page opened before it, so start with one",
            first.label()
        )));
    }
    let base = url::Url::parse("http://a.invalid/")?;
    for entry in before {
        let (Before::Visit(path) | Before::Request(Request { request: path, .. })) = entry;
        if !base.join(path).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
            return Err(usage(format!("[page] setup: {path}: not a path or http(s) URL")));
        }
    }
    Ok(())
}

/// The scripts a page of `engine` in `view` runs before its own, in order: the clock first, so
/// the others see it too, then the CSP violation listener, then the setup's, then `[page] init`
/// with the view as `kit`.
pub fn scripts(setup: &Setup, engine: Engine, view: View) -> Vec<String> {
    let installed = setup.clock.is_some() || setup.freeze_scripts;
    let clock = installed.then(|| clock::script(setup.clock.as_ref(), engine));
    let csp = std::iter::once(net::CSP_SCRIPT.to_owned());
    let kit = view.kit();
    let init = (setup.init.as_ref()).map(|init| format!("((kit) => {{\n{init}\n}})({kit});"));
    clock.into_iter().chain(csp).chain(setup.scripts.iter().cloned()).chain(init).collect()
}

/// The selectors of the elements `kit shot` hides on the project's pages.
pub fn hidden(project: Option<&Project>) -> Vec<String> {
    project.map(|project| project.config.page.hide.clone()).unwrap_or_default()
}

/// The script that puts the localStorage items in place before the page loads: cookie
/// consent, `<project>:consent` = `essential` unless kit.toml says otherwise, so no banner
/// covers the page, then the items of `storage`.
fn storage_script(project: &Project) -> Option<String> {
    let config = &project.config.page;
    let consent = match &config.consent {
        Some(ConsentSetting::Enabled(false)) => None,
        Some(ConsentSetting::Item(ConsentItem { key, value })) => {
            Some((key.clone(), value.clone()))
        }
        Some(ConsentSetting::Enabled(true)) | None => {
            Some((format!("{}:consent", project.name), "essential".to_owned()))
        }
    };
    let items: Vec<String> = (consent.iter().chain(&config.storage))
        .map(|(key, value)| {
            let (key, value) =
                (serde_json::Value::from(key.as_str()), serde_json::Value::from(value.as_str()));
            format!("localStorage.setItem({key}, {value});")
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(format!("try {{ {} }} catch {{}}", items.join(" ")))
}

/// The page to open and when it is ready.
#[derive(Clone)]
pub struct Load {
    pub url: String,
    /// A CSS selector of an element to wait for.
    pub wait_for: Option<String>,
    /// A JavaScript expression to wait for until it is truthy, after `wait_for`.
    pub wait_js: Option<String>,
    /// The wait once fonts have loaded.
    pub settle: Settle,
    /// The bound on the load and network idle.
    pub timeout: Duration,
    /// Scripts, cookies and emulation the page gets before it loads.
    pub setup: Setup,
}

impl Load {
    /// The URL for messages: without a user name and password.
    fn bare_url(&self) -> String {
        let Ok(mut url) = url::Url::parse(&self.url) else { return self.url.clone() };
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.into()
    }
}

/// What a visit gives: the work's value, warnings about the load and the page's errors.
pub struct Visit<T> {
    pub value: T,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub timings: Timings,
}

/// How long the parts of a visit took before its work.
#[derive(Clone, Copy, Default)]
pub struct Timings {
    /// The tab, `[page] setup` and the navigation, the attempts a reload ended included.
    pub load: Duration,
    /// Network idle.
    pub quiet: Duration,
    /// The element and expression to wait for, fonts, the pause and `--freeze-scripts`.
    pub settle: Duration,
}

/// `path` joined to `base` when it is a path on that site. An absolute URL or `//host` names a
/// host of its own, even the base's, so a check on a stand-in base holds on the real one; URL
/// parsing reads a backslash, tab or newline after the first `/` as a slash, so `/\host` names
/// one too. Joined to two bases with different hosts, only a path keeps both of them.
pub fn on_site(base: &url::Url, path: &str) -> Option<url::Url> {
    let keeps = |base: &url::Url| base.join(path).ok().filter(|url| url.origin() == base.origin());
    let others = ["http://a.invalid/", "http://b.invalid/"].map(url::Url::parse);
    let names_host = others.iter().flatten().any(|other| keeps(other).is_none());
    keeps(base).filter(|_| !names_host)
}

/// Whether `text` begins with an RFC 3986 URL scheme followed by `://`, so a CSS selector
/// holding `://` (such as `a[href^="https://"]`) is not read as a URL.
fn has_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else { return false };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

/// A URL as given, `localhost:4321/…` with http:// added, or an existing file as a file:// URL.
pub fn target_url(target: &str) -> Result<String> {
    if has_scheme(target)
        || target.starts_with("about:")
        || (target.starts_with("data:") && target.contains(','))
    {
        return Ok(target.to_owned());
    }
    let path = Path::new(target);
    if path.is_file() {
        let path = absolute(&std::env::current_dir()?.join(path));
        let url = url::Url::from_file_path(&path)
            .map_err(|()| anyhow!("{}: cannot open it as a file:// URL", path.display()))?;
        return Ok(url.into());
    }
    // The port ends the host, which may be an IPv6 address in brackets.
    let host_port = target.split(['/', '?', '#']).next().unwrap_or_default();
    let url = format!("http://{target}");
    if host_port.rsplit_once(':').is_some_and(|(_, port)| port.parse::<u16>().is_ok())
        && url::Url::parse(&url).is_ok()
    {
        return Ok(url);
    }
    Err(usage(format!("{target}: not a URL or an existing file")))
}

/// Whether `word` reads as a page target: what `target_url` opens, or a path on a server
/// (`/`, `./`, `../`).
pub fn looks_like_target(word: &str) -> bool {
    ["/", "./", "../"].iter().any(|start| word.starts_with(start)) || target_url(word).is_ok()
}

/// Why an attempt stopped: the dev server reloaded the page, with what failed on the new
/// document if anything did, or something else failed.
pub enum Stop {
    Reloaded(Option<anyhow::Error>),
    Failed(anyhow::Error),
}

/// An error that comes from a document going away, a CDP error or one with it inside, is a
/// reload; any other error fails the visit.
impl From<anyhow::Error> for Stop {
    fn from(error: anyhow::Error) -> Stop {
        let text = format!("{error:#}");
        // A script that awaits while the page navigates ends with "Inspected target navigated".
        let reloaded = [
            "context was destroyed",
            "Cannot find context",
            "Cannot find default execution context",
            "frame was detached",
            "Inspected target navigated",
        ];
        if reloaded.iter().any(|sign| text.contains(sign)) {
            Stop::Reloaded(None)
        } else {
            Stop::Failed(error)
        }
    }
}

impl From<CdpError> for Stop {
    fn from(error: CdpError) -> Stop {
        anyhow::Error::from(error).into()
    }
}

/// The browser a command's pages open in.
#[derive(Clone, Copy)]
pub enum Browser<'a> {
    Chromium(&'a browser::Browser),
    Webkit(&'a webkit::Browser),
}

impl<'a> From<&'a browser::Browser> for Browser<'a> {
    fn from(browser: &'a browser::Browser) -> Browser<'a> {
        Browser::Chromium(browser)
    }
}

impl Browser<'_> {
    /// A blank page in a fresh context, emulated as `view` and `setup`.
    pub async fn page(self, view: View, setup: &Setup) -> Result<Page> {
        let bound = Arc::new(bound::Bound::default());
        let driver = match self {
            Browser::Chromium(browser) => {
                Driver::Chromium(browser.page(view, setup, bound.clone()).await?)
            }
            Browser::Webkit(browser) => {
                Driver::Webkit(browser.page(view, setup, bound.clone()).await?)
            }
        };
        Ok(Page { driver, routes: Routing::default(), bound, shut: Cell::new(false) })
    }
}

/// The browser `run` starts.
pub enum Launch<'a> {
    /// The shared Chromium at this path, as `browser::run` starts it; the timeout bounds its
    /// start and each call kit makes to it on its own.
    Chromium(&'a Path, Duration),
    /// A WebKit of the call's own, the build `tools::webkit` found; the timeout bounds its start
    /// and each call kit makes on its own.
    Webkit(&'a tools::Found, Duration),
}

impl Launch<'_> {
    /// The launch of `engine` from the browser `find` gave for it.
    pub fn new(engine: Engine, found: &tools::Found, timeout: Duration) -> Launch<'_> {
        match engine {
            Engine::Chromium => Launch::Chromium(&found.path, timeout),
            Engine::Webkit => Launch::Webkit(found, timeout),
        }
    }
}

/// The engines a command runs for `--engine`, one after the other: Chromium alone when none is
/// given, else each given one once, Chromium first.
pub fn engines(given: &[Engine]) -> Vec<Engine> {
    if given.is_empty() {
        return vec![Engine::Chromium];
    }
    [Engine::Chromium, Engine::Webkit].into_iter().filter(|engine| given.contains(engine)).collect()
}

/// The browsers of `engines`, in their order; a missing one exits 3.
pub fn browsers(engines: &[Engine]) -> Result<Vec<(Engine, tools::Found)>> {
    engines.iter().map(|&engine| Ok((engine, find(engine)?))).collect()
}

/// What the lines of `engine` add after the view when two engines run: ` webkit`.
pub fn engine_tag(browsers: &[(Engine, tools::Found)], engine: Engine) -> String {
    if browsers.len() > 1 { format!(" {}", engine.name()) } else { String::new() }
}

/// The browser of `engine`; a missing one exits 3.
pub fn find(engine: Engine) -> Result<tools::Found> {
    let found = match engine {
        Engine::Chromium => tools::chromium(),
        Engine::Webkit => tools::webkit(),
    };
    found.map_err(crate::output::missing)
}

/// Runs `work` with the browser `launch` names.
pub fn run<T>(launch: Launch<'_>, work: impl AsyncFnOnce(Browser<'_>) -> T) -> Result<T> {
    match launch {
        Launch::Chromium(path, timeout) => {
            browser::run(path, timeout, &[], async |browser| work(browser.into()).await)
        }
        Launch::Webkit(found, timeout) => {
            webkit::run(found, timeout, async |browser| work(Browser::Webkit(browser)).await)
        }
    }
}

/// A page in a context of its own, in whichever browser the command runs.
pub struct Page {
    driver: Driver,
    /// The routes the steps gave the page, answered the same way in every engine.
    routes: Routing,
    /// The time each call to the page gets.
    bound: Arc<bound::Bound>,
    /// Whether `shut` closed the page already, which leaves `close` nothing to do.
    shut: Cell<bool>,
}

enum Driver {
    Chromium(cdp::Tab),
    Webkit(webkit::Tab),
}

/// A page whose scripts and input go to a frame's document until this is dropped.
pub struct InFrame<'a>(&'a Page);

impl Drop for InFrame<'_> {
    fn drop(&mut self) {
        match &self.0.driver {
            Driver::Chromium(tab) => tab.leave(),
            Driver::Webkit(tab) => tab.leave(),
        }
    }
}

/// The document a page's main frame shows: its URL with the #fragment, and the loader that
/// loaded it.
pub struct Shown {
    pub url: String,
    pub document: String,
}

/// Why `Page::shown` gives no document.
pub enum Unshown {
    /// The page did not answer in the time its bound gives the call, or shows no document yet:
    /// the bound's text, which tells a slow call from a page that stopped answering.
    Silent(String),
    /// The call failed otherwise.
    Failed(Stop),
}

impl Unshown {
    /// The error of an open of `load` whose page did not tell its document.
    fn stop(self, load: &Load) -> Stop {
        match self {
            Unshown::Silent(why) => Stop::Failed(anyhow!("{}: {why}", load.bare_url())),
            Unshown::Failed(stop) => stop,
        }
    }
}

/// A point of the tab's visual viewport, in CSS pixels: `place` and `mouse_down` give it for a
/// point of the frame scripts run in, and `drag` and `mouse_up` act there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed(pub [f64; 2]);

/// A rectangle of the page in CSS pixels, from its top left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What a capture takes.
#[derive(Clone, Copy)]
pub enum Area {
    /// The part of the page the view, emulated as this one, shows now, at the page's zoom.
    Viewport(View),
    /// `clip`, painted beyond the viewport when `beyond`: a clip outside the viewport needs it.
    Page { clip: Clip, beyond: bool },
}

/// The format of a capture: PNG, or JPEG of a quality from 1 to 100.
#[derive(Clone, Copy)]
pub enum Grab {
    Png,
    Jpeg(u8),
}

impl Page {
    /// The Chromium page, for what kit does through CDP alone.
    pub fn cdp(&self) -> Result<&cdp::Tab, Stop> {
        match &self.driver {
            Driver::Chromium(tab) => Ok(tab),
            Driver::Webkit(_) => Err(Stop::Failed(anyhow!("this step works on Chromium only"))),
        }
    }

    /// The URL the page shows, when the browser tells it.
    pub async fn url(&self) -> Option<String> {
        match &self.driver {
            Driver::Chromium(tab) => tab.page.url().await.ok().flatten(),
            Driver::Webkit(tab) => tab.url(),
        }
    }

    /// Closes the page with its context.
    pub async fn close(self, browser: Browser<'_>) {
        if self.shut.get() {
            return;
        }
        match (self.driver, browser) {
            (Driver::Chromium(tab), Browser::Chromium(browser)) => tab.close(browser).await,
            (Driver::Webkit(tab), _) => tab.close().await,
            // A page closes in the browser it opened in.
            (Driver::Chromium(_), Browser::Webkit(_)) => {}
        }
    }

    /// Closes a page that stopped answering while its owner still holds it, so its renderer
    /// stops spinning; the owner's `close` later finds it gone.
    pub async fn shut(&self, browser: Browser<'_>) {
        self.shut.set(true);
        match (&self.driver, browser) {
            (Driver::Chromium(tab), Browser::Chromium(browser)) => tab.close(browser).await,
            (Driver::Webkit(tab), _) => tab.clone().close().await,
            (Driver::Chromium(_), Browser::Webkit(_)) => {}
        }
    }

    /// Bounds each later call to the page by `deadline`, the end of the open or step that makes
    /// it, for a command whose `--timeout` is `timeout` (`bound::Bound::run`).
    pub fn bound(&self, deadline: Instant, timeout: Duration) {
        self.bound.set(deadline, timeout);
    }

    /// Whether a call found the page hung, so that a stage after it needs a fresh tab.
    pub fn broken(&self) -> bool {
        self.bound.broken().is_some()
    }

    /// The routes the page has, in the order it got them, for a page that takes its place.
    pub fn routes(&self) -> Vec<Arc<Route>> {
        self.routes.routes()
    }

    /// Counts what the routes the page gets from now on do for `attempt` (`route::attempt`).
    pub fn count_routes_as(&self, attempt: u64) {
        self.routes.count_as(attempt);
    }

    /// Evaluates an expression in the current document and returns its value, or an error with
    /// whether the script may have run (`evaluate_reached`); in WebKit as a user gesture with
    /// `gesture` (`evaluate_reached_as`). A page found hung never gets it.
    async fn evaluate_as(
        &self,
        expression: String,
        gesture: bool,
    ) -> Result<serde_json::Value, (Stop, bool)> {
        if let Some(why) = self.bound.broken() {
            return Err((Stop::Failed(anyhow!(why)), false));
        }
        match &self.driver {
            Driver::Chromium(tab) => tab.evaluate(expression).await,
            Driver::Webkit(tab) => tab.evaluate_as(expression, gesture).await,
        }
    }

    /// Sets `cookies` for the whole site of each one's URL, before the page loads.
    pub async fn set_cookies(&self, cookies: &[Cookie]) -> Result<()> {
        match &self.driver {
            Driver::Chromium(tab) => tab.set_cookies(cookies).await,
            Driver::Webkit(tab) => tab.set_cookies(cookies).await,
        }
    }

    /// The cookies of the tab's browser context, HttpOnly ones included, that `--auth` would send
    /// the session `hosts` (`auth::listed`: their site family and Domain cookies of their parent
    /// domains), and how many others it holds, for `save-auth`.
    pub async fn context_cookies(&self, hosts: &[String]) -> Result<(Vec<Cookie>, usize)> {
        match &self.driver {
            Driver::Chromium(tab) => tab.context_cookies(hosts).await,
            Driver::Webkit(tab) => tab.context_cookies(hosts).await,
        }
    }

    /// The cookie names and security flags of the tab's browser context for `hosts`, never
    /// reading or returning any cookie value.
    pub async fn cookie_flags(&self, hosts: &[String]) -> Result<Vec<auth::CookieInfo>> {
        match &self.driver {
            Driver::Chromium(tab) => tab.cookie_flags(hosts).await,
            Driver::Webkit(tab) => tab.cookie_flags(hosts).await,
        }
    }

    /// Opens `url`, and gives up waiting for its load at `deadline` without an error: the
    /// network-idle wait after it decides.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        match &self.driver {
            Driver::Chromium(tab) => tab.goto(url, deadline).await,
            Driver::Webkit(tab) => tab.goto(url, deadline).await,
        }
    }

    /// The main frame's document, or why the page did not tell it in the time its bound gives
    /// the call; a hung page is broken then.
    pub async fn shown(&self) -> Result<Shown, Unshown> {
        match &self.driver {
            Driver::Chromium(tab) => tab.shown().await,
            Driver::Webkit(tab) => {
                tab.shown().ok_or_else(|| Unshown::Silent("WebKit showed no document".into()))
            }
        }
    }

    /// Sets the viewport, screen and device pixel ratio to the view's.
    pub async fn resize(&self, view: View) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => Ok(tab.resize(view).await?),
            Driver::Webkit(tab) => tab.resize(view).await,
        }
    }

    /// The pixels of `area` at the view's device pixel ratio, encoded as `grab` says.
    pub async fn capture(&self, area: Area, grab: Grab) -> Result<Vec<u8>, Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.capture(area, grab).await,
            Driver::Webkit(tab) => tab.capture(area, grab).await,
        }
    }

    /// Clicks the left button at a point of the visual viewport, in CSS pixels.
    pub async fn click(&self, x: f64, y: f64) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => {
                let [x, y] = tab.place([x, y]).await?;
                tab.click(x, y).await
            }
            Driver::Webkit(tab) => {
                let [x, y] = tab.place([x, y]).await?;
                tab.click(x, y).await
            }
        }
    }

    /// Moves the mouse to a point of the visual viewport, in CSS pixels.
    pub async fn hover(&self, x: f64, y: f64) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => {
                let [x, y] = tab.place([x, y]).await?;
                tab.hover(x, y).await
            }
            Driver::Webkit(tab) => {
                let [x, y] = tab.place([x, y]).await?;
                tab.hover(x, y).await
            }
        }
    }

    /// Moves the mouse to a point of the visual viewport and presses the left button there.
    /// Gives the point in the tab's visual viewport, where the later moves and the release of
    /// `drag` go, and in a frame that viewport's width, height and scale.
    pub async fn mouse_down(&self, at: [f64; 2]) -> Result<(Placed, Option<[f64; 3]>), Stop> {
        use chromiumoxide::cdp::browser_protocol::input::DispatchMouseEventType as Kind;
        let tab = match &self.driver {
            Driver::Chromium(tab) => tab,
            Driver::Webkit(tab) => {
                let (at, screen) = tab.mouse_down(at).await?;
                return Ok((Placed(at), screen));
            }
        };
        let (at, screen) = tab.placed(at).await?;
        tab.mouse(Kind::MouseMoved, at, false).await?;
        tab.press_mouse(at).await?;
        Ok((Placed(at), screen))
    }

    /// Lets the button `mouse_down` pressed go at a point of the tab's visual viewport.
    pub async fn mouse_up(&self, Placed(at): Placed) -> Result<(), Stop> {
        use chromiumoxide::cdp::browser_protocol::input::DispatchMouseEventType as Kind;
        match &self.driver {
            Driver::Chromium(tab) => tab.mouse(Kind::MouseReleased, at, false).await,
            Driver::Webkit(tab) => tab.mouse_up(at).await,
        }
    }

    /// A point of the visual viewport as a point of the tab's, which fails for a point of a
    /// frame its parents do not show.
    pub async fn place(&self, at: [f64; 2]) -> Result<Placed, Stop> {
        let at = match &self.driver {
            Driver::Chromium(tab) => tab.place(at).await?,
            Driver::Webkit(tab) => tab.place(at).await?,
        };
        Ok(Placed(at))
    }

    /// Moves the mouse that `mouse_down` pressed at `from` to the point `end` gives and lets it go
    /// there, or where it got to when a move or `end` fails; a drag the page started waits for
    /// the engine until `deadline`. With `begin` the mouse moves there first, and `end`, which
    /// may then scroll the drop target into view, runs once the drag started: neither engine
    /// starts one after the page scrolled under the pressed mouse. The points are of the tab's
    /// visual viewport, as `mouse_down` and `place` give them.
    pub async fn drag(
        &self,
        Placed(from): Placed,
        begin: Option<Placed>,
        end: impl AsyncFnOnce() -> Result<Placed, Stop>,
        deadline: Instant,
    ) -> Result<(), Stop> {
        let begin = begin.map(|Placed(at)| at);
        let end = async || end().await.map(|Placed(at)| at);
        match &self.driver {
            Driver::Chromium(tab) => tab.drag(from, begin, end, deadline).await,
            Driver::Webkit(tab) => tab.drag(from, begin, end, deadline).await,
        }
    }

    /// Swipes a finger from `from` to `to`, points of the visual viewport.
    pub async fn swipe(&self, from: [f64; 2], to: [f64; 2]) -> Result<(), Stop> {
        let tab = match &self.driver {
            Driver::Chromium(tab) => tab,
            Driver::Webkit(tab) => return tab.swipe(from, to).await,
        };
        let (from, to) = (tab.place(from).await?, tab.place(to).await?);
        tab.swipe(from, to).await
    }

    /// Pinches at a point of the visual viewport, zooming by `scale`. WebKit has no pinch
    /// gesture, and `check` keeps the step from WebKit runs.
    pub async fn pinch(&self, at: [f64; 2], scale: f64) -> Result<(), Stop> {
        let Driver::Chromium(tab) = &self.driver else {
            return Err(Stop::Failed(anyhow!("pinch works on Chromium only")));
        };
        tab.pinch(tab.place(at).await?, scale).await
    }

    /// Runs the page's scripts and input in the document of the frame `frames` names, a frame
    /// element's selector per level from the top document down, until the returned guard is
    /// dropped. Waits until `deadline` for each frame and its own document, then fails.
    pub async fn enter_frame(
        &self,
        frames: &[String],
        deadline: Instant,
    ) -> Result<InFrame<'_>, Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.enter(frames, deadline).await?,
            Driver::Webkit(tab) => tab.enter(frames, deadline).await?,
        }
        Ok(InFrame(self))
    }

    /// Sets `files`, absolute paths, as the files of the file input `expression` gives.
    pub async fn upload(&self, expression: String, files: Vec<String>) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.upload(expression, files).await,
            Driver::Webkit(tab) => tab.upload(expression, files).await,
        }
    }

    /// Lets the page read and write the clipboard, in this document and later ones.
    pub async fn allow_clipboard(&self) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.allow_clipboard().await,
            Driver::Webkit(tab) => tab.allow_clipboard().await,
        }
    }

    /// Types `text` into the focused element as one input, as a paste or an IME does.
    pub async fn insert_text(&self, text: &str) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.insert_text(text).await,
            Driver::Webkit(tab) => tab.insert_text(text).await,
        }
    }

    /// Presses `combo` in the focused element.
    pub async fn press(&self, combo: &input::Combo) -> Result<(), Stop> {
        match &self.driver {
            Driver::Chromium(tab) => tab.press(combo).await,
            Driver::Webkit(tab) => tab.press(combo).await,
        }
    }

    /// Reloads the page when `offset` is 0, or moves that many entries in its history (-1 is
    /// back). A move returns a script that is true once the page shows the entry, which tells a
    /// move within the document apart; a move to another document is a navigation of its own.
    pub async fn go(&self, offset: i64) -> Result<Option<String>, Stop> {
        match &self.driver {
            Driver::Chromium(tab) => Ok(tab.go(offset).await?.map(|url| {
                let url = serde_json::Value::from(url);
                format!("location.href === {url}")
            })),
            Driver::Webkit(tab) => tab.go(offset).await,
        }
    }

    /// The engine the page runs in.
    pub fn engine(&self) -> Engine {
        match &self.driver {
            Driver::Chromium(_) => Engine::Chromium,
            Driver::Webkit(_) => Engine::Webkit,
        }
    }

    /// Adds a script that runs before the page's own in every later document, after the
    /// setup's, and returns its id for `remove_script`.
    pub async fn add_script(&self, source: String) -> Result<String> {
        match &self.driver {
            Driver::Chromium(tab) => tab.add_script(source).await,
            Driver::Webkit(tab) => tab.add_script(source).await,
        }
    }

    /// Removes a script `add_script` added.
    pub async fn remove_script(&self, id: &str) -> Result<()> {
        match &self.driver {
            Driver::Chromium(tab) => tab.remove_script(id).await,
            Driver::Webkit(tab) => tab.remove_script(id).await,
        }
    }

    /// Reports the main frame's documents, the requests and the page's errors to `net` until
    /// the `Listening` is dropped.
    pub async fn listen(&self, net: Arc<Mutex<Net>>) -> Result<Listening, Stop> {
        // A request a route delays stays out of this open's network idle.
        self.routes.track(&net);
        match &self.driver {
            Driver::Chromium(tab) => tab.listen(net).await,
            Driver::Webkit(tab) => Ok(tab.listen(net)),
        }
    }

    /// Answers the requests whose URL matches `route` as it says, from now on in this page,
    /// across its documents; of the page's routes the newest that matches answers. The first
    /// route makes the engine pause every request of the page.
    pub async fn route(&self, route: Arc<Route>) -> Result<(), Stop> {
        let attempt = self.routes.add(route.clone());
        if self.routes.idle() {
            let (sender, paused) = tokio::sync::mpsc::unbounded_channel();
            let (answers, pausing) = match &self.driver {
                Driver::Chromium(tab) => match tab.intercept(sender).await {
                    Ok((answers, pausing)) => (route::Answers::Chromium(answers), pausing),
                    Err(stop) => {
                        self.routes.remove();
                        return Err(stop);
                    }
                },
                Driver::Webkit(tab) => match tab.intercept(sender).await {
                    Ok((answers, pausing)) => (route::Answers::Webkit(answers), pausing),
                    Err(stop) => {
                        self.routes.remove();
                        return Err(stop);
                    }
                },
            };
            self.routes.serve(paused, answers, pausing);
        }
        self.routes.ran(&route, attempt);
        Ok(())
    }
}

/// Opens the page in a fresh tab emulated as `view` and runs `work` on it once it is ready.
/// Starts over, up to three times in all and within the one timeout, when the dev server
/// reloads the page, so `work` may run more than once and should only read the page.
pub async fn visit<'a, T>(
    browser: impl Into<Browser<'a>>,
    load: &Load,
    view: View,
    work: impl AsyncFn(&Page) -> Result<T, Stop>,
) -> Result<Visit<T>> {
    visit_until(browser, load, view, async || std::future::pending().await, work).await
}

/// `visit`, which `stop` ends as soon as it returns, with the error `Stopped`: the page's load
/// and `work` are left where they are and the tab closes.
pub async fn visit_until<'a, T>(
    browser: impl Into<Browser<'a>>,
    load: &Load,
    view: View,
    stop: impl AsyncFn(),
    work: impl AsyncFn(&Page) -> Result<T, Stop>,
) -> Result<Visit<T>> {
    let deadline = Instant::now() + load.timeout;
    let work = async |page: &Page, _: &Watch| work(page).await;
    let browser = browser.into();
    let prelude = Prelude::new(&load.url, load.timeout, &load.setup)?;
    let started = Instant::now();
    retry(browser, view, &load.setup, deadline, async |page| {
        let visit = async {
            let warnings = prelude.run(page, deadline).await?;
            // The load takes in each attempt's tab and setup, and the attempts a reload ended.
            let before = started.elapsed();
            let mut visit = open(page, load, deadline, &work).await?;
            visit.warnings.splice(0..0, warnings);
            visit.timings.load += before;
            Ok(visit)
        };
        // `retry` closes the tab of an attempt that `stop` ended.
        until(visit, &stop).await
    })
    .await
}

/// Runs `work` until `stop` returns, which leaves it where it is and gives the error `Stopped`.
pub async fn until<T>(
    work: impl Future<Output = Result<T, Stop>>,
    stop: &impl AsyncFn(),
) -> Result<T, Stop> {
    let stopped = async { stop().await };
    match futures::future::select(std::pin::pin!(work), std::pin::pin!(stopped)).await {
        futures::future::Either::Left((result, _)) => result,
        futures::future::Either::Right(_) => Err(Stop::Failed(Stopped.into())),
    }
}

/// Returns once `stopped` holds, checked now and each time `woken` wakes its waiters: the
/// `stop` of `until` and `visit_until` for views that a state they share ends.
pub async fn when(woken: &tokio::sync::Notify, stopped: impl Fn() -> bool) {
    loop {
        // Registered before the check, so a wake between the check and the wait is not lost.
        let next = woken.notified();
        if stopped() {
            return;
        }
        next.await;
    }
}

/// The error of a visit that its `stop` ended.
#[derive(Debug)]
pub struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for Stopped {}

/// `[page] setup` for one view's target, resolved once and run in each attempt's fresh tab
/// before the target, when that is http or https.
pub struct Prelude {
    /// The target, which the entries' paths are relative to.
    target: String,
    entries: Vec<(String, Entry)>,
    /// `--timeout`, for messages.
    timeout: Duration,
    /// The entry of a request that an attempt sent and that is not safe to send again.
    sent: Cell<Option<usize>>,
}

enum Entry {
    /// A page, opened and waited for as one without its wait-for, wait-js and pause.
    Visit(Box<Load>),
    /// A `fetch` from the page opened before it: the URL, the init object and whether it is
    /// safe to send again (GET, HEAD and OPTIONS).
    Request(String, serde_json::Value, bool),
}

/// The navigations a setup page may start by itself that kit follows.
const FOLLOWS: usize = 3;

/// The status of the navigation the document shows; 0 when it has none, as a cached one.
const STATUS: &str = "performance.getEntriesByType('navigation')[0]?.responseStatus || 0";

impl Prelude {
    /// The setup's entries, resolved against `target`, which open their pages within
    /// `timeout`; none when the target is not http or https.
    pub fn new(target: &str, timeout: Duration, setup: &Setup) -> Result<Prelude> {
        let mut prelude = Prelude {
            target: target.to_owned(),
            entries: Vec::new(),
            timeout,
            sent: Cell::new(None),
        };
        let base = url::Url::parse(target).ok();
        let Some(base) = base.filter(|base| matches!(base.scheme(), "http" | "https")) else {
            return Ok(prelude);
        };
        let pages = Setup { freeze_scripts: false, before: Vec::new(), ..setup.clone() };
        for entry in &setup.before {
            let label = entry.label();
            let (Before::Visit(path) | Before::Request(Request { request: path, .. })) = entry;
            let url = base.join(path).map_err(|error| {
                usage(format!("[page] setup: {label}: not a path or URL ({error})"))
            })?;
            let entry = match entry {
                Before::Visit(_) => Entry::Visit(Box::new(Load {
                    url: url.into(),
                    wait_for: None,
                    wait_js: None,
                    settle: Settle::Pause(Duration::ZERO),
                    timeout,
                    setup: pages.clone(),
                })),
                Before::Request(Request { method, body, headers, .. }) => {
                    let init = serde_json::json!({
                        "method": method,
                        "body": body,
                        "headers": headers,
                        "credentials": "include",
                    });
                    let safe = ["GET", "HEAD", "OPTIONS"]
                        .iter()
                        .any(|safe| method.eq_ignore_ascii_case(safe));
                    Entry::Request(url.into(), init, safe)
                }
            };
            prelude.entries.push((label, entry));
        }
        Ok(prelude)
    }

    /// Runs the entries in `page` and returns the warnings and the page errors of the pages
    /// they opened, each after the entry. An answer outside 200 to 299, a page that does not
    /// load and a request without an answer by `deadline` fail, naming the entry; a page that
    /// keeps navigating is a reload, which starts the visit over. A request other than GET,
    /// HEAD and OPTIONS is sent once: an attempt after the one that sent it fails instead.
    pub async fn run(&self, page: &Page, deadline: Instant) -> Result<Vec<String>, Stop> {
        if let Some(sent) = self.sent.get() {
            let label = &self.entries[sent].0;
            return Err(Stop::Failed(anyhow!(
                "[page] setup: {label}: kit sent this request in an earlier tab and does not \
                 send it again"
            )));
        }
        page.bound(deadline, self.timeout);
        let mut warnings = Vec::new();
        for (index, (label, entry)) in self.entries.iter().enumerate() {
            let prefix = format!("[page] setup: {label}");
            let fail = |error: anyhow::Error| Stop::Failed(error.context(prefix.clone()));
            // The time the entry gets, which earlier entries may have cut below --timeout.
            let given = deadline.saturating_duration_since(Instant::now());
            let within = match given.as_secs_f64().round() < self.timeout.as_secs_f64() {
                true => format!(
                    "{} (--timeout {}s, less what came before)",
                    seconds(given),
                    self.timeout.as_secs()
                ),
                false => seconds(given),
            };
            let status = match entry {
                Entry::Visit(load) => {
                    let work =
                        async |page: &Page, watch: &Watch| settled(page, watch, deadline).await;
                    match open_with(page, load, deadline, &work, true).await {
                        // A page that never went idle leaves the target no time.
                        Ok(visit) if visit.warnings.iter().any(|warning| busy(warning)) => {
                            let others = visit.warnings.iter().filter(|warning| !busy(warning));
                            let text = std::iter::once(format!(
                                "the network was still busy after {within}"
                            ))
                            .chain(others.cloned())
                            .collect::<Vec<_>>()
                            .join("; ");
                            return Err(fail(anyhow!(text)));
                        }
                        Ok(visit) => {
                            let prefixed = |text: &String| format!("{prefix}: {text}");
                            warnings.extend(visit.warnings.iter().map(prefixed));
                            warnings.extend(visit.errors.iter().map(prefixed));
                            visit.value
                        }
                        Err(Stop::Failed(error)) => return Err(fail(error)),
                        Err(Stop::Reloaded(cause)) => {
                            let cause = cause.unwrap_or_else(|| anyhow!("the page navigated"));
                            return Err(Stop::Reloaded(Some(cause.context(prefix.clone()))));
                        }
                    }
                }
                Entry::Request(url, init, safe) => {
                    let (url, ms) =
                        (serde_json::Value::from(url.as_str()), given.as_millis().max(1));
                    let script = format!(
                        "fetch({url}, Object.assign({init}, {{ signal: AbortSignal.timeout({ms}) }})).then(
  (response) => response.status,
  (error) => {{
    if (error.name === 'TimeoutError') return -1;
    throw error;
  }},
)"
                    );
                    let result = evaluate_reached::<i32>(page, script).await;
                    // A request that may have gone out is not sent again.
                    if !safe && result.as_ref().map_or_else(|(_, reached)| *reached, |_| true) {
                        self.sent.set(Some(index));
                    }
                    match result.map_err(|(stop, _)| stop) {
                        Ok(-1) => return Err(fail(anyhow!("no answer within {within}"))),
                        Ok(status) => status,
                        Err(Stop::Failed(error)) => return Err(fail(error)),
                        Err(stop) => return Err(stop),
                    }
                }
            };
            if status != 0 && !(200..300).contains(&status) {
                return Err(fail(anyhow!("the server answered {status}")));
            }
        }
        // A target that differs from the page shown only by its #fragment is opened anew, so
        // it reflects the setup rather than keeping the setup page's document.
        if !self.entries.is_empty() {
            let shown = page.shown().await.ok();
            if shown.is_some_and(|shown| same_document(&shown.url, &self.target)) {
                page.goto("about:blank", deadline).await.map_err(Stop::Failed)?;
            }
        }
        Ok(warnings)
    }
}

/// Whether a load warning says the network-idle wait ran out of time.
fn busy(warning: &str) -> bool {
    warning.starts_with("the network was still busy after")
}

/// A duration for messages: whole seconds, or milliseconds under one.
fn seconds(time: Duration) -> String {
    match time.as_secs_f64().round() as u64 {
        0 => format!("{}ms", time.as_millis()),
        seconds => format!("{seconds}s"),
    }
}

/// The status of the page a setup entry opened, once the navigations it started by itself,
/// up to `FOLLOWS`, have been followed to a ready document; one still going after them is a
/// reload.
async fn settled(page: &Page, watch: &Watch, deadline: Instant) -> Result<i32, Stop> {
    let mut follows = 0;
    loop {
        match evaluate::<i32>(page, STATUS.into()).await {
            // The frame may show a new document before its events reach kit.
            Ok(status) if watch.pending().is_none() => {
                let shown = page.shown().await.map_err(|unshown| unshown.stop(&watch.load))?;
                let document = watch.document.lock().unwrap().0.clone();
                if Some(shown.document) == document {
                    return Ok(status);
                }
            }
            Ok(_) | Err(Stop::Reloaded(_)) => {}
            Err(stop) => return Err(stop),
        }
        if follows == FOLLOWS {
            let error = anyhow!("the page went on navigating after {FOLLOWS} navigations");
            return Err(Stop::Reloaded(Some(error)));
        }
        follows += 1;
        // The navigation's events may come after the error.
        let until = Instant::now() + Duration::from_millis(500);
        while watch.pending().is_none() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        match watch.follow(page, deadline).await {
            Ok(_) | Err(Stop::Reloaded(_)) => {}
            Err(stop) => return Err(stop),
        }
    }
}

/// Runs `work` in a fresh tab emulated as `view` with `setup`, and starts over in a new tab, up
/// to three times in all and until `deadline`, when the dev server reloads the page.
pub async fn retry<T>(
    browser: Browser<'_>,
    view: View,
    setup: &Setup,
    deadline: Instant,
    work: impl AsyncFn(&Page) -> Result<T, Stop>,
) -> Result<T> {
    let mut attempt = 1;
    loop {
        let page = browser.page(view, setup).await?;
        let result = work(&page).await;
        page.close(browser).await;
        let cause = match result {
            Ok(value) => return Ok(value),
            Err(Stop::Failed(error)) => return Err(error),
            Err(Stop::Reloaded(cause)) => cause,
        };
        if attempt == 3 || Instant::now() >= deadline {
            let reloaded = match attempt {
                1 => "the page reloaded".to_owned(),
                attempts => format!("the page reloaded during each of {attempts} attempts"),
            };
            return Err(match cause {
                Some(error) => error.context(reloaded),
                None => anyhow!(reloaded),
            });
        }
        attempt += 1;
    }
}

/// Opens `load.url` in `page`, waits until it is ready and runs `work` on it. A document other
/// than the one that went idle at the end, or the one `work` followed to, is a reload.
pub async fn open<T>(
    page: &Page,
    load: &Load,
    deadline: Instant,
    work: &impl AsyncFn(&Page, &Watch) -> Result<T, Stop>,
) -> Result<Visit<T>, Stop> {
    open_with(page, load, deadline, work, false).await
}

/// `open`, where with `follows` a navigation while the page gets ready still runs `work`,
/// which follows it, as a setup page's does.
async fn open_with<T>(
    page: &Page,
    load: &Load,
    deadline: Instant,
    work: &impl AsyncFn(&Page, &Watch) -> Result<T, Stop>,
    follows: bool,
) -> Result<Visit<T>, Stop> {
    let started = Instant::now();
    page.bound(deadline, load.timeout);
    let net = Arc::new(Mutex::new(Net::default()));
    let _listening = page.listen(net.clone()).await?;
    let cookies = cookies_for(&load.setup, page.engine(), &load.url).map_err(Stop::Failed)?;
    page.set_cookies(&cookies).await.map_err(Stop::Failed)?;
    // A URL that differs from the shown one only by its #fragment stays in the same document,
    // which sends no lifecycle events and is ready already.
    let shown = page.shown().await.map_err(|unshown| unshown.stop(load))?;
    let same_document = same_document(&shown.url, &load.url);
    // The navigation below is the first document request after these.
    let seen = net.lock().unwrap().requested();
    if same_document {
        // chromiumoxide's goto, and any Page.navigate sent through it, waits for a load that a
        // fragment never brings, so the page moves itself, and the hashchange handlers run.
        let url = serde_json::to_string(&load.url).unwrap_or_default();
        let script = format!(
            "new Promise((resolve) => {{
  const before = location.href;
  addEventListener('hashchange', () => resolve(true), {{ once: true }});
  location.href = {url};
  if (location.href === before) resolve(true);
}})"
        );
        let _: bool = evaluate(page, script).await?;
    } else {
        // The network-idle wait below decides whether the page came: it fails when no document
        // arrived and goes on with a busy page and a warning.
        let opened = page.goto(&load.url, deadline).await;
        opened.map_err(|error| anyhow!("opening {}: {error}", load.bare_url()))?;
    }
    let loaded = Instant::now();
    let watch = Watch {
        load: load.clone(),
        net,
        document: Mutex::new((None, 0)),
        warnings: Mutex::new(Vec::new()),
    };
    let document = if same_document {
        Some(shown.document)
    } else {
        watch.idle(None, seen, deadline, &load.bare_url()).await?
    };
    *watch.document.lock().unwrap() = (document, watch.net.lock().unwrap().requested());
    let idled = Instant::now();
    let ready = match watch.ready(page, deadline, &load.bare_url()).await {
        Ok(()) => watch.freeze(page, deadline).await,
        Err(stop) => Err(stop),
    };
    let timings =
        Timings { load: loaded - started, quiet: idled - loaded, settle: idled.elapsed() };
    // The work after the load gets a --timeout of its own, as a script that waits in the page;
    // a setup page's, which only reads its status, stays within the setup's deadline.
    if !follows {
        page.bound(Instant::now() + load.timeout, load.timeout);
    }
    let value = match ready {
        Ok(()) => work(page, &watch).await,
        Err(Stop::Reloaded(_)) if follows => work(page, &watch).await,
        Err(stop) => Err(stop),
    };
    // The document the frame shows now decides whether a reload replaced the one that went
    // idle; a step may have failed on the new one. The events may still be on their way.
    let reloaded = match page.shown().await {
        Ok(shown) => {
            let document = watch.document.lock().unwrap().0.clone();
            document != Some(shown.document)
        }
        // A step that failed says more than this.
        Err(Unshown::Failed(stop)) => return Err(value.err().unwrap_or(stop)),
        // A renderer that hangs after the work keeps what the work measured, unless the
        // events already showed another document.
        Err(Unshown::Silent(why)) => {
            let reloaded = watch.pending().is_some();
            if !reloaded && value.is_ok() {
                let unsure = "so a reload could not be ruled out";
                watch.warnings.lock().unwrap().push(format!("after kit's work, {why}, {unsure}"));
            }
            reloaded
        }
    };
    if reloaded {
        return Err(Stop::Reloaded(match value {
            Err(Stop::Failed(error) | Stop::Reloaded(Some(error))) => Some(error),
            _ => None,
        }));
    }
    let value = value?;
    // The listener task takes the errors the browser already sent before the list is read.
    tokio::task::yield_now().await;
    let (errors, net_warnings) = {
        let net = watch.net.lock().unwrap();
        (net.errors().to_vec(), net.warnings().to_vec())
    };
    let mut warnings = watch.warnings.into_inner().unwrap();
    warnings.extend(net_warnings);
    Ok(Visit { value, warnings, errors, timings })
}

/// The main frame's documents while a visit's work runs, so that a step that navigates can wait
/// for the next document as `open` waits for the first.
pub struct Watch {
    load: Load,
    net: Arc<Mutex<Net>>,
    /// The document the work runs on, and how many document requests had started by then.
    document: Mutex<(Option<String>, usize)>,
    warnings: Mutex<Vec<String>>,
}

impl Watch {
    /// When the first navigation the work has not followed yet started: a document request of
    /// the main frame, or now for a new document that came without one.
    pub fn pending(&self) -> Option<Instant> {
        let (document, seen) = self.document.lock().unwrap().clone();
        let (requested, current) = {
            let net = self.net.lock().unwrap();
            (net.requested_at(seen), net.current())
        };
        let replaced = current.is_some() && current != document;
        requested.or(replaced.then(Instant::now))
    }

    /// Whether the page announced it is leaving its document within the last `LEAVING` and its
    /// document request has not started yet, as WebKit does before a slow `beforeunload` ends.
    pub fn leaving(&self) -> bool {
        let at = self.net.lock().unwrap().leaving();
        at.is_some_and(|at| at.elapsed() < LEAVING)
    }

    /// Whether a response the page got from `since` on, or since it opened, has a URL and
    /// status `wanted` takes.
    pub fn responded(&self, since: Option<Instant>, wanted: impl Fn(&str, u16) -> bool) -> bool {
        self.net.lock().unwrap().responded(since, wanted)
    }

    /// The URLs and statuses of the last `count` responses the page got from `since` on.
    pub fn last_responses(&self, since: Option<Instant>, count: usize) -> Vec<(String, u16)> {
        self.net.lock().unwrap().last_responses(since, count)
    }

    /// Waits until the document of the pending navigation is ready as after `open`: network
    /// idle, the element to wait for, fonts and the settle. Returns false when no navigation is
    /// pending, or when its requests all ended without a document, as a `mailto:` link, a
    /// download or an answer with no content do. One that failed otherwise is an error.
    pub async fn follow(&self, page: &Page, deadline: Instant) -> Result<bool, Stop> {
        if self.pending().is_none() {
            return Ok(false);
        }
        page.bound(deadline, self.load.timeout);
        let (document, seen) = self.document.lock().unwrap().clone();
        let Some(document) = self.idle(Some(document), seen, deadline, "the new page").await?
        else {
            return Ok(false);
        };
        let requests = self.net.lock().unwrap().requested();
        *self.document.lock().unwrap() = (Some(document), requests);
        self.ready(page, deadline, "the new page").await?;
        Ok(true)
    }

    async fn ready(&self, page: &Page, deadline: Instant, name: &str) -> Result<(), Stop> {
        ready(page, &self.load, deadline, &self.net, &self.warnings, name).await
    }

    /// `--freeze-scripts`, once the page is ready: stops its clock with `clock::pause`, then
    /// waits again for the network, fonts and the settle, since the timers that ran may have
    /// started requests. A page those timers navigated is followed and taken as it is, with its
    /// scripts running and a warning, rather than started over.
    async fn freeze(&self, page: &Page, deadline: Instant) -> Result<(), Stop> {
        if !self.load.setup.freeze_scripts {
            return Ok(());
        }
        let warn = |warning: String| self.warnings.lock().unwrap().push(warning);
        match evaluate::<clock::Paused>(page, clock::pause()).await {
            Ok(paused) if !paused.clock => {
                return Err(Stop::Failed(anyhow!("--freeze-scripts: the page has no clock")));
            }
            Ok(paused) => {
                paused.errors.iter().for_each(|error| warn(format!("page error: {error}")));
                paused.late().into_iter().for_each(warn);
            }
            // The timers navigated while the pause ran; the navigation's events may come late.
            Err(Stop::Reloaded(cause)) => {
                let until = Instant::now() + Duration::from_millis(500);
                while self.pending().is_none() {
                    if Instant::now() >= until {
                        return Err(Stop::Reloaded(cause));
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            Err(stop) => return Err(stop),
        }
        if self.pending().is_none() {
            self.quiet(deadline).await;
        }
        if self.follow(page, deadline).await? {
            warn(format!(
                "--freeze-scripts: the page navigated when its clock moved on to {}s, so kit \
                 took the new page with its scripts running",
                clock::FROZEN_AT / 1000
            ));
            return Ok(());
        }
        settle(page, &self.load, deadline, &self.warnings).await
    }

    /// Waits until no request that network idle counts has been in flight for 500 ms since
    /// now, for 3 s at most and not past `deadline`, so that a long poll or a request that
    /// never ends costs no more; a network still busy then is a warning.
    async fn quiet(&self, deadline: Instant) {
        let start = Instant::now();
        let until = (start + Duration::from_secs(3)).min(deadline.max(start));
        loop {
            let quiet = self.net.lock().unwrap().quiet_since(start);
            if quiet.is_some_and(|quiet| quiet >= net::QUIET) {
                return;
            }
            if Instant::now() >= until {
                let warning = "the network was still busy after --freeze-scripts stopped the clock, \
                               so requests its timers started may be missing";
                self.warnings.lock().unwrap().push(warning.into());
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits for network idle in the document now shown, as `Net::idle` counts it, after the
    /// navigations that started after the first `seen` document requests. After `from`, the
    /// document the work runs on, the document must be another one, and none comes when all
    /// the requests since failed. Those navigations failing with no document of their own
    /// (`Net::failure`) is an error at once, unless it was an abort after `from`.
    async fn idle(
        &self,
        from: Option<Option<String>>,
        seen: usize,
        deadline: Instant,
        name: &str,
    ) -> Result<Option<String>, Stop> {
        loop {
            let (current, idle, failed, failure) = {
                let net = self.net.lock().unwrap();
                let failed = from.as_ref().and_then(|_| net.all_failed_since(seen));
                (net.current(), net.idle(), failed, net.failure(seen))
            };
            // WebKit keeps the old document when a navigation fails, so its failure, unlike
            // Chromium's error page, has no network of its own to wait for.
            if let Some(error) = failure.filter(|error| from.is_none() || !Net::aborted(error)) {
                return Err(Stop::Failed(anyhow!("{name} did not load: {error}")));
            }
            let new = match &from {
                Some(document) if current != *document => true,
                Some(_) => {
                    if let Some(count) = failed {
                        self.document.lock().unwrap().1 = seen + count;
                        return Ok(None);
                    }
                    false
                }
                None => true,
            };
            let late = Instant::now() >= deadline;
            match (current, new, idle, late) {
                (current, true, true, _) => return Ok(current),
                (Some(current), true, false, true) => {
                    let seconds = self.load.timeout.as_secs();
                    let warning = format!("the network was still busy after {seconds}s");
                    self.warnings.lock().unwrap().push(warning);
                    return Ok(Some(current));
                }
                (.., true) => {
                    let seconds = self.load.timeout.as_secs();
                    return Err(Stop::Failed(anyhow!("{name} did not load in {seconds}s")));
                }
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    }
}

/// A cookie as a page gets it: one of the setup's, or of `--auth`'s session file. No type that
/// holds a cookie's value derives Debug, so none can print one.
pub struct Cookie {
    /// The page's URL, whose host the cookie is set for when `domain` is None.
    pub url: String,
    /// The domain a session file gives the cookie, set as Playwright sets it.
    pub domain: Option<String>,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Set on the origins the engine sends Secure cookies to: https, and loopback in Chromium.
    pub secure: bool,
    /// Set for the names Chromium takes only as HttpOnly.
    pub http_only: bool,
    /// Seconds since the epoch; None for a session cookie.
    pub expires: Option<f64>,
    /// Strict, Lax or None, as a session file gives it.
    pub same_site: Option<&'static str>,
}

/// Whether the browser trusts `url`'s origin with Secure cookies: https, or a loopback host.
pub fn trusted_origin(url: &url::Url) -> bool {
    url.scheme() == "https" || url.host().is_some_and(|host| loopback(&host))
}

/// Whether `host` is the machine itself: localhost, a `.localhost` name or a loopback address.
fn loopback(host: &url::Host<impl AsRef<str>>) -> bool {
    match host {
        url::Host::Domain(name) => {
            let name = name.as_ref();
            name == "localhost" || name.ends_with(".localhost")
        }
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    }
}

/// A cookie, path `/`, for the host of the page at `url` in `engine`, with a name and value
/// `from` names in messages. Chromium sends Secure cookies to https and loopback origins, WebKit to https alone, as
/// Playwright sets them; a name with a Secure prefix on another origin exits 2, since the
/// engine refuses or never sends it there.
fn host_cookie(
    from: &str,
    engine: Engine,
    url: &url::Url,
    (name, value): (&str, &str),
    http_only: bool,
) -> Result<Cookie> {
    let secure = match engine {
        Engine::Chromium => trusted_origin(url),
        Engine::Webkit => url.scheme() == "https",
    };
    if !secure && prefixed(name, &SECURE_PREFIXES) {
        let origin = url.origin().ascii_serialization();
        let needs = match engine {
            Engine::Chromium => "https or a loopback host",
            Engine::Webkit => "https under WebKit",
        };
        return Err(usage(format!("{from} needs {needs}, not {origin}")));
    }
    Ok(Cookie {
        url: url.to_string(),
        domain: None,
        path: "/".into(),
        name: name.to_owned(),
        value: value.to_owned(),
        secure,
        http_only: http_only || prefixed(name, &HTTP_ONLY_PREFIXES),
        expires: None,
        same_site: None,
    })
}

/// The setup's cookies for the page at `url` in `engine`, none unless it is http or https, as
/// `host_cookie` makes them. A name `--auth`'s session gives this host already is left to it.
pub fn cookies_for(setup: &Setup, engine: Engine, url: &str) -> Result<Vec<Cookie>> {
    let Ok(parsed) = url::Url::parse(url) else { return Ok(Vec::new()) };
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(Vec::new());
    }
    let own = |(name, _): &&(String, String)| {
        !setup.auth.as_ref().is_some_and(|auth| auth.covers(name, &parsed))
    };
    let cookie = |(name, value): &(String, String)| {
        host_cookie(&format!("[page] cookies: {name}"), engine, &parsed, (name, value), false)
    };
    setup.cookies.iter().filter(own).map(cookie).collect()
}

/// Exits 2 when `engine` would refuse or never send a cookie of the setup on a page at one of
/// `urls`: the browser commands call it before anything else they do. The answer depends on
/// the origin alone, so each origin is checked once.
pub fn check_cookies<'a>(
    setup: &Setup,
    engine: Engine,
    urls: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    let mut origins = HashSet::new();
    for url in urls {
        let origin = url::Url::parse(url).map(|url| url.origin().ascii_serialization());
        if origins.insert(origin.unwrap_or_default()) {
            cookies_for(setup, engine, url)?;
        }
    }
    Ok(())
}

/// The largest device-pixel side a WebKit view takes on Linux.
pub const WEBKIT_SIDE: f64 = 32767.0;

/// What a run asks of its engines, gathered in the plan, so `check` refuses what an engine
/// cannot do before any browser or server starts.
#[derive(Default)]
pub struct Asks {
    /// The views the run opens, the steps' viewport sizes included.
    pub views: Vec<View>,
    pub clip: Option<[f64; 4]>,
    /// The flags and steps only Chromium has, as their messages name them.
    pub chromium_only: Vec<String>,
    /// The route steps that answer with a 3xx status.
    pub redirects: Vec<String>,
}

/// A size or ratio in a message, to three decimals without trailing zeros: 0.3, not
/// 0.30000000000000004.
fn pixels(value: f64) -> String {
    let text = format!("{value:.3}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Exits 2 when one of `engines` cannot do what `asks` holds, naming every such ask.
pub fn check(engines: &[Engine], asks: &Asks) -> Result<()> {
    if !engines.contains(&Engine::Webkit) {
        return Ok(());
    }
    let mut problems: Vec<String> = Vec::new();
    let mut note = |problem: String| {
        if !problems.contains(&problem) {
            problems.push(problem);
        }
    };
    let whole = |value: f64| (value - value.round()).abs() < 1e-6;
    let list = |values: [f64; 4]| values.map(pixels).join(",");
    if let Some(clip) = asks.clip {
        let given = list(clip);
        // A clip fractional in CSS pixels is the one mistake, whatever the dpr makes of it.
        let fractional = !clip.iter().all(|&value| whole(value));
        if fractional {
            note(format!("--clip {given}: WebKit takes whole CSS pixels"));
        }
        for view in &asks.views {
            let device = clip.map(|value| value * view.dpr);
            if !fractional && !device.iter().all(|&value| whole(value)) {
                note(format!(
                    "--clip {given} at dpr {} is {} device pixels: WebKit takes whole ones",
                    pixels(view.dpr),
                    list(device)
                ));
            }
            if !crate::tools::MAC && device[2..].iter().any(|&side| side > WEBKIT_SIDE) {
                note(format!(
                    "--clip {given} at dpr {} is {}x{} device pixels, past the {WEBKIT_SIDE} \
                     WebKit takes on Linux",
                    pixels(view.dpr),
                    pixels(device[2]),
                    pixels(device[3])
                ));
            }
        }
    }
    if !crate::tools::MAC {
        for view in &asks.views {
            let [width, height] = [view.width, view.height].map(|side| f64::from(side) * view.dpr);
            if width > WEBKIT_SIDE || height > WEBKIT_SIDE {
                note(format!(
                    "a {}x{} view at dpr {} is {}x{} device pixels, past the {WEBKIT_SIDE} \
                     WebKit takes on Linux",
                    view.width,
                    view.height,
                    pixels(view.dpr),
                    pixels(width),
                    pixels(height)
                ));
            }
        }
    }
    for what in &asks.chromium_only {
        note(format!("{what} works on Chromium only, not with --engine webkit"));
    }
    for step in &asks.redirects {
        note(format!("{step}: WebKit cannot answer a request with a 3xx redirect"));
    }
    match problems.is_empty() {
        true => Ok(()),
        false => Err(usage(problems.join("; "))),
    }
}

/// Whether opening `url` from `shown` is a fragment navigation within the document, as Chromium
/// decides it: a #fragment in `url` and the same URL otherwise.
fn same_document(shown: &str, url: &str) -> bool {
    let (Ok(mut shown), Ok(mut url)) = (url::Url::parse(shown), url::Url::parse(url)) else {
        return false;
    };
    if url.fragment().is_none() {
        return false;
    }
    shown.set_fragment(None);
    url.set_fragment(None);
    shown == url
}

/// The steps once the network is idle: Chromium's error page, the element to wait for, fonts
/// and the settle. `name` is the page in messages.
async fn ready(
    page: &Page,
    load: &Load,
    deadline: Instant,
    net: &Mutex<Net>,
    warnings: &Mutex<Vec<String>>,
    name: &str,
) -> Result<(), Stop> {
    // A navigation that fails after chromiumoxide stopped waiting shows Chromium's error page,
    // which is empty in the headless shell, so the error comes from the Network events.
    let location: String = evaluate(page, "location.href".into()).await?;
    if location.starts_with("chrome-error:") {
        let error = net.lock().unwrap().navigation_error();
        let error = error.map(|error| format!(": {error}")).unwrap_or_default();
        return Err(Stop::Failed(anyhow!("{name} did not load{error}")));
    }
    if let Some(selector) = &load.wait_for {
        // A page that never goes idle has used the timeout up; the element still gets 5 s.
        let until = deadline.max(Instant::now() + Duration::from_secs(5));
        wait_visible(page, None, selector, until).await?;
    }
    if let Some(expression) = &load.wait_js {
        let until = deadline.max(Instant::now() + Duration::from_secs(5));
        wait_true(page, expression, until).await?;
    }
    settle(page, load, deadline, warnings).await
}

/// The end of `ready`: fonts, then `load.settle`.
async fn settle(
    page: &Page,
    load: &Load,
    deadline: Instant,
    warnings: &Mutex<Vec<String>>,
) -> Result<(), Stop> {
    // A font request that never ends holds fonts.ready; the work goes on with a warning.
    let fonts = evaluate(page, "document.fonts.ready.then(() => true)".into());
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(5));
    match tokio::time::timeout(left, fonts).await {
        Ok(loaded) => {
            let _: bool = loaded?;
        }
        Err(_) => warnings.lock().unwrap().push("fonts were still loading".into()),
    }
    match load.settle {
        Settle::Pause(pause) => tokio::time::sleep(pause).await,
        Settle::Still => {
            // The script ends itself at `PAUSE`. A page too busy to answer by `STILL_BOUND` goes
            // on as after the fixed pause, once kit has told the script to stop; a script that
            // failed in the page makes the fixed pause kit used to make instead.
            let start = Instant::now();
            let script = format!("{STILL}({})", PAUSE.as_millis());
            let still = evaluate::<Option<bool>>(page, script);
            match tokio::time::timeout(STILL_BOUND, still).await {
                Ok(still) => {
                    if still?.is_none() {
                        tokio::time::sleep(PAUSE.saturating_sub(start.elapsed())).await;
                    }
                }
                Err(_) => {
                    let stop = "globalThis[Symbol.for('kit.still.stop')]?.(), true";
                    let stop = evaluate::<bool>(page, stop.into());
                    let _ = tokio::time::timeout(Duration::from_millis(100), stop).await;
                }
            }
        }
    }
    Ok(())
}

/// How long kit waits for `STILL`, which ends itself at `PAUSE`, before it goes on without it.
const STILL_BOUND: Duration = PAUSE.saturating_add(Duration::from_millis(200));

/// `Settle::Still`, a function of the most milliseconds it waits: resolves to true once no
/// finite animation or transition on the document's timeline runs, no element or text changed,
/// the window did not scroll and every HTML element's layout box stayed where it was, for two
/// frames in a row, to false when the time ran out first or kit stopped it, and to null when
/// it failed. An infinite animation, a scroll-driven one, a transform (which leaves the layout
/// box alone) and SVG geometry do not hold it. Frames, timers and time come from the browser's
/// own `requestAnimationFrame`, `setTimeout` and `performance`, which kit's clock keeps in
/// `builtins` when it replaces them. A timer ends the wait at the bound even when no frame
/// comes, and `globalThis[Symbol.for('kit.still.stop')]()` ends it at once.
const STILL: &str = "(async (most) => {
  let observer;
  let timer;
  const builtins = globalThis.__pwClock?.builtins ?? globalThis;
  const key = Symbol.for('kit.still.stop');
  let stop;
  try {
    let over = false;
    const end = new Promise((resolve) => {
      timer = builtins.setTimeout(resolve, most);
      stop = resolve;
    });
    globalThis[key] = stop;
    end.then(() => (over = true));
    const frame = () =>
      Promise.race([new Promise((resolve) => builtins.requestAnimationFrame(resolve)), end]);
    const moving = () =>
      document.getAnimations().some((animation) => {
        if (animation.playState !== 'running') return false;
        if (!(animation.timeline instanceof DocumentTimeline)) return false;
        return animation.effect?.getComputedTiming().endTime !== Infinity;
      });
    const layout = () => {
      const root = document.documentElement;
      let hash = 0;
      const add = (value) => (hash = (Math.imul(hash, 31) + Math.round(value * 4)) | 0);
      [root?.scrollWidth ?? 0, root?.scrollHeight ?? 0, scrollX, scrollY].forEach(add);
      for (const node of document.querySelectorAll('*')) {
        if (!(node instanceof HTMLElement)) continue;
        [node.offsetLeft, node.offsetTop, node.offsetWidth, node.offsetHeight].forEach(add);
      }
      return hash;
    };
    let changed = false;
    observer = new MutationObserver(() => (changed = true));
    const all = { subtree: true, childList: true, attributes: true, characterData: true };
    observer.observe(document, all);
    let last = layout();
    let still = 0;
    while (true) {
      await frame();
      if (over) return false;
      const now = layout();
      still = changed || moving() || now !== last ? 0 : still + 1;
      [changed, last] = [false, now];
      if (still === 2) return true;
    }
  } catch {
    return null;
  } finally {
    builtins.clearTimeout(timer);
    observer?.disconnect();
    if (globalThis[key] === stop) delete globalThis[key];
  }
})";

/// `shown(node)`: whether an element is visible, as Playwright's `visible` state: a box that is
/// not empty and no `visibility: hidden`. An element with `display: contents` has no box, and
/// is visible when a child element is or a child text has a box.
pub const SHOWN: &str = "  const shown = (node) => {
    const style = getComputedStyle(node);
    if (style.display === 'contents') {
      return [...node.childNodes].some((child) => {
        if (child.nodeType === Node.ELEMENT_NODE) return shown(child);
        if (child.nodeType !== Node.TEXT_NODE) return false;
        const range = node.ownerDocument.createRange();
        range.selectNode(child);
        const box = range.getBoundingClientRect();
        return box.width > 0 && box.height > 0;
      });
    }
    const box = node.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && style.visibility !== 'hidden';
  };";

/// `up(node)`, an element's parent in the composed tree: its parent element, or the host of the
/// shadow root it tops. `deep(css)`: the elements that match a selector list, the document's
/// matches first, as `querySelectorAll` gives them, then those in open shadow roots, as
/// Playwright's CSS engine finds them: a descendant combinator and `>` go up the composed tree
/// (`x-form button`), while `+` and `~` stay inside one tree. A selector kit cannot split
/// gives the document's matches only and sets `unsearched`, a note for the failure message.
pub const DEEP: &str = r#"  const up = (node) => node.parentElement ?? node.parentNode?.host ?? null;
  let unsearched = null;
  const deep = (css) => {
    const found = [...document.querySelectorAll(css)];
    // Each complex selector as its compounds, each with the combinator before it.
    const lists = [];
    let steps = [];
    let part = '';
    let how = null;
    let depth = 0;
    let quote = null;
    const push = () => {
      if (part) steps.push({ css: part, how });
      if (part) how = null;
      part = '';
    };
    for (let at = 0; at < css.length; at++) {
      const char = css[at];
      if (char === '\\') {
        // A hex escape takes up to six digits and one space after them.
        const hex = /^[0-9a-fA-F]{1,6}\s?/.exec(css.slice(at + 1));
        const length = hex ? hex[0].length : 1;
        part += css.slice(at, at + 1 + length);
        at += length;
        continue;
      }
      if (quote) {
        if (char === quote) quote = null;
      } else if (char === '"' || char === "'") {
        quote = char;
      } else if (char === '[' || char === '(') {
        depth++;
      } else if (char === ']' || char === ')') {
        depth--;
      } else if (!depth && char === ',') {
        push();
        lists.push(steps);
        [steps, how] = [[], null];
        continue;
      } else if (!depth && /\s/.test(char)) {
        push();
        if (steps.length && !how) how = ' ';
        continue;
      } else if (!depth && '>+~'.includes(char)) {
        push();
        how = char;
        continue;
      }
      part += char;
    }
    push();
    lists.push(steps);
    try {
      for (const steps of lists) {
        if (!steps.length) throw new Error('an empty selector in the list');
        for (const step of steps) document.documentElement.matches(step.css);
      }
    } catch (error) {
      unsearched = `kit could not split ${css} to search open shadow roots: ${error.message}`;
      return found;
    }
    // Whether a node matches the compounds up to `index`, each answer kept for the call.
    const memo = lists.map((steps) => steps.map(() => new Map()));
    const fits = (node, index, list) => {
      const seen = memo[list][index];
      if (!seen.has(node)) seen.set(node, test(node, index, list));
      return seen.get(node);
    };
    const test = (node, index, list) => {
      const steps = lists[list];
      if (!node.matches(steps[index].css)) return false;
      if (index === 0) return true;
      const how = steps[index].how;
      if (how === '>' || how === '+') {
        const next = how === '>' ? up(node) : node.previousElementSibling;
        return !!next && fits(next, index - 1, list);
      }
      const next = how === '~' ? (at) => at.previousElementSibling : up;
      for (let at = next(node); at; at = next(at)) {
        if (fits(at, index - 1, list)) return true;
      }
      return false;
    };
    const last = lists.map((steps) => steps[steps.length - 1].css).join(', ');
    const walk = (root) => {
      for (const node of root.querySelectorAll('*')) {
        if (!node.shadowRoot) continue;
        for (const match of node.shadowRoot.querySelectorAll(last)) {
          if (lists.some((steps, list) => fits(match, steps.length - 1, list))) found.push(match);
        }
        walk(node.shadowRoot);
      }
    };
    walk(document);
    return found;
  };"#;

/// Waits until an element that matches `selector`, in the document or an open shadow root, is
/// visible, as `SHOWN` says. With `watch` it stops once a navigation starts, so that it does not
/// wait on a page kit has not followed yet.
pub async fn wait_visible(
    page: &Page,
    watch: Option<&Watch>,
    selector: &str,
    deadline: Instant,
) -> Result<(), Stop> {
    let quoted = serde_json::to_string(selector).unwrap_or_default();
    let script = format!(
        "(() => {{
{SHOWN}
{DEEP}
  return [deep({quoted}).some(shown), unsearched];
}})()"
    );
    let mut unsearched = None;
    let seen = poll(page, watch, &script, deadline, |(visible, note): (bool, Option<String>)| {
        unsearched = note;
        visible
    });
    if seen.await? {
        return Ok(());
    }
    let note = unsearched.map(|note| format!(" ({note})")).unwrap_or_default();
    Err(Stop::Failed(anyhow!("{selector} did not become visible{note}")))
}

/// `--wait-js`: waits until `expression` is truthy, awaiting a promise it gives, and calling a
/// function it gives and awaiting the result. An exception it throws fails the wait at once.
async fn wait_true(page: &Page, expression: &str, deadline: Instant) -> Result<(), Stop> {
    let expression = expression.trim_end_matches(|char: char| char == ';' || char.is_whitespace());
    // Only a plain function with no parameters is called, so `window.Chart` or `window.Stripe`
    // stays a value; a call that throws leaves the function, which is truthy.
    let script = format!(
        "(async () => {{\nlet value = await ({expression}\n);\n\
         const plain = typeof value === 'function' && value.length === 0\n\
         && !/^class\\b/.test(Function.prototype.toString.call(value));\n\
         if (plain) {{ try {{ value = await value(); }} catch {{}} }}\nreturn !!value;\n}})()"
    );
    let truthy = poll(page, None, &script, deadline, |truthy: bool| truthy).await;
    match truthy.map_err(|stop| match stop {
        Stop::Failed(error) => Stop::Failed(error.context(format!("--wait-js {expression}"))),
        stop => stop,
    })? {
        true => Ok(()),
        false => Err(Stop::Failed(anyhow!("--wait-js {expression} stayed false"))),
    }
}

/// Evaluates `script` every 100 ms until `done` takes its value, and gives true then; gives
/// false once `deadline` passes, also when an evaluation that never ends holds it. With `watch`
/// it stops once a navigation starts, so that it does not wait on a page kit has not followed.
pub async fn poll<T: DeserializeOwned>(
    page: &Page,
    watch: Option<&Watch>,
    script: &str,
    deadline: Instant,
    mut done: impl FnMut(T) -> bool,
) -> Result<bool, Stop> {
    loop {
        if watch.is_some_and(|watch| watch.pending().is_some()) {
            return Err(Stop::Reloaded(None));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        // Each evaluation gets 100 ms at least, so one runs even past the deadline.
        let left = left.max(Duration::from_millis(100));
        let Ok(value) = tokio::time::timeout(left, evaluate::<T>(page, script.to_owned())).await
        else {
            return Ok(false);
        };
        if done(value?) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Evaluates an expression in the page's current document and returns its value.
pub async fn evaluate<T: DeserializeOwned>(page: &Page, expression: String) -> Result<T, Stop> {
    evaluate_reached(page, expression).await.map_err(|(stop, _)| stop)
}

/// `evaluate`, whose error also says whether the script may have run: false when the message
/// never left kit or Chromium had no context to run it in, true when, for one, the page
/// navigated while it ran.
pub async fn evaluate_reached<T: DeserializeOwned>(
    page: &Page,
    expression: String,
) -> Result<T, (Stop, bool)> {
    evaluate_reached_as(page, expression, false).await
}

/// `evaluate` as from a user gesture in WebKit, which lets only such a script use the clipboard.
pub async fn evaluate_as_user<T: DeserializeOwned>(
    page: &Page,
    expression: String,
) -> Result<T, Stop> {
    evaluate_reached_as(page, expression, true).await.map_err(|(stop, _)| stop)
}

/// `evaluate_reached`, as from a user gesture in WebKit when `gesture` says so; Chromium's
/// clipboard permission needs none.
pub async fn evaluate_reached_as<T: DeserializeOwned>(
    page: &Page,
    expression: String,
    gesture: bool,
) -> Result<T, (Stop, bool)> {
    let value = page.evaluate_as(expression, gesture).await?;
    serde_json::from_value(value)
        .map_err(|error| (Stop::Failed(anyhow!("unexpected script result: {error}")), true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_chromium_refuses_exit_2_before_the_browser() {
        let read = |cookies: &str| toml::from_str::<PageConfig>(&format!("cookies = {cookies}"));
        let long = format!("{{ a = \"{}\" }}", "x".repeat(4096));
        let refused = [
            "{ \"a b \" = \"v\" }",
            "{ \"a=b\" = \"v\" }",
            "{ a = \"v\\tw\" }",
            "{ a = \"v\\u007f\" }",
            &long,
            "{ \"\" = \"\" }",
            "{ \"\" = \"a=b\" }",
            "{ \"\" = \"__host-x\" }",
        ];
        for cookies in refused {
            assert!(read(cookies).is_err(), "{cookies} was taken");
        }
        // Chromium 1248 takes Unicode controls and spaces, at the ends too.
        for cookies in ["{ \"a b\" = \"\\u00a0v w\\u0085\" }", "{ \"\\u00a0a\" = \"v\" }"] {
            assert!(read(cookies).is_ok(), "{cookies} was refused");
        }
        let config =
            read("{ \"__Secure-a\" = \"v\", \"__HTTP-b\" = \"v\", \"\" = \"v\" }").unwrap();
        let setup = Setup { cookies: config.cookies, ..Setup::default() };
        let error = cookies_for(&setup, Engine::Chromium, "http://example.test/a").err().unwrap();
        assert!(crate::output::is_usage(&error));
        let cookies = cookies_for(&setup, Engine::Chromium, "http://127.0.0.1:4321/").unwrap();
        let flags: Vec<_> =
            cookies.iter().map(|cookie| (cookie.secure, cookie.http_only)).collect();
        assert_eq!(flags, [(true, false), (true, true), (true, false)]);
    }

    #[test]
    fn selectors_with_scheme_marker_do_not_look_like_targets() {
        for target in [
            "https://example.com/",
            "http://localhost:4321/pricing",
            "file:///tmp/page.html",
            "about:blank",
            "data:text/html,<h1>hi</h1>",
            "localhost:4321/pricing",
            "/pricing",
            "./page.html",
            "../page.html",
        ] {
            assert!(looks_like_target(target), "{target} should look like a target");
        }
        for selector in [
            r#"a[href^="https://"]"#,
            r#"a[href*="://"]"#,
            r#"[src^='http://']"#,
            "://",
            "123://foo",
            "data:hover",
            "main",
            ".card",
        ] {
            assert!(!looks_like_target(selector), "{selector} must not look like a target");
        }
    }
}
