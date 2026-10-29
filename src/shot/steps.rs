//! `kit shot --steps FILE`: a scenario of opens, waits, scripts, clicks and typing with named
//! captures, run in one tab per width and color scheme.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::input::InsertTextParams;
use chromiumoxide::layout::Point;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{HIDE_CARET, Plan, screenshot, write_capture};
use crate::browser::{Browser, View};
use crate::output::{FileResult, file_line, print_json, short, usage};
use crate::page::{self, Load, Stop, evaluate};

/// A steps file as written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct File {
    /// A script that runs after every open, once the page is ready.
    on_open: Option<String>,
    steps: Vec<Fields>,
}

/// One step as written: one action, with `text` for `fill` and `on` for `press` and `dispatch`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Fields {
    open: Option<String>,
    wait: Option<Wait>,
    js: Option<String>,
    click: Option<String>,
    click_text: Option<String>,
    fill: Option<String>,
    text: Option<String>,
    press: Option<String>,
    dispatch: Option<String>,
    on: Option<String>,
    scroll: Option<String>,
    shot: Option<String>,
    expect_visible: Option<String>,
    expect_hidden: Option<String>,
    expect_text: Option<String>,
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
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(untagged, expecting = "milliseconds or a CSS selector")]
enum Wait {
    Millis(u64),
    Visible(String),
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
    Fill(Target, String),
    Press(String, Option<Target>),
    Dispatch(String, Target),
    /// To the bottom with `true`, to the top with `false`.
    ScrollEnd(bool),
    ScrollTo(Target),
    Shot(String),
    Check(Check),
}

/// A check: it waits until its condition holds, then prints OK or FAIL with what kit saw.
enum Check {
    Visible(String),
    Hidden(String),
    /// The text, in lower case with runs of spaces as one, and the element it is looked for in.
    Text(String, Option<String>),
    /// A regular expression of the URL resolved against the target, or of its glob.
    Url(String),
    Count(String, usize),
    Focus(String),
    Attr(String, String, Option<String>),
    Value(String, String),
}

/// A step of a stage: its label for messages, its number, its key and value, and how long it
/// waits at most.
struct Step {
    label: String,
    number: usize,
    shown: String,
    action: Action,
    timeout: Option<Duration>,
}

/// The steps from one open to the next and the URL they start from.
struct Stage {
    label: String,
    url: String,
    steps: Vec<Step>,
}

pub struct Steps {
    on_open: Option<String>,
    stages: Vec<Stage>,
    /// Whether a step takes a capture, so the run needs an output directory.
    pub shoots: bool,
}

