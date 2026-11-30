//! `kit shot --steps FILE`: a scenario of opens, waits, scripts, clicks and typing with named
//! captures, run in one tab per width and color scheme.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use reqwest::header::{HeaderName, HeaderValue};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

mod hint;

pub use hint::not_a_command;

use super::{Plan, engine_tag, hide_caret, scheme_name, screenshot, write_capture};
use crate::browser::View;
use crate::output::{self, FileResult, file_line, print_json, short, usage};
use crate::page::auth;
use crate::page::cdp::FrameGone;
use crate::page::input::Combo;
use crate::page::route::{self, Reply, Route};
use crate::page::{self, Browser, DEEP, Engine, Load, Page, Placed, SHOWN, Stop, Watch, evaluate};
use crate::views::{self, Tabs};

/// What runs on a view's page once the steps of its last stage passed, as `kit probe --steps`
/// measures it there.
pub trait After {
    /// Drops what `after` gave for the view at `index` in `engine`: a fresh tab starts the view
    /// over, a failure after it leaves the view failed, or the run does not list the view.
    fn forget(&self, engine: Engine, index: usize);
    /// Runs on the page of the view at `index` in `engine`, as the steps left it at `view`.
    fn after<'p>(
        &'p self,
        page: &'p Page,
        engine: Engine,
        index: usize,
        view: View,
    ) -> futures::future::LocalBoxFuture<'p, Result<(), Stop>>;
}

/// A steps file as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct File {
    /// A script that runs after every open, once the page is ready.
    on_open: Option<String>,
    /// `[[steps]]`, or `[[step]]` as agents write it.
    #[serde(alias = "step")]
    steps: Vec<Fields>,
}

/// One step as written: one action, with `text` for `fill`, `option` for `select` and `on` for
/// `press` and `dispatch`.
#[derive(Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Fields {
    open: Option<String>,
    wait: Option<Wait>,
    js: Option<String>,
    click: Option<String>,
    click_text: Option<String>,
    hover: Option<String>,
    fill: Option<String>,
    text: Option<String>,
    press: Option<String>,
    dispatch: Option<String>,
    on: Option<String>,
    select: Option<String>,
    option: Option<String>,
    check: Option<String>,
    uncheck: Option<String>,
    swipe: Option<String>,
    drag: Option<String>,
    to: Option<String>,
    distance: Option<f64>,
    pinch: Option<String>,
    scale: Option<f64>,
    upload: Option<String>,
    files: Option<Vec<PathBuf>>,
    clipboard: Option<String>,
    expect_clipboard: Option<String>,
    save_auth: Option<PathBuf>,
    cookies: Option<bool>,
    reload: Option<bool>,
    back: Option<bool>,
    forward: Option<bool>,
    viewport: Option<String>,
    scroll: Option<String>,
    shot: Option<String>,
    selector: Option<String>,
    expect_visible: Option<String>,
    expect_hidden: Option<String>,
    expect_text: Option<String>,
    exact: Option<bool>,
    #[serde(rename = "in")]
    within: Option<String>,
    expect_url: Option<String>,
    expect_count: Option<String>,
    count: Option<usize>,
    expect_focus: Option<String>,
    expect_attr: Option<String>,
    attr: Option<String>,
    expect_value: Option<String>,
    value: Option<String>,
    clock: Option<String>,
    route: Option<String>,
    status: Option<u16>,
    body: Option<String>,
    body_file: Option<PathBuf>,
    content_type: Option<String>,
    headers: Option<BTreeMap<String, String>>,
    abort: Option<bool>,
    delay: Option<u64>,
    wait_response: Option<String>,
    frame: Option<Frame>,
    timeout: Option<u64>,
}

#[derive(Deserialize, PartialEq)]
#[serde(untagged, expecting = "milliseconds or a CSS selector")]
enum Wait {
    Millis(u64),
    Visible(String),
}

/// The frame a step runs in: a frame element's selector, or one per level for nested frames.
#[derive(Deserialize, PartialEq)]
#[serde(untagged, expecting = "a CSS selector or a list of them")]
enum Frame {
    One(String),
    Nested(Vec<String>),
}

/// An element a step acts on: the first that matches a selector, or the innermost visible one
/// whose text contains a string.
enum Target {
    Css(String),
    Text(String),
}

enum Action {
    Open(String),
    Pause(Duration),
    Visible(String),
    Js(String),
    Click(Target),
    Hover(Target),
    Fill(Target, String),
    Press(String, Option<Target>),
    Dispatch(String, Target),
    /// The option whose value or label is the text.
    Select(Target, String),
    /// Checks the checkbox or radio with `true`, unchecks it with `false`.
    Tick(Target, bool),
    /// A touch across the element's middle in the direction, by the distance or 3/4 of the
    /// element.
    Swipe(Target, [f64; 2], Option<f64>),
    Drag(Target, Target),
    Pinch(Target, f64),
    /// The files, absolute paths, for the file input.
    Upload(Target, Vec<String>),
    /// Writes the text to the clipboard.
    Clipboard(String),
    /// Saves the tab's session to the file, its folder resolved, named as written.
    SaveAuth(PathBuf, String),
    /// Lists the tab's cookies by name and security flags only (never values).
    Cookies,
    /// Moves by the offset in the history; 0 reloads.
    Navigate(i64),
    Viewport(u32, u32),
    /// To the bottom with `true`, to the top with `false`.
    ScrollEnd(bool),
    ScrollTo(Target),
    /// The file's name, and the selector that takes the place of `--selector`.
    Shot(String, Option<String>),
    Check(Check),
    /// Fixes the page's Date from here on: in the current document and in later ones.
    Clock(page::clock::Clock),
    /// Answers the matching requests of the tab from here on.
    Route(Arc<Route>),
    /// Waits for a response whose URL matches the pattern, with the status if one is given.
    WaitResponse(regex::Regex, Option<u16>),
}

impl Action {
    /// Whether the step acts on the page, so that a navigation it starts is its own.
    fn acts(&self) -> bool {
        matches!(
            self,
            Action::Js(_)
                | Action::Click(_)
                | Action::Hover(_)
                | Action::Fill(..)
                | Action::Press(..)
                | Action::Dispatch(..)
                | Action::Select(..)
                | Action::Tick(..)
                | Action::Swipe(..)
                | Action::Drag(..)
                | Action::Pinch(..)
                | Action::Upload(..)
                | Action::Navigate(_)
        )
    }

    /// Whether the step needs what only Chromium does: WebKit's protocol has no pinch gesture.
    fn chromium_only(&self) -> bool {
        matches!(self, Action::Pinch(..))
    }

    /// Whether the step names an element or runs a script, so that it can run in a frame.
    fn in_frame(&self) -> bool {
        match self {
            Action::Press(_, on) => on.is_some(),
            Action::Check(check) => !matches!(check, Check::Url(_) | Check::Clipboard(..)),
            _ => matches!(
                self,
                Action::Visible(_)
                    | Action::Js(_)
                    | Action::Click(_)
                    | Action::Hover(_)
                    | Action::Fill(..)
                    | Action::Dispatch(..)
                    | Action::Select(..)
                    | Action::Tick(..)
                    | Action::Swipe(..)
                    | Action::Drag(..)
                    | Action::Pinch(..)
                    | Action::Upload(..)
                    | Action::ScrollTo(_)
            ),
        }
    }

    /// The selectors the step names.
    fn selectors(&self) -> Vec<&str> {
        fn css(target: &Target) -> Option<&str> {
            match target {
                Target::Css(css) => Some(css),
                Target::Text(_) => None,
            }
        }
        match self {
            Action::Visible(css) | Action::Shot(_, Some(css)) => vec![css],
            Action::Click(target)
            | Action::Hover(target)
            | Action::Fill(target, _)
            | Action::Dispatch(_, target)
            | Action::Select(target, _)
            | Action::Tick(target, _)
            | Action::Swipe(target, ..)
            | Action::Pinch(target, _)
            | Action::Upload(target, _)
            | Action::ScrollTo(target) => css(target).into_iter().collect(),
            Action::Drag(from, to) => css(from).into_iter().chain(css(to)).collect(),
            Action::Press(_, on) => on.iter().filter_map(css).collect(),
            Action::Check(
                Check::Visible(css)
                | Check::Hidden(css)
                | Check::Count(css, _)
                | Check::Focus(css)
                | Check::Attr(css, ..)
                | Check::Value(css, _),
            ) => vec![css],
            Action::Check(Check::Text(_, within, _)) => within.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        }
    }
}

/// Where a drag goes once the mouse is down: first a short move that starts the drag, toward a
/// drop target the tab does not show at the press, or straight to the target it shows.
#[derive(Clone, Copy)]
enum Aim {
    Start(Placed),
    Target(Placed),
}

/// A check: it waits until its condition holds, then prints OK or FAIL with what kit saw.
enum Check {
    Visible(String),
    Hidden(String),
    /// The text as written, the element it is looked for in, and whether it must be the whole
    /// visible text. The page flattens the spaces of both texts with one rule.
    Text(String, Option<String>, bool),
    /// A regular expression of the URL resolved against the target, or of its glob.
    Url(String),
    Count(String, usize),
    Focus(String),
    Attr(String, String, Option<String>),
    Value(String, String),
    /// The text the clipboard holds, compared as `Text` compares.
    Clipboard(String, bool),
}

/// A step of a stage: its label for messages, its number, its key and value, and how long it
/// waits at most.
struct Step {
    label: String,
    number: usize,
    shown: String,
    action: Action,
    timeout: Option<Duration>,
    /// The frame it runs in, a selector per level from the top document down; none for the
    /// page's own document.
    frame: Vec<String>,
}

/// The steps from one open to the next and the URL they start from.
struct Stage {
    label: String,
    url: String,
    steps: Vec<Step>,
}

pub struct Steps {
    on_open: Option<String>,
    /// The moment of the last `clock` step at the start of the file, which takes the place of
    /// `--clock` in the run's setup, so the first page already sees it.
    pub clock: Option<page::clock::Clock>,
    /// The `route` steps at the start of the file, which each tab gets before its first page.
    pub leading: Vec<Arc<Route>>,
    /// Every `route` step with its number and its key and value, for the unused-route warning.
    pub routes: Vec<(usize, String, Arc<Route>)>,
    stages: Vec<Stage>,
    /// Whether a step takes a capture, so the run needs an output directory.
    pub shoots: bool,
    /// Whether a step or `on-open` writes or reads the clipboard, which each tab then lets its
    /// pages do and empties before the first step.
    clipboard: bool,
    /// Whether the views take turns with `--jobs` above 1 too: they use the clipboard, which
    /// all the browser's tabs share, or a key copies, cuts or pastes.
    serial: bool,
    /// Whether a `save-auth` step writes a session file, which `--save-auth` must allow.
    pub saves_auth: bool,
    /// The selectors of the steps, after the file and step that name them.
    selectors: Vec<(String, String)>,
}

impl Steps {
    /// The views the run takes at once, and whether it runs every view: `--jobs`, else 1, which
    /// stops at the first view with a failed step unless `--keep-going`, since steps may change
    /// the server's state. From 2 up every view runs. Steps that use the clipboard, which the
    /// views share, take their views one at a time, every view all the same.
    pub fn jobs(&self, given: Option<u64>, keep_going: bool) -> (usize, bool) {
        let jobs = given.map_or(1, |jobs| usize::try_from(jobs).unwrap_or(usize::MAX));
        let every = keep_going || jobs > 1;
        if jobs > 1 && self.serial {
            eprintln!(
                "kit: --jobs left out: the steps use the clipboard, which the views \
                 share; every view still runs"
            );
            return (1, every);
        }
        (jobs, every)
    }

    /// Gives `setup` the clock of the file's leading clock steps, which fix the Date of its
    /// first page already, and warns when it replaces `--clock` (`flagged`) or `[page] clock`.
    pub fn set_clock(&self, setup: &mut page::Setup, flagged: bool) {
        if let Some(clock) = self.clock.clone() {
            if setup.clock.is_some() {
                let from = if flagged { "--clock" } else { "[page] clock" };
                eprintln!("kit: warning: the steps file's leading clock replaces {from}");
            }
            setup.clock = Some(clock);
        }
    }

    /// The URLs the steps open, in their order.
    pub fn urls(&self) -> impl Iterator<Item = &str> {
        self.stages.iter().map(|stage| stage.url.as_str())
    }

    /// Adds what the steps ask of the engines to the run's `asks`: each viewport step's size at
    /// every view's device pixel ratio, the steps only Chromium runs, and the routes that answer
    /// with a redirect.
    pub fn asks(&self, asks: &mut page::Asks) {
        let mut sized = Vec::new();
        for step in self.stages.iter().flat_map(|stage| &stage.steps) {
            if let Action::Viewport(width, height) = step.action {
                sized.extend(asks.views.iter().map(|&view| View { width, height, ..view }));
            }
            if step.action.chromium_only() {
                asks.chromium_only.push(step.label.clone());
            }
        }
        asks.views.extend(sized);
        for (number, shown, route) in &self.routes {
            if route.redirects() {
                asks.redirects.push(format!("step {number} ({shown})"));
            }
        }
    }

