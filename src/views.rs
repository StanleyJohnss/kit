//! Views at once: the captures of `kit shot`, `kit probe` and `kit site check`, each a target at
//! one width, scheme and engine, run in tabs of one browser, each tab under a browser slot of
//! its own.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use serde::Serialize;

use crate::page::{self, Setup};
use crate::slot::{self, Slot};

/// The views a call runs at once without `--jobs`.
pub const JOBS: usize = 4;

/// The views a call runs at once: `--jobs`, else `JOBS`, or 1 when `[page] setup` is set, since
/// a setup page such as `/?studio=reset` changes server state another view would see in the
/// middle of its capture.
pub fn jobs(given: Option<u64>, setup: &Setup) -> usize {
    match given {
        Some(jobs) => usize::try_from(jobs).unwrap_or(usize::MAX).max(1),
        None if setup.before.is_empty() => JOBS,
        None => 1,
    }
}

/// The browser slots of a call that runs views at once: one it waits for, then more as they are
/// free, up to one per view it runs at once.
pub struct Tabs {
    slot: RefCell<Slot>,
    jobs: usize,
    /// The wait for the first slot, which the first run's first views count; zero once taken.
    first: Cell<Duration>,
}

impl Tabs {
    /// One browser slot, waited for within `timeout`, for a call that runs up to `jobs` views at
    /// once.
    pub fn take(jobs: usize, timeout: Duration) -> Result<Tabs> {
        let asked = Instant::now();
        let slot = slot::browser(timeout)?;
        let first = Cell::new(asked.elapsed());
        Ok(Tabs { slot: RefCell::new(slot), jobs: jobs.max(1), first })
    }

    /// How many views may run now, `wanted` at most: the slots held, after taking free ones up
    /// to `wanted` and the call's `jobs`.
    fn grow(&self, wanted: usize) -> usize {
        let mut slot = self.slot.borrow_mut();
        let wanted = wanted.min(self.jobs);
        while slot.count() < wanted && slot::more_browsers(&mut slot).unwrap_or(false) {}
        slot.count()
    }
}

/// Runs `view` for each of `count` views, starting them in order, as many at once as `tabs`
/// holds slots, and gives what the views it started gave, in their order. `view` gets the
/// view's index and its slot wait: from the start of the run until the view started, after the
/// call's wait for its first slot in its first run; the browser's start counts in neither.
/// A failure starts no more views; those under way finish, so the results end with the
/// failure or with views that ran beside it.
pub async fn run<T>(
    tabs: &Tabs,
    count: usize,
    view: impl AsyncFn(usize, Duration) -> Result<T>,
) -> Vec<Result<T>> {
    let mut results: Vec<Option<Result<T>>> = (0..count).map(|_| None).collect();
    let (mut next, mut failed) = (0, false);
    let mut running = FuturesUnordered::new();
    let (started, first) = (Instant::now(), tabs.first.take());
    loop {
        while !failed && next < count && running.len() < tabs.grow(running.len() + 1) {
            let (index, waited) = (next, first + started.elapsed());
            let view = &view;
            running.push(async move { (index, view(index, waited).await) });
            next += 1;
        }
        let Some((index, result)) = running.next().await else { break };
        failed |= result.is_err();
        results[index] = Some(result);
    }
    results.into_iter().map_while(|result| result).collect()
}

/// The failure a run of views ends with: the first in the views' order. Those that failed beside
/// it go to stderr, but for those with the same cause, as a bad selector fails every view.
pub fn first_failure(failures: Vec<anyhow::Error>) -> Option<anyhow::Error> {
    let mut failures = failures.into_iter();
    let failure = failures.next()?;
    let cause = failure.root_cause().to_string();
    for other in failures.filter(|other| other.root_cause().to_string() != cause) {
        let _ = writeln!(std::io::stderr(), "kit: {other:#}");
    }
    Some(failure)
}

/// How long each part of a capture took, in milliseconds, for `--json`.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Timings {
    /// The wait for the browser slot of the view's tab: for the call's first slot, then for a
    /// tab to free up, the views before it included when fewer tabs run than views.
    pub slot: u64,
    /// The tab, `[page] setup` and the navigation.
    pub load: u64,
    /// Network idle.
    pub quiet: u64,
    /// The element and expression to wait for, fonts and the pause.
    pub settle: u64,
    /// kit's changes to the page and the screenshot.
    pub capture: u64,
    /// Writing the file and its strips.
    pub encode: u64,
}

impl Timings {
    /// The timings of a view that waited `slot` for its tab, whose visit took `visit`.
    pub fn new(slot: Duration, visit: page::Timings) -> Timings {
        Timings {
            slot: millis(slot),
            load: millis(visit.load),
            quiet: millis(visit.quiet),
            settle: millis(visit.settle),
            ..Timings::default()
        }
    }
}

pub fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