/// Reads a steps file. Every mistake in it exits 2 and names the step. `slice` says that each
/// capture of the one view also writes strips named `-part1`, `-part2`…
pub fn read(path: &Path, target: &str, slice: bool) -> Result<Steps> {
    let file_name = path.display();
    let text = std::fs::read_to_string(path)
        .map_err(|error| usage(format!("--steps {file_name}: {error}")))?;
    let file: File =
        toml::from_str(&text).map_err(|error| usage(format!("{file_name}: {error}")))?;
    let base = url::Url::parse(target).map_err(|error| usage(format!("{target}: {error}")))?;
    let first = Stage { label: "the target".into(), url: target.into(), steps: Vec::new() };
    let mut stages = vec![first];
    // Names in lower case, since the Mac's file system ignores case, and their steps.
    let mut names: Vec<(String, usize)> = Vec::new();
    for (index, fields) in file.steps.into_iter().enumerate() {
        let number = index + 1;
        let fail = |message: String| usage(format!("{file_name}: step {number}: {message}"));
        let timeout = fields.timeout.map(Duration::from_millis);
        let (key, value, action) = parse(fields).map_err(fail)?;
        let shown = format!("{key}{value}");
        let label = format!("step {number} ({shown})");
        let step =
            |action| Step { label: label.clone(), number, shown: shown.clone(), action, timeout };
        match action {
            Action::Open(_) | Action::Pause(_) | Action::Js(_) | Action::Shot(_)
                if timeout.is_some() =>
            {
                return Err(fail(format!(
                    "timeout goes with checks and steps that wait for an element, not {key}"
                )));
            }
            Action::ScrollEnd(_) if timeout.is_some() => {
                return Err(fail("timeout goes with checks and steps that wait for an element, not scroll to the top or bottom".into()));
            }
            Action::Open(url) => {
                let url = base.join(&url).map_err(|error| fail(format!("open {url}: {error}")))?;
                stages.push(Stage { label, url: url.into(), steps: Vec::new() });
            }
            Action::Shot(name) => {
                if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
                    return Err(fail(format!("shot {name:?}: not a file name")));
                }
                let key = name.to_lowercase();
                // With --slice the capture `a-part1` and the first strip of `a` share a file.
                let strip_of = |strip: &str, base: &str| {
                    slice
                        && strip
                            .strip_prefix(base)
                            .and_then(|rest| rest.strip_prefix("-part"))
                            .is_some_and(|index| {
                                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
                            })
                };
                let taken = names.iter().find(|(other, _)| {
                    *other == key || strip_of(&key, other) || strip_of(other, &key)
                });
                if let Some((_, taken)) = taken {
                    return Err(fail(format!("shot {name:?}: step {taken} writes the same file")));
                }
                names.push((key, number));
                stages.last_mut().unwrap().steps.push(step(Action::Shot(name)));
            }
            // A glob that starts with * or names a scheme matches whole URLs as it is.
            Action::Check(Check::Url(url)) => {
                let glob = url.contains('*');
                let url = if glob && (url.starts_with('*') || url.contains("://")) {
                    url
                } else {
                    let joined = base.join(&url);
                    joined.map_err(|error| fail(format!("expect-url {url}: {error}")))?.into()
                };
                let pattern = url_glob(&url);
                stages.last_mut().unwrap().steps.push(step(Action::Check(Check::Url(pattern))));
            }
            action => stages.last_mut().unwrap().steps.push(step(action)),
        }
    }
    // A file that opens its first page itself needs no load of the target.
    if stages.len() > 1 && stages[0].steps.is_empty() {
        stages.remove(0);
    }
    Ok(Steps { on_open: file.on_open, stages, shoots: !names.is_empty() })
}

/// A URL glob as a regular expression for the page: `**/` is any number of path segments,
/// `**` anything and `*` anything but a slash. A URL without a star matches only itself.
fn url_glob(glob: &str) -> String {
    let mut pattern = String::from("^");
    let mut rest = glob;
    while let Some(char) = rest.chars().next() {
        let (piece, taken) = if rest.starts_with("**/") {
            ("(?:.*/)?".to_owned(), 3)
        } else if rest.starts_with("**") {
            (".*".to_owned(), 2)
        } else if char == '*' {
            ("[^/]*".to_owned(), 1)
        } else if "\\^$.|?+()[]{}".contains(char) {
            (format!("\\{char}"), 1)
        } else {
            (char.to_string(), char.len_utf8())
        };
        pattern.push_str(&piece);
        rest = &rest[taken..];
    }
    pattern.push('$');
    pattern
}

