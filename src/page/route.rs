//! Routes: requests of a page answered by kit instead of the network, the same way for every
//! engine. The engine pauses each request of a page that has a route and reports it as
//! `Paused`; one answer loop per page finds the newest route whose pattern matches its URL and
//! answers through the engine's `Answers`: a mocked response, a network error, or the request
//! sent on, each after the route's delay. A request with no matching route goes on at once.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinSet;

use super::cdp;
use super::net::{Listening, Net};
use crate::webkit;

/// A route of a steps file: the URLs it answers, how, and what it did in the run.
pub struct Route {
    pattern: regex::Regex,
    reply: Option<Reply>,
    delay: Option<Duration>,
    /// What it did in each attempt that counts, a view's run in its tabs (`attempt`): views
    /// that run at once each count their own, and `forget` drops an attempt kit started over.
    tallies: Mutex<HashMap<u64, Tally>>,
}

/// A fresh attempt for `Page::count_routes_as`, whose routes count apart from every other's.
pub fn attempt() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// What a route did: whether a page got it, and how many requests it answered or delayed.
#[derive(Clone, Copy, Default)]
pub struct Tally {
    pub ran: bool,
    pub hits: usize,
}

impl Route {
    /// A route for URLs that `pattern`, a regular expression such as `glob::pattern` gives,
    /// matches. Without `reply` the request goes to the network after `delay`.
    pub fn new(
        pattern: &str,
        reply: Option<Reply>,
        delay: Option<Duration>,
    ) -> Result<Route, String> {
        let pattern = regex::Regex::new(pattern).map_err(crate::output::regex_error)?;
        Ok(Route { pattern, reply, delay, tallies: Mutex::default() })
    }

    /// Whether the route answers with a redirect status (301, 302, 303, 307 or 308), which
    /// WebKit's interception cannot follow.
    pub fn redirects(&self) -> bool {
        matches!(self.reply, Some(Reply::Fulfill { status: 301..=303 | 307 | 308, .. }))
    }

    /// What the route did in the attempts that count, summed: whether a page of one got it,
    /// and the requests they answered or delayed.
    pub fn tally(&self) -> Tally {
        let tallies = self.tallies.lock().unwrap();
        tallies.values().fold(Tally::default(), |sum, tally| Tally {
            ran: sum.ran || tally.ran,
            hits: sum.hits + tally.hits,
        })
    }

    /// Drops what the route did in `attempt`, which kit started over or a run before this one
    /// made; the hits that its pages still answer no longer count.
    pub fn forget(&self, attempt: u64) {
        self.tallies.lock().unwrap().remove(&attempt);
    }

    /// Drops what the route did in every attempt, for another engine's run.
    pub fn reset(&self) {
        self.tallies.lock().unwrap().clear();
    }

    /// Starts counting for `attempt`, before a page of it gets the route.
    fn counts(&self, attempt: u64) {
        self.tallies.lock().unwrap().entry(attempt).or_default();
    }

    /// Notes that a page of `attempt` got the route.
    fn ran(&self, attempt: u64) {
        if let Some(tally) = self.tallies.lock().unwrap().get_mut(&attempt) {
            tally.ran = true;
        }
    }

    /// Counts a request a page of `attempt` answered or delayed with the route.
    fn hit(&self, attempt: u64) {
        if let Some(tally) = self.tallies.lock().unwrap().get_mut(&attempt) {
            tally.hits += 1;
        }
    }
}

/// What a route answers instead of the network.
pub enum Reply {
    /// A response with its status, its headers as they go to the page and its body.
    Fulfill { status: u16, headers: Vec<(String, String)>, body: Vec<u8> },
    /// A network error, as a refused connection gives.
    Abort,
}

