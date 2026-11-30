//! `kit probe`: layout measurements of a page at several widths. Problems are horizontal
//! overflow with the elements that cause it, clipped text, buttons whose label wraps and, with
//! `--contrast`, text of low contrast and, with `--cls`, layout shifts over 0.1; notes are text
//! cut with an ellipsis, headings that end with one word and, at a phone's width, small tap
//! targets and tiny text. `--select` adds the boxes and computed styles of the elements it
//! names, `--ax` the accessibility tree. `--crops` saves a picture of each finding.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::browser::{self, View};
use crate::output::{Fail, print_json, short, usage};
use crate::page::{self, Clip, Engine, Grab, Launch, Load, Page, Stop, evaluate};
use crate::project::default_out;
use crate::shot::steps::{self, After, Steps};
use crate::shot::{Plan, Scheme, scheme_name, url_stem};
use crate::views::{self, Tabs, Timings, millis};
use crate::{dev, img};

mod ax;
mod cls;

/// The measurements: a function of `{selects, styles, contrasts, phone, crops}`, `SRONLY` and
/// `NAME` that returns a `Report`.
const PROBE: &str = include_str!("probe.js");

/// Whether an element is the box of screen-reader text, a function that probe.js and site.js
/// take.
pub const SRONLY: &str = include_str!("sronly.js");

/// An element's name as the findings give it, `tag#id.class`, a function that probe.js and
/// cls.js take.
const NAME: &str = include_str!("name.js");

/// The findings of one kind a width prints; `--json` has all of them.
const SHOWN: usize = 10;

/// CSS pixels a crop shows around its box.
const MARGIN: f64 = 24.0;

/// The largest crop in CSS pixels, width and height.
const MOST: [f64; 2] = [800.0, 600.0];

#[derive(clap::Args)]
pub struct Args {
    /// A URL or a local HTML file; with --serve a path such as /pricing [default: /].
    #[arg(required_unless_present = "serve")]
    target: Option<String>,
    /// Measure the project's dev server NAME of [dev.servers], web by default: the one this
    /// worktree runs, or one kit dev starts and kit stops after the run.
    #[arg(long, value_name = "NAME", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = dev::DEFAULT)]
    serve: Option<String>,
    /// Viewport widths, comma-separated [default: 360,390,768,1024,1440].
    #[arg(long, value_delimiter = ',')]
    width: Vec<u32>,
    /// Viewport height.
    #[arg(long, default_value_t = 900)]
    height: u32,
    /// Emulate a phone: isMobile and touch.
    #[arg(long)]
    mobile: bool,
    /// Color schemes, comma-separated: light, dark or light,dark, each measured at every width;
    /// --scheme alone is dark [default: light].
    #[arg(long, value_delimiter = ',', ignore_case = true, num_args = 0..=1)]
    #[arg(default_missing_value = "dark")]
    scheme: Vec<Scheme>,
    /// Emulate prefers-reduced-motion: reduce. --reduced-motion=false turns off kit.toml's
    /// [page] reduced_motion.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    reduced_motion: Option<bool>,
    #[command(flatten)]
    time: page::clock::Time,
    #[command(flatten)]
    auth: page::auth::Flag,
    /// Measure the elements that match a CSS selector; repeat it for more selectors.
    #[arg(long, value_name = "CSS")]
    select: Vec<String>,
    /// Computed styles of the --select elements, comma-separated, such as font-size,padding.
    #[arg(long, value_delimiter = ',', value_name = "PROPERTY")]
    style: Vec<String>,
    /// Check the contrast of the text inside the elements that match a CSS selector, [role=img]
    /// included; repeat it for more selectors. --contrast alone checks all the page's text.
    #[arg(long, value_name = "CSS", num_args = 0..=1, default_missing_value = "body")]
    contrast: Vec<String>,
    /// Print the accessibility tree of the page.
    #[arg(long)]
    ax: bool,
    /// Print the accessibility tree of the first element that matches a CSS selector, in open
    /// shadow roots too; implies --ax.
    #[arg(long, value_name = "CSS")]
    ax_root: Option<String>,
    /// Measure the layout shifts at load and on a scroll to the bottom and back, and their
    /// cumulative layout shift; above 0.1 is a problem.
    #[arg(long)]
    cls: bool,
    /// Print the page's cookies by name and security flags only (Secure, HttpOnly, SameSite,
    /// path, domain, host-only), never values.
    #[arg(long)]
    cookie_flags: bool,
    /// Wait until an element that matches a CSS selector is visible.
    #[arg(long, value_name = "CSS")]
    wait_for: Option<String>,
    /// Wait until a JavaScript expression is truthy, such as window.ready; a promise is awaited.
    #[arg(long, value_name = "EXPR")]
    wait_js: Option<String>,
    /// A fixed pause in milliseconds once fonts have loaded, 0 for none [default: until
    /// animations end and the layout holds still for two frames, 400 at most].
    #[arg(long, value_name = "MS")]
    settle: Option<u64>,
    /// Seconds to wait for a browser slot, and for the page and network idle at each width.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Widths to measure at once, each in a tab under a browser slot of its own; 1 measures
    /// them in order [default: 4, or 1 with [page] setup or --steps].
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    jobs: Option<u64>,
    /// Save a PNG of each finding shown, its box and 24 px around it, and add its path to the
    /// line.
    #[arg(long)]
    crops: bool,
    /// The directory for --crops [default: probe/ in kit's output directory].
    #[arg(long, value_name = "DIR", requires = "crops")]
    out: Option<PathBuf>,
    /// Browser engines, comma-separated or repeated: chromium, webkit or both, one after the
    /// other; with both each line names its engine, then differs: lines [default: chromium].
    #[arg(long, value_delimiter = ',', ignore_case = true)]
    engine: Vec<Engine>,
    /// Run the steps of a TOML file at each width, as kit shot --steps does (routes, clicks,
    /// checks), and measure the page the last stage's steps leave; shot and save-auth steps
    /// are not taken.
    #[arg(long, value_name = "FILE")]
    steps: Option<PathBuf>,
}