/// The step's key, its value for messages and its action.
fn parse(fields: Fields) -> Result<(&'static str, String, Action), String> {
    let Fields {
        open,
        wait,
        js,
        click,
        click_text,
        fill,
        text,
        press,
        dispatch,
        on,
        scroll,
        shot,
        expect_visible,
        expect_hidden,
        expect_text,
        within,
        expect_url,
        expect_count,
        count,
        expect_focus,
        expect_attr,
        attr,
        expect_value,
        value,
        timeout: _,
    } = fields;
    let pairs = [
        (within.is_some(), expect_text.is_some(), "in goes with expect-text"),
        (count.is_some(), expect_count.is_some(), "count goes with expect-count"),
        (attr.is_some(), expect_attr.is_some(), "attr goes with expect-attr"),
        (expect_count.is_some(), count.is_some(), "expect-count needs count = N"),
        (expect_attr.is_some(), attr.is_some(), "expect-attr needs attr = NAME"),
        (expect_value.is_some(), value.is_some(), "expect-value needs value = TEXT"),
        (
            value.is_some(),
            expect_attr.is_some() || expect_value.is_some(),
            "value goes with expect-attr and expect-value",
        ),
    ];
    if let Some((.., message)) = pairs.iter().find(|(given, needed, _)| *given && !*needed) {
        return Err((*message).into());
    }
    if text.is_some() != fill.is_some() {
        return Err(if text.is_some() { "text goes with fill" } else { "fill needs text" }.into());
    }
    if on.is_some() && press.is_none() && dispatch.is_none() {
        return Err("on goes with press and dispatch".into());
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
    if let Some(css) = fill {
        let text = text.unwrap_or_default();
        actions.push(("fill", quoted(&css), Action::Fill(Target::Css(css), text)));
    }
    if let Some(key) = press {
        if chromiumoxide::keys::get_key_definition(&key).is_none() {
            return Err(format!("press {key:?}: not a key name such as Enter, Tab or ArrowDown"));
        }
        let on = on.clone().map(Target::Css);
        actions.push(("press", quoted(&key), Action::Press(key, on)));
    }
    if let Some(event) = dispatch {
        let css = on.ok_or("dispatch needs on, the selector of the element")?;
        actions.push(("dispatch", quoted(&event), Action::Dispatch(event, Target::Css(css))));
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
        actions.push(("shot", quoted(&name), Action::Shot(name)));
    }
    let mut check = |key, value: String, check| actions.push((key, value, Action::Check(check)));
    if let Some(css) = expect_visible {
        check("expect-visible", quoted(&css), Check::Visible(css));
    }
    if let Some(css) = expect_hidden {
        check("expect-hidden", quoted(&css), Check::Hidden(css));
    }
    if let Some(text) = expect_text {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Err("expect-text is blank, and every text contains it".into());
        }
        let shown = match &within {
            Some(css) => format!("{} in {css:?}", quoted(&text)),
            None => quoted(&text),
        };
        check("expect-text", shown, Check::Text(text.to_lowercase(), within));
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
        0 => Err("no action: use open, wait, js, click, click-text, fill, press, dispatch, \
                  scroll, shot or an expect- check"
            .into()),
        _ => {
            let keys: Vec<&str> = actions.iter().map(|(key, ..)| *key).collect();
            Err(format!("one action per step, not {}", keys.join(" and ")))
        }
    }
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
    /// `ok`, `fail`, `value` or `warning`.
    result: &'static str,
    view: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<usize>,
    /// The step's key and value, such as `expect-visible ".modal"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<String>,
    text: String,
}

impl Line {
    fn text(&self) -> String {
        let text = short(&self.text);
        let step = match (self.step, &self.action) {
            (Some(number), Some(action)) => format!(" step {number} ({action})"),
            _ => String::new(),
        };
        match self.result {
            "ok" => format!("OK {}{step}: {text}", self.view),
            "fail" => format!("FAIL {}{step}: {text}", self.view),
            "warning" => format!("warning {}: {text}", self.view),
            _ => format!("{}{step}: {text}", self.view),
        }
    }
}

/// Prints the captures, checks, values and warnings in the order of the run, then the count of
/// checks, and fails when a step or a check failed.
pub fn print(json: bool, entries: &[Entry], failure: Option<anyhow::Error>) -> Result<()> {
    let checks = |result| {
        let lines = entries.iter().filter_map(|entry| match entry {
            Entry::Line(line) => Some(line.result),
            Entry::File(_) => None,
        });
        lines.filter(|line| *line == result).count()
    };
    let (ok, failed) = (checks("ok"), checks("fail"));
    if json {
        print_json(&entries)?;
    } else {
        for entry in entries {
            match entry {
                Entry::File(file) => println!("{}", file_line(file)),
                Entry::Line(line) => println!("{}", line.text()),
            }
        }
        if ok + failed > 0 {
            println!("{ok} OK, {failed} FAIL");
        }
    }
    let checks = (failed > 0).then(|| format!("{failed} of {} checks failed", ok + failed));
    match (failure, checks) {
        (None, None) => Ok(()),
        (None, Some(checks)) => Err(anyhow!(checks)),
        (Some(failure), None) => Err(failure),
        (Some(failure), Some(checks)) => Err(anyhow!("{failure:#}\n{checks}")),
    }
}

