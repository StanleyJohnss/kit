//! The Chromium side of a page: a tab in a browser context of its own, driven over CDP.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, PermissionDescriptor, PermissionSetting, SetPermissionParams,
};
use chromiumoxide::cdp::browser_protocol::dom::SetFileInputFilesParams;
use chromiumoxide::cdp::browser_protocol::emulation::{
    MediaFeature, ScreenOrientation, ScreenOrientationType, SetDeviceMetricsOverrideParams,
    SetEmulatedMediaParams, SetFocusEmulationEnabledParams, SetLocaleOverrideParams,
    SetTimezoneOverrideParams, SetTouchEmulationEnabledParams, SetUserAgentOverrideParams,
};
use chromiumoxide::cdp::browser_protocol::fetch::{
    self, ContinueRequestParams, EventRequestPaused, FailRequestParams, FulfillRequestParams,
    HeaderEntry, RequestPattern, RequestStage,
};
use chromiumoxide::cdp::browser_protocol::input::{
    DispatchDragEventParams, DispatchDragEventType, DispatchKeyEventParams, DispatchKeyEventType,
    DispatchMouseEventParams, DispatchMouseEventType, DispatchTouchEventParams,
    DispatchTouchEventType, DragData, EventDragIntercepted, InsertTextParams, MouseButton,
    SetInterceptDragsParams, SynthesizePinchGestureParams, TouchPoint,
};
use chromiumoxide::cdp::browser_protocol::log::{EventEntryAdded, LogEntryLevel, LogEntrySource};
use chromiumoxide::cdp::browser_protocol::network::{
    CookieParam, ErrorReason, EventLoadingFailed, EventLoadingFinished, EventRequestWillBeSent,
    Headers, InitiatorType, ResourceType, SetCacheDisabledParams, SetCookiesParams,
};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, CaptureScreenshotFormat, CaptureScreenshotParams,
    EventLifecycleEvent, FontFamilies, GetFrameTreeParams, GetLayoutMetricsParams,
    GetNavigationHistoryParams, NavigateToHistoryEntryParams, ReloadParams,
    RemoveScriptToEvaluateOnNewDocumentParams, ScriptIdentifier, SetFontFamiliesParams, Viewport,
};
use chromiumoxide::cdp::js_protocol::runtime::{
    ConsoleApiCalledType, EvaluateParams, EventConsoleApiCalled, EventExceptionThrown, RemoteObject,
};
use chromiumoxide::error::CdpError;
use chromiumoxide::layout::Point;
use futures::StreamExt;
use futures::stream::select_all;
use tokio::sync::mpsc::UnboundedSender;

use super::input::{self, Combo, KeyKind};
use super::net::{Event, Listening, Net};
use super::route::{Paused, Preflight, Reply};
use super::{Area, Clip, Cookie, Engine, Grab, Setup, Shown, Stop};
use crate::browser::{self, View};
use crate::output::usage;
use crate::tools;

/// The generic font families Playwright sets in headless mode.
fn font_families() -> FontFamilies {
    let (standard, fixed, sans, cursive, fantasy) = if tools::MAC {
        ("Times", "Courier", "Helvetica", "Apple Chancery", "Papyrus")
    } else {
        ("Times New Roman", "Monospace", "Arial", "Comic Sans MS", "Impact")
    };
    FontFamilies::builder()
        .standard(standard)
        .fixed(fixed)
        .serif(standard)
        .sans_serif(sans)
        .cursive(cursive)
        .fantasy(fantasy)
        .build()
}

/// An override's answer, with Chromium's refusal of the value, an error that holds `sign`, as
/// a usage error that names where the value came from.
fn refused<T>(set: Result<T, CdpError>, sign: &str, from: &str, value: &str) -> Result<T> {
    match set {
        Err(error) if error.to_string().contains(sign) => {
            Err(usage(format!("{from}: {value}: Chromium does not know it")))
        }
        set => Ok(set?),
    }
}

/// A page and the browser context that only it uses.
pub struct Tab {
    pub(super) page: Page,
    context: BrowserContextId,
}

impl Tab {
    pub(crate) fn new(page: Page, context: BrowserContextId) -> Tab {
        Tab { page, context }
    }

