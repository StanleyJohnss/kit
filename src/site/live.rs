//! `kit site check --live URL`: a production site over HTTP, as search engines and link
//! previews meet it: the redirects to it, its certificate, robots.txt, the sitemap, and each
//! page's noindex and Open Graph image.

use std::collections::{HashMap, HashSet};
use std::net::ToSocketAddrs;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::Result;
use reqwest::blocking::{Client, Response};
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;
use url::Url;

use super::{Report, SITEMAPS, joined, locs, moved};

/// Redirects from http:// or the www twin to the site; a longer chain is a problem.
const MOST_HOPS: usize = 2;

/// Each redirect's status and the URL that gave it.
type Hops = Vec<(u16, Url)>;

/// The client, which follows no redirects so each hop is seen, the site and `--timeout`.
struct Live {
    client: Client,
    site: Url,
    timeout: Duration,
}

/// The reports, in order: http:// and the www twin, robots.txt, the sitemaps, the pages.
pub fn check(
    site: &Url,
    listed: &[String],
    indexable: bool,
    timeout: Duration,
) -> Result<Vec<Report>> {
    // reqwest checks each certificate: one that is expired or for another host fails the
    // request.
    let client = super::http(timeout).redirect(Policy::none()).build()?;
    let live = Live { client, site: site.clone(), timeout };
    let mut reports: Vec<Report> = live.entries().iter().map(|from| live.entry(from)).collect();
    let (robots, named) = live.robots(indexable);
    // Nothing else answers when robots.txt did not load.
    let reached = robots.status.is_some();
    reports.push(robots);
    if !reached {
        return Ok(reports);
    }
    let (mut pages, mut reported) = (Vec::new(), false);
    let candidates = match named.is_empty() {
        true => SITEMAPS.iter().map(|path| site.join(path)).collect::<Result<_, _>>()?,
        false => named.clone(),
    };
    for url in candidates {
        let mut report = Report::new(url.as_str());
        let listed = live.sitemap(&url, &mut report, true);
        // Without a Sitemap line kit looks at the usual paths and reports the one it finds, or
        // one that did not load at all.
        let found = listed.is_some();
        if !named.is_empty() || found || report.status.is_none() {
            pages.extend(listed.unwrap_or_default());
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
    let mut urls = match listed.is_empty() {
        // A loc that is not a URL is reported with the sitemap as off the site.
        true => pages.iter().filter_map(|loc| moved(site, loc).ok()).collect(),
        false => joined(site, listed)?,
    };
    if urls.is_empty() {
        urls.push(site.clone());
    }
    let mut seen = HashSet::new();
    let mut images = HashMap::new();
    for url in urls.into_iter().filter(|url| seen.insert(url.clone())) {
        reports.push(live.page(&url, indexable, &mut images));
    }
    Ok(reports)
}

impl Live {
    fn get(&self, url: &Url) -> Result<Response, String> {
        let response = self.client.get(url.clone()).send();
        response.map_err(|error| format!("did not load: {:#}", anyhow::Error::from(error)))
    }

    /// Follows redirects by hand, 10 at most: the URL that answered, its response and each
    /// redirect's status and URL.
    fn follow(&self, url: &Url) -> Result<(Url, Response, Hops), String> {
        let mut url = url.clone();
        let mut hops = Vec::new();
        loop {
            let response = self.get(&url)?;
            let status = response.status().as_u16();
            if !response.status().is_redirection() {
                return Ok((url, response, hops));
            }
            let location = response.headers().get(LOCATION).and_then(|value| value.to_str().ok());
            let next = location.and_then(|location| url.join(location).ok());
            let next =
                next.ok_or_else(|| format!("status {status} at {url} without a Location"))?;
            hops.push((status, url));
            if hops.len() > 10 {
                return Err("more than 10 redirects".into());
            }
            url = next;
        }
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
        let text = response.text().unwrap_or_default();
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

    /// The page URLs of a sitemap and of the sitemaps an index lists, or None when there is no
    /// sitemap at `url`. Its problems go to `report`.
    fn sitemap(&self, url: &Url, report: &mut Report, index: bool) -> Option<Vec<String>> {
        let response = match self.follow(url) {
            Ok((_, response, _)) => response,
            Err(problem) => {
                report.problems.push(problem);
                return None;
            }
        };
        let status = response.status().as_u16();
        report.status.get_or_insert(status);
        let xml = response.text().unwrap_or_default();
        // A nested sitemap's problems name it.
        let at = if index { String::new() } else { format!("{url}: ") };
        if status != 200 {
            report.problems.push(format!("{at}status {status}"));
            return None;
        }
        if !xml.contains("<urlset") && !xml.contains("<sitemapindex") {
            report.problems.push(format!("{at}not a sitemap"));
            return None;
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
            return Some(locs);
        }
        let mut pages = Vec::new();
        for loc in &locs {
            let nested = Url::parse(loc).ok().filter(|_| self.on_site(loc));
            pages.extend(
                nested.and_then(|nested| self.sitemap(&nested, report, false)).unwrap_or_default(),
            );
        }
        Some(pages)
    }

    fn on_site(&self, loc: &str) -> bool {
        Url::parse(loc).is_ok_and(|url| url.origin() == self.site.origin())
    }

    /// A page as crawlers see it: 200 without a redirect, noindex as the site wants it, and
    /// an Open Graph image that loads. `images` holds what each image URL gave.
    fn page(
        &self,
        url: &Url,
        indexable: bool,
        images: &mut HashMap<Url, Option<String>>,
    ) -> Report {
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
        let html = response.text().unwrap_or_default();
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
        if let Some(problem) = images.entry(image).or_insert_with_key(|image| self.image(image)) {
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

/// Whether `name` resolves within `timeout`. getaddrinfo has no timeout of its own, so it runs
/// on a thread that is left behind when it takes too long.
fn resolves(name: &str, timeout: Duration) -> bool {
    let (send, receive) = mpsc::channel();
    let name = name.to_owned();
    thread::spawn(move || send.send((name.as_str(), 443).to_socket_addrs().is_ok()));
    receive.recv_timeout(timeout).unwrap_or(false)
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
