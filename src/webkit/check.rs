//! The hidden `kit webkit-check URL`: opens a page in WebKit and prints its title. It tries the
//! WebKit transport until the page layer drives WebKit, and goes when `--engine` comes.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use super::Tab;
use crate::output::{self, usage};
use crate::{Ctx, slot, tools};

#[derive(clap::Args)]
pub struct Args {
    /// The page to open.
    url: String,
    /// Seconds the whole check may take: the browser slot, WebKit's start and the page's load.
    #[arg(long, default_value_t = 30, value_name = "SECONDS")]
    timeout: u64,
}

#[derive(Serialize)]
struct Checked {
    url: String,
    title: String,
    webkit: String,
    answered_ms: u128,
    loaded_ms: u128,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    url::Url::parse(&args.url).map_err(|error| usage(format!("{}: {error}", args.url)))?;
    let found = tools::webkit().map_err(output::missing)?;
    let timeout = Duration::from_secs(args.timeout);
    let deadline = output::deadline(timeout)?;
    let _slot = slot::browser(timeout)?;
    let started = Instant::now();
    let left = deadline.saturating_duration_since(started);
    let (title, answered, loaded) = super::run(&found, left, async |browser| {
        let answered = started.elapsed();
        let tab = browser.page().await?;
        let opened = open(&tab, &args.url, deadline).await;
        tab.close().await;
        let (title, loaded) = opened?;
        anyhow::Ok((title, answered, loaded))
    })??;
    let checked = Checked {
        url: args.url,
        title,
        webkit: tools::webkit_build(&found.path).unwrap_or(found.source),
        answered_ms: answered.as_millis(),
        loaded_ms: loaded.as_millis(),
    };
    if ctx.json {
        return output::print_json(&checked);
    }
    println!(
        "{} {:?}  WebKit {} answered in {} ms, loaded in {} ms",
        checked.url, checked.title, checked.webkit, checked.answered_ms, checked.loaded_ms
    );
    Ok(())
}

/// Opens `url` in `tab` by `deadline` and gives the page's title and how long the page took to
/// load.
async fn open(tab: &Tab, url: &str, deadline: Instant) -> Result<(String, Duration)> {
    let loading = Instant::now();
    tab.goto(url, deadline).await?;
    let loaded = loading.elapsed();
    let (proxy, target) = (tab.proxy()?, tab.current().context("WebKit shows no page")?);
    let title = json!({ "expression": "document.title", "returnByValue": true });
    let title = tab.pipe.call_target(proxy, &target, "Runtime.evaluate", title, deadline).await?;
    let title = title["result"]["value"].as_str().unwrap_or_default().to_owned();
    Ok((title, loaded))
}