    pub(crate) async fn emulate(&self, view: View, setup: &Setup) -> Result<()> {
        let page = &self.page;
        page.execute(SetFocusEmulationEnabledParams::new(true)).await?;
        self.resize(view).await?;
        if view.mobile {
            page.execute(SetTouchEmulationEnabledParams::new(true)).await?;
        }
        page.execute(SetFontFamiliesParams::new(font_families())).await?;
        let scheme = if view.dark { "dark" } else { "light" };
        let motion = if setup.reduced_motion { "reduce" } else { "no-preference" };
        let features = [
            ("prefers-color-scheme", scheme),
            ("prefers-reduced-motion", motion),
            ("forced-colors", "none"),
            ("prefers-contrast", "no-preference"),
        ];
        page.execute(SetEmulatedMediaParams {
            media: Some(String::new()),
            features: Some(features.map(|(name, value)| MediaFeature::new(name, value)).to_vec()),
        })
        .await?;
        if let Some(zone) = &setup.timezone {
            // The tz database knew the name, Chromium's ICU may not.
            let set = page.execute(SetTimezoneOverrideParams::new(zone.name.clone())).await;
            refused(set, "Invalid timezone", zone.from, &zone.name)?;
        }
        if let Some(locale) = &setup.locale {
            // The tag has a BCP 47 shape, Chromium's ICU may not take it.
            let tag = &locale.tag;
            let set = page.execute(SetLocaleOverrideParams { locale: Some(tag.clone()) }).await;
            refused(set, "Invalid locale", locale.from, tag)?;
            // As Playwright does: an empty user agent keeps the browser's own, and its client
            // hints, while the locale sets Accept-Language and navigator.languages.
            let mut agent = SetUserAgentOverrideParams::new(String::new());
            agent.accept_language = Some(tag.clone());
            page.execute(agent).await?;
        }
        for script in super::scripts(setup, Engine::Chromium, view) {
            page.execute(AddScriptToEvaluateOnNewDocumentParams::new(script)).await?;
        }
        Ok(())
    }

    pub async fn close(self, browser: &browser::Browser) {
        browser.close_tab(self.page, self.context).await;
    }

    /// Sets the page's viewport, screen and device pixel ratio to the view's.
    pub async fn resize(&self, view: View) -> Result<()> {
        let mut metrics =
            SetDeviceMetricsOverrideParams::new(view.width, view.height, view.dpr, view.mobile);
        metrics.screen_width = Some(view.width.into());
        metrics.screen_height = Some(view.height.into());
        // The orientations Playwright sets.
        let orientation = match (view.mobile, view.width > view.height) {
            (true, true) => ScreenOrientation::new(ScreenOrientationType::LandscapePrimary, 90),
            (true, false) => ScreenOrientation::new(ScreenOrientationType::PortraitPrimary, 0),
            (false, _) => ScreenOrientation::new(ScreenOrientationType::LandscapePrimary, 0),
        };
        metrics.screen_orientation = Some(orientation);
        self.page.execute(metrics).await?;
        Ok(())
    }

