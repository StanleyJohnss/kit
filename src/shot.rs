//! `kit shot`: screenshots of a page at several widths and color schemes, taken the way the
//! projects' `scripts/shot.mjs` takes them with Playwright.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::Ctx;
use crate::browser::{self, View};
use crate::img::{self, Format};
use crate::output::{FileResult, file_line, print_files, usage};
use crate::page::{self, Area, Browser, Clip, Engine, Grab, Launch, Load, Page, Stop, evaluate};
use crate::project::{absolute, default_out, out_dir, words};
use crate::views::{self, Tabs, Timings, millis};
use crate::{css, dev, process, serve, site, tools};

mod compare;
pub(crate) mod steps;

pub use steps::not_a_command as not_a_steps_command;

/// The hidden `--help-steps` of `kit shot`, `kit site` and `kit site check`, which main answers
/// before it looks for the project.
#[derive(clap::Args)]
pub struct HelpSteps {
    /// Print the grammar of a steps file, as `kit skill steps` does.
    #[arg(long, hide = true, alias = "steps-help")]
    pub help_steps: bool,
}

#[derive(clap::Args)]
pub struct Args {
    /// A URL or a local HTML file; with --serve a path such as /pricing [default: /]. Several
    /// targets are each shot into one directory, as --pages shoots its paths.
    #[arg(required_unless_present_any = ["pages", "serve", "help_steps"])]
    target: Vec<String>,
    #[command(flatten)]
    pub(crate) help: HelpSteps,
    /// Shoot every page of `[page] pages` in kit.toml (the server's own with --serve=NAME) on
    /// the --base site or the --serve server into one directory.
    #[arg(long, conflicts_with = "target")]
    pages: bool,
    /// The site --pages shoots without --serve, such as localhost:4321.
    #[arg(long, value_name = "URL")]
    base: Option<String>,
    /// With --pages and pages = "sitemap", the most pages of the sitemap to shoot, the first in
    /// its order [default: 100]; listed pages are shot whole.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    max_pages: Option<u64>,
    /// Shoot the project's dev server NAME of [dev.servers], web by default: the one this
    /// worktree runs, or one kit dev starts and kit stops after the run.
    #[arg(long, value_name = "NAME", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = dev::DEFAULT, conflicts_with = "base")]
    serve: Option<String>,
    /// With --pages --serve, also shoot commit REF from a temporary worktree and its own server,
    /// into OUT/current and OUT/<REF>, and compare the two as kit img diff does.
    #[arg(long, value_name = "REF", conflicts_with = "steps")]
    compare: Option<String>,
    /// The output file, or a directory for several [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Viewport widths, comma-separated [default: 1440].
    #[arg(long, value_delimiter = ',')]
    width: Vec<u32>,
    /// Viewport height [default: 900].
    #[arg(long)]
    height: Option<u32>,
    /// Device pixel ratio [default: 2 for widths under 600, else 1].
    #[arg(long)]
    dpr: Option<f64>,
    /// Emulate a phone: isMobile and touch. --mobile=false turns off kit.toml's mobile.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    mobile: Option<bool>,
    /// Color schemes, comma-separated [default: light].
    #[arg(long, value_delimiter = ',', ignore_case = true)]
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
    /// Capture the whole page instead of the viewport. --full=false turns off kit.toml's full.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    full: Option<bool>,
    /// Capture the first element that matches a CSS selector.
    #[arg(long, value_name = "CSS")]
    selector: Option<String>,
    /// With --selector, capture every match, one file each: `-1`, `-2`…
    #[arg(long, requires = "selector")]
    all: bool,
    /// With --all, name each match's file after the words of this attribute's value, such as
    /// data-id; a match without one gets its number.
    #[arg(long, value_name = "ATTR", requires = "all")]
    name_attr: Option<String>,
    /// Grow each --selector capture, or a shot step's selector, by PX CSS pixels on each side,
    /// within the page.
    #[arg(long, value_name = "PX")]
    pad: Option<u32>,
    /// Capture a box of the page in CSS pixels; it wins over --full.
    #[arg(long, value_name = "X,Y,W,H", value_parser = clip_box, conflicts_with = "selector")]
    clip: Option<[f64; 4]>,
    /// Hide the elements that match a CSS selector and keep their space; repeatable.
    #[arg(long, value_name = "CSS")]
    hide: Vec<String>,
    /// With a local HTML target, a stylesheet put before the page's own styles; repeatable, in
    /// order.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["pages", "serve"])]
    css: Vec<PathBuf>,
    /// Make sticky elements static and fixed ones absolute, once at the page's top or bottom.
    #[arg(long)]
    unstick: bool,
    /// Stop CSS animations, transitions and Web Animations where they are.
    #[arg(long)]
    freeze: bool,
    /// Set every animation to MS milliseconds and stop it there; implies --freeze.
    #[arg(long, value_name = "MS")]
    at: Option<u64>,
    /// Stop the page's timers, intervals and requestAnimationFrame before the capture, at 10 s
    /// of its script time; implies --freeze.
    #[arg(long)]
    freeze_scripts: bool,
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
    /// png, or jpeg with an optional quality such as jpeg:70 [default: png, or jpeg for a .jpg --out].
    #[arg(long, value_parser = capture_format)]
    format: Option<Format>,
    /// Also cut each capture into strips of this many pixels: `-part1`, `-part2`…
    #[arg(long, value_name = "PX", value_parser = clap::value_parser!(u32).range(1..))]
    slice: Option<u32>,
    /// After a target's captures, one sheet of every width and scheme within the budget of an
    /// image an agent looks at: NAME-sheet.png.
    #[arg(long, conflicts_with_all = ["all", "steps"])]
    sheet: bool,
    /// Captures to look at: device pixel ratio 1, each cut into strips an agent sees whole;
    /// the output lists the strips.
    #[arg(long, conflicts_with_all = ["dpr", "slice"])]
    look: bool,
    /// Take defaults from `[shot.preset.NAME]` in kit.toml.
    #[arg(long)]
    preset: Option<String>,
    /// Run the steps of a TOML file (opens, waits, scripts, clicks, typing, checks) in one tab
    /// per width and scheme, print its checks and save the captures it names.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["all", "hide", "unstick", "freeze", "at", "freeze_scripts", "pages"])]
    steps: Option<PathBuf>,
    /// Let the --steps file's save-auth steps write the session files they name.
    #[arg(long, requires = "steps")]
    save_auth: bool,
    /// With --steps, run every view after a view's step failed; by default the views after it
    /// are not run, and --jobs above 1 runs every view too.
    #[arg(long, requires = "steps")]
    keep_going: bool,
    /// Browser engines, comma-separated or repeated: chromium, webkit or both, one after the
    /// other; WebKit's captures end in -webkit [default: chromium].
    #[arg(long, value_delimiter = ',', ignore_case = true)]
    engine: Vec<Engine>,
    /// Seconds to wait for a browser slot, the page and network idle; --wait-for and --wait-js
    /// get at least 5 more.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Views to capture at once, each in a tab under a browser slot of its own; 1 captures them
    /// in order [default: 4, or 1 with [page] setup or --steps]; --steps runs every view from 2.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    jobs: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Scheme {
    Light,
    Dark,
}

impl<'de> Deserialize<'de> for Scheme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Scheme, D::Error> {
        let text = String::deserialize(deserializer)?;
        <Scheme as clap::ValueEnum>::from_str(&text, true)
            .map_err(|_| serde::de::Error::custom(format!("{text}: use light or dark")))
    }
}

/// A list in kit.toml that cannot be empty: an empty width or scheme asks for no screenshots.
pub(crate) fn non_empty<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let list = Vec::<T>::deserialize(deserializer)?;
    if list.is_empty() {
        return Err(serde::de::Error::custom("the list needs at least one value"));
    }
    Ok(Some(list))
}

/// `--format` of kit shot: PNG or JPEG, the formats Chromium captures.
fn capture_format(text: &str) -> Result<Format, String> {
    let name = text.split(':').next().unwrap_or(text);
    if !["png", "jpeg", "jpg"].iter().any(|known| name.eq_ignore_ascii_case(known)) {
        return Err(format!("{text}: use png, jpeg or jpeg:QUALITY; kit img convert writes webp"));
    }
    text.parse()
}

/// `--clip X,Y,W,H`: a box with a corner at 0 or more and a width and height above 0.
pub(crate) fn clip_box(text: &str) -> Result<[f64; 4], String> {
    let [x, y, width, height] = img::four::<f64>(text)?;
    if [x, y, width, height].iter().any(|part| !part.is_finite())
        || x < 0.0
        || y < 0.0
        || width <= 0.0
        || height <= 0.0
    {
        return Err(format!("{text}: X and Y must be 0 or more, W and H above 0"));
    }
    Ok([x, y, width, height])
}

/// `format` in `[shot]` and its presets.
fn capture_format_setting<'de, D>(deserializer: D) -> Result<Option<Format>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    capture_format(&text).map(Some).map_err(serde::de::Error::custom)
}

/// `[shot]` in kit.toml: defaults for every shot and presets.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShotConfig {
    #[serde(default, deserialize_with = "non_empty")]
    width: Option<Vec<u32>>,
    height: Option<u32>,
    dpr: Option<f64>,
    mobile: Option<bool>,
    #[serde(default, deserialize_with = "non_empty")]
    scheme: Option<Vec<Scheme>>,
    full: Option<bool>,
    settle: Option<u64>,
    #[serde(default, deserialize_with = "capture_format_setting")]
    format: Option<Format>,
    #[serde(default)]
    preset: HashMap<String, Preset>,
}

/// `[shot.preset.NAME]`: defaults that `--preset NAME` applies over `[shot]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    #[serde(default, deserialize_with = "non_empty")]
    width: Option<Vec<u32>>,
    height: Option<u32>,
    dpr: Option<f64>,
    mobile: Option<bool>,
    #[serde(default, deserialize_with = "non_empty")]
    scheme: Option<Vec<Scheme>>,
    full: Option<bool>,
    settle: Option<u64>,
    #[serde(default, deserialize_with = "capture_format_setting")]
    format: Option<Format>,
}

