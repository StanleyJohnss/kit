//! `kit site check --live URL`: a production site over HTTP, as search engines and link
//! previews meet it: the redirects to it, its certificate, robots.txt, the sitemap, and each
//! page's noindex and Open Graph image. `kit site status` shares its client, redirects and
//! certificates.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use reqwest::Method;
use reqwest::blocking::{Client, Response};
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use url::Url;

use super::expect::Expect;
use super::{
    MAX_SITEMAPS, Report, SITEMAPS, SiteConfig, bare, body, capped, locs, moved, read,
    sitemap_text, sitemaps_cut,
};
use crate::origin::Origin;
use crate::process;

/// Redirects from http:// or the www twin to the site; a longer chain is a problem.
const MOST_HOPS: usize = 2;

/// A certificate that expires within this many days is a warning: automatic renewal starts
/// with 30 days left, so it has been failing for two weeks by then.
pub(super) const EXPIRING_DAYS: u64 = 14;

/// Pages or URLs fetched at once.
const PARALLEL: usize = 8;

/// The sitemap pages checked by default.
pub const MAX_PAGES: usize = 1000;

/// The part of robots.txt read: Google leaves out what follows the first 500 KiB.
const ROBOTS_BYTES: u64 = 500 << 10;

/// The most a page may hold, Googlebot's limit on HTML.
const PAGE_BYTES: u64 = 15 << 20;

/// Each redirect's status and the URL that gave it.
pub(super) type Hops = Vec<(u16, Url)>;

/// What each Open Graph image URL gave, fetched once however many pages name it.
type Images = Mutex<HashMap<Url, Arc<OnceLock<Option<String>>>>>;

/// The client, which follows no redirects so each hop is seen, the site and `--timeout`.
struct Live<'a> {
    client: Client,
    site: Url,
    timeout: Duration,
    /// The most sitemap pages to check.
    most: usize,
    /// The headers for the site's host over https.
    origin: &'a Origin,
    /// The `[[site.expect]]` rules.
    rules: &'a [Expect],
}

/// The pages of the sitemaps read, each once, moved onto the site; `early` when an index's
/// sitemaps were read only until `most` were in.
#[derive(Default)]
struct Gathered {
    urls: Vec<Url>,
    seen: HashSet<Url>,
    early: bool,
}

/// The reports, in order: http:// and the www twin, robots.txt, the sitemaps, the pages, the
/// first `most` of a sitemap's, and the `[[site.expect]]` rules. A certificate that expires
/// soon is a warning on the first report of an https:// URL on its host. `settings` gives
/// `indexable` and the rules.
pub fn check<'a>(
    site: &Url,
    origin: &'a Origin,
    listed: &[Url],
    settings: &'a SiteConfig,
    most: usize,
    timeout: Duration,
    locale: Option<&crate::page::Locale>,
) -> Result<Vec<Report>> {
    let (client, certificates) = client(origin, &origin.verifier()?, timeout, locale, false)?;
    let rules = &settings.expect;
    let indexable = settings.indexable.unwrap_or(true);
    let live = Live { client, site: site.clone(), timeout, most, origin, rules };
    let mut reports = reports(&live, site, listed, indexable)?;
    if process::interrupted() != 0 {
        anyhow::bail!("interrupted");
    }
    if let Some((ip, first)) = origin.ip().zip(reports.first_mut()) {
        first.notes.push(format!("origin {} at {ip}", origin.host()));
    }
    let expiry = certificates.expiry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    for (host, (expires, date)) in expiry.iter() {
        let days = days_left(*expires);
        let report = reports.iter_mut().find(|report| on_host(&report.url, host));
        if let Some(report) = report.filter(|_| days < EXPIRING_DAYS) {
            let warning = format!("certificate for {host} expires on {date}, in {days} days");
            report.warnings.push(warning);
        }
    }
    Ok(reports)
}