    /// Captures `area` as `grab` says. The viewport is the visual one: its scroll position and
    /// the page's zoom, which scales the view's size in CSS pixels.
    pub async fn capture(&self, area: Area, grab: Grab) -> Result<Vec<u8>, Stop> {
        let (clip, beyond) = match area {
            Area::Page { clip, beyond } => (clip.into(), beyond),
            Area::Viewport(view) => {
                let metrics = self.page.execute(GetLayoutMetricsParams::default()).await?.result;
                let visual = metrics.css_visual_viewport;
                let (width, height) =
                    (f64::from(view.width) / visual.scale, f64::from(view.height) / visual.scale);
                let clip = Viewport {
                    x: visual.page_x,
                    y: visual.page_y,
                    width: width.ceil(),
                    height: height.ceil(),
                    scale: visual.scale,
                };
                (clip, false)
            }
        };
        let (format, quality) = match grab {
            Grab::Png => (CaptureScreenshotFormat::Png, None),
            Grab::Jpeg(quality) => (CaptureScreenshotFormat::Jpeg, Some(i64::from(quality))),
        };
        let params = CaptureScreenshotParams {
            format: Some(format),
            quality,
            clip: Some(clip),
            capture_beyond_viewport: Some(beyond),
            ..Default::default()
        };
        let data = self.page.execute(params).await?.result.data;
        base64::engine::general_purpose::STANDARD
            .decode(AsRef::<str>::as_ref(&data))
            .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))
    }

    /// Clicks the left button at a point of the visual viewport.
    pub async fn click(&self, x: f64, y: f64) -> Result<(), Stop> {
        self.page.click(Point::new(x, y)).await?;
        Ok(())
    }

    /// Moves the mouse to a point of the visual viewport.
    pub async fn hover(&self, x: f64, y: f64) -> Result<(), Stop> {
        self.page.move_mouse(Point::new(x, y)).await?;
        Ok(())
    }

    /// Types `text` into the focused element as one input.
    pub async fn insert_text(&self, text: &str) -> Result<(), Stop> {
        self.page.execute(InsertTextParams::new(text)).await?;
        Ok(())
    }

    /// Sends `combo`'s key events.
    pub async fn press(&self, combo: &Combo) -> Result<(), Stop> {
        for event in input::key_events(combo) {
            let kind = match event.kind {
                KeyKind::RawDown => DispatchKeyEventType::RawKeyDown,
                KeyKind::Down => DispatchKeyEventType::KeyDown,
                KeyKind::Up => DispatchKeyEventType::KeyUp,
            };
            let key = event.key;
            let mut params = DispatchKeyEventParams::builder()
                .r#type(kind)
                .key(key.key)
                .code(key.code)
                .windows_virtual_key_code(key.key_code)
                .native_virtual_key_code(key.key_code)
                .modifiers(event.modifiers.cdp());
            if let Some(text) = event.text {
                params = params.text(text);
            }
            // Chromium takes the commands without the colon and inserts text by the key itself.
            let commands = event.commands.iter().filter(|command| !command.starts_with("insert"));
            let commands: Vec<&str> =
                commands.map(|command| command.trim_end_matches(':')).collect();
            if !commands.is_empty() {
                params = params.commands(commands);
            }
            let params = params.build().map_err(|error| Stop::Failed(anyhow!(error)))?;
            self.page.execute(params).await?;
        }
        Ok(())
    }

    /// Sends a mouse event of the left button at a point of the visual viewport; `held` says
    /// the button is down while the mouse moves.
    pub async fn mouse(
        &self,
        kind: DispatchMouseEventType,
        [x, y]: [f64; 2],
        held: bool,
    ) -> Result<(), Stop> {
        let click = kind != DispatchMouseEventType::MouseMoved;
        let mut params = DispatchMouseEventParams::new(kind, x, y);
        params.button = Some(if click || held { MouseButton::Left } else { MouseButton::None });
        params.buttons = Some(i64::from(held));
        params.click_count = click.then_some(1);
        self.page.execute(params).await?;
        Ok(())
    }

    /// Moves the pressed mouse from `from` to `to` in `MOVES` steps and lets it go there, as
    /// Playwright's dragTo does. A drag the page starts, as a `draggable` element does, goes on
    /// as drag events, since headless Chromium runs no drag of its own.
    pub async fn drag(&self, from: [f64; 2], to: [f64; 2], deadline: Instant) -> Result<(), Stop> {
        let (mut last, mut data): (_, Option<DragData>) = (from, None);
        let result = async {
            let mut intercepted = self.page.event_listener::<EventDragIntercepted>().await?;
            self.page.execute(SetInterceptDragsParams::new(true)).await?;
            self.evaluate(DRAG_WATCH.into()).await.map_err(|(stop, _)| stop)?;
            for at in moves(from, to) {
                if let Some(data) = &data {
                    self.drag_event(DispatchDragEventType::DragOver, at, data).await?;
                    last = at;
                    continue;
                }
                self.mouse(DispatchMouseEventType::MouseMoved, at, true).await?;
                last = at;
                let started = self.evaluate("window.kitDragged?.() ?? false".into()).await;
                if started.map_err(|(stop, _)| stop)? != serde_json::Value::Bool(true) {
                    continue;
                }
                let wait = tokio::time::timeout_at(deadline.into(), intercepted.next());
                let Ok(Some(event)) = wait.await else {
                    return Err(Stop::Failed(anyhow!("the page started a drag Chromium kept")));
                };
                self.drag_event(DispatchDragEventType::DragEnter, at, &event.data).await?;
                data = Some(event.data.clone());
            }
            match &data {
                Some(data) => self.drag_event(DispatchDragEventType::Drop, to, data).await,
                None => self.mouse(DispatchMouseEventType::MouseReleased, to, false).await,
            }
        }
        .await;
        // A drag cut short lets the button go where the mouse got to.
        if result.is_err() {
            if let Some(data) = &data {
                let _ = self.drag_event(DispatchDragEventType::DragCancel, last, data).await;
            }
            let _ = self.mouse(DispatchMouseEventType::MouseReleased, last, false).await;
        }
        let _ = self.evaluate("window.kitDragged?.(true)".into()).await;
        let _ = self.page.execute(SetInterceptDragsParams::new(false)).await;
        result
    }

    async fn drag_event(
        &self,
        kind: DispatchDragEventType,
        [x, y]: [f64; 2],
        data: &DragData,
    ) -> Result<(), Stop> {
        self.page.execute(DispatchDragEventParams::new(kind, x, y, data.clone())).await?;
        Ok(())
    }

    /// Touches the screen at `from`, moves the finger to `to` in `MOVES` steps a frame (16 ms)
    /// apart and lifts it.
    pub async fn swipe(&self, from: [f64; 2], to: [f64; 2]) -> Result<(), Stop> {
        let touch = |kind, [x, y]: [f64; 2]| DispatchTouchEventParams {
            r#type: kind,
            touch_points: vec![TouchPoint::new(x, y)],
            modifiers: None,
            timestamp: None,
        };
        self.page.execute(touch(DispatchTouchEventType::TouchStart, from)).await?;
        for at in moves(from, to) {
            tokio::time::sleep(Duration::from_millis(16)).await;
            self.page.execute(touch(DispatchTouchEventType::TouchMove, at)).await?;
        }
        self.page.execute(TouchEnd { r#type: "touchEnd", touch_points: [] }).await?;
        Ok(())
    }

    /// Pinches at a point of the visual viewport until the page's zoom changed by `scale`.
    pub async fn pinch(&self, [x, y]: [f64; 2], scale: f64) -> Result<(), Stop> {
        self.page.execute(SynthesizePinchGestureParams::new(x, y, scale)).await?;
        Ok(())
    }

    /// Sets the files of the file input `expression` evaluates to, which fires its input and
    /// change events.
    pub async fn upload(&self, expression: String, files: Vec<String>) -> Result<(), Stop> {
        let reply = self.page.execute(EvaluateParams::new(expression)).await?.result;
        let Some(id) = reply.result.object_id else {
            return Err(Stop::Failed(anyhow!("the file input left the page")));
        };
        let mut params = SetFileInputFilesParams::new(files);
        params.object_id = Some(id);
        self.page.execute(params).await?;
        Ok(())
    }

    /// Lets the tab's pages read and write the clipboard.
    pub async fn allow_clipboard(&self) -> Result<(), Stop> {
        for name in ["clipboard-read", "clipboard-write"] {
            let permission = PermissionDescriptor::new(name);
            let mut params = SetPermissionParams::new(permission, PermissionSetting::Granted);
            params.browser_context_id = Some(self.context.clone());
            self.page.execute(params).await?;
        }
        Ok(())
    }

    /// Reloads the page when `offset` is 0, or moves that many entries in its history, and
    /// returns the URL of the entry it moves to.
    pub async fn go(&self, offset: i64) -> Result<Option<String>, Stop> {
        if offset == 0 {
            self.page.execute(ReloadParams::default()).await?;
            return Ok(None);
        }
        let history = self.page.execute(GetNavigationHistoryParams::default()).await?.result;
        let index = usize::try_from(history.current_index + offset).ok();
        let Some(entry) = index.and_then(|index| history.entries.get(index)) else {
            let way = if offset < 0 { "back" } else { "forward" };
            return Err(Stop::Failed(anyhow!("there is no page to go {way} to")));
        };
        self.page.execute(NavigateToHistoryEntryParams::new(entry.id)).await?;
        Ok(Some(entry.url.clone()))
    }

    /// Sets `cookies` for the whole site of each one's URL, before the page loads.
    pub async fn set_cookies(&self, cookies: &[Cookie]) -> Result<()> {
        if cookies.is_empty() {
            return Ok(());
        }
        let cookies = cookies.iter().map(|Cookie { url, name, value, secure, http_only }| {
            let cookie = CookieParam::builder().name(name).value(value).url(url).path("/");
            let cookie = cookie.secure(*secure).http_only(*http_only);
            cookie.build().map_err(|error| anyhow!("[page] cookies: {name}: {error}"))
        });
        let cookies = cookies.collect::<Result<Vec<_>>>()?;
        self.page
            .execute(SetCookiesParams::new(cookies))
            .await
            .map_err(|error| anyhow!("[page] cookies: {error}"))?;
        Ok(())
    }

    /// Adds a script that runs before the page's own in every later document of the tab, and
    /// returns its id for `remove_script`.
    pub async fn add_script(&self, source: String) -> Result<String> {
        let params = AddScriptToEvaluateOnNewDocumentParams::new(source);
        let reply = self.page.execute(params).await?;
        Ok(reply.result.identifier.inner().clone())
    }

    /// Removes a script `add_script` added, so later documents no longer run it.
    pub async fn remove_script(&self, id: &str) -> Result<()> {
        let params = RemoveScriptToEvaluateOnNewDocumentParams::new(ScriptIdentifier::new(id));
        self.page.execute(params).await?;
        Ok(())
    }

    /// Opens `url`. goto waits for the load event, and chromiumoxide stops waiting for any
    /// navigation after 30 s while Chromium goes on loading; neither that nor `deadline` is an
    /// error, since the network-idle wait after it decides.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, self.page.goto(url)).await {
            Ok(Ok(_) | Err(CdpError::Timeout)) | Err(_) => Ok(()),
            Ok(Err(error)) => Err(error.into()),
        }
    }

    /// The main frame's document, or None when the page does not answer by `deadline`, or in
    /// 10 s when the work ran past it, as crops, steps and film frames may: a busy renderer
    /// answers in that time. A hung one would otherwise hold the request for chromiumoxide's
    /// request timeout, `--timeout` but at least 30 s, plus 5 s (`browser::attach`).
    pub async fn shown(&self, deadline: Instant) -> Option<Result<Shown, Stop>> {
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(10));
        match tokio::time::timeout(left, self.page.execute(GetFrameTreeParams::default())).await {
            Ok(Ok(reply)) => {
                let frame = reply.result.frame_tree.frame;
                let fragment = frame.url_fragment.as_deref().unwrap_or_default();
                let url = format!("{}{fragment}", frame.url);
                Some(Ok(Shown { url, document: frame.loader_id.inner().clone() }))
            }
            Ok(Err(CdpError::Timeout)) | Err(_) => None,
            Ok(Err(error)) => Some(Err(error.into())),
        }
    }

    /// Evaluates an expression in the current document and returns its value. The error also
    /// says whether the script may have run: false when the message never left kit or Chromium
    /// had no context to run it in, true when, for one, the page navigated while it ran.
    pub async fn evaluate(&self, expression: String) -> Result<serde_json::Value, (Stop, bool)> {
        let params = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .map_err(|error| (Stop::Failed(anyhow!(error)), false))?;
        let reply = match self.page.execute(params).await {
            Ok(reply) => reply.result,
            Err(error) => {
                let unsent = match &error {
                    CdpError::ChannelSendError(_) => true,
                    CdpError::Chrome(error) => {
                        ["Cannot find context", "Cannot find default execution context"]
                            .iter()
                            .any(|sign| error.message.contains(sign))
                    }
                    _ => false,
                };
                return Err((error.into(), !unsent));
            }
        };
        // The page's own exception, whatever its text; a reload shows in the document instead.
        if let Some(exception) = reply.exception_details {
            let text = exception_text(&exception.exception, &exception.text);
            return Err((Stop::Failed(anyhow!("script failed: {text}")), true));
        }
        Ok(reply.result.value.unwrap_or(serde_json::Value::Null))
    }

    /// Reports the main frame's documents, the requests and the page's errors to `net` until
    /// the `Listening` is dropped.
    pub async fn listen(&self, net: Arc<Mutex<Net>>) -> Result<Listening, Stop> {
        let page = &self.page;
        let frame = page.mainframe().await?.context("the page has no main frame")?;
        let main = frame.clone();
        // Favicons with their redirects, which keep the request's id, event streams, requests
        // without a frame and workers' scripts: Playwright's network idle leaves them out.
        let mut uncounted = HashSet::new();
        let sent = page.event_listener::<EventRequestWillBeSent>().await?.map(move |event| {
            let id = event.request_id.inner().clone();
            let path = event.request.url.split(['?', '#']).next().unwrap_or_default();
            let favicon = event.redirect_response.is_none() && path.ends_with("/favicon.ico");
            // A CORS preflight has no frame, and its request waits for it.
            let preflight = event.initiator.r#type == InitiatorType::Preflight;
            let frameless = event.frame_id.as_ref().is_none_or(|frame| frame.inner().is_empty());
            // A dedicated worker's script comes with its frame, no loader and itself as the
            // document, and its end reaches only the worker's own target.
            let worker = event.loader_id.inner().is_empty()
                && event.r#type == Some(ResourceType::Script)
                && event.document_url == event.request.url;
            let stream = event.r#type == Some(ResourceType::EventSource);
            if favicon || (frameless && !preflight) || worker || stream {
                uncounted.insert(id.clone());
            }
            if uncounted.contains(&id) {
                return None;
            }
            let document = event.r#type == Some(ResourceType::Document)
                && event.frame_id.as_ref() == Some(&main);
            let loader = event.loader_id.inner().clone();
            Some(Event::Request { id, loader, document })
        });
        let failed = page.event_listener::<EventLoadingFailed>().await?.map(|event| {
            let (id, error) = (event.request_id.inner().clone(), event.error_text.clone());
            let document = event.r#type == ResourceType::Document;
            Some(Event::Failed { id, error, document })
        });
        let finished = page.event_listener::<EventLoadingFinished>().await?;
        let finished =
            finished.map(|event| Some(Event::Finished(event.request_id.inner().clone())));
        let lifecycle = page.event_listener::<EventLifecycleEvent>().await?.map(move |event| {
            let loader = event.loader_id.inner().clone();
            match event.name.as_str() {
                _ if event.frame_id != frame => None,
                "init" => Some(Event::Document(loader)),
                "load" => Some(Event::Load(loader)),
                _ => None,
            }
        });
        // Page errors and console errors, as Playwright's `pageerror` and `console` events give
        // them.
        let thrown = page.event_listener::<EventExceptionThrown>().await?.map(|event| {
            let details = &event.exception_details;
            let text = exception_text(&details.exception, &details.text);
            Some(Event::Error(format!("page error: {text}")))
        });
        let console = page.event_listener::<EventConsoleApiCalled>().await?.map(|event| {
            (event.r#type == ConsoleApiCalledType::Error).then(|| {
                let parts: Vec<String> = event.args.iter().map(remote_text).collect();
                Event::Error(format!("console error: {}", parts.join(" ")))
            })
        });
        let log = page.event_listener::<EventEntryAdded>().await?.map(|event| {
            let entry = &event.entry;
            let error =
                entry.level == LogEntryLevel::Error && entry.source != LogEntrySource::Worker;
            error.then(|| {
                let url = entry.url.as_deref().map(|url| format!(" ({url})")).unwrap_or_default();
                Event::Error(format!("console error: {}{url}", entry.text))
            })
        });
        let mut events = select_all([
            sent.boxed(),
            failed.boxed(),
            finished.boxed(),
            lifecycle.boxed(),
            thrown.boxed(),
            console.boxed(),
            log.boxed(),
        ]);
        let task = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                if let Some(event) = event {
                    net.lock().unwrap().apply(event);
                }
            }
        });
        Ok(Listening(task))
    }

    /// Pauses every request of the page, after turning its cache off as Playwright does while
    /// routes are on, so cached requests reach the routes too, and reports each to `paused`
    /// until the returned task stops.
    pub async fn intercept(
        &self,
        paused: UnboundedSender<Paused>,
    ) -> Result<(Answers, Listening), Stop> {
        let page = &self.page;
        let mut events = page.event_listener::<EventRequestPaused>().await?;
        page.execute(SetCacheDisabledParams::new(true)).await?;
        let pattern =
            RequestPattern::builder().url_pattern("*").request_stage(RequestStage::Request);
        page.execute(fetch::EnableParams::builder().pattern(pattern.build()).build()).await?;
        let task = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let fragment = event.request.url_fragment.as_deref().unwrap_or_default();
                let url = format!("{}{fragment}", event.request.url);
                let request = event.network_id.as_ref().map(|id| id.inner().clone());
                let id = event.request_id.inner().clone();
                let preflight = preflight(&event.request.method, &event.request.headers);
                if paused.send(Paused { id, request, url, preflight }).is_err() {
                    break;
                }
            }
        });
        Ok((Answers { page: page.clone() }, Listening(task)))
    }
}