    /// With both engines, exits 2 when a capture or, with `slicing`, a strip that one shot
    /// writes in WebKit has the file name of another's in Chromium, as `a` in WebKit and
    /// `a-webkit` in Chromium with one view.
    pub fn check_engines(&self, views: &[View], slicing: bool) -> Result<()> {
        let shots: Vec<(usize, &str)> = (self.stages.iter().flat_map(|stage| &stage.steps))
            .filter_map(|step| match &step.action {
                Action::Shot(name, _) => Some((step.number, name.as_str())),
                _ => None,
            })
            .collect();
        let suffixes = view_suffixes(views);
        let stems = |engine: Engine| {
            let named = shots.iter().flat_map(|&(number, name)| {
                suffixes.iter().map(move |suffix| (number, name, suffix))
            });
            named.map(move |(number, name, suffix)| {
                let stem = format!("{name}{suffix}{}", engine.suffix()).to_lowercase();
                (number, name, stem)
            })
        };
        for (number, name, webkit) in stems(Engine::Webkit) {
            for (other, other_name, chromium) in stems(Engine::Chromium) {
                let shared = chromium == webkit
                    || (slicing && (strip_of(&chromium, &webkit) || strip_of(&webkit, &chromium)));
                if shared {
                    return Err(usage(format!(
                        "--steps: step {number} (shot {name:?}) in WebKit and step {other} (shot \
                         {other_name:?}) in Chromium write the same file"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Whether a `shot` step names its own selector, which `--pad` grows.
    pub fn selects(&self) -> bool {
        let mut steps = self.stages.iter().flat_map(|stage| &stage.steps);
        steps.any(|step| matches!(step.action, Action::Shot(_, Some(_))))
    }

    /// The end of a view's run, `--timeout` for each stage. A `--timeout` the clock holds once
    /// may be too long for several stages, which exits with 2; `plan` checks it before the
    /// browser starts.
    pub fn view_deadline(&self, timeout: Duration) -> Result<Instant> {
        let too_long = || usage(format!("--timeout {}: too long", timeout.as_secs()));
        let stages = u32::try_from(self.stages.len()).ok();
        let total = stages.and_then(|stages| timeout.checked_mul(stages));
        output::deadline(total.ok_or_else(too_long)?).map_err(|_| too_long())
    }
}

/// A steps file, read once, which `read` resolves against each target.
pub struct Source {
    path: PathBuf,
    flag: String,
    text: String,
    /// The number of each save-auth step and the place `auth::save_target` checked for it,
    /// where the step writes: checked once, by the first `read`.
    saves: std::cell::OnceCell<Vec<(usize, PathBuf)>>,
}

/// Reads the steps file at `path`, which the flag `flag` named. A file kit cannot read exits 2.
pub fn source(path: &Path, flag: &str) -> Result<Source> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| usage(format!("{flag} {}: {error}", path.display())))?;
    let saves = std::cell::OnceCell::new();
    Ok(Source { path: path.to_owned(), flag: flag.to_owned(), text, saves })
}

impl Source {
    /// The places the save-auth steps `wanted` write, each step's number, its file joined to
    /// the steps file's folder and the file as written, and, when there is one, that git
    /// ignores the steps file itself. A refused place exits 2, a missing git 3.
    fn checked(&self, wanted: &[(usize, PathBuf, String)]) -> Result<&[(usize, PathBuf)]> {
        if let Some(places) = self.saves.get() {
            return Ok(places);
        }
        let (flag, file_name) = (&self.flag, self.path.display());
        let mut places = Vec::new();
        for (number, given, shown) in wanted {
            let place = auth::save_target(given, shown).map_err(|why| {
                why.fail(format!("{file_name}: step {number}: save-auth {shown}: {why}"))
            })?;
            places.push((*number, place));
        }
        if !places.is_empty() {
            auth::ignored(&self.path).map_err(|why| {
                why.fail(format!(
                    "{flag} {file_name}: a steps file with save-auth holds the password, so it \
                     must sit where git ignores it, like the session file: {why}"
                ))
            })?;
        }
        Ok(self.saves.get_or_init(|| places))
    }
}

/// The steps of `source` on `target`. Every mistake in the file exits 2 and names the step.
/// `slice` says that each capture of the one view also writes strips named `-part1`,
/// `-part2`…, and `mobile` that the views have touch, which `swipe` needs.
pub fn read(source: &Source, target: &str, slice: bool, mobile: bool) -> Result<Steps> {
    let (path, text) = (&source.path, &source.text);
    let file_name = path.display();
    let file: File = toml::from_str(text)
        .map_err(|error| hint::toml_error(&file_name.to_string(), text, &error))?;
    let base = url::Url::parse(target).map_err(|error| usage(format!("{target}: {error}")))?;
    let first = Stage { label: "the target".into(), url: target.into(), steps: Vec::new() };
    let mut stages = vec![first];
    let mut clock = None;
    let (mut leading, mut routes) = (Vec::new(), Vec::new());
    // Names in lower case, since the Mac's file system ignores case, and their steps.
    let mut names: Vec<(String, usize)> = Vec::new();
    let mut selectors = Vec::new();
    let (mut clipboard, mut serial) = (false, false);
    let dir = path.parent().unwrap_or(Path::new("."));
    // The `[[steps]]` with no keys at the end, left from an edit, are ignored; one between
    // steps is a step kit cannot guess.
    let mut listed = file.steps;
    let empty = Fields::default();
    while listed.last() == Some(&empty) {
        listed.pop();
    }
    if let Some(index) = listed.iter().position(|fields| *fields == empty) {
        return Err(output::usage_steps(format!("{file_name}: step {} is empty", index + 1)));
    }
    for (index, mut fields) in listed.into_iter().enumerate() {
        let number = index + 1;
        let fail =
            |message: String| output::usage_steps(format!("{file_name}: step {number}: {message}"));
        let timeout = fields.timeout.map(Duration::from_millis);
        let frame = match fields.frame.take() {
            Some(Frame::One(css)) => vec![css],
            Some(Frame::Nested(list)) if list.is_empty() => {
                return Err(fail("frame = []: name the frame".into()));
            }
            Some(Frame::Nested(list)) => list,
            None => Vec::new(),
        };
        let (key, value, action) = parse(fields, &base, dir).map_err(fail)?;
        if !frame.is_empty() && !action.in_frame() {
            return Err(fail(format!(
                "frame goes with js, wait = \"CSS\", checks of elements and steps that act on \
                 one, not {key}"
            )));
        }
        if frame.iter().any(|css| css.trim().is_empty()) {
            return Err(fail("frame: a selector is blank".into()));
        }
        let framed = frame.iter().map(|css| ("frame", css.as_str()));
        let acted = action.selectors().into_iter().map(|css| (key, css));
        for (name, css) in acted.chain(framed) {
            if let Some(why) = hint::selector(name, css) {
                return Err(fail(why));
            }
            selectors.push((format!("{file_name}: step {number}"), css.to_owned()));
        }
        let mut shown = format!("{key}{value}");
        if !frame.is_empty() {
            let quoted: Vec<String> = frame.iter().map(|css| format!("{css:?}")).collect();
            shown.push_str(&format!(" frame {}", quoted.join(" > ")));
        }
        let label = format!("step {number} ({shown})");
        let step = |action| Step {
            label: label.clone(),
            number,
            shown: shown.clone(),
            action,
            timeout,
            frame: frame.clone(),
        };
        clipboard |= matches!(action, Action::Clipboard(_) | Action::Check(Check::Clipboard(..)))
            || matches!(&action, Action::Js(body) if copies(body));
        serial |= clipboard
            || matches!(&action, Action::Press(key, _)
                if Combo::parse(key).is_some_and(|combo| combo.uses_clipboard()));
        match action {
            Action::Open(_)
            | Action::Pause(_)
            | Action::Js(_)
            | Action::Shot(_, None)
            | Action::Navigate(_)
            | Action::Viewport(..)
            | Action::Clock(_)
            | Action::Route(_)
            | Action::Clipboard(_)
            | Action::SaveAuth(..)
            | Action::Cookies
                if timeout.is_some() =>
            {
                return Err(fail(format!(
                    "timeout goes with checks and steps that wait for an element, not {key}"
                )));
            }
            Action::Swipe(..) if !mobile => {
                return Err(fail("swipe needs --mobile, which gives the page touch".into()));
            }
            // Before any other step the tab has no page yet, and the first one sees the clock.
            Action::Clock(moment) if stages.len() == 1 && stages[0].steps.is_empty() => {
                clock = Some(moment);
            }
            // So are the routes, which then answer the first page's requests too.
            Action::Route(route) if stages.len() == 1 && stages[0].steps.is_empty() => {
                routes.push((number, shown.clone(), route.clone()));
                leading.push(route);
            }
            Action::Route(route) => {
                routes.push((number, shown.clone(), route.clone()));
                stages.last_mut().unwrap().steps.push(step(Action::Route(route)));
            }
            Action::Press(_, None) if timeout.is_some() => {
                return Err(fail("timeout goes with press only with on".into()));
            }
            Action::ScrollEnd(_) if timeout.is_some() => {
                return Err(fail("timeout goes with checks and steps that wait for an element, not scroll to the top or bottom".into()));
            }
            Action::Open(url) => {
                let url = base.join(&url).map_err(|error| fail(format!("open {url}: {error}")))?;
                stages.push(Stage { label, url: url.into(), steps: Vec::new() });
            }
            Action::Shot(name, selector) => {
                if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
                    return Err(fail(format!("shot {name:?}: not a file name")));
                }
                let key = name.to_lowercase();
                // With --slice the capture `a-part1` and the first strip of `a` share a file.
                let taken = names.iter().find(|(other, _)| {
                    *other == key || (slice && (strip_of(&key, other) || strip_of(other, &key)))
                });
                if let Some((_, taken)) = taken {
                    return Err(fail(format!("shot {name:?}: step {taken} writes the same file")));
                }
                names.push((key, number));
                stages.last_mut().unwrap().steps.push(step(Action::Shot(name, selector)));
            }
            Action::Check(Check::Url(glob)) => {
                let pattern = page::glob::pattern(&base, &glob)
                    .map_err(|error| fail(format!("{key} {glob:?}: {error}")))?;
                stages.last_mut().unwrap().steps.push(step(Action::Check(Check::Url(pattern))));
            }
            action => stages.last_mut().unwrap().steps.push(step(action)),
        }
    }
    // A file that opens its first page itself, after its leading clock and route steps if any,
    // needs no load of the target.
    if stages.len() > 1 && stages[0].steps.is_empty() {
        stages.remove(0);
    }
    let shoots = !names.is_empty();
    let on_open = file.on_open;
    clipboard |= on_open.as_deref().is_some_and(copies);
    serial |= clipboard;
    // The places save-auth steps write are checked once the steps are, in step order.
    let wanted: Vec<_> = (stages.iter().flat_map(|stage| &stage.steps))
        .filter_map(|step| match &step.action {
            Action::SaveAuth(given, shown) => Some((step.number, given.clone(), shown.clone())),
            _ => None,
        })
        .collect();
    let places = source.checked(&wanted)?;
    for step in stages.iter_mut().flat_map(|stage| &mut stage.steps) {
        let number = step.number;
        let Action::SaveAuth(given, _) = &mut step.action else { continue };
        let place = places.iter().find(|(checked, _)| *checked == number);
        let place =
            place.ok_or_else(|| anyhow!("{file_name}: step {number}: save-auth unchecked"))?;
        *given = place.1.clone();
    }
    let saves_auth = !wanted.is_empty();
    Ok(Steps {
        on_open,
        clock,
        leading,
        routes,
        stages,
        shoots,
        clipboard,
        serial,
        saves_auth,
        selectors,
    })
}

/// Whether a script may reach the clipboard: it names `clipboard`, as `navigator.clipboard`
/// does, or calls `execCommand` with `copy`, `cut` or `paste`. A word `clipboard` elsewhere
/// only costs the views their turns; a script that builds the name at run time goes unnoticed.
fn copies(script: &str) -> bool {
    static COPIES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"\bclipboard\b|execCommand\s*\(\s*['"`](?i:copy|cut|paste)['"`]"#)
            .unwrap()
    });
    COPIES.is_match(script)
}

/// The step's key, its value for messages and its action. A route's GLOB resolves against
/// `base`, and its `body-file` against `dir`, the steps file's folder.
fn parse(
    fields: Fields,
    base: &url::Url,
    dir: &Path,
) -> Result<(&'static str, String, Action), String> {
    let Fields {
        open,
        wait,
        js,
        click,
        click_text,
        hover,
        fill,
        text,
        press,
        dispatch,
        on,
        select,
        option,
        check,
        uncheck,
        swipe,
        drag,
        to,
        distance,
        pinch,
        scale,
        upload,
        files,
        clipboard,
        expect_clipboard,
        save_auth,
        cookies,
        reload,
        back,
        forward,
        viewport,
        scroll,
        shot,
        selector,
        expect_visible,
        expect_hidden,
        expect_text,
        exact,
        within,
        expect_url,
        expect_count,
        count,
        expect_focus,
        expect_attr,
        attr,
        expect_value,
        value,
        clock,
        route,
        status,
        body,
        body_file,
        content_type,
        headers,
        abort,
        delay,
        wait_response,
        frame: _,
        timeout: _,
    } = fields;
    // `status` is the response's to wait for with wait-response, else the route's answer.
    let (status, awaited) = match wait_response {
        Some(_) => (None, status),
        None => (status, None),
    };
    let answer = Answer { status, body, body_file, content_type, headers, abort, delay };
    if route.is_none()
        && let Some(key) = answer.keys().first()
    {
        let with = if *key == "status" { "route and wait-response" } else { "route" };
        return Err(format!("{key} goes with {with}"));
    }
    let pairs = [
        (within.is_some(), expect_text.is_some(), "in goes with expect-text"),
        (
            exact.is_some(),
            expect_text.is_some() || expect_clipboard.is_some(),
            "exact goes with expect-text and expect-clipboard",
        ),
        (to.is_some(), swipe.is_some() || drag.is_some(), "to goes with swipe and drag"),
        (swipe.is_some(), to.is_some(), "swipe needs to = left, right, up or down"),
        (drag.is_some(), to.is_some(), "drag needs to = CSS, where it drops"),
        (distance.is_some(), swipe.is_some(), "distance goes with swipe"),
        (pinch.is_some(), scale.is_some(), "pinch needs scale = F"),
        (scale.is_some(), pinch.is_some(), "scale goes with pinch"),
        (upload.is_some(), files.is_some(), "upload needs files = [\"PATH\", ...]"),
        (files.is_some(), upload.is_some(), "files goes with upload"),
        (count.is_some(), expect_count.is_some(), "count goes with expect-count"),
        (attr.is_some(), expect_attr.is_some(), "attr goes with expect-attr"),
        (expect_count.is_some(), count.is_some(), "expect-count needs count = N"),
        (expect_attr.is_some(), attr.is_some(), "expect-attr needs attr = NAME"),
        (expect_value.is_some(), value.is_some(), "expect-value needs value = TEXT"),
        (select.is_some(), option.is_some(), "select needs option = TEXT"),
        (option.is_some(), select.is_some(), "option goes with select"),
        (selector.is_some(), shot.is_some(), "selector goes with shot"),
        (
            value.is_some(),
            expect_attr.is_some() || expect_value.is_some(),
            "value goes with expect-attr and expect-value",
        ),
    ];
    if let Some((.., message)) = pairs.iter().find(|(given, needed, _)| *given && !*needed) {
        return Err(with_example(message));
    }
    if text.is_some() != fill.is_some() {
        let message = match text.is_some() {
            true => {
                "text goes with fill, which types it into a field; click a button by its text \
                 with click-text, and check a text with expect-text"
            }
            false => "fill needs text",
        };
        return Err(with_example(message));
    }
    if on.is_some() && press.is_none() && dispatch.is_none() {
        return Err(with_example("on goes with press and dispatch"));
    }
    let quoted = |value: &str| format!(" {value:?}");
    let mut actions = Vec::new();
    if let Some(url) = open {
        actions.push(("open", quoted(&url), Action::Open(url)));
    }
    match wait {
        Some(Wait::Millis(ms)) => {
            actions.push(("wait", format!(" {ms}"), Action::Pause(Duration::from_millis(ms))))
        }
        Some(Wait::Visible(css)) => actions.push(("wait", quoted(&css), Action::Visible(css))),
        None => {}
    }
    if let Some(body) = js {
        actions.push(("js", String::new(), Action::Js(body)));
    }
    if let Some(css) = click {
        actions.push(("click", quoted(&css), Action::Click(Target::Css(css))));
    }
    if let Some(text) = click_text {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("click-text is blank, and every element contains it".into());
        }
        actions.push(("click-text", quoted(&text), Action::Click(Target::Text(text))));
    }
    if let Some(css) = hover {
        actions.push(("hover", quoted(&css), Action::Hover(Target::Css(css))));
    }
    if let Some(css) = fill {
        let text = text.unwrap_or_default();
        actions.push(("fill", quoted(&css), Action::Fill(Target::Css(css), text)));
    }
    if let Some(key) = press {
        if Combo::parse(&key).is_none() {
            return Err(format!(
                "press {key:?}: not a key name such as Enter, Tab or ArrowDown, or a combo such \
                 as Control+A or Shift+Tab"
            ));
        }
        let on = on.clone().map(Target::Css);
        actions.push(("press", quoted(&key), Action::Press(key, on)));
    }
    if let Some(event) = dispatch {
        let css = on.ok_or("dispatch needs on, the selector of the element")?;
        actions.push(("dispatch", quoted(&event), Action::Dispatch(event, Target::Css(css))));
    }
    if let (Some(css), Some(text)) = (select, option) {
        let shown = format!("{} option {text:?}", quoted(&css));
        actions.push(("select", shown, Action::Select(Target::Css(css), text)));
    }
    for (key, css, state) in [("check", check, true), ("uncheck", uncheck, false)] {
        if let Some(css) = css {
            actions.push((key, quoted(&css), Action::Tick(Target::Css(css), state)));
        }
    }
    let positive = |value: f64| value > 0.0 && value.is_finite();
    if let (Some(css), Some(way)) = (swipe, &to) {
        let direction = match way.as_str() {
            "left" => [-1.0, 0.0],
            "right" => [1.0, 0.0],
            "up" => [0.0, -1.0],
            "down" => [0.0, 1.0],
            _ => return Err(format!("swipe to {way:?}: not left, right, up or down")),
        };
        if let Some(distance) = distance.filter(|&distance| !positive(distance)) {
            return Err(format!("distance {distance}: not a length in pixels above 0"));
        }
        let shown = format!("{} {way}", quoted(&css));
        actions.push(("swipe", shown, Action::Swipe(Target::Css(css), direction, distance)));
    }
    if let (Some(css), Some(to)) = (drag, to) {
        let shown = format!("{} to {to:?}", quoted(&css));
        actions.push(("drag", shown, Action::Drag(Target::Css(css), Target::Css(to))));
    }
    if let (Some(css), Some(scale)) = (pinch, scale) {
        if !positive(scale) {
            return Err(format!("scale {scale}: not a zoom factor above 0"));
        }
        let shown = format!("{} {scale}", quoted(&css));
        actions.push(("pinch", shown, Action::Pinch(Target::Css(css), scale)));
    }
    if let (Some(css), Some(files)) = (upload, files) {
        if files.is_empty() {
            return Err("files is empty: name the files to upload".into());
        }
        // Chromium takes absolute paths.
        let paths = files.iter().map(|file| {
            let path = dir.join(file);
            let real = path.canonicalize().map_err(|error| error.to_string());
            let real =
                real.and_then(|real| real.is_file().then_some(real).ok_or("not a file".into()));
            real.map(|real| real.to_string_lossy().into_owned())
                .map_err(|error| format!("files: {}: {error}", path.display()))
        });
        let paths = paths.collect::<Result<Vec<_>, _>>()?;
        actions.push(("upload", quoted(&css), Action::Upload(Target::Css(css), paths)));
    }
    if let Some(text) = clipboard {
        actions.push(("clipboard", quoted(&text), Action::Clipboard(text)));
    }
    if let Some(file) = save_auth {
        // `read` checks the place once the steps are, since git's absence exits 3.
        let shown = file.display().to_string();
        actions.push(("save-auth", quoted(&shown), Action::SaveAuth(dir.join(&file), shown)));
    }
    match cookies {
        Some(true) => actions.push(("cookies", String::new(), Action::Cookies)),
        Some(false) => return Err("cookies takes true".into()),
        None => {}
    }
    for (key, given, offset) in [("reload", reload, 0), ("back", back, -1), ("forward", forward, 1)]
    {
        match given {
            Some(true) => actions.push((key, String::new(), Action::Navigate(offset))),
            Some(false) => return Err(format!("{key} takes true")),
            None => {}
        }
    }
    if let Some(size) = viewport {
        let parsed = size.split_once('x').and_then(|(width, height)| {
            let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
            crate::browser::check_sizes(&[width], height).is_ok().then_some((width, height))
        });
        let Some((width, height)) = parsed else {
            return Err(format!("viewport {size:?}: not WIDTHxHEIGHT in pixels from 1 to 10000"));
        };
        actions.push(("viewport", quoted(&size), Action::Viewport(width, height)));
    }
    if let Some(place) = scroll {
        let action = match place.as_str() {
            "bottom" => Action::ScrollEnd(true),
            "top" => Action::ScrollEnd(false),
            _ => Action::ScrollTo(Target::Css(place.clone())),
        };
        actions.push(("scroll", quoted(&place), action));
    }
    if let Some(name) = shot {
        let shown = match &selector {
            Some(css) => format!("{} selector {css:?}", quoted(&name)),
            None => quoted(&name),
        };
        actions.push(("shot", shown, Action::Shot(name, selector)));
    }
    if let Some(moment) = clock {
        let parsed = page::clock::parse(&moment).map_err(|error| format!("clock {error}"))?;
        actions.push(("clock", quoted(&moment), Action::Clock(parsed)));
    }
    if let Some(glob) = route {
        let route = answer.route(&glob, base, dir).map_err(|error| format!("route {error}"))?;
        actions.push(("route", quoted(&glob), Action::Route(Arc::new(route))));
    }
    if let Some(glob) = wait_response {
        let fail = |error: String| format!("wait-response {glob:?}: {error}");
        let pattern = page::glob::pattern(base, &glob).map_err(fail)?;
        let pattern =
            regex::Regex::new(&pattern).map_err(|error| fail(output::regex_error(error)))?;
        // A 1xx status is never a response's last.
        if let Some(status) = awaited.filter(|status| !(200..=599).contains(status)) {
            return Err(format!("status {status}: not an HTTP status from 200 to 599"));
        }
        let shown = match awaited {
            Some(status) => format!("{} status {status}", quoted(&glob)),
            None => quoted(&glob),
        };
        actions.push(("wait-response", shown, Action::WaitResponse(pattern, awaited)));
    }
    let mut check = |key, value: String, check| actions.push((key, value, Action::Check(check)));
    if let Some(css) = expect_visible {
        check("expect-visible", quoted(&css), Check::Visible(css));
    }
    if let Some(css) = expect_hidden {
        check("expect-hidden", quoted(&css), Check::Hidden(css));
    }
    if let Some(text) = expect_text {
        let flat = flat(&text);
        if flat.is_empty() {
            return Err("expect-text is blank, and every text contains it".into());
        }
        let exact = exact.unwrap_or(false);
        let mut shown = match &within {
            Some(css) => format!("{} in {css:?}", quoted(&flat)),
            None => quoted(&flat),
        };
        if exact {
            shown.push_str(" exact");
        }
        check("expect-text", shown, Check::Text(text, within, exact));
    }
    if let Some(text) = expect_clipboard {
        let exact = exact.unwrap_or(false);
        if !exact && flat(&text).is_empty() {
            return Err("expect-clipboard is blank: with exact = true it checks for none".into());
        }
        let shown = format!("{}{}", quoted(&flat(&text)), if exact { " exact" } else { "" });
        check("expect-clipboard", shown, Check::Clipboard(text, exact));
    }
    if let Some(url) = expect_url {
        check("expect-url", quoted(&url), Check::Url(url));
    }
    if let (Some(css), Some(count)) = (expect_count, count) {
        check("expect-count", format!("{} = {count}", quoted(&css)), Check::Count(css, count));
    }
    if let Some(css) = expect_focus {
        check("expect-focus", quoted(&css), Check::Focus(css));
    }
    if let (Some(css), Some(name)) = (expect_attr, attr) {
        let shown = match &value {
            Some(value) => format!("{} {name}={value:?}", quoted(&css)),
            None => format!("{} {name}", quoted(&css)),
        };
        check("expect-attr", shown, Check::Attr(css, name, value.clone()));
    }
    if let (Some(css), Some(value)) = (expect_value, value) {
        let shown = format!("{} = {value:?}", quoted(&css));
        check("expect-value", shown, Check::Value(css, value));
    }
    match actions.len() {
        1 => Ok(actions.pop().unwrap()),
        0 => Err("no action: use open, wait, js, click, click-text, hover, fill, press, \
                  dispatch, select, check, uncheck, swipe, drag, pinch, upload, clipboard, \
                  save-auth, cookies, reload, back, forward, viewport, scroll, shot, clock, \
                  route, wait-response or an expect- check"
            .to_owned()
            + "\n"
            + hint::ONE_ACTION),
        _ => {
            let keys: Vec<&str> = actions.iter().map(|(key, ..)| *key).collect();
            Err(format!("one action per step, not {}\n{}", keys.join(" and "), hint::ONE_ACTION))
        }
    }
}