/// What the steps of one view need.
struct Run<'a> {
    plan: &'a Plan,
    steps: &'a Steps,
    view: View,
    /// The view in messages: `390px` or `390px dark`.
    name: String,
    dir: &'a Path,
    /// `-WIDTH` with several widths and `-light` or `-dark` with several schemes.
    suffix: String,
    out: &'a RefCell<Vec<Entry>>,
}

/// Runs the steps once per view and lists the captures, checks and values. A failed step stops
/// its stage, from one open to the next, and the other stages and views go on; a failed check
/// stops nothing.
pub async fn run(
    browser: &Browser,
    plan: &Plan,
    steps: &Steps,
) -> (Vec<Entry>, Option<anyhow::Error>) {
    let widths: HashSet<u32> = plan.views.iter().map(|view| view.width).collect();
    let schemes: HashSet<bool> = plan.views.iter().map(|view| view.dark).collect();
    // Without a file name in --out every path is in the output directory.
    let dir = plan.paths.first().and_then(|path| path.parent()).unwrap_or(Path::new("."));
    let out = RefCell::new(Vec::new());
    let mut failures = Vec::new();
    for &view in &plan.views {
        let mut suffix = String::new();
        if widths.len() > 1 {
            suffix.push_str(&format!("-{}", view.width));
        }
        if schemes.len() > 1 {
            suffix.push_str(if view.dark { "-dark" } else { "-light" });
        }
        let name = format!("{}px{}", view.width, if view.dark { " dark" } else { "" });
        let run = Run { plan, steps, view, name: name.clone(), dir, suffix, out: &out };
        let errors = run_view(browser, &run).await;
        failures.extend(errors.iter().map(|error| format!("{name}, {error:#}")));
    }
    let failure = match failures.len() {
        0 => None,
        1 => Some(anyhow!(failures.remove(0))),
        count => Some(anyhow!("{count} failures:\n{}", failures.join("\n"))),
    };
    (out.into_inner(), failure)
}

/// Runs every stage in one tab and returns the failed steps, followed by the reload or other
/// error that stopped the view; the page's errors and the load's warnings follow its lines,
/// once each. A reload starts the view over in a fresh tab, which takes the place of the lines
/// and failures already listed and deletes the captures' files.
async fn run_view(browser: &Browser, run: &Run<'_>) -> Vec<anyhow::Error> {
    let start = run.out.borrow().len();
    let timeout = run.plan.load.timeout;
    let deadline = Instant::now() + timeout * run.steps.stages.len() as u32;
    let failures = RefCell::new(Vec::new());
    let notes = RefCell::new(Vec::new());
    let scripts = &run.plan.load.init_scripts;
    let result = page::retry(browser, run.view, scripts, deadline, async |tab| {
        forget(run.out, start);
        failures.borrow_mut().clear();
        notes.borrow_mut().clear();
        for stage in &run.steps.stages {
            let load = Load {
                url: stage.url.clone(),
                wait_for: run.plan.load.wait_for.clone(),
                settle: run.plan.load.settle,
                timeout,
                init_scripts: run.plan.load.init_scripts.clone(),
            };
            let first = run.out.borrow().len();
            let work = async |page: &Page| run.stage(page, stage).await;
            match page::open(tab, &load, Instant::now() + timeout, &work).await {
                Ok(visit) => {
                    notes.borrow_mut().extend(visit.warnings.into_iter().chain(visit.errors));
                    failures.borrow_mut().extend(visit.value.err());
                }
                Err(Stop::Failed(error)) => {
                    failures.borrow_mut().push(error.context(stage.label.clone()))
                }
                // The stage's captures after the change show another document.
                Err(Stop::Reloaded(cause)) => {
                    forget(run.out, first);
                    let cause = cause.unwrap_or_else(|| {
                        anyhow!("a step left the page, or the dev server reloaded it")
                    });
                    return Err(Stop::Reloaded(Some(cause.context(stage.label.clone()))));
                }
            }
        }
        Ok(())
    })
    .await;
    let mut seen = HashSet::new();
    for note in notes.into_inner() {
        if seen.insert(note.clone()) {
            run.line("warning", None, note);
        }
    }
    let mut failures = failures.into_inner();
    failures.extend(result.err());
    failures
}

