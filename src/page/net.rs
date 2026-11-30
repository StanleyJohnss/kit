//! What one open of a page saw, whichever engine reported it: the main frame's documents, the
//! requests in flight, the document requests that failed and the page's errors. Network idle
//! is counted here, by Playwright's rule, so every engine waits for it the same way.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

/// How long no request may have been in flight for the network to be idle.
pub const QUIET: Duration = Duration::from_millis(500);

/// Sentinel first argument of `console.debug` emitted by `CSP_SCRIPT` for each
/// `securitypolicyviolation` event.
pub(crate) const CSP_MARKER: &str = "__kit_csp_v1__";

/// Init script injected before page scripts in both Chromium and WebKit to capture every
/// `securitypolicyviolation` event from the start of document loading (capture phase on window).
/// Captures `console.debug` and `JSON.stringify` before page scripts can replace them.
pub(crate) const CSP_SCRIPT: &str = r#"(() => {
  const emit = console.debug.bind(console);
  const stringify = JSON.stringify;
  addEventListener('securitypolicyviolation', (event) => {
    try {
      emit('__kit_csp_v1__', stringify({
        directive: String(event.effectiveDirective || event.violatedDirective || ''),
        blocked: String(event.blockedURI || ''),
        disposition: String(event.disposition || 'enforce'),
        source: String(event.sourceFile || ''),
        line: Number(event.lineNumber) || 0,
        column: Number(event.columnNumber) || 0,
      }));
    } catch {}
  }, true);
})()"#;

/// A `securitypolicyviolation` event captured from the page.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct CspViolation {
    #[serde(default)]
    pub directive: String,
    #[serde(default)]
    pub blocked: String,
    #[serde(default = "enforce")]
    pub disposition: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub line: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub column: u32,
}

