//! What kit does in a WebKit tab's current target: navigate, report the documents and requests
//! to `page::net`, tell the document it shows, evaluate scripts, capture, send input, move in
//! the history and resize. The methods match `page::Page`'s.

use std::collections::{HashMap, HashSet};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use futures::future::{Either, select};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::pipe::Event as Message;
use super::target::{Inner, MISSING, State, Tab, UNSET};
use crate::browser::View;
use crate::page::cdp::moves;
use crate::page::input::{self, Combo, KeyKind};
use crate::page::net::{Event, Listening, Net};
use crate::page::{Area, Cookie, Grab, Shown, Stop, WEBKIT_SIDE};
use crate::tools;

impl Tab {
    /// Opens `url` and waits for its load event, as Chromium's goto does. Neither `deadline`
    /// nor a navigation that fails is an error: the network-idle wait after it decides, with
    /// the failure `listen` reports. A navigation within the document has no load to wait for.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let mut events = self.events();
        let navigate = json!({ "url": url, "pageProxyId": self.proxy()? });
        // A navigation that runs out at `deadline`, before the bound's end, is no error, as
        // Chromium's goto: the network-idle wait decides, so both engines report a hang alike.
        let navigate =
            async |_| match self.pipe.call("Playwright.navigate", navigate, deadline).await {
                Err(error) if super::target::timed_out(&error) => Ok(Value::Null),
                answer => answer,
            };
        let navigated = self.bound.run(navigate, |_| false, self.ping(), |why| anyhow!(why));
        let navigated = navigated.await?;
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

    /// Sets `cookies` in the tab's context for the host of each one's URL, before the page
    /// loads, as Playwright does for a cookie given with a URL; `page::cookies_for` decides
    /// which are Secure under WebKit.
    pub async fn set_cookies(&self, cookies: &[Cookie]) -> Result<()> {
        if cookies.is_empty() {
            return Ok(());
        }
        let params = cookie_params(&self.state.context, cookies)?;
        let set =
            self.bounded(async |by| self.pipe.call("Playwright.setCookies", params, by).await);
        let set = set.await;
        set.map_err(|error| anyhow!("[page] cookies: {error:#}"))?;
        Ok(())
    }

    /// The cookies of the tab's browser context, HttpOnly ones included, that `--auth` would send
    /// the session `hosts` (`auth::listed`: their site family and Domain cookies of their parent
    /// domains), and how many others it holds.
    pub async fn context_cookies(&self, hosts: &[String]) -> Result<(Vec<Cookie>, usize)> {
        let params = json!({ "browserContextId": self.state.context });
        let got =
            self.bounded(async |by| self.pipe.call("Playwright.getAllCookies", params, by).await);
        let got = got.await.map_err(|error| anyhow!("reading the tab's cookies: {error:#}"))?;
        crate::page::auth::listed(&got["cookies"], crate::page::Engine::Webkit, hosts)
    }

    /// Cookie names and security flags for `hosts`, never reading or returning any cookie value.
    pub async fn cookie_flags(
        &self,
        hosts: &[String],
    ) -> Result<Vec<crate::page::auth::CookieInfo>> {
        let params = json!({ "browserContextId": self.state.context });
        let got =
            self.bounded(async |by| self.pipe.call("Playwright.getAllCookies", params, by).await);
        let got = got.await.map_err(|error| anyhow!("reading the tab's cookies: {error:#}"))?;
        crate::page::auth::cookie_flags(&got["cookies"], crate::page::Engine::Webkit, hosts)
    }

    /// Adds a script that runs before the page's own in every later document of the tab, after
    /// the setup's, and returns its id for `remove_script`. A script WebKit did not take is
    /// taken back from the targets that took it, as far as they answer.
    pub async fn add_script(&self, source: String) -> Result<String> {
        let id = {
            let mut inner = self.state.lock();
            inner.added += 1;
            let id = inner.added.to_string();
            inner.scripts.push((id.clone(), source));
            id
        };
        if let Err(error) = self.bounded(async |by| self.bootstrap(by).await).await {
            self.state.lock().scripts.retain(|(added, _)| *added != id);
            // A page that stopped answering will not answer the rollback either.
            if self.bound.broken().is_none() {
                let _ = self.bootstrap(Instant::now() + Duration::from_secs(2)).await;
            }
            return Err(error);
        }
        Ok(id)
    }

