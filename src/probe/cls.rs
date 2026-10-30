//! `kit probe --cls`: the layout shifts of the page at load and on a scroll to the bottom one
//! viewport at a time, and its cumulative layout shift as web-vitals counts it.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::page::{Page, Stop, evaluate};

/// The observer and its reader, a function of `NAME`, which the page runs before its own
/// scripts. The page's clock may be fake, and the entries' `startTime` does not depend on it.
const OBSERVE: &str = include_str!("cls.js");

/// The pause after each step of the scroll, for lazy content to come in.
const STEP: Duration = Duration::from_millis(100);

/// The time the read at load gets when `--timeout` has run out before it.
const GRACE: Duration = Duration::from_secs(2);

/// Google's limit of a good cumulative layout shift; a score over it, as printed, is a problem.
const LIMIT: f64 = 0.1;

const MISSING: &str = "--cls: the page has no layout-shift entries";
const LATE: &str = "--cls: the page did not answer within --timeout";

/// The script that installs the observer, for the page's setup.
pub fn observe() -> String {
    format!("({OBSERVE})({});", super::NAME)
}

/// The shifts of a page and its score: the largest session window.
#[derive(Serialize)]
pub struct Cls {
    pub score: f64,
    pub shifts: Vec<Shift>,
}

/// A layout shift: its value, its time in ms since the navigation started, its phase (`load`,
/// `scroll`, or `back` after the scroll back to the top), the scroll it was read at (none at
/// load) and the elements that moved, largest first.
#[derive(Deserialize, Serialize)]
pub struct Shift {
    value: f64,
    at: f64,
    phase: String,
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

/// What a step gives: a read, or no reader in the page, or no answer in time.
enum Step {
    Read(Read),
    Missing,
    Late,
}

/// The shifts at load, or the warning why there are none: what `measure` takes from a read
/// before the crops.
pub type Early = Result<Vec<Shift>, String>;

/// Calls the page's reader for `step`, bounded by what is left to `deadline`, or `least`.
async fn read(page: &Page, step: &str, deadline: Instant, least: Duration) -> Result<Step, Stop> {
    let left = deadline.saturating_duration_since(Instant::now()).max(least);
    let call = format!("globalThis[Symbol.for('kit.cls')]?.({}) ?? null", serde_json::json!(step));
    match tokio::time::timeout(left, evaluate::<Option<Read>>(page, call)).await {
        Ok(Ok(Some(read))) => Ok(Step::Read(read)),
        Ok(Ok(None)) => Ok(Step::Missing),
        Ok(Err(stop)) => Err(stop),
        Err(_) => Ok(Step::Late),
    }
}

/// The shifts since the page started, read before the crops, whose relayouts are no shifts of
/// the page's.
pub async fn load(page: &Page, deadline: Instant) -> Result<Early, Stop> {
    Ok(match read(page, "load", deadline, GRACE).await? {
        Step::Read(read) => Ok(read.shifts),
        Step::Missing => Err(MISSING.to_owned()),
        Step::Late => Err(LATE.to_owned()),
    })
}

/// Reads the shifts since the page started, unless `early` holds them, then scrolls the page
/// to the top, to the bottom one viewport at a time and back, and reads the shifts of each
/// step. With `early` the shifts read at the top are the crops' and left out. Gives None with
/// a warning when the page has no reader, and the shifts so far with one when `deadline` or a
/// page that does not answer stops the scroll.
pub async fn measure(
    page: &Page,
    deadline: Instant,
    early: Option<Early>,
) -> Result<(Option<Cls>, Vec<String>), Stop> {
    let keep = early.is_none();
    let early = match early {
        Some(early) => early,
        None => load(page, deadline).await?,
    };
    let mut shifts = match early {
        Ok(shifts) => shifts,
        Err(warning) => return Ok((None, vec![warning])),
    };
    let stopped = scroll(page, deadline, keep, &mut shifts).await?;
    shifts.sort_by(|a, b| a.at.total_cmp(&b.at));
    Ok((Some(Cls { score: score(&shifts), shifts }), stopped.into_iter().collect()))
}

/// The scroll of `measure`, which adds the shifts it reads; Some warning when it stopped short.
async fn scroll(
    page: &Page,
    deadline: Instant,
    keep: bool,
    shifts: &mut Vec<Shift>,
) -> Result<Option<String>, Stop> {
    let ran_out = |read: &Read| {
        let (y, height) = (read.y, read.height);
        format!("--cls: --timeout ran out at {y}px of {height}px")
    };
    if Instant::now() >= deadline {
        return Ok(Some(
            "--cls: --timeout ran out before the scroll, so only the shifts at load count"
                .to_owned(),
        ));
    }
    let late = |step: Step| match step {
        Step::Read(_) => None,
        Step::Missing => Some(MISSING.to_owned()),
        Step::Late => Some(LATE.to_owned()),
    };
    let mut last = match read(page, "start", deadline, Duration::ZERO).await? {
        Step::Read(start) => start,
        other => return Ok(late(other)),
    };
    if keep {
        shifts.append(&mut last.shifts);
    }
    // From the top down one viewport per step, until the page moves no further, then back up.
    for step in ["down", "top", "back"] {
        loop {
            if Instant::now() + STEP >= deadline {
                return Ok(Some(ran_out(&last)));
            }
            tokio::time::sleep(STEP).await;
            last = match read(page, step, deadline, Duration::ZERO).await? {
                Step::Read(read) => read,
                other => return Ok(late(other)),
            };
            shifts.append(&mut last.shifts);
            if step != "down" || !last.moved {
                break;
            }
        }
    }
    Ok(None)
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
    /// Whether the score, rounded to two decimals as the line prints it, is over 0.1.
    pub fn over(&self) -> bool {
        (self.score * 100.0).round() / 100.0 > LIMIT
    }

    /// `cls 0.14 (load 0.09, scroll 0.05): div.hero 0.09 at load, img.banner 0.05 at 1800px`:
    /// the shifts summed by their largest source and the scroll, largest first.
    pub fn line(&self, shown: usize) -> String {
        let total = |load: bool| -> f64 {
            let shifts = self.shifts.iter().filter(|shift| (shift.phase == "load") == load);
            shifts.map(|shift| shift.value).sum()
        };
        let mut line = format!("cls {}", value(self.score));
        if self.shifts.is_empty() {
            return line;
        }
        line = format!("{line} (load {}, scroll {})", value(total(true)), value(total(false)));
        let mut sources: Vec<(&str, &Shift, f64)> = Vec::new();
        for shift in &self.shifts {
            let source = shift.sources.first().map_or("(no source)", String::as_str);
            let same = |(name, earlier, _): &&mut (&str, &Shift, f64)| {
                *name == source && earlier.phase == shift.phase && earlier.scroll == shift.scroll
            };
            match sources.iter_mut().find(same) {
                Some((.., sum)) => *sum += shift.value,
                None => sources.push((source, shift, shift.value)),
            }
        }
        sources.sort_by(|a, b| b.2.total_cmp(&a.2));
        let named: Vec<String> = (sources.iter().take(shown))
            .map(|(name, shift, sum)| match (shift.phase.as_str(), shift.scroll) {
                ("back", _) => format!("{name} {} back at the top", value(*sum)),
                (_, Some(y)) => format!("{name} {} at {y}px", value(*sum)),
                (_, None) => format!("{name} {} at load", value(*sum)),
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