/// What the script finds at one width.
#[derive(Deserialize, Serialize)]
struct Report {
    /// `scrollWidth − clientWidth` of the page.
    overflow: i64,
    /// What is past the end edge: what scrolls the page sideways, or with no scroll, what
    /// overflow-x on html and body cuts off.
    culprits: Vec<Culprit>,
    clipped: Vec<Cut>,
    ellipsis: Vec<Cut>,
    wraps: Vec<Wrap>,
    orphans: Vec<Orphan>,
    /// Tap targets under 24×24 CSS px, at a phone's width.
    targets: Vec<Target>,
    /// Text under 12 px, at a phone's width.
    tiny: Vec<Tiny>,
    /// One check per `--contrast` selector.
    contrast: Vec<Contrast>,
    selected: Vec<Selected>,
    /// The `--ax` tree; none when the `--ax-root` selector matches nothing.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    ax: Option<Vec<ax::Node>>,
    /// Whether the tree's levels below `ax::LEVELS` were left out.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    ax_cut: bool,
    /// The `--ax-root` selector that matches nothing.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    ax_unmatched: Option<String>,
    /// Why that selector was searched in the document alone, as `page::DEEP` says.
    #[serde(skip)]
    ax_unsearched: Option<String>,
    /// The `--cls` shifts and score.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    cls: Option<cls::Cls>,
    /// `--cookie-flags`: cookies by name and security flags only, never values.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    cookies: Option<Vec<page::auth::CookieInfo>>,
    /// The page's width and height and its scroll, x and y.
    #[serde(skip_serializing)]
    frame: [f64; 4],
}

/// A finding's box in page pixels, and the x that a crop narrower than the box keeps in view:
/// the edge of the viewport or of a clipping container.
#[derive(Clone, Copy, Deserialize)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    focus: Option<f64>,
}

