//! The hidden `kit webkit-check URL...`: opens pages one after another in a WebKit tab emulated
//! as the flags say, as the browser commands open theirs, and prints each one's title, the
//! value of `--js`, and the load's warnings. `--act` acts in the last page and `--out` captures
//! it. It tries WebKit in the page layer until `--engine`
//! comes, and goes then.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::Serialize;
use serde_json::Value;

use crate::browser::{self, View};
use crate::output::{self, usage};
use crate::page::input::Combo;
use crate::page::{self, Area, Clip, Engine, Grab, Launch, Load, Page, Setup, Stop, Watch, clock};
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
    /// What to do in the last page once it is ready, before `--js`, in order: `click:CSS`,
    /// `hover:CSS`, `type:TEXT`, `press:KEY`, `back`, `forward`, `reload` or `viewport:WxH`.
    #[arg(long = "act", value_name = "ACTION", value_parser = parse_act)]
    acts: Vec<Act>,
    /// Captures the last page into this file after `--js`: the viewport, or as the flags below
    /// say. A .jpg or .jpeg file is JPEG of quality 80.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Captures the whole page.
    #[arg(long, requires = "out")]
    full: bool,
    /// Captures this box of the page, in CSS pixels.
    #[arg(long, value_name = "X,Y,W,H", value_parser = shot::clip_box, requires = "out", conflicts_with = "full")]
    clip: Option<[f64; 4]>,
    /// Captures the first element that matches, scrolled into view.
    #[arg(long, value_name = "CSS", requires = "out", conflicts_with_all = ["full", "clip"])]
    selector: Option<String>,
}

#[derive(Clone)]
enum Act {
    Click(String),
    Hover(String),
    Type(String),
    Press(String),
    Navigate(i64),
    Viewport(u32, u32),
}

