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
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{HIDE_CARET, Plan, screenshot, write_capture};
use crate::browser::{Browser, View};
use crate::output::{FileResult, usage};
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
}

/// The steps from one open to the next and the URL they start from.
struct Stage {
    label: String,
    url: String,
    steps: Vec<(String, Action)>,
}

pub struct Steps {
    on_open: Option<String>,
    stages: Vec<Stage>,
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
        let (key, value, action) = parse(fields).map_err(fail)?;
        let label = format!("step {number} ({key}{value})");
        match action {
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
                stages.last_mut().unwrap().steps.push((label, Action::Shot(name)));
            }
            action => stages.last_mut().unwrap().steps.push((label, action)),
        }
    }
    if names.is_empty() {
        return Err(usage(format!("{file_name}: no shot step, so the steps save nothing")));
    }
    // A file that opens its first page itself needs no load of the target.
    if stages.len() > 1 && stages[0].steps.is_empty() {
        stages.remove(0);
    }
    Ok(Steps { on_open: file.on_open, stages })
}

/// The step's key, its value for messages and its action.
fn parse(fields: Fields) -> Result<(&'static str, String, Action), String> {
    let Fields { open, wait, js, click, click_text, fill, text, press, dispatch, on, scroll, shot } =
        fields;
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
    match actions.len() {
        1 => Ok(actions.pop().unwrap()),
        0 => Err("no action: use open, wait, js, click, click-text, fill, press, dispatch, \
                  scroll or shot"
            .into()),
        _ => {
            let keys: Vec<&str> = actions.iter().map(|(key, ..)| *key).collect();
            Err(format!("one action per step, not {}", keys.join(" and ")))
        }
    }
}

/// What the steps of one view need.
struct Run<'a> {
    plan: &'a Plan,
    steps: &'a Steps,
    view: View,
    dir: &'a Path,
    /// `-WIDTH` with several widths and `-light` or `-dark` with several schemes.
    suffix: String,
    files: &'a RefCell<Vec<FileResult>>,
}

/// Runs the steps once per view and lists the captures. A failed step stops its stage, from one
/// open to the next, and the other stages and views go on.
pub async fn run(
    browser: &Browser,
    plan: &Plan,
    steps: &Steps,
) -> (Vec<FileResult>, Option<anyhow::Error>) {
    let widths: HashSet<u32> = plan.views.iter().map(|view| view.width).collect();
    let schemes: HashSet<bool> = plan.views.iter().map(|view| view.dark).collect();
    // Without a file name in --out every path is in the output directory.
    let dir = plan.paths[0].parent().unwrap_or(Path::new("."));
    let files = RefCell::new(Vec::new());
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
        let run = Run { plan, steps, view, dir, suffix, files: &files };
        let errors = run_view(browser, &run).await;
        failures.extend(errors.iter().map(|error| format!("{name}, {error:#}")));
    }
    let failure = match failures.len() {
        0 => None,
        1 => Some(anyhow!(failures.remove(0))),
        count => Some(anyhow!("{count} failures:\n{}", failures.join("\n"))),
    };
    (files.into_inner(), failure)
}

/// Runs every stage in one tab and returns the failed steps, followed by the reload or other
/// error that stopped the view. A reload starts the view over in a fresh tab, which takes the
/// place of the captures and failures already listed and deletes the captures' files.
async fn run_view(browser: &Browser, run: &Run<'_>) -> Vec<anyhow::Error> {
    let start = run.files.borrow().len();
    let timeout = run.plan.load.timeout;
    let deadline = Instant::now() + timeout * run.steps.stages.len() as u32;
    let failures = RefCell::new(Vec::new());
    let scripts = &run.plan.load.init_scripts;
    let result = page::retry(browser, run.view, scripts, deadline, async |tab| {
        forget(run.files, start);
        failures.borrow_mut().clear();
        for stage in &run.steps.stages {
            let load = Load {
                url: stage.url.clone(),
                wait_for: run.plan.load.wait_for.clone(),
                settle: run.plan.load.settle,
                timeout,
                init_scripts: run.plan.load.init_scripts.clone(),
            };
            let first = run.files.borrow().len();
            let work = async |page: &Page| run.stage(page, stage).await;
            match page::open(tab, &load, Instant::now() + timeout, &work).await {
                Ok(visit) => {
                    let notes: Vec<String> =
                        visit.warnings.into_iter().chain(visit.errors).collect();
                    for file in &mut run.files.borrow_mut()[first..] {
                        file.warnings.extend(notes.iter().cloned());
                    }
                    failures.borrow_mut().extend(visit.value.err());
                }
                Err(Stop::Failed(error)) => {
                    failures.borrow_mut().push(error.context(stage.label.clone()))
                }
                // The stage's captures after the change show another document.
                Err(Stop::Reloaded(cause)) => {
                    forget(run.files, first);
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
    let mut failures = failures.into_inner();
    failures.extend(result.err());
    failures
}

/// Drops the captures from `from` on from the list and deletes their files, which show a
/// document that a reload replaced.
fn forget(files: &RefCell<Vec<FileResult>>, from: usize) {
    for file in files.borrow_mut().drain(from..) {
        let _ = std::fs::remove_file(&file.path);
    }
}

impl Run<'_> {
    /// Runs `on-open` and the stage's steps. A failed step is the value, so that the page's
    /// warnings still reach the captures before it.
    async fn stage(&self, page: &Page, stage: &Stage) -> Result<Result<()>, Stop> {
        if let Some(script) = &self.steps.on_open {
            match self.js(page, script).await {
                Err(Stop::Failed(error)) => {
                    return Ok(Err(error.context(format!("on-open after {}", stage.label))));
                }
                result => result?,
            }
        }
        for (label, action) in &stage.steps {
            match self.act(page, action).await {
                Err(Stop::Failed(error)) => return Ok(Err(error.context(label.clone()))),
                result => result?,
            }
        }
        Ok(Ok(()))
    }

    async fn act(&self, page: &Page, action: &Action) -> Result<(), Stop> {
        let deadline = Instant::now() + self.plan.load.timeout;
        match action {
            Action::Open(_) => unreachable!("read starts a stage at each open"),
            Action::Pause(pause) => tokio::time::sleep(*pause).await,
            Action::Visible(css) => page::wait_visible(page, css, deadline).await?,
            Action::Js(body) => self.js(page, body).await?,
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
        }
        Ok(())
    }

    /// Runs a script as the body of an async function of `kit`: the scheme, width and height.
    async fn js(&self, page: &Page, body: &str) -> Result<(), Stop> {
        let scheme = if self.view.dark { "dark" } else { "light" };
        let kit = serde_json::json!({
            "scheme": scheme, "width": self.view.width, "height": self.view.height,
        });
        let script = format!("(async (kit) => {{\n{body}\n}})({kit}).then(() => true)");
        let _: bool = evaluate(page, script).await?;
        Ok(())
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
        self.files.borrow_mut().extend(written);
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