/// Everything one run needs, resolved from the flags, the preset, `[shot]` and the defaults.
pub(crate) struct Plan {
    /// The engines in the order they run, each with its browser, found before a dev server
    /// starts, so a missing browser costs no start.
    browsers: Vec<(Engine, tools::Found)>,
    load: Load,
    views: Vec<View>,
    full: bool,
    selector: Option<String>,
    all: bool,
    name_attr: Option<String>,
    /// CSS pixels around a selector's match.
    pad: f64,
    clip: Option<[f64; 4]>,
    /// The page's changes before the capture.
    prepare: Prepare,
    format: Format,
    slice: Option<u32>,
    sheet: bool,
    look: bool,
    /// The target's files, one per view; empty with `--pages`.
    paths: Vec<PathBuf>,
    /// With `--pages`, each page's URL and files.
    pages: Vec<(String, Vec<PathBuf>)>,
    /// The views captured at once.
    jobs: usize,
    steps: Option<steps::Steps>,
    /// With `--keep-going`, the views after one whose step failed still run.
    keep_going: bool,
    /// With `--steps` one view at a time and no `--json`, each step's lines print as it ends.
    live: bool,
    /// The server of `--serve`, stopped when the plan is dropped if kit started it.
    server: Option<dev::Served>,
    /// With `--compare`, the folders and the server and worktree of REF, whose pages follow the
    /// current ones in `pages`.
    compare: Option<compare::Compare>,
    other: Option<compare::Other>,
}

impl Plan {
    /// The plan of a steps file whose steps take no capture, as `kit probe --steps` runs: `jobs`
    /// views at once, and every view after one whose step failed.
    pub(crate) fn for_steps(
        browsers: Vec<(Engine, tools::Found)>,
        load: Load,
        views: Vec<View>,
        jobs: usize,
    ) -> Plan {
        Plan {
            browsers,
            load,
            views,
            full: false,
            selector: None,
            all: false,
            name_attr: None,
            pad: 0.0,
            clip: None,
            prepare: Prepare { hide: Vec::new(), unstick: false, freeze: false, at: None },
            format: Format::Png,
            slice: None,
            sheet: false,
            look: false,
            paths: Vec::new(),
            pages: Vec::new(),
            jobs,
            steps: None,
            keep_going: true,
            live: false,
            server: None,
            compare: None,
            other: None,
        }
    }

    /// The engines in the order they run, each with its browser.
    pub(crate) fn browsers(&self) -> &[(Engine, tools::Found)] {
        &self.browsers
    }

    /// The views, as the flags give them.
    pub(crate) fn views(&self) -> &[View] {
        &self.views
    }
}

/// What kit changes on the page before it captures it.
struct Prepare {
    hide: Vec<String>,
    unstick: bool,
    freeze: bool,
    at: Option<u64>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let mut plan = plan(ctx, args)?;
    // One browser slot, and more as views run at once.
    let tabs = Tabs::take(plan.jobs, plan.load.timeout)?;
    // The engines run one after the other under the same slots, Chromium first. kit closes its
    // contexts in the shared Chromium before WebKit starts, and the Chromium itself stays under
    // its keeper, which stops it once it idles. A failed capture or step does not keep the next
    // engine from running; a browser that fails to start ends the run after what those before
    // it did.
    let timeout = plan.load.timeout;
    if let Some(steps) = &plan.steps {
        let (entries, failure) = steps::run_engines(&plan, steps, &tabs, None)?;
        drop(tabs);
        if plan.live {
            steps::print_count(&entries);
            return steps::outcome(&entries, failure);
        }
        return steps::print(ctx.json, &entries, failure);
    }
    // Each capture is followed by its strips. The files written before a failure are on disk, so
    // they are listed too.
    let target = [(plan.load.url.clone(), plan.paths.clone())];
    let targets = if plan.pages.is_empty() { &target[..] } else { &plan.pages[..] };
    let (mut files, mut failures) = (Vec::new(), Vec::new());
    // The captures the engines before took, which the last one's sheet needs.
    let mut written = HashSet::new();
    for &(engine, ref found) in &plan.browsers {
        let (earlier, mut captured) = (&written, Vec::new());
        // With --compare, REF's pages follow the current ones, so its views follow theirs.
        let shot = page::run(Launch::new(engine, found, timeout), async |browser| {
            shoot(browser, &plan, targets, engine, earlier, &mut captured, &tabs).await
        });
        match shot {
            Ok((more, failed)) => {
                written.extend(captured);
                files.extend(more);
                if !failed.is_empty() {
                    failures.push(failed);
                }
                // A comparison with a failed capture compares nothing, so the run ends here.
                if plan.compare.is_some() && !failures.is_empty() {
                    break;
                }
            }
            Err(error) if files.is_empty() && failures.is_empty() => return Err(error),
            Err(error) => {
                failures.push(vec![error]);
                break;
            }
        }
    }
    drop(tabs);
    let failure = views::failure(failures);
    if let Some(compare) = plan.compare.take() {
        // The servers and the worktree go before the comparison, which prints instead of the
        // captures but for those with warnings.
        drop((plan.other.take(), plan.server.take()));
        if let Some(failure) = failure {
            print_files(ctx.json, &files)?;
            return Err(failure);
        }
        let warned: Vec<_> = files.into_iter().filter(|file| !file.warnings.is_empty()).collect();
        if ctx.json {
            // stdout holds the comparison's JSON alone.
            for file in &warned {
                let _ = writeln!(std::io::stderr(), "kit: warning: {}", file_line(file));
            }
        } else {
            print_files(false, &warned)?;
        }
        let compared = compare.diff(ctx);
        if process::interrupted() != 0 {
            return Err(anyhow!("interrupted"));
        }
        return compared;
    }
    print_files(ctx.json, &files)?;
    failure.map_or(Ok(()), Err)
}

/// What the lines of `engine` add after the view when two engines run: ` webkit`.
fn engine_tag(plan: &Plan, engine: Engine) -> String {
    page::engine_tag(&plan.browsers, engine)
}

/// Captures each target's views in `engine`, as many at once as `tabs` allows, and adds the
/// paths `--jobs 1` would have captured to `captured`; after the last engine's views of a
/// target, its sheet, once the engines before took theirs (`earlier`). A failure, a sheet's
/// included, starts no more views. `targets` hold Chromium's names; a view without a path is
/// not taken. Gives the files in the views' order, those a failed capture wrote before it
/// failed and those of the captures under way beside a failure included, and the failures in
/// the same order.
async fn shoot(
    browser: Browser<'_>,
    plan: &Plan,
    targets: &[(String, Vec<PathBuf>)],
    engine: Engine,
    earlier: &HashSet<PathBuf>,
    captured: &mut Vec<PathBuf>,
    tabs: &Tabs,
) -> (Vec<FileResult>, Vec<anyhow::Error>) {
    let tag = engine_tag(plan, engine);
    let (before, last) = plan.browsers.split_at(plan.browsers.len() - 1);
    let last = last[0].0 == engine;
    let page_name =
        |url: &str| if plan.pages.is_empty() { String::new() } else { format!("{url} ") };
    // Each view's target and its place among the target's views.
    let views: Vec<(usize, usize)> = (targets.iter().enumerate())
        .flat_map(|(target, (_, paths))| {
            (0..plan.views.len().min(paths.len())).map(move |view| (target, view))
        })
        .collect();
    // The files each view wrote, failed ones included, and each target's sheet.
    let written: RefCell<Vec<Vec<FileResult>>> =
        RefCell::new((0..views.len()).map(|_| Vec::new()).collect());
    let sheets: RefCell<Vec<Option<Result<FileResult>>>> =
        RefCell::new((0..targets.len()).map(|_| None).collect());
    let view = async |index: usize, waited| {
        let (target, at) = views[index];
        let ((url, paths), view) = (&targets[target], plan.views[at]);
        let load = Load { url: url.clone(), ..plan.load.clone() };
        let path = engine_path(&paths[at], engine);
        let mut files = Vec::new();
        let result = capture(browser, plan, &load, view, &path, waited, &mut files).await;
        written.borrow_mut()[index] = files;
        result.map(|()| path).map_err(|error| {
            let scheme = if view.dark { " dark" } else { "" };
            error.context(format!("{}{}px{scheme}{tag}", page_name(url), view.width))
        })
    };
    // After the last engine's views of a target, in the views' order, its sheet; a sheet that
    // fails starts no more views, as it stops the targets after it with --jobs 1.
    let then = async |index: usize| {
        let target = views[index].0;
        if !(plan.sheet && last) || views.get(index + 1).is_some_and(|next| next.0 == target) {
            return true;
        }
        let (url, paths) = &targets[target];
        let page = page_name(url);
        // A capture an engine before did not take leaves the target without its sheet.
        let missed = before.iter().find(|&&(engine, _)| {
            !paths.iter().all(|path| earlier.contains(&engine_path(path, engine)))
        });
        if let Some(&(missed, _)) = missed {
            let name = missed.name();
            let _ =
                writeln!(std::io::stderr(), "kit: {page}sheet left out: {name} failed a capture");
            return true;
        }
        let sheet = sheet(plan, paths).await.map_err(|error| error.context(format!("{page}sheet")));
        let made = sheet.is_ok();
        sheets.borrow_mut()[target] = Some(sheet);
        made
    };
    let results = views::run_then(tabs, views.len(), view, then).await;
    let (mut written, mut sheets) = (written.into_inner(), sheets.into_inner());
    let (mut files, mut failures) = (Vec::new(), Vec::new());
    for (index, result) in results.into_iter().enumerate() {
        files.append(&mut written[index]);
        match result {
            Ok(path) if failures.is_empty() => captured.push(path),
            Ok(_) => {}
            Err(error) => failures.push(error),
        }
        // A target's sheet follows its last view.
        let target = views[index].0;
        if views.get(index + 1).is_some_and(|next| next.0 == target) {
            continue;
        }
        match sheets[target].take() {
            Some(Ok(sheet)) => files.push(sheet),
            Some(Err(error)) => failures.push(error),
            None => {}
        }
    }
    (files, failures)
}