    /// Removes a script `add_script` added, so later documents no longer run it.
    pub async fn remove_script(&self, id: &str) -> Result<()> {
        self.state.lock().scripts.retain(|(added, _)| added != id);
        self.bounded(async |by| self.bootstrap(by).await).await
    }

    /// Gives every target of the tab, a provisional one too, the bootstrap script with the
    /// scripts added now, answered by `deadline`. WebKit keeps one such script per target, so
    /// each change sends it whole; a target that is gone needs none.
    async fn bootstrap(&self, deadline: Instant) -> Result<()> {
        super::target::bootstrap(&self.pipe, &self.state, deadline).await
    }

    /// The URL the current target's main frame shows, as kit last heard of it.
    pub fn url(&self) -> Option<String> {
        let inner = self.state.lock();
        inner.documents.get(inner.current.as_ref()?).map(|document| document.url.clone())
    }

    /// The document the current target's main frame shows, as kit last heard of it.
    pub fn shown(&self) -> Option<Shown> {
        let inner = self.state.lock();
        let document = inner.documents.get(inner.current.as_ref()?)?;
        Some(Shown { url: document.url.clone(), document: document.loader.clone() })
    }

    /// Evaluates a script in the current document, or the frame's that `enter` chose, and
    /// returns its value, awaited when it is a promise, by the command's deadline. The error
    /// also says whether the script may have run, as Chromium's does. WebKit never answers for a
    /// promise whose document went away, so a new document or the target's end stops the wait.
    pub async fn evaluate(&self, expression: String) -> Result<Value, (Stop, bool)> {
        self.evaluate_as(expression, false).await
    }