/// A client that follows no redirects, through origin mode's pin, and the certificates it
/// checks. `trust` is `Origin::verifier()`'s, built once for every client of a run. A `fresh`
/// client opens a connection, with a full handshake, for each request, so every request's
/// certificate is checked.
pub(super) fn client(
    origin: &Origin,
    trust: &Trust,
    timeout: Duration,
    locale: Option<&crate::page::Locale>,
    fresh: bool,
) -> Result<(Client, Arc<Certificates>)> {
    let mut builder = super::http(timeout, locale)?.redirect(Policy::none());
    if fresh {
        builder = builder.pool_max_idle_per_host(0);
    }
    let builder = origin.client(builder)?;
    // The platform's verifier, as reqwest's own, with --cacert's roots: a certificate that is
    // expired or for another host fails the request.
    let (platform, provider) = trust.clone();
    let (expiry, last) = (Mutex::default(), Mutex::default());
    let certificates = Arc::new(Certificates { platform, expiry, last });
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(certificates.clone())
        .with_no_client_auth();
    // A resumed session skips the check, and rustls keys sessions by name alone, so another
    // port of a host could pass without its certificate seen.
    if fresh {
        tls.resumption = rustls::client::Resumption::disabled();
    }
    Ok((builder.tls_backend_preconfigured(tls).build()?, certificates))
}

/// Whole days from now until the Unix time `expires`, 0 once it has passed.
fn days_left(expires: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    expires.saturating_sub(now) / 86_400
}