fn enforce() -> String {
    "enforce".to_owned()
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Strips URL userinfo if `uri` parses as a URL, so credentials never appear in CSP reports.
fn bare_uri(uri: &str) -> String {
    let Ok(mut url) = url::Url::parse(uri) else {
        return uri.to_owned();
    };
    if !url.username().is_empty() || url.password().is_some() {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        return url.into();
    }
    uri.to_owned()
}

impl CspViolation {
    /// Parses the JSON payload emitted by `CSP_SCRIPT`, stripping any URL userinfo.
    pub(crate) fn from_payload(payload: &str) -> Option<CspViolation> {
        let mut violation: CspViolation = serde_json::from_str(payload).ok()?;
        violation.blocked = bare_uri(&violation.blocked);
        violation.source = bare_uri(&violation.source);
        Some(violation)
    }

    pub fn is_report_only(&self) -> bool {
        self.disposition.eq_ignore_ascii_case("report")
    }

    /// Formats the violation as a single line fitting `page error: ...` and `console error: ...`.
    pub fn line(&self) -> String {
        let kind = if self.is_report_only() { "csp report-only" } else { "csp violation" };
        let directive = if self.directive.is_empty() { "unknown" } else { self.directive.as_str() };
        let blocked = if self.blocked.is_empty() { "inline" } else { self.blocked.as_str() };
        let at = if self.source.is_empty() {
            String::new()
        } else if self.line > 0 {
            format!(" ({}:{})", self.source, self.line)
        } else {
            format!(" ({})", self.source)
        };
        format!("{kind}: {directive} blocked {blocked}{at}")
    }
}

/// What an engine reports about the page an open follows. The reports of different kinds may
/// arrive in any order, so a request's end may come before its start.
pub enum Event {
    /// The main frame committed the document with this loader id.
    Document(String),
    /// The main frame's document with this loader id fired its load event.
    Load(String),
    /// A request of one of the page's frames, or a CORS preflight of one, started, or was
    /// redirected, which keeps its id. Favicons, event streams and the requests of workers
    /// are not reported, as Playwright does not count them. `loader`: the document that made
    /// it, the new one for a document request, empty for a preflight. `document`: a document
    /// request of the main frame.
    Request {
        id: String,
        loader: String,
        document: bool,
    },
    Finished(String),
    /// The response to a `fetch` or XHR came with a Content-Length of this many bytes, and
    /// no Content-Encoding.
    /// Chromium ends such a request only once the page reads its body, so one whose whole body
    /// came (`Data`) counts as ended.
    Length {
        id: String,
        bytes: u64,
    },
    /// This many bytes of a request's body came.
    Data {
        id: String,
        bytes: u64,
    },
    /// A request failed with a network error, such as `net::ERR_EMPTY_RESPONSE`. `document`: a
    /// document request. A failure does not name its frame, so Net keeps the error only of a
    /// request its `Request` showed to be a document request of the main frame.
    Failed {
        id: String,
        error: String,
        document: bool,
    },
    /// A line of the visit's errors: `page error: …` or `console error: …`.
    Error(String),
    /// A `securitypolicyviolation` event captured from the page.
    Csp(CspViolation),
    /// The response to a request of one of the page's frames came, with its URL and status.
    Response {
        url: String,
        status: u16,
    },
    /// The main frame is about to leave its document (true), before its document request
    /// starts, which a slow `beforeunload` delays; or it stays after all (false): the
    /// navigation was cancelled or stayed within the document. Only WebKit reports it.
    Leaving(bool),
}

/// The bookkeeping of one open, fed by the engine's events.
#[derive(Default)]
pub struct Net {
    /// The document the main frame committed last, and when; the ones it replaced.
    current: Option<(String, Instant)>,
    replaced: HashSet<String>,
    /// The documents whose load event fired.
    loaded: HashSet<String>,
    /// The main frame's document requests, with the document each brings, in the order they
    /// started.
    documents: Vec<(String, String, Instant)>,
    /// The main frame's document requests that failed, with their network error, and the
    /// failures of document requests whose start has not been reported yet.
    failed: HashMap<String, String>,
    early: HashMap<String, String>,
    /// The requests in flight, with the document that made each.
    in_flight: HashMap<String, String>,
    /// The Content-Length of the fetch and XHR requests not yet ended, and the bytes of each
    /// request's body that came, either of which may come first.
    length: HashMap<String, u64>,
    got: HashMap<String, u64>,
    /// The requests a route holds, which do not keep the network busy.
    held: HashSet<String>,
    /// When the set of requests that keep the network busy last changed.
    changed: Option<Instant>,
    /// The requests that ended, since their end may come before their start.
    ended: HashSet<String>,
    errors: Vec<String>,
    /// Non-failing page warnings captured from events (e.g. report-only CSP violations).
    warnings: Vec<String>,
    /// The responses, with their URL and status and when they came.
    responses: Vec<(String, u16, Instant)>,
    /// When the main frame last announced it is leaving, until its document request starts.
    leaving: Option<Instant>,
}

impl Net {
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Document(loader) => {
                // As Playwright does on a commit: the requests of the main frame's documents it
                // replaced are over, even those whose end never comes. The new document's own,
                // its frames' among them, may already be here.
                let Net { current, replaced, in_flight, held, changed, .. } = self;
                if let Some((previous, _)) = current.take() {
                    replaced.insert(previous);
                }
                // The back-forward cache may bring a replaced document back.
                replaced.remove(&loader);
                in_flight.retain(|id, from| {
                    let over = replaced.contains(from);
                    if over && !held.remove(id) {
                        *changed = Some(Instant::now());
                    }
                    !over
                });
                *current = Some((loader, Instant::now()));
                self.leaving = None;
            }
            Event::Load(loader) => drop(self.loaded.insert(loader)),
            Event::Request { id, loader, document } => {
                let early = self.early.remove(&id);
                if document {
                    self.leaving = None;
                }
                if document && !self.documents.iter().any(|(request, ..)| *request == id) {
                    self.documents.push((id.clone(), loader.clone(), Instant::now()));
                    if let Some(error) = early {
                        self.failed.insert(id.clone(), error);
                    }
                }
                // A request of a replaced document whose report came after the commit.
                let over = self.replaced.contains(&loader) || self.ended.contains(&id);
                if !over && !self.in_flight.contains_key(&id) {
                    self.in_flight.insert(id.clone(), loader);
                    self.touch(&id);
                }
            }
            Event::Finished(id) => self.end(id),
            // A report that comes after the request's end leaves nothing behind.
            Event::Length { id, .. } | Event::Data { id, .. } if self.ended.contains(&id) => {}
            Event::Length { id, bytes } => {
                self.length.insert(id.clone(), bytes);
                self.whole(id);
            }
            Event::Data { id, bytes } => {
                *self.got.entry(id.clone()).or_default() += bytes;
                self.whole(id);
            }
            Event::Failed { id, error, document } => {
                // A request in flight but not among the documents is another frame's.
                let main = self.documents.iter().any(|(request, ..)| *request == id);
                if document && main {
                    self.failed.insert(id.clone(), error);
                } else if document && !self.in_flight.contains_key(&id) {
                    self.early.insert(id.clone(), error);
                }
                self.end(id);
            }
            Event::Error(line) => self.errors.push(line),
            Event::Csp(violation) => {
                let line = violation.line();
                if violation.is_report_only() {
                    self.warnings.push(line);
                } else {
                    self.errors.push(line);
                }
            }
            Event::Response { url, status } => self.responses.push((url, status, Instant::now())),
            // A leave that never sent a request must not date a later one.
            Event::Leaving(true) => self.leaving = Some(Instant::now()),
            Event::Leaving(false) => self.leaving = None,
        }
    }

    /// Ends a fetch or XHR once its whole body came, though the page has not read it.
    fn whole(&mut self, id: String) {
        let Some(length) = self.length.get(&id) else { return };
        // An empty body sends no part.
        if self.got.get(&id).copied().unwrap_or_default() >= *length {
            self.end(id);
        }
    }

    fn end(&mut self, id: String) {
        self.length.remove(&id);
        self.got.remove(&id);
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
    pub fn hold(&mut self, id: &str) {
        if !self.ended.contains(id) && self.held.insert(id.to_owned()) {
            self.touch_held(id);
        }
    }

    /// Puts a request `hold` took out back into the count.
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
    /// its load event fired, or its own document request failed, and no request but the held
    /// ones has been in flight for 500 ms since it committed.
    pub fn idle(&self) -> bool {
        let Some((loader, committed)) = &self.current else { return false };
        let ours = |(id, from, _): &(String, String, Instant)| {
            from == loader && self.failed.contains_key(id)
        };
        let failed = self.documents.iter().any(ours);
        let quiet = self.quiet_since(*committed).is_some_and(|since| since >= QUIET);
        (self.loaded.contains(loader) || failed) && quiet
    }

    /// How long no request but the held ones has been in flight, counted from `start` at the
    /// earliest; None while one is.
    pub fn quiet_since(&self, start: Instant) -> Option<Duration> {
        if self.in_flight.keys().any(|id| !self.held.contains(id)) {
            return None;
        }
        Some(self.changed.map_or(start, |changed| changed.max(start)).elapsed())
    }

    /// How many document requests of the main frame have started.
    pub fn requested(&self) -> usize {
        self.documents.len()
    }

    /// When the main frame last announced it is leaving its document, while its document
    /// request has not started yet.
    pub fn leaving(&self) -> Option<Instant> {
        self.leaving
    }

    /// When the main frame's document request at `index`, counted from 0, started.
    pub fn requested_at(&self, index: usize) -> Option<Instant> {
        self.documents.get(index).map(|(.., at)| *at)
    }

    /// How many document requests started after the first `seen`, when there are some and all
    /// of them failed.
    pub fn all_failed_since(&self, seen: usize) -> Option<usize> {
        let requests = self.documents.get(seen..).unwrap_or_default();
        let all =
            !requests.is_empty() && requests.iter().all(|(id, ..)| self.failed.contains_key(id));
        all.then_some(requests.len())
    }

    /// The error of the main frame's last document request that failed, such as
    /// `net::ERR_EMPTY_RESPONSE`.
    pub fn navigation_error(&self) -> Option<String> {
        let failed = self.documents.iter().rev().find_map(|(id, ..)| self.failed.get(id));
        failed.cloned()
    }

    /// The error of the navigations that started after the first `seen` document requests of
    /// the main frame, when none of them committed a document and the last one failed: WebKit
    /// keeps the old document then, and so does Chromium for an abort. Chromium shows an error
    /// page for any other failure, a document of the request's own. The error is the first that
    /// is no abort, so neither an abort nor a navigation a newer one replaced hides a network
    /// error, else the last.
    pub fn failure(&self, seen: usize) -> Option<String> {
        let since = self.documents.get(seen..)?;
        let committed = |loader: &String| {
            self.current.as_ref().is_some_and(|(current, _)| current == loader)
                || self.replaced.contains(loader)
        };
        if since.iter().any(|(_, loader, _)| committed(loader)) {
            return None;
        }
        let last = self.failed.get(&since.last()?.0)?;
        let mut errors = since.iter().filter_map(|(id, ..)| self.failed.get(id));
        Some(errors.find(|error| !Net::aborted(error)).unwrap_or(last).clone())
    }

    /// Whether a navigation's `error` is an abort, which brings no document by design: an answer
    /// with no content, a download, a `mailto:` link, `window.stop()` or a newer navigation.
    /// Chromium calls it `net::ERR_ABORTED`; WebKit says "Frame load interrupted" for a change
    /// of policy (a 204, a download), "The URL can’t be shown" for a scheme it leaves to other
    /// apps (`mailto:`), "Load request cancelled" on Linux and "cancelled" on the Mac, and
    /// "Plug-in handled load" for content a plug-in takes.
    pub fn aborted(error: &str) -> bool {
        error == "net::ERR_ABORTED"
            || error.starts_with("Frame load interrupted")
            || error.starts_with("The URL can’t be shown")
            || error.starts_with("Plug-in handled load")
            || error.to_lowercase().contains("cancelled")
    }

    /// The URLs and statuses of the responses that came from `since` on, or of all, in order.
    fn came(&self, since: Option<Instant>) -> impl DoubleEndedIterator<Item = (&str, u16)> {
        let after = move |at: &Instant| since.is_none_or(|since| *at >= since);
        let came = self.responses.iter().filter(move |(.., at)| after(at));
        came.map(|(url, status, _)| (url.as_str(), *status))
    }

    /// Whether a response that came from `since` on, or any, has a URL and status `wanted`
    /// takes.
    pub fn responded(&self, since: Option<Instant>, wanted: impl Fn(&str, u16) -> bool) -> bool {
        self.came(since).any(|(url, status)| wanted(url, status))
    }

    /// The URLs and statuses of the last `count` responses that came from `since` on, in order.
    pub fn last_responses(&self, since: Option<Instant>, count: usize) -> Vec<(String, u16)> {
        let mut last: Vec<_> = self
            .came(since)
            .rev()
            .take(count)
            .map(|(url, status)| (url.to_owned(), status))
            .collect();
        last.reverse();
        last
    }

    /// The page errors, console errors and enforced CSP violations, in the order they came.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Event-sourced warnings (such as report-only CSP violations), in the order they came.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// The task that reports the engine's events to a `Net`, stopped when this is dropped.
pub struct Listening(pub(crate) JoinHandle<()>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A navigation the page started after the one kit waited for, aborted with no document as
    /// a download is, is not that one's failure; the one waited for failing is.
    #[test]
    fn failure_is_the_waited_navigations() {
        let mut net = Net::default();
        let request =
            |id: &str| Event::Request { id: id.into(), loader: id.into(), document: true };
        let failed =
            |id: &str| Event::Failed { id: id.into(), error: "failed".into(), document: true };
        net.apply(request("a"));
        net.apply(Event::Document("a".into()));
        net.apply(Event::Finished("a".into()));
        net.apply(request("b"));
        net.apply(failed("b"));
        assert_eq!(net.failure(0), None);
        assert_eq!(net.failure(1).as_deref(), Some("failed"));
        // The document of the waited navigation committed, then its request was aborted as
        // a newer document replaced it.
        net.apply(Event::Failed {
            id: "a".into(),
            error: "net::ERR_ABORTED".into(),
            document: true,
        });
        net.apply(request("c"));
        net.apply(Event::Document("c".into()));
        assert_eq!(net.failure(0), None);
    }

    #[test]
    fn csp_violations_format_cleanly_strip_userinfo_and_route_by_disposition() {
        let mut net = Net::default();
        let enforced = CspViolation::from_payload(
            r#"{"directive":"script-src-elem","blocked":"inline","disposition":"enforce","source":"https://alice:s3cr3t@acme.example/app","line":14,"column":5}"#,
        )
        .unwrap();
        let report_only = CspViolation::from_payload(
            r#"{"directive":"img-src","blocked":"https://bob:pw@cdn.example/x.png","disposition":"report","source":"","line":0,"column":0}"#,
        )
        .unwrap();
        let fallback = CspViolation::from_payload(r#"{"directive":"","blocked":""}"#).unwrap();

        assert_eq!(
            enforced.line(),
            "csp violation: script-src-elem blocked inline (https://acme.example/app:14)"
        );
        assert!(!enforced.line().contains("s3cr3t"));
        assert_eq!(
            report_only.line(),
            "csp report-only: img-src blocked https://cdn.example/x.png"
        );
        assert!(!report_only.line().contains("pw"));
        assert_eq!(fallback.line(), "csp violation: unknown blocked inline");

        net.apply(Event::Csp(enforced));
        net.apply(Event::Csp(report_only));
        assert_eq!(
            net.errors(),
            ["csp violation: script-src-elem blocked inline (https://acme.example/app:14)"]
        );
        assert_eq!(net.warnings(), ["csp report-only: img-src blocked https://cdn.example/x.png"]);
    }
}