/// Drops the lines from `from` on and deletes the files of their captures, which show a
/// document that a reload replaced.
fn forget(out: &RefCell<Vec<Entry>>, from: usize) {
    for entry in out.borrow_mut().drain(from..) {
        if let Entry::File(file) = entry {
            let _ = std::fs::remove_file(&file.path);
        }
    }
}

impl Run<'_> {
    /// Adds a line of the view, for a step or of the whole view.
    fn line(&self, result: &'static str, step: Option<&Step>, text: String) {
        let action = step.map(|step| step.shown.clone());
        let line = Line {
            result,
            view: self.name.clone(),
            step: step.map(|step| step.number),
            action,
            text,
        };
        self.out.borrow_mut().push(Entry::Line(line));
    }

    /// Runs `on-open` and the stage's steps. A failed step is the value, so that the page's
    /// warnings still reach the output.
    async fn stage(&self, page: &Page, stage: &Stage) -> Result<Result<()>, Stop> {
        if let Some(script) = &self.steps.on_open {
            match self.js(page, script).await {
                Err(Stop::Failed(error)) => {
                    return Ok(Err(error.context(format!("on-open after {}", stage.label))));
                }
                result => drop(result?),
            }
        }
        for step in &stage.steps {
            match self.act(page, step).await {
                Err(Stop::Failed(error)) => return Ok(Err(error.context(step.label.clone()))),
                result => result?,
            }
        }
        Ok(Ok(()))
    }

    async fn act(&self, page: &Page, step: &Step) -> Result<(), Stop> {
        let default = if matches!(step.action, Action::Check(_)) {
            CHECK_TIMEOUT
        } else {
            self.plan.load.timeout
        };
        let deadline = Instant::now() + step.timeout.unwrap_or(default);
        match &step.action {
            Action::Open(_) => unreachable!("read starts a stage at each open"),
            Action::Pause(pause) => tokio::time::sleep(*pause).await,
            Action::Visible(css) => page::wait_visible(page, css, deadline).await?,
            Action::Js(body) => {
                if let Some(value) = self.js(page, body).await? {
                    self.line("value", Some(step), value);
                }
            }
            Action::Click(target) => {
                let [x, y]: [f64; 2] = find(page, target, CLICK, deadline).await?;
                page.click(Point::new(x, y)).await?;
            }
            Action::Fill(target, text) => {
                let empty = if text.is_empty() { "document.execCommand('delete');" } else { "" };
                let _: bool =
                    find(page, target, &format!("{SELECT}{empty} return true;"), deadline).await?;
                if !text.is_empty() {
                    page.execute(InsertTextParams::new(text.clone())).await?;
                }
            }
            Action::Press(key, on) => {
                if let Some(target) = on {
                    let script = "if (!shown(element)) return null; element.focus(); return true;";
                    let _: bool = find(page, target, script, deadline).await?;
                }
                page.find_element(":root").await?.press_key(key).await?;
            }
            Action::Dispatch(event, target) => {
                let event = serde_json::to_string(event).unwrap_or_default();
                let script = format!(
                    "element.dispatchEvent(new Event({event}, {{ bubbles: true, cancelable: true }})); return true;"
                );
                let _: bool = find(page, target, &script, deadline).await?;
            }
            Action::ScrollEnd(bottom) => {
                let _: bool = evaluate(page, SCROLL.replace("BOTTOM", &bottom.to_string())).await?;
            }
            Action::ScrollTo(target) => {
                let script = "if (!shown(element)) return null;\n  \
                              element.scrollIntoView({ block: 'center', behavior: 'instant' });\n  \
                              return true;";
                let _: bool = find(page, target, script, deadline).await?;
            }
            Action::Shot(name) => self.shot(page, name).await?,
            Action::Check(check) => {
                let (holds, seen) = match expect(page, check, deadline).await {
                    Err(Stop::Failed(error)) => (false, format!("{error:#}")),
                    result => result?,
                };
                self.line(if holds { "ok" } else { "fail" }, Some(step), seen);
            }
        }
        Ok(())
    }

    /// Runs a script as the body of an async function of `kit`: the scheme, width and height.
    /// Returns what the function returned as JSON, unless it returned undefined.
    async fn js(&self, page: &Page, body: &str) -> Result<Option<String>, Stop> {
        let scheme = if self.view.dark { "dark" } else { "light" };
        let kit = serde_json::json!({
            "scheme": scheme, "width": self.view.width, "height": self.view.height,
        });
        let script = format!(
            "(async (kit) => {{\n{body}\n}})({kit}).then((value) => {{
  if (value === undefined) return null;
  try {{ return JSON.stringify(value) ?? String(value); }} catch {{ return String(value); }}
}})"
        );
        evaluate(page, script).await
    }

    /// Takes a capture the way kit shot does and lists it, followed by its strips.
    async fn shot(&self, page: &Page, name: &str) -> Result<(), Stop> {
        let _: bool = evaluate(page, HIDE_CARET.into()).await?;
        // --steps excludes --all, so there is one capture.
        let shots = screenshot(page, self.plan, self.view).await?;
        let overflow: i64 = evaluate(
            page,
            "document.documentElement.scrollWidth - document.documentElement.clientWidth".into(),
        )
        .await?;
        let mut warnings = Vec::new();
        if overflow > 0 {
            warnings.push(format!("horizontal overflow {overflow}px"));
        }
        let extension = self.plan.format.extension();
        let path = self.dir.join(format!("{name}{}.{extension}", self.suffix));
        let mut written = Vec::new();
        let result = write_capture(&shots[0], warnings, self.plan, &path, &mut written);
        self.out.borrow_mut().extend(written.into_iter().map(Entry::File));
        result.map_err(Stop::Failed)
    }
}