/// A box, or a run of its text, past the end edge of the viewport by `out` pixels.
#[derive(Deserialize, Serialize)]
struct Culprit {
    element: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    x: f64,
    width: f64,
    out: f64,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// Text that its container cuts `cut` pixels short.
#[derive(Deserialize, Serialize)]
struct Cut {
    element: String,
    text: String,
    cut: f64,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Wrap {
    element: String,
    text: String,
    lines: u32,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// A heading whose last line is `word`.
#[derive(Deserialize, Serialize)]
struct Orphan {
    element: String,
    text: String,
    word: String,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// An interactive element of `width`×`height` CSS px, with its text or label.
#[derive(Deserialize, Serialize)]
struct Target {
    element: String,
    text: String,
    width: f64,
    height: f64,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// A box whose text has a computed font-size of `size` px.
#[derive(Deserialize, Serialize)]
struct Tiny {
    element: String,
    text: String,
    size: f64,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// The text inside the elements a `--contrast` selector matches: the boxes whose contrast is
/// low, and how many boxes it could not measure.
#[derive(Deserialize, Serialize)]
struct Contrast {
    selector: String,
    matched: usize,
    low: Vec<Low>,
    unmeasured: usize,
}

/// A box whose text has a contrast of `ratio`:1 where it `needs` that much.
#[derive(Deserialize, Serialize)]
struct Low {
    element: String,
    text: String,
    ratio: f64,
    needs: f64,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    /// The `--crops` picture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Selected {
    selector: String,
    elements: Vec<Measured>,
}

/// An element's box in the page and the `--style` properties.
#[derive(Deserialize, Serialize)]
struct Measured {
    element: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    styles: BTreeMap<String, String>,
    #[serde(default, skip_serializing)]
    area: Option<Area>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    crop: Option<String>,
}

/// The script's answer: a report, or the flag it could not use.
#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Invalid { invalid: String },
    Report(Box<Report>),
}

/// One width in one engine: the report and the warnings about its page.
#[derive(Serialize)]
struct Probe {
    width: u32,
    /// With `--scheme`, but for a single light one: `light` or `dark`.
    #[serde(skip_serializing_if = "Option::is_none")]
    scheme: Option<&'static str>,
    engine: Engine,
    #[serde(flatten)]
    report: Report,
    warnings: Vec<String>,
    /// With two engines, on WebKit's: what it found or measured otherwise than Chromium.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    differs: Vec<String>,
    /// With `--steps`, the size the width's `viewport` steps left, when they changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    measured: Option<Size>,
    /// The width and the scheme it names: `390`, or `390 dark` with `--scheme`.
    #[serde(skip)]
    place: String,
    /// What its lines start with: the place, or `390 webkit` when two engines run, followed by
    /// `(measured 1024x800)` when the steps changed the size.
    #[serde(skip)]
    label: String,
    /// How long the parts of the width's visit took; `capture` is the measuring.
    timings: Timed,
}

/// The size of the page measured.
#[derive(Serialize)]
struct Size {
    width: u32,
    height: u32,
}

/// A width's timings: those of its visit, or with `--steps` only the measuring's, as the steps
/// run the visit.
#[derive(Serialize)]
#[serde(untagged)]
enum Timed {
    Visit(Timings),
    Measured { capture: u64 },
}

pub fn run(ctx: &Ctx, mut args: Args) -> Result<()> {
    crate::shot::seconds(args.timeout)?;
    resolve_serve_contrast(&mut args);
    let mut widths =
        if args.width.is_empty() { vec![360, 390, 768, 1024, 1440] } else { args.width.clone() };
    // A width given twice is measured once, in its first place.
    let mut seen = HashSet::new();
    widths.retain(|&width| seen.insert(width));
    browser::check_sizes(&widths, args.height)?;
    // Each width in each scheme, a scheme given twice once.
    let mut schemes: Vec<Scheme> = Vec::new();
    for &scheme in &args.scheme {
        if !schemes.contains(&scheme) {
            schemes.push(scheme);
        }
    }
    let several = schemes.len() > 1;
    let schemes = if schemes.is_empty() { vec![Scheme::Light] } else { schemes };
    let views: Vec<View> = (widths.iter())
        .flat_map(|&width| {
            let view = move |&scheme| {
                View::new(width, args.height, None, args.mobile, scheme == Scheme::Dark)
            };
            schemes.iter().map(view)
        })
        .collect();
    // What each view's lines start with before the engine: `390`, or `390 dark`.
    let places: Vec<(String, Option<&'static str>)> = (views.iter())
        .map(|view| {
            let scheme = scheme_name(view.dark, several);
            let place =
                scheme.map_or(view.width.to_string(), |name| format!("{} {name}", view.width));
            (place, scheme)
        })
        .collect();
    let styles: Vec<String> = (args.style.iter().map(|name| name.trim()))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if !styles.is_empty() && args.select.is_empty() {
        return Err(usage("--style needs --select"));
    }
    // A served page is on localhost, as the stand-in is, before the server starts.
    let path = args.target.as_deref().unwrap_or("/");
    let target = match &args.serve {
        Some(name) => {
            dev::served_project(ctx, name)?;
            dev::stand_in(path)?
        }
        None => page::target_url(args.target.as_deref().unwrap_or_default())?,
    };
    // The steps start on the target, the server's once it starts.
    let source = args.steps.as_deref().map(|path| steps::source(path, "--steps")).transpose()?;
    let read = |url: &str| -> Result<Option<Steps>> {
        let read = |source| steps::read(source, url, false, args.mobile);
        source.as_ref().map(read).transpose()
    };
    let mut steps = read(&target)?;
    if let Some(steps) = &steps {
        if steps.shoots {
            return Err(usage(
                "--steps: kit probe takes no shot step; kit shot --steps takes the captures",
            ));
        }
        if steps.saves_auth {
            return Err(usage("--steps: kit probe takes no save-auth step; kit shot does"));
        }
        steps.view_deadline(Duration::from_secs(args.timeout))?;
    }
    // They may exit 2, so before --out is made and the server starts.
    let mut setup = page::setup(ctx.project.as_ref(), args.reduced_motion, &args.time)?;
    if args.cls {
        setup.scripts.push(cls::observe());
    }
    if let Some(steps) = &steps {
        steps.set_clock(&mut setup, args.time.clock.is_some());
    }
    let engines = page::engines(&args.engine);
    let opened: Vec<&str> = steps.as_ref().map_or(vec![&target], |steps| steps.urls().collect());
    for &engine in &engines {
        page::check_cookies(&setup, engine, opened.iter().copied())?;
    }
    // A session goes to the target's origin, the server's once it starts.
    let mut auth = page::auth::read(&args.auth)?;
    if let Some(auth) = &mut auth {
        auth.bind([target.as_str()], &engines)?;
    }
    let mut http_auth = page::auth::read_http_auth(&args.auth)?;
    if let Some(http_auth) = &mut http_auth {
        http_auth.bind([target.as_str()])?;
    }
    let mut asks = page::Asks { views: views.clone(), ..Default::default() };
    let only = [(args.ax, "--ax"), (args.ax_root.is_some(), "--ax-root"), (args.cls, "--cls")];
    asks.chromium_only =
        only.iter().filter(|(on, _)| *on).map(|(_, flag)| flag.to_string()).collect();
    if let Some(steps) = &steps {
        steps.asks(&mut asks);
    }
    page::check(&engines, &asks)?;
    let crops = match (&args.out, args.crops) {
        (Some(out), _) => {
            let out = img::shown(out)?;
            if out.exists() && !out.is_dir() {
                return Err(usage(format!("--out {}: not a directory", out.display())));
            }
            fs::create_dir_all(&out)
                .map_err(|error| usage(format!("--out {}: {error}", out.display())))?;
            Some(out)
        }
        (None, true) => Some(default_out(ctx.project.as_ref(), "probe")?),
        (None, false) => None,
    };
    let browsers = page::browsers(&engines)?;
    // Kept to the end of the run, when a server kit started stops.
    let server = args.serve.as_deref().map(|name| dev::serve(ctx, name, path)).transpose()?;
    let url = match &server {
        Some(server) => {
            steps = read(&server.url)?;
            server.url.clone()
        }
        None => target,
    };
    if let Some(auth) = &mut auth {
        auth.bind([url.as_str()], &engines)?;
        auth.opens(steps.iter().flat_map(|steps| steps.urls()));
    }
    if let Some(http_auth) = &mut http_auth {
        http_auth.bind([url.as_str()])?;
    }
    setup.auth = auth.map(page::auth::Auth::ready);
    setup.http_auth = http_auth.map(page::auth::HttpAuth::ready);
    let mut cookie_hosts: Vec<String> = steps
        .iter()
        .flat_map(|steps| steps.urls())
        .chain([url.as_str()])
        .filter_map(|u| url::Url::parse(u).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .filter_map(|u| u.host_str().map(str::to_owned))
        .collect();
    cookie_hosts.sort();
    cookie_hosts.dedup();
    let load = Load {
        url,
        wait_for: args.wait_for.clone(),
        wait_js: args.wait_js.clone(),
        settle: args.settle.map_or(page::SETTLE, page::Settle::ms),
        timeout: Duration::from_secs(args.timeout),
        setup,
    };
    let shown = if crops.is_some() { SHOWN } else { 0 };
    let stem = url_stem(&load.url);
    let measuring = Measure {
        args: &args,
        styles: &styles,
        crops: crops.as_deref(),
        shown,
        stem: &stem,
        timeout: load.timeout,
        cookie_hosts: &cookie_hosts,
    };
    if let Some(steps) = &steps {
        let (jobs, _) = steps.jobs(args.jobs, true);
        let tabs = Tabs::take(jobs, load.timeout)?;
        let plan = Plan::for_steps(browsers, load, views, jobs);
        let (probes, entries, failure) = after_steps(&plan, steps, &measuring, &places, &tabs)?;
        drop(tabs);
        return report(ctx.json, probes, Some(entries), failure, &styles, plan.browsers(), several);
    }
    // One engine's widths, as many at once as `tabs` allows; those measured before a failure,
    // and beside it, included.
    let measure = async |browser: page::Browser<'_>, engine: Engine, tabs: &Tabs| {
        let tag = page::engine_tag(&browsers, engine);
        let results = views::run(tabs, views.len(), async |index, waited| {
            let (view, (place, scheme)) = (views[index], &places[index]);
            let (width, scheme) = (view.width, *scheme);
            // The visit's own deadline, which its work does not see. page::visit shares one
            // deadline over all its attempts by design (page::retry), so the crops of an attempt
            // after a reload get what the earlier attempts left, as the page load does.
            let deadline = Instant::now() + measuring.timeout;
            let visit = page::visit(browser, &load, view, async |page| {
                measuring.page(page, view, place, engine, deadline).await
            });
            let scheme_tag = scheme.map(|name| format!(" {name}")).unwrap_or_default();
            let visit = visit.await;
            let visit =
                visit.map_err(|error| error.context(format!("{width}px{scheme_tag}{tag}")))?;
            let (report, failed, took) = visit.value;
            let timings = Timed::Visit(Timings {
                capture: millis(took),
                ..Timings::new(waited, visit.timings)
            });
            let mut warnings = visit.warnings;
            warnings.extend(visit.errors);
            warnings.extend(failed);
            let (label, differs, place) = (format!("{place}{tag}"), Vec::new(), place.clone());
            let measured = None;
            Ok(Probe {
                width,
                scheme,
                engine,
                report,
                warnings,
                differs,
                measured,
                place,
                label,
                timings,
            })
        })
        .await;
        let (mut probes, mut failures) = (Vec::new(), Vec::new());
        for result in results {
            match result {
                Ok(probe) => probes.push(probe),
                Err(error) => failures.push(error),
            }
        }
        (probes, failures)
    };
    // The engines run one after the other under the same slots, Chromium first, as in kit shot.
    // A failure in one does not keep the next from running, unless it is a mistake of the run,
    // as a selector the page cannot parse, or a browser that fails to start.
    let tabs = Tabs::take(views::jobs(args.jobs, &load.setup), load.timeout)?;
    let (mut probes, mut failures) = (Vec::new(), Vec::new());
    for &(engine, ref found) in &browsers {
        let launch = Launch::new(engine, found, load.timeout);
        match page::run(launch, async |browser| measure(browser, engine, &tabs).await) {
            Ok((more, failed)) => {
                probes.extend(more);
                let ends = failed.first().is_some_and(|error| error.is::<Fail>());
                if !failed.is_empty() {
                    failures.push(failed);
                }
                if ends {
                    break;
                }
            }
            Err(error) if probes.is_empty() && failures.is_empty() => return Err(error),
            Err(error) => {
                failures.push(vec![error]);
                break;
            }
        }
    }
    drop(tabs);
    report(ctx.json, probes, None, views::failure(failures), &styles, &browsers, several)
}

/// Prints the probes, after the steps' lines with `--steps`, and fails on the run's failure,
/// then on the steps' failed checks, then on layout problems; `several` when the run has
/// several schemes, so that a probe is a width in a scheme.
fn report(
    json: bool,
    mut probes: Vec<Probe>,
    entries: Option<Vec<steps::Entry>>,
    failure: Option<anyhow::Error>,
    styles: &[String],
    browsers: &[(Engine, crate::tools::Found)],
    several: bool,
) -> Result<()> {
    differ(&mut probes);
    match &entries {
        Some(entries) if json => {
            print_json(&serde_json::json!({ "steps": entries, "probes": probes }))?;
        }
        Some(entries) => {
            steps::print_lines(entries);
            print(false, &probes, styles, browsers)?;
        }
        None => print(json, &probes, styles, browsers)?,
    }
    match entries {
        Some(entries) => steps::outcome(&entries, failure)?,
        None => failure.map_or(Ok(()), Err)?,
    }
    let failing = probes.iter().filter(|probe| probe.report.problems() > 0).count();
    if failing > 0 {
        let engines = if browsers.len() > 1 { " over both engines" } else { "" };
        let views = if several { "views" } else { "widths" };
        bail!("layout problems at {failing} of {} {views}{engines}", probes.len());
    }
    Ok(())
}

/// What measuring a page takes from the flags.
struct Measure<'a> {
    args: &'a Args,
    styles: &'a [String],
    /// The `--crops` directory.
    crops: Option<&'a Path>,
    /// The findings of a kind that get a crop.
    shown: usize,
    /// The crops' names start with it.
    stem: &'a str,
    /// `--timeout`, which each width's load gets, and with `--steps` its measuring.
    timeout: Duration,
    /// Browsed hosts used by `--cookie-flags` to scope cookie metadata.
    cookie_hosts: &'a [String],
}

/// What one view's measuring gives: the report, its warnings and how long it took.
type Found = (Report, Vec<String>, Duration);

impl Measure<'_> {
    /// Measures the page as it is at `view`; `place`, the `--width` value and the scheme, names
    /// its crops. The crops and `--cls` end at `deadline`.
    async fn page(
        &self,
        page: &Page,
        view: View,
        place: &str,
        engine: Engine,
        deadline: Instant,
    ) -> Result<Found, Stop> {
        let args = self.args;
        let options = serde_json::json!({
            "selects": args.select,
            "styles": self.styles,
            "contrasts": args.contrast,
            "phone": view.width < browser::PHONE,
            "crops": self.shown,
        });
        let script = format!("({PROBE})({options}, {SRONLY}, {NAME})");
        let started = Instant::now();
        let mut report = match evaluate(page, script).await? {
            Answer::Report(report) => *report,
            Answer::Invalid { invalid } => return Err(Stop::Failed(usage(invalid))),
        };
        if args.ax || args.ax_root.is_some() {
            match ax::tree(page, args.ax_root.as_deref()).await? {
                ax::Found::Tree(tree) => {
                    (report.ax, report.ax_cut) = (Some(tree.nodes), tree.cut);
                }
                ax::Found::Unmatched(note) => {
                    report.ax_unmatched = args.ax_root.clone();
                    report.ax_unsearched = note;
                }
            }
        }
        let mut failed = Vec::new();
        // The shifts at load are read before the crops, whose relayouts are not the page's, and
        // the scroll comes after them, as it moves what they show. The page's own shifts while
        // the crops are taken are left out with them.
        let mut early = None;
        if let Some(dir) = self.crops {
            if args.cls {
                early = Some(cls::load(page, deadline).await?);
            }
            let stem = self.crop_stem(dir, place, engine);
            failed = take_crops(page, &mut report, view, &stem, deadline).await?;
        }
        if args.cls {
            let (cls, warnings) = cls::measure(page, deadline, early).await?;
            report.cls = cls;
            failed.extend(warnings);
        }
        if args.cookie_flags {
            let mut hosts = self.cookie_hosts.to_vec();
            if let Some(host) = page
                .url()
                .await
                .and_then(|u| url::Url::parse(&u).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))
                .and_then(|u| u.host_str().map(str::to_owned))
                && !hosts.contains(&host)
            {
                hosts.push(host);
            }
            report.cookies = Some(page.cookie_flags(&hosts).await.map_err(Stop::Failed)?);
        }
        Ok((report, failed, started.elapsed()))
    }

    /// The start of the crops' names at `place`, the width and scheme, in `engine`, in `dir`.
    fn crop_stem(&self, dir: &Path, place: &str, engine: Engine) -> PathBuf {
        let place = place.replace(' ', "-");
        dir.join(format!("{}-{place}{}", self.stem, engine.suffix()))
    }
}

/// `--steps`: measures each view's page once its last stage's steps passed, in its slot, and
/// keeps what it found by engine and the view's place in `--width`, which names it.
struct Probed<'a> {
    measure: &'a Measure<'a>,
    /// What names each view of `--width` and `--scheme`: its width and scheme.
    places: &'a [(String, Option<&'static str>)],
    found: RefCell<Vec<(Engine, usize, View, Found)>>,
}