/// The CORS preflight a paused request is: an OPTIONS with `Access-Control-Request-Method`,
/// the one the network stack sends; requestPaused carries no initiator.
fn preflight(method: &str, headers: &Headers) -> Option<Preflight> {
    let header = |name: &str| {
        let headers = headers.inner().as_object()?;
        let (_, value) = headers.iter().find(|(header, _)| header.eq_ignore_ascii_case(name))?;
        value.as_str().map(str::to_owned)
    };
    let method = header("Access-Control-Request-Method").filter(|_| method == "OPTIONS")?;
    let (origin, headers) = (header("Origin"), header("Access-Control-Request-Headers"));
    Some(Preflight { origin, method, headers })
}

/// Answers to the requests `Tab::intercept` paused, through the Fetch domain.
#[derive(Clone)]
pub struct Answers {
    page: Page,
}

impl Answers {
    /// Fulfills the request, fails it as a network error does, or with no reply continues it.
    pub async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        let id = fetch::RequestId::new(paused.id.clone());
        match reply {
            None => drop(self.page.execute(ContinueRequestParams::new(id)).await?),
            Some(Reply::Abort) => {
                drop(self.page.execute(FailRequestParams::new(id, ErrorReason::Failed)).await?)
            }
            Some(Reply::Fulfill { status, headers, body }) => {
                let mut params = FulfillRequestParams::new(id, *status);
                let headers = headers.iter().map(|(name, value)| HeaderEntry::new(name, value));
                params.response_headers = Some(headers.collect());
                let body = base64::engine::general_purpose::STANDARD.encode(body);
                params.body = Some(body.into());
                drop(self.page.execute(params).await?);
            }
        }
        Ok(())
    }
}

