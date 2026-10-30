//! WebKit's tabs: a browser context and a page proxy each, and the page targets that show the
//! page. Every target comes paused, a cross-site navigation's provisional one included, and runs
//! once kit has set it up. One task reads WebKit's events and hands each to its tab.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::pipe::{Event, Pipe, seconds};

/// The error WebKit gives a call to a target that is gone.
pub(super) const MISSING: &str = "Missing target for given targetId";
/// The event kit hands a tab's listeners when a target after the first could not be set up:
/// `{"targetId", "error"}`. Such a target never runs.
pub(super) const UNSET: &str = "kit.targetNotSetUp";
/// The time a page or a target created at or after the command's deadline still gets, as a
/// step's navigation may need.
const LATE: Duration = Duration::from_secs(10);

/// The command's deadline, the open tabs, and the events of page proxies no tab knows yet:
/// WebKit may announce a page's first target before createPage's answer names its proxy.
struct Tabs {
    /// The end of the command's time, which bounds each call kit makes on its own.
    deadline: Instant,
    open: Vec<Arc<State>>,
    early: HashMap<String, Vec<Event>>,
}

type Shared = Arc<Mutex<Tabs>>;

impl Tabs {
    /// Gives `state` its page proxy and hands it the events that came before.
    fn adopt(&mut self, pipe: &Arc<Pipe>, state: &Arc<State>, proxy: &str) {
        if state.proxy.set(proxy.to_owned()).is_err() {
            return;
        }
        for event in self.early.remove(proxy).unwrap_or_default() {
            state.handle(pipe, self.deadline, event);
        }
        self.prune();
    }

    /// Drops the kept events once every open tab knows its proxy: they belong to closed tabs.
    fn prune(&mut self) {
        if self.open.iter().all(|state| state.proxy.get().is_some()) {
            self.early.clear();
        }
    }
}

/// The bound of setting up a page or a target: the command's deadline, or 10 s from now when
/// less is left.
fn late(deadline: Instant) -> Instant {
    deadline.max(Instant::now() + LATE)
}

/// A running WebKit: its pipe, its open tabs and the task that hands them their events.
pub struct Browser {
    pipe: Arc<Pipe>,
    tabs: Shared,
    router: JoinHandle<()>,
}

impl Browser {
    /// Starts reading `pipe`'s events.
    pub(super) fn launch(pipe: Pipe, deadline: Instant) -> Browser {
        let pipe = Arc::new(pipe);
        let tabs = Tabs { deadline, open: Vec::new(), early: HashMap::new() };
        let tabs = Arc::new(Mutex::new(tabs));
        let router = tokio::spawn(route(pipe.clone(), tabs.clone()));
        Browser { pipe, tabs, router }
    }

    /// Enables Playwright's domain, which kit drives WebKit through.
    pub(super) async fn enable(&self) -> Result<()> {
        let deadline = lock(&self.tabs).deadline;
        self.pipe.call("Playwright.enable", json!({}), deadline).await?;
        Ok(())
    }

    pub(super) async fn close(self) {
        self.router.abort();
        self.pipe.close().await;
    }

    /// A blank page in a fresh context.
    pub async fn page(&self) -> Result<Tab> {
        let deadline = late(lock(&self.tabs).deadline);
        let context = self.pipe.call("Playwright.createContext", json!({}), deadline).await?;
        let context = text(&context, "browserContextId")?;
        let (ready, readied) = oneshot::channel();
        let state = Arc::new(State {
            context,
            proxy: OnceLock::new(),
            inner: Mutex::new(Inner { ready: Some(ready), ..Inner::default() }),
        });
        lock(&self.tabs).open.push(state.clone());
        let tab = Tab { pipe: self.pipe.clone(), state, tabs: self.tabs.clone() };
        match tab.open(readied, deadline).await {
            Ok(()) => Ok(tab),
            Err(error) => {
                tab.close().await;
                Err(error)
            }
        }
    }
}

/// A page and the browser context only it uses.
#[derive(Clone)]
pub struct Tab {
    pub(super) pipe: Arc<Pipe>,
    pub(super) state: Arc<State>,
    tabs: Shared,
}

impl Tab {
    /// Creates the page, whose first target `start` sets up.
    async fn open(&self, readied: oneshot::Receiver<Result<()>>, deadline: Instant) -> Result<()> {
        let started = Instant::now();
        let page = json!({ "browserContextId": self.state.context });
        let page = self.pipe.call("Playwright.createPage", page, deadline).await?;
        let proxy = text(&page, "pageProxyId")?;
        lock(&self.tabs).adopt(&self.pipe, &self.state, &proxy);
        match tokio::time::timeout_at(deadline.into(), readied).await {
            Ok(Ok(set)) => set,
            Ok(Err(_)) => Err(self.pipe.exited()),
            Err(_) => bail!("WebKit did not open a page in {}", seconds(started, deadline)),
        }
    }

    /// The page proxy, which every call about the page names.
    pub(super) fn proxy(&self) -> Result<&str> {
        self.state.proxy.get().map(String::as_str).context("WebKit has not created the page")
    }

    /// The target that shows the page; None once its web process ended.
    pub(super) fn current(&self) -> Option<String> {
        self.state.lock().current.clone()
    }

