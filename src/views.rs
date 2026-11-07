//! Views at once: the captures of `kit shot` and `kit probe`, each a target at one width,
//! scheme and engine, run in tabs of one browser, each tab under a browser slot of its own.

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::StreamExt;
use futures::future::Either;
use futures::stream::FuturesUnordered;
use serde::Serialize;

use crate::output::Fail;
use crate::page::{self, Setup};
use crate::slot::{self, Slot};

/// The views a call runs at once without `--jobs`.
pub const JOBS: usize = 4;

/// The views a call runs at once: `--jobs`, else `JOBS`, or 1 when `[page] setup` is set, since
/// a setup page such as `/?studio=reset` changes server state another view would see in the
/// middle of its capture.
pub fn jobs(given: Option<u64>, setup: &Setup) -> usize {
    match given {
        Some(jobs) => usize::try_from(jobs).unwrap_or(usize::MAX),
        None if setup.before.is_empty() => JOBS,
        None => 1,
    }
}

/// The browser slots of a call that runs views at once: one it waits for, then more as they are
/// free, up to one per view it runs at once, and back to one as fewer views remain.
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
        Ok(Tabs { slot: RefCell::new(slot), jobs, first })
    }

    /// How many views may run now, `wanted` at most: the slots held, after taking free ones up
    /// to `wanted` and the call's `jobs`.
    fn grow(&self, wanted: usize) -> usize {
        let mut slot = self.slot.borrow_mut();
        let wanted = wanted.min(self.jobs);
        while slot.count() < wanted && slot::more_browsers(&mut slot).unwrap_or(false) {}
        slot.count()
    }

    /// Lets go of the slots past the `needed` ones, keeping the first.
    fn shrink(&self, needed: usize) {
        self.slot.borrow_mut().keep(needed);
    }
}

/// Runs `view` for each of `count` views, starting them in order, as many at once as `tabs`
/// holds slots, and gives what the views it started gave, in their order. `view` gets the
/// view's index and its slot wait: from the start of the run until the view started, after the
/// call's wait for its first slot in its first run; the browser's start counts in neither.
/// A failure starts no more views; those under way finish, so the results end with the
/// failure or with views that ran beside it. The slots past those the views left need go as
/// the views finish, and all but one by the end of the run.
pub async fn run<T>(
    tabs: &Tabs,
    count: usize,
    view: impl AsyncFn(usize, Duration) -> Result<T>,
) -> Vec<Result<T>> {
    run_then(tabs, count, view, async |_| true).await
}

/// `run`, where `then` follows each view in order, one at a time while the later views run,
/// once the view and every view before it succeeded, as it would follow it with `--jobs 1`,
/// which starts the next view after it. When `then` gives false, as a failure, no more views
/// start.
pub async fn run_then<T>(
    tabs: &Tabs,
    count: usize,
    view: impl AsyncFn(usize, Duration) -> Result<T>,
    then: impl AsyncFn(usize) -> bool,
) -> Vec<Result<T>> {
    enum Done<T> {
        View(usize, Result<T>),
        Then(bool),
    }
    let mut results: Vec<Option<Result<T>>> = (0..count).map(|_| None).collect();
    // The next view to start and the next to follow, the views under way, and whether `then`
    // runs.
    let (mut next, mut followed, mut views, mut following) = (0, 0, 0, false);
    // Whether a view failed or `then` gave false, and whether `then` did.
    let (mut failed, mut halted) = (false, false);
    let mut running = FuturesUnordered::new();
    let (started, first) = (Instant::now(), tabs.first.take());
    loop {
        if !halted && !following && matches!(results.get(followed), Some(Some(Ok(_)))) {
            let (index, then) = (followed, &then);
            running.push(Either::Right(async move { Done::Then(then(index).await) }));
            (followed, following) = (followed + 1, true);
        }
        // With one view at a time, the next starts after `then`, as `--jobs 1` always ran.
        let serial = following && tabs.jobs == 1;
        while !failed && !serial && next < count && views < tabs.grow(views + 1) {
            let (index, waited, view) = (next, first + started.elapsed(), &view);
            running.push(Either::Left(async move { Done::View(index, view(index, waited).await) }));
            (next, views) = (next + 1, views + 1);
        }
        tabs.shrink(views + if failed { 0 } else { count - next });
        let Some(done) = running.next().await else { break };
        match done {
            Done::View(index, result) => {
                views -= 1;
                failed |= result.is_err();
                results[index] = Some(result);
            }
            Done::Then(goes_on) => {
                following = false;
                halted = !goes_on;
                failed |= halted;
            }
        }
    }
    results.into_iter().map_while(|result| result).collect()
}

/// The error a call ends with, from each engine's failures in view order, as with `--jobs 1`:
/// of the engines' first failures, the first with an exit code of its own, such as a usage
/// error's 2, else the first. The other engines' first failures go to stderr, and so do the
/// failures beside each, which `--jobs 1` would not have met, but for those with the cause of
/// their engine's first, as a bad selector fails every view.
pub fn failure(engines: Vec<Vec<anyhow::Error>>) -> Option<anyhow::Error> {
    let engines: Vec<_> = engines.into_iter().filter(|failures| !failures.is_empty()).collect();
    let typed = engines.iter().position(|failures| failures[0].is::<Fail>());
    let chosen = typed.or((!engines.is_empty()).then_some(0))?;
    let mut failure = None;
    for (engine, failures) in engines.into_iter().enumerate() {
        let cause = failures[0].root_cause().to_string();
        for (index, error) in failures.into_iter().enumerate() {
            if index == 0 && engine == chosen {
                failure = Some(error);
            } else if index == 0 || error.root_cause().to_string() != cause {
                let _ = writeln!(std::io::stderr(), "kit: {error:#}");
            }
        }
    }
    failure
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
