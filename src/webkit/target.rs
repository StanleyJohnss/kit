//! WebKit's tabs: a browser context and a page proxy each, and the page targets that show the
//! page. Every target comes paused, a cross-site navigation's provisional one included, and runs
//! only once it has the tab's emulation and bootstrap script. One task reads WebKit's events and
//! hands each to its tab.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures::future::{try_join, try_join_all};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::pipe::{Event, Pipe, seconds};
use super::route;
use crate::browser::View;
use crate::output::usage;
use crate::page::bound::{self, Bound};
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
/// The event kit hands a tab's listeners when a target after the first could not be set up:
/// `{"targetId", "error"}`. Such a target never runs.
pub(super) const UNSET: &str = "kit.targetNotSetUp";

/// The open tabs, and the events of page proxies no tab knows yet: WebKit may announce a page's
/// first target before createPage's answer names its proxy.
#[derive(Default)]
struct Tabs {
    open: Vec<Arc<State>>,
    early: HashMap<String, Vec<Event>>,
}

type Shared = Arc<Mutex<Tabs>>;

impl Tabs {
    /// Gives `state` its page proxy and hands it the events that came before; `deadline`
    /// bounds the setup of the targets they announce.
    fn adopt(&mut self, pipe: &Arc<Pipe>, state: &Arc<State>, proxy: &str, deadline: Instant) {
        if state.proxy.set(proxy.to_owned()).is_err() {
            return;
        }
        for event in self.early.remove(proxy).unwrap_or_default() {
            state.handle(pipe, deadline, event);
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

/// A running WebKit: its pipe, its open tabs and the task that hands them their events.
pub struct Browser {
    pipe: Arc<Pipe>,
    tabs: Shared,
    /// How long each call kit makes on its own may take from when it starts, such as a
    /// target's setup, as with the shared Chromium.
    timeout: Duration,
    router: JoinHandle<()>,
}

impl Browser {
    /// Starts reading `pipe`'s events.
    pub(super) fn launch(pipe: Pipe, timeout: Duration) -> Browser {
        let pipe = Arc::new(pipe);
        let tabs = Shared::default();
        let router = tokio::spawn(route(pipe.clone(), tabs.clone(), timeout));
        Browser { pipe, tabs, timeout, router }
    }

    /// Enables Playwright's domain, which kit drives WebKit through.
    pub(super) async fn enable(&self) -> Result<()> {
        self.pipe.call("Playwright.enable", json!({}), Instant::now() + self.timeout).await?;
        Ok(())
    }

    pub(super) async fn close(self) {
        self.router.abort();
        self.pipe.close().await;
    }

    /// A blank page in a fresh context, emulated as `view` and `setup` in each of its targets,
    /// whose calls take the time `bound` gives them.
    pub async fn page(&self, view: View, setup: &Setup, bound: Arc<Bound>) -> Result<Tab> {
        let deadline = Instant::now() + self.timeout;
        let context = self.pipe.call("Playwright.createContext", json!({}), deadline).await?;
        let context = text(&context, "browserContextId")?;
        let (ready, readied) = oneshot::channel();
        let mut bootstrap: Vec<String> = Vec::new();
        if !view.mobile {
            bootstrap.push("delete window.orientation".into());
        }
        bootstrap.extend(PRELUDE.map(str::to_owned));
        bootstrap.extend(page::scripts(setup, Engine::Webkit, view));
        let state = Arc::new(State {
            context,
            proxy: OnceLock::new(),
            view: Mutex::new(view),
            reduced_motion: setup.reduced_motion,
            timezone: setup.timezone.clone(),
            http_auth: setup.http_auth.clone(),
            route_tx: Arc::new(Mutex::new(None)),
            bootstrap: joined(&bootstrap),
            inner: Mutex::new(Inner {
                ready: Some(ready),
                seeds: setup.auth.as_ref().map(|auth| auth.seeds()).unwrap_or_default(),
                intercepting: setup.http_auth.is_some(),
                ..Inner::default()
            }),
        });
        lock(&self.tabs).open.push(state.clone());
        let (pipe, tabs) = (self.pipe.clone(), self.tabs.clone());
        let tab = Tab { pipe, state, tabs, bound };
        match tab.open(setup, readied, deadline).await {
            Ok(()) => Ok(tab),
            Err(error) => {
                tab.close().await;
                Err(error)
            }
        }
    }
}

/// Whether a call failed because WebKit did not answer it by its deadline.
pub(super) fn timed_out(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains(super::page::TIMED_OUT)
}

/// A page and the browser context only it uses.
#[derive(Clone)]
pub struct Tab {
    pub(super) pipe: Arc<Pipe>,
    pub(super) state: Arc<State>,
    tabs: Shared,
    /// The time each call to the page gets, shared with its `page::Page`.
    pub(super) bound: Arc<Bound>,
}

impl Tab {
    /// The end of a call about the page that starts now, as the page's bound gives it.
    pub(super) fn deadline(&self) -> Instant {
        self.bound.end()
    }

    /// Runs `call`, a call about the page sent with the deadline it gets, within the time the
    /// page's bound gives it (`Bound::run`).
    pub(super) async fn bounded<T>(
        &self,
        call: impl AsyncFnOnce(Instant) -> Result<T>,
    ) -> Result<T> {
        self.bound.run(call, timed_out, self.ping(), |why| anyhow!(why)).await
    }

    /// Whether the current target answers a trivial script, with an error too, within 1 s.
    pub(super) async fn ping(&self) -> bool {
        let (Ok(proxy), Some(target)) = (self.proxy(), self.state.lock().current.clone()) else {
            return true;
        };
        let (expression, until) = (json!({ "expression": "0" }), Instant::now() + bound::PING);
        let answer = self.pipe.call_target(proxy, &target, "Runtime.evaluate", expression, until);
        match answer.await {
            Ok(_) => true,
            Err(error) => !timed_out(&error),
        }
    }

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
        // The session's cookies once per tab, so one the site renews stays renewed. WebKit's
        // refusal may quote them; a timeout or its exit does not.
        if let Some(auth) = &setup.auth {
            let cookies = auth.cookies(Engine::Webkit)?;
            if !cookies.is_empty() {
                let params = super::page::cookie_params(context, &cookies)?;
                let set = self.pipe.call("Playwright.setCookies", params, deadline).await;
                set.map_err(|error| match error.is::<super::pipe::Refused>() {
                    true => auth.refused(Engine::Webkit),
                    false => error,
                })?;
            }
        }
        let started = Instant::now();
        let page = json!({ "browserContextId": context });
        let page = self.pipe.call("Playwright.createPage", page, deadline).await?;
        let proxy = text(&page, "pageProxyId")?;
        // Start the `--http-auth` request-interception loop before adopting the proxy so the
        // first target's requests never pause without a listener.
        if let Some(http_auth) = &self.state.http_auth {
            let task = self.start_http_auth(&proxy, http_auth.clone());
            self.state.lock().auth_task = Some(task);
        }
        lock(&self.tabs).adopt(&self.pipe, &self.state, &proxy, deadline);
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

    /// Closes the page with its context, waiting 1 second at most for each.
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
        tabs.prune();
        self.state.lock().auth_task.take();
    }
}

/// A tab's emulation, which every target gets, and what its targets show.
pub(super) struct State {
    pub context: String,
    proxy: OnceLock<String>,
    /// The view as last set, which a new target gets: a resize changes it.
    view: Mutex<View>,
    reduced_motion: bool,
    timezone: Option<Zone>,
    pub http_auth: Option<Arc<page::auth::HttpAuth>>,
    /// Active route channel once `Tab::intercept` starts routing while `--http-auth` already
    /// owns interception.
    pub route_tx: Arc<Mutex<Option<mpsc::UnboundedSender<crate::page::route::Paused>>>>,
    /// Playwright's prelude and the page scripts, each in a block of its own, as one source;
    /// `source` adds the scripts added since.
    bootstrap: String,
    inner: Mutex<Inner>,
}

#[derive(Default)]
pub(super) struct Inner {
    /// The target that shows the page, once the first one is set up. A commit names the new
    /// target before the old one is destroyed, so the current one is destroyed only when its
    /// web process ends.
    pub current: Option<String>,
    /// The tab's page targets that exist: created and not yet destroyed.
    pub targets: HashSet<String>,
    /// The main frame's document in each target.
    pub documents: HashMap<String, Document>,
    /// Tells `Browser::page` how the first target's setup went.
    ready: Option<oneshot::Sender<Result<()>>>,
    /// Scripts running in a target, told when its document goes away.
    pub waiting: Vec<(String, oneshot::Sender<()>)>,
    /// The scripts `add_script` added, with their ids, in order, and the last id it gave.
    pub scripts: Vec<(String, String)>,
    /// `--auth`'s localStorage script of each origin no top document of the tab has shown yet.
    seeds: Vec<(String, String)>,
    /// Each target's turn to be sent the bootstrap script: whoever holds it reads the source
    /// and sends it, so an older source never overtakes a newer one.
    sending: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    pub added: u64,
    /// Whether the tab has routes or `--http-auth`, so every target pauses its requests.
    pub intercepting: bool,
    /// The tab-level `Network.requestIntercepted` task owned by `--http-auth`, stopped on close.
    pub auth_task: Option<crate::page::net::Listening>,
    /// The targets that exist and whose setup kit has built, with interception if the tab had
    /// routes then.
    pub prepared: HashSet<String>,
    listeners: Vec<mpsc::UnboundedSender<Event>>,
    /// The main world's execution context of the newest document of each frame, by
    /// `frame_key`.
    pub contexts: HashMap<String, i64>,
    /// The frame the tab's scripts and input go to while a step scoped to one runs.
    pub frame: Option<Frame>,
    /// Where kit last put the mouse, in the page's visual viewport.
    pub mouse: [f64; 2],
}

/// A frame's document: the target it is in, its key in `Inner::waiting` (the target, then the
/// ids of the frames from the outermost to it), its execution context, and the frame elements
/// that hold it from the top document down, each an object of its parent's document in the
/// object group `group`.
pub(super) struct Frame {
    pub target: String,
    pub key: String,
    pub context: i64,
    pub holders: Vec<String>,
    pub group: String,
}

/// What names a frame of a target in `Inner::contexts`.
pub(super) fn frame_key(target: &str, frame: &str) -> String {
    format!("{target} {frame}")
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
    fn tell(&mut self, event: &Event) {
        self.listeners.retain(|listener| listener.send(event.clone()).is_ok());
    }

    /// Fails the scripts that run in `target`, whose document went away, with those of its
    /// frames.
    fn gone(&mut self, target: &str) {
        let inside = format!("{target} ");
        self.fail(|waits| waits == target || waits.starts_with(&inside));
    }

    /// Fails the scripts that run in `frame` of `target` or in a frame inside it, whose
    /// document went away or that left the page.
    fn frame_gone(&mut self, target: &str, frame: &str) {
        let inside = format!("{target} ");
        self.fail(|waits| {
            waits.strip_prefix(&inside).is_some_and(|chain| chain.split(' ').any(|id| id == frame))
        });
    }

    fn fail(&mut self, hit: impl Fn(&str) -> bool) {
        let (gone, kept) = self.waiting.drain(..).partition(|(waits, _)| hit(waits));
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

    /// The view the tab is emulated as now.
    pub(super) fn view(&self) -> View {
        *lock(&self.view)
    }

    /// Keeps `view` for the targets that come later.
    pub(super) fn set_view(&self, view: View) {
        *lock(&self.view) = view;
    }

    /// The lock that orders the bootstrap scripts sent to `target`.
    fn sending(&self, target: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.lock().sending.entry(target.to_owned()).or_default().clone()
    }

    /// The bootstrap script every target gets: `--auth`'s localStorage seeds still due,
    /// Playwright's prelude, the page scripts, then the scripts added since.
    pub(super) fn source(&self, inner: &Inner) -> String {
        let added: Vec<String> = inner.scripts.iter().map(|(_, script)| script.clone()).collect();
        let seeds: Vec<String> = inner.seeds.iter().map(|(_, script)| script.clone()).collect();
        let mut source = self.bootstrap.clone();
        if !seeds.is_empty() {
            source = format!("{}\n;\n{source}", joined(&seeds));
        }
        if !added.is_empty() {
            source = format!("{source}\n;\n{}", joined(&added));
        }
        source
    }

    /// Follows the tab's targets and documents, then hands the event to the listeners.
    fn handle(self: &Arc<State>, pipe: &Arc<Pipe>, deadline: Instant, event: Event) {
        let params = &event.params;
        let mut inner = self.lock();
        match event.method.as_str() {
            "Target.targetCreated" if params["targetInfo"]["type"] == "page" => {
                let info = &params["targetInfo"];
                if let Some(target) = info["targetId"].as_str() {
                    inner.targets.insert(target.to_owned());
                    let (paused, provisional) =
                        (info["isPaused"] == true, info["isProvisional"] == true);
                    let (pipe, state, target) = (pipe.clone(), self.clone(), target.to_owned());
                    tokio::spawn(start(pipe, state, target, deadline, paused, provisional));
                }
            }
            // A dialog holds the page's scripts until it is answered. As Playwright does when no
            // one listens, a beforeunload one is accepted, so the navigation goes on, and any
            // other dismissed.
            "Dialog.javascriptDialogOpening" => {
                if let Some(proxy) = self.proxy.get().cloned() {
                    let accept = params["type"] == "beforeunload";
                    let (pipe, answer) = (pipe.clone(), json!({ "accept": accept }));
                    let deadline = Instant::now() + Duration::from_secs(5);
                    tokio::spawn(async move {
                        let method = "Dialog.handleJavaScriptDialog";
                        let _ = pipe.call_proxy(&proxy, method, answer, deadline).await;
                    });
                }
            }
            "Target.didCommitProvisionalTarget" => {
                inner.current = params["newTargetId"].as_str().map(str::to_owned);
            }
            "Target.targetDestroyed" => {
                if let Some(target) = params["targetId"].as_str() {
                    inner.targets.remove(target);
                    inner.sending.remove(target);
                    inner.prepared.remove(target);
                    inner.documents.remove(target);
                    let inside = format!("{target} ");
                    inner.contexts.retain(|key, _| !key.starts_with(&inside));
                    inner.gone(target);
                }
            }
            "Page.frameNavigated" if params["frame"].get("parentId").is_none() => {
                // The origin's localStorage script goes once its first top document is here.
                let origin = params["frame"]["url"].as_str().and_then(page::auth::origin);
                let before = inner.seeds.len();
                inner.seeds.retain(|(seeded, _)| Some(seeded) != origin.as_ref());
                if let Some(origin) = origin.filter(|_| inner.seeds.len() < before) {
                    let (pipe, state) = (pipe.clone(), self.clone());
                    let deadline = Instant::now() + Duration::from_secs(5);
                    tokio::spawn(async move {
                        if bootstrap(&pipe, &state, deadline).await.is_err() {
                            page::auth::undropped(&origin);
                        }
                    });
                }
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
            // A frame's new document ends the scripts that ran in its old one and in the frames
            // inside it, as does a frame leaving the page, which takes its context along.
            "Page.frameNavigated" => {
                if let (Some(target), Some(frame)) = (&event.target, params["frame"]["id"].as_str())
                {
                    inner.frame_gone(target, frame);
                }
            }
            "Page.frameDetached" => {
                if let (Some(target), Some(frame)) = (&event.target, params["frameId"].as_str()) {
                    inner.contexts.remove(&frame_key(target, frame));
                    inner.frame_gone(target, frame);
                }
            }
            "Runtime.executionContextCreated" if params["context"]["type"] == "normal" => {
                let context = &params["context"];
                if let (Some(target), Some(frame), Some(id)) =
                    (&event.target, context["frameId"].as_str(), context["id"].as_i64())
                {
                    inner.contexts.insert(frame_key(target, frame), id);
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
        inner.tell(&event);
    }

    /// Sets up a new target as Playwright does by `deadline`, the page proxy too for the tab's
    /// first, and gives the document it shows. The calls go together and are answered
    /// together.
    async fn set_up(
        &self,
        pipe: &Pipe,
        proxy: &str,
        target: &str,
        first: bool,
        deadline: Instant,
    ) -> Result<Document> {
        let View { width, height, dpr, mobile, dark } = self.view();
        let turn = self.sending(target);
        let _turn = turn.lock().await;
        // The main frame comes in getResourceTree's answer, sent right after Page.enable.
        const TREE: usize = 1;
        let mut calls = vec![
            ("Page.enable", json!({})),
            ("Page.getResourceTree", json!({})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({})),
            ("Console.enable", json!({})),
            ("Page.overrideUserAgent", json!({ "value": if mobile { IPHONE } else { DESKTOP } })),
            ("Page.setEmulatedMedia", json!({ "media": "" })),
            ("Page.setForcedColors", json!({ "forcedColors": "None" })),
            ("Page.setBootstrapScript", json!({ "source": self.source(&self.lock()) })),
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
        let intercepting = {
            let mut inner = self.lock();
            // A target destroyed before its setup has no requests to pause.
            if inner.targets.contains(target) {
                inner.prepared.insert(target.to_owned());
            }
            inner.intercepting
        };
        if intercepting {
            calls.extend(route::interception(true));
        }
        let calls = calls
            .into_iter()
            .map(|(method, params)| pipe.call_target(proxy, target, method, params, deadline));
        let mut proxy_calls = Vec::new();
        if first {
            let metrics = json!({ "width": width, "height": height, "fixedLayout": mobile, "deviceScaleFactor": dpr });
            proxy_calls.push(("Dialog.enable", json!({})));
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
        Document::of(&replies[TREE]["frameTree"]["frame"]).context("WebKit gave no main frame")
    }

    /// A time zone WebKit calls invalid ("Invalid time zone" or, in other builds, "Invalid
    /// timezone") as a usage error that names where it was set; any other failure, such as a
    /// missing method, keeps WebKit's message.
    fn refused(&self, error: anyhow::Error) -> anyhow::Error {
        let text = format!("{error:#}");
        match &self.timezone {
            Some(zone) if text.contains("Page.setTimeZone:") && text.contains("nvalid") => {
                usage(format!("{}: {}: WebKit does not know it", zone.from, zone.name))
            }
            _ => error,
        }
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
        let document = state.set_up(&pipe, proxy, &target, !provisional, deadline).await?;
        {
            let mut inner = state.lock();
            // A target destroyed while it was set up is gone, as a call to it would say.
            if !inner.targets.contains(&target) {
                bail!("WebKit: {MISSING}");
            }
            inner.documents.entry(target.clone()).or_insert(document);
            if !provisional {
                inner.current = Some(target.clone());
            }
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
        // The first target destroyed while it was set up is a web process that ended.
        let set = set.map_err(|error| match format!("{error:#}").contains(MISSING) {
            true => anyhow!("the page's web process ended"),
            false => error,
        });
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
/// that it hears of the exit. `timeout` from each event bounds the setup of the targets it
/// announces.
async fn route(pipe: Arc<Pipe>, tabs: Shared, timeout: Duration) {
    while let Ok(event) = pipe.event().await {
        let deadline = Instant::now() + timeout;
        let params = &event.params;
        // Playwright's own events carry the page proxy among their parameters.
        let proxy = event.page_proxy.as_deref().or(params["pageProxyId"].as_str());
        let Some(proxy) = proxy.map(str::to_owned) else { continue };
        let state = {
            let mut tabs = lock(&tabs);
            if event.method == "Playwright.pageProxyCreated" {
                let context = params["browserContextId"].as_str();
                let state = tabs.open.iter().find(|state| Some(state.context.as_str()) == context);
                if let Some(state) = state.cloned() {
                    tabs.adopt(&pipe, &state, &proxy, deadline);
                }
            }
            let known = tabs.open.iter().find(|state| state.proxy.get() == Some(&proxy));
            match known.cloned() {
                Some(state) => state,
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
        inner.waiting.clear();
    }
}

/// `scripts` as one source, each in a block of its own: one throwing script, or one that ends in
/// a `//` comment, leaves the next whole.
fn joined(scripts: &[String]) -> String {
    let blocks: Vec<String> =
        scripts.iter().map(|script| format!("try {{\n{script}\n}} catch {{}}")).collect();
    blocks.join("\n;\n")
}

pub(super) fn text(value: &Value, key: &str) -> Result<String> {
    let text = value[key].as_str().ok_or_else(|| anyhow!("WebKit gave no {key}"))?;
    Ok(text.to_owned())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Tab::bootstrap` for the tab of `state`.
pub(super) async fn bootstrap(pipe: &Pipe, state: &State, deadline: Instant) -> Result<()> {
    let proxy = state.proxy.get().context("WebKit has not created the page")?;
    let targets = state.lock().targets.iter().cloned().collect::<Vec<_>>();
    let send = async |target: String| {
        let turn = state.sending(&target);
        let _turn = turn.lock().await;
        let params = json!({ "source": state.source(&state.lock()) });
        let method = "Page.setBootstrapScript";
        match pipe.call_target(proxy, &target, method, params, deadline).await {
            Err(error) if !format!("{error:#}").contains(MISSING) => Err(error),
            _ => Ok(()),
        }
    };
    try_join_all(targets.into_iter().map(send)).await?;
    Ok(())
}
