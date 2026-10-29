//! `kit site check`: every page of a site, from `[page] pages` in kit.toml or the sitemap, at
//! three widths and checked the way the projects' smoke tests check them: the response, page
//! and console errors, sideways overflow, and the text (dashes, forbidden words, identical
//! blocks, header links to missing anchors).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Ctx;
use crate::browser::{self, View};
use crate::output::{missing, print_json, short, usage};
use crate::page::{self, Load, evaluate};
use crate::{probe, slot, tools};

/// The checks of one width: a function of `{forbidden}` that returns `Checked`.
const CHECKS: &str = include_str!("site.js");

/// Desktop and the two phone widths the projects' tests use.
const WIDTHS: [u32; 3] = [1440, 390, 360];

/// The problems a page prints; `--json` has all of them.
const SHOWN: usize = 20;

/// Where kit looks for the pages without `[page] pages`: Astro writes the index only.
const SITEMAPS: [&str; 2] = ["/sitemap.xml", "/sitemap-index.xml"];

#[derive(clap::Subcommand)]
pub enum Command {
    /// Check every page of a site: the response, errors, sideways overflow and the text.
    Check(Args),
}

#[derive(clap::Args)]
pub struct Args {
    /// The site, such as localhost:4321 or https://example.com.
    target: String,
    /// Seconds to wait for a browser slot, a sitemap, and each page and its network idle.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// `[site]` in kit.toml: the settings of `kit site check`; the pages are `[page] pages`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteConfig {
    /// Words the visible text must not hold, matched whole and in any case.
    #[serde(default)]
    forbidden: Vec<String>,
}

/// What the script finds at one width.
#[derive(Deserialize)]
struct Checked {
    /// 0 when the browser does not know it.
    status: u16,
    /// Where the page ended up after redirects, without the fragment.
    url: String,
    problems: Vec<String>,
}

/// One page and what its widths found, each problem and warning once.
#[derive(Serialize)]
struct Report {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    problems: Vec<String>,
    warnings: Vec<String>,
}

pub fn run(ctx: &Ctx, Command::Check(args): Command) -> Result<()> {
    let target = page::target_url(&args.target)?;
    let base = Url::parse(&target).ok().filter(|url| matches!(url.scheme(), "http" | "https"));
    let base =
        base.ok_or_else(|| usage(format!("{}: not an http:// or https:// URL", args.target)))?;
    let config = ctx.project.as_ref().map(|project| &project.config);
    let listed = config.map_or(&[][..], |config| &config.page.pages);
    let forbidden = config.map_or(&[][..], |config| &config.site.forbidden);
    let timeout = Duration::from_secs(args.timeout);
    let urls = pages(&base, listed, timeout)?;
    let script = format!("({CHECKS})({})", serde_json::json!({ "forbidden": forbidden }));
    let init_scripts = page::init_scripts(ctx.project.as_ref());
    let chromium = tools::chromium().map_err(missing)?;
    let slot = slot::browser(timeout)?;
    let reports = browser::run(&chromium.path, timeout, &[], async |browser| {
        let mut reports = Vec::new();
        for url in &urls {
            let load = Load {
                url: url.to_string(),
                wait_for: None,
                settle: page::SETTLE,
                timeout,
                init_scripts: init_scripts.clone(),
            };
            let mut report =
                Report { url: url.to_string(), status: None, problems: vec![], warnings: vec![] };
            for width in WIDTHS {
                let view = View::new(width, 900, None, false, false);
                let visit = page::visit(browser, &load, view, async |page| {
                    let checked: Checked = evaluate(page, script.clone()).await?;
                    Ok((checked, probe::overflow(page).await?))
                });
                let visit = match visit.await {
                    Ok(visit) => visit,
                    Err(error) => {
                        report.problems.push(format!("{width} did not load: {error:#}"));
                        break;
                    }
                };
                let (checked, overflow) = visit.value;
                if report.status.is_none() && checked.status != 0 {
                    report.status = Some(checked.status);
                    if checked.status != 200 {
                        report.problems.push(format!("status {}", checked.status));
                    }
                }
                // A page that is missing or failing logs its own load as a console error too,
                // with the URL it ended up at after redirects.
                let own = [format!("({url})"), format!("({})", checked.url)];
                let failed = report.status.is_some_and(|status| status != 200);
                let errors = visit.errors.into_iter().filter(|error| {
                    !failed || !own.iter().any(|own| error.ends_with(own.as_str()))
                });
                let found = overflow.map(|line| format!("{width} {line}"));
                for problem in errors.chain(checked.problems).chain(found) {
                    once(&mut report.problems, problem);
                }
                for warning in visit.warnings {
                    once(&mut report.warnings, warning);
                }
            }
            reports.push(report);
        }
        reports
    })?;
    drop(slot);
    print(ctx.json, &base, &reports)?;
    let failing = reports.iter().filter(|report| !report.problems.is_empty()).count();
    if failing > 0 {
        bail!("problems on {failing} of {} pages", reports.len());
    }
    Ok(())
}

fn once(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// The pages to check: `[page] pages`, else the sitemap's pages moved onto `base`, else `base`
/// alone.
fn pages(base: &Url, listed: &[String], timeout: Duration) -> Result<Vec<Url>> {
    if !listed.is_empty() {
        let join = |path: &String| {
            base.join(path).map_err(|_| usage(format!("[page] pages: {path} is not a path")))
        };
        return listed.iter().map(join).collect();
    }
    // ring, a smaller build than reqwest's default provider, aws-lc. reqwest takes the proxy
    // from the proxy variables and leaves out the hosts in NO_PROXY.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder().timeout(timeout).build()?;
    let fetch = |url: &Url| -> Result<Option<String>> {
        let response = client.get(url.clone()).send().with_context(|| format!("fetching {url}"))?;
        if !response.status().is_success() {
            return Ok(None);
        }
        Ok(Some(response.text().with_context(|| format!("reading {url}"))?))
    };
    for path in SITEMAPS {
        let sitemap = base.join(path)?;
        let Some(xml) = fetch(&sitemap)? else { continue };
        // A site that answers every path with its HTML page has no sitemap there.
        if !xml.contains("<urlset") && !xml.contains("<sitemapindex") {
            continue;
        }
        let mut found = locs(&xml);
        // An index lists sitemaps, which list the pages.
        if xml.contains("<sitemapindex") {
            let mut pages = Vec::new();
            for loc in found {
                let url = moved(base, &loc)?;
                let xml = fetch(&url)?.ok_or_else(|| anyhow!("{url}: no sitemap there"))?;
                pages.extend(locs(&xml));
            }
            found = pages;
        }
        let mut urls: Vec<Url> = Vec::new();
        for loc in found {
            let url = moved(base, &loc)?;
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        if urls.is_empty() {
            bail!("{sitemap} lists no pages");
        }
        return Ok(urls);
    }
    eprintln!("kit: no sitemap at {}: checking {base} alone", base.join(SITEMAPS[0])?);
    Ok(vec![base.clone()])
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

/// Each page's problems, the first SHOWN of them, and its warnings; or JSON.
fn print(json: bool, base: &Url, reports: &[Report]) -> Result<()> {
    if json {
        return print_json(&reports);
    }
    for report in reports {
        // Paths are shorter than URLs; a page on another host keeps its URL.
        let page = report.url.strip_prefix(base.origin().ascii_serialization().as_str());
        let page = page.filter(|path| path.starts_with('/')).unwrap_or(&report.url);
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
    }
    Ok(())
}