fn plan(ctx: &Ctx, args: Args) -> Result<Plan> {
    seconds(args.timeout)?;
    let config = ctx.project.as_ref().map(|project| &project.config.shot);
    let empty = ShotConfig::default();
    let shot = config.unwrap_or(&empty);
    let preset = match &args.preset {
        Some(name) => Some(shot.preset.get(name).ok_or_else(|| {
            let mut names: Vec<_> = shot.preset.keys().map(String::as_str).collect();
            names.sort_unstable();
            let config = ctx.project.as_ref().and_then(|project| project.config_path.as_ref());
            usage(match (config, names.is_empty()) {
                (None, _) => format!("--preset {name}: there is no kit.toml"),
                (Some(_), true) => format!("--preset {name}: kit.toml has no [shot.preset.*]"),
                (Some(_), false) => format!(
                    "--preset {name}: no [shot.preset.{name}] in kit.toml (presets: {})",
                    names.join(", ")
                ),
            })
        })?),
        None => None,
    };
    // A flag wins over the preset, and the preset over [shot].
    macro_rules! pick {
        ($field:ident) => {
            preset.and_then(|preset| preset.$field.clone()).or_else(|| shot.$field.clone())
        };
    }
    let widths = Some(args.width).filter(|widths| !widths.is_empty()).or(pick!(width));
    let widths = widths.unwrap_or_else(|| vec![1440]);
    let height = args.height.or(pick!(height)).unwrap_or(900);
    browser::check_sizes(&widths, height)?;
    // --look takes a capture at the size the page is laid out, and refuses --dpr.
    let dpr = if args.look { Some(1.0) } else { args.dpr.or(pick!(dpr)) };
    browser::check_dpr(dpr)?;
    let mobile = args.mobile.or(pick!(mobile)).unwrap_or(false);
    let schemes = Some(args.scheme).filter(|schemes| !schemes.is_empty()).or(pick!(scheme));
    let schemes = schemes.unwrap_or_else(|| vec![Scheme::Light]);
    // A file name in --out picks the format unless --format says otherwise.
    let named = args.out.as_deref().map(named_format).transpose()?.flatten();
    let format = Format::choose(args.format, named, pick!(format).unwrap_or(Format::Png))?;
    let mut views = Vec::new();
    for &width in &widths {
        for &scheme in &schemes {
            views.push(View::new(width, height, dpr, mobile, scheme == Scheme::Dark));
        }
    }
    let distinct: HashSet<_> = views.iter().map(|view| (view.width, view.dark)).collect();
    if distinct.len() < views.len() {
        return Err(usage("the same width or scheme is listed twice"));
    }
    // clap counts the --pages flag as given when it is off, so --base cannot require it.
    if args.base.is_some() && !args.pages {
        return Err(usage("--base goes with --pages"));
    }
    if args.pages && args.base.is_none() && args.serve.is_none() {
        return Err(usage("--pages needs --base or --serve"));
    }
    if args.max_pages.is_some() && !args.pages {
        return Err(usage("--max-pages goes with --pages"));
    }
    if args.steps.is_some() && named.is_some() {
        return Err(usage("--out with --steps is a directory: the steps name the files"));
    }
    if args.pages && named.is_some() {
        return Err(usage("--out with --pages is a directory: each page gets its files"));
    }
    if args.compare.is_some() && !(args.pages && args.serve.is_some()) {
        return Err(usage("--compare goes with --pages and --serve"));
    }
    // Sheets and strips in the two folders would be compared as pages.
    if args.compare.is_some() && (args.sheet || args.look || args.slice.is_some()) {
        return Err(usage(
            "--compare compares page captures and goes without --sheet, --look and --slice",
        ));
    }
    // Several targets are shot as --pages shoots its paths, each into its own files.
    let several = args.target.len() > 1;
    if several {
        let alone = [
            (args.steps.is_some(), "--steps takes one target: the steps open their own pages"),
            (!args.css.is_empty(), "--css takes one local HTML target"),
            (named.is_some(), "--out with several targets is a directory: each gets its files"),
        ];
        if let Some((_, message)) = alone.into_iter().find(|(given, _)| *given) {
            return Err(usage(message));
        }
    }
    let compare = args.compare.as_deref();
    let compare = compare.map(|at| compare::prepare(ctx, at, args.out.as_deref())).transpose()?;
    let first = args.target.first().map(String::as_str);
    let path = if args.pages { "/" } else { first.unwrap_or("/") };
    // With --serve the run is checked on a stand-in server first, so a mistake starts nothing.
    // Without --serve or --base, every target's URL is computed once and reused for file naming
    // and --auth binding.
    let mut target_urls: Vec<(&str, String, &str)> = Vec::new();
    let url = match (&args.serve, &args.base) {
        (Some(name), _) => {
            dev::served_project(ctx, name)?;
            let first = dev::stand_in(path)?;
            for target in args.target.iter().skip(1) {
                dev::stand_in(target)?;
            }
            first
        }
        // A local file is not a site, and its sitemap would be fetched.
        (None, Some(base)) => site::site_url(base)
            .map_err(|_| usage(format!("--base {base}: not an http:// or https:// URL")))?
            .into(),
        (None, None) => {
            for target in &args.target {
                target_urls.push((target.as_str(), page::target_url(target)?, ""));
            }
            target_urls.first().map(|(_, url, _)| url.clone()).unwrap_or_default()
        }
    };
    let target_paths: Vec<(String, String)> = match (several, &args.serve) {
        (true, Some(_)) => {
            args.target.iter().map(|target| (target.clone(), String::new())).collect()
        }
        _ => Vec::new(),
    };
    // With --css kit opens the target on its own server; the files are named after the target.
    let open = if args.css.is_empty() { url.clone() } else { styled_url(ctx, &url, &args.css)? };
    let out = match &compare {
        Some(compare) => Some((compare.current.as_path(), false)),
        None => args.out.as_deref().map(|out| (out, named.is_some())),
    };
    let several_schemes = schemes.len() > 1;
    let engines = page::engines(&args.engine);
    // With several views every file name ends in the view's suffix, after the strips'.
    let slice = (args.slice.is_some() || args.look) && views.len() == 1;
    let source = args.pages.then(|| listed_pages(ctx, args.serve.as_deref())).transpose()?;
    let from = source.as_ref().map_or("", |(_, from)| from.as_str());
    let locale = page::locale(ctx.project.as_ref(), &args.time)?;
    if let Some((page::Pages::List(_), from)) = &source
        && args.max_pages.is_some()
    {
        eprintln!("kit: --max-pages left out: {from} lists the pages, all shot");
    }
    let most = args.max_pages.map_or(site::MAX_PAGES, |most| most as usize);
    let timeout = Duration::from_secs(args.timeout);
    // Read and validate --http-auth before fetching a sitemap so protected sitemaps can
    // authenticate and bad credentials files fail fast with exit 2.
    let targets = || target_urls.iter().skip(1).map(|(_, url, _)| url.as_str());
    let mut http_auth = page::auth::read_http_auth(&args.auth)?;
    if let Some(http_auth) = &mut http_auth {
        http_auth.bind([url.as_str()].into_iter().chain(targets()))?;
    }
    // The paths of --pages on `base`, which is `real` unless it is the stand-in.
    let page_list = |base: &str, real: bool, http_auth: Option<&page::auth::HttpAuth>| match &source
    {
        Some((pages, _)) => {
            page_paths(pages, base, real, most, timeout, locale.as_ref(), http_auth)
        }
        None => Ok(Vec::new()),
    };
    // The files are named after `url`, and the steps start on `open`. The steps file is read
    // once, and resolved again on the server.
    let steps_file =
        args.steps.as_deref().map(|path| steps::source(path, "--steps")).transpose()?;
    let resolve = |url: &str, open: &str, wanted: &[(String, String)]| -> Result<_> {
        let read = |file| steps::read(file, open, slice, mobile);
        let steps = steps_file.as_ref().map(read).transpose()?;
        // Steps that take no capture need no output directory. The files are Chromium's names,
        // which each engine's come from.
        let (paths, pages) = if args.pages {
            let pages = page_files(ctx, url, wanted, from, out, &views, several_schemes, format)?;
            (Vec::new(), pages)
        } else if several {
            let from = "the targets";
            let pages = match &args.serve {
                Some(_) => {
                    page_files(ctx, url, &target_paths, from, out, &views, several_schemes, format)
                }
                None => named_files(ctx, &target_urls, from, out, &views, several_schemes, format),
            }?;
            (Vec::new(), pages)
        } else if steps.as_ref().is_some_and(|steps| !steps.shoots) {
            (Vec::new(), Vec::new())
        } else {
            (output_paths(ctx, out, url, "", &views, several_schemes, format)?, Vec::new())
        };
        Ok((steps, paths, pages))
    };
    // A sitemap is read on the real site: on --base now, on the server once it answers.
    let mut wanted = page_list(&url, args.serve.is_none(), http_auth.as_ref())?;
    let (mut steps, paths, mut pages) = resolve(&url, &open, &wanted)?;
    if let Some(steps) = &steps {
        if steps.saves_auth && !args.save_auth {
            return Err(usage(
                "--steps: a save-auth step writes a session file only with --save-auth",
            ));
        }
        steps.view_deadline(Duration::from_secs(args.timeout))?;
        if engines.len() > 1 {
            steps.check_engines(&views, args.slice.is_some() || args.look)?;
        }
    }
    if args.pad.is_some()
        && args.selector.is_none()
        && !steps.as_ref().is_some_and(steps::Steps::selects)
    {
        return Err(usage("--pad goes with --selector or a shot step with selector"));
    }
    // REF's pages, the current ones, named as they are in their own folder.
    let other_pages = |url: &str, wanted: &[(String, String)]| match &compare {
        Some(compare) => {
            let out = Some((compare.other.as_path(), false));
            page_files(ctx, url, wanted, from, out, &views, several_schemes, format)
        }
        None => Ok(Vec::new()),
    };
    let mut others = other_pages(&url, &wanted)?;
    // They may exit 2, so before the captures are cleared and the servers start. Steps open
    // their own URLs, the target's only when they start on it. A served URL is on localhost,
    // as the stand-in is.
    let mut setup = page::setup(ctx.project.as_ref(), args.reduced_motion, &args.time)?;
    if let Some(steps) = &steps {
        steps.set_clock(&mut setup, args.time.clock.is_some());
    }
    setup.freeze_scripts = args.freeze_scripts;
    let opened: Vec<&str> = steps.as_ref().map_or(vec![&open], |steps| steps.urls().collect());
    let listed = pages.iter().chain(&others).map(|(url, _)| url.as_str());
    let urls: Vec<&str> = opened.into_iter().chain(listed).collect();
    for &engine in &engines {
        page::check_cookies(&setup, engine, urls.iter().copied())?;
    }
    // A session goes to the targets' origins, the server's once it starts. `url` already holds
    // the first target's URL, so only the remaining targets are chained.
    let mut auth = page::auth::read(&args.auth)?;
    if let Some(auth) = &mut auth {
        auth.bind([url.as_str()].into_iter().chain(targets()), &engines)?;
    }
    // What the engines cannot do exits 2 here, before a browser or server starts.
    let mut asks = page::Asks { views: views.clone(), clip: args.clip, ..Default::default() };
    if let Some(steps) = &steps {
        steps.asks(&mut asks);
    }
    page::check(&engines, &asks)?;
    let browsers = page::browsers(&engines)?;
    let files = paths.iter().chain(pages.iter().chain(&others).flat_map(|(_, files)| files));
    let mut dirs: HashSet<_> =
        files.filter_map(|file| file.parent()).map(Path::to_path_buf).collect();
    // The sitemap's pages are known only once the server answers, so their folders are made
    // before it starts, as listed pages' are.
    if args.pages {
        dirs.insert(named_dir(ctx, out.map(|(out, _)| out))?);
        dirs.extend(
            compare.as_ref().map(|compare| named_dir(ctx, Some(&compare.other))).transpose()?,
        );
    }
    // Every check has passed: kit's output directory is made only now, and in /tmp checked to
    // be this user's alone before kit removes anything in it.
    if args.out.is_none() && !dirs.is_empty() {
        default_out(ctx.project.as_ref(), "shot")?;
    }
    for dir in &dirs {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    if let Some(compare) = &compare {
        compare.clear()?;
    }
    let server = args.serve.as_deref().map(|name| dev::serve(ctx, name, path)).transpose()?;
    // The files' names come from the path alone, so only the URLs change, and the sitemap's
    // pages are known now.
    let url = match &server {
        Some(server) => {
            if let Some(http_auth) = &mut http_auth {
                http_auth.bind([server.url.as_str()].into_iter().chain(targets()))?;
            }
            wanted = page_list(&server.url, true, http_auth.as_ref())?;
            (steps, _, pages) = resolve(&server.url, &server.url, &wanted)?;
            server.url.clone()
        }
        None => open,
    };
    let other = match (&compare, &args.serve) {
        (Some(compare), Some(name)) => Some(compare.start(ctx, name)?),
        _ => None,
    };
    if let Some(other) = &other {
        others = other_pages(&other.url, &wanted)?;
    }
    pages.extend(others);
    if let Some(auth) = &mut auth {
        auth.bind(
            [url.as_str()]
                .into_iter()
                .chain(other.as_ref().map(|o| o.url.as_str()))
                .chain(targets()),
            &engines,
        )?;
        auth.opens(steps.iter().flat_map(|steps| steps.urls()));
    }
    if let Some(http_auth) = &mut http_auth {
        http_auth.bind(
            [url.as_str()]
                .into_iter()
                .chain(other.as_ref().map(|o| o.url.as_str()))
                .chain(targets()),
        )?;
    }
    setup.auth = auth.map(page::auth::Auth::ready);
    setup.http_auth = http_auth.map(page::auth::HttpAuth::ready);
    let load = Load {
        url,
        wait_for: args.wait_for,
        wait_js: args.wait_js,
        settle: args.settle.or(pick!(settle)).map_or(page::SETTLE, page::Settle::ms),
        timeout: Duration::from_secs(args.timeout),
        setup,
    };
    // Steps may change server state, so they take their views at once only when `--jobs` asks.
    let (jobs, keep_going) = match &steps {
        Some(steps) => steps.jobs(args.jobs, args.keep_going),
        None => (views::jobs(args.jobs, &load.setup), args.keep_going),
    };
    let live = steps.is_some() && jobs == 1 && !ctx.json;
    Ok(Plan {
        browsers,
        load,
        views,
        full: args.full.or(pick!(full)).unwrap_or(false),
        selector: args.selector,
        all: args.all,
        name_attr: args.name_attr,
        pad: args.pad.map_or(0.0, f64::from),
        clip: args.clip,
        prepare: Prepare {
            hide: page::hidden(ctx.project.as_ref()).into_iter().chain(args.hide).collect(),
            unstick: args.unstick,
            freeze: args.freeze || args.at.is_some() || args.freeze_scripts,
            at: args.at,
        },
        format,
        slice: args.slice,
        sheet: args.sheet,
        look: args.look,
        paths,
        pages,
        jobs,
        steps,
        keep_going,
        live,
        server,
        compare,
        other,
    })
}

/// The least `--timeout` taken for milliseconds, as a step's `timeout = MS` counts them: 1000
/// seconds is past any page's wait.
const MILLIS: u64 = 1000;

/// Refuses a `--timeout` of `MILLIS` or more with the call to type, its value in seconds, so
/// `--timeout 20000` meant as 20 s does not wait five hours.
pub(crate) fn seconds(timeout: u64) -> Result<()> {
    if timeout < MILLIS {
        return Ok(());
    }
    let seconds = timeout.div_ceil(1000).to_string();
    let mut args: Vec<String> =
        std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    // The value at the flag's place, however it was written (`020000`, `+20000`).
    let mut at = 0;
    while at < args.len() && args[at] != "--" {
        if args[at] == "--timeout" && at + 1 < args.len() {
            args[at + 1] = seconds.clone();
            at += 1;
        } else if args[at].starts_with("--timeout=") {
            args[at] = format!("--timeout={seconds}");
        }
        at += 1;
    }
    let call: Vec<String> = args.iter().map(|arg| crate::shell::word(arg)).collect();
    Err(usage(format!("--timeout is in seconds: kit {}", call.join(" "))))
}

/// `--css`: the URL of a local HTML target on kit's server in this process, which serves the
/// project's root when the target lies in it, so links to `../` still resolve, or else the
/// target's folder, and splices the stylesheets into every page as it is requested.
fn styled_url(ctx: &Ctx, target: &str, paths: &[PathBuf]) -> Result<String> {
    let parsed = url::Url::parse(target).ok().filter(|url| url.scheme() == "file");
    let file = parsed.as_ref().and_then(|url| url.to_file_path().ok()).filter(|it| css::html(it));
    let (Some(parsed), Some(file)) = (parsed, file) else {
        return Err(usage("--css goes with a local .html or .htm file as the target"));
    };
    let css = css::stylesheets(paths)?;
    // A target the server could not read would be captured as its 404 page.
    let unread = |error: std::io::Error| usage(format!("{target}: {error}"));
    std::fs::read(&file).map_err(unread)?;
    let file = file.canonicalize().map_err(unread)?;
    // The server hides dot files, and would answer 404 for the target itself, which it serves
    // under its name after links.
    if file.file_name().is_some_and(|name| name.as_encoded_bytes().starts_with(b".")) {
        return Err(usage(format!(
            "{target}: --css cannot serve {}, whose name starts with a dot",
            file.display()
        )));
    }
    let project = ctx.project.as_ref().and_then(|project| project.root.canonicalize().ok());
    let folder = file.parent().unwrap_or(Path::new("/")).to_path_buf();
    // The server leaves out paths through dot folders, so a target in one gets its folder.
    let dotted = |root: &PathBuf| {
        let inner = file.strip_prefix(root).map(|path| path.parent().unwrap_or(path));
        inner.is_ok_and(|inner| inner.iter().any(|part| part.as_encoded_bytes().starts_with(b".")))
    };
    let root = project.filter(|root| file.starts_with(root) && !dotted(root)).unwrap_or(folder);
    let options = serve::Options { css: Some(css), hide_dotfiles: true, quiet: true, page: None };
    let port = serve::styled(&root, options)?;
    let mut url = url::Url::parse(&format!("http://127.0.0.1:{port}/"))?;
    let parts = file.strip_prefix(&root).unwrap_or(&file).iter().map(|it| it.to_string_lossy());
    url.path_segments_mut().map_err(|()| anyhow!("{target}: no path"))?.clear().extend(parts);
    url.set_query(parsed.query());
    url.set_fragment(parsed.fragment());
    Ok(url.into())
}

/// `--pages`: the pages to shoot, `[dev.servers.NAME] pages` with `--serve=NAME` when it has
/// them, else `[page] pages`, and the key they come from.
fn listed_pages<'a>(ctx: &'a Ctx, serve: Option<&str>) -> Result<(&'a page::Pages, String)> {
    let project =
        ctx.project.as_ref().ok_or_else(|| usage("--pages: no [page] pages in kit.toml"))?;
    let (pages, from) = dev::pages(project, serve.unwrap_or(dev::DEFAULT));
    match pages {
        page::Pages::List(paths) if paths.is_empty() => {
            Err(usage(format!("--pages: no {from} in kit.toml")))
        }
        page::Pages::List(_) => Ok((pages, from)),
        page::Pages::Sitemap => Ok((pages, "the sitemap".into())),
    }
}