/// A pairing error with a step that works, where the grammar has one for its key.
fn with_example(message: &str) -> String {
    let key = message.split_whitespace().next().unwrap_or_default();
    match hint::example(key) {
        Some(example) => format!("{message}. A step that works:\n  {example}"),
        None => message.to_owned(),
    }
}

/// The keys of a `route` step besides its GLOB: how it answers.
struct Answer {
    status: Option<u16>,
    body: Option<String>,
    body_file: Option<PathBuf>,
    content_type: Option<String>,
    headers: Option<BTreeMap<String, String>>,
    abort: Option<bool>,
    delay: Option<u64>,
}

impl Answer {
    /// The keys given.
    fn keys(&self) -> Vec<&'static str> {
        let keys = [
            ("status", self.status.is_some()),
            ("body", self.body.is_some()),
            ("body-file", self.body_file.is_some()),
            ("content-type", self.content_type.is_some()),
            ("headers", self.headers.is_some()),
            ("abort", self.abort.is_some()),
            ("delay", self.delay.is_some()),
        ];
        keys.into_iter().filter(|(_, given)| *given).map(|(key, _)| key).collect()
    }

    /// The route for `glob`, resolved against `base` as `expect-url` is: a response when a key
    /// of one is given, a network error with `abort`, or the network's answer after `delay`.
    fn route(self, glob: &str, base: &url::Url, dir: &Path) -> Result<Route, String> {
        let fail = |error: String| format!("{glob:?}: {error}");
        let pattern = page::glob::pattern(base, glob).map_err(fail)?;
        let delay = self.delay.map(Duration::from_millis);
        let responds = self.keys().iter().any(|key| !matches!(*key, "abort" | "delay"));
        let reply = match self.abort {
            Some(false) => return Err(fail("abort takes true".into())),
            Some(true) if responds => {
                return Err(fail(
                    "abort goes without status, body, body-file, content-type and headers".into(),
                ));
            }
            Some(true) => Some(Reply::Abort),
            None if responds => Some(self.fulfill(dir).map_err(fail)?),
            None if delay.is_some() => None,
            None => {
                return Err(fail(
                    "a route needs status, body, body-file, content-type, headers, abort or delay"
                        .into(),
                ));
            }
        };
        Route::new(&pattern, reply, delay).map_err(fail)
    }

    /// The response: 200 unless `status` says otherwise, the headers, and the body with its
    /// Content-Type, from `content-type` or else from the extension of `body-file`.
    fn fulfill(self, dir: &Path) -> Result<Reply, String> {
        if self.body.is_some() && self.body_file.is_some() {
            return Err("body goes without body-file".into());
        }
        let status = self.status.unwrap_or(200);
        if !(200..=599).contains(&status) {
            return Err(format!("status {status}: not an HTTP status from 200 to 599"));
        }
        // HTTP's rules, as reqwest checks them: a token as the name, and a value of any bytes
        // but control characters other than tab, so UTF-8 text passes.
        let invalid = |value: &str| HeaderValue::from_bytes(value.as_bytes()).is_err();
        let mut headers = Vec::new();
        for (name, value) in self.headers.unwrap_or_default() {
            if HeaderName::from_bytes(name.as_bytes()).is_err() {
                return Err(format!("headers: {name:?}: not a header name"));
            }
            if invalid(&value) {
                return Err(format!("headers: {name}: {value:?}: not a header value"));
            }
            headers.push((name, value));
        }
        if let Some(value) = self.content_type.as_deref().filter(|value| invalid(value)) {
            return Err(format!("content-type {value:?}: not a header value"));
        }
        let (body, content_type) = match self.body_file {
            Some(file) => {
                let path = dir.join(file);
                let body = std::fs::read(&path)
                    .map_err(|error| format!("body-file {}: {error}", path.display()))?;
                let content_type = crate::serve::content_type(&path).to_owned();
                (body, Some(self.content_type.unwrap_or(content_type)))
            }
            None => (self.body.unwrap_or_default().into_bytes(), self.content_type),
        };
        Ok(Reply::fulfill(status, headers, content_type, body))
    }
}

/// The text with runs of spaces as one by the rule of `flat` in the page: JavaScript's `\s` is
/// Unicode's white space and U+FEFF, without U+0085.
fn flat(text: &str) -> String {
    let space = |char: char| char == '\u{feff}' || (char.is_whitespace() && char != '\u{85}');
    let words: Vec<&str> = text.split(space).filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// A line of the run's output: a capture, or a check, a script's value or a warning.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Entry {
    File(FileResult),
    Line(Line),
}

#[derive(Serialize)]
pub struct Line {
    /// `ok`, `fail`, `value`, `cookie`, `warning`, `skipped` or `saved`.
    result: &'static str,
    /// None for a line of the whole run, as the unused-route warning.
    view: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<usize>,
    /// The step's key and value, such as `expect-visible ".modal"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    text: String,
    /// Structured cookie metadata for a `cookies` step (name and flags only, never value).
    #[serde(skip_serializing_if = "Option::is_none")]
    cookie: Option<auth::CookieInfo>,
}

impl Line {
    fn text(&self) -> String {
        let text = short(&self.text);
        let step = match (self.step, &self.action) {
            (Some(number), Some(action)) => format!(" step {number} ({action})"),
            _ => String::new(),
        };
        let Some(view) = &self.view else {
            return format!("{}:{step}: {text}", self.result);
        };
        match self.result {
            "ok" => format!("OK {view}{step}: {text}"),
            "fail" => format!("FAIL {view}{step}: {text}"),
            "warning" => format!("warning {view}: {text}"),
            _ => format!("{view}{step}: {text}"),
        }
    }
}

/// Prints the captures, checks, values and warnings in the order of the run, then the count of
/// checks, and fails when a step or a check failed.
pub fn print(json: bool, entries: &[Entry], failure: Option<anyhow::Error>) -> Result<()> {
    if json {
        print_json(&entries)?;
    } else {
        print_lines(entries);
    }
    outcome(entries, failure)
}

/// The count of the checks whose result is `result`.
fn checks(entries: &[Entry], result: &str) -> usize {
    let lines = entries.iter().filter_map(|entry| match entry {
        Entry::Line(line) => Some(line.result),
        Entry::File(_) => None,
    });
    lines.filter(|line| *line == result).count()
}

/// Prints the run's lines in its order, then the count of checks.
pub fn print_lines(entries: &[Entry]) {
    print_entries(entries);
    print_count(entries);
}

/// Prints the lines in their order.
fn print_entries(entries: &[Entry]) {
    // The views left unrun share one line, which the JSON gives a line each.
    // A line of another text, as another engine's, starts a line of its own.
    let mut skipped: Vec<(&str, &str)> = Vec::new();
    let flush = |skipped: &mut Vec<(&str, &str)>| {
        if let Some((_, text)) = skipped.first() {
            let views: Vec<&str> = skipped.iter().map(|(view, _)| *view).collect();
            println!("{}: {}", views.join(", "), short(text));
        }
        skipped.clear();
    };
    for entry in entries {
        match entry {
            Entry::Line(Line { result: "skipped", view: Some(view), text, .. }) => {
                if skipped.first().is_some_and(|(_, first)| first != text) {
                    flush(&mut skipped);
                }
                skipped.push((view, text));
            }
            Entry::File(file) => {
                flush(&mut skipped);
                println!("{}", file_line(file));
            }
            Entry::Line(line) => {
                flush(&mut skipped);
                println!("{}", line.text());
            }
        }
    }
    flush(&mut skipped);
}

/// Prints the count of checks, if the run had any.
pub fn print_count(entries: &[Entry]) {
    let (ok, failed) = (checks(entries, "ok"), checks(entries, "fail"));
    if ok + failed > 0 {
        println!("{ok} OK, {failed} FAIL");
    }
}

/// The run's result: `failure`, or the failed checks, or both.
pub fn outcome(entries: &[Entry], failure: Option<anyhow::Error>) -> Result<()> {
    let (ok, failed) = (checks(entries, "ok"), checks(entries, "fail"));
    let checks = (failed > 0).then(|| format!("{failed} of {} checks failed", ok + failed));
    match (failure, checks) {
        (None, None) => Ok(()),
        (None, Some(checks)) => Err(anyhow!(checks)),
        (Some(failure), None) => Err(failure),
        // A usage or missing-program failure keeps its exit code with the checks' line.
        (Some(failure), Some(checks)) => {
            Err(output::reworded(&failure, format!("{failure:#}\n{checks}")))
        }
    }
}

/// What the steps of one view need.
struct Run<'a> {
    plan: &'a Plan,
    steps: &'a Steps,
    /// The engine, the view's place in the plan's views, and what runs after its last stage.
    engine: Engine,
    index: usize,
    after: Option<&'a dyn After>,
    /// The view as a `viewport` step last set it.
    view: Cell<View>,
    /// The view in messages: `390px`, `390px dark`, or `390px light` with both schemes.
    name: String,
    dir: &'a Path,
    /// `-WIDTH` with several widths, `-light` or `-dark` with several schemes, and the
    /// engine's suffix.
    suffix: String,
    out: &'a RefCell<Vec<Entry>>,
    /// The captures written and where their lines start in `out`: with `--look` a capture's
    /// strips take its place there.
    captures: RefCell<Vec<(usize, PathBuf)>>,
    /// The files of the capture a blocking thread writes, held locked while it does: a view
    /// `stop` ended waits for it through `written` before `forget` deletes them.
    writing: Arc<tokio::sync::Mutex<Vec<FileResult>>>,
    /// Whether the step that runs changed the page yet.
    acted: Cell<bool>,
    /// Whether `save-auth` steps write their file: in the first view of the first engine only.
    saves: bool,
    /// The sessions `save-auth` steps gathered, with where their line is in `out`, their
    /// step's label and their file, written once the view ends without a failure.
    saved: RefCell<Vec<Pending>>,
    /// Whether a fresh tab, without the session, took the place of one that stopped answering.
    swapped: Cell<bool>,
    /// The last navigation kit followed in the stage, `the page navigated to URL during step N
    /// (...)`, which the failures after it name.
    navigated: RefCell<Option<String>>,
    /// The id of the script of the last `clock` step in the tab, which the next one replaces,
    /// and its moment.
    clock: RefCell<Option<(String, page::clock::Clock)>>,
    /// How many of `out`'s lines `stream` printed.
    printed: Cell<usize>,
    /// How many printed lines a reload voided since `stream` last ran.
    voided: Cell<usize>,
}

/// How many navigations in a row kit follows during one step or wait before it gives up.
const NAVIGATIONS: usize = 5;

/// A navigation kit could not follow and when it came, such as `during on-open after step 4
/// (click "a")`. The view's line adds the URL.
#[derive(Debug)]
struct Unfollowed(String);

impl std::fmt::Display for Unfollowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the page navigated {}", self.0)
    }
}

impl std::error::Error for Unfollowed {}

/// A navigation that cut `stop` short and that kit cannot follow, with when it came.
fn unfollowed(stop: Stop, when: impl FnOnce() -> String) -> Stop {
    match stop {
        Stop::Reloaded(None) => Stop::Reloaded(Some(Unfollowed(when()).into())),
        stop => stop,
    }
}

