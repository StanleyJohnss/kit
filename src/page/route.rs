//! Routes: requests of a page answered by kit instead of the network, the same way for every
//! engine. The engine pauses each request of a page that has a route and reports it as
//! `Paused`; one answer loop per page finds the newest route whose pattern matches its URL and
//! answers through the engine's `Answers`: a mocked response, a network error, or the request
//! sent on, each after the route's delay. A request with no matching route goes on at once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinSet;

use super::cdp;
use super::net::{Listening, Net};

/// A route of a steps file: the URLs it answers, how, and how many requests it answered over
/// the whole run, in every view.
pub struct Route {
    pattern: regex::Regex,
    reply: Option<Reply>,
    delay: Option<Duration>,
    hits: AtomicUsize,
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
        Ok(Route { pattern, reply, delay, hits: AtomicUsize::new(0) })
    }

    /// Whether the route answered a request yet.
    pub fn used(&self) -> bool {
        self.hits.load(Ordering::Relaxed) > 0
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
/// engine gives one, and its URL with the #fragment.
pub struct Paused {
    pub id: String,
    pub request: Option<String>,
    pub url: String,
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

/// The routes of one page and the task that answers its paused requests, stopped when this is
/// dropped with the page.
#[derive(Default)]
pub struct Routing {
    shared: Arc<Mutex<Shared>>,
    answering: Mutex<Option<Listening>>,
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
        self.shared.lock().unwrap().routes.push(route);
        self.answering.lock().unwrap().is_none()
    }

    /// Takes the open whose network idle a delayed request must not hold up.
    pub fn track(&self, net: &Arc<Mutex<Net>>) {
        self.shared.lock().unwrap().net = Arc::downgrade(net);
    }

    /// Starts answering the requests the engine reports to `paused`.
    pub fn serve(&self, paused: UnboundedReceiver<Paused>, answers: Answers) {
        let task = tokio::spawn(answer(paused, answers, self.shared.clone()));
        self.answering.lock().unwrap().replace(Listening(task));
    }
}

/// The answer loop: every paused request gets an answer, each in a task of its own, so a delay
/// holds up no other request. A delayed request is out of network idle's count until its delay
/// ends. An answer the engine refuses, because the page closed or dropped the request, changes
/// nothing.
async fn answer(
    mut paused: UnboundedReceiver<Paused>,
    answers: Answers,
    shared: Arc<Mutex<Shared>>,
) {
    let mut answering = JoinSet::new();
    while let Some(request) = paused.recv().await {
        while answering.try_join_next().is_some() {}
        let (route, net) = {
            let shared = shared.lock().unwrap();
            let found =
                shared.routes.iter().rev().find(|route| route.pattern.is_match(&request.url));
            (found.cloned(), shared.net.clone())
        };
        let delay = route.as_ref().and_then(|route| route.delay);
        if let Some(route) = &route {
            route.hits.fetch_add(1, Ordering::Relaxed);
        }
        let held = request.request.clone().filter(|_| delay.is_some());
        if let (Some(id), Some(net)) = (&held, net.upgrade()) {
            net.lock().unwrap().hold(id);
        }
        let answers = answers.clone();
        answering.spawn(async move {
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            if let (Some(id), Some(net)) = (&held, net.upgrade()) {
                net.lock().unwrap().release(id);
            }
            let reply = route.as_ref().and_then(|route| route.reply.as_ref());
            let _ = answers.answer(&request, reply).await;
        });
    }
}