    /// The tab's events from now on, until WebKit exits.
    pub(super) fn events(&self) -> mpsc::UnboundedReceiver<Event> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.state.lock().listeners.push(sender);
        receiver
    }

    /// Closes the page with its context, waiting 1 second at most for each, and drops the
    /// events kept for it.
    pub async fn close(self) {
        let second = || Instant::now() + Duration::from_secs(1);
        if let Ok(proxy) = self.proxy() {
            let close = json!({ "pageProxyId": proxy });
            let _ = self.pipe.call("Playwright.closePage", close, second()).await;
        }
        let context = json!({ "browserContextId": self.state.context });
        let _ = self.pipe.call("Playwright.deleteContext", context, second()).await;
        let mut tabs = lock(&self.tabs);
        tabs.open.retain(|state| !Arc::ptr_eq(state, &self.state));
        if let Some(proxy) = self.state.proxy.get() {
            tabs.early.remove(proxy);
        }
        tabs.prune();
    }
}

/// A tab's context and page proxy, and the target that shows the page.
pub(super) struct State {
    context: String,
    proxy: OnceLock<String>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
pub(super) struct Inner {
    /// The target that shows the page, once the first one is set up; None once that target
    /// ended with no other committed in its place.
    pub current: Option<String>,
    /// Tells `Browser::page` how the first target's setup went.
    ready: Option<oneshot::Sender<Result<()>>>,
    listeners: Vec<mpsc::UnboundedSender<Event>>,
}

impl Inner {
    fn tell(&mut self, event: &Event) {
        self.listeners.retain(|listener| listener.send(event.clone()).is_ok());
    }
}

impl State {
    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Follows the tab's targets, then hands the event to the listeners.
    fn handle(self: &Arc<State>, pipe: &Arc<Pipe>, deadline: Instant, event: Event) {
        let params = &event.params;
        let mut inner = self.lock();
        match event.method.as_str() {
            "Target.targetCreated" if params["targetInfo"]["type"] == "page" => {
                let info = &params["targetInfo"];
                if let Some(target) = info["targetId"].as_str() {
                    let (paused, provisional) =
                        (info["isPaused"] == true, info["isProvisional"] == true);
                    let (pipe, state, target) = (pipe.clone(), self.clone(), target.to_owned());
                    let deadline = late(deadline);
                    tokio::spawn(start(pipe, state, target, deadline, paused, provisional));
                }
            }
            "Target.didCommitProvisionalTarget" => {
                inner.current = params["newTargetId"].as_str().map(str::to_owned);
            }
            // A commit names the new target first, so the current one ends only on a crash.
            "Target.targetDestroyed" if params["targetId"].as_str() == inner.current.as_deref() => {
                inner.current = None;
            }
            _ => {}
        }
        inner.tell(&event);
    }

    /// Enables the page domain of a new target by `deadline`.
    async fn set_up(
        &self,
        pipe: &Pipe,
        proxy: &str,
        target: &str,
        deadline: Instant,
    ) -> Result<()> {
        pipe.call_target(proxy, target, "Page.enable", json!({}), deadline).await?;
        Ok(())
    }
}

/// Sets up a target and lets it run by `deadline`. The tab's first target becomes the current
/// one, and its outcome goes to `Browser::page`; a provisional one becomes current when WebKit
/// commits it. A later target that cannot be set up is told to the listeners, so a navigation
/// waiting on it fails at once.
async fn start(
    pipe: Arc<Pipe>,
    state: Arc<State>,
    target: String,
    deadline: Instant,
    paused: bool,
    provisional: bool,
) {
    let set = async {
        let proxy = state.proxy.get().context("WebKit named no page proxy")?;
        state.set_up(&pipe, proxy, &target, deadline).await?;
        if !provisional {
            state.lock().current = Some(target.clone());
        }
        if paused {
            let resume = json!({ "targetId": target });
            pipe.call_proxy(proxy, "Target.resume", resume, deadline).await?;
        }
        anyhow::Ok(())
    };
    let set = set.await;
    let mut inner = state.lock();
    if !provisional && let Some(ready) = inner.ready.take() {
        let _ = ready.send(set);
        return;
    }
    let Err(error) = set else { return };
    // A provisional target the navigation dropped is gone, which is no failure.
    let error = format!("{error:#}");
    if !error.contains(MISSING) {
        let params = json!({ "targetId": target, "error": error });
        let page_proxy = state.proxy.get().cloned();
        inner.tell(&Event { method: UNSET.into(), params, page_proxy, target: Some(target) });
    }
}

/// Hands every event to the tab it names until WebKit exits, then drops what waits on a tab, so
/// that it hears of the exit.
async fn route(pipe: Arc<Pipe>, tabs: Shared) {
    while let Ok(event) = pipe.event().await {
        let params = &event.params;
        // Playwright's own events carry the page proxy among their parameters.
        let proxy = event.page_proxy.as_deref().or(params["pageProxyId"].as_str());
        let Some(proxy) = proxy.map(str::to_owned) else { continue };
        let (state, deadline) = {
            let mut tabs = lock(&tabs);
            if event.method == "Playwright.pageProxyCreated" {
                let context = params["browserContextId"].as_str();
                let state = tabs.open.iter().find(|state| Some(state.context.as_str()) == context);
                if let Some(state) = state.cloned() {
                    tabs.adopt(&pipe, &state, &proxy);
                }
            }
            let known = tabs.open.iter().find(|state| state.proxy.get() == Some(&proxy));
            match known.cloned() {
                Some(state) => (state, tabs.deadline),
                None => {
                    if tabs.open.iter().any(|state| state.proxy.get().is_none()) {
                        tabs.early.entry(proxy).or_default().push(event);
                    }
                    continue;
                }
            }
        };
        state.handle(&pipe, deadline, event);
    }
    for state in &lock(&tabs).open {
        let mut inner = state.lock();
        inner.ready.take();
        inner.listeners.clear();
    }
}

pub(super) fn text(value: &Value, key: &str) -> Result<String> {
    let text = value[key].as_str().ok_or_else(|| anyhow!("WebKit gave no {key}"))?;
    Ok(text.to_owned())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