/// What each view's captures add to a shot's name before the engine's suffix: `-WIDTH` with
/// several widths, then `-light` or `-dark` with several schemes.
fn view_suffixes(views: &[View]) -> Vec<String> {
    let widths: HashSet<u32> = views.iter().map(|view| view.width).collect();
    let schemes: HashSet<bool> = views.iter().map(|view| view.dark).collect();
    let suffix = |view: &View| {
        let mut suffix = String::new();
        if widths.len() > 1 {
            suffix.push_str(&format!("-{}", view.width));
        }
        if schemes.len() > 1 {
            suffix.push_str(if view.dark { "-dark" } else { "-light" });
        }
        suffix
    };
    views.iter().map(suffix).collect()
}

/// Whether `strip` is the name of one of `base`'s strips: `base-part` and digits.
fn strip_of(strip: &str, base: &str) -> bool {
    let index = strip.strip_prefix(base).and_then(|rest| rest.strip_prefix("-part"));
    index.is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
}

/// What a view gave: its lines and captures, its failures, the files of its captures, and how
/// many of its lines `stream` already printed to stdout.
#[derive(Default)]
struct Report {
    lines: Vec<Entry>,
    errors: Vec<anyhow::Error>,
    captures: Vec<PathBuf>,
    printed: usize,
}

/// The warning line for a view whose already-printed lines a fatal error voided.
fn failed_warning(name: &str, lines: usize) -> String {
    format!("warning {name}: the run failed, so the {lines} lines above from it do not count")
}

/// Deletes the files a view wrote whose lines go unlisted: its captures and their strips.
fn discard(report: &Report) {
    let listed = report.lines.iter().filter_map(|entry| match entry {
        Entry::File(file) => Some(&file.path),
        Entry::Line(_) => None,
    });
    for path in listed.chain(&report.captures) {
        remove(path);
    }
}

/// Discards the completed reports from `fatal` onward (deleting their captures) and collects any
/// "do not count" warnings for views whose lines had already been printed in `live` mode.
fn discard_after_fatal(
    reports: &[Option<Report>],
    fatal: usize,
    live: bool,
    label: impl Fn(usize) -> String,
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (index, report) in reports.iter().enumerate().skip(fatal) {
        let Some(report) = report else { continue };
        discard(report);
        if live && report.printed > 0 {
            warnings.push(failed_warning(&label(index), report.printed));
        }
    }
    warnings
}

/// Deletes a capture's file, with a warning naming it when it stays. One already gone, as a
/// capture listed both as a line and a capture, is no problem.
fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("kit: warning: {} could not be deleted: {error}", path.display());
    }
}

/// Runs the steps once per view in `engine`, as many views at once as `tabs` allows, and lists
/// the captures, checks and values in the views' order. A failed step stops its stage, from one
/// open to the next, and the other stages go on; the views after a view with a failure are not
/// run without `--keep-going`, which `--jobs` above 1 implies. A failed check stops nothing. The
/// errors that stop every view, as a selector the browser cannot parse, are the `Err`, in the
/// views' order, followed by the failed steps of the views before the first, whose lines come
/// with them. `after` runs on each view's page once its last stage's steps passed.
pub async fn run(
    browser: Browser<'_>,
    plan: &Plan,
    steps: &Steps,
    engine: Engine,
    tabs: &Tabs,
    after: Option<&dyn After>,
) -> (Vec<Entry>, Result<Option<anyhow::Error>, Vec<anyhow::Error>>) {
    // With two engines the lines name the engine, and each counts its own route hits.
    let tag = engine_tag(plan, engine);
    for (.., route) in &steps.routes {
        route.reset();
    }
    // Without a file name in --out every path is in the output directory.
    let dir = plan.paths.first().and_then(|path| path.parent()).unwrap_or(Path::new("."));
    let mut out = Vec::new();
    let mut failures = Vec::new();
    let suffixes = view_suffixes(&plan.views);
    // The name of a view in its lines, which says "light" when the run has both schemes.
    let schemes_vary = plan.views.iter().any(|view| view.dark != plan.views[0].dark);
    let label = |view: &View| {
        let scheme = scheme_name(view.dark, schemes_vary).map(|name| format!(" {name}"));
        format!("{}px{}{tag}", view.width, scheme.unwrap_or_default())
    };
    let reports: RefCell<Vec<Option<Report>>> =
        RefCell::new((0..plan.views.len()).map(|_| None).collect());
    // The first view whose error stops every view, if any, and what wakes the views after it.
    let (stopping, halted) = (Cell::new(usize::MAX), tokio::sync::Notify::new());
    let view = async |index: usize, _| {
        let view = plan.views[index];
        let out = RefCell::new(Vec::new());
        let run = Run {
            plan,
            steps,
            engine,
            index,
            after,
            view: Cell::new(view),
            name: label(&view),
            dir,
            suffix: format!("{}{}", suffixes[index], engine.suffix()),
            out: &out,
            captures: RefCell::new(Vec::new()),
            writing: Arc::default(),
            acted: Cell::new(false),
            saves: index == 0 && plan.browsers.first().is_some_and(|(first, _)| *first == engine),
            saved: RefCell::new(Vec::new()),
            swapped: Cell::new(false),
            navigated: RefCell::new(None),
            clock: RefCell::new(None),
            printed: Cell::new(0),
            voided: Cell::new(0),
        };
        // The views that start at once each check the selectors before their first step, so a
        // bad one stops all of them before a capture is written; a view after them starts once
        // one of them passed the check. A view under way when one before it meets an error that
        // stops every view stops too, and closes its tab.
        let stop = async || page::when(&halted, || stopping.get() < index).await;
        let result = run_view(browser, &run, index < plan.jobs, &stop).await;
        let errors = match result {
            Ok(errors) => errors,
            // The view of an error that stops every view, and those after it, go unlisted.
            Err(error) => {
                run.written().await;
                run.forget_failed();
                if !error.is::<page::Stopped>() {
                    stopping.set(stopping.get().min(index));
                    halted.notify_waiters();
                }
                return Err(error);
            }
        };
        let printed = run.printed.get();
        let captures = run.captures.take().into_iter().map(|(_, path)| path).collect();
        drop(run);
        reports.borrow_mut()[index] =
            Some(Report { lines: out.into_inner(), errors, captures, printed });
        Ok(())
    };
    // A failed step is likely to fail again in the views after it, each after the same wait, so
    // they stay unrun unless `--keep-going` asks for them.
    let then = async |index: usize| {
        plan.keep_going
            || reports.borrow()[index].as_ref().is_some_and(|report| report.errors.is_empty())
    };
    let results = views::run_then(tabs, plan.views.len(), view, then).await;
    let ran = results.len();
    // An error that stops every view ends the list before its view, as `--jobs 1 --keep-going`
    // would: the views after it go unlisted, those under way stopped, and the captures of those
    // that ended beside it are deleted (with a warning if any of their lines were printed).
    let fatal = results.iter().position(Result::is_err);
    let reports = reports.into_inner();
    for warning in
        discard_after_fatal(&reports, fatal.unwrap_or(ran), plan.live, |i| label(&plan.views[i]))
    {
        println!("{warning}");
    }
    for (index, report) in reports.into_iter().take(fatal.unwrap_or(ran)).enumerate() {
        let Report { lines, errors, .. } = report.unwrap_or_default();
        out.extend(lines);
        let name = label(&plan.views[index]);
        failures.extend(errors.iter().map(|error| format!("{name}, {error:#}")));
    }
    if let Some(fatal) = fatal {
        // What `after` gave for the unlisted views goes with their lines.
        if let Some(after) = after {
            (fatal..plan.views.len()).for_each(|index| after.forget(engine, index));
        }
        let errors = results.into_iter().filter_map(Result::err);
        let mut errors: Vec<_> = errors.filter(|error| !error.is::<page::Stopped>()).collect();
        errors.extend(joined(failures));
        return (out, Err(errors));
    }
    // The views printed their lines as they ran; the run's own lines follow.
    let viewed = out.len();
    let stopped = ran < plan.views.len();
    if stopped {
        let text = format!(
            "not run after the failure at {} (--keep-going runs every view)",
            label(&plan.views[ran - 1])
        );
        for rest in plan.views[ran..].iter().map(label) {
            out.push(Entry::Line(Line {
                result: "skipped",
                view: Some(rest),
                step: None,
                action: None,
                text: text.clone(),
                cookie: None,
            }));
        }
    }
    // A route step that a failed step before it kept from running says nothing, and after a
    // failure stopped the views the failure is the thing to fix first.
    for (number, shown, route) in &steps.routes {
        let tally = route.tally();
        if tally.ran && tally.hits == 0 && !stopped {
            out.push(Entry::Line(Line {
                result: "warning",
                view: None,
                step: Some(*number),
                action: Some(shown.clone()),
                text: match tag.is_empty() {
                    true => "answered no request".into(),
                    false => format!("answered no request in{tag}"),
                },
                cookie: None,
            }));
        }
    }
    if plan.live {
        print_entries(&out[viewed..]);
    }
    (out, Ok(joined(failures)))
}

/// Runs the steps in each engine of the plan, one after the other under the same slots, and
/// returns their lines and the run's failure. An error that stops every view, as a bad selector,
/// stops the engines after it too; a browser that fails to start ends the run after what those
/// before it did, and is the error when nothing ran before it.
pub fn run_engines(
    plan: &Plan,
    steps: &Steps,
    tabs: &Tabs,
    after: Option<&dyn After>,
) -> Result<(Vec<Entry>, Option<anyhow::Error>)> {
    let (mut entries, mut failures) = (Vec::new(), Vec::new());
    for &(engine, ref found) in &plan.browsers {
        let launch = page::Launch::new(engine, found, plan.load.timeout);
        match page::run(launch, async |browser| {
            run(browser, plan, steps, engine, tabs, after).await
        }) {
            Ok((more, Ok(failure))) => {
                entries.extend(more);
                failures.extend(failure.map(|failure| vec![failure]));
            }
            Ok((more, Err(errors))) => {
                entries.extend(more);
                failures.push(errors);
                break;
            }
            Err(error) if entries.is_empty() && failures.is_empty() => return Err(error),
            Err(error) => {
                failures.push(vec![error]);
                break;
            }
        }
    }
    Ok((entries, views::failure(failures)))
}

/// The failed steps as one error, or None without any.
fn joined(mut failures: Vec<String>) -> Option<anyhow::Error> {
    match failures.len() {
        0 => None,
        1 => Some(anyhow!(failures.remove(0))),
        count => Some(anyhow!("{count} failures:\n{}", failures.join("\n"))),
    }
}

/// The error, exiting with 2, of the first selector the browser cannot parse.
async fn check_selectors(page: &Page, steps: &Steps) -> Result<Option<anyhow::Error>, Stop> {
    if steps.selectors.is_empty() {
        return Ok(None);
    }
    let list = serde_json::to_string(&steps.selectors).unwrap_or_default();
    let script = format!(
        "(() => {{
  for (const [step, css] of {list}) {{
    try {{
      document.querySelector(css);
    }} catch {{
      return `${{step}}: ${{css}}: not a valid CSS selector`;
    }}
  }}
  return '';
}})()"
    );
    let invalid: String = evaluate(page, script).await?;
    Ok((!invalid.is_empty()).then(|| output::usage_steps(invalid)))
}

/// Runs every stage in one tab and returns the failed steps, followed by the reload or other
/// error that stopped the view; the page's errors and the load's warnings follow its lines,
/// once each. A navigation kit cannot follow starts the view over in a fresh tab, which takes
/// the place of the lines and failures already listed and deletes the captures' files. With
/// `check` the selectors are checked first, in the fresh tab, and a bad one is the error. Once
/// `stop` returns, the view's loads and stages stop with the error `page::Stopped`.
async fn run_view(
    browser: Browser<'_>,
    run: &Run<'_>,
    check: bool,
    stop: &impl AsyncFn(),
) -> Result<Vec<anyhow::Error>, anyhow::Error> {
    let start = run.out.borrow().len();
    let timeout = run.plan.load.timeout;
    let deadline = run.steps.view_deadline(timeout)?;
    let failures = RefCell::new(Vec::new());
    let notes = RefCell::new(Vec::new());
    let (checked, invalid) = (Cell::new(!check), RefCell::new(None));
    let setup = &run.plan.load.setup;
    let view = run.view.get();
    // `[page] setup` runs in each tab before the first stage's page.
    let first = run.steps.stages.first().map_or("", |stage| stage.url.as_str());
    let prelude = page::Prelude::new(first, timeout, setup)?;
    // The attempt the routes count for, a fresh one in each tab `retry` opens.
    let counted = Cell::new(None);
    let result = page::retry(browser, view, setup, deadline, async |tab| {
        // The fresh tab is blank: a selector the browser cannot parse stops the run before it.
        if !checked.get() {
            if let Some(error) = page::until(check_selectors(tab, run.steps), stop).await? {
                invalid.replace(Some(error));
                return Ok(());
            }
            checked.set(true);
        }
        run.view.set(view);
        run.forget(start);
        run.warn_voided();
        run.forget_after();
        failures.borrow_mut().clear();
        notes.borrow_mut().clear();
        run.swapped.set(false);
        // The fresh tab has none of the mid-run clock steps' scripts, and none of the routes.
        run.clock.take();
        // What the routes did in the attempt kit dropped does not count.
        if let Some(dropped) = counted.take() {
            for (.., route) in &run.steps.routes {
                route.forget(dropped);
            }
        }
        let attempt = route::attempt();
        counted.set(Some(attempt));
        tab.count_routes_as(attempt);
        for route in &run.steps.leading {
            page::until(tab.route(route.clone()), stop).await?;
        }
        if run.steps.clipboard {
            page::until(tab.allow_clipboard(), stop).await?;
        }
        // The browser's one clipboard may hold an earlier view's or run's text. A blank tab has
        // no clipboard to empty it through, so the first page that runs steps does it.
        let cleared = Cell::new(!run.steps.clipboard);
        let by = (Instant::now() + timeout).min(deadline);
        let warnings = page::until(prelude.run(tab, by), stop).await?;
        notes.borrow_mut().extend(warnings);
        // The tab that took the place of one that stopped answering, closed before the end.
        let mut fresh: Option<Page> = None;
        for stage in &run.steps.stages {
            let current = fresh.as_ref().unwrap_or(tab);
            if current.broken() {
                let routes = current.routes();
                match fresh.take() {
                    Some(broken) => broken.close(browser).await,
                    None => tab.shut(browser).await,
                }
                let opened = async { Ok(browser.page(run.view.get(), setup).await?) };
                let page = fresh.insert(page::until(opened, stop).await?);
                page.count_routes_as(attempt);
                let renewed = run.renew(page, &routes, &prelude, timeout);
                let warnings = match page::until(renewed, stop).await {
                    Ok(warnings) => warnings,
                    Err(stop) => {
                        if let Some(page) = fresh {
                            page.close(browser).await;
                        }
                        return Err(match stop {
                            Stop::Failed(error) => {
                                Stop::Failed(error.context(format!("{}: a fresh tab", stage.label)))
                            }
                            stop => stop,
                        });
                    }
                };
                let note = format!(
                    "{}: the page stopped answering, so kit opened this in a fresh tab, without \
                     the cookies and storage of the stages before",
                    stage.label
                );
                notes.borrow_mut().extend(std::iter::once(note).chain(warnings));
                run.swapped.set(true);
            }
            let tab = fresh.as_ref().unwrap_or(tab);
            let load = Load {
                url: stage.url.clone(),
                wait_for: run.plan.load.wait_for.clone(),
                wait_js: run.plan.load.wait_js.clone(),
                settle: run.plan.load.settle,
                timeout,
                setup: setup.clone(),
            };
            let first = run.out.borrow().len();
            // Whether the stage's steps ended, and the failure of the step that ended them.
            let ended = RefCell::new(None);
            let work = async |page: &Page, watch: &Watch| {
                if !cleared.get() {
                    let empty = "navigator.clipboard.writeText('').then(() => true)";
                    let emptied = page::evaluate_as_user::<bool>(page, empty.into()).await;
                    if let Err(Stop::Failed(error)) = emptied {
                        let note = format!("the clipboard could not be emptied: {error:#}");
                        notes.borrow_mut().push(note);
                    }
                    cleared.set(true);
                }
                let result = run.stage(page, watch, stage).await;
                if let Ok(value) = &result {
                    ended.replace(Some(value.as_ref().err().map(|error| format!("{error:#}"))));
                }
                let last = run.steps.stages.last().is_some_and(|last| std::ptr::eq(last, stage));
                match (result, run.after) {
                    (Ok(Ok(())), Some(after)) if last => {
                        after.after(page, run.engine, run.index, run.view.get()).await.map(Ok)
                    }
                    (result, _) => result,
                }
            };
            let opened = page::open(tab, &load, Instant::now() + timeout, &work);
            match page::until(opened, stop).await {
                Ok(visit) => {
                    notes.borrow_mut().extend(visit.warnings.into_iter().chain(visit.errors));
                    failures.borrow_mut().extend(visit.value.err());
                }
                // A flag of `after` the page cannot take, as a bad `kit probe --select`, stops
                // the run with exit 2, also when the page navigated while it ran; a view another
                // view's fatal failure stopped ends here too.
                Err(Stop::Failed(error) | Stop::Reloaded(Some(error)))
                    if output::is_usage(&error) || error.is::<page::Stopped>() =>
                {
                    if let Some(page) = fresh {
                        page.close(browser).await;
                    }
                    return Err(Stop::Failed(error));
                }
                Err(Stop::Failed(error)) => {
                    run.forget_after();
                    failures.borrow_mut().push(error.context(stage.label.clone()))
                }
                // A stage that a failed step ended is over, and a navigation after it changes
                // nothing.
                Err(Stop::Reloaded(None)) if matches!(*ended.borrow(), Some(Some(_))) => {
                    let failure = ended.take().flatten().unwrap_or_default();
                    failures.borrow_mut().push(anyhow!(failure));
                }
                // The stage's captures after the change show another document.
                Err(Stop::Reloaded(cause)) => {
                    run.forget(first);
                    let url = tab.url().await.unwrap_or_default();
                    let cause = match cause {
                        Some(cause) => match cause.downcast_ref::<Unfollowed>() {
                            Some(Unfollowed(when)) => anyhow!("the page navigated to {url} {when}"),
                            None => cause,
                        },
                        None if ended.borrow().is_some() => {
                            anyhow!("the page navigated to {url} after the stage's steps ended")
                        }
                        None => anyhow!("the page navigated to {url} while it loaded"),
                    };
                    if let Some(page) = fresh {
                        page.close(browser).await;
                    }
                    return Err(Stop::Reloaded(Some(cause.context(stage.label.clone()))));
                }
            }
        }
        if let Some(page) = fresh {
            page.close(browser).await;
        }
        Ok(())
    })
    .await;
    if let Some(invalid) = invalid.into_inner() {
        return Err(invalid);
    }
    // A setting Chromium refused, such as the time zone, stops the run with exit 2, and a view
    // `stop` ended gives nothing.
    let result = match result {
        Err(error) if output::is_usage(&error) || error.is::<page::Stopped>() => {
            return Err(error);
        }
        result => result,
    };
    // A view whose last attempt failed, as one more reload than kit follows, is not measured.
    if result.is_err() {
        run.forget_after();
    }
    let mut seen = HashSet::new();
    for note in notes.into_inner() {
        if seen.insert(note.clone()) {
            run.line("warning", None, note);
        }
    }
    let mut failures = failures.into_inner();
    failures.extend(result.err());
    run.warn_voided();
    run.write_saved(start, &mut failures);
    run.stream();
    Ok(failures)
}

