//! What kit does in a WebKit tab's current target: navigate, report the documents and requests
//! to `page::net`, tell the document it shows, evaluate scripts, capture, send input, move in
//! the history and resize. The methods match `page::Page`'s.

use std::collections::{HashMap, HashSet};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use futures::future::{Either, select};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::pipe::Event as Message;
use super::target::{MISSING, State, Tab, UNSET};
use crate::browser::View;
use crate::page::input::{self, Combo, KeyKind};
use crate::page::net::{Event, Listening, Net};
use crate::page::{Area, Grab, Shown, Stop, WEBKIT_SIDE};
use crate::tools;

impl Tab {
    /// Opens `url` and waits for its load event, as Chromium's goto does. Neither `deadline`
    /// nor a navigation that fails is an error: the network-idle wait after it decides, with
    /// the failure `listen` reports. A navigation within the document has no load to wait for.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let mut events = self.events();
        let navigate = json!({ "url": url, "pageProxyId": self.proxy()? });
        let navigated = self.pipe.call("Playwright.navigate", navigate, deadline).await?;
        let Some(loader) = navigated["loaderId"].as_str() else { return Ok(()) };
        // The navigation's newest provisional target, and the new document's target and main
        // frame: a cross-site one loads in a new target.
        let mut provisional: Option<String> = None;
        let mut frame = None;
        loop {
            let event = match tokio::time::timeout_at(deadline.into(), events.recv()).await {
                Err(_) => return Ok(()),
                Ok(None) => return Err(self.pipe.exited()),
                Ok(Some(event)) => event,
            };
            let params = &event.params;
            // A target the page shows or is about to show; one a later one replaced does not
            // matter any more.
            let target = params["targetId"].as_str();
            let current = || target.is_some() && target == self.state.lock().current.as_deref();
            let ours = |provisional: &Option<String>| {
                current() || (target.is_some() && target == provisional.as_deref())
            };
            match event.method.as_str() {
                "Target.targetCreated" => {
                    let info = &params["targetInfo"];
                    if info["type"] == "page" && info["isProvisional"] == true {
                        provisional = info["targetId"].as_str().map(str::to_owned);
                    }
                }
                UNSET if ours(&provisional) => {
                    bail!("{url}: {}", params["error"].as_str().unwrap_or_default())
                }
                "Target.targetDestroyed" if current() => {
                    bail!("{url}: the page's web process ended")
                }
                // The newest provisional target going before it commits is a navigation that
                // failed, which provisionalLoadFailed does not always tell; `listen` reports
                // its failure.
                "Target.targetDestroyed"
                    if target.is_some() && target == provisional.as_deref() =>
                {
                    return Ok(());
                }
                // A failure that names another navigation's loader is not this one's.
                "Playwright.provisionalLoadFailed"
                    if params["loaderId"].as_str().is_none_or(|failed| failed == loader) =>
                {
                    return Ok(());
                }
                "Page.frameNavigated"
                    if params["frame"].get("parentId").is_none()
                        && params["frame"]["loaderId"] == loader =>
                {
                    frame = Some((event.target.clone(), params["frame"]["id"].clone()));
                }
                "Page.loadEventFired"
                    if frame.as_ref().is_some_and(|(target, id)| {
                        *target == event.target && params["frameId"] == *id
                    }) =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
    }

    /// Reports the main frame's documents and loads, and the requests of every target of the
    /// tab, to `net` until the `Listening` is dropped. WebKit sends its events in order, so a
    /// request's end comes after its start.
    pub fn listen(&self, net: Arc<Mutex<Net>>) -> Listening {
        let mut events = self.events();
        let state = self.state.clone();
        Listening(tokio::spawn(async move {
            let mut follow = Follow::default();
            while let Some(message) = events.recv().await {
                let reports = follow.report(&state, &message);
                let mut net = net.lock().unwrap();
                reports.into_iter().for_each(|event| net.apply(event));
            }
        }))
    }

    /// The URL the current target's main frame shows, as kit last heard of it.
    pub fn url(&self) -> Option<String> {
        let inner = self.state.lock();
        inner.documents.get(inner.current.as_ref()?).map(|document| document.url.clone())
    }

    /// The document the current target's main frame shows, as kit last heard of it.
    pub async fn shown(&self, _deadline: Instant) -> Option<Result<Shown, Stop>> {
        let inner = self.state.lock();
        let document = inner.documents.get(inner.current.as_ref()?)?;
        Some(Ok(Shown { url: document.url.clone(), document: document.loader.clone() }))
    }

    /// Evaluates a script in the current document and returns its value, awaited when it is a
    /// promise, by the command's deadline. The error also says whether the script may have
    /// run, as Chromium's does. WebKit never answers for a promise whose document went away, so
    /// a new document or the target's end stops the wait.
    pub async fn evaluate(&self, expression: String) -> Result<Value, (Stop, bool)> {
        let (proxy, target, went) = {
            let mut inner = self.state.lock();
            let target = inner.current.clone();
            // The current target ending with no commit is a crash.
            let Some(target) = target.filter(|target| inner.targets.contains(target)) else {
                return Err((ended(), false));
            };
            let (gone, went) = oneshot::channel();
            inner.waiting.retain(|(_, gone)| !gone.is_closed());
            inner.waiting.push((target.clone(), gone));
            (self.proxy().map_err(|error| (Stop::Failed(error), false))?, target, went)
        };
        // A sender dropped as WebKit exits leaves the answer, which then fails, to decide.
        let went = async {
            if went.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        // Dropping the losing call gives up its place among the pipe's pending calls.
        match select(pin!(self.run(proxy, &target, expression)), pin!(went)).await {
            Either::Left((value, _)) => value,
            // The router told of the document's end, so it has handled the target's: the
            // current target ending with no commit is a crash, which a retry cannot mend.
            Either::Right(_) if self.ended_in(&target) == Some(true) => Err((ended(), true)),
            Either::Right(_) => Err((Stop::Reloaded(None), true)),
        }
    }

    /// Whether `target`, still the current target, was destroyed: no target was committed in
    /// its place. None while it is the current target and exists.
    fn ended_in(&self, target: &str) -> Option<bool> {
        let inner = self.state.lock();
        let (current, exists) =
            (inner.current.as_deref() == Some(target), inner.targets.contains(target));
        (!current || !exists).then_some(current && !exists)
    }

    /// A failed call's stop. A call to a target that is gone may fail before the router has
    /// handled the target's end, so this waits up to 100 ms to tell a crash from a commit.
    async fn lost(&self, target: &str, error: anyhow::Error) -> Stop {
        if !format!("{error:#}").contains(MISSING) {
            return stop(error);
        }
        let until = Instant::now() + Duration::from_millis(100);
        while self.ended_in(target).is_none() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if self.ended_in(target) == Some(true) { ended() } else { stop(error) }
    }

    /// Lets WebKit drop the object a result names, without waiting for its answer.
    fn release(&self, proxy: &str, target: &str, result: &Value) {
        if let Some(object) = result["objectId"].as_str() {
            let release = json!({ "objectId": object });
            self.pipe.notify_target(proxy, target, "Runtime.releaseObject", release);
        }
    }

    /// Runs `expression` in `target` as a script, as Chromium's Runtime.evaluate takes it, so
    /// statements and a trailing `;` work. An object, a promise among them, comes back through
    /// a second call that awaits it, since WebKit's Runtime.evaluate cannot await.
    async fn run(
        &self,
        proxy: &str,
        target: &str,
        expression: String,
    ) -> Result<Value, (Stop, bool)> {
        // A script after the deadline, as `ready`'s once a busy network used the time up or a
        // --wait-for's extra 5 s, still gets an answer, as Chromium's calls do.
        let deadline = self.deadline.max(Instant::now() + GRACE);
        let call = |method, params| self.pipe.call_target(proxy, target, method, params, deadline);
        let ran = match call("Runtime.evaluate", json!({ "expression": expression })).await {
            Ok(ran) => ran,
            Err(error) => {
                // Only a target that is gone or a document with no context never ran it.
                let text = format!("{error:#}");
                let reached = !GONE.iter().any(|sign| text.contains(sign));
                return Err((self.lost(target, error).await, reached));
            }
        };
        if ran["wasThrown"] == true {
            self.release(proxy, target, &ran["result"]);
            return Err((thrown(&ran["result"]), true));
        }
        let result = &ran["result"];
        // A primitive comes with its value, undefined with none.
        let Some(object) = result["objectId"].as_str() else {
            return Ok(result.get("value").cloned().unwrap_or(Value::Null));
        };
        let this = "function () { return this; }";
        let settle = json!({ "objectId": object, "functionDeclaration": this, "awaitPromise": true, "returnByValue": true });
        let settled = call("Runtime.callFunctionOn", settle).await;
        self.release(proxy, target, result);
        let settled = match settled {
            Ok(settled) => settled,
            Err(error) => return Err((self.lost(target, error).await, true)),
        };
        if settled["wasThrown"] == true {
            self.release(proxy, target, &settled["result"]);
            return Err((thrown(&settled["result"]), true));
        }
        Ok(settled["result"].get("value").cloned().unwrap_or(Value::Null))
    }
}

/// Captures, input, history moves and resizes, as Playwright sends them: the input to the page
/// proxy, the rest to the current target.
impl Tab {
    /// Captures `area` as `grab` says, at the view's device pixel ratio. WebKit takes whole CSS
    /// pixels. Its viewport rectangle is in the view's pixels, at the current scroll and the
    /// page's zoom, as Playwright gives it.
    pub async fn capture(&self, area: Area, grab: Grab) -> Result<Vec<u8>, Stop> {
        let (system, rect) = match area {
            Area::Page { clip, .. } => ("Page", [clip.x, clip.y, clip.width, clip.height]),
            Area::Viewport(view) => {
                ("Viewport", [0.0, 0.0, f64::from(view.width), f64::from(view.height)])
            }
        };
        let [x, y, width, height] = rect.map(|value| value.round() as i64);
        let dpr = self.state.view().dpr;
        let device = [width, height].map(|side| (side as f64 * dpr).ceil());
        if !tools::MAC && device.iter().any(|&side| side > WEBKIT_SIDE) {
            return Err(Stop::Failed(anyhow!(
                "the capture is {}x{} device pixels, past the {WEBKIT_SIDE} WebKit takes on Linux",
                device[0],
                device[1]
            )));
        }
        let mut params =
            json!({ "x": x, "y": y, "width": width, "height": height, "coordinateSystem": system });
        if let Grab::Jpeg(quality) = grab {
            params["format"] = "jpeg".into();
            params["quality"] = quality.into();
        }
        let shot = self.call_target("Page.snapshotRect", params).await?;
        let data = shot["dataURL"].as_str().and_then(|url| url.split_once(','));
        let data = data.ok_or_else(|| Stop::Failed(anyhow!("WebKit gave no screenshot")))?.1;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))
    }