fn parse_act(text: &str) -> Result<Act, String> {
    let (kind, value) = text.split_once(':').unwrap_or((text, ""));
    let value = value.to_owned();
    match kind {
        "click" => Ok(Act::Click(value)),
        "hover" => Ok(Act::Hover(value)),
        "type" => Ok(Act::Type(value)),
        "press" if Combo::parse(&value).is_some() => Ok(Act::Press(value)),
        "reload" => Ok(Act::Navigate(0)),
        "back" => Ok(Act::Navigate(-1)),
        "forward" => Ok(Act::Navigate(1)),
        "viewport" => match value.split_once('x').map(|(w, h)| (w.parse(), h.parse())) {
            Some((Ok(width), Ok(height))) => Ok(Act::Viewport(width, height)),
            _ => Err(format!("{text}: not viewport:WxH")),
        },
        _ => Err(format!("{text}: not an action")),
    }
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
    /// The capture's bytes.
    bytes: Option<usize>,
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
            open(page, &args, &setup, view, timeout, deadline).await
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
        if let (Some(out), Some(bytes)) = (&args.out, page.bytes) {
            println!("  {} {bytes} bytes", out.display());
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
/// title and `--js`; in the last page it acts first and captures last.
async fn open(
    page: &Page,
    args: &Args,
    setup: &Setup,
    view: View,
    timeout: Duration,
    deadline: Instant,
) -> Result<Vec<Opened>, Stop> {
    let last = args.urls.len() - 1;
    let at = Cell::new(0);
    let view = Cell::new(view);
    let read = async |page: &Page, watch: &Watch| {
        if at.get() == last {
            for action in &args.acts {
                act(page, watch, action, &view, deadline).await?;
            }
        }
        let title: String = page::evaluate(page, "document.title".into()).await?;
        let value = match &args.js {
            Some(js) => Some(page::evaluate::<Value>(page, js.clone()).await?),
            None => None,
        };
        let bytes = match &args.out {
            Some(out) if at.get() == last => Some(capture(page, args, out, view.get()).await?),
            _ => None,
        };
        Ok((title, value, bytes))
    };
    let mut pages = Vec::new();
    let mut added: Option<String> = None;
    for (index, url) in args.urls.iter().enumerate() {
        at.set(index);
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
        let ((title, value, bytes), mut warnings) = (visit.value, visit.warnings);
        warnings.extend(visit.errors);
        pages.push(Opened {
            url: page.url().await.unwrap_or_else(|| url.clone()),
            title,
            ready_ms: loading.elapsed().as_millis(),
            value,
            warnings,
            bytes,
        });
    }
    Ok(pages)
}

/// Does `action` in the page as a step does; `view` is the one the page is emulated as.
async fn act(
    page: &Page,
    watch: &Watch,
    action: &Act,
    view: &Cell<View>,
    deadline: Instant,
) -> Result<(), Stop> {
    let center = async |css: &str| {
        let selector = serde_json::to_string(css).unwrap_or_default();
        let script = format!(
            "(() => {{ const e = document.querySelector({selector}); if (!e) return null; e.scrollIntoView({{ block: 'center' }}); const r = e.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"
        );
        let found: Option<[f64; 2]> = page::evaluate(page, script).await?;
        found.ok_or_else(|| Stop::Failed(anyhow!("no element matches {css}")))
    };
    match action {
        Act::Click(css) => {
            let [x, y] = center(css).await?;
            page.click(x, y).await?;
        }
        Act::Hover(css) => {
            let [x, y] = center(css).await?;
            return page.hover(x, y).await;
        }
        Act::Type(text) => return page.insert_text(text).await,
        Act::Press(key) => page.press(&Combo::parse(key).expect("parse_act checked it")).await?,
        Act::Navigate(offset) => shot::navigate(page, watch, *offset, deadline).await?,
        Act::Viewport(width, height) => {
            let resized = View { width: *width, height: *height, ..view.get() };
            page.resize(resized).await?;
            view.set(resized);
            return Ok(());
        }
    }
    // A link or a form starts its navigation at once, and its page is followed, as a step's is:
    // one that replaces it while kit waits is followed in turn, never by replaying the actions.
    let until = Instant::now() + Duration::from_millis(50);
    while watch.pending().is_none() && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for _ in 0..5 {
        if watch.pending().is_none() {
            return Ok(());
        }
        match watch.follow(page, deadline).await {
            Ok(_) => {}
            Err(Stop::Reloaded(None)) => {
                let until = Instant::now() + Duration::from_secs(1);
                while watch.pending().is_none() && Instant::now() < until {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                if watch.pending().is_none() {
                    let error = anyhow!("the page went away while kit waited for it");
                    return Err(Stop::Failed(error));
                }
            }
            Err(stop) => return Err(stop),
        }
    }
    Err(Stop::Failed(anyhow!("the page navigated more than 5 times in a row")))
}

/// Captures the page into `out` as `--full`, `--clip` and `--selector` say, and returns the
/// bytes written.
async fn capture(page: &Page, args: &Args, out: &Path, view: View) -> Result<usize, Stop> {
    let root = "document.documentElement";
    let area = if let Some([x, y, width, height]) = args.clip {
        Area::Page { clip: Clip { x, y, width, height }, beyond: true }
    } else if let Some(css) = &args.selector {
        Area::Page { clip: shot::element_clip(page, css, view).await?.0, beyond: true }
    } else if args.full {
        let script = format!("[{root}.scrollWidth, {root}.scrollHeight]");
        let [width, height] = page::evaluate::<[f64; 2]>(page, script).await?;
        Area::Page { clip: Clip { x: 0.0, y: 0.0, width, height }, beyond: true }
    } else {
        Area::Viewport(view)
    };
    let extension = out.extension().and_then(|extension| extension.to_str()).unwrap_or_default();
    let jpeg = ["jpg", "jpeg"].iter().any(|known| extension.eq_ignore_ascii_case(known));
    let data = page.capture(area, if jpeg { Grab::Jpeg(80) } else { Grab::Png }).await?;
    std::fs::write(out, &data)
        .map_err(|error| Stop::Failed(usage(format!("{}: {error}", out.display()))))?;
    Ok(data.len())
}
