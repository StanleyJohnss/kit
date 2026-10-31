//! The hidden `kit webkit-check URL...`: opens pages one after another in a WebKit tab emulated
//! as the flags say, as the browser commands open theirs, and prints each one's title, the
//! value of `--js`, and the load's warnings. It tries WebKit in the page layer until `--engine`
//! comes, and goes then.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::Serialize;
use serde_json::Value;

use crate::browser::{self, View};
use crate::output::{self, usage};
use crate::page::{self, Engine, Launch, Load, Page, Setup, Stop, Watch, clock};
use crate::shot;
use crate::{Ctx, slot, tools};

#[derive(clap::Args)]
pub struct Args {
    /// The pages to open, one after another in the same tab.
    #[arg(required = true)]
    urls: Vec<String>,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 800)]
    height: u32,
    /// Device pixel ratio [default: 2 under 600 px wide, else 1].
    #[arg(long)]
    dpr: Option<f64>,
    /// A phone: touch, a fixed layout and the iPhone's user agent.
    #[arg(long)]
    mobile: bool,
    #[arg(long)]
    dark: bool,
    #[arg(long)]
    reduced_motion: bool,
    #[command(flatten)]
    time: clock::Time,
    /// An expression to evaluate in each page once it is ready; its value prints as JSON.
    #[arg(long, value_name = "EXPR")]
    js: Option<String>,
    /// A script added to the tab before the URL of the same place, in place of the one added
    /// before the URL before it, as a clock step replaces the last one's.
    #[arg(long, value_name = "JS")]
    script: Vec<String>,
    /// A steps file whose leading `route` steps the tab gets before the first page; the
    /// other steps are left out.
    #[arg(long, value_name = "FILE")]
    routes: Option<PathBuf>,
    /// Seconds the whole check may take: the browser slot, WebKit's start and the pages' loads.
    #[arg(long, default_value_t = 30, value_name = "SECONDS")]
    timeout: u64,
}

#[derive(Serialize)]
struct Checked {
    webkit: String,
    answered_ms: u128,
    pages: Vec<Opened>,
    /// The route steps that answered no request.
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Opened {
    url: String,
    title: String,
    /// From the navigation until the page was ready: network idle, fonts.
    ready_ms: u128,
    value: Option<Value>,
    warnings: Vec<String>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    for url in &args.urls {
        url::Url::parse(url).map_err(|error| usage(format!("{url}: {error}")))?;
    }
    browser::check_sizes(&[args.width], args.height)?;
    browser::check_dpr(args.dpr)?;
    let view = View::new(args.width, args.height, args.dpr, args.mobile, args.dark);
    if args.script.len() > args.urls.len() {
        let (scripts, urls) = (args.script.len(), args.urls.len());
        let urls = if urls == 1 { "1 URL".to_owned() } else { format!("{urls} URLs") };
        return Err(usage(format!("--script: {scripts} given for {urls}, one per URL at most")));
    }
    let setup = page::setup(ctx.project.as_ref(), Some(args.reduced_motion), &args.time)?;
    page::check_cookies(&setup, Engine::Webkit, args.urls.iter().map(String::as_str))?;
    let routes = match &args.routes {
        Some(path) => Some(shot::read_steps(path, "--routes", &args.urls[0], false, false)?),
        None => None,
    };
    let leading = routes.as_ref().map_or(&[][..], |steps| &steps.leading[..]);
    let all = routes.as_ref().map_or(&[][..], |steps| &steps.routes[..]);
    // A leading route WebKit cannot answer, a redirect, exits 2 before WebKit starts; the
    // later steps never run here.
    let mut asks = page::Asks { views: vec![view], ..Default::default() };
    for (number, shown, route) in all {
        if route.redirects() && leading.iter().any(|first| Arc::ptr_eq(first, route)) {
            asks.redirects.push(format!("step {number} ({shown})"));
        }
    }
    page::check(&[Engine::Webkit], &asks)?;
    let tallies: Vec<_> = all.iter().map(|(.., route)| route.tally()).collect();
    let found = tools::webkit().map_err(output::missing)?;
    let timeout = Duration::from_secs(args.timeout);
    let deadline = output::deadline(timeout)?;
    let _slot = slot::browser(timeout)?;
    let started = Instant::now();
    let launch = Launch::Webkit(&found, deadline);
    let (answered, pages) = page::run(launch, async |browser| {
        let answered = started.elapsed();
        let pages = page::retry(browser, view, &setup, deadline, async |page| {
            // What the routes did in the attempt kit dropped does not count.
            for ((.., route), tally) in all.iter().zip(&tallies) {
                route.rewind(*tally);
            }
            for route in leading {
                page.route(route.clone()).await?;
            }
            open(page, &args, &setup, timeout, deadline).await
        });
        anyhow::Ok((answered, pages.await?))
    })??;
    let unused =
        routes.iter().flat_map(|steps| &steps.routes).filter_map(|(number, shown, route)| {
            let tally = route.tally();
            (tally.ran && tally.hits == 0)
                .then(|| format!("step {number} ({shown}): answered no request"))
        });
    let checked = Checked {
        webkit: tools::webkit_build(&found.path).unwrap_or(found.source),
        answered_ms: answered.as_millis(),
        pages,
        warnings: unused.collect(),
    };
    if ctx.json {
        return output::print_json(&checked);
    }
    println!("WebKit {} answered in {} ms", checked.webkit, checked.answered_ms);
    for page in &checked.pages {
        println!("{} {:?}  ready in {} ms", page.url, page.title, page.ready_ms);
        if let Some(value) = &page.value {
            println!("  {value}");
        }
        for warning in &page.warnings {
            println!("  warning: {warning}");
        }
    }
    for warning in &checked.warnings {
        println!("warning: {warning}");
    }
    Ok(())
}

/// Opens each URL in `page` as the browser commands do, and reads the URL the page shows, its
/// title and `--js`.
async fn open(
    page: &Page,
    args: &Args,
    setup: &Setup,
    timeout: Duration,
    deadline: Instant,
) -> Result<Vec<Opened>, Stop> {
    let read = async |page: &Page, _: &Watch| {
        let title: String = page::evaluate(page, "document.title".into()).await?;
        let value = match &args.js {
            Some(js) => Some(page::evaluate::<Value>(page, js.clone()).await?),
            None => None,
        };
        Ok((title, value))
    };
    let mut pages = Vec::new();
    let mut added: Option<String> = None;
    for (index, url) in args.urls.iter().enumerate() {
        if let Some(script) = args.script.get(index) {
            let id = page.add_script(script.clone()).await?;
            if let Some(old) = added.replace(id) {
                page.remove_script(&old).await?;
            }
        }
        let load = Load {
            url: url.clone(),
            wait_for: None,
            wait_js: None,
            settle: Duration::ZERO,
            timeout,
            setup: setup.clone(),
        };
        let loading = Instant::now();
        let visit = page::open(page, &load, deadline, &read).await?;
        let ((title, value), mut warnings) = (visit.value, visit.warnings);
        warnings.extend(visit.errors);
        pages.push(Opened {
            url: page.url().await.unwrap_or_else(|| url.clone()),
            title,
            ready_ms: loading.elapsed().as_millis(),
            value,
            warnings,
        });
    }
    Ok(pages)
}