    /// `evaluate`, as from a user gesture when `gesture` says so, as Playwright's scripts all
    /// run: WebKit lets only such a script use the clipboard.
    pub async fn evaluate_as(
        &self,
        expression: String,
        gesture: bool,
    ) -> Result<Value, (Stop, bool)> {
        let (proxy, target, context, went) = {
            let mut inner = self.state.lock();
            let (target, context, key) = scope(&inner).map_err(|stop| (stop, false))?;
            let (gone, went) = oneshot::channel();
            inner.waiting.retain(|(_, gone)| !gone.is_closed());
            inner.waiting.push((key, gone));
            (self.proxy().map_err(|error| (Stop::Failed(error), false))?, target, context, went)
        };
        // A sender dropped as WebKit exits leaves the answer, which then fails, to decide.
        let went = async {
            if went.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        // Dropping the losing call gives up its place among the pipe's pending calls.
        let run = self.run(proxy, &target, context, expression, gesture);
        match select(pin!(run), pin!(went)).await {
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

    /// Runs `expression` in `target`, in the execution context `context` if given, as a script,
    /// as Chromium's Runtime.evaluate takes it, so statements and a trailing `;` work. An object,
    /// a promise among them, comes back through a second call that awaits it, since WebKit's
    /// Runtime.evaluate cannot await. `gesture`: as from a user gesture.
    async fn run(
        &self,
        proxy: &str,
        target: &str,
        context: Option<i64>,
        expression: String,
        gesture: bool,
    ) -> Result<Value, (Stop, bool)> {
        let call = async |method: &str, params: Value| {
            self.bounded(async |by| self.pipe.call_target(proxy, target, method, params, by).await)
                .await
        };
        let mut params = json!({ "expression": expression, "emulateUserGesture": gesture });
        if let Some(context) = context {
            params["contextId"] = context.into();
        }
        let ran = match call("Runtime.evaluate", params).await {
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
        self.mouse_event("move", [x, y], false).await?;
        self.press_mouse([x, y]).await?;
        self.mouse_event("up", [x, y], false).await
    }

    /// Presses the left button at a point of the visual viewport. A press that fails, which
    /// the bound may cut after it landed, is followed by a release there.
    async fn press_mouse(&self, at: [f64; 2]) -> Result<(), Stop> {
        let pressed = self.mouse_event("down", at, true).await;
        if pressed.is_err() {
            let _ = self.mouse_event("up", at, false).await;
        }
        pressed
    }

    /// Moves the mouse to a point of the visual viewport.
    pub async fn hover(&self, x: f64, y: f64) -> Result<(), Stop> {
        self.mouse_event("move", [x, y], false).await
    }

    /// Sends a mouse event of the left button at a point of the visual viewport; `held` says the
    /// button is down while the mouse moves.
    async fn mouse_event(&self, kind: &str, at: [f64; 2], held: bool) -> Result<(), Stop> {
        let button = if kind == "move" && !held { "none" } else { "left" };
        let [x, y] = at.map(|value| value.round() as i64);
        let mut event = json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": i64::from(held), "modifiers": 0 });
        if kind != "move" {
            event["clickCount"] = 1.into();
        }
        // An event the bound cuts short may still land: a drag that fails lets go there.
        self.state.lock().mouse = at;
        self.call_proxy("Input.dispatchMouseEvent", event).await
    }

    /// Moves the mouse to a point of the visual viewport of the document the scripts run in and
    /// presses the left button there, with `DRAG_WATCH` listening for the drag. Gives the point
    /// as `placed` does.
    pub async fn mouse_down(&self, at: [f64; 2]) -> Result<([f64; 2], Option<[f64; 3]>), Stop> {
        let (at, screen) = self.placed(at).await?;
        // A watch that failed may have started all the same: it stops again.
        if let Err((stop, ran)) = self.evaluate(DRAG_WATCH.into()).await {
            if ran {
                let _ = self.evaluate(DRAG_STOP.into()).await;
            }
            return Err(stop);
        }
        if let Err(stop) = self.mouse_event("move", at, false).await {
            let _ = self.evaluate(DRAG_STOP.into()).await;
            return Err(stop);
        }
        // A press the bound cut may have landed: the button goes up again.
        if let Err(stop) = self.mouse_event("down", at, true).await {
            let _ = self.mouse_up(at).await;
            return Err(stop);
        }
        Ok((at, screen))
    }

    /// Lets the button `mouse_down` pressed go at a point of the tab's visual viewport.
    pub async fn mouse_up(&self, at: [f64; 2]) -> Result<(), Stop> {
        let result = self.mouse_event("up", at, false).await;
        let _ = self.evaluate(DRAG_STOP.into()).await;
        result
    }

    /// Moves the mouse that `mouse_down` pressed at `from` to the point `end` gives in steps and
    /// lets it go there, or where it got to when the drag fails; with `begin`, to `begin` first,
    /// and `end` only once a drag the press started is under way, so `end` may scroll. The
    /// points are of the tab's visual viewport. WebKit runs a drag the page starts, as a
    /// `draggable` element does, from these events by itself.
    pub async fn drag(
        &self,
        from: [f64; 2],
        begin: Option<[f64; 2]>,
        end: impl AsyncFnOnce() -> Result<[f64; 2], Stop>,
        deadline: Instant,
    ) -> Result<(), Stop> {
        let result = self.dragged(from, begin, end, deadline).await;
        if result.is_err() {
            let at = self.state.lock().mouse;
            let _ = self.mouse_up(at).await;
        }
        result
    }

    /// The moves of `drag` and the release. A press on a draggable source starts WebKit's drag
    /// session a little after the moves begin, so the release waits for the page's dragstart,
    /// until `deadline` and for 2 seconds at least, as Chromium's arm does, and moves to `to`
    /// again within the session first. With `begin` the wait comes before `end`.
    async fn dragged(
        &self,
        from: [f64; 2],
        begin: Option<[f64; 2]>,
        end: impl AsyncFnOnce() -> Result<[f64; 2], Stop>,
        deadline: Instant,
    ) -> Result<(), Stop> {
        // A wait gets its 2 seconds after the moves before it. After a first wait the watch is
        // stopped, so the second answers at once, and the first one's answer counts.
        let until = || deadline.max(Instant::now() + Duration::from_secs(2));
        let (mut last, mut started) = (from, false);
        if let Some(begin) = begin {
            last = begin;
            for at in moves(from, last) {
                self.mouse_event("move", at, true).await?;
            }
            started = self.drag_started(until()).await?;
        }
        let to = end().await?;
        for at in moves(last, to) {
            self.mouse_event("move", at, true).await?;
        }
        if self.drag_started(until()).await? || started {
            self.mouse_event("move", to, true).await?;
        }
        self.mouse_event("up", to, false).await
    }

    /// Waits until `until` for the page's dragstart after a press on a draggable source: true
    /// once it came, false after a press elsewhere or once `DRAG_READ` stopped the watch.
    async fn drag_started(&self, until: Instant) -> Result<bool, Stop> {
        loop {
            let seen = self.evaluate(DRAG_READ.into()).await.map_err(|(stop, _)| stop)?;
            // No watch: the document went away, and the drag with it, or a read settled it.
            match serde_json::from_value::<Option<(bool, bool)>>(seen).ok().flatten() {
                None | Some((false, _)) => return Ok(false),
                Some((true, true)) => return Ok(true),
                Some((true, false)) if Instant::now() >= until => {
                    let error =
                        anyhow!("the page started no drag from the pressed draggable element");
                    return Err(Stop::Failed(error));
                }
                Some((true, false)) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }

    /// Touches the screen at `from`, moves the finger to `to` in steps a frame (16 ms) apart and
    /// lifts it there, or where it got to when a touch failed.
    pub async fn swipe(&self, from: [f64; 2], to: [f64; 2]) -> Result<(), Stop> {
        let (from, to) = (self.place(from).await?, self.place(to).await?);
        // One finger, the same touch through the gesture.
        let touch = |kind: &str, [x, y]: [f64; 2]| {
            let point = json!({ "x": x.round() as i64, "y": y.round() as i64, "id": 0 });
            json!({ "type": kind, "touchPoints": [point], "modifiers": 0 })
        };
        let mut last = from;
        let moved = async {
            self.call_proxy("Input.dispatchTouchEvent", touch("touchStart", from)).await?;
            for at in moves(from, to) {
                tokio::time::sleep(Duration::from_millis(16)).await;
                last = at;
                self.call_proxy("Input.dispatchTouchEvent", touch("touchMove", at)).await?;
            }
            Ok(())
        };
        // A touch the bound cut may have landed: the finger lifts where it got to.
        let moved = moved.await;
        let lifted = self.call_proxy("Input.dispatchTouchEvent", touch("touchEnd", last)).await;
        moved.and(lifted)
    }

    /// Sets `files`, absolute paths, as the files of the file input `expression` gives in the
    /// document the scripts run in, which fires its input and change events. WebKit's web
    /// process may read only the files kit grants it.
    pub async fn upload(&self, expression: String, files: Vec<String>) -> Result<(), Stop> {
        let (target, context, _) = scope(&self.state.lock())?;
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let call = async |method: &str, params: Value| {
            let answer = async |by| self.pipe.call_target(proxy, &target, method, params, by).await;
            match self.bounded(answer).await {
                Ok(answer) => Ok(answer),
                Err(error) => Err(self.lost(&target, error).await),
            }
        };
        let mut params = json!({ "expression": expression });
        if let Some(context) = context {
            params["contextId"] = context.into();
        }
        let found = call("Runtime.evaluate", params).await?;
        let input = &found["result"];
        if found["wasThrown"] == true {
            self.release(proxy, &target, input);
            return Err(thrown(input));
        }
        let Some(object) = input["objectId"].as_str() else {
            return Err(Stop::Failed(anyhow!("the file input left the page")));
        };
        let grant = json!({ "pageProxyId": proxy, "paths": files });
        let granted = async |by| self.pipe.call("Playwright.grantFileReadAccess", grant, by).await;
        let result = match self.bounded(granted).await {
            Ok(_) => call("DOM.setInputFiles", json!({ "objectId": object, "paths": files })).await,
            Err(error) => Err(Stop::from(error)),
        };
        self.release(proxy, &target, input);
        result.map(drop)
    }

    /// Lets the tab's pages read the clipboard, on every origin; WebKit lets a script use it
    /// only from a user gesture, as `evaluate_as` runs one.
    pub async fn allow_clipboard(&self) -> Result<(), Stop> {
        let grant = json!({ "origin": "*", "permissions": ["clipboard-read"] });
        self.call_proxy("Emulation.grantPermissions", grant).await
    }

    /// Types `text` into the focused element as one input.
    pub async fn insert_text(&self, text: &str) -> Result<(), Stop> {
        self.call_target("Page.insertText", json!({ "text": text })).await.map(drop)
    }

    /// Sends `combo`'s key events. On the Mac a key down also names the editing commands it
    /// runs, as Playwright does there: WebKit on the Mac runs none by itself.
    pub async fn press(&self, combo: &Combo) -> Result<(), Stop> {
        input::press(combo, async |event: &input::KeyEvent| self.key_event(event).await).await
    }

    /// Sends one key event.
    async fn key_event(&self, event: &input::KeyEvent) -> Result<(), Stop> {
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
                // Unique across the tab's documents, so one restored from the back/forward
                // cache holds no mark of this move already.
                let id = MOVES.fetch_add(1, Ordering::Relaxed);
                let name = format!("kitMoved{}", std::process::id());
                let mark = format!(
                    "addEventListener('popstate', () => {{ window.{name} = {id}; }}, {{ once: true }}); true"
                );
                self.evaluate(mark).await.map_err(|(stop, _)| stop)?;
                Some(format!("window.{name} === {id}"))
            }
        };
        match self.call_target(method, json!({})).await {
            Ok(_) => Ok(arrival),
            Err(Stop::Failed(error)) if format!("{error:#}").contains("Failed to go") => {
                Err(Stop::Failed(anyhow!("there is no page to go {way} to")))
            }
            // A move to a page of another site may commit a new target before the call is
            // answered: the move happened.
            Err(Stop::Reloaded(None)) => Ok(arrival),
            Err(stop) => Err(stop),
        }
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

    /// A call to the page proxy, answered within the time the page's bound gives it.
    async fn call_proxy(&self, method: &str, params: Value) -> Result<(), Stop> {
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let call = async |by| self.pipe.call_proxy(proxy, method, params, by).await;
        self.bounded(call).await.map_err(stop)?;
        Ok(())
    }

    /// A call to the current target, answered within the time the page's bound gives it.
    pub(super) async fn call_target(&self, method: &str, params: Value) -> Result<Value, Stop> {
        let proxy = self.proxy().map_err(Stop::Failed)?;
        let target = self.state.lock().current.clone();
        let target = target.ok_or_else(|| Stop::Failed(anyhow!("WebKit shows no page")))?;
        let call = async |by| self.pipe.call_target(proxy, &target, method, params, by).await;
        match self.bounded(call).await {
            Ok(answer) => Ok(answer),
            Err(error) => Err(self.lost(&target, error).await),
        }
    }
}

/// Listens, in the capture phase, for the press `mouse` makes, noting whether it landed in a
/// drag source (a `draggable="true"` element, a link or an image), and for the page's
/// `dragstart`. It replaces an earlier watch that was not stopped.
const DRAG_WATCH: &str = "(() => {
  window.__kit_drag?.stop();
  const watch = { source: false, started: false };
  const down = (event) => {
    const target = event.composedPath()[0];
    const node = target instanceof Element ? target : target?.parentElement;
    watch.source = !!node?.closest('[draggable=\"true\"], a[href], img');
  };
  const start = () => (watch.started = true);
  addEventListener('mousedown', down, { capture: true });
  addEventListener('dragstart', start, { capture: true });
  watch.stop = () => {
    removeEventListener('mousedown', down, { capture: true });
    removeEventListener('dragstart', start, { capture: true });
    if (window.__kit_drag === watch) delete window.__kit_drag;
  };
  window.__kit_drag = watch;
  return true;
})()";

/// `DRAG_WATCH`'s answers, `[source, started]`, or null without a watch; an answer that
/// settles the drag also stops the watch.
const DRAG_READ: &str = "(() => {
  const watch = window.__kit_drag;
  if (!watch) return null;
  if (!watch.source || watch.started) watch.stop();
  return [watch.source, watch.started];
})()";

/// Stops `DRAG_WATCH`.
const DRAG_STOP: &str = "window.__kit_drag?.stop(); true";

/// The target the tab's scripts run in, the frame's execution context while a step is scoped
/// to one, and the key of `Inner::waiting` its scripts wait under.
fn scope(inner: &Inner) -> Result<(String, Option<i64>, String), Stop> {
    let target = inner.current.clone();
    // The current target ending with no commit is a crash.
    let Some(target) = target.filter(|target| inner.targets.contains(target)) else {
        return Err(ended());
    };
    match &inner.frame {
        // The frame's page went away with a cross-site navigation.
        Some(frame) if frame.target != target => Err(Stop::Reloaded(None)),
        Some(frame) => Ok((target, Some(frame.context), frame.key.clone())),
        None => Ok((target.clone(), None, target)),
    }
}

/// The number of kit's next history move, unique in the run: `go` marks the next popstate
/// with it in a global named for the process. A listener of an earlier move that never came
/// runs first.
static MOVES: AtomicU64 = AtomicU64::new(1);

/// Playwright's macEditingCommands (playwright-core 1.63, coreBundle.js line 35643): a key's
/// code after the modifiers held, then the editing commands it runs on the Mac.
const MAC_COMMANDS: &str = include_str!("mac_commands.txt");

/// A response WebKit tells of, for `wait-response`; an about: document, as a srcdoc frame's,
/// has none.
fn response(response: &Value) -> Option<Event> {
    let url = response["url"].as_str().filter(|url| !url.starts_with("about:"))?;
    let status = response["status"].as_u64().and_then(|status| u16::try_from(status).ok());
    Some(Event::Response { url: url.to_owned(), status: status.unwrap_or_default() })
}

/// The pipe's error for a call WebKit did not answer by its deadline.
pub(super) const TIMED_OUT: &str = "WebKit did not answer";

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
    /// The error or CSP event of each target's last console message, which WebKit counts again
    /// when the target's next message repeats it.
    repeated: HashMap<String, Repeated>,
}

