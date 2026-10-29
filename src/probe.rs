//! `kit probe`: layout measurements of a page at several widths. Problems are horizontal
//! overflow with the elements that cause it, clipped text and buttons whose label wraps; notes
//! are text cut with an ellipsis and headings that end with one word. `--select` adds the boxes
//! and computed styles of the elements it names.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chromiumoxide::Page;
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::browser::{self, View};
use crate::output::{missing, print_json, short, usage};
use crate::page::{self, Load, Stop, evaluate};
use crate::{dev, slot, tools};

/// The measurements: a function of `{selects, styles}` that returns a `Report`.
const PROBE: &str = include_str!("probe.js");

/// The findings of one kind a width prints; `--json` has all of them.
const SHOWN: usize = 10;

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
    /// Emulate prefers-reduced-motion: reduce. --reduced-motion=false turns off kit.toml's
    /// [page] reduced_motion.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    reduced_motion: Option<bool>,
    /// Measure the elements that match a CSS selector; repeat it for more selectors.
    #[arg(long, value_name = "CSS")]
    select: Vec<String>,
    /// Computed styles of the --select elements, comma-separated, such as font-size,padding.
    #[arg(long, value_delimiter = ',', value_name = "PROPERTY")]
    style: Vec<String>,
    /// Wait until an element that matches a CSS selector is visible.
    #[arg(long, value_name = "CSS")]
    wait_for: Option<String>,
    /// Milliseconds to wait once fonts have loaded [default: 400].
    #[arg(long, value_name = "MS")]
    settle: Option<u64>,
    /// Seconds to wait for a browser slot, and for the page and network idle at each width.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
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
    selected: Vec<Selected>,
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
}

/// Text that its container cuts `cut` pixels short.
#[derive(Deserialize, Serialize)]
struct Cut {
    element: String,
    text: String,
    cut: f64,
}

#[derive(Deserialize, Serialize)]
struct Wrap {
    element: String,
    text: String,
    lines: u32,
}

/// A heading whose last line is `word`.
#[derive(Deserialize, Serialize)]
struct Orphan {
    element: String,
    text: String,
    word: String,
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
}

/// The script's answer: a report, or the flag it could not use.
#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Invalid { invalid: String },
    Report(Report),
}

/// One width: the report and the warnings about its page.
#[derive(Serialize)]
struct Probe {
    width: u32,
    #[serde(flatten)]
    report: Report,
    warnings: Vec<String>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let widths =
        if args.width.is_empty() { vec![360, 390, 768, 1024, 1440] } else { args.width.clone() };
    browser::check_sizes(&widths, args.height)?;
    let styles: Vec<String> = (args.style.iter().map(|name| name.trim()))
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    if !styles.is_empty() && args.select.is_empty() {
        return Err(usage("--style needs --select"));
    }
    let chromium = tools::chromium().map_err(missing)?;
    // Kept to the end of the run, when a server kit started stops.
    let path = args.target.as_deref().unwrap_or("/");
    let server = args.serve.as_deref().map(|name| dev::serve(ctx, name, path)).transpose()?;
    let load = Load {
        url: match &server {
            Some(server) => server.url.clone(),
            None => page::target_url(args.target.as_deref().unwrap_or_default())?,
        },
        wait_for: args.wait_for.clone(),
        settle: args.settle.map_or(page::SETTLE, Duration::from_millis),
        timeout: Duration::from_secs(args.timeout),
        setup: page::setup(ctx.project.as_ref(), args.reduced_motion),
    };
    let options = serde_json::json!({ "selects": args.select, "styles": styles });
    let script = format!("({PROBE})({options})");
    let slot = slot::browser(load.timeout)?;
    // The widths measured before a failure are printed too.
    let (probes, failure) = browser::run(&chromium.path, load.timeout, &[], async |browser| {
        let mut probes = Vec::new();
        for &width in &widths {
            let view = View::new(width, args.height, None, args.mobile, false);
            let visit = page::visit(browser, &load, view, async |page| {
                match evaluate(page, script.clone()).await? {
                    Answer::Report(report) => Ok(report),
                    Answer::Invalid { invalid } => Err(Stop::Failed(usage(invalid))),
                }
            });
            match visit.await {
                Ok(visit) => {
                    let mut warnings = visit.warnings;
                    warnings.extend(visit.errors);
                    probes.push(Probe { width, report: visit.value, warnings });
                }
                Err(error) => return (probes, Some(error.context(format!("{width}px")))),
            }
        }
        (probes, None)
    })?;
    drop(slot);
    print(ctx.json, &probes, &styles)?;
    if let Some(error) = failure {
        return Err(error);
    }
    let failing = probes.iter().filter(|probe| probe.report.problems() > 0).count();
    if failing > 0 {
        bail!("layout problems at {failing} of {} widths", probes.len());
    }
    Ok(())
}

/// The overflow line `kit probe` prints for the page as it is now; None without overflow.
pub async fn overflow(page: &Page) -> Result<Option<String>, Stop> {
    let options = serde_json::json!({ "selects": [], "styles": [] });
    match evaluate(page, format!("({PROBE})({options})")).await? {
        Answer::Report(report) => Ok(report.overflow()),
        Answer::Invalid { invalid } => Err(Stop::Failed(anyhow!(invalid))),
    }
}

impl Report {
    /// Overflow or content cut off at the edge, clipped text, wrapping buttons and selectors
    /// that match nothing.
    fn problems(&self) -> usize {
        usize::from(self.overflow > 0 || !self.culprits.is_empty())
            + self.clipped.len()
            + self.wraps.len()
            + self.selected.iter().filter(|selected| selected.elements.is_empty()).count()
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
        Some(line)
    }

    /// The lines of one width, without the width.
    fn lines(&self, styles: &[String]) -> Vec<String> {
        let mut lines: Vec<String> = self.overflow().into_iter().collect();
        let cut = |kind: &str, found: &Cut| {
            format!("{kind}: {} {:?} by {}px", found.element, found.text, found.cut)
        };
        capped(&mut lines, "clipped", self.clipped.iter().map(|found| cut("clipped", found)));
        let wrap = |wrap: &Wrap| {
            format!("wraps: {} {:?} on {} lines", wrap.element, wrap.text, wrap.lines)
        };
        capped(&mut lines, "wraps", self.wraps.iter().map(wrap));
        for selected in self.selected.iter().filter(|selected| selected.elements.is_empty()) {
            lines.push(format!("{}: no element matches", selected.selector));
        }
        if self.problems() == 0 {
            lines.push("no problems".into());
        }
        capped(&mut lines, "ellipsis", self.ellipsis.iter().map(|found| cut("ellipsis", found)));
        let orphan = |orphan: &Orphan| {
            format!("orphan: {} {:?} ends with {:?}", orphan.element, orphan.text, orphan.word)
        };
        capped(&mut lines, "orphan", self.orphans.iter().map(orphan));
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
                line
            });
            capped(&mut lines, &selected.selector, measured);
        }
        lines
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

/// One line per finding, each after its width, and each page warning once; or JSON.
fn print(json: bool, probes: &[Probe], styles: &[String]) -> Result<()> {
    if json {
        return print_json(&probes);
    }
    let mut warned = HashSet::new();
    for probe in probes {
        for line in probe.report.lines(styles) {
            println!("{} {line}", probe.width);
        }
        for warning in &probe.warnings {
            if warned.insert(warning) {
                println!("{} warning: {}", probe.width, short(warning));
            }
        }
    }
    Ok(())
}