/// The paths `--pages` shoots on `base`, each with what its name gets after the URL's: the
/// listed ones, or with `pages = "sitemap"` the first `most` of the site's sitemap, which kit
/// reads only on the `real` site, never on a stand-in; a site without a sitemap fails. A
/// sitemap page whose name an earlier one has gets `-2`, `-3`… with a note, since the user
/// cannot edit the sitemap's paths as they can a list's.
fn page_paths(
    pages: &page::Pages,
    base: &str,
    real: bool,
    most: usize,
    timeout: Duration,
    locale: Option<&page::Locale>,
    http_auth: Option<&page::auth::HttpAuth>,
) -> Result<Vec<(String, String)>> {
    let page::Pages::Sitemap = pages else {
        return Ok(pages.listed().iter().map(|path| (path.clone(), String::new())).collect());
    };
    if !real {
        return Ok(Vec::new());
    }
    let base = url::Url::parse(base)?;
    let Some((urls, _)) = site::sitemap(&base, most, timeout, locale, http_auth)? else {
        bail!("--pages: pages = \"sitemap\", and {} has no sitemap", site::bare(&base));
    };
    let mut taken = HashSet::new();
    let mut paths = Vec::new();
    for url in urls {
        let (path, stem) = (url[url::Position::BeforePath..].to_owned(), url_stem(url.as_str()));
        let mut suffix = String::new();
        for count in 2.. {
            if taken.insert(file_key(&format!("{stem}{suffix}"))) {
                break;
            }
            suffix = format!("-{count}");
        }
        if !suffix.is_empty() {
            eprintln!(
                "kit: the sitemap: {path} is named {stem}{suffix}: an earlier page has its name"
            );
        }
        paths.push((path, suffix));
    }
    Ok(paths)
}

