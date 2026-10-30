//! The hidden `kit webkit-check URL...`: opens pages one after another in a WebKit tab emulated
//! as the flags say, and prints each one's title and the value of `--js`. It tries the WebKit
//! driver until the page layer drives WebKit, and goes when `--engine` comes.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::Value;

use super::Tab;
use crate::browser::{self, View};
use crate::output::{self, usage};
use crate::page::{self, Stop, clock};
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
    /// An expression to evaluate in each page once it has loaded; its value prints as JSON.
    #[arg(long, value_name = "EXPR")]
    js: Option<String>,
    /// Seconds the whole check may take: the browser slot, WebKit's start and the pages' loads.
    #[arg(long, default_value_t = 30, value_name = "SECONDS")]
    timeout: u64,
}

#[derive(Serialize)]
struct Checked {
    webkit: String,
    answered_ms: u128,
    pages: Vec<Opened>,
}

#[derive(Serialize)]
struct Opened {
    url: String,
    title: String,
    loaded_ms: u128,
    value: Option<Value>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    for url in &args.urls {
        url::Url::parse(url).map_err(|error| usage(format!("{url}: {error}")))?;
    }
    browser::check_sizes(&[args.width], args.height)?;
    if args.dpr.is_some_and(|dpr| !(0.25..=8.0).contains(&dpr)) {
        return Err(usage("the device pixel ratio must be 0.25 to 8"));
    }
    let view = View::new(args.width, args.height, args.dpr, args.mobile, args.dark);
    let setup = page::setup(None, Some(args.reduced_motion), &args.time)?;
    let found = tools::webkit().map_err(output::missing)?;
    let timeout = Duration::from_secs(args.timeout);
    let deadline = output::deadline(timeout)?;
    let _slot = slot::browser(timeout)?;
    let started = Instant::now();
    // The tab stays open: WebKit closes with it.
    let (answered, pages) = super::run(&found, deadline, async |browser| {
        let answered = started.elapsed();
        let tab = browser.page(view, &setup).await?;
        anyhow::Ok((answered, open(&tab, &args, deadline).await?))
    })??;
    let checked = Checked {
        webkit: tools::webkit_build(&found.path).unwrap_or(found.source),
        answered_ms: answered.as_millis(),
        pages,
    };
    if ctx.json {
        return output::print_json(&checked);
    }
    println!("WebKit {} answered in {} ms", checked.webkit, checked.answered_ms);
    for page in &checked.pages {
        println!("{} {:?}  loaded in {} ms", page.url, page.title, page.loaded_ms);
        if let Some(value) = &page.value {
            println!("  {value}");
        }
    }
    Ok(())
}

/// Opens each URL by `deadline` and reads the URL the page shows, its title and `--js`.
async fn open(tab: &Tab, args: &Args, deadline: Instant) -> Result<Vec<Opened>> {
    let mut pages = Vec::new();
    for url in &args.urls {
        let loading = Instant::now();
        tab.goto(url, deadline).await?;
        let loaded_ms = loading.elapsed().as_millis();
        let title = evaluate(tab, "document.title").await?;
        let value = match &args.js {
            Some(js) => Some(evaluate(tab, js).await?),
            None => None,
        };
        // A navigation within the document answers before WebKit tells the new URL.
        let shown = tab.shown(deadline).await.transpose().map_err(stopped)?;
        pages.push(Opened {
            url: shown.map_or_else(|| url.clone(), |shown| shown.url),
            title: title.as_str().unwrap_or_default().to_owned(),
            loaded_ms,
            value,
        });
    }
    Ok(pages)
}

async fn evaluate(tab: &Tab, expression: &str) -> Result<Value> {
    tab.evaluate(expression.to_owned()).await.map_err(|(stop, _)| stopped(stop))
}

fn stopped(stop: Stop) -> anyhow::Error {
    match stop {
        Stop::Reloaded(_) => anyhow!("the page navigated while the script ran"),
        Stop::Failed(error) => error,
    }
}