/// CDP's clip: a rectangle in CSS pixels at the page's own scale.
impl From<Clip> for Viewport {
    fn from(Clip { x, y, width, height }: Clip) -> Viewport {
        Viewport { x, y, width, height, scale: 1.0 }
    }
}

/// Input.dispatchTouchEvent of a touchEnd, with the empty `touchPoints` Chromium requires and
/// chromiumoxide's own params leave out.
#[derive(serde::Serialize, Debug)]
struct TouchEnd {
    r#type: &'static str,
    #[serde(rename = "touchPoints")]
    touch_points: [u8; 0],
}

impl chromiumoxide::Method for TouchEnd {
    fn identifier(&self) -> chromiumoxide::types::MethodId {
        DispatchTouchEventParams::IDENTIFIER.into()
    }
}

impl chromiumoxide::Command for TouchEnd {
    type Response = serde_json::Value;
}

/// How many moves a drag or a swipe takes.
const MOVES: u32 = 10;

/// The points of the moves from `from` to `to`, the last one `to`.
fn moves(from: [f64; 2], to: [f64; 2]) -> impl Iterator<Item = [f64; 2]> {
    (1..=MOVES).map(move |step| {
        let part = f64::from(step) / f64::from(MOVES);
        [from[0] + (to[0] - from[0]) * part, from[1] + (to[1] - from[1]) * part]
    })
}

/// Notes the page's first `dragstart`, as Playwright's drag manager does: `kitDragged()` says
/// whether one came that the page did not cancel, and `kitDragged(true)` stops listening.
const DRAG_WATCH: &str = "(() => {
  let started = null;
  const note = (event) => (started ??= event);
  addEventListener('dragstart', note, { capture: true });
  window.kitDragged = (done) => {
    if (done) {
      removeEventListener('dragstart', note, { capture: true });
      delete window.kitDragged;
    }
    return !!started && !started.defaultPrevented;
  };
  return true;
})()";

fn exception_text(exception: &Option<RemoteObject>, text: &str) -> String {
    exception
        .as_ref()
        .and_then(|exception| exception.description.as_deref())
        .and_then(|description| description.lines().next())
        .unwrap_or(text)
        .to_owned()
}

fn remote_text(object: &RemoteObject) -> String {
    match &object.value {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
        None => object.description.clone().unwrap_or_default(),
    }
}
