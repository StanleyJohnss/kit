//! `kit probe --cls`: the layout shifts of the page at load and on a scroll to the bottom one
//! viewport at a time, and its cumulative layout shift as web-vitals counts it.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::page::{Page, Stop, evaluate};

/// The script that records the page's layout shifts from its start: a `PerformanceObserver`
/// installed before the page's own scripts, in the top frame alone. The page's clock may be
/// fake, and the entries' `startTime` does not depend on it.
pub const OBSERVE: &str = "(() => {
  const key = Symbol.for('kit.cls');
  if (window !== window.top || globalThis[key] || typeof PerformanceObserver !== 'function') return;
  const entries = [];
  const observer = new PerformanceObserver((list) => entries.push(...list.getEntries()));
  try {
    observer.observe({ type: 'layout-shift', buffered: true });
  } catch {
    return;
  }
  const take = () => (entries.push(...observer.takeRecords()), entries.splice(0));
  Object.defineProperty(globalThis, key, { value: take });
})();";

/// A function of `{step}` that reads the shifts since the last read and scrolls.
const READ: &str = include_str!("cls.js");

/// The pause after each step of the scroll, for lazy content to come in.
const STEP: Duration = Duration::from_millis(100);

/// Google's limit of a good cumulative layout shift; above it is a problem.
pub const LIMIT: f64 = 0.1;

/// The shifts of a page and its score: the largest session window.
#[derive(Serialize)]
pub struct Cls {
    pub score: f64,
    pub shifts: Vec<Shift>,
}

/// A layout shift: its value, its time in ms since the navigation started, the scroll it was
/// read at (none at load) and the elements that moved, largest first.
#[derive(Deserialize, Serialize)]
pub struct Shift {
    value: f64,
    at: f64,
    scroll: Option<f64>,
    sources: Vec<String>,
}

/// One read of the shifts, and the scroll after its step.
#[derive(Deserialize)]
struct Read {
    shifts: Vec<Shift>,
    y: f64,
    height: f64,
    moved: bool,
}

/// Reads the shifts since the page started, scrolls it to the bottom one viewport at a time and
/// back to the top, and reads the shifts of each step. Gives None with a warning when the page
/// has no observer, and the shifts so far with one when `deadline` stops the scroll.
pub async fn measure(page: &Page, deadline: Instant) -> Result<(Option<Cls>, Vec<String>), Stop> {
    let read = async |step: &str| {
        let options = serde_json::json!({ "step": step });
        evaluate::<Option<Read>>(page, format!("({READ})({options})")).await
    };
    let Some(load) = read("load").await? else {
        let warning = "--cls: the page has no layout-shift observer".to_owned();
        return Ok((None, vec![warning]));
    };
    let mut shifts = load.shifts;
    let mut warnings = Vec::new();
    loop {
        let Some(step) = read("down").await? else { break };
        shifts.extend(step.shifts);
        if !step.moved {
            break;
        }
        if Instant::now() + STEP >= deadline {
            let (y, height) = (step.y, step.height);
            warnings.push(format!("--cls: --timeout ran out at {y}px of {height}px"));
            break;
        }
        tokio::time::sleep(STEP).await;
    }
    if let Some(top) = read("top").await? {
        shifts.extend(top.shifts);
        if Instant::now() + STEP < deadline {
            tokio::time::sleep(STEP).await;
            if let Some(last) = read("stay").await? {
                shifts.extend(last.shifts);
            }
        }
    }
    shifts.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok((Some(Cls { score: score(&shifts), shifts }), warnings))
}

/// The largest session window of `shifts` in time order: shifts less than 1 s apart, within
/// 5 s of the window's first, as web-vitals counts CLS.
fn score(shifts: &[Shift]) -> f64 {
    let (mut best, mut sum, mut first, mut last) = (0.0_f64, 0.0, f64::NEG_INFINITY, 0.0);
    for shift in shifts {
        if shift.at - last < 1000.0 && shift.at - first < 5000.0 {
            sum += shift.value;
        } else {
            (sum, first) = (shift.value, shift.at);
        }
        last = shift.at;
        best = best.max(sum);
    }
    best
}

impl Cls {
    /// `cls 0.14 (load 0.09, scroll 0.05): div.hero 0.09 at load, img.banner 0.05 at 1800px`:
    /// the shifts summed by their largest source and the scroll, largest first.
    pub fn line(&self, shown: usize) -> String {
        let total = |load: bool| -> f64 {
            let shifts = self.shifts.iter().filter(|shift| shift.scroll.is_none() == load);
            shifts.map(|shift| shift.value).sum()
        };
        let mut line = format!("cls {}", value(self.score));
        if self.shifts.is_empty() {
            return line;
        }
        line = format!("{line} (load {}, scroll {})", value(total(true)), value(total(false)));
        let mut sources: Vec<(&str, Option<f64>, f64)> = Vec::new();
        for shift in &self.shifts {
            let source = shift.sources.first().map_or("(no source)", String::as_str);
            match sources.iter_mut().find(|(name, at, _)| *name == source && *at == shift.scroll) {
                Some((.., sum)) => *sum += shift.value,
                None => sources.push((source, shift.scroll, shift.value)),
            }
        }
        sources.sort_by(|a, b| b.2.total_cmp(&a.2));
        let named: Vec<String> = (sources.iter().take(shown))
            .map(|(name, scroll, sum)| match scroll {
                Some(y) => format!("{name} {} at {y}px", value(*sum)),
                None => format!("{name} {} at load", value(*sum)),
            })
            .collect();
        line = format!("{line}: {}", named.join(", "));
        if sources.len() > shown {
            line = format!("{line} and {} more", sources.len() - shown);
        }
        line
    }
}

/// A shift's value with two decimals, or three, or `<0.001`, so a small one does not read 0.
fn value(value: f64) -> String {
    if value <= 0.0 {
        "0".to_owned()
    } else if value >= 0.01 {
        format!("{value:.2}")
    } else if value >= 0.001 {
        format!("{value:.3}")
    } else {
        "<0.001".to_owned()
    }
}
