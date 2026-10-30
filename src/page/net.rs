//! What one open of a page saw, whichever engine reported it: the main frame's documents, the
//! requests in flight, the document requests that failed and the page's errors.

use std::collections::HashSet;
use std::time::Instant;

use tokio::task::JoinHandle;

/// What an engine reports about the page an open follows. The reports of different kinds may
/// arrive in any order, so a request's end may come before its start.
pub enum Event {
    /// The main frame committed the document with this loader id.
    Document(String),
    /// The browser found the document's network idle (Chromium's `networkIdle`).
    Idle(String),
    /// A request started. `document`: a document request of the main frame, whose redirects
    /// keep its id. `counted`: it keeps the network busy.
    Request {
        id: String,
        document: bool,
        counted: bool,
    },
    Finished(String),
    /// A request failed with a network error. `document`: a document request.
    Failed {
        id: String,
        error: String,
        document: bool,
    },
    /// A line of the visit's errors: `page error: …` or `console error: …`.
    Error(String),
}

/// The bookkeeping of one open, fed by the engine's events.
#[derive(Default)]
pub struct Net {
    /// The document the main frame committed last, and those the browser found idle.
    current: Option<String>,
    idle: HashSet<String>,
    /// The main frame's document requests, in the order they started.
    documents: Vec<(String, Instant)>,
    /// The document requests that failed, with their network error.
    failed: Vec<(String, String)>,
    /// The counted requests still in flight, and when that set last changed.
    in_flight: HashSet<String>,
    changed: Option<Instant>,
    /// The requests that ended, since their end may come before their start.
    ended: HashSet<String>,
    errors: Vec<String>,
}

impl Net {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Document(loader) => self.current = Some(loader),
            Event::Idle(loader) => drop(self.idle.insert(loader)),
            Event::Request { id, document, counted } => {
                if document && !self.documents.iter().any(|(request, _)| *request == id) {
                    self.documents.push((id.clone(), Instant::now()));
                }
                if counted && !self.ended.contains(&id) && self.in_flight.insert(id) {
                    self.changed = Some(Instant::now());
                }
            }
            Event::Finished(id) => self.end(id),
            Event::Failed { id, error, document } => {
                if document {
                    self.failed.push((id.clone(), error));
                }
                self.end(id);
            }
            Event::Error(line) => self.errors.push(line),
        }
    }

    fn end(&mut self, id: String) {
        if self.in_flight.remove(&id) {
            self.changed = Some(Instant::now());
        }
        self.ended.insert(id);
    }

    /// The document the main frame shows, and whether the browser found its network idle.
    pub fn current(&self) -> (Option<String>, bool) {
        let idle = self.current.as_ref().is_some_and(|current| self.idle.contains(current));
        (self.current.clone(), idle)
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
        let failed = |id: &String| self.failed.iter().any(|(request, _)| request == id);
        let all = !requests.is_empty() && requests.iter().all(|(id, _)| failed(id));
        all.then_some(requests.len())
    }

    /// Whether a counted request is in flight, and when that last changed.
    pub fn busy(&self) -> (bool, Option<Instant>) {
        (!self.in_flight.is_empty(), self.changed)
    }

    /// The error of the main frame's last document request that failed, such as
    /// `net::ERR_EMPTY_RESPONSE`.
    pub fn navigation_error(&self) -> Option<String> {
        let requested = |id: &String| self.documents.iter().any(|(request, _)| request == id);
        let failed = self.failed.iter().rev().find(|(id, _)| requested(id));
        failed.map(|(_, error)| error.clone())
    }

    /// The page errors and console errors, in the order they came.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }
}

/// The engine's reports to a `Net`, stopped when this is dropped.
pub struct Listening(pub(super) Vec<JoinHandle<()>>);

impl Drop for Listening {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