impl After for Probed<'_> {
    /// Drops the view's measuring and deletes the crops it wrote, which show a page the run
    /// does not list.
    fn forget(&self, engine: Engine, index: usize) {
        let mut found = self.found.borrow_mut();
        let before = found.len();
        found.retain(|&(other, at, ..)| (other, at) != (engine, index));
        if found.len() < before
            && let Some(dir) = self.measure.crops
        {
            let stem = self.measure.crop_stem(dir, &self.places[index].0, engine);
            if let Err(error) = remove_crops(&stem) {
                eprintln!("kit: warning: {error:#}");
            }
        }
    }

    fn after<'p>(
        &'p self,
        page: &'p Page,
        engine: Engine,
        index: usize,
        view: View,
    ) -> futures::future::LocalBoxFuture<'p, Result<(), Stop>> {
        Box::pin(async move {
            let deadline = Instant::now() + self.measure.timeout;
            let place = &self.places[index].0;
            let measured = self.measure.page(page, view, place, engine, deadline).await?;
            self.found.borrow_mut().push((engine, index, view, measured));
            Ok(())
        })
    }
}

/// Runs the steps at each width in each engine, as kit shot --steps does, and measures the page
/// each width's steps leave, at the size its `viewport` steps left. Returns the probes in the
/// engines' order, then the widths', the steps' lines and the run's failure.
fn after_steps(
    plan: &Plan,
    steps: &Steps,
    measure: &Measure,
    places: &[(String, Option<&'static str>)],
    tabs: &Tabs,
) -> Result<(Vec<Probe>, Vec<steps::Entry>, Option<anyhow::Error>)> {
    let views = plan.views();
    let probed = Probed { measure, places, found: RefCell::new(Vec::new()) };
    let (entries, failure) = steps::run_engines(plan, steps, tabs, Some(&probed))?;
    let mut found = probed.found.into_inner();
    let order = |engine: Engine| plan.browsers().iter().position(|&(other, _)| other == engine);
    found.sort_by_key(|&(engine, index, ..)| (order(engine), index));
    let probes = found.into_iter().map(|(engine, index, view, (report, warnings, took))| {
        let tag = page::engine_tag(plan.browsers(), engine);
        let asked = views[index];
        let (width, differs) = (asked.width, Vec::new());
        let (place, scheme) = places[index].clone();
        let timings = Timed::Measured { capture: millis(took) };
        let changed = (view.width, view.height) != (asked.width, asked.height);
        let measured = changed.then_some(Size { width: view.width, height: view.height });
        let label = match &measured {
            Some(size) => format!("{place}{tag} (measured {}x{})", size.width, size.height),
            None => format!("{place}{tag}"),
        };
        Probe { width, scheme, engine, report, warnings, differs, measured, place, label, timings }
    });
    Ok((probes.collect(), entries, failure))
}

/// Saves a crop of each finding the text output shows, in the order of its lines, as
/// `STEM-N.png`, keeps its path in the finding and returns the warnings: crops of an earlier
/// run it could not remove, after which it takes none, and the first crop that failed, after
/// which it takes no more, as a renderer that hangs would make each of them wait for the CDP
/// request timeout.
async fn take_crops(
    page: &Page,
    report: &mut Report,
    view: View,
    stem: &Path,
    deadline: Instant,
) -> Result<Vec<String>, Stop> {
    // The crops an earlier run left for the stem go first, so none of them looks current; when
    // one stays, the width gets no new ones to mix with the old.
    if let Err(error) = remove_crops(stem) {
        return Ok(vec![format!("no crops at {}px: {error:#}", view.width)]);
    }
    let [page_width, page_height, left, top] = report.frame;
    // The overflow line is a finding even when no culprit the page shows has an area.
    let mut shown = usize::from(
        (report.overflow > 0 || !report.culprits.is_empty())
            && report.culprits.iter().all(|found| found.area.is_none()),
    );
    let mut spots: Vec<(Option<Area>, &str, &mut Option<String>)> = Vec::new();
    // probe.js gives an area only to the first culprit the page shows: what overflow-x on html
    // and body cuts off may lie wholly past the edge.
    if let Some(first) = report.culprits.iter_mut().find(|found| found.area.is_some()) {
        spots.push((first.area, &first.element, &mut first.crop));
    }
    let cuts = report.clipped.iter_mut().take(SHOWN);
    spots.extend(cuts.map(|cut| (cut.area, &*cut.element, &mut cut.crop)));
    let wraps = report.wraps.iter_mut().take(SHOWN);
    spots.extend(wraps.map(|wrap| (wrap.area, &*wrap.element, &mut wrap.crop)));
    let low = report.contrast.iter_mut().flat_map(|check| &mut check.low).take(SHOWN);
    spots.extend(low.map(|low| (low.area, &*low.element, &mut low.crop)));
    let cuts = report.ellipsis.iter_mut().take(SHOWN);
    spots.extend(cuts.map(|cut| (cut.area, &*cut.element, &mut cut.crop)));
    let orphans = report.orphans.iter_mut().take(SHOWN);
    spots.extend(orphans.map(|orphan| (orphan.area, &*orphan.element, &mut orphan.crop)));
    let targets = report.targets.iter_mut().take(SHOWN);
    spots.extend(targets.map(|target| (target.area, &*target.element, &mut target.crop)));
    let tiny = report.tiny.iter_mut().take(SHOWN);
    spots.extend(tiny.map(|tiny| (tiny.area, &*tiny.element, &mut tiny.crop)));
    for selected in &mut report.selected {
        let found = selected.elements.iter_mut().take(SHOWN);
        spots.extend(found.map(|found| (found.area, &*found.element, &mut found.crop)));
    }
    // A box that its containers hide wholly gets none, as one wholly outside the page.
    shown += spots.len();
    let mut warnings = Vec::new();
    let mut clips = Vec::new();
    for (area, element, crop) in spots {
        let Some(area) = area else { continue };
        let x = span(area.x, area.width, area.focus, page_width, MOST[0]);
        let y = span(area.y, area.height, None, page_height, MOST[1]);
        let (Some((x, right)), Some((y, bottom))) = (x, y) else { continue };
        let clip = Clip { x, y, width: right - x, height: bottom - y };
        let fits = x >= left
            && y >= top
            && right <= left + f64::from(view.width)
            && bottom <= top + f64::from(view.height);
        clips.push((page::Area::Page { clip, beyond: !fits }, element, crop));
    }
    for (index, (area, element, crop)) in clips.into_iter().enumerate() {
        let path = PathBuf::from(format!("{}-{}.png", stem.display(), index + 1));
        // A crop that fails costs the pictures, not the width's measurements.
        let left = deadline.saturating_duration_since(Instant::now());
        let saved = match tokio::time::timeout(left, page.capture(area, Grab::Png)).await {
            Ok(Ok(png)) => save(&path, &png),
            Ok(Err(Stop::Failed(error))) => Err(error),
            Ok(Err(reloaded)) => return Err(reloaded),
            Err(_) => Err(anyhow!("--timeout ran out")),
        };
        match saved {
            Ok(()) => *crop = Some(path.display().to_string()),
            Err(error) => {
                // The crops saved so far are `index`; every other finding shown has none.
                let missed = shown - index;
                warnings.push(format!(
                    "no crop for {missed} of {shown} findings at {}px, from {element} on: {error:#}",
                    view.width
                ));
                break;
            }
        }
    }
    Ok(warnings)
}

/// Writes `png` to a temporary name and renames it to `path`, so that a write cut short leaves
/// no picture that looks whole.
fn save(path: &Path, png: &[u8]) -> Result<()> {
    let part = path.with_extension("png.part");
    let written = fs::write(&part, png).and_then(|()| fs::rename(&part, path));
    written.with_context(|| format!("writing {}", path.display())).inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })
}