    /// Clicks the left button at a point of the visual viewport, in a phone's view too, as
    /// Chromium's arm and Playwright do.
    pub async fn click(&self, x: f64, y: f64) -> Result<(), Stop> {
        let (x, y) = (x.round() as i64, y.round() as i64);
        for (kind, button, buttons) in [("move", "none", 0), ("down", "left", 1), ("up", "left", 0)]
        {
            let mut event = json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "modifiers": 0 });
            if kind != "move" {
                event["clickCount"] = 1.into();
            }
            self.call_proxy("Input.dispatchMouseEvent", event).await?;
        }
        Ok(())
    }

    /// Moves the mouse to a point of the visual viewport.
    pub async fn hover(&self, x: f64, y: f64) -> Result<(), Stop> {
        let (x, y) = (x.round() as i64, y.round() as i64);
        let event = json!({ "type": "move", "x": x, "y": y, "button": "none", "buttons": 0, "modifiers": 0 });
        self.call_proxy("Input.dispatchMouseEvent", event).await
    }

    /// Types `text` into the focused element as one input.
    pub async fn insert_text(&self, text: &str) -> Result<(), Stop> {
        self.call_target("Page.insertText", json!({ "text": text })).await.map(drop)
    }

    /// Sends `combo`'s key events. On the Mac a key down also names the editing commands it
    /// runs, as Playwright does there: WebKit on the Mac runs none by itself.
    pub async fn press(&self, combo: &Combo) -> Result<(), Stop> {
        for event in input::key_events(combo) {
            let key = event.key;
            let kind = if event.kind == KeyKind::Up { "keyUp" } else { "keyDown" };
            let mut params = json!({
                "type": kind,
                "modifiers": event.modifiers.webkit(),
                "key": key.key,
                "code": key.code,
                "windowsVirtualKeyCode": key.key_code,
                "isKeypad": key.code.starts_with("Numpad"),
            });
            if let Some(text) = event.text {
                params["text"] = text.into();
                params["unmodifiedText"] = text.into();
            }
            if cfg!(target_os = "macos") && event.kind != KeyKind::Up {
                let shortcut = format!("{}{}", event.modifiers.prefix(), key.code);
                let commands = MAC_COMMANDS.lines().find_map(|line| {
                    let mut words = line.split(' ');
                    (words.next() == Some(&shortcut)).then(|| words.collect::<Vec<_>>())
                });
                if let Some(commands) = commands {
                    params["macCommands"] = commands.into();
                }
            }
            self.call_proxy("Input.dispatchKeyEvent", params).await?;
        }
        Ok(())
    }

    /// Reloads the page when `offset` is 0, or moves one entry back or forward in its history.
    /// WebKit does not tell the entry's URL, so a move returns a script that is true once the
    /// document had a popstate of this move: an entry of the same document, even one with the
    /// same URL, or a URL the page changed itself before, is then told apart. A move to another
    /// document is a navigation the caller sees on its own.
    pub async fn go(&self, offset: i64) -> Result<Option<String>, Stop> {
        let (method, way) = match offset {
            0 => ("Page.reload", ""),
            -1 => ("Page.goBack", "back"),
            1 => ("Page.goForward", "forward"),
            _ => return Err(Stop::Failed(anyhow!("WebKit moves one history entry at a time"))),
        };
        let arrival = match offset {
            0 => None,
            _ => {
                let id = self.evaluate(MOVE.into()).await.map_err(|(stop, _)| stop)?;
                Some(format!("window.kitMoved === {id}"))
            }
        };
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let target = self.state.lock().current.clone();
        let target = target.ok_or_else(|| Stop::Failed(anyhow!("WebKit shows no page")))?;
        let deadline = self.deadline.max(Instant::now() + GRACE);
        let Err(error) = self.pipe.call_target(proxy, &target, method, json!({}), deadline).await
        else {
            return Ok(arrival);
        };
        let text = format!("{error:#}");
        if text.contains("Failed to go") {
            return Err(Stop::Failed(anyhow!("there is no page to go {way} to")));
        }
        // A move to a page of another site swaps the web process, and its target with it,
        // before the call is answered: the move happened.
        if text.contains(MISSING) {
            return Ok(arrival);
        }
        Err(self.lost(&target, error).await)
    }

    /// Sets the viewport, screen and device pixel ratio to the view's, in the current target
    /// and, once that is done, in those that come later.
    pub async fn resize(&self, view: View) -> Result<(), Stop> {
        let View { width, height, dpr, mobile, .. } = view;
        let metrics = json!({ "width": width, "height": height, "fixedLayout": mobile, "deviceScaleFactor": dpr });
        self.call_proxy("Emulation.setDeviceMetricsOverride", metrics).await?;
        if mobile {
            let angle = json!({ "angle": if width > height { 90 } else { 0 } });
            self.call_proxy("Emulation.setOrientationOverride", angle).await?;
        }
        let screen = json!({ "width": width, "height": height });
        self.call_target("Page.setScreenSizeOverride", screen).await?;
        self.state.set_view(view);
        Ok(())
    }

    /// A call to the page proxy, answered by the command's deadline or within its grace.
    async fn call_proxy(&self, method: &str, params: Value) -> Result<(), Stop> {
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let deadline = self.deadline.max(Instant::now() + GRACE);
        self.pipe.call_proxy(proxy, method, params, deadline).await.map_err(stop)?;
        Ok(())
    }

    /// A call to the current target, answered by the command's deadline or within its grace.
    async fn call_target(&self, method: &str, params: Value) -> Result<Value, Stop> {
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let target = self.state.lock().current.clone();
        let target = target.ok_or_else(|| Stop::Failed(anyhow!("WebKit shows no page")))?;
        let deadline = self.deadline.max(Instant::now() + GRACE);
        match self.pipe.call_target(proxy, &target, method, params, deadline).await {
            Ok(answer) => Ok(answer),
            Err(error) => Err(self.lost(&target, error).await),
        }
    }
}

