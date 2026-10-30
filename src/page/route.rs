//! Routes: requests of a page answered by kit instead of the network, the same way for every
//! engine. The engine pauses each request of a page that has a route and reports it as
//! `Paused`; one answer loop per page finds the newest route whose pattern matches its URL and
//! answers through the engine's `Answers`: a mocked response, a network error, or the request
//! sent on, each after the route's delay. A request with no matching route goes on at once.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinSet;

use super::cdp;
use super::net::{Listening, Net};

/// A route of a steps file: the URLs it answers, how, and what it did in the run.
pub struct Route {
    pattern: regex::Regex,
    reply: Option<Reply>,
    delay: Option<Duration>,
    tally: Mutex<Tally>,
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
        let pattern = regex::Regex::new(pattern).map_err(|error| error.to_string())?;
        Ok(Route { pattern, reply, delay, tally: Mutex::default() })
    }

    /// What the route did so far.
    pub fn tally(&self) -> Tally {
        *self.tally.lock().unwrap()
    }

    /// Sets what the route did back to `tally`, as when an attempt kit started over is dropped.
    pub fn rewind(&self, tally: Tally) {
        *self.tally.lock().unwrap() = tally;
    }

    fn hit(&self) {
        self.tally.lock().unwrap().hits += 1;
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
/// engine gives one, its URL with the #fragment, and what it asks when it is a CORS preflight.
pub struct Paused {
    pub id: String,
    pub request: Option<String>,
    pub url: String,
    pub preflight: Option<Preflight>,
}

/// A CORS preflight's `Origin`, `Access-Control-Request-Method` and
/// `Access-Control-Request-Headers`.
pub struct Preflight {
    pub origin: Option<String>,
    pub method: String,
    pub headers: Option<String>,
}

impl Preflight {
    /// Playwright's answer to every preflight while routes are on (crNetworkManager): a 204
    /// that allows what the preflight asks, so a route answers the request after it.
    fn reply(&self) -> Reply {
        let mut headers = vec![
            ("Access-Control-Allow-Origin".into(), self.origin.clone().unwrap_or("*".into())),
            ("Access-Control-Allow-Methods".into(), self.method.clone()),
            ("Access-Control-Allow-Credentials".into(), "true".into()),
        ];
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
}

impl Answers {
    async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        match self {
            Answers::Chromium(answers) => answers.answer(paused, reply).await,
        }
    }
}

/// The routes of one page, the engine's task that reports its paused requests and the task
/// that answers them, both stopped when this is dropped with the page.
#[derive(Default)]
pub struct Routing {
    shared: Arc<Mutex<Shared>>,
    answering: Mutex<Option<(Listening, Listening)>>,
}

#[derive(Default)]
struct Shared {
    /// The routes in the order the page got them; the last that matches answers.
    routes: Vec<Arc<Route>>,
    /// The bookkeeping of the open in progress, which a delayed request stays out of.
    net: Weak<Mutex<Net>>,
}

impl Routing {
    /// Adds a route and returns whether nothing answers the page's requests yet, so the engine
    /// has to start pausing them.
    pub fn add(&self, route: Arc<Route>) -> bool {
        route.tally.lock().unwrap().ran = true;
        self.shared.lock().unwrap().routes.push(route);
        self.answering.lock().unwrap().is_none()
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
/// holds up no other request. As in Playwright, a CORS preflight gets a 204 that allows it,
/// and a request without the id `Net` counts it by goes on unrouted. A delayed request is out
/// of network idle's count until its delay ends. A route counts a hit once it delays a request,
/// or else once the engine took its answer; an answer the engine refuses, because the page
/// closed or dropped the request, changes nothing.
async fn answer(
    mut paused: UnboundedReceiver<Paused>,
    answers: Answers,
    shared: Arc<Mutex<Shared>>,
) {
    let mut answering = JoinSet::new();
    while let Some(request) = paused.recv().await {
        while answering.try_join_next().is_some() {}
        let answers = answers.clone();
        if let Some(preflight) = &request.preflight {
            let reply = preflight.reply();
            answering.spawn(async move { drop(answers.answer(&request, Some(&reply)).await) });
            continue;
        }
        let (route, net) = {
            let shared = shared.lock().unwrap();
            let found =
                shared.routes.iter().rev().find(|route| route.pattern.is_match(&request.url));
            (found.filter(|_| request.request.is_some()).cloned(), shared.net.clone())
        };
        let Some(route) = route else {
            answering.spawn(async move { drop(answers.answer(&request, None).await) });
            continue;
        };
        let held = route.delay.and(request.request.clone());
        if let Some(id) = &held {
            route.hit();
            if let Some(net) = net.upgrade() {
                net.lock().unwrap().hold(id);
            }
        }
        answering.spawn(async move {
            if let Some(delay) = route.delay {
                tokio::time::sleep(delay).await;
            }
            if let (Some(id), Some(net)) = (&held, net.upgrade()) {
                net.lock().unwrap().release(id);
            }
            let answered = answers.answer(&request, route.reply.as_ref()).await;
            if answered.is_ok() && held.is_none() {
                route.hit();
            }
        });
    }
}
