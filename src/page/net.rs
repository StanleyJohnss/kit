//! What one open of a page saw, whichever engine reported it: the main frame's documents, the
//! requests in flight, the requests that failed and the page's errors. Network idle is counted
//! here, by Playwright's rule, so every engine waits for it the same way.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

/// How long no request may have been in flight for the network to be idle.
pub const QUIET: Duration = Duration::from_millis(500);

/// What an engine reports about the page an open follows. The reports of different kinds may
/// arrive in any order, so a request's end may come before its start.
pub enum Event {
    /// The main frame committed the document with this loader id.
    Document(String),
    /// The main frame's document with this loader id fired its load event.
    Load(String),
    /// A request of the page's frames started, or was redirected, which keeps its id. Favicons
    /// and event streams are not reported, as Playwright does not count them. `document`: a
    /// document request of the main frame.
    Request {
        id: String,
        document: bool,
    },
    Finished(String),
    /// A request failed with a network error, such as `net::ERR_EMPTY_RESPONSE`.
    Failed {
        id: String,
        error: String,
    },
    /// A line of the visit's errors: `page error: …` or `console error: …`.
    Error(String),
}

/// The bookkeeping of one open, fed by the engine's events.
#[derive(Default)]
pub struct Net {
    /// The document the main frame committed last, and when.
    current: Option<(String, Instant)>,
    /// The documents whose load event fired.
    loaded: HashSet<String>,
    /// The main frame's document requests, in the order they started.
    documents: Vec<(String, Instant)>,
    /// The requests that failed, with their network error.
    failed: HashMap<String, String>,
    /// The requests in flight, each with its place in the order requests started, the place
    /// of the main frame's last document request, and the next place to give.
    in_flight: HashMap<String, u64>,
    navigation: u64,
    started: u64,
    /// The requests a route holds, which do not keep the network busy.
    held: HashSet<String>,
    /// When the set of requests that keep the network busy last changed.
    changed: Option<Instant>,
    /// The requests that ended, since their end may come before their start.
    ended: HashSet<String>,
    errors: Vec<String>,
}

impl Net {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Document(loader) => {
                // As Playwright does on a commit: the requests of the document it replaced
                // are over, even those whose end never comes. They started before the request
                // of the new document; the new document's own may already be here.
                let before = self.in_flight.len();
                self.in_flight.retain(|_, place| *place >= self.navigation);
                if self.in_flight.len() != before {
                    self.changed = Some(Instant::now());
                }
                self.current = Some((loader, Instant::now()));
            }
            Event::Load(loader) => drop(self.loaded.insert(loader)),
            Event::Request { id, document } => {
                if document && !self.documents.iter().any(|(request, _)| *request == id) {
                    self.documents.push((id.clone(), Instant::now()));
                    self.navigation = self.started;
                }
                if !self.ended.contains(&id) && !self.in_flight.contains_key(&id) {
                    self.in_flight.insert(id.clone(), self.started);
                    self.started += 1;
                    self.touch(&id);
                }
            }
            Event::Finished(id) => self.end(id),
            Event::Failed { id, error } => {
                self.failed.insert(id.clone(), error);
                self.end(id);
            }
            Event::Error(line) => self.errors.push(line),
        }
    }

    fn end(&mut self, id: String) {
        if self.in_flight.remove(&id).is_some() {
            self.touch(&id);
        }
        self.held.remove(&id);
        self.ended.insert(id);
    }

    /// Notes a change in flight of `id`, which matters unless a route holds it.
    fn touch(&mut self, id: &str) {
        if !self.held.contains(id) {
            self.changed = Some(Instant::now());
        }
    }

    /// Takes a request out of the count until `release`, as a route that delays its answer
    /// does. A request held before its start is reported stays out of the count when it is.
    #[allow(dead_code, reason = "the route step holds the requests it delays")]
    pub fn hold(&mut self, id: &str) {
        if !self.ended.contains(id) && self.held.insert(id.to_owned()) {
            self.touch_held(id);
        }
    }

    /// Puts a request `hold` took out back into the count.
    #[allow(dead_code, reason = "the route step holds the requests it delays")]
    pub fn release(&mut self, id: &str) {
        if self.held.remove(id) {
            self.touch_held(id);
        }
    }

    fn touch_held(&mut self, id: &str) {
        if self.in_flight.contains_key(id) {
            self.changed = Some(Instant::now());
        }
    }

    /// The document the main frame shows.
    pub fn current(&self) -> Option<String> {
        self.current.as_ref().map(|(loader, _)| loader.clone())
    }

    /// Whether the network of the document the main frame shows is idle, Playwright's rule:
    /// its load event fired, and no request but the held ones has been in flight for 500 ms
    /// since it committed.
    pub fn idle(&self) -> bool {
        let Some((loader, committed)) = &self.current else { return false };
        let (busy, changed) = self.busy();
        let since = changed.map_or(*committed, |changed| changed.max(*committed));
        self.loaded.contains(loader) && !busy && since.elapsed() >= QUIET
    }

    /// How many document requests of the main frame have started.
    pub fn requested(&self) -> usize {
        self.documents.len()
    }

    /// When the main frame's document request at `index`, counted from 0, started.
    pub fn requested_at(&self, index: usize) -> Option<Instant> {
        self.documents.get(index).map(|(_, at)| *at)
    }

    /// How many document requests started after the first `seen`, when there are some and all
    /// of them failed.
    pub fn all_failed_since(&self, seen: usize) -> Option<usize> {
        let requests = self.documents.get(seen..).unwrap_or_default();
        let all =
            !requests.is_empty() && requests.iter().all(|(id, _)| self.failed.contains_key(id));
        all.then_some(requests.len())
    }

    /// Whether a request that is not held is in flight, and when that last changed.
    pub fn busy(&self) -> (bool, Option<Instant>) {
        let busy = self.in_flight.keys().any(|id| !self.held.contains(id));
        (busy, self.changed)
    }

    /// The error of the main frame's last document request that failed, such as
    /// `net::ERR_EMPTY_RESPONSE`.
    pub fn navigation_error(&self) -> Option<String> {
        let failed = self.documents.iter().rev().find_map(|(id, _)| self.failed.get(id));
        failed.cloned()
    }

    /// The page errors and console errors, in the order they came.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// The task that reports the engine's events to a `Net`, stopped when this is dropped.
pub struct Listening(pub(super) JoinHandle<()>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.abort();
    }
}
