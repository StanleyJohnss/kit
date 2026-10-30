//! WebKit's tabs: a browser context and a page proxy each, and the page targets that show the
//! page. Every target comes paused, a cross-site navigation's provisional one included, and runs
//! only once it has the tab's emulation and bootstrap script. One task reads WebKit's events and
//! hands each to its tab.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures::future::{try_join, try_join_all};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::pipe::{Event, Pipe, seconds};
use crate::browser::View;
use crate::output::usage;
use crate::page::{self, Engine, Setup, clock::Zone};

/// The user agents Playwright 1.63 gives WebKit: Safari on a Mac, and its iPhone descriptors'.
const DESKTOP: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.6 Safari/605.1.15";
const IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.6 Mobile/15E148 Safari/604.1";

/// WebKit's settings Playwright overrides on every page, with whether a phone has them on.
const SETTINGS: [(&str, bool); 7] = [
    ("FullScreenEnabled", false),
    ("NotificationsEnabled", false),
    ("PointerLockEnabled", false),
    ("InputTypeMonthEnabled", true),
    ("InputTypeWeekEnabled", true),
    ("FixedBackgroundsPaintRelativeToDocument", true),
    ("PushAPIEnabled", false),
];

/// What Playwright's bootstrap script gives every page, after `delete window.orientation` on a
/// desktop: Safari's globals the WPE build lacks.
const PRELUDE: [&str; 3] = [
    r#"if (!window.safari) window.safari = { pushNotification: { toString() { return "[object SafariRemoteNotification]"; } } };"#,
    "if (!window.GestureEvent) window.GestureEvent = function GestureEvent() {};",
    "(() => { window.PublicKeyCredential ??= { async getClientCapabilities() { return {}; }, async isConditionalMediationAvailable() { return false; }, async isUserVerifyingPlatformAuthenticatorAvailable() { return false; } }; })();",
];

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

    /// A blank page in a fresh context, emulated as `view` and `setup` in each of its targets.
    pub async fn page(&self, view: View, setup: &Setup) -> Result<Tab> {
        let deadline = Instant::now() + self.timeout;
        let context = self.pipe.call("Playwright.createContext", json!({}), deadline).await?;
        let context = text(&context, "browserContextId")?;
        let (ready, readied) = oneshot::channel();
        let mut bootstrap: Vec<String> = Vec::new();
        if !view.mobile {
            bootstrap.push("delete window.orientation".into());
        }
        bootstrap.extend(PRELUDE.map(str::to_owned));
        bootstrap.extend(page::scripts(setup, Engine::Webkit));
        let state = Arc::new(State {
            context,
            proxy: OnceLock::new(),
            view,
            reduced_motion: setup.reduced_motion,
            timezone: setup.timezone.clone(),
            bootstrap: bootstrap.join(";\n"),
            timeout: self.timeout,
            inner: Mutex::new(Inner { ready: Some(ready), ..Inner::default() }),
        });
        lock(&self.tabs).push(state.clone());
        let tab = Tab { pipe: self.pipe.clone(), state, tabs: self.tabs.clone() };
        match tab.open(setup, readied, deadline).await {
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
    /// Sets the context's languages and creates the page, whose first target `start` sets up.
    async fn open(
        &self,
        setup: &Setup,
        readied: oneshot::Receiver<Result<()>>,
        deadline: Instant,
    ) -> Result<()> {
        let context = &self.state.context;
        if let Some(locale) = &setup.locale {
            let languages = json!({ "browserContextId": context, "languages": [locale.tag] });
            self.pipe.call("Playwright.setLanguages", languages, deadline).await?;
        }
        let started = Instant::now();
        let page = json!({ "browserContextId": context });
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

/// A tab's emulation, which every target gets, and what its targets show.
pub(super) struct State {
    context: String,
    proxy: OnceLock<String>,
    view: View,
    reduced_motion: bool,
    timezone: Option<Zone>,
    /// Playwright's prelude and the page scripts, as one source.
    bootstrap: String,
    pub(super) timeout: Duration,
    inner: Mutex<Inner>,
}

#[derive(Default)]
pub(super) struct Inner {
    /// The target that shows the page, once the first one is set up.
    pub current: Option<String>,
    /// The main frame's document in each target.
    pub documents: HashMap<String, Document>,
    /// Why a provisional target's setup failed, for the navigation that waits on it.
    pub failed: Option<String>,
    /// Tells `Browser::page` how the first target's setup went.
    ready: Option<oneshot::Sender<Result<()>>>,
    /// Scripts running in a target, told when its document goes away.
    pub waiting: Vec<(String, oneshot::Sender<()>)>,
    listeners: Vec<mpsc::UnboundedSender<Event>>,
}

/// The document a main frame shows.
pub(super) struct Document {
    pub frame: String,
    pub loader: String,
    pub url: String,
}

impl Document {
    fn of(frame: &Value) -> Option<Document> {
        let field = |key: &str| frame[key].as_str().map(str::to_owned);
        Some(Document { frame: field("id")?, loader: field("loaderId")?, url: field("url")? })
    }
}

impl Inner {
    /// Fails the scripts that run in `target`, whose document went away.
    fn gone(&mut self, target: &str) {
        let (gone, kept) = self.waiting.drain(..).partition(|(waits, _)| waits == target);
        self.waiting = kept;
        for (_, sender) in gone {
            let _ = sender.send(());
        }
    }
}

impl State {
    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Follows the tab's targets and documents, then hands the event to the listeners.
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
            "Target.targetDestroyed" => {
                if let Some(target) = params["targetId"].as_str() {
                    inner.documents.remove(target);
                    inner.gone(target);
                }
            }
            "Page.frameNavigated" if params["frame"].get("parentId").is_none() => {
                if let (Some(target), Some(document)) =
                    (&event.target, Document::of(&params["frame"]))
                {
                    let old = inner.documents.get(target).map(|old| old.loader.as_str());
                    if old != Some(document.loader.as_str()) {
                        inner.gone(target);
                    }
                    inner.documents.insert(target.clone(), document);
                }
            }
            "Page.navigatedWithinDocument" => {
                let document =
                    event.target.as_ref().and_then(|target| inner.documents.get_mut(target));
                if let Some(document) = document
                    && params["frameId"].as_str() == Some(&document.frame)
                    && let Some(url) = params["url"].as_str()
                {
                    document.url = url.to_owned();
                }
            }
            _ => {}
        }
        inner.listeners.retain(|listener| listener.send(event.clone()).is_ok());
    }

    /// Sets up a new target as Playwright does, the page proxy too for the tab's first, and
    /// gives the document it shows. The calls go together and are answered together.
    async fn set_up(
        &self,
        pipe: &Pipe,
        proxy: &str,
        target: &str,
        first: bool,
    ) -> Result<Document> {
        let deadline = Instant::now() + self.timeout;
        let View { width, height, dpr, mobile, dark } = self.view;
        let mut calls = vec![
            ("Page.enable", json!({})),
            ("Page.getResourceTree", json!({})),
            ("Runtime.enable", json!({})),
            ("Page.overrideUserAgent", json!({ "value": if mobile { IPHONE } else { DESKTOP } })),
            ("Page.setEmulatedMedia", json!({ "media": "" })),
            ("Page.setForcedColors", json!({ "forcedColors": "None" })),
            ("Page.setBootstrapScript", json!({ "source": self.bootstrap })),
            ("Page.setScreenSizeOverride", json!({ "width": width, "height": height })),
            ("Page.setTouchEmulationEnabled", json!({ "enabled": mobile })),
        ];
        let motion = if self.reduced_motion { "Reduce" } else { "NoPreference" };
        let preferences = [
            ("PrefersColorScheme", if dark { "Dark" } else { "Light" }),
            ("PrefersReducedMotion", motion),
            ("PrefersContrast", "NoPreference"),
        ];
        for (name, value) in preferences {
            calls.push(("Page.overrideUserPreference", json!({ "name": name, "value": value })));
        }
        for (setting, phone) in SETTINGS {
            let value = mobile == phone;
            calls.push(("Page.overrideSetting", json!({ "setting": setting, "value": value })));
        }
        if let Some(zone) = &self.timezone {
            calls.push(("Page.setTimeZone", json!({ "timeZone": zone.name })));
        }
        let calls = calls
            .into_iter()
            .map(|(method, params)| pipe.call_target(proxy, target, method, params, deadline));
        let mut proxy_calls = Vec::new();
        if first {
            let metrics = json!({ "width": width, "height": height, "fixedLayout": mobile, "deviceScaleFactor": dpr });
            proxy_calls.push(("Emulation.setActiveAndFocused", json!({ "active": true })));
            proxy_calls.push(("Emulation.setDeviceMetricsOverride", metrics));
            if mobile {
                let angle = if width > height { 90 } else { 0 };
                proxy_calls.push(("Emulation.setOrientationOverride", json!({ "angle": angle })));
            }
        }
        let proxy_calls = proxy_calls
            .into_iter()
            .map(|(method, params)| pipe.call_proxy(proxy, method, params, deadline));
        let (replies, _) = try_join(try_join_all(calls), try_join_all(proxy_calls))
            .await
            .map_err(|error| self.refused(error))?;
        Document::of(&replies[1]["frameTree"]["frame"]).context("WebKit gave no main frame")
    }

    /// A time zone WebKit does not know as a usage error that names where it was set.
    fn refused(&self, error: anyhow::Error) -> anyhow::Error {
        match &self.timezone {
            Some(zone) if format!("{error:#}").contains("Page.setTimeZone:") => {
                usage(format!("{}: {}: WebKit does not know it", zone.from, zone.name))
            }
            _ => error,
        }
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
        let document = state.set_up(&pipe, proxy, &target, !provisional).await?;
        {
            let mut inner = state.lock();
            inner.documents.entry(target.clone()).or_insert(document);
            if !provisional {
                inner.current = Some(target.clone());
            }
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
        inner.waiting.clear();
    }
}

pub(super) fn text(value: &Value, key: &str) -> Result<String> {
    let text = value[key].as_str().ok_or_else(|| anyhow!("WebKit gave no {key}"))?;
    Ok(text.to_owned())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