/// `work` on each item, PARALLEL items at a time, the results in the items' order. A signal
/// caught for a dev server kit started ends the work early, leaving the rest out.
pub(super) fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = thread::scope(|scope| {
        let worker = || {
            let mut done = Vec::new();
            while process::interrupted() == 0 {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(at) else { return done };
                done.push((at, work(item)));
            }
            done
        };
        let workers: Vec<_> = (0..PARALLEL.min(items.len())).map(|_| scope.spawn(worker)).collect();
        let joined = workers.into_iter().map(|worker| worker.join());
        joined
            .flat_map(|done| done.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
            .collect()
    });
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

/// `method` on `url`, with origin mode's headers when they go to it.
pub(super) fn send(
    client: &Client,
    origin: &Origin,
    method: Method,
    url: &Url,
) -> Result<Response, String> {
    let mut request = client.request(method, url.clone());
    if let Some(headers) = origin.headers(url) {
        request = request.headers(headers.clone());
    }
    let response = request.send();
    response.map_err(|error| format!("did not load: {:#}", anyhow::Error::from(error)))
}

/// Where `follow` stopped: the error, the redirects followed before it and the URL it was at.
pub(super) struct Stopped {
    pub error: String,
    pub hops: Hops,
    pub at: Url,
}

/// Follows redirects by hand with `method`, 10 at most: the URL that answered, its response
/// and each redirect's status and URL. `asked` sees each URL after its request.
pub(super) fn follow(
    client: &Client,
    origin: &Origin,
    method: &Method,
    url: &Url,
    asked: &mut dyn FnMut(&Url),
) -> Result<(Url, Response, Hops), Box<Stopped>> {
    let stopped = |error, hops, at| Err(Box::new(Stopped { error, hops, at }));
    let mut url = url.clone();
    let mut hops = Vec::new();
    loop {
        let response = send(client, origin, method.clone(), &url);
        asked(&url);
        let response = match response {
            Ok(response) => response,
            Err(error) => return stopped(error, hops, url),
        };
        let status = response.status().as_u16();
        if !response.status().is_redirection() {
            return Ok((url, response, hops));
        }
        let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
        let Some(next) = location.and_then(|location| url.join(location).ok()) else {
            let error =
                format!("did not load: status {status} at {} without a Location", bare(&url));
            return stopped(error, hops, url);
        };
        hops.push((status, url));
        if hops.len() > 10 {
            return stopped("did not load: more than 10 redirects".into(), hops, next);
        }
        url = next;
    }
}

/// Whether URL is https:// on HOST, the TLS server name: whatever the port, and with an IPv6
/// literal's brackets.
fn on_host(url: &str, host: &str) -> bool {
    let Ok(url) = Url::parse(url) else { return false };
    let name = url.host_str().unwrap_or_default();
    url.scheme() == "https" && name.trim_start_matches('[').trim_end_matches(']') == host
}

fn reports(live: &Live, site: &Url, listed: &[Url], indexable: bool) -> Result<Vec<Report>> {
    let mut reports: Vec<Report> = live.entries().iter().map(|from| live.entry(from)).collect();
    let (mut robots, named) = live.robots(indexable);
    // Nothing else answers when robots.txt did not load.
    let reached = robots.status.is_some();
    // The pages a sitemap would list are unknown then; those listed and the rules are counted.
    let counts = [(listed.len(), "page", "pages"), (live.rules.len(), "rule", "rules")];
    let skipped: Vec<String> = counts
        .iter()
        .filter(|(count, _, _)| !reached && *count > 0)
        .map(|&(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
        .collect();
    if !skipped.is_empty() {
        let line = format!("{} not checked (robots.txt did not load)", skipped.join(" and "));
        robots.warnings.push(line);
    }
    reports.push(robots);
    if !reached {
        return Ok(reports);
    }
    let (mut gathered, mut reported) = (Gathered::default(), false);
    let candidates = match named.is_empty() {
        true => SITEMAPS.iter().map(|path| site.join(path)).collect::<Result<_, _>>()?,
        false => named.clone(),
    };
    for url in candidates {
        let mut report = Report::new(url.as_str());
        let found = live.sitemap(&url, &mut report, true, &mut gathered);
        // Without a Sitemap line kit looks at the usual paths and reports the one it finds, or
        // one that did not load at all.
        if !named.is_empty() || found || report.status.is_none() {
            reports.push(report);
            reported = true;
            if named.is_empty() && found {
                break;
            }
        }
    }
    if named.is_empty() && !reported && indexable {
        let mut report = Report::new(site.join(SITEMAPS[0])?.as_str());
        report.problems.push(format!("no sitemap, here or at {}", SITEMAPS[1]));
        reports.push(report);
    }
    let (mut urls, cut) = match listed.is_empty() {
        true => {
            let early = gathered.early;
            let mut urls = gathered.urls;
            let cut = capped(&mut urls, live.most, early, &bare(site));
            (urls, cut)
        }
        false => (listed.to_vec(), None),
    };
    if urls.is_empty() {
        urls.push(site.clone());
    }
    if let Some(cut) = &cut {
        eprintln!("kit: {cut}");
    }
    // The warning goes on the first page's report, as in the browser check.
    let first = reports.len();
    reports.extend(live.pages(&urls, indexable));
    if let Some((cut, report)) = cut.zip(reports.get_mut(first)) {
        report.warnings.push(cut);
    }
    // One after another in kit.toml's order: a POST may change what a later rule meets, and a
    // rate limit counts each request. A signal ends them early, as it ends the pages.
    let rules = live.rules.iter().take_while(|_| process::interrupted() == 0);
    reports.extend(rules.map(|rule| live.expect(rule)));
    Ok(reports)
}

impl Live<'_> {
    /// The pages' reports, in order, PARALLEL pages at a time.
    fn pages(&self, urls: &[Url], indexable: bool) -> Vec<Report> {
        let images = Images::default();
        parallel(urls, |url| self.page(url, indexable, &images))
    }

    fn get(&self, url: &Url) -> Result<Response, String> {
        self.send(Method::GET, url)
    }

    fn send(&self, method: Method, url: &Url) -> Result<Response, String> {
        send(&self.client, self.origin, method, url)
    }

    fn follow(&self, url: &Url) -> Result<(Url, Response, Hops), String> {
        let followed = follow(&self.client, self.origin, &Method::GET, url, &mut |_| {});
        followed.map_err(|stopped| stopped.error)
    }

    /// http:// on the site's host, and the www twin when its name resolves. Under a wildcard,
    /// such as *.github.io or *.netlify.app, every name resolves and the hosting's certificate
    /// does not cover www, so `www.HOST` counts only when a made-up name beside it does not
    /// resolve; a note says when it is left out.
    fn entries(&self) -> Vec<Url> {
        let Some(host) = self.site.domain().filter(|host| host.contains('.')) else {
            return vec![];
        };
        let (twin, www) = match host.strip_prefix("www.") {
            Some(bare) => (bare.to_owned(), false),
            None => (format!("www.{host}"), true),
        };
        let resolves = |name: &str| resolves(name, self.timeout);
        let mut urls: Vec<Url> = Url::parse(&format!("http://{host}/")).into_iter().collect();
        if !resolves(&twin) {
            return urls;
        }
        let made_up = format!("kit-no-such-host.{host}");
        if www && resolves(&made_up) {
            eprintln!("kit: {twin} not checked: {made_up} resolves too, as under a wildcard");
        } else {
            urls.extend(Url::parse(&format!("https://{twin}/")));
        }
        urls
    }

    /// An address people type should reach the site over https, in a permanent redirect or
    /// two.
    fn entry(&self, from: &Url) -> Report {
        let mut report = Report::new(from.as_str());
        let (end, response, hops) = match self.follow(from) {
            Ok(followed) => followed,
            Err(problem) => {
                report.problems.push(problem);
                return report;
            }
        };
        let site = self.site.origin().ascii_serialization();
        if hops.is_empty() {
            report.problems.push(format!(
                "status {} without a redirect to {site}",
                response.status().as_u16()
            ));
        } else if end.origin() != self.site.origin() {
            report.problems.push(format!("redirects to {end}, off {site}"));
        } else if !response.status().is_success() {
            report.problems.push(format!("status {} at {end}", response.status().as_u16()));
        }
        for (status, url) in &hops {
            if matches!(status, 302 | 303 | 307) {
                report.problems.push(format!("temporary redirect {status} at {url}"));
            }
        }
        if hops.len() > MOST_HOPS {
            let chain: Vec<String> = hops.iter().map(|(_, url)| url.to_string()).collect();
            report.problems.push(format!(
                "{} redirects: {} -> {end}",
                hops.len(),
                chain.join(" -> ")
            ));
        }
        report
    }

    /// robots.txt: it answers, lets every crawler in when the site is indexable, and names the
    /// sitemaps, which it returns. A report without a status did not load.
    fn robots(&self, indexable: bool) -> (Report, Vec<Url>) {
        let url = self.site.join("/robots.txt").expect("a path joins an https URL");
        let mut report = Report::new(url.as_str());
        let response = match self.follow(&url) {
            Ok((_, response, _)) => response,
            Err(problem) => {
                report.problems.push(problem);
                return (report, vec![]);
            }
        };
        let status = response.status().as_u16();
        report.status = Some(status);
        if status != 200 {
            if indexable {
                report.problems.push(format!("status {status}"));
            }
            return (report, vec![]);
        }
        let (text, over) = match read(response, ROBOTS_BYTES) {
            Ok(read) => read,
            Err(error) => {
                report.problems.push(format!("reading the body: {error}"));
                return (report, vec![]);
            }
        };
        let mut text = String::from_utf8_lossy(&text).into_owned();
        if over {
            // The line the limit cuts is left out as well.
            text.truncate(text.rfind(['\n', '\r']).map_or(0, |at| at + 1));
            report
                .warnings
                .push("over 500 KiB: what follows is left out, as Google leaves it out".to_owned());
        }
        let (mut agents, mut rules, mut blocked, mut sitemaps) = (vec![], false, false, vec![]);
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once(':') else { continue };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            match key.as_str() {
                // Consecutive User-agent lines open a group, and its rules follow.
                "user-agent" => {
                    if rules {
                        agents.clear();
                        rules = false;
                    }
                    agents.push(value.to_owned());
                }
                "sitemap" => {
                    if Url::parse(value).is_err() {
                        report.problems.push(format!("Sitemap {value}: not an absolute URL"));
                    }
                    sitemaps.extend(url.join(value));
                }
                _ => {
                    rules = true;
                    blocked |= key == "disallow" && value == "/" && agents.iter().any(|a| a == "*");
                }
            }
        }
        if indexable && blocked {
            report.problems.push("Disallow: / for every crawler".into());
        }
        if indexable && sitemaps.is_empty() {
            report.problems.push("no Sitemap line".into());
        }
        (report, sitemaps)
    }

    /// Gathers the pages of a sitemap, or of the sitemaps an index lists until `most` are in,
    /// and returns whether there is a sitemap at `url`. Its problems go to `report`.
    fn sitemap(
        &self,
        url: &Url,
        report: &mut Report,
        index: bool,
        gathered: &mut Gathered,
    ) -> bool {
        let response = match self.follow(url) {
            Ok((_, response, _)) => response,
            Err(problem) => {
                report.problems.push(problem);
                return false;
            }
        };
        let status = response.status().as_u16();
        report.status.get_or_insert(status);
        // A nested sitemap's problems name it.
        let at = if index { String::new() } else { format!("{url}: ") };
        if status != 200 {
            report.problems.push(format!("{at}status {status}"));
            return false;
        }
        let xml = match sitemap_text(response) {
            Ok(xml) => xml,
            Err(error) => {
                report.problems.push(format!("{at}{error:#}"));
                return false;
            }
        };
        // An index lists sitemaps, not other indexes.
        if !xml.contains("<urlset") && !(index && xml.contains("<sitemapindex")) {
            report.problems.push(format!("{at}not a sitemap"));
            return false;
        }
        let locs = locs(&xml);
        let off: Vec<&String> = locs.iter().filter(|loc| !self.on_site(loc)).collect();
        if let Some(first) = off.first() {
            let more =
                if off.len() > 1 { format!(" and {} more", off.len() - 1) } else { String::new() };
            report.problems.push(format!("{at}off the site: {first}{more}"));
        }
        if locs.is_empty() {
            report.problems.push(format!("{at}lists no pages"));
        }
        if !(index && xml.contains("<sitemapindex")) {
            // A loc that is not a URL is reported above as off the site.
            for url in locs.iter().filter_map(|loc| moved(&self.site, loc).ok()) {
                if gathered.seen.insert(url.clone()) {
                    gathered.urls.push(url);
                }
            }
            return true;
        }
        if let Some(cut) = sitemaps_cut(&bare(url), locs.len()) {
            eprintln!("kit: {cut}");
            report.warnings.push(cut);
        }
        let read = locs.len().min(MAX_SITEMAPS);
        for (at, loc) in locs.iter().take(read).enumerate() {
            if gathered.seen.len() >= self.most {
                gathered.early = true;
                let left = read - at;
                report.warnings.push(format!(
                    "{left} sitemaps were not read after --max-pages pages, so they are unchecked"
                ));
                break;
            }
            if let Some(nested) = Url::parse(loc).ok().filter(|_| self.on_site(loc)) {
                self.sitemap(&nested, report, false, gathered);
            }
        }
        true
    }

    /// A `[[site.expect]]` rule's path, asked once with its method and no redirect followed.
    fn expect(&self, rule: &Expect) -> Report {
        let joined = self.site.join(&rule.path);
        let mut report =
            Report::new(&joined.as_ref().map_or(rule.path.clone(), |url| bare(url).into()));
        report.rule = true;
        report.method = (rule.method != Method::GET).then(|| rule.method.to_string());
        let url = match joined {
            Ok(url) => url,
            Err(error) => {
                report.problems.push(format!("{} does not join {}: {error}", rule.path, self.site));
                return report;
            }
        };
        match self.send(rule.method.clone(), &url) {
            Ok(response) => {
                let status = response.status().as_u16();
                report.status = Some(status);
                report.problems = rule.problems(status, response.headers());
            }
            Err(problem) => report.problems.push(problem),
        }
        report
    }

    fn on_site(&self, loc: &str) -> bool {
        Url::parse(loc).is_ok_and(|url| url.origin() == self.site.origin())
    }

    /// A page as crawlers see it: 200 without a redirect, noindex as the site wants it, and
    /// an Open Graph image that loads. `images` holds what each image URL gave.
    fn page(&self, url: &Url, indexable: bool, images: &Images) -> Report {
        let mut report = Report::new(url.as_str());
        let response = match self.get(url) {
            Ok(response) => response,
            Err(problem) => {
                report.problems.push(problem);
                return report;
            }
        };
        let status = response.status();
        report.status = Some(status.as_u16());
        if status.is_redirection() {
            let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
            report.problems.push(format!("redirects to {}", location.unwrap_or("nowhere")));
            return report;
        }
        if status.as_u16() != 200 {
            report.problems.push(format!("status {}", status.as_u16()));
            return report;
        }
        let header = response.headers().get_all("x-robots-tag").iter();
        let header: Vec<&str> = header.filter_map(|value| value.to_str().ok()).collect();
        let header = (!header.is_empty()).then(|| header.join(", "));
        let html = match body(response, PAGE_BYTES) {
            Ok(html) => String::from_utf8_lossy(&html).into_owned(),
            Err(error) => {
                report.problems.push(format!("{error:#}"));
                return report;
            }
        };
        let robots = [("X-Robots-Tag", header), ("meta robots", meta(&html, "name", "robots"))];
        let noindex = robots.iter().find_map(|(source, value)| {
            let value = value.as_deref()?;
            let lower = value.to_ascii_lowercase();
            (lower.contains("noindex") || lower.split(',').any(|part| part.trim() == "none"))
                .then(|| format!("{source} {value:?}"))
        });
        match noindex {
            Some(found) if indexable => report.problems.push(format!("noindex: {found}")),
            None if !indexable => {
                report.problems.push("indexable: no noindex in meta robots or X-Robots-Tag".into())
            }
            _ => {}
        }
        let Some(src) = meta(&html, "property", "og:image") else {
            report.problems.push("og:image: none".into());
            return report;
        };
        let Ok(image) = Url::parse(&src) else {
            report.problems.push(format!("og:image {src}: not an absolute URL"));
            return report;
        };
        let once = {
            let mut images = images.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            images.entry(image.clone()).or_default().clone()
        };
        // Another page may be fetching the same image; get_or_init waits for it.
        if let Some(problem) = once.get_or_init(|| self.image(&image)) {
            report.problems.push(format!("og:image {src}: {problem}"));
        }
        report
    }

    /// What is wrong with an Open Graph image, if anything: it should load as an image.
    fn image(&self, url: &Url) -> Option<String> {
        let response = match self.follow(url) {
            Ok((_, response, _)) => response,
            Err(problem) => return Some(problem),
        };
        if !response.status().is_success() {
            return Some(format!("status {}", response.status().as_u16()));
        }
        let kind = response.headers().get(CONTENT_TYPE).and_then(|value| value.to_str().ok());
        match kind.unwrap_or("no type") {
            kind if kind.starts_with("image/") => None,
            kind => Some(format!("{kind}, not an image")),
        }
    }
}

/// The platform's certificate check, which also notes when each host's certificate expires:
/// reqwest gives no certificate of a request through the proxy tunnel.
#[derive(Debug)]
pub(super) struct Certificates {
    platform: Arc<rustls_platform_verifier::Verifier>,
    /// Each host, the Unix time its certificate expires and that day as YYYY-MM-DD.
    expiry: Mutex<HashMap<String, (u64, String)>>,
    /// The host of the certificate checked last and its expiry, until `take_last`.
    last: Mutex<Option<(String, (u64, String))>>,
}

/// The platform's verifier with --cacert's roots, and its crypto provider.
pub(super) type Trust =
    (Arc<rustls_platform_verifier::Verifier>, Arc<rustls::crypto::CryptoProvider>);

impl Certificates {
    /// The day the certificate checked since the last call expires, as YYYY-MM-DD, and the
    /// whole days left until then, when it was HOST's (an IPv6 address without brackets). A
    /// client that sends one request at a time on a connection of its own learns this way the
    /// certificate of each request's host and port.
    pub(super) fn take_last(&self, host: &str) -> Option<(String, u64)> {
        let mut last = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let (name, (expires, date)) = last.take()?;
        name.eq_ignore_ascii_case(host).then(|| (date, days_left(expires)))
    }
}

impl ServerCertVerifier for Certificates {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.platform.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if let Some(expires) = not_after(end_entity) {
            let name = server_name.to_str().into_owned();
            let mut expiry = self.expiry.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            expiry.insert(name.clone(), expires.clone());
            drop(expiry);
            let mut last = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            *last = Some((name, expires));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.platform.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.platform.supported_verify_schemes()
    }
}

/// When a DER certificate expires: the Unix time of its notAfter and that day as YYYY-MM-DD.
fn not_after(certificate: &[u8]) -> Option<(u64, String)> {
    let (_, certificate, _) = element(certificate)?;
    let (_, mut fields, _) = element(certificate)?;
    // An explicit version, then the serial number, the signature algorithm and the issuer.
    if fields.first() == Some(&0xa0) {
        fields = element(fields)?.2;
    }
    for _ in 0..3 {
        fields = element(fields)?.2;
    }
    let (_, validity, _) = element(fields)?;
    let (_, _, after) = element(validity)?;
    let (tag, time, _) = element(after)?;
    let time = std::str::from_utf8(time).ok()?;
    // UTCTime has two digits of the year, 1950 to 2049; GeneralizedTime has four.
    let time = match tag {
        0x17 if time < "50" => format!("20{time}"),
        0x17 => format!("19{time}"),
        0x18 => time.to_owned(),
        _ => return None,
    };
    let part = |range: Range<usize>| time.get(range);
    let date = format!("{}-{}-{}", part(0..4)?, part(4..6)?, part(6..8)?);
    let clock = format!("{}:{}:{}", part(8..10)?, part(10..12)?, part(12..14)?);
    Some((crate::sessions::seconds(&format!("{date}T{clock}"))?, date))
}

/// The DER element at the start of `der`: its tag, its contents and what follows it.
fn element(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = der.split_first()?;
    let (&length, rest) = rest.split_first()?;
    let (length, rest) = match length {
        0..=0x7f => (usize::from(length), rest),
        0x81..=0x84 => {
            let (bytes, rest) = rest.split_at_checked(usize::from(length - 0x80))?;
            (bytes.iter().fold(0, |sum, &byte| sum << 8 | usize::from(byte)), rest)
        }
        _ => return None,
    };
    let (contents, rest) = rest.split_at_checked(length)?;
    Some((tag, contents, rest))
}

/// Whether `name` resolves within `timeout`.
fn resolves(name: &str, timeout: Duration) -> bool {
    matches!(address(name, timeout), Ok(Some(_)))
}

/// The first address the local resolver gives `name`, none when it does not resolve, or an
/// error when the lookup took longer than `timeout`. getaddrinfo has no timeout of its own, so
/// it runs on a thread that is left behind when it takes too long.
pub(super) fn address(
    name: &str,
    timeout: Duration,
) -> Result<Option<IpAddr>, mpsc::RecvTimeoutError> {
    let (send, receive) = mpsc::channel();
    let name = name.to_owned();
    thread::spawn(move || {
        let mut found = (name.as_str(), 443).to_socket_addrs().ok();
        send.send(found.as_mut().and_then(Iterator::next).map(|address| address.ip()))
    });
    receive.recv_timeout(timeout)
}

/// The `content` of the first `<meta>` whose attribute `key` is `value` in any case, with its
/// `&amp;`s decoded.
fn meta(html: &str, key: &str, value: &str) -> Option<String> {
    // ASCII lowercasing keeps every byte where it was.
    let lower = html.to_ascii_lowercase();
    for (at, _) in lower.match_indices("<meta") {
        let tag = &html[at + 5..];
        let attributes = attributes(&tag[..tag.find('>').unwrap_or(tag.len())]);
        if attributes.iter().any(|(name, found)| name == key && found.eq_ignore_ascii_case(value)) {
            let content = attributes.into_iter().find(|(name, _)| name == "content");
            return content.map(|(_, content)| content.replace("&amp;", "&"));
        }
    }
    None
}

/// The attributes inside a tag, names lowercased, values without their quotes.
fn attributes(tag: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        let end = rest.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(rest.len());
        if end == 0 {
            return found;
        }
        let name = rest[..end].to_ascii_lowercase();
        rest = rest[end..].trim_start();
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            let (text, left) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    after[1..].split_once(quote).unwrap_or((&after[1..], ""))
                }
                _ => after.split_at(after.find(char::is_whitespace).unwrap_or(after.len())),
            };
            value = text.to_owned();
            rest = left;
        }
        found.push((name, value));
    }
}