impl Reply {
    /// A response as Playwright's `route.fulfill` builds it: `content_type` replaces any
    /// Content-Type of `headers`, and a body without a Content-Length gets one.
    pub fn fulfill(
        status: u16,
        mut headers: Vec<(String, String)>,
        content_type: Option<String>,
        body: Vec<u8>,
    ) -> Reply {
        if let Some(content_type) = content_type {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
            headers.push(("content-type".into(), content_type));
        }
        let length = headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-length"));
        if !body.is_empty() && !length {
            headers.push(("content-length".into(), body.len().to_string()));
        }
        Reply::Fulfill { status, headers, body }
    }
}

/// A request the engine paused: its id for the answer, the id `Net` counts it by, when the
/// engine gives one, its URL with the #fragment, what it asks when it is a CORS preflight,
/// and its original headers (for Chromium's `--http-auth` continuation).
pub struct Paused {
    pub id: String,
    pub request: Option<String>,
    pub url: String,
    pub preflight: Option<Preflight>,
    pub headers: Vec<(String, String)>,
}

/// A CORS preflight's `Origin`, `Access-Control-Request-Method` and
/// `Access-Control-Request-Headers`.
pub struct Preflight {
    pub origin: Option<String>,
    pub method: String,
    pub headers: Option<String>,
}

impl Preflight {
    /// The CORS preflight a paused request is: an OPTIONS with `Access-Control-Request-Method`,
    /// the one the network stack sends; a paused request carries no initiator. `headers` is
    /// the request's as a JSON object.
    pub fn asked(method: &str, headers: &serde_json::Value) -> Option<Preflight> {
        let header = |name: &str| {
            let headers = headers.as_object()?;
            let (_, value) =
                headers.iter().find(|(header, _)| header.eq_ignore_ascii_case(name))?;
            value.as_str().map(str::to_owned)
        };
        let method = header("Access-Control-Request-Method").filter(|_| method == "OPTIONS")?;
        let (origin, headers) = (header("Origin"), header("Access-Control-Request-Headers"));
        Some(Preflight { origin, method, headers })
    }

    /// kit's answer to a preflight whose request a route mocks or aborts: a 204 that allows
    /// what the preflight asks, so the route answers the request after it. Without an Origin it
    /// allows any, which CORS refuses together with credentials, so it allows none then.
    fn reply(&self) -> Reply {
        let mut headers = vec![("Access-Control-Allow-Methods".into(), self.method.clone())];
        match &self.origin {
            Some(origin) => headers.extend([
                ("Access-Control-Allow-Origin".into(), origin.clone()),
                ("Access-Control-Allow-Credentials".into(), "true".into()),
            ]),
            None => headers.push(("Access-Control-Allow-Origin".into(), "*".into())),
        }
        if let Some(asked) = &self.headers {
            headers.push(("Access-Control-Allow-Headers".into(), asked.clone()));
        }
        Reply::Fulfill { status: 204, headers, body: Vec::new() }
    }
}

/// How the engine answers a paused request: `None` sends it on to the network.
#[derive(Clone)]
pub enum Answers {
    Chromium(cdp::Answers),
    Webkit(webkit::Answers),
}

impl Answers {
    async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        match self {
            Answers::Chromium(answers) => answers.answer(paused, reply).await,
            Answers::Webkit(answers) => answers.answer(paused, reply).await,
        }
    }
}

/// The routes of one page, the engine's task that reports its paused requests and the task
/// that answers them, both stopped when this is dropped with the page.
#[derive(Default)]
pub struct Routing {
    shared: Arc<Mutex<Shared>>,
    /// The attempt the page's routes count for (`attempt`); 0 until `count_as` sets it.
    attempt: AtomicU64,
    answering: Mutex<Option<(Listening, Listening)>>,
}

#[derive(Default)]
struct Shared {
    /// The routes in the order the page got them, each with the attempt it counts for; the
    /// last that matches answers.
    routes: Vec<(Arc<Route>, u64)>,
    /// The bookkeeping of the open in progress, which a delayed request stays out of.
    net: Weak<Mutex<Net>>,
}

impl Routing {
    /// Whether nothing answers the page's requests yet, so the engine has to start pausing
    /// them before a route is added.
    pub fn idle(&self) -> bool {
        self.answering.lock().unwrap().is_none()
    }

