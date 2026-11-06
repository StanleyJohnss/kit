//! The time each call to a page gets, so that a renderer that hangs costs a visit no more than
//! what is left of its deadline, and the page such a call leaves broken.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

/// The least time a call gets once its deadline is near or past: `--timeout`, but at least 5 s,
/// which a busy renderer answers in, and at most 10 s.
const LEAST: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(10));

/// The time a call gets past the rest of its deadline, so that a wait inside the page that ends
/// at the deadline answers before the call runs out.
pub const GRACE: Duration = Duration::from_secs(1);

/// How long a page whose call ran out of time gets to answer a trivial script, which tells a
/// slow call from a renderer that stopped.
const PING: Duration = Duration::from_secs(1);

/// The deadline of the open or step that makes the page's calls, and why the page is broken.
#[derive(Default)]
pub struct Bound {
    /// The deadline and the least time a call gets, once an open set them.
    until: Mutex<Option<(Instant, Duration)>>,
    /// The error of the call that found the page hung, which every later call repeats.
    broken: Mutex<Option<String>>,
}

impl Bound {
    /// Bounds each later call by `deadline`, for a command whose `--timeout` is `timeout`.
    pub fn set(&self, deadline: Instant, timeout: Duration) {
        let least = timeout.clamp(LEAST.0, LEAST.1);
        *self.until.lock().unwrap() = Some((deadline, least));
    }

    /// Why the page is of no more use, once a call found it hung.
    pub fn broken(&self) -> Option<String> {
        self.broken.lock().unwrap().clone()
    }

    /// Runs `call` within what is left of the deadline, and at least the least time, plus
    /// `past`, 1 s (`GRACE`) for a single call. A call that runs out fails; when the page then does not answer `ping` within 1 s either,
    /// it is broken, and this and every later call fail with the same error, at once. Before an
    /// open sets a deadline, `call` runs unbounded.
    pub async fn run_past<T>(
        &self,
        past: Duration,
        call: impl Future<Output = T>,
        ping: impl Future,
    ) -> Result<T> {
        if let Some(why) = self.broken() {
            bail!(why);
        }
        let until = *self.until.lock().unwrap();
        let Some((deadline, least)) = until else { return Ok(call.await) };
        let given = deadline.saturating_duration_since(Instant::now()).max(least) + past;
        if let Ok(value) = tokio::time::timeout(given, call).await {
            return Ok(value);
        }
        let seconds = given.as_secs();
        if tokio::time::timeout(PING, ping).await.is_ok() {
            bail!("the call did not finish in {seconds}s, though the page still answers");
        }
        let why = format!("the page stopped answering: no answer in {seconds}s");
        *self.broken.lock().unwrap() = Some(why.clone());
        bail!(why)
    }
}