impl Run<'_> {
    /// Drops what `after` gave for the view.
    fn forget_after(&self) {
        if let Some(after) = self.after {
            after.forget(self.engine, self.index);
        }
    }

    /// Drops the lines from `from` on and deletes the files of their captures, which show a
    /// document that a reload replaced. The printed lines it drops wait for `warn_voided`, so
    /// that the stage's drop and the next attempt's of one reload print one warning.
    fn forget(&self, from: usize) {
        let printed = self.printed.get();
        if from < printed {
            self.voided.set(self.voided.get() + printed - from);
            self.printed.set(from);
        }
        for entry in self.out.borrow_mut().drain(from..) {
            if let Entry::File(file) = entry {
                remove(&file.path);
            }
        }
        self.captures.borrow_mut().retain(|(at, path)| {
            let keep = *at < from;
            if !keep {
                remove(path);
            }
            keep
        });
        self.saved.borrow_mut().retain(|pending| pending.at < from);
    }

    /// Writes the sessions the view's `save-auth` steps gathered when all its steps and checks
    /// passed in one tab, so an attempt kit dropped, a view that failed or a fresh tab without
    /// the session never replaces the file; otherwise their lines, or one of the view, say that
    /// nothing was written.
    fn write_saved(&self, start: usize, failures: &mut Vec<anyhow::Error>) {
        if !self.saves || !self.steps.saves_auth {
            return;
        }
        let unwritten = match view_failed(&self.out.borrow()[start..], failures) {
            true => Some("the view failed"),
            false => self.swapped.get().then_some(
                "a fresh tab without the session took the place of one that stopped answering",
            ),
        };
        let saved = self.saved.take();
        if let Some(why) = unwritten.filter(|_| saved.is_empty()) {
            self.line("warning", None, format!("save-auth wrote nothing: {why}"));
        }
        let rewritten = finish_saves(saved, unwritten, &mut self.out.borrow_mut(), failures);
        // A line already printed as saved prints again as the warning it became.
        let out = self.out.borrow();
        for at in rewritten.into_iter().filter(|&at| at < self.printed.get()) {
            print_entries(std::slice::from_ref(&out[at]));
        }
    }

    /// Prints, with `live`, one warning for the printed lines a reload voided since the last
    /// call.
    fn warn_voided(&self) {
        let lines = self.voided.replace(0);
        if self.plan.live && lines > 0 {
            let name = &self.name;
            println!(
                "warning {name}: the page reloaded, so the {lines} lines above from it do not count"
            );
        }
    }

    /// Drops all the view's lines for an error that stops the run, and says, with `live`, that
    /// those printed do not count.
    fn forget_failed(&self) {
        let lines = self.printed.get() + self.voided.replace(0);
        self.forget(0);
        self.voided.set(0);
        if self.plan.live && lines > 0 {
            println!("{}", failed_warning(&self.name, lines));
        }
    }

    /// Prints the view's lines since the last call, with `live`, after the warning for the
    /// printed lines a reload voided since then.
    fn stream(&self) {
        if self.plan.live {
            self.warn_voided();
            let out = self.out.borrow();
            print_entries(&out[self.printed.get().min(out.len())..]);
            self.printed.set(out.len());
        }
    }

    /// Adds a line of the view, for a step or of the whole view.
    fn line(&self, result: &'static str, step: Option<&Step>, text: String) {
        let action = step.map(|step| step.shown.clone());
        let line = Line {
            result,
            view: Some(self.name.clone()),
            step: step.map(|step| step.number),
            action,
            text,
            cookie: None,
        };
        self.out.borrow_mut().push(Entry::Line(line));
    }

    /// Adds a structured cookie-flags line for a `cookies` step (never holding a cookie value).
    fn cookie_line(&self, step: &Step, cookie: auth::CookieInfo) {
        let line = Line {
            result: "cookie",
            view: Some(self.name.clone()),
            step: Some(step.number),
            action: Some(step.shown.clone()),
            text: cookie.line(),
            cookie: Some(cookie),
        };
        self.out.borrow_mut().push(Entry::Line(line));
    }

    /// The text of a failure, followed by the last navigation kit followed in the stage.
    fn noted(&self, text: String) -> String {
        match &*self.navigated.borrow() {
            Some(navigated) => format!("{text} (after {navigated})"),
            None => text,
        }
    }

    /// Runs `on-open` and the stage's steps, following every navigation of the page. A failed
    /// step is the value, so that the page's warnings still reach the output.
    async fn stage(&self, page: &Page, watch: &Watch, stage: &Stage) -> Result<Result<()>, Stop> {
        self.navigated.take();
        let on_open = self.on_open(page, &stage.label).await;
        let when = || format!("during on-open after {}", stage.label);
        if let Err(error) = on_open.map_err(|stop| unfollowed(stop, when))? {
            return Ok(Err(error));
        }
        // The step after which on-open runs again for a navigation.
        let mut after = &stage.label;
        let mut started = None;
        for step in &stage.steps {
            if let Err(error) = self.follow(page, watch, after).await? {
                return Ok(Err(error));
            }
            // A wait-response step looks at the responses from the step before it on.
            let since = started.replace(Instant::now());
            let stepped = self.step(page, watch, step, since).await;
            self.stream();
            let followed = match stepped? {
                Ok(followed) => followed,
                Err(error) => return Ok(Err(anyhow!(self.noted(format!("{error:#}"))))),
            };
            after = &step.label;
            if !step.action.acts() {
                continue;
            }
            // A link or a form starts its navigation at once, so the next step waits for its page;
            // a page that announced it is leaving, until its document request starts.
            let until = Instant::now() + Duration::from_millis(50);
            while watch.pending().is_none() && (Instant::now() < until || watch.leaving()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // A move within the document brings no page to wait for, and on-open runs now. A move
            // that cut the step short has its page followed already.
            if matches!(step.action, Action::Navigate(_)) && !followed {
                let result = match self.follow(page, watch, after).await? {
                    Ok(urls) if urls.is_empty() => {
                        let when = || format!("during on-open after {after}");
                        self.on_open(page, after).await.map_err(|stop| unfollowed(stop, when))?
                    }
                    result => result.map(drop),
                };
                if let Err(error) = result {
                    return Ok(Err(error));
                }
            }
        }
        if let Err(error) = self.follow(page, watch, after).await? {
            return Ok(Err(error));
        }
        Ok(Ok(()))
    }

    /// Runs a step and follows the navigations that cut it short: a step that acted owns the
    /// navigation and is done, and one cut short before it acted runs again on the new page, up
    /// to `NAVIGATIONS` times; after a navigation that brought no page it runs again on the same
    /// page. A step that fails before it acted while a navigation is pending was cut short by it.
    /// Returns whether kit followed a page; a failed step is the value, named after the step.
    /// `since`: when the step before it started.
    async fn step(
        &self,
        page: &Page,
        watch: &Watch,
        step: &Step,
        since: Option<Instant>,
    ) -> Result<Result<bool>, Stop> {
        let (mut urls, mut cuts) = (Vec::new(), 0);
        loop {
            match self.act(page, watch, step, since).await {
                Ok(()) => return Ok(Ok(!urls.is_empty())),
                // A navigation may fail a call with another error, as a capture that timed out.
                Err(Stop::Failed(error)) if self.acted.get() || watch.pending().is_none() => {
                    return Ok(Err(error.context(step.label.clone())));
                }
                Err(Stop::Failed(_) | Stop::Reloaded(None)) => {}
                Err(stop) => return Err(stop),
            }
            // The step's document went away. The new document's events may come after the error.
            let until = Instant::now() + Duration::from_secs(1);
            while watch.pending().is_none() && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let (acted, pending) = (self.acted.get(), watch.pending().is_some());
            match self.follow(page, watch, &step.label).await? {
                Err(error) => return Ok(Err(error)),
                // A navigation that brought no page left the step's page as it was.
                Ok(followed) if followed.is_empty() && !pending => {
                    let when = || format!("during {}", step.label);
                    return Err(unfollowed(Stop::Reloaded(None), when));
                }
                Ok(followed) => urls.extend(followed),
            }
            if acted {
                return Ok(Ok(!urls.is_empty()));
            }
            cuts += 1;
            if cuts >= NAVIGATIONS {
                let error = anyhow!(
                    "the page navigated {cuts} times before the step could act: {}",
                    urls.join(", ")
                );
                return Ok(Err(error.context(step.label.clone())));
            }
        }
    }

    /// Runs `on-open` after the open or the step `after`; its failure is the value.
    async fn on_open(&self, page: &Page, after: &str) -> Result<Result<()>, Stop> {
        let Some(script) = &self.steps.on_open else { return Ok(Ok(())) };
        match self.js(page, script).await.map_err(|(stop, _)| stop) {
            Err(Stop::Failed(error)) => Ok(Err(error.context(format!("on-open after {after}")))),
            result => result.map(|_| Ok(())),
        }
    }

    /// Follows the navigations that started since the step `after`, one after another: kit
    /// waits until each page is ready as after an open, notes it for the failures after it and
    /// runs `on-open`. A page that navigates again while kit waits for it is followed too, up to
    /// `NAVIGATIONS` navigations in a row, and gets no `on-open`. Returns the URLs of the pages
    /// that came.
    async fn follow(
        &self,
        page: &Page,
        watch: &Watch,
        after: &str,
    ) -> Result<Result<Vec<String>>, Stop> {
        let (mut urls, mut navigations) = (Vec::new(), 0);
        // Whether kit waited for a page that has not had on-open yet.
        let mut ready = false;
        loop {
            if watch.pending().is_none() {
                if !ready {
                    break;
                }
                ready = false;
                let url = urls.last().cloned().unwrap_or_default();
                self.navigated.replace(Some(format!("the page navigated to {url} during {after}")));
                // A navigation that cuts on-open short cannot be followed: on-open would run twice.
                let when = || format!("during on-open after {after}");
                if let Err(error) =
                    self.on_open(page, after).await.map_err(|stop| unfollowed(stop, when))?
                {
                    return Ok(Err(error));
                }
                continue;
            }
            navigations += 1;
            if navigations > NAVIGATIONS {
                let error = anyhow!(
                    "the page navigated more than {NAVIGATIONS} times in a row: {}",
                    urls.join(", ")
                );
                return Ok(Err(error.context(after.to_owned())));
            }
            match watch.follow(page, Instant::now() + self.plan.load.timeout).await {
                Ok(true) => {
                    ready = true;
                    // A page that came while kit waited for the one before shows up once.
                    let url = page.url().await.unwrap_or_default();
                    if urls.last() != Some(&url) {
                        urls.push(url);
                    }
                }
                Ok(false) => {}
                Err(Stop::Failed(error)) => return Ok(Err(error.context(after.to_owned()))),
                // Another navigation replaced the page while kit waited for it.
                Err(Stop::Reloaded(None)) => {
                    let until = Instant::now() + Duration::from_secs(1);
                    while watch.pending().is_none() && Instant::now() < until {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    if watch.pending().is_none() {
                        let when = || format!("while kit waited for the page after {after}");
                        return Err(unfollowed(Stop::Reloaded(None), when));
                    }
                    continue;
                }
                Err(stop) => return Err(stop),
            }
        }
        Ok(Ok(urls))
    }

    /// Runs the step, in the document of its frame if it names one. `acted` says whether it
    /// changed the page yet.
    async fn act(
        &self,
        page: &Page,
        watch: &Watch,
        step: &Step,
        since: Option<Instant>,
    ) -> Result<(), Stop> {
        self.acted.set(false);
        let default = if matches!(step.action, Action::Check(_)) {
            CHECK_TIMEOUT
        } else {
            self.plan.load.timeout
        };
        let deadline = Instant::now() + step.timeout.unwrap_or(default);
        page.bound(deadline, self.plan.load.timeout);
        if step.frame.is_empty() {
            return self.act_in(page, watch, step, deadline, since).await;
        }
        loop {
            let result = match page.enter_frame(&step.frame, deadline).await {
                // A check whose frame never came is a check that failed, unless the page's
                // navigation took the frame away: step() follows it and the check runs again.
                Err(Stop::Failed(error))
                    if matches!(step.action, Action::Check(_)) && watch.pending().is_none() =>
                {
                    self.checked(step, false, format!("{error:#}"));
                    return Ok(());
                }
                Err(stop) => Err(stop),
                Ok(_frame) => self.act_in(page, watch, step, deadline, since).await,
            };
            if !matches!(result, Err(Stop::Reloaded(None))) {
                return result;
            }
            // The page's own navigation may be reported after the frame's document went away;
            // the frame's new document showing up first says it was the frame's alone.
            let until = (Instant::now() + Duration::from_secs(1)).min(deadline);
            while watch.pending().is_none() && Instant::now() < until {
                if page.enter_frame(&step.frame, Instant::now()).await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Only the frame's document went away: a step that acted is done, and one that had
            // not runs again in the frame's new document.
            if watch.pending().is_some() {
                return result;
            }
            if self.acted.get() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Stop::Failed(anyhow!("the frame's document kept changing")));
            }
        }
    }

    /// Gives `page`, a fresh tab in place of one that stopped answering, what kit gave that one:
    /// its `routes`, the clipboard, the last `clock` step's moment and `[page] setup`, whose
    /// warnings it returns.
    async fn renew(
        &self,
        page: &Page,
        routes: &[Arc<Route>],
        prelude: &page::Prelude,
        timeout: Duration,
    ) -> Result<Vec<String>, Stop> {
        for route in routes {
            page.route(route.clone()).await?;
        }
        if self.steps.clipboard {
            page.allow_clipboard().await?;
        }
        let clock = self.clock.borrow().as_ref().map(|(_, clock)| clock.clone());
        if let Some(clock) = clock {
            let id = page.add_script(page::clock::script(Some(&clock), page.engine())).await?;
            self.clock.replace(Some((id, clock)));
        }
        prelude.run(page, Instant::now() + timeout).await
    }

    /// Lists a check's result, with what kit saw and the stage's last navigation on a failure.
    fn checked(&self, step: &Step, holds: bool, mut seen: String) {
        if let (false, Some(navigated)) = (holds, &*self.navigated.borrow()) {
            seen = format!("{seen} (after {navigated})");
        }
        self.line(if holds { "ok" } else { "fail" }, Some(step), seen);
    }

    /// Runs the step in the document the page's scripts go to, until `deadline`. `since`: when
    /// the step before it started.
    async fn act_in(
        &self,
        page: &Page,
        watch: &Watch,
        step: &Step,
        deadline: Instant,
        since: Option<Instant>,
    ) -> Result<(), Stop> {
        let now = || self.acted.set(true);
        if matches!(step.action, Action::Js(_) | Action::Navigate(_)) {
            now();
        }
        match &step.action {
            Action::Open(_) => unreachable!("read starts a stage at each open"),
            Action::Pause(pause) => tokio::time::sleep(*pause).await,
            Action::Visible(css) => page::wait_visible(page, Some(watch), css, deadline).await?,
            Action::Js(body) => {
                // A script that never reached the page did not act.
                let value = self.js(page, body).await.map_err(|(stop, reached)| {
                    self.acted.set(reached);
                    stop
                })?;
                if let Some(value) = value {
                    self.line("value", Some(step), value);
                }
            }
            Action::Click(target) => {
                let [x, y]: [f64; 2] =
                    find(page, Some(watch), target, CLICK, deadline, None).await?;
                now();
                page.click(x, y).await?;
            }
            Action::Hover(target) => {
                let [x, y]: [f64; 2] =
                    find(page, Some(watch), target, HOVER, deadline, None).await?;
                now();
                page.hover(x, y).await?;
            }
            Action::Fill(target, text) => {
                // Clearing a field deletes its text in the script that finds it.
                let (empty, fires) = match text.is_empty() {
                    true => ("document.execCommand('delete');", Some(&self.acted)),
                    false => ("", None),
                };
                let script = format!("{SELECT}{empty} return true;");
                let _: bool = find(page, Some(watch), target, &script, deadline, fires).await?;
                now();
                if !text.is_empty() {
                    page.insert_text(text).await?;
                }
            }
            Action::Press(key, on) => {
                if let Some(target) = on {
                    let script = "if (!shown(element)) return null; element.focus(); return true;";
                    let _: bool = find(page, Some(watch), target, script, deadline, None).await?;
                }
                now();
                let combo = Combo::parse(key).ok_or_else(|| anyhow!("{key}: not a key"))?;
                page.press(&combo).await?;
            }
            // The script that finds the element fires the event, so the step acted once it ran.
            Action::Dispatch(event, target) => {
                let event = serde_json::to_string(event).unwrap_or_default();
                let script = format!(
                    "element.dispatchEvent(new Event({event}, {{ bubbles: true, cancelable: true }})); return true;"
                );
                let fires = Some(&self.acted);
                let _: bool = find(page, Some(watch), target, &script, deadline, fires).await?;
            }
            Action::Select(target, option) => {
                let option = serde_json::to_string(option).unwrap_or_default();
                let script = format!("const option = {option};\n{SELECT_OPTION}");
                let fires = Some(&self.acted);
                let error: String =
                    find(page, Some(watch), target, &script, deadline, fires).await?;
                if !error.is_empty() {
                    return Err(Stop::Failed(anyhow!(error)));
                }
            }
            Action::Tick(target, checked) => {
                tick(page, watch, target, *checked, deadline, step.timeout, now).await?
            }
            Action::Swipe(target, [right, down], distance) => {
                let [x, y, width, height, wide, high]: [f64; 6] =
                    find(page, Some(watch), target, SWIPE, deadline, None).await?;
                let length = distance.unwrap_or(0.75 * if *down == 0.0 { width } else { height });
                let [dx, dy] = [right, down].map(|way| way * length / 2.0);
                // The finger stays on the screen.
                let [right, bottom] = [wide, high].map(|side| (side - 1.0).max(0.0));
                let inside = |[x, y]: [f64; 2]| [x.clamp(0.0, right), y.clamp(0.0, bottom)];
                now();
                page.swipe(inside([x - dx, y - dy]), inside([x + dx, y + dy])).await?;
            }
            Action::Drag(from, to) => {
                // A missing target fails the step before the button goes down, so the release
                // does not land on the source as a click.
                // The drop target first, then the source if it is off screen, so that both
                // stay in view while the mouse is down where they fit together.
                // A target the page shows only once the mouse is down need only exist yet.
                let near = "if (shown(element)) point(true);\n  return true;";
                let _: bool = find(page, Some(watch), to, near, deadline, None).await?;
                let start: [f64; 2] =
                    find(page, Some(watch), from, HOVER_IF_NEEDED, deadline, None).await?;
                now();
                let (pressed, screen) = page.mouse_down(start).await?;
                // As Playwright's dragTo, the drop target scrolls into view once the mouse is
                // down, here only when it is off screen or covered. Neither engine starts an HTML
                // drag after the page scrolled under the pressed mouse, so then a short move
                // toward the target starts the drag first; a move that fails lets go where the
                // mouse got to. The target is measured after the press, which may show it. All
                // points from the press on are of the tab's visual viewport: in a frame the
                // target goes where the frame shows it, or as far from the press as in the frame.
                let aim = async {
                    let [reached, x, y, wide, high, scale]: [f64; 6] =
                        find(page, Some(watch), to, AHEAD, deadline, None).await?;
                    // Placing that fails because the frame does not show the point takes the
                    // start move; a frame that left the page or a navigation stops the step here.
                    if reached == 1.0 {
                        match page.place([x, y]).await {
                            Ok(at) => return Ok(Aim::Target(at)),
                            Err(Stop::Failed(error)) if error.is::<FrameGone>() => {
                                return Err(Stop::Failed(error));
                            }
                            Err(Stop::Failed(_)) => {}
                            Err(stop) => return Err(stop),
                        }
                    }
                    let [wide, high, scale] = screen.unwrap_or([wide, high, scale]);
                    // The press may have scrolled the page or frame, so the direction is of the
                    // source where it is now, not where it was before the press. It is looked up
                    // once: a source that is gone has nothing to wait for with the button held.
                    let once = Instant::now();
                    let source = match find(page, Some(watch), from, MIDDLE, once, None).await {
                        Ok(source) => source,
                        Err(Stop::Failed(_)) => start,
                        Err(stop) => return Err(stop),
                    };
                    let Placed(from) = pressed;
                    let to = [from[0] + x - source[0], from[1] + y - source[1]];
                    Ok(Aim::Start(Placed(toward(from, to, [wide, high], scale))))
                };
                let aim = match aim.await {
                    Ok(aim) => aim,
                    Err(stop) => {
                        let _ = page.mouse_up(pressed).await;
                        return Err(stop);
                    }
                };
                let begin = match aim {
                    Aim::Start(begin) => Some(begin),
                    Aim::Target(_) => None,
                };
                let end = async || match aim {
                    Aim::Target(at) => Ok(at),
                    Aim::Start(_) => {
                        let at =
                            find(page, Some(watch), to, HOVER_IF_NEEDED, deadline, None).await?;
                        page.place(at).await
                    }
                };
                page.drag(pressed, begin, end, deadline).await?;
            }
            Action::Pinch(target, scale) => {
                let [x, y, ..]: [f64; 6] =
                    find(page, Some(watch), target, SWIPE, deadline, None).await?;
                now();
                page.pinch([x, y], *scale).await?;
            }
            Action::Upload(target, files) => {
                let script = UPLOAD.replace("FILES", &files.len().to_string());
                let error: String =
                    find(page, Some(watch), target, &script, deadline, None).await?;
                if !error.is_empty() {
                    return Err(Stop::Failed(anyhow!(error)));
                }
                now();
                let input = "(() => { const input = window.kitUpload; \
                             delete window.kitUpload; return input; })()";
                page.upload(input.into(), files.clone()).await?;
            }
            Action::Clipboard(text) => {
                let text = serde_json::to_string(text).unwrap_or_default();
                let script = format!("navigator.clipboard.writeText({text}).then(() => true)");
                let _: bool = page::evaluate_as_user(page, script).await?;
            }
            Action::SaveAuth(path, shown) if self.saves => {
                let saved = save_auth(page, self.steps, &self.plan.load.url).await?;
                let at = self.out.borrow().len();
                self.line("saved", Some(step), format!("saved session to {shown}: {}", saved.line));
                let label = step.label.clone();
                self.saved.borrow_mut().push(Pending { at, label, path: path.clone(), saved });
            }
            Action::SaveAuth(..) => {}
            Action::Cookies => {
                let cookies = list_cookies(page, self.steps, &self.plan.load.url).await?;
                if cookies.is_empty() {
                    self.line("cookie", Some(step), "no cookies".into());
                } else {
                    for cookie in cookies {
                        self.cookie_line(step, cookie);
                    }
                }
            }
            Action::Navigate(offset) => navigate(page, watch, *offset, deadline).await?,
            Action::Viewport(width, height) => {
                let view = View { width: *width, height: *height, ..self.view.get() };
                page.resize(view).await?;
                self.view.set(view);
            }
            Action::ScrollEnd(bottom) => {
                let _: bool = evaluate(page, SCROLL.replace("BOTTOM", &bottom.to_string())).await?;
            }
            Action::ScrollTo(target) => {
                let script = "if (!shown(element)) return null;\n  \
                              element.scrollIntoView({ block: 'center', behavior: 'instant' });\n  \
                              return true;";
                let _: bool = find(page, Some(watch), target, script, deadline, None).await?;
            }
            Action::Shot(name, selector) => {
                // A step's own element may show up a frame after the step before it. The wait
                // is for the element the capture takes: the document's first match.
                if let Some(css) = selector {
                    let quoted = serde_json::to_string(css).unwrap_or_default();
                    let script = format!(
                        "(() => {{\n{SHOWN}\n  const element = document.querySelector({quoted});\n  \
                         const box = element?.getBoundingClientRect();\n  \
                         return !!element && box.width > 0 && box.height > 0 && shown(element);\n}})()"
                    );
                    if !page::poll(page, Some(watch), &script, deadline, |seen: bool| seen).await? {
                        return Err(Stop::Failed(anyhow!("{css} did not become visible")));
                    }
                }
                self.shot(page, name, selector.as_deref(), deadline).await?
            }
            Action::Clock(clock) => self.set_clock(page, step, clock).await?,
            Action::Route(route) => page.route(route.clone()).await?,
            Action::WaitResponse(pattern, status) => loop {
                let wanted = |url: &str, code: u16| {
                    pattern.is_match(url) && status.is_none_or(|status| status == code)
                };
                if watch.responded(since, wanted) {
                    break;
                }
                if Instant::now() >= deadline {
                    let with = status.map(|status| format!(" with status {status}"));
                    let last = watch.last_responses(since, 5).into_iter();
                    let last: Vec<String> = last
                        .map(|(url, code)| format!("{} {code}", output::cut(&url, 100)))
                        .collect();
                    let from = match since {
                        Some(_) => "since the step before started",
                        None => "since the page opened",
                    };
                    let error = match last.is_empty() {
                        true => anyhow!("no response came {from}"),
                        false => anyhow!(
                            "no response{} matched {from}; the last ones: {}",
                            with.unwrap_or_default(),
                            last.join(", ")
                        ),
                    };
                    return Err(Stop::Failed(error));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            },
            Action::Check(check) => {
                let (holds, seen) = match expect(page, watch, check, deadline).await {
                    Err(Stop::Failed(error)) => (false, format!("{error:#}")),
                    result => result?,
                };
                self.checked(step, holds, seen);
            }
        }
        Ok(())
    }

    /// Runs a script as the body of an async function of `kit`: the scheme, width, height and
    /// mobile. Returns what the function returned as JSON, unless it returned undefined; an
    /// error says whether the script reached the page.
    async fn js(&self, page: &Page, body: &str) -> Result<Option<String>, (Stop, bool)> {
        let kit = self.view.get().kit();
        let script = format!(
            "(async (kit) => {{\n{body}\n}})({kit}).then((value) => {{
  if (value === undefined) return null;
  try {{ return JSON.stringify(value) ?? String(value); }} catch {{ return String(value); }}
}})"
        );
        // WebKit lets only a script run as from a user gesture use the clipboard.
        page::evaluate_reached_as(page, script, body.contains("clipboard")).await
    }

    /// Fixes the page's Date at `clock` in the current document and its same-origin frames, and
    /// in the tab's later documents in place of the last clock step's. The new script goes in
    /// before the old one goes out, so no document starts without either; the old one runs
    /// before it, so a removal that fails leaves the new moment in force and is a warning.
    async fn set_clock(
        &self,
        page: &Page,
        step: &Step,
        clock: &page::clock::Clock,
    ) -> Result<(), Stop> {
        let engine = page.engine();
        let id = page.add_script(page::clock::script(Some(clock), engine)).await?;
        let old = self.clock.replace(Some((id, clock.clone())));
        let set: Result<bool, Stop> = evaluate(page, page::clock::now(clock, engine)).await;
        if let Some((old, _)) = old
            && let Err(error) = page.remove_script(&old).await
        {
            let label = &step.label;
            let text =
                format!("{label}: the earlier clock step's script could not be removed: {error:#}");
            self.line("warning", None, text);
        }
        set?;
        Ok(())
    }

    /// Takes a capture the way kit shot does and lists it, followed by its strips.
    async fn shot(
        &self,
        page: &Page,
        name: &str,
        selector: Option<&str>,
        deadline: Instant,
    ) -> Result<(), Stop> {
        let _: bool = evaluate(page, hide_caret()).await?;
        // --steps excludes --all, so there is one capture.
        let selector = selector.or(self.plan.selector.as_deref());
        let mut warnings = Vec::new();
        let shots =
            screenshot(page, self.plan, self.view.get(), selector, deadline, false, &mut warnings)
                .await?;
        let overflow: i64 = evaluate(
            page,
            "document.documentElement.scrollWidth - document.documentElement.clientWidth".into(),
        )
        .await?;
        if overflow > 0 {
            warnings.push(format!("horizontal overflow {overflow}px"));
        }
        let extension = self.plan.format.extension();
        let path = self.dir.join(format!("{name}{}.{extension}", self.suffix));
        self.captures.borrow_mut().push((self.out.borrow().len(), path.clone()));
        // The image work runs on a blocking thread, so the other views' tabs and the browser's
        // events go on meanwhile. It lists the files in `writing`, which it holds until it is
        // done, so a view that `stop` ended during the wait still finds them.
        let (writing, bytes) = (self.plan.writing(), shots.into_iter().next().unwrap().0);
        let mut written = self.writing.clone().lock_owned().await;
        let result = tokio::task::spawn_blocking(move || {
            write_capture(&bytes, warnings, writing, &path, &mut written)
        })
        .await
        .context("writing the capture")
        .map_err(Stop::Failed)?;
        self.written().await;
        result.map_err(Stop::Failed)
    }

    /// Waits for the capture a blocking thread still writes and lists its files in `out`.
    async fn written(&self) {
        let written = std::mem::take(&mut *self.writing.lock().await);
        self.out.borrow_mut().extend(written.into_iter().map(Entry::File));
    }
}

