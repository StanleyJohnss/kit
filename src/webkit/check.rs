//! The hidden `kit webkit-check URL`: opens a page in WebKit and prints its title. It tries the
//! WebKit transport until the page layer drives WebKit, and goes when `--engine` comes.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use super::pipe::{Event, Pipe, seconds};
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
    let (title, answered, loaded) =
        super::run(&found, async |pipe| open(pipe, &args.url, deadline).await)??;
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

/// Opens `url` in a fresh context and page by `deadline` and gives the page's title, how long
/// WebKit took to answer and how long the page took to load.
async fn open(pipe: &Pipe, url: &str, deadline: Instant) -> Result<(String, Duration, Duration)> {
    let started = Instant::now();
    pipe.call("Playwright.enable", json!({}), deadline).await?;
    let answered = started.elapsed();
    let context = pipe.call("Playwright.createContext", json!({}), deadline).await?;
    let context = text(&context, "browserContextId")?;
    let page = json!({ "browserContextId": context });
    let page = pipe.call("Playwright.createPage", page, deadline).await?;
    let proxy = text(&page, "pageProxyId")?;
    // The page's target comes paused, and its event arrives before createPage's answer.
    let opening = Instant::now();
    let mut target = loop {
        let Some(event) = next(pipe, &proxy, deadline).await? else {
            bail!("WebKit did not open a page in {}", seconds(opening, deadline))
        };
        if let Some((target, paused)) = created(&event) {
            start(pipe, &proxy, &target, paused, deadline).await?;
            break target;
        }
    };
    let loading = Instant::now();
    let navigate = json!({ "url": url, "pageProxyId": proxy });
    let navigated = pipe.call("Playwright.navigate", navigate, deadline).await?;
    let loader = navigated["loaderId"].as_str().map(str::to_owned);
    // A navigation without a loader, within the document, matches any.
    let ours = |value: &Value| loader.is_none() || value.as_str() == loader.as_deref();
    let other = |value: &Value| matches!((value.as_str(), loader.as_deref()), (Some(theirs), Some(mine)) if !mine.is_empty() && theirs != mine);
    let mut frame = None;
    loop {
        let Some(event) = next(pipe, &proxy, deadline).await? else {
            bail!("{url} did not load in {}", seconds(loading, deadline))
        };
        let params = &event.params;
        match event.method.as_str() {
            // A cross-site navigation loads in a provisional target, which also comes paused.
            "Target.targetCreated" => {
                if let Some((target, paused)) = created(&event) {
                    start(pipe, &proxy, &target, paused, deadline).await?;
                }
            }
            "Target.didCommitProvisionalTarget" => {
                target = text(params, "newTargetId")?;
            }
            // A failure that names another navigation's loader is not ours.
            "Playwright.provisionalLoadFailed" if !other(&params["loaderId"]) => {
                bail!("{url}: {}", params["error"].as_str().unwrap_or("failed to load"))
            }
            "Page.frameNavigated" => {
                let navigated = &params["frame"];
                if navigated.get("parentId").is_none() && ours(&navigated["loaderId"]) {
                    frame = navigated["id"].as_str().map(str::to_owned);
                }
            }
            "Page.loadEventFired" => {
                let current = event.target.as_deref() == Some(target.as_str());
                if current && frame.is_some() && params["frameId"].as_str() == frame.as_deref() {
                    break;
                }
            }
            _ => {}
        }
    }
    let loaded = loading.elapsed();
    let title = json!({ "expression": "document.title", "returnByValue": true });
    let title = pipe.call_target(&proxy, &target, "Runtime.evaluate", title, deadline).await?;
    let title = title["result"]["value"].as_str().unwrap_or_default().to_owned();
    Ok((title, answered, loaded))
}

/// The next event of the page proxy `proxy`, or None at the deadline.
async fn next(pipe: &Pipe, proxy: &str, deadline: Instant) -> Result<Option<Event>> {
    loop {
        let Ok(event) = tokio::time::timeout_at(deadline.into(), pipe.event()).await else {
            return Ok(None);
        };
        let event = event?;
        // Playwright's own events carry the page proxy among their parameters.
        let page_proxy = event.page_proxy.as_deref().or(event.params["pageProxyId"].as_str());
        if page_proxy == Some(proxy) {
            return Ok(Some(event));
        }
    }
}

/// The id of the page target an event announces, and whether it waits paused.
fn created(event: &Event) -> Option<(String, bool)> {
    let info = &event.params["targetInfo"];
    if event.method != "Target.targetCreated" || info["type"] != "page" {
        return None;
    }
    Some((info["targetId"].as_str()?.to_owned(), info["isPaused"] == true))
}

/// Enables the page domain of a new page target and lets the target run if it waits paused.
async fn start(
    pipe: &Pipe,
    proxy: &str,
    target: &str,
    paused: bool,
    deadline: Instant,
) -> Result<()> {
    pipe.call_target(proxy, target, "Page.enable", json!({}), deadline).await?;
    if paused {
        let resume = json!({ "targetId": target });
        pipe.call_proxy(proxy, "Target.resume", resume, deadline).await?;
    }
    Ok(())
}

fn text(value: &Value, key: &str) -> Result<String> {
    let text = value[key].as_str().with_context(|| format!("WebKit gave no {key}"))?;
    Ok(text.to_owned())
}