/// Counts the history moves kit makes in the document and marks the next popstate with this
/// one's number, which it returns. A listener of an earlier move that never came runs first.
const MOVE: &str = "(() => {
  const id = (window.kitMoves = (window.kitMoves || 0) + 1);
  addEventListener('popstate', () => { window.kitMoved = id; }, { once: true });
  return id;
})()";

/// Playwright's macEditingCommands (playwright-core 1.63, coreBundle.js line 35643): a key's
/// code after the modifiers held, then the editing commands it runs on the Mac.
const MAC_COMMANDS: &str = include_str!("mac_commands.txt");

/// How long a script kit runs past the command's deadline may take.
const GRACE: Duration = Duration::from_secs(10);

/// What `listen` keeps of the tab's targets to report WebKit's events as `net::Event`s. A
/// request id is its target's own, so `listen` names each one with its target.
#[derive(Default)]
struct Follow {
    /// Each target's main frame and the document it shows.
    main: HashMap<String, (String, String)>,
    /// The counted requests in flight in each target.
    flight: HashMap<String, HashSet<String>>,
    /// The requests in flight network idle leaves out, whose redirects keep their id.
    uncounted: HashSet<String>,
    /// The main frame's document request of each loader until its navigation commits or fails.
    documents: HashMap<String, String>,
    /// The main frame's document requests until they end.
    requests: HashSet<String>,
    /// The newest provisional target until it commits, its navigation fails or a newer
    /// navigation starts in another target.
    provisional: Option<String>,
    /// The document request a provisional target took with it when it went, failed with no
    /// error of WebKit's own, until provisionalLoadFailed tells that error or another
    /// navigation starts.
    lost: Option<String>,
}