/// What `check` and `uncheck` see of a checkbox or radio: its state, where to click to change
/// it, or why it is not one.
#[derive(Deserialize)]
struct Checkable {
    #[serde(default)]
    checked: bool,
    point: Option<[f64; 2]>,
    error: Option<String>,
}

/// Checks or unchecks a checkbox or radio, with a click only when its state differs, and fails
/// when the click did not change it within `limit`, the step's timeout, or `CHECK_TIMEOUT`
/// from the click: a page may set the state after a request. A click that navigates, as a
/// checkbox whose change submits its form does, is done.
async fn tick(
    page: &Page,
    watch: &Watch,
    target: &Target,
    checked: bool,
    deadline: Instant,
    limit: Option<Duration>,
    acting: impl Fn(),
) -> Result<(), Stop> {
    let script = format!("{TICKED}\n{}", CHECKABLE.replace("WANT", &checked.to_string()));
    let seen: Checkable = find(page, Some(watch), target, &script, deadline, None).await?;
    if let Some(error) = seen.error {
        return Err(Stop::Failed(anyhow!(error)));
    }
    let Some([x, y]) = seen.point else { return Ok(()) };
    acting();
    page.click(x, y).await?;
    // The control CHECKABLE kept, which a new document does not have; it stays until the state
    // is the wanted one or the control left the document. Once it did, the target is found
    // again.
    let script = format!(
        "(() => {{
{TICKED}
  const control = window.kitTicked;
  if (!control) return null;
  const checked = control.isConnected ? ticked(control) : 'replaced';
  if (checked === {checked} || checked === 'replaced') delete window.kitTicked;
  return checked;
}})()"
    );
    let until = Instant::now() + limit.unwrap_or(CHECK_TIMEOUT);
    let mut replaced = false;
    loop {
        if watch.pending().is_some() {
            return Ok(());
        }
        let kept = match replaced {
            true => None,
            false => match evaluate(page, script.clone()).await {
                Ok(serde_json::Value::Bool(after)) => Some(after),
                Ok(serde_json::Value::Null) | Err(Stop::Reloaded(None)) => return Ok(()),
                Ok(_) => None,
                Err(stop) => return Err(stop),
            },
        };
        replaced = kept.is_none();
        // The state, or what the element that replaced the control is instead.
        let after = match kept {
            Some(after) => Ok(after),
            None => {
                let script = format!("{TICKED}\n{}", CHECKABLE.replace("WANT", "null"));
                match find::<Checkable>(page, None, target, &script, until, None).await {
                    Ok(Checkable { error: Some(error), .. }) => Err(error),
                    Ok(after) => Ok(after.checked),
                    Err(Stop::Reloaded(None)) => return Ok(()),
                    Err(stop) => return Err(stop),
                }
            }
        };
        if after == Ok(checked) {
            return Ok(());
        }
        if Instant::now() >= until {
            // Nothing reads the kept control after a failed step.
            let _ = evaluate::<bool>(page, "delete window.kitTicked".into()).await;
            let error = match after {
                Ok(true) => "the click left it checked".into(),
                Ok(false) => "the click left it unchecked".into(),
                Err(error) => error,
            };
            return Err(Stop::Failed(anyhow!(error)));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A session a `save-auth` step gathered: where its line is in `out`, the step's label, the
/// file and what goes in it.
struct Pending {
    at: usize,
    label: String,
    path: PathBuf,
    saved: auth::Saved,
}

/// Whether a view whose lines are `out` and whose failures are `failures` failed: a step or a
/// check did.
fn view_failed(out: &[Entry], failures: &[anyhow::Error]) -> bool {
    let failed = |entry: &Entry| matches!(entry, Entry::Line(line) if line.result == "fail");
    !failures.is_empty() || out.iter().any(failed)
}

/// Writes each pending session, unless `unwritten` says why it must not, in which case the
/// file stays as it was. A session not written, for that reason or a failed write, is a
/// failure of the view, and its line says so. Returns the places of the lines it rewrote.
fn finish_saves(
    saved: Vec<Pending>,
    unwritten: Option<&str>,
    out: &mut [Entry],
    failures: &mut Vec<anyhow::Error>,
) -> Vec<usize> {
    let mut rewritten = Vec::new();
    for Pending { at, label, path, saved } in saved {
        let Some(Entry::Line(line)) = out.get_mut(at) else { continue };
        let why = match unwritten {
            Some(why) => why.to_owned(),
            None => match auth::write(&path, &saved) {
                Ok(()) => continue,
                Err(error) => format!("{error:#}"),
            },
        };
        // A warning line names no step, so the text does.
        line.result = "warning";
        line.text = format!("{label} wrote nothing: {why}");
        failures.push(anyhow!("{label} wrote nothing: {why}"));
        rewritten.push(at);
    }
    rewritten
}

/// Gathers, for `--auth`, the cookies that `--auth` would send the run's session hosts (the pages
/// `steps` opens and the tab's current one, their site family and Domain cookies of their parent
/// domains), and the current document's localStorage, to be written once the view ends well. The
/// page's URL comes from the browser, and no name or value reaches a message.
async fn save_auth(page: &Page, steps: &Steps, target: &str) -> Result<auth::Saved, Stop> {
    let at = page.url().await.and_then(|url| url::Url::parse(&url).ok());
    let at = at.filter(|url| matches!(url.scheme(), "http" | "https"));
    let Some(at) = at else {
        return Err(Stop::Failed(anyhow!("the page is not an http or https page")));
    };
    // The page's own scripts may have replaced JSON or localStorage, so the answer is a string
    // kit parses, and a failure names no value.
    let script = "(() => { try { const items = []; \
                  for (let i = 0; i < localStorage.length; i++) { const name = localStorage.key(i); \
                  items.push([name, localStorage.getItem(name)]); } \
                  return JSON.stringify([location.origin, items]); } catch { return ''; } })()";
    let unread = || Stop::Failed(anyhow!("the page's localStorage could not be read"));
    let read: String = evaluate(page, script.into()).await.map_err(|stop| match stop {
        Stop::Failed(_) => unread(),
        stop => stop,
    })?;
    let read: serde_json::Value = serde_json::from_str(&read).map_err(|_| unread())?;
    let origin = at.origin().ascii_serialization();
    // The items must be the document's that kit named: a navigation while kit read them fails.
    if read[0].as_str() != Some(origin.as_str()) {
        return Err(Stop::Failed(anyhow!("the page navigated while kit read its localStorage")));
    }
    let items = read[1]
        .as_array()
        .ok_or_else(unread)?
        .iter()
        .map(|item| Some((item[0].as_str()?.to_owned(), item[1].as_str()?.to_owned())));
    let items = items.collect::<Option<Vec<_>>>().ok_or_else(unread)?;
    let local = auth::Local { origin, items };
    let opened = steps.urls().chain([target]).filter_map(|url| url::Url::parse(url).ok());
    let mut hosts: Vec<String> =
        opened.chain([at.clone()]).filter_map(|url| url.host_str().map(str::to_owned)).collect();
    hosts.sort();
    hosts.dedup();
    let (cookies, left) = page.context_cookies(&hosts).await.map_err(Stop::Failed)?;
    auth::gather(&cookies, left, Some(&local)).map_err(Stop::Failed)
}

/// Lists cookie names and security flags for the run's browsed hosts and current page host,
/// never reading or returning cookie values.
async fn list_cookies(
    page: &Page,
    steps: &Steps,
    target: &str,
) -> Result<Vec<auth::CookieInfo>, Stop> {
    let current = page
        .url()
        .await
        .and_then(|url| url::Url::parse(&url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    let opened = steps
        .urls()
        .chain([target])
        .filter_map(|url| url::Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    let mut hosts: Vec<String> =
        opened.chain(current).filter_map(|url| url.host_str().map(str::to_owned)).collect();
    hosts.sort();
    hosts.dedup();
    page.cookie_flags(&hosts).await.map_err(Stop::Failed)
}

/// Reloads the page or moves in its history, and waits until the navigation starts, or for a
/// move within the document, until the script `Page::go` returns is true. A document that goes
/// while the script runs is the navigation, which the next turn sees.
pub(crate) async fn navigate(
    page: &Page,
    watch: &Watch,
    offset: i64,
    deadline: Instant,
) -> Result<(), Stop> {
    let arrived = page.go(offset).await?;
    loop {
        if watch.pending().is_some() {
            return Ok(());
        }
        if let Some(script) = &arrived {
            match evaluate::<bool>(page, script.clone()).await {
                Ok(true) => return Ok(()),
                Ok(false) | Err(Stop::Reloaded(None)) => {}
                Err(stop) => return Err(stop),
            }
        }
        if Instant::now() >= deadline {
            return Err(Stop::Failed(anyhow!("the page did not navigate")));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Runs `action` on the target's element, retrying every 100 ms until it returns a value or
/// the deadline passes. With `watch` it stops once a navigation starts, so the step does not
/// act on the next page. `fires` marks an action that fires the step's event: it is set while
/// each run of the action is under way and stays set once one returns a value or is cut short
/// after it reached the page, so that the step never fires the event twice.
async fn find<T: DeserializeOwned>(
    page: &Page,
    watch: Option<&Watch>,
    target: &Target,
    action: &str,
    deadline: Instant,
    fires: Option<&Cell<bool>>,
) -> Result<T, Stop> {
    let (json, shown) = match target {
        Target::Css(css) => (serde_json::json!({ "css": css }), css.clone()),
        Target::Text(text) => (serde_json::json!({ "text": text }), format!("the text {text:?}")),
    };
    // Whether the element exists, and the action's value: null while the element is hidden, or
    // while `why` says what else it waits for.
    let script = format!(
        "(() => {{\n  const target = {json};\n{SHOWN}\n{DEEP}\n{DESCRIBE}\n{DISABLED}\n{FIND}\n  if (!element) return [false, null, unsearched];\n  \
         let why = null;\n{POINT}\n  const value = (() => {{\n  {action}\n}})();\n  return [true, value, why];\n}})()"
    );
    loop {
        if watch.is_some_and(|watch| watch.pending().is_some()) {
            return Err(Stop::Reloaded(None));
        }
        fires.inspect(|acted| acted.set(true));
        let (exists, value, why) =
            page::evaluate_reached::<(bool, Option<T>, Option<String>)>(page, script.clone())
                .await
                .map_err(|(stop, reached)| {
                    // A script that never reached the page fired nothing.
                    fires.inspect(|acted| acted.set(reached));
                    stop
                })?;
        if let Some(value) = value {
            return Ok(value);
        }
        fires.inspect(|acted| acted.set(false));
        if Instant::now() >= deadline {
            let error = if exists {
                let why = why.unwrap_or_else(|| "stayed hidden".into());
                anyhow!("{shown} is there but {why}")
            } else {
                // `why` of a missing element is the note of a selector `deep` could not split.
                let note = why.map(|note| format!(" ({note})")).unwrap_or_default();
                anyhow!("no element with {shown} showed up{note}")
            };
            return Err(Stop::Failed(error));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// How long a check waits for its condition unless its `timeout` says otherwise.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Evaluates a check every 100 ms until it holds or the deadline passes, and returns whether
/// it held and what kit saw the last time. It stops once a navigation starts, as `find` does.
async fn expect(
    page: &Page,
    watch: &Watch,
    check: &Check,
    deadline: Instant,
) -> Result<(bool, String), Stop> {
    let json = match check {
        Check::Visible(css) => serde_json::json!({ "kind": "visible", "css": css }),
        Check::Hidden(css) => serde_json::json!({ "kind": "hidden", "css": css }),
        Check::Text(text, within, exact) => {
            serde_json::json!({ "kind": "text", "text": text, "in": within, "exact": exact })
        }
        Check::Url(pattern) => serde_json::json!({ "kind": "url", "pattern": pattern }),
        Check::Count(css, count) => {
            serde_json::json!({ "kind": "count", "css": css, "count": count })
        }
        Check::Focus(css) => serde_json::json!({ "kind": "focus", "css": css }),
        Check::Attr(css, name, value) => {
            serde_json::json!({ "kind": "attr", "css": css, "name": name, "value": value })
        }
        Check::Value(css, value) => {
            serde_json::json!({ "kind": "value", "css": css, "value": value })
        }
        Check::Clipboard(text, exact) => {
            serde_json::json!({ "kind": "clipboard", "text": text, "exact": exact })
        }
    };
    // Only the clipboard is read through a promise.
    let (wrap, wait) = match check {
        Check::Clipboard(..) => ("async ", "await "),
        _ => ("", ""),
    };
    let script = format!(
        "({wrap}() => {{\n  const check = {json};\n{SHOWN}\n{DEEP}\n{DESCRIBE}\n  const seen = {wait}(() => {{\n{CHECK}\n}})();\n  if (!seen[0] && unsearched) seen[1] += ` (${{unsearched}})`;\n  return seen;\n}})()"
    );
    loop {
        if watch.pending().is_some() {
            return Err(Stop::Reloaded(None));
        }
        let (holds, seen): (bool, String) = match check {
            Check::Clipboard(..) => page::evaluate_as_user(page, script.clone()).await?,
            _ => evaluate(page, script.clone()).await?,
        };
        if holds || Instant::now() >= deadline {
            return Ok((holds, seen));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The body of a check: `[holds, what kit saw]`. Selectors reach into open shadow roots through
/// `deep`, as Playwright's do, and visible is what `wait` waits for.
const CHECK: &str = r#"  // innerText gives a hidden element's whole text and leaves out shadow roots, so a hidden
  // element has none and the visible text of open shadow roots follows the element's own.
  const rendered = (node) =>
    node.getClientRects().length > 0 || getComputedStyle(node).display === 'contents';
  const shadowText = (root) => {
    const parts = [];
    for (const node of [root, ...root.querySelectorAll('*')]) {
      if (!node.shadowRoot || !rendered(node)) continue;
      for (const child of node.shadowRoot.childNodes) {
        if (child.nodeType === Node.TEXT_NODE) parts.push(child.data);
        else if (child instanceof HTMLElement && rendered(child)) parts.push(child.innerText);
      }
      parts.push(shadowText(node.shadowRoot));
    }
    return parts.join(' ');
  };
  const matches = (count) => (count === 1 ? '1 match' : `${count} matches`);
  // Whether `text`, its spaces flat, holds check.text as expect-text compares, and what kit saw.
  const compare = (text, what) => {
    const wanted = flat(check.text);
    if (check.exact) {
      const seen = `"${cut(text, 120)}"`;
      return text === wanted ? [true, seen] : [false, `${what} is ${seen}`];
    }
    const at = text.toLowerCase().indexOf(wanted.toLowerCase());
    if (at < 0) return [false, `${what} is "${cut(text, 120)}"`];
    const from = Math.max(0, at - 20);
    return [true, `"${from ? '…' : ''}${cut(text.slice(from), wanted.length + 40)}"`];
  };
  switch (check.kind) {
    case 'visible': {
      const found = deep(check.css);
      const visible = found.find(shown);
      if (visible) return [true, describe(visible)];
      if (!found.length) return [false, 'no match'];
      return [false, `${matches(found.length)}, ${found.length === 1 ? 'hidden' : 'all hidden'}`];
    }
    case 'hidden': {
      const found = deep(check.css);
      const visible = found.find(shown);
      if (visible) return [false, `visible: ${describe(visible)}`];
      return [true, found.length ? `${matches(found.length)}, hidden` : 'no match'];
    }
    case 'text': {
      const scope = check.in ? deep(check.in)[0] : document.body;
      if (!scope) return [false, `no match for ${check.in}`];
      if (!rendered(scope)) return [false, `${describe(scope)} is hidden`];
      return compare(flat(`${scope.innerText} ${shadowText(scope)}`), 'the text');
    }
    case 'clipboard':
      // An insecure page has no navigator.clipboard, and the throw fails the check.
      return (async () => navigator.clipboard.readText())().then(
        (text) => compare(flat(text), 'the clipboard'),
        (error) => [false, `the clipboard cannot be read: ${error.message}`],
      );
    case 'url':
      return [new RegExp(check.pattern).test(location.href), location.href];
    case 'count': {
      const count = deep(check.css).length;
      return [count === check.count, matches(count)];
    }
    case 'focus': {
      // The focused element of the document, of an open shadow root, then of a frame's document.
      const chain = [];
      let node = document.activeElement;
      while (node) {
        chain.push(node);
        let frame = null;
        try {
          frame = node.contentDocument;
        } catch {}
        node = node.shadowRoot?.activeElement ?? frame?.activeElement ?? null;
      }
      const focused = chain[chain.length - 1];
      if (!focused || focused === document.body) return [false, 'nothing is focused'];
      return [chain.some((node) => node.matches(check.css)), describe(focused)];
    }
    case 'attr':
    case 'value': {
      const element = deep(check.css)[0];
      if (!element) return [false, 'no match'];
      if (check.kind === 'value') {
        if (!('value' in element)) return [false, `${describe(element)} has no value`];
        const value = String(element.value);
        return [value === check.value, `value "${cut(value, 120)}"`];
      }
      if (!element.hasAttribute(check.name)) return [false, `no ${check.name} on ${describe(element)}`];
      const value = element.getAttribute(check.name);
      const holds = check.value === null || value === check.value;
      return [holds, `${check.name}="${cut(value, 120)}"`];
    }
  }"#;

/// `flat`, `cut` and `describe(node)`: an element in messages, `button.inner "Save" in the
/// shadow root of x-form`.
const DESCRIBE: &str = r#"  const flat = (text) => (text || '').replace(/\s+/g, ' ').trim();
  const cut = (text, length) => (text.length > length ? text.slice(0, length) + '…' : text);
  const describe = (node) => {
    const classes = [...node.classList].slice(0, 2).map((name) => '.' + name).join('');
    const text = cut(flat(node.innerText ?? node.textContent), 40);
    const root = node.getRootNode();
    const host = root instanceof ShadowRoot ? ` in the shadow root of ${describe(root.host)}` : '';
    const frame = node.ownerDocument !== document ? ' in a frame' : '';
    const id = node.id ? '#' + node.id : '';
    return `${node.tagName.toLowerCase()}${id}${classes}${text ? ` "${text}"` : ''}${host}${frame}`;
  };"#;

/// Finds `element` for `target`: the first match of a selector, or the innermost visible
/// element whose text contains the string, ignoring case and runs of spaces. Both look into
/// open shadow roots through `deep`.
const FIND: &str = "  let element = null;
  if (target.css) {
    element = deep(target.css)[0] ?? null;
  } else {
    const text = target.text.toLowerCase();
    const has = (node) =>
      (node.innerText || '').replace(/\\s+/g, ' ').toLowerCase().includes(text);
    const all = deep('body *').filter((node) => shown(node) && has(node));
    // Innermost in the composed tree, so a shadow root's element beats its host's ancestors.
    const holds = (outer, node) => {
      for (let at = up(node); at; at = up(at)) if (at === outer) return true;
      return false;
    };
    element = all.find((node) => !all.some((other) => holds(node, other))) || null;
  }";

/// `disabled(element)`, whether a click on an element meets a disabled control, as Playwright's
/// `enabled` state: the element, or the button, checkbox or radio it sits in (a shadow root's
/// host counts as a parent), is `:disabled`, or one of them is a native control or has a role
/// of Playwright's `kAriaDisabledRoles` and `aria-disabled=true` is on the element or an
/// ancestor, where a nearer `aria-disabled=false` ends the search.
const DISABLED: &str = "  const disabled = (element) => {
    let control = element;
    if (!element.matches('input, textarea, select')) {
      for (let at = element; at; at = up(at)) {
        if (at.matches('button, [role=button], [role=checkbox], [role=radio]')) {
          control = at;
          break;
        }
      }
    }
    if (element.matches(':disabled') || control.matches(':disabled')) return true;
    const roles = 'application button composite gridcell group input link menuitem scrollbar ' +
      'separator tab checkbox columnheader combobox grid listbox menu menubar menuitemcheckbox ' +
      'menuitemradio option radio radiogroup row rowheader searchbox select slider spinbutton ' +
      'switch tablist textbox toolbar tree treegrid treeitem';
    const interactive = ['button, input, select, textarea, option, optgroup, a[href]',
      ...roles.split(' ').map((role) => `[role=${role}]`)].join(', ');
    if (!element.matches(interactive) && !control.matches(interactive)) return false;
    for (let at = element; at; at = up(at)) {
      const value = at.getAttribute('aria-disabled');
      if (value === 'true' || value === 'false') return value === 'true';
    }
    return false;
  };";

/// The middle of a visible and enabled element, scrolled to the middle of the viewport, for a
/// mouse click. Waits, as Playwright does, while another element covers that point or it is off
/// the screen, and while `disabled(element)`.
const CLICK: &str = "if (!shown(element)) return null;
  if (disabled(element)) {
    why = 'stayed disabled';
    return null;
  }
  return point();";

/// The middle of a visible element for the mouse to move to, as `CLICK` without the wait for an
/// enabled element.
const HOVER: &str = "if (!shown(element)) return null;
  return point();";

/// `HOVER` that scrolls only when the middle of the element is off screen or covered, and then
/// as little as it can; in a frame it centres as `HOVER` does. A drag thereby keeps its source
/// and drop target on screen together when they fit, since Chromium starts no drag after the
/// page scrolled under the pressed mouse.
const HOVER_IF_NEEDED: &str = "if (!shown(element)) return null;
  return point(true);";

/// Where a drag goes after the press without scrolling: 1 and the point `point(true)` gives
/// when it would not scroll, the element's middle reachable in its document's viewport, which
/// in a frame still has to show at the top. Otherwise 0, where its middle is now, on screen or
/// off it, or the middle of the screen for an element not shown or with no box yet. Then the
/// visual viewport's width, height and scale; points in its CSS pixels as `point()` gives them.
const AHEAD: &str = "const view = visualViewport;
  const at = shown(element) && reach();
  if (at) return [1, ...at, view.width, view.height, view.scale];
  const box = element.getBoundingClientRect();
  const [x, y] = box.width === 0 && box.height === 0
    ? [view.width / 2, view.height / 2]
    : [box.x + box.width / 2 - view.offsetLeft, box.y + box.height / 2 - view.offsetTop];
  return [0, x, y, view.width, view.height, view.scale];";

/// Where `point()` aims at an element now, scrolled or not and covered or not, in the CSS pixels
/// of the visual viewport as `AHEAD` gives a target that would scroll: the middle of the first
/// box with an area, else of the bounding box, as `reach()` takes it. Null for an element with no
/// box at all.
const MIDDLE: &str = "const view = visualViewport;
  const boxes = [...element.getClientRects()].filter((box) => box.width > 0 && box.height > 0);
  const box = boxes[0] ?? element.getBoundingClientRect();
  if (box.width === 0 && box.height === 0) return null;
  return [box.x + box.width / 2 - view.offsetLeft, box.y + box.height / 2 - view.offsetTop];";

/// How far the move that starts a drag goes on its longer axis, in CSS pixels and at least in
/// pixels of the screen: past the 40 WebKit wants on one axis to drag a link, counted on the
/// screen at a page's zoom, and the few it and Chromium want for other sources.
const DRAG_START: f64 = 48.0;

/// The point `DRAG_START` from `from` on the longer axis toward `to`, inside a viewport `wide`
/// by `high` in CSS pixels at `scale`, the page's zoom; a zoom below 1 lengthens the move to
/// `DRAG_START` pixels of the screen. When the screen's edge cuts that short, or `to` is
/// `from`, the move goes toward the middle of the screen, else straight down, up, right or
/// left, the first with the room.
fn toward(from: [f64; 2], to: [f64; 2], [wide, high]: [f64; 2], scale: f64) -> [f64; 2] {
    let length = DRAG_START / scale.clamp(0.05, 1.0);
    let inside = |[x, y]: [f64; 2]| {
        [x.clamp(0.0, (wide - 1.0).max(0.0)), y.clamp(0.0, (high - 1.0).max(0.0))]
    };
    let step = |[x, y]: [f64; 2]| {
        let [dx, dy] = [x - from[0], y - from[1]];
        let longer = dx.abs().max(dy.abs());
        if longer == 0.0 {
            return from;
        }
        inside([from[0] + dx / longer * length, from[1] + dy / longer * length])
    };
    let far = |at: &[f64; 2]| (at[0] - from[0]).abs().max((at[1] - from[1]).abs()) >= length - 1.0;
    let [x, y] = from;
    let ways =
        [to, [wide / 2.0, high / 2.0], [x, y + 1.0], [x, y - 1.0], [x + 1.0, y], [x - 1.0, y]];
    ways.into_iter().map(step).find(far).unwrap_or_else(|| step(to))
}

/// The middle of a visible element for a finger, as `HOVER` finds it, and the element's and the
/// visual viewport's width and height, all in CSS pixels of the visual viewport: touch events
/// take its CSS pixels at any zoom.
const SWIPE: &str = "if (!shown(element)) return null;
  const at = point();
  const box = element.getBoundingClientRect();
  const view = visualViewport;
  return at && [...at, box.width, box.height, view.width, view.height];";

/// Keeps a file input, shown or not, as `kitUpload` for its files once it is enabled; the
/// value is an error or empty. FILES is the number of files.
const UPLOAD: &str = "if (!(element instanceof HTMLInputElement) || element.type !== 'file') {
    return `${describe(element)} is not a file input`;
  }
  if (FILES > 1 && !element.multiple) return `${describe(element)} takes one file, not FILES`;
  if (element.matches(':disabled')) {
    why = 'stayed disabled';
    return null;
  }
  window.kitUpload = element;
  return '';";

/// `point()`: where a click on `element` lands, in CSS pixels of the visual viewport, which
/// mouse and touch input take at any zoom (a pinch, or a mobile page without a viewport meta
/// at its zoomed-out scale), or null with `why`.
const POINT: &str = "  const point = (needed = false) => {
    // `needed` scrolls as little as it can: not at all when the middle is already reachable,
    // then to the nearest edge, and only then to the middle as without it. A frame's own
    // viewport does not show whether the frame is on screen, so a frame always centres.
    if (needed && window === window.top) {
      const at = reach();
      if (at) return at;
      element.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
      const near = reach();
      if (near) return near;
    }
    element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    return reach();
  };
  const reach = () => {
    // The first box with an area, as Playwright clicks the first quad: the middle of the
    // bounding box of a link that wraps can fall between its lines.
    const boxes = [...element.getClientRects()].filter((box) => box.width > 0 && box.height > 0);
    const box = boxes[0] ?? element.getBoundingClientRect();
    const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
    const view = visualViewport;
    const [left, top] = [x - view.offsetLeft, y - view.offsetTop];
    const root = element.getRootNode();
    const inside = left >= 0 && top >= 0 && left < view.width && top < view.height;
    const hit = inside && (root.elementFromPoint ? root : document).elementFromPoint(x, y);
    if (!hit) {
      why = 'stayed outside the viewport';
      return null;
    }
    if (!element.contains(hit)) {
      why = `stayed covered by ${describe(hit)}`;
      return null;
    }
    return [left, top];
  };";

/// Picks the option whose value or label is `option` in a visible select, as Playwright's
/// selectOption does: it waits while the select is disabled or the option is missing or
/// disabled, and the select gets input and change events. The value is an error or empty.
const SELECT_OPTION: &str = "if (!shown(element)) return null;
  if (!(element instanceof HTMLSelectElement)) return `${element.tagName.toLowerCase()} is not a select`;
  if (element.matches(':disabled')) {
    why = 'stayed disabled';
    return null;
  }
  const flat = (text) => text.replace(/\\s+/g, ' ').trim();
  const options = [...element.options];
  const chosen =
    options.find((item) => item.value === option) ??
    options.find((item) => flat(item.label) === flat(option));
  if (!chosen) {
    const labels = options.slice(0, 10).map((item) => JSON.stringify(flat(item.label)));
    why = `has no option ${JSON.stringify(option)}: the options are ${labels.join(', ')}`;
    return null;
  }
  if (chosen.matches(':disabled')) {
    why = `has the option ${JSON.stringify(option)} disabled`;
    return null;
  }
  for (const item of options) item.selected = item === chosen;
  element.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  element.dispatchEvent(new Event('change', { bubbles: true }));
  return '';";

/// `checkbox(control)`, whether an element is a checkbox or radio input, and `ticked(control)`,
/// whether it is checked: an input's state, or `aria-checked` of an element with a role.
const TICKED: &str = "  const checkbox = (control) =>
    control instanceof HTMLInputElement && ['checkbox', 'radio'].includes(control.type);
  const ticked = (control) =>
    checkbox(control) ? control.checked : control.getAttribute('aria-checked') === 'true';";

/// A checkbox or radio, an input or an element with its role, or a label of such an input: its
/// state and, when WANT differs from it, the middle of the element, scrolled into view, to
/// click once the control is enabled. WANT null only reads. It goes after `TICKED`.
const CHECKABLE: &str = "const want = WANT;
  if (want !== null && !shown(element)) return null;
  const control = element instanceof HTMLLabelElement && element.control ? element.control : element;
  const role = control.getAttribute('role');
  if (!checkbox(control) && !['checkbox', 'radio', 'switch', 'menuitemcheckbox', 'menuitemradio'].includes(role)) {
    return { error: `${control.tagName.toLowerCase()} is not a checkbox or radio` };
  }
  const checked = ticked(control);
  if (want === null || checked === want) return { checked };
  if (!want && (control.type === 'radio' || role === 'radio' || role === 'menuitemradio')) {
    return { error: 'a radio unchecks only when another one of its group is checked' };
  }
  if (disabled(control)) {
    why = 'stayed disabled';
    return null;
  }
  const at = point();
  if (at) window.kitTicked = control;
  return at && { checked, point: at };";

/// Focuses a visible field and selects its text, which the typed text then replaces.
const SELECT: &str = "if (!shown(element)) return null;
  element.focus();
  if (typeof element.select === 'function') {
    element.select();
  } else {
    const range = document.createRange();
    range.selectNodeContents(element);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
  }";

/// Scrolls the page and every element that scrolls vertically to the bottom or the top, at
/// once even where CSS asks for smooth scrolling.
const SCROLL: &str = "(() => {
  const page = document.scrollingElement || document.documentElement;
  const scrolls = (node) =>
    node.scrollHeight > node.clientHeight && /auto|scroll/.test(getComputedStyle(node).overflowY);
  for (const node of [page, ...[...document.querySelectorAll('body *')].filter(scrolls)]) {
    node.scrollTo({ top: BOTTOM ? node.scrollHeight : 0, behavior: 'instant' });
  }
  return true;
})()";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_view_leaves_the_saved_session_file_as_it_was() {
        let dir = std::env::temp_dir().join(format!("kit-save-view-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        std::fs::write(&path, "old").unwrap();
        let local =
            auth::Local { origin: "https://a.test".into(), items: vec![("k".into(), "v".into())] };
        let saved = auth::gather(&[], 0, Some(&local)).unwrap();
        let line = |result| Line {
            result,
            view: None,
            step: Some(1),
            action: None,
            text: String::new(),
            cookie: None,
        };
        let mut out = vec![Entry::Line(line("saved")), Entry::Line(line("fail"))];
        let failed = view_failed(&out, &[]);
        let label = "step 1".to_owned();
        finish_saves(
            vec![Pending { at: 0, label, path: path.clone(), saved }],
            failed.then_some("the view failed"),
            &mut out,
            &mut Vec::new(),
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(matches!(&out[0], Entry::Line(line) if line.result == "warning"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_timeout_too_long_for_the_stages_is_a_usage_error() {
        // The clock holds this timeout once, not twice.
        let timeout = Duration::from_secs(u64::MAX / 4);
        let stage = || Stage { label: String::new(), url: String::new(), steps: Vec::new() };
        let stages = vec![stage(), stage()];
        let selectors = Vec::new();
        let (leading, routes) = (Vec::new(), Vec::new());
        let (shoots, clipboard, serial) = (false, false, false);
        let steps = Steps {
            on_open: None,
            clock: None,
            leading,
            routes,
            stages,
            shoots,
            clipboard,
            serial,
            saves_auth: false,
            selectors,
        };
        let error = steps.view_deadline(timeout).unwrap_err();
        assert!(output::is_usage(&error));
    }

    #[test]
    fn a_last_empty_step_is_ignored_and_one_between_steps_is_refused() {
        let read_text = |text: &str| {
            let (path, flag, saves) = (PathBuf::from("a.toml"), String::new(), Default::default());
            let source = Source { path, flag, text: text.into(), saves };
            read(&source, "http://localhost/", false, false)
        };
        let steps = read_text("[[steps]]\nwait = 10\n[[steps]]\n[[steps]]\n").unwrap();
        assert_eq!(steps.stages.iter().map(|stage| stage.steps.len()).sum::<usize>(), 1);
        let error = read_text("[[steps]]\n[[steps]]\nwait = 10\n").err().unwrap();
        assert!(output::is_usage(&error));
        assert!(format!("{error:#}").contains("a.toml: step 1 is empty"), "{error:#}");
    }

    #[test]
    fn cookies_step_parses_true_only_and_rejects_timeout() {
        let read_text = |text: &str| {
            let (path, flag, saves) = (PathBuf::from("c.toml"), String::new(), Default::default());
            let source = Source { path, flag, text: text.into(), saves };
            read(&source, "http://localhost/", false, false)
        };
        let steps = read_text("[[steps]]\ncookies = true\n").unwrap();
        assert!(!steps.shoots && !steps.saves_auth);
        assert_eq!(steps.stages[0].steps.len(), 1);
        assert!(matches!(steps.stages[0].steps[0].action, Action::Cookies));

        let err = read_text("[[steps]]\ncookies = false\n").err().unwrap();
        assert!(output::is_usage(&err));
        let err = read_text("[[steps]]\ncookies = true\ntimeout = 1000\n").err().unwrap();
        assert!(output::is_usage(&err));
    }

    #[test]
    fn fatal_error_warns_about_another_views_already_printed_lines() {
        let dir = std::env::temp_dir().join(format!("kit-steps-fatal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("late.png");
        std::fs::write(&file, b"png").unwrap();

        let reports = vec![
            Some(Report {
                lines: Vec::new(),
                errors: Vec::new(),
                captures: Vec::new(),
                printed: 2,
            }),
            None,
            Some(Report {
                lines: Vec::new(),
                errors: Vec::new(),
                captures: vec![file.clone()],
                printed: 3,
            }),
        ];
        let labels = ["390px", "768px", "1440px"];
        // View 1 had a fatal error: view 0 stays kept, view 2 is discarded and warned.
        let warnings = discard_after_fatal(&reports, 1, true, |index| labels[index].to_owned());
        assert!(!file.exists(), "discarded view's capture is deleted");
        assert_eq!(
            warnings,
            ["warning 1440px: the run failed, so the 3 lines above from it do not count"]
        );

        // When live output is off, nothing was printed, so no warning is emitted.
        let warnings = discard_after_fatal(&reports, 1, false, |index| labels[index].to_owned());
        assert!(warnings.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