/// A file name as the disk compares it: without case on the Mac, whose disk takes `About` and
/// `about` for one file, as is on Linux.
fn file_key(name: &str) -> String {
    if cfg!(target_os = "macos") { name.to_lowercase() } else { name.to_owned() }
}

/// `--pages`: the URL and files of each of `paths` on `base`, named as the files of a target
/// with that URL followed by the path's suffix, in one directory; `from` names where the paths
/// come from in errors.
#[allow(clippy::too_many_arguments)]
fn page_files(
    ctx: &Ctx,
    base: &str,
    paths: &[(String, String)],
    from: &str,
    out: Option<(&Path, bool)>,
    views: &[View],
    several_schemes: bool,
    format: Format,
) -> Result<Vec<(String, Vec<PathBuf>)>> {
    let base = site::site_url(base)
        .map_err(|_| usage(format!("--base {base}: not an http:// or https:// URL")))?;
    let mut urls = Vec::new();
    for (path, suffix) in paths {
        let url = page::on_site(&base, path)
            .ok_or_else(|| usage(format!("{from}: {path} is not a path")))?;
        urls.push((path.as_str(), url.to_string(), suffix.as_str()));
    }
    named_files(ctx, &urls, from, out, views, several_schemes, format)
}

/// The URL and files of each target, given as it was typed, its URL and its suffix, named as
/// the files of a target with that URL followed by the suffix, or exit 2 when two of them would
/// make one file; `from` names where the targets come from in errors.
#[allow(clippy::too_many_arguments)]
fn named_files(
    ctx: &Ctx,
    targets: &[(&str, String, &str)],
    from: &str,
    out: Option<(&Path, bool)>,
    views: &[View],
    several_schemes: bool,
    format: Format,
) -> Result<Vec<(String, Vec<PathBuf>)>> {
    let mut pages = Vec::new();
    let mut owners: HashMap<String, (&str, PathBuf)> = HashMap::new();
    for &(path, ref url, suffix) in targets {
        let url = url.clone();
        let files = output_paths(ctx, out, &url, suffix, views, several_schemes, format)?;
        for file in &files {
            let key = file_key(&file.to_string_lossy());
            if let Some((other, earlier)) = owners.insert(key, (path, file.clone())) {
                let name = |file: &Path| {
                    file.file_name().unwrap_or_default().to_string_lossy().into_owned()
                };
                let (earlier, name) = (name(&earlier), name(file));
                let error = match earlier == name {
                    true => format!("{from}: {other} and {path} both make {name}"),
                    false => format!(
                        "{from}: {other} makes {earlier} and {path} makes {name}, one file on the \
                         Mac's disk"
                    ),
                };
                return Err(usage(error));
            }
        }
        pages.push((url, files));
    }
    Ok(pages)
}

/// The format a file name in `--out` asks for; `None` when `--out` names a directory.
fn named_format(out: &Path) -> Result<Option<Format>> {
    match Format::of_path(out) {
        Ok(Some(Format::Webp(_))) | Err(_) => {
            Err(usage(format!("--out {}: kit shot writes .png or .jpg", out.display())))
        }
        named => named,
    }
}

/// The directory of captures named after their URL: `--out`, else kit's `shot/`.
fn named_dir(ctx: &Ctx, out: Option<&Path>) -> Result<PathBuf> {
    let dir = out.map_or_else(|| out_dir(ctx.project.as_ref(), "shot"), Path::to_path_buf);
    Ok(absolute(&std::env::current_dir()?.join(dir)))
}

/// One path per view. `--out` with an image extension (`out` with `true`) names the file of a
/// single view, and several views add `-WIDTH` and the scheme before the extension; any other
/// `--out` is a directory, where the name is the URL's and `suffix`.
#[allow(clippy::too_many_arguments)]
fn output_paths(
    ctx: &Ctx,
    out: Option<(&Path, bool)>,
    url: &str,
    suffix: &str,
    views: &[View],
    several_schemes: bool,
    format: Format,
) -> Result<Vec<PathBuf>> {
    let (dir, stem, extension) = match out {
        Some((out, true)) => {
            let stem = out.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let extension = out.extension().unwrap_or_default().to_string_lossy().into_owned();
            let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty());
            let dir = absolute(&std::env::current_dir()?.join(dir.unwrap_or(Path::new("."))));
            (dir, stem, extension)
        }
        Some((out, false)) => {
            (named_dir(ctx, Some(out))?, url_stem(url), format.extension().into())
        }
        None => (named_dir(ctx, None)?, url_stem(url), format.extension().into()),
    };
    let stem = format!("{stem}{suffix}");
    if let Some((out, true)) = out
        && views.len() == 1
    {
        return Ok(vec![dir.join(out.file_name().unwrap_or_default())]);
    }
    let paths = views
        .iter()
        .map(|&view| dir.join(format!("{stem}{}.{extension}", view_suffix(view, several_schemes))));
    Ok(paths.collect())
}

/// What a capture's name gets after its stem for the view: `-WIDTH`, and the scheme unless it
/// is a single light one. The sheet strips it again.
fn view_suffix(view: View, several_schemes: bool) -> String {
    let scheme = scheme_name(view.dark, several_schemes);
    let scheme = scheme.map_or(String::new(), |name| format!("-{name}"));
    format!("-{}{scheme}", view.width)
}

/// The file of a capture in `engine` whose Chromium name is `path`: WebKit's ends its stem in
/// `-webkit`, so the strips and matches named after it carry it too.
fn engine_path(path: &Path, engine: Engine) -> PathBuf {
    match engine {
        Engine::Chromium => path.to_path_buf(),
        Engine::Webkit => suffixed(path, "webkit"),
    }
}

/// A file name from the URL: `/` is `index`, `/docs/intro/` is `docs-intro`, the query's words
/// follow the path's (`/?scenario=main` is `index-scenario-main`), and a local file is named
/// after its file name without the extension.
pub fn url_stem(url: &str) -> String {
    let url = url::Url::parse(url).ok();
    let decoded =
        |text: &str| percent_encoding::percent_decode_str(text).decode_utf8_lossy().into_owned();
    let stem = match url.as_ref() {
        Some(url) if url.scheme() == "file" => {
            let path = url.to_file_path().unwrap_or_default();
            words(&path.file_stem().unwrap_or_default().to_string_lossy())
        }
        Some(url) if matches!(url.scheme(), "http" | "https") => {
            let path = decoded(url.path());
            let path = words(path.strip_suffix(".html").unwrap_or(&path));
            let query = words(&decoded(url.query().unwrap_or_default()));
            match (path.is_empty(), query.is_empty()) {
                (_, true) => path,
                (true, false) => format!("index-{query}"),
                (false, false) => format!("{path}-{query}"),
            }
        }
        _ => String::new(),
    };
    let stem: String = stem.chars().take(60).collect();
    if stem.is_empty() { "index".into() } else { stem }
}

/// Takes one view and lists it in `files`, followed by its strips; with `--all`, each match
/// and its strips.
async fn capture(
    browser: Browser<'_>,
    plan: &Plan,
    load: &Load,
    view: View,
    path: &Path,
    waited: Duration,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let visit = page::visit(browser, load, view, async |page| {
        let started = Instant::now();
        let deadline = started + load.timeout;
        let _: bool = evaluate(page, hide_caret()).await?;
        let mut lazy_warnings = Vec::new();
        // With --full and --unstick, load lazy images after --hide (so hidden images are skipped
        // and bad selectors still fail fast) and before --unstick (so bottom-fixed elements use
        // the final page height if unsized lazy images grow the document).
        let unstick_full =
            plan.prepare.unstick && plan.full && plan.selector.is_none() && plan.clip.is_none();
        if unstick_full {
            if !plan.prepare.hide.is_empty() {
                prepare(page, &plan.prepare.hide, false).await?;
            }
            load_lazy_images(page, LazyScope::Full, deadline, &mut lazy_warnings).await?;
            prepare(page, &[], true).await?;
        } else if !plan.prepare.hide.is_empty() || plan.prepare.unstick {
            prepare(page, &plan.prepare.hide, plan.prepare.unstick).await?;
        }
        let shots = screenshot(
            page,
            plan,
            view,
            plan.selector.as_deref(),
            deadline,
            unstick_full,
            &mut lazy_warnings,
        )
        .await?;
        let overflow: i64 = evaluate(
            page,
            "document.documentElement.scrollWidth - document.documentElement.clientWidth".into(),
        )
        .await?;
        Ok((shots, overflow, lazy_warnings, started.elapsed()))
    })
    .await?;
    let ((shots, overflow, lazy_warnings, took), mut warnings) = (visit.value, visit.warnings);
    let mut timings = Timings { capture: millis(took), ..Timings::new(waited, visit.timings) };
    let (encoding, first) = (Instant::now(), files.len());
    warnings.extend(lazy_warnings);
    if overflow > 0 {
        warnings.push(format!("horizontal overflow {overflow}px"));
    }
    warnings.extend(visit.errors);
    // The image work runs on a blocking thread, so the other views' tabs and the browser's
    // events go on meanwhile.
    let (writing, path) = (plan.writing(), path.to_path_buf());
    let (written, more) = tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        (write_captures(writing, &path, shots, warnings, &mut files), files)
    })
    .await
    .context("writing the capture")?;
    files.extend(more);
    // The timings go on the view's capture, the first match's with --all.
    timings.encode = millis(encoding.elapsed());
    if let Some(file) = files.get_mut(first) {
        file.timings = Some(timings);
    }
    written
}