/// Runs `action` on the target's element, retrying every 100 ms until it returns a value or
/// the deadline passes.
async fn find<T: DeserializeOwned>(
    page: &Page,
    target: &Target,
    action: &str,
    deadline: Instant,
) -> Result<T, Stop> {
    let (json, shown) = match target {
        Target::Css(css) => (serde_json::json!({ "css": css }), css.clone()),
        Target::Text(text) => (serde_json::json!({ "text": text }), format!("the text {text:?}")),
    };
    // Whether the element exists, and the action's value: null while the element is hidden.
    let script = format!(
        "(() => {{\n  const target = {json};\n{FIND}\n  if (!element) return [false, null];\n  \
         return [true, (() => {{\n  {action}\n}})()];\n}})()"
    );
    loop {
        let (exists, value) = evaluate::<(bool, Option<T>)>(page, script.clone()).await?;
        if let Some(value) = value {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            let error = if exists {
                anyhow!("{shown} is there but stayed hidden")
            } else {
                anyhow!("no element with {shown} showed up")
            };
            return Err(Stop::Failed(error));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// How long a check waits for its condition unless its `timeout` says otherwise.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Evaluates a check every 100 ms until it holds or the deadline passes, and returns whether
/// it held and what kit saw the last time.
async fn expect(page: &Page, check: &Check, deadline: Instant) -> Result<(bool, String), Stop> {
    let json = match check {
        Check::Visible(css) => serde_json::json!({ "kind": "visible", "css": css }),
        Check::Hidden(css) => serde_json::json!({ "kind": "hidden", "css": css }),
        Check::Text(text, within) => {
            serde_json::json!({ "kind": "text", "text": text, "in": within })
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
    };
    let script = format!("(() => {{\n  const check = {json};\n{CHECK}\n}})()");
    loop {
        let (holds, seen) = evaluate::<(bool, String)>(page, script.clone()).await?;
        if holds || Instant::now() >= deadline {
            return Ok((holds, seen));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The body of a check: `[holds, what kit saw]`. Selectors reach into open shadow roots, as
/// Playwright's do, and visible is what `wait` waits for.
const CHECK: &str = r#"  const shown = (node) => {
    const box = node.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(node).visibility !== 'hidden';
  };
  const all = (css, root = document) => {
    const found = [...root.querySelectorAll(css)];
    for (const node of root.querySelectorAll('*')) {
      if (node.shadowRoot) found.push(...all(css, node.shadowRoot));
    }
    return found;
  };
  const flat = (text) => (text || '').replace(/\s+/g, ' ').trim();
  // innerText gives a hidden element's whole text and leaves out shadow roots, so a hidden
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
  const cut = (text, length) => (text.length > length ? text.slice(0, length) + '…' : text);
  const describe = (node) => {
    const classes = [...node.classList].slice(0, 2).map((name) => '.' + name).join('');
    const text = cut(flat(node.innerText ?? node.textContent), 40);
    const root = node.getRootNode();
    const host = root instanceof ShadowRoot ? ` in the shadow root of ${describe(root.host)}` : '';
    const frame = node.ownerDocument !== document ? ' in a frame' : '';
    const id = node.id ? '#' + node.id : '';
    return `${node.tagName.toLowerCase()}${id}${classes}${text ? ` "${text}"` : ''}${host}${frame}`;
  };
  const matches = (count) => (count === 1 ? '1 match' : `${count} matches`);
  switch (check.kind) {
    case 'visible': {
      const found = all(check.css);
      const visible = found.find(shown);
      if (visible) return [true, describe(visible)];
      if (!found.length) return [false, 'no match'];
      return [false, `${matches(found.length)}, ${found.length === 1 ? 'hidden' : 'all hidden'}`];
    }
    case 'hidden': {
      const found = all(check.css);
      const visible = found.find(shown);
      if (visible) return [false, `visible: ${describe(visible)}`];
      return [true, found.length ? `${matches(found.length)}, hidden` : 'no match'];
    }
    case 'text': {
      const scope = check.in ? all(check.in)[0] : document.body;
      if (!scope) return [false, `no match for ${check.in}`];
      if (!rendered(scope)) return [false, `${describe(scope)} is hidden`];
      const text = flat(`${scope.innerText} ${shadowText(scope)}`);
      const at = text.toLowerCase().indexOf(check.text);
      if (at < 0) return [false, `the text is "${cut(text, 120)}"`];
      const from = Math.max(0, at - 20);
      return [true, `"${from ? '…' : ''}${cut(text.slice(from), check.text.length + 40)}"`];
    }
    case 'url':
      return [new RegExp(check.pattern).test(location.href), location.href];
    case 'count': {
      const count = all(check.css).length;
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
      const element = all(check.css)[0];
      if (!element) return [false, 'no match'];
      if (check.kind === 'value') {
        if (!('value' in element)) return [false, `${describe(element)} has no value`];
        return [element.value === check.value, `value "${cut(element.value, 120)}"`];
      }
      if (!element.hasAttribute(check.name)) return [false, `no ${check.name} on ${describe(element)}`];
      const value = element.getAttribute(check.name);
      const holds = check.value === null || value === check.value;
      return [holds, `${check.name}="${cut(value, 120)}"`];
    }
  }"#;

/// Finds `element` for `target`: the first match of a selector, or the innermost visible
/// element whose text contains the string, ignoring case and runs of spaces.
const FIND: &str = "  const shown = (node) => {
    const box = node.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(node).visibility !== 'hidden';
  };
  let element = null;
  if (target.css) {
    element = document.querySelector(target.css);
  } else {
    const text = target.text.toLowerCase();
    const has = (node) =>
      (node.innerText || '').replace(/\\s+/g, ' ').toLowerCase().includes(text);
    const all = [...document.querySelectorAll('body *')].filter((node) => shown(node) && has(node));
    element = all.find((node) => !all.some((other) => other !== node && node.contains(other))) || null;
  }";

/// The middle of a visible element, scrolled to the middle of the viewport, for a mouse click.
const CLICK: &str = "if (!shown(element)) return null;
  element.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
  const box = element.getBoundingClientRect();
  return [box.x + box.width / 2, box.y + box.height / 2];";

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