/// What `Console.messageRepeatCountUpdated` replays for a target.
#[derive(Clone)]
enum Repeated {
    Error(String),
    Csp(crate::page::net::CspViolation),
}

impl Repeated {
    fn into_event(self) -> Event {
        match self {
            Repeated::Error(line) => Event::Error(line),
            Repeated::Csp(violation) => Event::Csp(violation),
        }
    }
}

impl Follow {
    /// Whether the event names the main frame of its target.
    fn is_main(&self, target: &str, params: &Value) -> bool {
        let frame = self.main.get(target).map(|(frame, _)| frame.as_str());
        frame.is_some() && params["frameId"].as_str() == frame
    }

    fn report(&mut self, state: &State, message: &Message) -> Vec<Event> {
        let params = &message.params;
        let target = message.target.clone().unwrap_or_default();
        let id = format!("{target}/{}", params["requestId"].as_str().unwrap_or_default());
        match message.method.as_str() {
            "Network.requestWillBeSent" => {
                let url = params["request"]["url"].as_str().unwrap_or_default();
                // A redirect's response comes only with the request it redirects to.
                let mut events: Vec<Event> =
                    params.get("redirectResponse").and_then(response).into_iter().collect();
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
                    return events;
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
                events.push(Event::Request { id, loader, document });
                events
            }
            "Network.responseReceived" => response(&params["response"]).into_iter().collect(),
            "Network.requestServedFromMemoryCache" => {
                response(&params["resource"]["response"]).into_iter().collect()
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
            // WebKit checks a navigation's policy as soon as it starts, before beforeunload
            // runs and the document request goes out.
            "Page.willCheckNavigationPolicy" if self.is_main(&target, params) => {
                vec![Event::Leaving(true)]
            }
            // A process swap cancels the old target's load while the provisional one goes on, so
            // a cancel then is no stay, as Playwright ignores it.
            "Page.didCheckNavigationPolicy"
                if params["cancel"] == true
                    && self.provisional.is_none()
                    && self.is_main(&target, params) =>
            {
                vec![Event::Leaving(false)]
            }
            "Page.navigatedWithinDocument" if self.is_main(&target, params) => {
                vec![Event::Leaving(false)]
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
                self.repeated.remove(gone);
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
            "Console.messageAdded" => {
                if let Some(violation) = csp_event(&params["message"]) {
                    self.repeated.insert(target, Repeated::Csp(violation.clone()));
                    vec![Event::Csp(violation)]
                } else if let Some(line) = error_line(&params["message"]) {
                    self.repeated.insert(target, Repeated::Error(line.clone()));
                    vec![Event::Error(line)]
                } else {
                    self.repeated.remove(&target);
                    Vec::new()
                }
            }
            "Console.messageRepeatCountUpdated" => {
                self.repeated.get(&target).cloned().map(Repeated::into_event).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }
}

/// Extracts a `securitypolicyviolation` event emitted by `net::CSP_SCRIPT` through
/// `console.debug(CSP_MARKER, payload)`.
fn csp_event(message: &Value) -> Option<crate::page::net::CspViolation> {
    if message["source"] != "console-api" {
        return None;
    }
    let parameters = message["parameters"].as_array()?;
    if parameters.len() != 2 {
        return None;
    }
    if parameters[0]["value"].as_str() != Some(crate::page::net::CSP_MARKER) {
        return None;
    }
    let payload = parameters[1]["value"].as_str()?;
    crate::page::net::CspViolation::from_payload(payload)
}

/// A console message of level error as a line of the visit's errors, worded as Chromium's: an
/// uncaught exception or rejection is a page error, a `console.error` call lists its
/// arguments, and any other message, such as a resource's 404, names its URL.
fn error_line(message: &Value) -> Option<String> {
    if message["level"] != "error" {
        return None;
    }
    let text = message["text"].as_str().unwrap_or_default();
    if kits_frame_read(message, text) {
        return None;
    }
    match message["source"].as_str() {
        Some("javascript") => {
            let text = text.strip_prefix("Unhandled Promise Rejection: ").unwrap_or(text);
            Some(format!("page error: {text}"))
        }
        // The text holds the first argument alone.
        Some("console-api") => {
            // As Chromium's `remote_text`: a string, else the description, which NaN and the
            // infinities have with a null value, else the value; null without either.
            let part = |object: &Value| match (object.get("value"), object["description"].as_str())
            {
                (Some(Value::String(text)), _) => text.clone(),
                (_, Some(description)) => description.to_owned(),
                (Some(Value::Null), None) => "null".to_owned(),
                (Some(value), None) => value.to_string(),
                (None, None) if object["subtype"] == "null" => "null".to_owned(),
                (None, None) => String::new(),
            };
            let parameters = message["parameters"].as_array();
            let parts = parameters
                .map(|parameters| parameters.iter().map(part).collect::<Vec<_>>().join(" "));
            Some(format!("console error: {}", parts.as_deref().unwrap_or(text)))
        }
        _ => {
            let url = message["url"].as_str().filter(|url| !url.is_empty());
            let url = url.map(|url| format!(" ({url})")).unwrap_or_default();
            Some(format!("console error: {text}{url}"))
        }
    }
}

/// Whether the message is WebKit's security error for a read of a cross-origin frame made by
/// kit's own scripts (the caret rule, the focus check, the clock), which log it even inside
/// `try` (#227). Their code has no URL, so no frame of the stack has one but a host function's; a read by the
/// page's own code has the page's or a script's URL in its stack.
fn kits_frame_read(message: &Value, text: &str) -> bool {
    let frames = message["stackTrace"]["callFrames"].as_array().map(Vec::as_slice);
    let urls = || frames.unwrap_or_default().iter().map(|frame| frame["url"].as_str());
    // A host function's frame, such as a JSON.parse reviver's caller, reads "[native code]".
    text.starts_with("Blocked a frame with origin ")
        && urls().any(|url| url == Some(""))
        && urls().all(|url| matches!(url, Some("" | "[native code]")))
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

/// `Playwright.setCookies`'s parameters for `cookies` in `context`, as Playwright sends them: a
/// cookie without a domain gets its URL's host, expiry is in milliseconds, and SameSite is Lax
/// unless the cookie says otherwise.
pub(super) fn cookie_params(context: &str, cookies: &[Cookie]) -> Result<serde_json::Value> {
    let mut set = Vec::new();
    for cookie in cookies {
        let domain = match &cookie.domain {
            Some(domain) => domain.clone(),
            None => url::Url::parse(&cookie.url)?.host_str().unwrap_or_default().to_owned(),
        };
        let (name, value, path) = (&cookie.name, &cookie.value, &cookie.path);
        let (secure, http_only) = (cookie.secure, cookie.http_only);
        let same_site = cookie.same_site.unwrap_or("Lax");
        let mut entry = json!({ "name": name, "value": value, "domain": domain, "path": path, "secure": secure, "httpOnly": http_only, "session": cookie.expires.is_none(), "sameSite": same_site });
        if let Some(expires) = cookie.expires {
            entry["expires"] = json!(expires * 1000.0);
        }
        set.push(entry);
    }
    Ok(json!({ "browserContextId": context, "cookies": set }))
}