/// What writing a capture takes from the plan, for a blocking thread.
#[derive(Clone, Copy)]
struct Writing {
    all: bool,
    format: Format,
    slice: Option<u32>,
    look: bool,
}

impl Plan {
    fn writing(&self) -> Writing {
        Writing { all: self.all, format: self.format, slice: self.slice, look: self.look }
    }
}

/// Writes a view's capture, or with `--all` each match's, each followed by its strips.
fn write_captures(
    plan: Writing,
    path: &Path,
    shots: Vec<(Vec<u8>, Option<String>)>,
    mut warnings: Vec<String>,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    if !plan.all {
        return write_capture(&shots[0].0, warnings, plan, path, files);
    }
    // The page's warnings go on the first match's line, and the last one names the numbered
    // files left from an earlier run.
    let count = shots.len();
    let slicing = plan.slice.is_some() || plan.look;
    let paths = match_paths(path, shots.iter().map(|(_, value)| value.as_deref()), slicing);
    for (index, ((bytes, _), file)) in shots.iter().zip(&paths).enumerate() {
        let mut warnings = if index == 0 { std::mem::take(&mut warnings) } else { Vec::new() };
        if index + 1 == count
            && let Some(leftover) = leftover(path, &paths)
        {
            warnings.push(leftover);
        }
        write_capture(bytes, warnings, plan, file, files)?;
    }
    Ok(())
}

/// The warning about the numbered match files this run did not write, `paths`, that an
/// earlier one did: those up to the match count or the highest fallback number written, then
/// the first after it, named with its later ones.
fn leftover(path: &Path, paths: &[PathBuf]) -> Option<String> {
    let written: HashSet<&PathBuf> = paths.iter().collect();
    let numbered = |number: usize| suffixed(path, &number.to_string());
    let name = |file: &Path| file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    // A fallback takes at most one number past the matches' for each number a value took.
    let count = paths.len();
    let top = (count..=2 * count).filter(|&number| written.contains(&numbered(number))).max();
    let top = top.unwrap_or(count);
    let mut old: Vec<String> = (1..=top)
        .map(numbered)
        .filter(|file| !written.contains(file) && file.exists())
        .map(|file| name(&file))
        .collect();
    let next = numbered(top + 1);
    if next.exists() {
        old.push(format!("{} and later matches", name(&next)));
    }
    let verb = if old.len() == 1 && !next.exists() { "is" } else { "are" };
    (!old.is_empty()).then(|| format!("{} {verb} from an earlier run", old.join(", ")))
}

/// The files of the matches with `--all`, `<capture name>-<suffix>` next to it: the words of
/// the `--name-attr` value, cut to 60 bytes or to what keeps the file name within 255, or the
/// match's number for a match without one,
/// with a value of no letters or digits, or one an earlier match took, then the next free
/// number. With strips (`slicing`) a value ending in `-partN` would share a strip's file, as
/// the disk compares names, so it gets a number too.
fn match_paths<'a>(
    path: &Path,
    values: impl Iterator<Item = Option<&'a str>>,
    slicing: bool,
) -> Vec<PathBuf> {
    let strip = |name: &str| {
        name.rsplit_once("-part").is_some_and(|(_, index)| {
            !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
        })
    };
    // At most 60 bytes, and fewer when the whole file name, with the dash, the extension and a
    // strip's `-part` and up to five digits, would pass the 255 bytes a file name may have.
    let stem = path.file_stem().unwrap_or_default().len();
    let extension = path.extension().unwrap_or_default().len();
    let strip_room = if slicing { 10 } else { 0 };
    let room = 255usize.saturating_sub(stem + extension + 2 + strip_room).min(60);
    let cut = |name: String| {
        let end = (0..=name.len().min(room)).rev().find(|&end| name.is_char_boundary(end));
        name[..end.unwrap_or(0)].trim_end_matches('-').to_owned()
    };
    let mut taken = HashSet::new();
    let mut paths = Vec::new();
    for (index, value) in values.enumerate() {
        let named = value.map(|value| cut(words(value)));
        let named = named.filter(|name| {
            let key = file_key(name);
            name.chars().any(char::is_alphanumeric)
                && !(slicing && strip(&key))
                && !taken.contains(&key)
        });
        let suffix = named.unwrap_or_else(|| {
            let mut numbers = (index + 1..).map(|number| number.to_string());
            numbers.find(|number| !taken.contains(number)).unwrap_or_default()
        });
        taken.insert(file_key(&suffix));
        paths.push(suffixed(path, &suffix));
    }
    paths
}

/// `<capture name>-<suffix>` next to the capture.
fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-{suffix}.{extension}"))
}

/// `--sheet`: the captures of one target, whose Chromium names are `paths`, a column per width
/// and engine and a row per scheme, in `<name>-sheet.png` next to them (`-sheet-webkit.png`
/// when WebKit runs alone), where the name is the first capture's without its `view_suffix`.
async fn sheet(plan: &Plan, paths: &[PathBuf]) -> Result<FileResult> {
    let engines: Vec<Engine> = plan.browsers.iter().map(|&(engine, _)| engine).collect();
    let schemes = plan.views.iter().filter(|view| view.width == plan.views[0].width).count();
    let mut captures = Vec::new();
    for row in 0..schemes {
        for (view, path) in plan.views.iter().zip(paths).skip(row).step_by(schemes) {
            for &engine in &engines {
                let label = match scheme_name(view.dark, schemes > 1) {
                    Some(scheme) => format!("{} {scheme}", view.width),
                    None => view.width.to_string(),
                };
                let label = format!("{label}{}", engine_tag(plan, engine));
                let path = engine_path(path, engine);
                captures.push(img::Capture { path, dpr: view.dpr, label });
            }
        }
    }
    let suffix = view_suffix(plan.views[0], schemes > 1);
    let stem = paths[0].file_stem().unwrap_or_default().to_string_lossy();
    let stem = stem.strip_suffix(&suffix).unwrap_or(&stem);
    let alone = if engines == [Engine::Webkit] { Engine::Webkit } else { Engine::Chromium };
    let path = paths[0].with_file_name(format!("{stem}-sheet{}.png", alone.suffix()));
    let cols = plan.views.len() / schemes * engines.len();
    // On a blocking thread, as a capture's image work.
    tokio::task::spawn_blocking(move || img::capture_sheet(captures, cols, &path))
        .await
        .context("drawing the sheet")?
}

/// The scheme in a capture's name and sheet label: none for a single light scheme.
pub(crate) fn scheme_name(dark: bool, several: bool) -> Option<&'static str> {
    match (dark, several) {
        (true, _) => Some("dark"),
        (false, true) => Some("light"),
        (false, false) => None,
    }
}

/// Writes the screenshot as the capture and, with `--slice`, its strips from the same pixels.
fn write_capture(
    bytes: &[u8],
    warnings: Vec<String>,
    plan: Writing,
    path: &Path,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let decode = || {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .context("decoding the screenshot")
    };
    let (mut capture, image) = if plan.format == sent_format(plan) {
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()
            .context("reading the screenshot")?;
        let size = img::write_file(path, |mut file| Ok(file.write_all(bytes)?))?;
        let path = path.to_path_buf();
        (FileResult { path, width, height, bytes: size, warnings: Vec::new(), timings: None }, None)
    } else {
        // With --slice a JPEG capture comes as a PNG, and kit compresses it.
        let image = decode()?;
        (img::save(&image, path, plan.format)?, Some(image))
    };
    capture.warnings = warnings;
    files.push(capture);
    let pixels = || image.map_or_else(decode, Ok);
    if plan.look {
        return img::look_capture(path, plan.format, pixels, files).context("slicing");
    }
    let Some(height) = plan.slice else { return Ok(()) };
    img::slice_capture(path, height, plan.format, pixels, files).context("slicing")
}

/// The format Chromium sends: the capture's, or PNG with `--slice`, so that a JPEG capture and
/// its strips are each compressed once from the same pixels.
fn sent_format(plan: Writing) -> Format {
    if plan.slice.is_some() || plan.look { Format::Png } else { plan.format }
}

/// The script that hides the text caret before a capture, as Playwright does, in the document,
/// its open shadow roots and the same-origin frames kit can reach.
fn hide_caret() -> String {
    format!("({HIDE_CARET})({OPEN_ROOTS})")
}

/// The caret rule is a constructed sheet: a page CSP without 'unsafe-inline' refuses a
/// `<style>` element and logs the refusal as a console error, and a CSP does not govern a
/// constructed sheet. A sheet cannot be adopted by another document, so each frame's document
/// gets its own, made by its own window.
const HIDE_CARET: &str = "(openRoots) => {
  const hide = (document) => {
    const sheet = new document.defaultView.CSSStyleSheet();
    sheet.replaceSync('*:not(#kit-caret.kit-caret) { caret-color: transparent !important; }');
    for (const root of openRoots(document)) {
      root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
      for (const frame of root.querySelectorAll('iframe, frame, object')) {
        try {
          if (frame.contentDocument) hide(frame.contentDocument);
        } catch {}
      }
    }
  };
  hide(document);
  return true;
}";