impl Follow {
    fn report(&mut self, state: &State, message: &Message) -> Vec<Event> {
        let params = &message.params;
        let target = message.target.clone().unwrap_or_default();
        let id = format!("{target}/{}", params["requestId"].as_str().unwrap_or_default());
        match message.method.as_str() {
            "Network.requestWillBeSent" => {
                let url = params["request"]["url"].as_str().unwrap_or_default();
                let flight = self.flight.entry(target.clone()).or_default();
                // Playwright's network idle leaves out favicons, with their redirects, which
                // keep the request's id, and event streams; data: and about: never reach it.
                let path = url.split(['?', '#']).next().unwrap_or_default();
                let skipped = path.ends_with("/favicon.ico")
                    || params["type"] == "EventSource"
                    || url.starts_with("data:")
                    || url.starts_with("about:");
                if self.uncounted.contains(&id) || (skipped && !flight.contains(&id)) {
                    self.uncounted.insert(id);
                    return Vec::new();
                }
                flight.insert(id.clone());
                // The main frame of a target that has shown no document yet, as its setup
                // found it.
                let frame = self.main.get(&target).map(|(frame, _)| frame.clone()).or_else(|| {
                    state.lock().documents.get(&target).map(|document| document.frame.clone())
                });
                let loader = params["loaderId"].as_str().unwrap_or_default().to_owned();
                let document = params["type"] == "Document"
                    && frame.is_some_and(|frame| params["frameId"].as_str() == Some(&frame));
                if document {
                    self.documents.insert(loader.clone(), id.clone());
                    self.requests.insert(id.clone());
                    self.lost = None;
                    // A provisional target that goes after this navigation started elsewhere
                    // was replaced, not failed.
                    if self.provisional.as_ref().is_some_and(|provisional| *provisional != target) {
                        self.provisional = None;
                    }
                }
                vec![Event::Request { id, loader, document }]
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                self.uncounted.remove(&id);
                let ended = self.flight.get_mut(&target).is_some_and(|flight| flight.remove(&id));
                let document = self.requests.remove(&id);
                if !ended {
                    return Vec::new();
                }
                if message.method == "Network.loadingFinished" {
                    return vec![Event::Finished(id)];
                }
                let error = params["errorText"].as_str().unwrap_or("failed").to_owned();
                vec![Event::Failed { id, error, document }]
            }
            "Page.frameNavigated" if params["frame"].get("parentId").is_none() => {
                let field = |key: &str| params["frame"][key].as_str().unwrap_or_default();
                let (frame, loader) = (field("id").to_owned(), field("loaderId").to_owned());
                self.documents.remove(&loader);
                self.main.insert(target, (frame, loader.clone()));
                vec![Event::Document(loader)]
            }
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                if info["type"] == "page" && info["isProvisional"] == true {
                    self.provisional = info["targetId"].as_str().map(str::to_owned);
                    self.lost = None;
                }
                Vec::new()
            }
            "Target.didCommitProvisionalTarget" => {
                if self.provisional.as_deref() == params["newTargetId"].as_str() {
                    self.provisional = None;
                }
                Vec::new()
            }
            "Page.loadEventFired" => match self.main.get(&target) {
                Some((frame, loader)) if params["frameId"].as_str() == Some(frame) => {
                    vec![Event::Load(loader.clone())]
                }
                _ => Vec::new(),
            },
            // The requests of a target that is gone are over, whether WebKit ends them or not.
            // The newest provisional target going before it commits is a navigation that
            // failed, which provisionalLoadFailed does not always tell.
            "Target.targetDestroyed" => {
                let gone = params["targetId"].as_str().unwrap_or_default();
                self.main.remove(gone);
                let flight = self.flight.remove(gone).unwrap_or_default();
                let prefix = format!("{gone}/");
                self.uncounted.retain(|id| !id.starts_with(&prefix));
                self.requests.retain(|id| !id.starts_with(&prefix));
                let mut documents: Vec<String> =
                    self.documents.values().filter(|id| id.starts_with(&prefix)).cloned().collect();
                self.documents.retain(|_, id| !id.starts_with(&prefix));
                if self.provisional.as_deref() != Some(gone) {
                    return flight.into_iter().map(Event::Finished).collect();
                }
                self.provisional = None;
                let others = flight.into_iter().filter(|id| !documents.contains(id));
                let mut events: Vec<Event> = others.map(Event::Finished).collect();
                // A navigation whose document request never started, as for provisionalLoadFailed.
                if documents.is_empty() {
                    let id = format!("{prefix}navigation");
                    events.push(Event::Request {
                        id: id.clone(),
                        loader: String::new(),
                        document: true,
                    });
                    documents.push(id);
                }
                self.lost = documents.first().cloned();
                let error = "the new page's web process ended before it showed";
                let failed = |id| Event::Failed { id, error: error.into(), document: true };
                events.extend(documents.into_iter().map(failed));
                events
            }
            // A navigation may fail before its document request starts, as one to a
            // restricted port does, so its failure then stands in for that request.
            "Playwright.provisionalLoadFailed" => {
                let loader = params["loaderId"].as_str().unwrap_or_default().to_owned();
                let error = params["error"].as_str().unwrap_or("failed to load").to_owned();
                // A navigation `lost` already failed gets WebKit's error in place of kit's.
                let known = self.documents.remove(&loader).or_else(|| self.lost.take());
                // The provisional target's navigation failed and was told of, unless the
                // failure is that of a request in another target.
                let told = match (&known, &self.provisional) {
                    (Some(id), Some(target)) => id.starts_with(&format!("{target}/")),
                    _ => true,
                };
                if told {
                    self.provisional = None;
                }
                let mut events = Vec::new();
                let id = match known {
                    Some(id) => id,
                    None => {
                        let id = format!("{loader}/navigation");
                        events.push(Event::Request { id: id.clone(), loader, document: true });
                        id
                    }
                };
                self.requests.remove(&id);
                self.flight.values_mut().for_each(|flight| _ = flight.remove(&id));
                events.push(Event::Failed { id, error, document: true });
                events
            }
            _ => Vec::new(),
        }
    }
}

fn ended() -> Stop {
    Stop::Failed(anyhow!("the page's web process ended"))
}

/// WebKit's errors for a call whose target or document is gone, so the script never ran.
const GONE: [&str; 3] = [MISSING, "Missing injected script for given", "Missing execution state"];

/// A call to a target that is gone, to a document with no context, or about an object whose
/// document went away before kit heard of it, is a reload.
fn stop(error: anyhow::Error) -> Stop {
    let text = format!("{error:#}");
    let lost = "Could not find object with given id";
    if GONE.iter().chain([&lost]).any(|sign| text.contains(sign)) {
        Stop::Reloaded(None)
    } else {
        Stop::from(error)
    }
}

/// The exception a script threw, or the reason its promise rejected with.
fn thrown(result: &Value) -> Stop {
    let text = result["description"].as_str().and_then(|text| text.lines().next());
    Stop::Failed(anyhow!("script failed: {}", text.unwrap_or("an exception")))
}
