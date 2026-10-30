//! WebKit's tabs: a browser context and a page proxy each, and the page targets that show the
//! page. Every target comes paused, a cross-site navigation's provisional one included, and runs
//! once kit has set it up. One task reads WebKit's events and hands each to its tab.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::pipe::{Event, Pipe, seconds};

/// The error WebKit gives a call to a target that is gone.
pub(super) const MISSING: &str = "Missing target for given targetId";

type Tabs = Arc<Mutex<Vec<Arc<State>>>>;

/// A running WebKit: its pipe, its open tabs and the task that hands them their events.
pub struct Browser {
    pipe: Arc<Pipe>,
    tabs: Tabs,
    /// The bound of each call kit makes on its own, such as a target's setup: the command's
    /// timeout, as chromiumoxide bounds each request.
    timeout: Duration,
    router: JoinHandle<()>,
}

impl Browser {
    /// Starts reading `pipe`'s events.
    pub(super) fn launch(pipe: Pipe, timeout: Duration) -> Browser {
        let pipe = Arc::new(pipe);
        let tabs = Tabs::default();
        let router = tokio::spawn(route(pipe.clone(), tabs.clone()));
        Browser { pipe, tabs, timeout, router }
    }

    /// Enables Playwright's domain, which kit drives WebKit through.
    pub(super) async fn enable(&self) -> Result<()> {
        let deadline = Instant::now() + self.timeout;
        self.pipe.call("Playwright.enable", json!({}), deadline).await?;
        Ok(())
    }

    pub(super) async fn close(self) {
        self.router.abort();
        self.pipe.close().await;
    }

    /// A blank page in a fresh context.
    pub async fn page(&self) -> Result<Tab> {
        let deadline = Instant::now() + self.timeout;
        let context = self.pipe.call("Playwright.createContext", json!({}), deadline).await?;
        let context = text(&context, "browserContextId")?;
        let (ready, readied) = oneshot::channel();
        let state = Arc::new(State {
            context,
            proxy: OnceLock::new(),
            timeout: self.timeout,
            inner: Mutex::new(Inner { ready: Some(ready), ..Inner::default() }),
        });
        lock(&self.tabs).push(state.clone());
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
    tabs: Tabs,
}

impl Tab {
    /// Creates the page, whose first target `start` sets up.
    async fn open(&self, readied: oneshot::Receiver<Result<()>>, deadline: Instant) -> Result<()> {
        let started = Instant::now();
        let page = json!({ "browserContextId": self.state.context });
        let page = self.pipe.call("Playwright.createPage", page, deadline).await?;
        let _ = self.state.proxy.set(text(&page, "pageProxyId")?);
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

    /// The target that shows the page.
    pub(super) fn current(&self) -> Option<String> {
        self.state.lock().current.clone()
    }

    /// The tab's events from now on, until WebKit exits.
    pub(super) fn events(&self) -> mpsc::UnboundedReceiver<Event> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.state.lock().listeners.push(sender);
        receiver
    }

    /// Closes the page with its context, waiting 5 seconds at most.
    pub async fn close(self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        if let Ok(proxy) = self.proxy() {
            let close = json!({ "pageProxyId": proxy });
            let _ = self.pipe.call("Playwright.closePage", close, deadline).await;
        }
        let context = json!({ "browserContextId": self.state.context });
        let _ = self.pipe.call("Playwright.deleteContext", context, deadline).await;
        lock(&self.tabs).retain(|state| !Arc::ptr_eq(state, &self.state));
    }
}

/// A tab's context and page proxy, and the target that shows the page.
pub(super) struct State {
    context: String,
    proxy: OnceLock<String>,
    pub(super) timeout: Duration,
    inner: Mutex<Inner>,
}

#[derive(Default)]
pub(super) struct Inner {
    /// The target that shows the page, once the first one is set up.
    pub current: Option<String>,
    /// Why a provisional target's setup failed, for the navigation that waits on it.
    pub failed: Option<String>,
    /// Tells `Browser::page` how the first target's setup went.
    ready: Option<oneshot::Sender<Result<()>>>,
    listeners: Vec<mpsc::UnboundedSender<Event>>,
}

impl State {
    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Follows the tab's targets, then hands the event to the listeners.
    fn handle(self: &Arc<State>, pipe: &Arc<Pipe>, event: Event) {
        let params = &event.params;
        let mut inner = self.lock();
        match event.method.as_str() {
            "Target.targetCreated" if params["targetInfo"]["type"] == "page" => {
                let info = &params["targetInfo"];
                if let Some(target) = info["targetId"].as_str() {
                    let (paused, provisional) =
                        (info["isPaused"] == true, info["isProvisional"] == true);
                    let (pipe, state) = (pipe.clone(), self.clone());
                    tokio::spawn(start(pipe, state, target.to_owned(), paused, provisional));
                }
            }
            "Target.didCommitProvisionalTarget" => {
                inner.current = params["newTargetId"].as_str().map(str::to_owned);
            }
            _ => {}
        }
        inner.listeners.retain(|listener| listener.send(event.clone()).is_ok());
    }

    /// Enables the page domain of a new target.
    async fn set_up(&self, pipe: &Pipe, proxy: &str, target: &str) -> Result<()> {
        let deadline = Instant::now() + self.timeout;
        pipe.call_target(proxy, target, "Page.enable", json!({}), deadline).await?;
        Ok(())
    }
}

/// Sets up a target and lets it run. The tab's first target becomes the current one, and its
/// outcome goes to `Browser::page`; a provisional one becomes current when WebKit commits it.
async fn start(
    pipe: Arc<Pipe>,
    state: Arc<State>,
    target: String,
    paused: bool,
    provisional: bool,
) {
    let set = async {
        let proxy = state.proxy.get().context("WebKit named no page proxy")?;
        state.set_up(&pipe, proxy, &target).await?;
        if !provisional {
            state.lock().current = Some(target.clone());
        }
        if paused {
            let deadline = Instant::now() + state.timeout;
            let resume = json!({ "targetId": target });
            pipe.call_proxy(proxy, "Target.resume", resume, deadline).await?;
        }
        anyhow::Ok(())
    };
    let set = set.await;
    let mut inner = state.lock();
    if !provisional {
        if let Some(ready) = inner.ready.take() {
            let _ = ready.send(set);
        }
    } else if let Err(error) = set {
        // A provisional target the navigation dropped is gone, which is no failure.
        let error = format!("{error:#}");
        if !error.contains(MISSING) {
            inner.failed = Some(error);
        }
    }
}

/// Hands every event to the tab it names until WebKit exits, then drops what waits on a tab, so
/// that it hears of the exit.
async fn route(pipe: Arc<Pipe>, tabs: Tabs) {
    while let Ok(event) = pipe.event().await {
        let params = &event.params;
        let state = {
            let tabs = lock(&tabs);
            if event.method == "Playwright.pageProxyCreated" {
                let context = params["browserContextId"].as_str();
                let state = tabs.iter().find(|state| Some(state.context.as_str()) == context);
                if let (Some(state), Some(proxy)) = (state, params["pageProxyId"].as_str()) {
                    let _ = state.proxy.set(proxy.to_owned());
                }
            }
            // Playwright's own events carry the page proxy among their parameters.
            let proxy = event.page_proxy.as_deref().or(params["pageProxyId"].as_str());
            tabs.iter()
                .find(|state| proxy.is_some() && state.proxy.get().map(String::as_str) == proxy)
                .cloned()
        };
        if let Some(state) = state {
            state.handle(&pipe, event);
        }
    }
    for state in lock(&tabs).iter() {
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