/// A document and its open shadow roots, nested ones included.
const OPEN_ROOTS: &str = "(document) => {
  const roots = [document];
  for (let index = 0; index < roots.length; index++) {
    for (const element of roots[index].querySelectorAll('*')) {
      if (element.shadowRoot) roots.push(element.shadowRoot);
    }
  }
  return roots;
}";

/// Applies `--hide` and `--unstick` on `page`, exiting 2 on an invalid CSS selector.
async fn prepare(page: &Page, hide: &[String], unstick: bool) -> Result<(), Stop> {
    let options = serde_json::json!({ "hide": hide, "unstick": unstick });
    let script = format!("({PREPARE})({options}, {FULL_PAGE_SIZE}, {OPEN_ROOTS})");
    if let Some(selector) = evaluate::<Option<String>>(page, script).await? {
        let error = format!("--hide or [page] hide {selector}: not a CSS selector");
        return Err(Stop::Failed(usage(error)));
    }
    Ok(())
}

/// Which region of the page should have its `<img loading="lazy">` elements loaded and decoded
/// before a capture.
enum LazyScope<'a> {
    Full,
    Selector { selector: &'a str, index: usize, pad: f64 },
    Clip([f64; 4]),
}

/// Loads and decodes rendered `<img loading="lazy">` (and still-loading `<img>`) elements inside
/// `scope` before a capture, bounded by `deadline`, without permanently changing the DOM or
/// scroll position. Images still incomplete at `deadline` add a warning instead of hanging.
async fn load_lazy_images(
    page: &Page,
    scope: LazyScope<'_>,
    deadline: Instant,
    warnings: &mut Vec<String>,
) -> Result<(), Stop> {
    let most = deadline.saturating_duration_since(Instant::now()).as_millis().max(100);
    let most = u64::try_from(most).unwrap_or(u64::MAX);
    let options = match scope {
        LazyScope::Full => serde_json::json!({
            "selector": null,
            "index": 0,
            "pad": 0.0,
            "clip": null,
            "full": true,
            "most": most,
        }),
        LazyScope::Selector { selector, index, pad } => serde_json::json!({
            "selector": selector,
            "index": index,
            "pad": pad,
            "clip": null,
            "full": false,
            "most": most,
        }),
        LazyScope::Clip(clip) => serde_json::json!({
            "selector": null,
            "index": 0,
            "pad": 0.0,
            "clip": clip,
            "full": false,
            "most": most,
        }),
    };
    let script = format!("({LOAD_LAZY_IMAGES})({options}, {OPEN_ROOTS})");
    let pending: usize = evaluate(page, script).await?;
    if pending > 0 {
        let line = match pending {
            1 => "1 lazy image was still loading".to_owned(),
            count => format!("{count} lazy images were still loading"),
        };
        if !warnings.contains(&line) {
            warnings.push(line);
        }
    }
    Ok(())
}

/// Triggers and waits for rendered `<img>` elements (including `<picture>` / `<img loading="lazy">`
/// in open shadow roots and same-origin frames) inside the target region to finish loading and
/// decoding, then restores any `loading` attributes and waits two animation frames for layout and
/// paint to settle. Uses `__pwClock.builtins` when `--freeze-scripts` replaced timers/rAF.
const LOAD_LAZY_IMAGES: &str = "(async ({ selector, index, pad, clip, full, most }, openRoots) => {
  const builtins = globalThis.__pwClock?.builtins ?? globalThis;
  const savedScroll = [scrollX, scrollY];
  const restored = [];
  const cleanups = [];
  let timer;
  try {
    let target = null;
    let region = null;
    if (selector !== null) {
      target = document.querySelectorAll(selector)[index] ?? null;
      if (!target) return 0;
      const box = target.getBoundingClientRect();
      region = {
        left: box.left + scrollX - pad,
        top: box.top + scrollY - pad,
        right: box.right + scrollX + pad,
        bottom: box.bottom + scrollY + pad,
      };
    } else if (clip !== null) {
      region = {
        left: clip[0],
        top: clip[1],
        right: clip[0] + clip[2],
        bottom: clip[1] + clip[3],
      };
    } else if (!full) {
      return 0;
    }

    const contains = (root, node) => {
      if (!root) return false;
      for (let at = node; at; ) {
        if (at === root) return true;
        if (at.parentNode) at = at.parentNode;
        else if (at.host) at = at.host;
        else if (at.defaultView?.frameElement) at = at.defaultView.frameElement;
        else break;
      }
      return false;
    };
    const hasSource = (img) =>
      !!(
        img.currentSrc ||
        img.getAttribute('src') ||
        img.getAttribute('srcset') ||
        img.closest('picture')?.querySelector('source[srcset]')
      );
    const imgs = [];
    const collect = (doc, offsetX, offsetY) => {
      const view = doc.defaultView;
      if (!view) return;
      for (const root of openRoots(doc)) {
        for (const img of root.querySelectorAll('img')) {
          if (img.getClientRects().length === 0) continue;
          if (view.getComputedStyle(img).visibility === 'hidden') continue;
          if (!hasSource(img)) continue;
          const box = img.getBoundingClientRect();
          const rect = {
            left: box.left + offsetX,
            top: box.top + offsetY,
            right: box.right + offsetX,
            bottom: box.bottom + offsetY,
          };
          const hits =
            full ||
            contains(target, img) ||
            (region &&
              rect.right >= region.left &&
              rect.left <= region.right &&
              rect.bottom >= region.top &&
              rect.top <= region.bottom);
          if (hits) imgs.push(img);
        }
        for (const frame of root.querySelectorAll('iframe, frame')) {
          try {
            const child = frame.contentDocument;
            if (!child) continue;
            const style = view.getComputedStyle(frame);
            if (frame.getClientRects().length === 0 || style.visibility === 'hidden') continue;
            const fbox = frame.getBoundingClientRect();
            const fx = offsetX + fbox.left + frame.clientLeft + (parseFloat(style.paddingLeft) || 0);
            const fy = offsetY + fbox.top + frame.clientTop + (parseFloat(style.paddingTop) || 0);
            collect(child, fx, fy);
          } catch {}
        }
      }
    };
    collect(document, scrollX, scrollY);
    if (imgs.length === 0) return 0;

    // Attach listeners before switching loading=\"lazy\" -> \"eager\" so a cached or microtask
    // completion cannot be missed.
    const waiters = imgs.map((img) => {
      let settled = false;
      let resolveWait;
      const promise = new Promise((resolve) => {
        resolveWait = resolve;
      });
      const finish = () => {
        if (settled) return;
        settled = true;
        img.removeEventListener('load', finish);
        img.removeEventListener('error', finish);
        resolveWait();
      };
      img.addEventListener('load', finish, { once: true });
      img.addEventListener('error', finish, { once: true });
      cleanups.push(() => {
        img.removeEventListener('load', finish);
        img.removeEventListener('error', finish);
      });
      return { img, promise, finish };
    });

    for (const img of imgs) {
      const attr = img.getAttribute('loading');
      if (img.loading === 'lazy' || (attr && attr.toLowerCase() === 'lazy')) {
        restored.push([img, attr]);
        img.loading = 'eager';
      }
    }

    const done = new Promise((resolve) => {
      timer = builtins.setTimeout(() => resolve(true), most);
    });
    // Let the HTML 'update the image data' microtask start deferred fetches before inspecting
    // img.complete (matters for <picture><source><img loading=\"lazy\"> with no src attribute).
    const tick = Promise.race([new Promise((resolve) => builtins.setTimeout(resolve, 0)), done]);
    if (restored.length > 0) await tick;
    for (const { img, finish } of waiters) {
      if (img.complete) finish();
    }

    let doneCount = 0;
    const waitAll = Promise.all(
      waiters.map(({ img, promise }) =>
        promise
          .then(() =>
            img.naturalWidth > 0 && typeof img.decode === 'function'
              ? img.decode().catch(() => {})
              : undefined,
          )
          .finally(() => {
            doneCount++;
          }),
      ),
    ).then(() => false);
    const timedOut = await Promise.race([waitAll, done]);
    if (!timedOut) {
      const frame = () =>
        Promise.race([new Promise((resolve) => builtins.requestAnimationFrame(resolve)), done]);
      await frame();
      await frame();
    }
    return waiters.length - doneCount;
  } finally {
    builtins.clearTimeout(timer);
    for (const fn of cleanups) fn();
    for (const [img, attr] of restored) {
      if (attr === null) img.removeAttribute('loading');
      else img.setAttribute('loading', attr);
    }
    if (scrollX !== savedScroll[0] || scrollY !== savedScroll[1]) {
      window.scrollTo({ left: savedScroll[0], top: savedScroll[1], behavior: 'instant' });
    }
  }
})";