    /// Adds a route before the engine pauses the page's requests, so none finds it missing,
    /// and returns the attempt it counts for, for `ran` or `remove`.
    pub fn add(&self, route: Arc<Route>) -> u64 {
        let attempt = self.attempt.load(Ordering::Relaxed);
        route.counts(attempt);
        self.shared.lock().unwrap().routes.push((route, attempt));
        attempt
    }

    /// Counts what the page's routes do, from the next one added, for `attempt`.
    pub fn count_as(&self, attempt: u64) {
        self.attempt.store(attempt, Ordering::Relaxed);
    }

    /// Notes that the route `add` added for `attempt` ran, once the engine pauses requests.
    pub fn ran(&self, route: &Route, attempt: u64) {
        route.ran(attempt);
    }

    /// The routes the page has, in the order it got them.
    pub fn routes(&self) -> Vec<Arc<Route>> {
        self.shared.lock().unwrap().routes.iter().map(|(route, _)| route.clone()).collect()
    }

    /// Takes back the route `add` added last, when the engine could not pause requests.
    pub fn remove(&self) {
        self.shared.lock().unwrap().routes.pop();
    }

    /// Takes the open whose network idle a delayed request must not hold up.
    pub fn track(&self, net: &Arc<Mutex<Net>>) {
        self.shared.lock().unwrap().net = Arc::downgrade(net);
    }

    /// Starts answering the requests that the engine's `pausing` task reports to `paused`.
    pub fn serve(&self, paused: UnboundedReceiver<Paused>, answers: Answers, pausing: Listening) {
        let task = Listening(tokio::spawn(answer(paused, answers, self.shared.clone())));
        self.answering.lock().unwrap().replace((pausing, task));
    }
}

/// The answer loop: every paused request gets an answer, each in a task of its own, so a delay
/// holds up no other request. kit answers a CORS preflight itself, with a 204 that allows it,
/// only when the newest route matching its URL mocks or aborts and the preflight has the id
/// `Net` counts it by, so the route answers the request after it; the server answers any other
/// preflight, a delay-only route's too. A request without that id goes on unrouted. A delayed
/// request is out of network idle's count until its delay ends. A route counts a hit for the attempt that gave
/// the page the route, once it delays a request, or else once the engine took its answer; an
/// answer the engine refuses, because the page closed or dropped the request, changes nothing.
async fn answer(
    mut paused: UnboundedReceiver<Paused>,
    answers: Answers,
    shared: Arc<Mutex<Shared>>,
) {
    let mut answering = JoinSet::new();
    while let Some(request) = paused.recv().await {
        while answering.try_join_next().is_some() {}
        let answers = answers.clone();
        let (found, net) = {
            let shared = shared.lock().unwrap();
            let mut routes = shared.routes.iter().rev();
            let found = routes.find(|(route, _)| route.pattern.is_match(&request.url));
            (found.cloned(), shared.net.clone())
        };
        let (route, attempt, id) = match (found, &request.preflight, request.request.clone()) {
            (Some((route, _)), Some(preflight), Some(_)) if route.reply.is_some() => {
                let reply = preflight.reply();
                answering.spawn(async move { drop(answers.answer(&request, Some(&reply)).await) });
                continue;
            }
            (Some((route, attempt)), None, Some(id)) => (route, attempt, id),
            _ => {
                answering.spawn(async move { drop(answers.answer(&request, None).await) });
                continue;
            }
        };
        let held = route.delay.is_some();
        if held {
            route.hit(attempt);
            if let Some(net) = net.upgrade() {
                net.lock().unwrap().hold(&id);
            }
        }
        answering.spawn(async move {
            if let Some(delay) = route.delay {
                tokio::time::sleep(delay).await;
                if let Some(net) = net.upgrade() {
                    net.lock().unwrap().release(&id);
                }
            }
            let answered = answers.answer(&request, route.reply.as_ref()).await;
            if answered.is_ok() && !held {
                route.hit(attempt);
            }
        });
    }
}
