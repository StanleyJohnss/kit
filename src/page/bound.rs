//! The time each call to a page gets, so that a renderer that hangs costs a visit no more than
//! what is left of its deadline, and the page such a call leaves broken. A tab and its `Page`
//! share one `Bound`, which each engine's calls read.

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The least time a call gets once its deadline is near or past: `--timeout`, but at least 5 s,
/// which a busy renderer answers in, so that slow work late in a long run, such as a large
/// capture, gets what the command allows a call.
const LEAST: Duration = Duration::from_secs(5);

/// The least time a tab's calls get before an open sets the visit's deadline.
const FRESH: Duration = Duration::from_secs(10);

/// The time a call gets past the rest of its deadline, so that a wait inside the page that ends
/// at the deadline answers before the call runs out.
const GRACE: Duration = Duration::from_secs(1);

/// How long a page whose call ran out of time gets to answer a trivial script, which tells a
/// slow call from a renderer that stopped.
pub const PING: Duration = Duration::from_secs(1);

/// The deadline of the open or step that makes the page's calls, and why the page is broken.
pub struct Bound {
    /// The deadline and the least time a call gets.
    until: Mutex<(Instant, Duration)>,
    /// The error of the call that found the page hung, which every later call repeats.
    broken: Mutex<Option<String>>,
}

/// A tab's bound while it is created: each call gets 10 s (`FRESH`).
impl Default for Bound {
    fn default() -> Bound {
        Bound { until: Mutex::new((Instant::now(), FRESH)), broken: Mutex::default() }
    }
}

impl Bound {
    /// Bounds each later call by `deadline`, for a command whose `--timeout` is `timeout`.
    pub fn set(&self, deadline: Instant, timeout: Duration) {
        *self.until.lock().unwrap() = (deadline, timeout.max(LEAST));
    }

    /// The least time a call gets: the command's `--timeout`, at least 5 s, or 10 s before an
    /// open set it.
    pub fn least(&self) -> Duration {
        self.until.lock().unwrap().1
    }

    /// Why the page is of no more use, once a call found it hung.
    pub fn broken(&self) -> Option<String> {
        self.broken.lock().unwrap().clone()
    }

    /// The end of a call that starts now: what is left of the deadline, at least the least
    /// time, and 1 s (`GRACE`) more.
    pub fn end(&self) -> Instant {
        let (deadline, least) = *self.until.lock().unwrap();
        deadline.max(Instant::now() + least) + GRACE
    }

    /// Runs `call`, which gets the end `end` gives it, until that end. A call that runs out,
    /// fails at its end as one sent with that deadline does, or fails as `slow` says a call
    /// that ran out of time of its own does, fails with `error` of why (`ran_out`).
    pub async fn run<T, E>(
        &self,
        call: impl AsyncFnOnce(Instant) -> Result<T, E>,
        slow: impl FnOnce(&E) -> bool,
        ping: impl Future<Output = bool>,
        error: impl FnOnce(String) -> E,
    ) -> Result<T, E> {
        if let Some(why) = self.broken() {
            return Err(error(why));
        }
        let (started, end) = (Instant::now(), self.end());
        match tokio::time::timeout_at(end.into(), call(end)).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(failed)) if Instant::now() < end && !slow(&failed) => return Err(failed),
            _ => {}
        }
        Err(error(self.ran_out(started, ping).await))
    }

    /// Why a call that started at `started` ran out of time: when the page does not answer
    /// `ping` (true for an answer) within 1 s either, it is broken, and every later call fails
    /// with the same text, at once.
    pub async fn ran_out(&self, started: Instant, ping: impl Future<Output = bool>) -> String {
        let seconds = started.elapsed().as_secs();
        if tokio::time::timeout(PING, ping).await == Ok(true) {
            return format!("the call did not finish in {seconds}s, though the page still answers");
        }
        let why = format!("the page stopped answering: no answer in {seconds}s");
        *self.broken.lock().unwrap() = Some(why.clone());
        why
    }
}