/// Removes the files `STEM-N.png` in the stem's directory, and the `STEM-N.png.part` a run
/// killed while it wrote one left.
fn remove_crops(stem: &Path) -> Result<()> {
    let (Some(dir), Some(name)) = (stem.parent(), stem.file_name().and_then(|name| name.to_str()))
    else {
        return Ok(());
    };
    let entries = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let number = file.to_str().and_then(|file| {
            let file = file.strip_prefix(name)?.strip_prefix('-')?;
            file.strip_suffix(".png").or_else(|| file.strip_suffix(".png.part"))
        });
        let crop = number.is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        });
        if crop && entry.file_type()?.is_file() {
            let path = entry.path();
            // A concurrent run may have renamed or removed it first.
            match fs::remove_file(&path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("removing {}", path.display()));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// One side of a crop in whole pixels, from `start` over `size` with the margin around it,
/// inside the page of `page` pixels; None for a box that is wholly outside it. A crop over
/// `most` keeps the start of the box, or the middle at `focus`.
fn span(start: f64, size: f64, focus: Option<f64>, page: f64, most: f64) -> Option<(f64, f64)> {
    if start >= page || start + size <= 0.0 {
        return None;
    }
    let low = (start - MARGIN).max(0.0).floor();
    let high = (start + size + MARGIN).min(page).ceil();
    if high - low <= most {
        return Some((low, high));
    }
    let low = focus.map_or(low, |focus| (focus - most / 2.0).floor().clamp(low, high - most));
    Some((low, low + most))
}

/// The overflow line `kit probe` prints for the page as it is now; None without overflow.
pub async fn overflow(page: &Page) -> Result<Option<String>, Stop> {
    let options = serde_json::json!({ "selects": [], "styles": [] });
    match evaluate(page, format!("({PROBE})({options}, {SRONLY}, {NAME})")).await? {
        Answer::Report(report) => Ok(report.overflow()),
        Answer::Invalid { invalid } => Err(Stop::Failed(anyhow!(invalid))),
    }
}

impl Report {
    /// Overflow or content cut off at the edge, clipped text, wrapping buttons, text of low
    /// contrast, a cumulative layout shift over 0.1 and selectors that match nothing.
    fn problems(&self) -> usize {
        usize::from(self.overflow > 0 || !self.culprits.is_empty())
            + self.clipped.len()
            + self.wraps.len()
            + self.contrast.iter().map(|check| check.low.len()).sum::<usize>()
            + self.selected.iter().filter(|selected| selected.elements.is_empty()).count()
            + self.contrast.iter().filter(|check| check.matched == 0).count()
            + usize::from(self.ax_unmatched.is_some())
            + usize::from(self.shifted())
    }

    /// Whether the `--cls` score, as printed, is over Google's limit.
    fn shifted(&self) -> bool {
        self.cls.as_ref().is_some_and(cls::Cls::over)
    }

    /// The overflow line: how far the page scrolls sideways, or that overflow-x on html and
    /// body cuts content off, with the boxes past the edge.
    fn overflow(&self) -> Option<String> {
        if self.overflow <= 0 && self.culprits.is_empty() {
            return None;
        }
        let culprits: Vec<String> = (self.culprits.iter().take(SHOWN))
            .map(|culprit| match &culprit.text {
                Some(text) => format!("{} {text:?} +{}", culprit.element, culprit.out),
                None => format!("{} +{}", culprit.element, culprit.out),
            })
            .collect();
        let mut line = match self.overflow {
            overflow if overflow > 0 => format!("overflow {overflow}px"),
            _ => "cut off by overflow-x on html and body".to_owned(),
        };
        if !culprits.is_empty() {
            line = format!("{line}: {}", culprits.join(", "));
        }
        if self.culprits.len() > SHOWN {
            line = format!("{line} and {} more", self.culprits.len() - SHOWN);
        }
        let crop = self.culprits.iter().find_map(|culprit| culprit.crop.as_ref());
        Some(with_crop(line, crop))
    }

    /// The lines of one width, without the width.
    fn lines(&self, styles: &[String]) -> Vec<String> {
        let mut lines: Vec<String> = self.overflow().into_iter().collect();
        let cut = |kind: &str, found: &Cut| {
            let line = format!("{kind}: {} {:?} by {}px", found.element, found.text, found.cut);
            with_crop(line, found.crop.as_ref())
        };
        capped(&mut lines, "clipped", self.clipped.iter().map(|found| cut("clipped", found)));
        let wrap = |wrap: &Wrap| {
            let line = format!("wraps: {} {:?} on {} lines", wrap.element, wrap.text, wrap.lines);
            with_crop(line, wrap.crop.as_ref())
        };
        capped(&mut lines, "wraps", self.wraps.iter().map(wrap));
        let low: Vec<String> = (self.contrast.iter().flat_map(|check| &check.low))
            .map(|low| {
                let Low { element, text, ratio, needs, .. } = low;
                let line = format!("contrast: {element} {text:?} {ratio}:1, needs {needs}:1");
                with_crop(line, low.crop.as_ref())
            })
            .collect();
        capped(&mut lines, "contrast", low.into_iter());
        let cls = self.cls.as_ref().map(|cls| cls.line(SHOWN));
        if self.shifted() {
            lines.extend(cls.clone());
        }
        for selected in self.selected.iter().filter(|selected| selected.elements.is_empty()) {
            lines.push(format!("{}: no element matches", selected.selector));
        }
        for check in self.contrast.iter().filter(|check| check.matched == 0) {
            lines.push(format!("contrast {}: no element matches", check.selector));
        }
        if let Some(selector) = &self.ax_unmatched {
            let note = self.ax_unsearched.as_ref().map(|note| format!(" ({note})"));
            let note = note.unwrap_or_default();
            lines.push(format!("ax-root {selector}: no element matches{note}"));
        }
        if self.problems() == 0 {
            lines.push("no problems".into());
        }
        capped(&mut lines, "ellipsis", self.ellipsis.iter().map(|found| cut("ellipsis", found)));
        let orphan = |orphan: &Orphan| {
            let Orphan { element, text, word, .. } = orphan;
            with_crop(
                format!("orphan: {element} {text:?} ends with {word:?}"),
                orphan.crop.as_ref(),
            )
        };
        capped(&mut lines, "orphan", self.orphans.iter().map(orphan));
        let target = |target: &Target| {
            let Target { element, text, width, height, .. } = target;
            let line = if text.is_empty() {
                format!("target: {element} {width}x{height}")
            } else {
                format!("target: {element} {text:?} {width}x{height}")
            };
            with_crop(line, target.crop.as_ref())
        };
        capped(&mut lines, "target", self.targets.iter().map(target));
        let tiny = |tiny: &Tiny| {
            let line = format!("tiny text: {} {:?} {}px", tiny.element, tiny.text, tiny.size);
            with_crop(line, tiny.crop.as_ref())
        };
        capped(&mut lines, "tiny text", self.tiny.iter().map(tiny));
        if !self.shifted() {
            lines.extend(cls);
        }
        let unmeasured: usize = self.contrast.iter().map(|check| check.unmeasured).sum();
        if unmeasured > 0 {
            let texts = if unmeasured == 1 { "text" } else { "texts" };
            lines.push(format!(
                "contrast: {unmeasured} {texts} not measured (background image, gradient, transparent or non-plain fill)"
            ));
        }
        for selected in &self.selected {
            let measured = selected.elements.iter().map(|element| {
                let mut line = format!(
                    "{}: {} {},{} {}x{}",
                    selected.selector,
                    element.element,
                    element.x,
                    element.y,
                    element.width,
                    element.height
                );
                // An unset custom property is empty.
                let value = |name| element.styles.get(name).filter(|value| !value.is_empty());
                let values: Vec<String> = styles
                    .iter()
                    .map(|name| format!("{name}: {}", value(name).map_or("\"\"", String::as_str)))
                    .collect();
                if !values.is_empty() {
                    line = format!("{line}  {}", values.join("; "));
                }
                with_crop(line, element.crop.as_ref())
            });
            capped(&mut lines, &selected.selector, measured);
        }
        lines
    }
}

/// A finding's line with the path of its crop at the end.
fn with_crop(line: String, crop: Option<&String>) -> String {
    match crop {
        Some(crop) => format!("{line} {crop}"),
        None => line,
    }
}

/// The first SHOWN lines of a kind, then how many more there are.
fn capped(lines: &mut Vec<String>, kind: &str, found: impl ExactSizeIterator<Item = String>) {
    let count = found.len();
    lines.extend(found.take(SHOWN));
    if count > SHOWN {
        lines.push(format!("{kind}: {} more", count - SHOWN));
    }
}

/// The `differs:` lines a width prints; `--json` has all of them.
const DIFFERS: usize = 20;

impl Report {
    /// Each finding and `--select` match as what tells it apart, its kind and element, and what
    /// the engines may measure differently: `("target: a \"Terms\"", "18x16")`. A box is
    /// rounded to whole pixels.
    fn keyed(&self) -> Vec<(String, String)> {
        let mut keyed = Vec::new();
        if let Some(line) = self.overflow() {
            let crop = self.culprits.iter().find_map(|culprit| culprit.crop.as_ref());
            let line =
                crop.and_then(|crop| line.strip_suffix(&format!(" {crop}"))).unwrap_or(&line);
            keyed.push(("overflow".into(), line.strip_prefix("overflow ").unwrap_or(line).into()));
        }
        let mut add = |key: String, value: String| keyed.push((key, value));
        for (kind, cuts) in [("clipped", &self.clipped), ("ellipsis", &self.ellipsis)] {
            for Cut { element, text, cut, .. } in cuts {
                add(format!("{kind}: {element} {text:?}"), format!("by {cut}px"));
            }
        }
        for Wrap { element, text, lines, .. } in &self.wraps {
            add(format!("wraps: {element} {text:?}"), format!("on {lines} lines"));
        }
        for Low { element, text, ratio, needs, .. } in self.contrast.iter().flat_map(|c| &c.low) {
            add(format!("contrast: {element} {text:?}"), format!("{ratio}:1, needs {needs}:1"));
        }
        for Orphan { element, text, word, .. } in &self.orphans {
            add(format!("orphan: {element} {text:?}"), format!("ends with {word:?}"));
        }
        for Target { element, text, width, height, .. } in &self.targets {
            let text = if text.is_empty() { String::new() } else { format!(" {text:?}") };
            add(format!("target: {element}{text}"), format!("{width}x{height}"));
        }
        for Tiny { element, text, size, .. } in &self.tiny {
            add(format!("tiny text: {element} {text:?}"), format!("{size}px"));
        }
        let unmeasured: usize = self.contrast.iter().map(|check| check.unmeasured).sum();
        if unmeasured > 0 {
            add("contrast: texts not measured".into(), unmeasured.to_string());
        }
        for selected in &self.selected {
            if selected.elements.is_empty() {
                add(format!("{}: no element matches", selected.selector), String::new());
            }
            for found in &selected.elements {
                let [x, y, w, h] = [found.x, found.y, found.width, found.height].map(f64::round);
                add(
                    format!("{}: {}", selected.selector, found.element),
                    format!("{x},{y} {w}x{h}"),
                );
            }
        }
        for check in self.contrast.iter().filter(|check| check.matched == 0) {
            add(format!("contrast {}: no element matches", check.selector), String::new());
        }
        keyed
    }
}

/// Gives WebKit's probe of each width Chromium measured too what differs from Chromium's. A
/// finding or `--select` match pairs with the other engine's of the same kind and element, the
/// first with the first: one whose numbers differ gets a line with both, one the other engine
/// lacks a line of its own.
fn differ(probes: &mut [Probe]) {
    for index in 0..probes.len() {
        let webkit = &probes[index];
        let same = |probe: &&Probe| probe.engine == Engine::Chromium && probe.place == webkit.place;
        let Some(chromium) = probes.iter().find(same).filter(|_| webkit.engine == Engine::Webkit)
        else {
            continue;
        };
        let (mut ours, theirs) = (webkit.report.keyed(), chromium.report.keyed());
        let joined = |key: &str, value: &str| match value.is_empty() {
            true => key.to_owned(),
            false => format!("{key} {value}"),
        };
        let mut differs = Vec::new();
        for (key, value) in theirs {
            match ours.iter().position(|(other, _)| *other == key) {
                Some(at) => {
                    let (_, mine) = ours.remove(at);
                    if mine != value {
                        differs.push(format!("{key} chromium {value} webkit {mine}"));
                    }
                }
                None => differs.push(format!("chromium only: {}", joined(&key, &value))),
            }
        }
        let rest = ours.iter().map(|(key, value)| format!("webkit only: {}", joined(key, value)));
        differs.extend(rest);
        probes[index].differs = differs;
    }
}

/// One line per finding, each after its width, then the `--ax` tree, and each page warning
/// once, then the `differs:` lines; or JSON. With two `browsers` the lines name the engine.
fn print(
    json: bool,
    probes: &[Probe],
    styles: &[String],
    browsers: &[(Engine, crate::tools::Found)],
) -> Result<()> {
    if json {
        return print_json(&probes);
    }
    let mut warned = HashSet::new();
    // The widths whose tree printed whole, with the tree.
    let mut trees: Vec<(&str, &Vec<ax::Node>, bool)> = Vec::new();
    // The widths whose cookies printed whole, with the cookie list.
    let mut listed_cookies: Vec<(&str, &Vec<page::auth::CookieInfo>)> = Vec::new();
    for probe in probes {
        let width = probe.label.as_str();
        for line in probe.report.lines(styles) {
            println!("{width} {line}");
        }
        if let Some(cookies) = &probe.report.cookies {
            let same = listed_cookies.iter().find(|(_, earlier)| *earlier == cookies);
            if cookies.is_empty() {
                println!("{width} cookies: none");
            } else if let Some((earlier, _)) = same {
                println!("{width} cookies: as at {earlier}");
            } else {
                listed_cookies.push((width, cookies));
                for cookie in cookies {
                    println!("{width} cookie: {}", cookie.line());
                }
            }
        }
        if let Some(tree) = &probe.report.ax {
            let cut = probe.report.ax_cut;
            let same = trees.iter().find(|(_, earlier, was)| *earlier == tree && *was == cut);
            if tree.is_empty() {
                println!("{width} ax: no nodes");
            } else if let Some((earlier, ..)) = same {
                println!("{width} ax: as at {earlier}");
            } else {
                trees.push((width, tree, cut));
                for node in tree.iter().take(ax::SHOWN) {
                    println!("{width} ax: {}", node.line());
                }
                if tree.len() > ax::SHOWN {
                    println!("{width} ax: {} more nodes", tree.len() - ax::SHOWN);
                }
            }
            if cut {
                println!("{width} ax: deeper levels left out");
            }
        }
        for warning in &probe.warnings {
            // A warning both engines raised at the width names neither. Each prints once, at the
            // first width that has it, naming every width that has it: an untagged one once in
            // all, a tagged one once per engine.
            // The engine that alone raised the warning at a probe's width, or None for both.
            let alone = |it: &Probe| {
                let other = |o: &Probe| o.engine != it.engine && o.place == it.place;
                let both = probes.iter().any(|o| other(o) && o.warnings.contains(warning));
                (!both).then_some(it.engine)
            };
            let engine = alone(probe);
            if warned.insert((engine, warning)) {
                let mut widths: Vec<String> = Vec::new();
                for it in probes.iter().filter(|it| it.warnings.contains(warning)) {
                    if alone(it) == engine && !widths.contains(&it.place) {
                        widths.push(it.place.clone());
                    }
                }
                // With two engines the lines name the engine after the width.
                let tag = engine.map(|engine| page::engine_tag(browsers, engine));
                // A place with a scheme has a space, so places join with ", " then.
                let schemed = probes.iter().any(|probe| probe.scheme.is_some());
                let (widths, tag) =
                    (widths.join(if schemed { ", " } else { "," }), tag.unwrap_or_default());
                println!("{widths}{tag} warning: {}", short(warning));
            }
        }
    }
    for probe in probes {
        for line in probe.differs.iter().take(DIFFERS) {
            println!("differs: {} {line}", probe.place);
        }
        if probe.differs.len() > DIFFERS {
            println!("differs: {} {} more", probe.place, probe.differs.len() - DIFFERS);
        }
    }
    Ok(())
}

/// With `--serve`, `target` is optional so clap gives a bare `--contrast /pricing` the path as
/// its selector; pull a server path back out as `target` and leave `--contrast` on `body`.
fn resolve_serve_contrast(args: &mut Args) {
    if args.serve.is_none() || args.target.is_some() {
        return;
    }
    let Some(index) = args.contrast.iter().position(|value| value.starts_with('/')) else {
        return;
    };
    let path = args.contrast.remove(index);
    if !args.contrast.iter().any(|value| value == "body") {
        args.contrast.insert(index, "body".to_owned());
    }
    args.target = Some(path);
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct ProbeCli {
        #[command(flatten)]
        args: Args,
    }

    fn parsed(argv: &[&str]) -> Args {
        let mut args = ProbeCli::try_parse_from(argv).unwrap().args;
        resolve_serve_contrast(&mut args);
        args
    }

    #[test]
    fn serve_bare_contrast_does_not_steal_path_target() {
        let args = parsed(&["probe", "--serve", "--contrast", "/pricing"]);
        assert_eq!(args.target.as_deref(), Some("/pricing"));
        assert_eq!(args.contrast, ["body"]);

        let args = parsed(&["probe", "--serve", "--contrast", "main", "--contrast", "/pricing"]);
        assert_eq!(args.target.as_deref(), Some("/pricing"));
        assert_eq!(args.contrast, ["main", "body"]);

        let args = parsed(&["probe", "--serve", "--contrast", "/pricing", "--contrast", ".card"]);
        assert_eq!(args.target.as_deref(), Some("/pricing"));
        assert_eq!(args.contrast, ["body", ".card"]);

        let args = parsed(&["probe", "--serve", "--contrast", "body", "--contrast", "/pricing"]);
        assert_eq!(args.target.as_deref(), Some("/pricing"));
        assert_eq!(args.contrast, ["body"]);

        // A real selector or an already-present target stays untouched.
        let args = parsed(&["probe", "--serve", "--contrast", "main"]);
        assert_eq!(args.target, None);
        assert_eq!(args.contrast, ["main"]);

        let args = parsed(&["probe", "--serve", "--contrast", "/pricing", "/other"]);
        assert_eq!(args.target.as_deref(), Some("/other"));
        assert_eq!(args.contrast, ["/pricing"]);
    }
}