/// The captures of one view, each with the match's `--name-attr` value: the matches of
/// `selector` (`--selector`, or a shot step's), grown by `--pad`, the `--clip` box, the whole
/// page or the viewport.
async fn screenshot(
    page: &Page,
    plan: &Plan,
    view: View,
    selector: Option<&str>,
    deadline: Instant,
    loaded_full: bool,
    warnings: &mut Vec<String>,
) -> Result<Vec<(Vec<u8>, Option<String>)>, Stop> {
    let fits_view = |width: f64, height: f64| {
        width <= f64::from(view.width) && height <= f64::from(view.height)
    };
    // Whether the rectangle kit captures lies in the viewport at the page's scroll; when it
    // does not, the capture reaches beyond the viewport.
    let inside = |clip: &Clip, scroll_x: f64, scroll_y: f64| {
        clip.x >= scroll_x
            && clip.y >= scroll_y
            && fits_view(clip.x + clip.width - scroll_x, clip.y + clip.height - scroll_y)
    };
    if let Some(selector) = selector {
        let quoted = serde_json::to_string(selector).unwrap_or_default();
        let attr = serde_json::to_string(&plan.name_attr).unwrap_or_default();
        let count: usize = if plan.all {
            evaluate(page, format!("document.querySelectorAll({quoted}).length")).await?
        } else {
            1
        };
        // With --all a match with no size is skipped. --freeze stops the animations before the
        // scroll to the match and its measure, so that the match is scrolled to and captured
        // where it was measured.
        let freeze = freeze(plan);
        // The page's size bounds --pad, so it is measured only with one.
        let padded = plan.pad > 0.0;
        let mut shots = Vec::new();
        for index in 0..count {
            let scope = LazyScope::Selector { selector, index, pad: plan.pad };
            load_lazy_images(page, scope, deadline, warnings).await?;
            let script = format!(
                "(() => {{
  const element = document.querySelectorAll({quoted})[{index}];
  if (!element) return null;
  {freeze};
  element.scrollIntoViewIfNeeded(true);
  const box = element.getBoundingClientRect();
  const size = {padded} ? {FULL_PAGE_SIZE} : [0, 0];
  const value = {attr} === null ? null : element.getAttribute({attr});
  return [[box.x + scrollX, box.y + scrollY, box.width, box.height, ...size, scrollX, scrollY], value];
}})()"
            );
            let found: Option<([f64; 8], Option<String>)> = evaluate(page, script).await?;
            let ([x, y, width, height, page_width, page_height, scroll_x, scroll_y], value) =
                found.ok_or_else(|| Stop::Failed(anyhow!("no element matches {selector}")))?;
            if width == 0.0 || height == 0.0 {
                if plan.all {
                    continue;
                }
                return Err(Stop::Failed(anyhow!("{selector} has no size")));
            }
            // --pad stops at the page's edges and never cuts into the match; without it the
            // page's size is 0 and the box is the match's.
            let left = x.min((x - plan.pad).max(0.0));
            let top = y.min((y - plan.pad).max(0.0));
            let right = (x + width).max((x + width + plan.pad).min(page_width));
            let bottom = (y + height).max((y + height + plan.pad).min(page_height));
            let clip = enclosing(left, top, right - left, bottom - top);
            let beyond = !inside(&clip, scroll_x, scroll_y);
            shots.push((grab(page, plan, Area::Page { clip, beyond }).await?, value));
        }
        if shots.is_empty() {
            let none = if count == 0 { "no element matches" } else { "no match has a size:" };
            return Err(Stop::Failed(anyhow!("{none} {selector}")));
        }
        return Ok(shots);
    }
    let area = if let Some([x, y, width, height]) = plan.clip {
        let script = format!("[...{FULL_PAGE_SIZE}, scrollX, scrollY]");
        let [page_width, page_height, left, top]: [f64; 4] = evaluate(page, script).await?;
        if x + width > page_width || y + height > page_height {
            return Err(Stop::Failed(anyhow!(
                "--clip {x},{y},{width},{height} reaches outside the page, \
                 {page_width}×{page_height}"
            )));
        }
        load_lazy_images(page, LazyScope::Clip([x, y, width, height]), deadline, warnings).await?;
        let clip = Clip { x, y, width, height };
        Area::Page { clip, beyond: !inside(&clip, left, top) }
    } else if plan.full {
        if !loaded_full {
            load_lazy_images(page, LazyScope::Full, deadline, warnings).await?;
        }
        let [width, height]: [f64; 2] = evaluate(page, FULL_PAGE_SIZE.into()).await?;
        let clip = Clip { x: 0.0, y: 0.0, width, height };
        Area::Page { clip, beyond: !fits_view(width, height) }
    } else {
        Area::Viewport(view)
    };
    Ok(vec![(grab(page, plan, area).await?, None)])
}

/// The call of `FREEZE` with `--freeze` and `--at`, or nothing.
fn freeze(plan: &Plan) -> String {
    if !plan.prepare.freeze {
        return String::new();
    }
    let at = plan.prepare.at.map_or("null".to_owned(), |at| at.to_string());
    format!("({FREEZE})({at})")
}

/// Captures `area` after `--freeze` stops the animations again: a scroll to a match may have
/// started new ones.
async fn grab(page: &Page, plan: &Plan, area: Area) -> Result<Vec<u8>, Stop> {
    if plan.prepare.freeze {
        let _: bool = evaluate(page, freeze(plan)).await?;
    }
    let grab = match sent_format(plan.writing()) {
        Format::Png => Grab::Png,
        Format::Jpeg(quality) => Grab::Jpeg(quality),
        Format::Png8 | Format::Webp(_) => {
            unreachable!("capture_format and named_format refuse png8 and WebP")
        }
    };
    page.capture(area, grab).await
}

/// The whole-pixel box of the first element that matches `selector`, scrolled into view, and
/// whether it fits the viewport.
pub async fn element_clip(page: &Page, selector: &str, view: View) -> Result<(Clip, bool), Stop> {
    let script = format!(
        "(() => {{
  const element = document.querySelector({selector});
  if (!element) return null;
  element.scrollIntoViewIfNeeded(true);
  const box = element.getBoundingClientRect();
  return [box.x + scrollX, box.y + scrollY, box.width, box.height];
}})()",
        selector = serde_json::to_string(selector).unwrap_or_default()
    );
    let found: Option<[f64; 4]> = evaluate(page, script).await?;
    let [x, y, width, height] =
        found.ok_or_else(|| Stop::Failed(anyhow!("no element matches {selector}")))?;
    if width == 0.0 || height == 0.0 {
        return Err(Stop::Failed(anyhow!("{selector} has no size")));
    }
    let fits = width <= f64::from(view.width) && height <= f64::from(view.height);
    Ok((enclosing(x, y, width, height), fits))
}

/// `--hide`, the `[page]` hide list and `--unstick`, given the page's size, in the document and
/// its open shadow roots (`OPEN_ROOTS`); it returns the first selector the browser does not
/// parse, or null. A hidden element keeps its space (`visibility: hidden`). Sticky elements
/// become static. Fixed ones in the viewport become absolute with their size, without transitions, as far from the
/// left of the page as from the left of the viewport and at the same distance from the top of
/// the page as from the top of the viewport, or from the bottom when their middle is below the
/// middle of the viewport: a full-height sidebar stays at the top. A fixed element with a size
/// parked outside the viewport, such as a closed drawer or bottom sheet, is hidden: as absolute
/// it would enlarge the page, and left fixed it would be painted under the first viewport of a
/// capture beyond it. A fixed element with no size, such as a wrapper of toasts, is moved like
/// the others.
const PREPARE: &str = "(options, [, pageHeight], openRoots) => {
  const roots = openRoots(document);
  if (options.hide.length) {
    const sheet = new CSSStyleSheet();
    for (const selector of options.hide) {
      try {
        document.querySelector(selector);
        sheet.insertRule(`${selector} { visibility: hidden !important; }`, sheet.cssRules.length);
      } catch {
        return selector;
      }
    }
    for (const root of roots) root.adoptedStyleSheets = [...root.adoptedStyleSheets, sheet];
  }
  if (options.unstick) {
    const fixed = [], parked = [];
    for (const element of roots.flatMap((root) => [...root.querySelectorAll('*')])) {
      const style = getComputedStyle(element);
      if (style.position === 'sticky') element.style.setProperty('position', 'static', 'important');
      if (style.position !== 'fixed') continue;
      const box = element.getBoundingClientRect();
      const outside = box.right <= 0 || box.bottom <= 0 || box.left >= innerWidth || box.top >= innerHeight;
      if (box.width && box.height && outside) parked.push(element);
      else fixed.push([element, box, style.width, style.height]);
    }
    for (const element of parked) {
      element.style.setProperty('transition', 'none', 'important');
      element.style.setProperty('visibility', 'hidden', 'important');
    }
    for (const [element, box, width, height] of fixed) {
      const set = (name, value) => element.style.setProperty(name, value, 'important');
      const y = box.top + box.height / 2 <= innerHeight / 2 ? box.top : pageHeight - innerHeight + box.top;
      set('transition', 'none');
      set('position', 'absolute');
      set('width', width);
      set('height', height);
      set('right', 'auto');
      set('bottom', 'auto');
      set('left', '0px');
      set('top', '0px');
      const moved = element.getBoundingClientRect();
      set('left', `${box.left - moved.left - scrollX}px`);
      set('top', `${y - moved.top - scrollY}px`);
    }
  }
  return null;
}";

/// `--freeze` and `--at`: every animation of the document (CSS animations and transitions and
/// Web Animations) is paused, then set to `at` milliseconds when given: the time set after
/// `pause` holds, while a pause alone takes effect on the next frame. A scroll-driven animation
/// keeps its scroll position: its time is a progress, and a number is refused.
const FREEZE: &str = "(at) => {
  for (const animation of document.getAnimations()) {
    animation.pause();
    const timed = !animation.timeline || animation.timeline instanceof DocumentTimeline;
    if (at !== null && timed) animation.currentTime = at;
  }
  return true;
}";

/// Playwright's full-page size: the largest of the body's and the root's scroll, offset and
/// client sizes.
const FULL_PAGE_SIZE: &str = "(() => {
  const body = document.body, root = document.documentElement;
  if (!body || !root) return [root ? root.clientWidth : 0, root ? root.clientHeight : 0];
  return [
    Math.max(body.scrollWidth, root.scrollWidth, body.offsetWidth, root.offsetWidth, body.clientWidth, root.clientWidth),
    Math.max(body.scrollHeight, root.scrollHeight, body.offsetHeight, root.offsetHeight, body.clientHeight, root.clientHeight),
  ];
})()";

/// The smallest whole-pixel rectangle around a box, as Playwright's `enclosingIntRect`.
pub fn enclosing(x: f64, y: f64, width: f64, height: f64) -> Clip {
    let (left, top) = ((x + 1e-3).floor(), (y + 1e-3).floor());
    let (right, bottom) = ((x + width - 1e-3).ceil(), (y + height - 1e-3).ceil());
    Clip { x: left, y: top, width: right - left, height: bottom - top }
}
