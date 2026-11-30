//! The Chromium side of a page: a tab in a browser context of its own, driven over CDP.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use chromiumoxide::cdp::browser_protocol::browser::{
    BrowserContextId, PermissionDescriptor, PermissionSetting, SetPermissionParams,
};
use chromiumoxide::cdp::browser_protocol::dom::{DescribeNodeParams, SetFileInputFilesParams};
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
    CookieParam, CookieSameSite, ErrorReason, EventDataReceived, EventLoadingFailed,
    EventLoadingFinished, EventRequestWillBeSent, EventResponseReceived, InitiatorType,
    ResourceType, Response, SetCacheDisabledParams, SetCookiesParams, TimeSinceEpoch,
};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, CaptureScreenshotFormat, CaptureScreenshotParams,
    EventFrameNavigated, EventLifecycleEvent, FontFamilies, FrameId, GetFrameTreeParams,
    GetLayoutMetricsParams, GetNavigationHistoryParams, NavigateToHistoryEntryParams, ReloadParams,
    RemoveScriptToEvaluateOnNewDocumentParams, ScriptIdentifier, SetFontFamiliesParams, Viewport,
};
use chromiumoxide::cdp::browser_protocol::target::GetTargetsParams;
use chromiumoxide::cdp::js_protocol::runtime::{
    CallArgument, CallFunctionOnParams, ConsoleApiCalledType, EvaluateParams,
    EventConsoleApiCalled, EventExceptionThrown, ExecutionContextId, ReleaseObjectGroupParams,
    RemoteObject, RemoteObjectId, RemoteObjectSubtype,
};
use chromiumoxide::error::CdpError;
use chromiumoxide::types::CommandResponse;
use chromiumoxide::{Command, Page};
use futures::StreamExt;
use futures::stream::select_all;
use tokio::sync::mpsc::UnboundedSender;

use super::bound::Bound;
use super::input::{self, Combo, KeyKind};
use super::net::{Event, Listening, Net};
use super::route::{Paused, Preflight, Reply};
use super::{Area, Clip, Cookie, Engine, Grab, Setup, Shown, Stop, Unshown};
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
    /// The frame the tab's scripts and input go to while a step scoped to one runs.
    frame: Mutex<Option<Frame>>,
    /// The time each call to the page gets, shared with its `page::Page`.
    bound: Arc<Bound>,
    /// The task that drops `--auth`'s localStorage script of each origin whose top document
    /// commits, stopped with the tab.
    seeding: Mutex<Option<Listening>>,
    /// `--http-auth` credentials active on this tab.
    http_auth: Mutex<Option<Arc<super::auth::HttpAuth>>>,
    /// Active route channel once `Tab::intercept` starts routing; None while Fetch serves
    /// `--http-auth` alone.
    fetch_route: Arc<Mutex<Option<UnboundedSender<Paused>>>>,
    /// The single `Fetch.requestPaused` listener task owned by this tab when `--http-auth`
    /// enabled Fetch from emulation.
    fetching: Mutex<Option<Listening>>,
}

/// A frame's document: its execution context, and the frame elements that hold it from the top
/// document down, each an object of its parent's document.
struct Frame {
    context: ExecutionContextId,
    holders: Vec<RemoteObjectId>,
    /// The object group that holds the frame elements.
    group: String,
}

/// What a frame shows: its own document, past loading; the blank one while its element asks for
/// another; or nothing kit can use yet.
#[derive(PartialEq)]
enum Shows {
    Own,
    Placeholder,
    Loading,
}

/// Gives each look for a frame its own object group, released once kit no longer holds it.
pub(crate) static GROUPS: AtomicU64 = AtomicU64::new(0);

/// Finds the frame element `css` names in a document: the element, `missing` or `not a frame`.
pub(crate) const FRAME: &str = "  const frame = deep(css)[0];
  if (!frame) return 'missing';
  if (frame.localName !== 'iframe' && frame.localName !== 'frame') return 'not a frame';
  return frame;";

/// Whether a frame element loads a document of its own, which the blank one a frame shows
/// until then is not.
pub(crate) const LOADS: &str = "function () {
  const src = this.getAttribute('src') ?? '';
  return this.hasAttribute('srcdoc') || (src !== '' && this.src !== 'about:blank');
}";

/// Brings a frame element into view, which a `loading=lazy` frame needs before it loads.
pub(crate) const NEAR: &str = "function () {
  this.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
}";

/// For a frame element and a point of its document from the element's content box: the content
/// box's origin in its document's viewport, that viewport's visual viewport (offset, width and
/// height), what its document shows at the point instead of the frame element: null when it
/// is the frame element, empty when nothing is there, and the visual viewport's scale.
pub(crate) const HOLDER_BOX: &str = "function (x, y) {
  const box = this.getBoundingClientRect();
  const style = getComputedStyle(this);
  const left = box.left + this.clientLeft + parseFloat(style.paddingLeft);
  const top = box.top + this.clientTop + parseFloat(style.paddingTop);
  const root = this.getRootNode();
  const hit = (root.elementFromPoint ? root : document).elementFromPoint(left + x, top + y);
  const name = (node) => node.localName + (node.id ? `#${node.id}` : '');
  const covered = hit === this ? null : hit ? name(hit) : '';
  const view = visualViewport;
  return [left, top, view.offsetLeft, view.offsetTop, view.width, view.height, covered, view.scale];
}";

impl Tab {
    pub(crate) fn new(page: Page, context: BrowserContextId, bound: Arc<Bound>) -> Tab {
        Tab {
            page,
            context,
            frame: Mutex::new(None),
            bound,
            seeding: Mutex::new(None),
            http_auth: Mutex::new(None),
            fetch_route: Arc::new(Mutex::new(None)),
            fetching: Mutex::new(None),
        }
    }

    /// Sends `command` within the time the page's bound gives a call (`execute`).
    pub async fn execute<T: Command>(
        &self,
        command: T,
    ) -> Result<CommandResponse<T::Response>, CdpError> {
        execute(&self.page, &self.bound, command).await
    }

    /// Sends the tab's scripts and input to the document of the frame that `frames` names, a
    /// frame element's selector per level from the top document down, once each frame's own
    /// document is there; until `deadline`, and then fails naming what was missing.
    pub async fn enter(&self, frames: &[String], deadline: Instant) -> Result<(), Stop> {
        self.leave();
        let mut scrolled = false;
        loop {
            let group = format!("kit-frame-{}", GROUPS.fetch_add(1, Ordering::Relaxed));
            let found = self.locate(frames, &group, &mut scrolled).await;
            if let Ok(Ok(frame)) = found {
                *self.frame.lock().unwrap() = Some(frame);
                return Ok(());
            }
            let _ = self.execute(ReleaseObjectGroupParams::new(group)).await;
            match found? {
                Err(why) if Instant::now() >= deadline => return Err(Stop::Failed(anyhow!(why))),
                _ => tokio::time::sleep(Duration::from_millis(100)).await,
            }
        }
    }

    /// Sends the tab's scripts and input to its top document again, and lets the frame
    /// elements go when a runtime is there to tell Chromium.
    pub fn leave(&self) {
        let frame = self.frame.lock().unwrap().take();
        if let (Some(frame), Ok(runtime)) = (frame, tokio::runtime::Handle::try_current()) {
            let page = self.page.clone();
            let release = ReleaseObjectGroupParams::new(frame.group);
            runtime.spawn(async move { drop(page.execute(release).await) });
        }
    }

    /// The frame `frames` names, its frame elements held in `group`, or why it is not there yet.
    /// A frame that shows the blank document while it asks for another, as a lazy one far from
    /// the viewport does, is scrolled into view once, which `scrolled` notes.
    async fn locate(
        &self,
        frames: &[String],
        group: &str,
        scrolled: &mut bool,
    ) -> Result<Result<Frame, String>, Stop> {
        let (mut context, mut holders) = (None, Vec::new());
        for css in frames {
            let quoted = serde_json::to_string(css).unwrap_or_default();
            let script =
                format!("(() => {{\n  const css = {quoted};\n{}\n{FRAME}\n}})()", super::DEEP);
            let mut params = EvaluateParams::new(script);
            params.context_id = context;
            params.object_group = Some(group.into());
            let reply = self.execute(params).await?.result;
            if let Some(exception) = reply.exception_details {
                let text = exception_text(&exception.exception, &exception.text);
                return Err(Stop::Failed(anyhow!("frame {css}: {text}")));
            }
            let Some(holder) = reply.result.object_id else {
                let why = match reply.result.value.as_ref().and_then(|value| value.as_str()) {
                    Some("not a frame") => format!("{css} is not an iframe"),
                    _ => format!("no frame with {css} showed up"),
                };
                return Ok(Err(why));
            };
            let describe =
                DescribeNodeParams { object_id: Some(holder.clone()), ..Default::default() };
            let node = self.execute(describe).await?.result.node;
            let Some(frame) = node.frame_id else {
                return Ok(Err(format!("the frame {css} did not load")));
            };
            let id = self.page.frame_execution_context(frame.clone()).await?;
            let shows = self.shows(id, &frame, &holder).await?;
            if shows != Shows::Own {
                if shows == Shows::Placeholder && !*scrolled {
                    self.call(&holder, NEAR, Vec::new()).await?;
                    *scrolled = true;
                }
                let apart = id.is_none() && self.apart(&frame).await;
                return Ok(Err(match apart {
                    true => format!(
                        "the frame {css} runs in a process of its own, which kit cannot reach"
                    ),
                    false => format!("the frame {css} did not load"),
                }));
            }
            context = id;
            holders.push(holder);
        }
        let Some(context) = context else { return Ok(Err("no frame given".into())) };
        Ok(Ok(Frame { context, holders, group: group.into() }))
    }

    /// What the frame shows, read in its context `id` or, without one, from the frame tree.
    async fn shows(
        &self,
        id: Option<ExecutionContextId>,
        frame: &FrameId,
        holder: &RemoteObjectId,
    ) -> Result<Shows, Stop> {
        let (href, state) = match id {
            Some(id) => {
                let mut params = EvaluateParams::new("[location.href, document.readyState]");
                params.context_id = Some(id);
                params.return_by_value = Some(true);
                // A context the new document replaced is a frame still loading.
                let Ok(reply) = self.execute(params).await else { return Ok(Shows::Loading) };
                let value = reply.result.result.value.unwrap_or_default();
                match serde_json::from_value::<(String, String)>(value) {
                    Ok(seen) => seen,
                    Err(_) => return Ok(Shows::Loading),
                }
            }
            None => match self.page.frame_url(frame.clone()).await? {
                Some(url) => (url, String::new()),
                None => return Ok(Shows::Loading),
            },
        };
        if href == "about:blank" {
            let loads = self.call(holder, LOADS, Vec::new()).await?;
            if loads == Some(serde_json::Value::Bool(true)) {
                return Ok(Shows::Placeholder);
            }
        }
        if id.is_none() || state == "loading" {
            return Ok(Shows::Loading);
        }
        Ok(Shows::Own)
    }

    /// Whether Chromium runs the frame in a process of its own, as a target of its own.
    async fn apart(&self, frame: &FrameId) -> bool {
        let Ok(targets) = self.execute(GetTargetsParams::default()).await else {
            return false;
        };
        let targets = targets.result.target_infos;
        targets
            .iter()
            .any(|info| info.r#type == "iframe" && info.target_id.inner() == frame.inner())
    }

    /// Calls `function` on a frame element with `arguments` and gives its value.
    async fn call(
        &self,
        holder: &RemoteObjectId,
        function: &str,
        arguments: Vec<serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, Stop> {
        let mut params = CallFunctionOnParams::new(function);
        params.object_id = Some(holder.clone());
        let arguments = arguments
            .into_iter()
            .map(|value| CallArgument { value: Some(value), ..Default::default() });
        params.arguments = Some(arguments.collect());
        params.return_by_value = Some(true);
        Ok(self.execute(params).await?.result.result.value)
    }

    /// The context the tab's scripts run in: the frame's while a step is scoped to one.
    fn script_context(&self) -> Option<ExecutionContextId> {
        self.frame.lock().unwrap().as_ref().map(|frame| frame.context)
    }

    /// `at`, a point of the visual viewport of the document the tab's scripts run in, as a
    /// point of the tab's visual viewport in its CSS pixels, as mouse and touch input take it
    /// at any zoom. A point of a frame that its parents' documents do not show there, being off
    /// the screen or under another element, fails.
    pub async fn place(&self, at: [f64; 2]) -> Result<[f64; 2], Stop> {
        Ok(self.placed(at).await?.0)
    }

    /// `place`, and in a frame the tab's visual viewport: its width, height and scale.
    pub async fn placed(&self, at: [f64; 2]) -> Result<([f64; 2], Option<[f64; 3]>), Stop> {
        let holders = self.frame.lock().unwrap().as_ref().map(|frame| frame.holders.clone());
        let Some(holders) = holders else { return Ok((at, None)) };
        let held = async |holder: &RemoteObjectId, [x, y]: [f64; 2]| {
            self.call(holder, HOLDER_BOX, vec![x.into(), y.into()]).await
        };
        through(&holders, at, held).await
    }

    pub(crate) async fn emulate(&self, view: View, setup: &Setup) -> Result<()> {
        self.execute(SetFocusEmulationEnabledParams::new(true)).await?;
        self.resize(view).await?;
        if view.mobile {
            self.execute(SetTouchEmulationEnabledParams::new(true)).await?;
        }
        self.execute(SetFontFamiliesParams::new(font_families())).await?;
        let scheme = if view.dark { "dark" } else { "light" };
        let motion = if setup.reduced_motion { "reduce" } else { "no-preference" };
        let features = [
            ("prefers-color-scheme", scheme),
            ("prefers-reduced-motion", motion),
            ("forced-colors", "none"),
            ("prefers-contrast", "no-preference"),
        ];
        self.execute(SetEmulatedMediaParams {
            media: Some(String::new()),
            features: Some(features.map(|(name, value)| MediaFeature::new(name, value)).to_vec()),
        })
        .await?;
        if let Some(zone) = &setup.timezone {
            // The tz database knew the name, Chromium's ICU may not.
            let set = self.execute(SetTimezoneOverrideParams::new(zone.name.clone())).await;
            refused(set, "Invalid timezone", zone.from, &zone.name)?;
        }
        if let Some(locale) = &setup.locale {
            // The tag has a BCP 47 shape, Chromium's ICU may not take it.
            let tag = &locale.tag;
            let set = self.execute(SetLocaleOverrideParams { locale: Some(tag.clone()) }).await;
            refused(set, "Invalid locale", locale.from, tag)?;
            // As Playwright does: an empty user agent keeps the browser's own, and its client
            // hints, while the locale sets Accept-Language and navigator.languages.
            let mut agent = SetUserAgentOverrideParams::new(String::new());
            agent.accept_language = Some(tag.clone());
            self.execute(agent).await?;
        }
        if let Some(auth) = &setup.auth {
            self.seed(auth).await?;
        }
        for script in super::scripts(setup, Engine::Chromium, view) {
            self.execute(AddScriptToEvaluateOnNewDocumentParams::new(script)).await?;
        }
        // The session's cookies once per tab, so one the site renews stays renewed. Chromium's
        // refusal may quote them; a timeout or a lost connection does not.
        if let Some(auth) = &setup.auth {
            let cookies = auth.cookies(Engine::Chromium)?;
            if !cookies.is_empty() {
                let cookies = cookie_params(&cookies).map_err(|error| auth.context(error))?;
                match self.execute(SetCookiesParams::new(cookies)).await {
                    Ok(_) => {}
                    Err(CdpError::Chrome(_)) => return Err(auth.refused(Engine::Chromium)),
                    Err(error) => return Err(error.into()),
                }
            }
        }
        if let Some(http_auth) = &setup.http_auth {
            *self.http_auth.lock().unwrap() = Some(http_auth.clone());
            self.enable_http_auth(http_auth).await?;
        }
        Ok(())
    }

    /// Enables origin-scoped `Fetch.requestPaused` interception to inject HTTP Basic Auth
    /// credentials on matching target origins. Note: `chromiumoxide` 0.9.1 unconditionally
    /// answers `Fetch.authRequired` with `Default` inside its target handler, so we do not set
    /// `handleAuthRequests: true` and instead inject the `Authorization` header on matching
    /// request-stage requests, keeping proxy auth and foreign origins untouched and staying
    /// compatible with `route` steps.
    async fn enable_http_auth(&self, http_auth: &Arc<super::auth::HttpAuth>) -> Result<()> {
        let patterns = http_auth.patterns();
        if patterns.is_empty() {
            return Ok(());
        }
        let mut events = self.page.event_listener::<EventRequestPaused>().await?;
        let enable = auth_fetch_params(&patterns);
        if let Err(error) = self.execute(enable).await {
            let _ = self.execute(fetch::DisableParams::default()).await;
            return Err(error.into());
        }
        let page = self.page.clone();
        let bound = self.bound.clone();
        let route_tx = self.fetch_route.clone();
        let auth = http_auth.clone();
        let task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            while let Some(event) = events.next().await {
                while tasks.try_join_next().is_some() {}
                let fragment = event.request.url_fragment.as_deref().unwrap_or_default();
                let url = format!("{}{fragment}", event.request.url);
                let preflight =
                    Preflight::asked(&event.request.method, event.request.headers.inner());
                let mut headers = request_headers(event.request.headers.inner());
                let tx = route_tx.lock().unwrap().clone();
                if let Some(tx) = tx {
                    let request = event.network_id.as_ref().map(|id| id.inner().clone());
                    let id = event.request_id.inner().clone();
                    match tx.send(Paused { id, request, url: url.clone(), preflight, headers }) {
                        Ok(()) => continue,
                        Err(unsent) => {
                            *route_tx.lock().unwrap() = None;
                            headers = unsent.0.headers;
                        }
                    }
                }
                let preflight =
                    Preflight::asked(&event.request.method, event.request.headers.inner());
                let mut params = ContinueRequestParams::new(event.request_id.clone());
                if let Some(headers) = basic_auth_headers(&headers, &url, preflight.as_ref(), &auth)
                {
                    params.headers = Some(headers);
                }
                let page = page.clone();
                let bound = bound.clone();
                tasks.spawn(async move {
                    let _ = execute(&page, &bound, params).await;
                });
            }
        });
        *self.fetching.lock().unwrap() = Some(Listening(task));
        Ok(())
    }

    /// Adds the localStorage script of each origin `auth` has items for, first, so it runs
    /// before the page's other scripts, and drops it once a top document of the origin commits.
    /// A script that could not be dropped seeds the next top document of its origin again, with
    /// a warning.
    async fn seed(&self, auth: &super::auth::Auth) -> Result<()> {
        let mut seeds = std::collections::HashMap::new();
        for (origin, script) in auth.seeds() {
            let added = self.execute(AddScriptToEvaluateOnNewDocumentParams::new(script)).await?;
            seeds.insert(origin, added.result.identifier.clone());
        }
        if seeds.is_empty() {
            return Ok(());
        }
        let mut navigated = self.page.event_listener::<EventFrameNavigated>().await?;
        let page = self.page.clone();
        let task = tokio::spawn(async move {
            while let Some(event) = navigated.next().await {
                let frame = &event.frame;
                let origin = super::auth::origin(&frame.url).filter(|_| frame.parent_id.is_none());
                let Some((origin, id)) = origin.and_then(|origin| seeds.remove_entry(&origin))
                else {
                    continue;
                };
                let removed = page.execute(RemoveScriptToEvaluateOnNewDocumentParams::new(id));
                if removed.await.is_err() {
                    super::auth::undropped(&origin);
                }
                if seeds.is_empty() {
                    break;
                }
            }
        });
        *self.seeding.lock().unwrap() = Some(Listening(task));
        Ok(())
    }

    pub async fn close(&self, browser: &browser::Browser) {
        browser.close_tab(self.page.clone(), self.context.clone()).await;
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
        self.execute(metrics).await?;
        Ok(())
    }

    /// Captures `area` as `grab` says. The viewport is the visual one: its scroll position and
    /// the page's zoom, which scales the view's size in CSS pixels.
    pub async fn capture(&self, area: Area, grab: Grab) -> Result<Vec<u8>, Stop> {
        let (clip, beyond) = match area {
            Area::Page { clip, beyond } => (clip.into(), beyond),
            Area::Viewport(view) => {
                let metrics = self.execute(GetLayoutMetricsParams::default()).await?.result;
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
        let data = self.execute(params).await?.result.data;
        base64::engine::general_purpose::STANDARD
            .decode(AsRef::<str>::as_ref(&data))
            .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))
    }

    /// Clicks the left button at a point of the visual viewport.
    pub async fn click(&self, x: f64, y: f64) -> Result<(), Stop> {
        self.mouse(DispatchMouseEventType::MouseMoved, [x, y], false).await?;
        self.press_mouse([x, y]).await?;
        self.mouse(DispatchMouseEventType::MouseReleased, [x, y], false).await
    }

    /// Presses the left button at a point of the visual viewport. A press that fails, which
    /// the bound may cut after it landed, is followed by a release there.
    pub async fn press_mouse(&self, at: [f64; 2]) -> Result<(), Stop> {
        let pressed = self.mouse(DispatchMouseEventType::MousePressed, at, true).await;
        if pressed.is_err() {
            let _ = self.mouse(DispatchMouseEventType::MouseReleased, at, false).await;
        }
        pressed
    }

    /// Moves the mouse to a point of the visual viewport.
    pub async fn hover(&self, x: f64, y: f64) -> Result<(), Stop> {
        self.mouse(DispatchMouseEventType::MouseMoved, [x, y], false).await
    }

    /// Types `text` into the focused element as one input.
    pub async fn insert_text(&self, text: &str) -> Result<(), Stop> {
        self.execute(InsertTextParams::new(text)).await?;
        Ok(())
    }

    /// Sends `combo`'s key events.
    pub async fn press(&self, combo: &Combo) -> Result<(), Stop> {
        input::press(combo, async |event: &input::KeyEvent| self.key_event(event).await).await
    }

    /// Sends one key event.
    async fn key_event(&self, event: &input::KeyEvent) -> Result<(), Stop> {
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
        let commands: Vec<&str> = commands.map(|command| command.trim_end_matches(':')).collect();
        if !commands.is_empty() {
            params = params.commands(commands);
        }
        let params = params.build().map_err(|error| Stop::Failed(anyhow!(error)))?;
        self.execute(params).await?;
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
        self.execute(params).await?;
        Ok(())
    }

    /// Moves the pressed mouse from `from` to the point `end` gives in `MOVES` steps and lets it
    /// go there, as Playwright's dragTo does; with `begin`, to `begin` first, and only then asks
    /// `end`, which may scroll the drop target into view once the drag started. A drag the page
    /// starts, as a `draggable` element does, goes on as drag events, since headless Chromium
    /// runs no drag of its own.
    pub async fn drag(
        &self,
        from: [f64; 2],
        begin: Option<[f64; 2]>,
        end: impl AsyncFnOnce() -> Result<[f64; 2], Stop>,
        deadline: Instant,
    ) -> Result<(), Stop> {
        let (mut last, mut data): (_, Option<DragData>) = (from, None);
        let result = async {
            let mut intercepted = self.page.event_listener::<EventDragIntercepted>().await?;
            self.execute(SetInterceptDragsParams::new(true)).await?;
            self.evaluate(DRAG_WATCH.into()).await.map_err(|(stop, _)| stop)?;
            let (mut to, mut end) = match begin {
                Some(begin) => (begin, Some(end)),
                None => (end().await?, None),
            };
            loop {
                for at in moves(last, to) {
                    // A move the bound cuts short may still land: the release goes there.
                    last = at;
                    if let Some(data) = &data {
                        self.drag_event(DispatchDragEventType::DragOver, at, data).await?;
                        continue;
                    }
                    self.mouse(DispatchMouseEventType::MouseMoved, at, true).await?;
                    let started = self.evaluate("window.kitDragged?.() ?? false".into()).await;
                    if started.map_err(|(stop, _)| stop)? != serde_json::Value::Bool(true) {
                        continue;
                    }
                    // A step that spent its time finding the elements still gets a moment here.
                    let until = deadline.max(Instant::now() + Duration::from_secs(2));
                    let wait = tokio::time::timeout_at(until.into(), intercepted.next());
                    let Ok(Some(event)) = wait.await else {
                        // Chromium may hold the drag it did not report: the cancel below ends it.
                        data = Some(DragData::new(Vec::new(), 0));
                        return Err(Stop::Failed(anyhow!("the page started a drag Chromium kept")));
                    };
                    // Chromium holds the drag now: a DragEnter cut short is cancelled below.
                    let held = data.insert(event.data.clone());
                    self.drag_event(DispatchDragEventType::DragEnter, at, held).await?;
                }
                match end.take() {
                    Some(end) => to = end().await?,
                    None => break,
                }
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
        let _ = self.execute(SetInterceptDragsParams::new(false)).await;
        result
    }

    async fn drag_event(
        &self,
        kind: DispatchDragEventType,
        [x, y]: [f64; 2],
        data: &DragData,
    ) -> Result<(), Stop> {
        self.execute(DispatchDragEventParams::new(kind, x, y, data.clone())).await?;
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
        let moved = async {
            self.execute(touch(DispatchTouchEventType::TouchStart, from)).await?;
            for at in moves(from, to) {
                tokio::time::sleep(Duration::from_millis(16)).await;
                self.execute(touch(DispatchTouchEventType::TouchMove, at)).await?;
            }
            Ok::<_, CdpError>(())
        };
        // A touch start the bound cut may have landed: the finger lifts all the same.
        let moved = moved.await;
        let lifted = self.execute(TouchEnd { r#type: "touchEnd", touch_points: [] }).await;
        moved?;
        lifted?;
        Ok(())
    }

    /// Pinches at a point of the visual viewport until the page's zoom changed by `scale`.
    pub async fn pinch(&self, [x, y]: [f64; 2], scale: f64) -> Result<(), Stop> {
        self.execute(SynthesizePinchGestureParams::new(x, y, scale)).await?;
        Ok(())
    }

    /// Sets the files of the file input `expression` evaluates to, which fires its input and
    /// change events.
    pub async fn upload(&self, expression: String, files: Vec<String>) -> Result<(), Stop> {
        let mut params = EvaluateParams::new(expression);
        params.context_id = self.script_context();
        let reply = self.execute(params).await?.result;
        let Some(id) = reply.result.object_id else {
            return Err(Stop::Failed(anyhow!("the file input left the page")));
        };
        let mut params = SetFileInputFilesParams::new(files);
        params.object_id = Some(id);
        self.execute(params).await?;
        Ok(())
    }

    /// Lets the tab's pages read and write the clipboard.
    pub async fn allow_clipboard(&self) -> Result<(), Stop> {
        for name in ["clipboard-read", "clipboard-write"] {
            let permission = PermissionDescriptor::new(name);
            let mut params = SetPermissionParams::new(permission, PermissionSetting::Granted);
            params.browser_context_id = Some(self.context.clone());
            self.execute(params).await?;
        }
        Ok(())
    }

    /// Reloads the page when `offset` is 0, or moves that many entries in its history, and
    /// returns the URL of the entry it moves to.
    pub async fn go(&self, offset: i64) -> Result<Option<String>, Stop> {
        if offset == 0 {
            self.execute(ReloadParams::default()).await?;
            return Ok(None);
        }
        let history = self.execute(GetNavigationHistoryParams::default()).await?.result;
        let index = usize::try_from(history.current_index + offset).ok();
        let Some(entry) = index.and_then(|index| history.entries.get(index)) else {
            let way = if offset < 0 { "back" } else { "forward" };
            return Err(Stop::Failed(anyhow!("there is no page to go {way} to")));
        };
        self.execute(NavigateToHistoryEntryParams::new(entry.id)).await?;
        Ok(Some(entry.url.clone()))
    }

    /// Sets `cookies` for the whole site of each one's URL, before the page loads.
    pub async fn set_cookies(&self, cookies: &[Cookie]) -> Result<()> {
        if cookies.is_empty() {
            return Ok(());
        }
        let cookies = cookie_params(cookies).map_err(|error| anyhow!("[page] cookies: {error}"))?;
        self.execute(SetCookiesParams::new(cookies))
            .await
            .map_err(|error| anyhow!("[page] cookies: {error}"))?;
        Ok(())
    }

    /// The cookies of the tab's browser context, HttpOnly ones included, that `--auth` would send
    /// the session `hosts` (`auth::listed`: their site family and Domain cookies of their parent
    /// domains), and how many others it holds. The answer is read as plain JSON, so a field a
    /// later Chromium adds fails nothing.
    pub async fn context_cookies(&self, hosts: &[String]) -> Result<(Vec<Cookie>, usize)> {
        let params = ContextCookies {};
        let answer = self.execute(params).await;
        let answer = answer.map_err(|error| anyhow!("reading the tab's cookies: {error}"))?;
        super::auth::listed(&answer.result["cookies"], Engine::Chromium, hosts)
    }

    /// Cookie names and security flags for `hosts`, never reading or returning any cookie value.
    pub async fn cookie_flags(&self, hosts: &[String]) -> Result<Vec<super::auth::CookieInfo>> {
        let params = ContextCookies {};
        let answer = self.execute(params).await;
        let answer = answer.map_err(|error| anyhow!("reading the tab's cookies: {error}"))?;
        super::auth::cookie_flags(&answer.result["cookies"], Engine::Chromium, hosts)
    }

    /// Adds a script that runs before the page's own in every later document of the tab, and
    /// returns its id for `remove_script`. The call goes on past a bound that cuts it, so a
    /// script Chromium adds after kit gave up on it is removed again. kit gives up 5 s before
    /// chromiumoxide does for the command's `--timeout` (`browser::call_timeout`), which drops
    /// a late answer and the id with it.
    pub async fn add_script(&self, source: String) -> Result<String> {
        if let Some(why) = self.bound.broken() {
            return Err(anyhow!(why));
        }
        let (answer, answered) = tokio::sync::oneshot::channel();
        let page = self.page.clone();
        tokio::spawn(async move {
            let added = page.execute(AddScriptToEvaluateOnNewDocumentParams::new(source)).await;
            if let Err(Ok(reply)) = answer.send(added) {
                let id = reply.result.identifier.clone();
                let _ = page.execute(RemoveScriptToEvaluateOnNewDocumentParams::new(id)).await;
            }
        });
        let patience = browser::call_timeout(self.bound.least()) - Duration::from_secs(5);
        let added = async |_| match tokio::time::timeout(patience, answered).await {
            Ok(added) => added.unwrap_or_else(|_| Err(CdpError::msg("the call ended unanswered"))),
            // The bound tells a slow page from a hung one, as for chromiumoxide's own timeout.
            Err(_) => Err(CdpError::Timeout),
        };
        let reply = self.bound.run(added, timed_out, ping(&self.page), CdpError::msg).await?;
        Ok(reply.result.identifier.inner().clone())
    }

    /// Removes a script `add_script` added, so later documents no longer run it.
    pub async fn remove_script(&self, id: &str) -> Result<()> {
        let params = RemoveScriptToEvaluateOnNewDocumentParams::new(ScriptIdentifier::new(id));
        self.execute(params).await?;
        Ok(())
    }

    /// Opens `url`. goto waits for the load event, and chromiumoxide stops waiting for any
    /// navigation after 30 s while Chromium goes on loading; neither that nor `deadline` is an
    /// error, since the network-idle wait after it decides. A page found hung is not asked.
    pub async fn goto(&self, url: &str, deadline: Instant) -> Result<()> {
        let left = deadline.saturating_duration_since(Instant::now());
        let go = async |_| match tokio::time::timeout(left, self.page.goto(url)).await {
            Ok(Ok(_) | Err(CdpError::Timeout)) | Err(_) => Ok(()),
            Ok(Err(error)) => Err(error),
        };
        Ok(self.bound.run(go, timed_out, ping(&self.page), CdpError::msg).await?)
    }

    /// The main frame's document, or why the page did not tell it in the time its bound gives
    /// the call.
    pub async fn shown(&self) -> Result<Shown, Unshown> {
        match self.execute(GetFrameTreeParams::default()).await {
            Ok(reply) => {
                let frame = reply.result.frame_tree.frame;
                let fragment = frame.url_fragment.as_deref().unwrap_or_default();
                let url = format!("{}{fragment}", frame.url);
                Ok(Shown { url, document: frame.loader_id.inner().clone() })
            }
            // The bound's error comes as a ChromeMessage (`execute`).
            Err(CdpError::ChromeMessage(why)) => Err(Unshown::Silent(why)),
            Err(error) => Err(Unshown::Failed(error.into())),
        }
    }

    /// Evaluates an expression in the current document, or the frame's that `enter` chose, and
    /// returns its value. The error also says whether the script may have run: false when the
    /// message never left kit or Chromium had no context to run it in, true when, for one, the
    /// page navigated while it ran.
    pub async fn evaluate(&self, expression: String) -> Result<serde_json::Value, (Stop, bool)> {
        let mut params = EvaluateParams::builder()
            .expression(expression)
            .await_promise(true)
            .return_by_value(true)
            .build()
            .map_err(|error| (Stop::Failed(anyhow!(error)), false))?;
        params.context_id = self.script_context();
        let reply = match self.execute(params).await {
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
        let response = |response: &Response| {
            let status = u16::try_from(response.status).unwrap_or_default();
            Event::Response { url: response.url.clone(), status }
        };
        let responses = page.event_listener::<EventResponseReceived>().await?;
        let responses = responses.flat_map(move |event| {
            // Chromium ends a fetch or XHR only once the page reads its body; its length lets
            // Net end it when the whole body came.
            let fetch = matches!(event.r#type, ResourceType::Fetch | ResourceType::Xhr);
            let headers = event.response.headers.inner().as_object();
            let header = |wanted: &str| {
                let headers = headers?;
                let (_, value) =
                    headers.iter().find(|(name, _)| name.eq_ignore_ascii_case(wanted))?;
                value.as_str().map(str::trim)
            };
            // Without a Content-Encoding the body bytes Chromium counts are the ones sent.
            let plain = header("Content-Encoding")
                .is_none_or(|coding| coding.is_empty() || coding.eq_ignore_ascii_case("identity"));
            let length = header("Content-Length").filter(|_| fetch && plain);
            let length = length.and_then(|length| length.parse::<u64>().ok());
            let id = event.request_id.inner().clone();
            let length = length.map(|bytes| Event::Length { id, bytes });
            futures::stream::iter([Some(response(&event.response)), length])
        });
        let data = page.event_listener::<EventDataReceived>().await?.map(|event| {
            // The body's bytes: encodedDataLength also counts HTTP/2 and QUIC framing.
            let bytes = u64::try_from(event.data_length).unwrap_or_default();
            (bytes > 0).then(|| Event::Data { id: event.request_id.inner().clone(), bytes })
        });
        // A redirect's response comes only with the request it redirects to. Chromium's own
        // redirects, such as an HSTS upgrade, say why in Non-Authoritative-Reason: no server
        // sent them.
        let internal = |response: &Response| {
            let headers = response.headers.inner().as_object();
            let named = |name: &String| name.eq_ignore_ascii_case("Non-Authoritative-Reason");
            headers.is_some_and(|headers| headers.keys().any(named))
        };
        let redirects = page.event_listener::<EventRequestWillBeSent>().await?;
        let redirects = redirects.map(move |event| {
            let redirect = event.redirect_response.as_ref().filter(|found| !internal(found));
            redirect.map(response)
        });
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
            if event.r#type == ConsoleApiCalledType::Debug
                && event.args.len() == 2
                && remote_text(&event.args[0]) == super::net::CSP_MARKER
            {
                return super::net::CspViolation::from_payload(&remote_text(&event.args[1]))
                    .map(Event::Csp);
            }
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
            responses.boxed(),
            data.boxed(),
            redirects.boxed(),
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
    /// until the returned task stops. A setup that fails turns both off again (or restores
    /// origin-scoped `--http-auth` Fetch interception if it was active).
    pub async fn intercept(
        &self,
        paused: UnboundedSender<Paused>,
    ) -> Result<(Answers, Listening), Stop> {
        let http_auth = self.http_auth.lock().unwrap().clone();
        let has_fetcher = self.fetching.lock().unwrap().is_some();
        let pattern =
            RequestPattern::builder().url_pattern("*").request_stage(RequestStage::Request);
        let enable = fetch::EnableParams::builder().pattern(pattern.build()).build();
        if has_fetcher {
            *self.fetch_route.lock().unwrap() = Some(paused);
            let enabled = match self.execute(SetCacheDisabledParams::new(true)).await {
                Ok(_) => self.execute(enable).await.map(drop),
                Err(error) => Err(error),
            };
            if let Err(error) = enabled {
                *self.fetch_route.lock().unwrap() = None;
                let _ = self.execute(SetCacheDisabledParams::new(false)).await;
                if let Some(auth) = &http_auth {
                    let _ = self.execute(auth_fetch_params(&auth.patterns())).await;
                }
                return Err(error.into());
            }
            let answers = Answers { page: self.page.clone(), bound: self.bound.clone(), http_auth };
            return Ok((answers, Listening(tokio::spawn(std::future::pending()))));
        }
        let mut events = self.page.event_listener::<EventRequestPaused>().await?;
        let enabled = match self.execute(SetCacheDisabledParams::new(true)).await {
            Ok(_) => self.execute(enable).await.map(drop),
            Err(error) => Err(error),
        };
        // A call the bound cut may have landed, and requests would then pause with nothing to
        // answer them.
        if let Err(error) = enabled {
            let _ = self.execute(fetch::DisableParams::default()).await;
            let _ = self.execute(SetCacheDisabledParams::new(false)).await;
            return Err(error.into());
        }
        let task = tokio::spawn(async move {
            while let Some(event) = events.next().await {
                let fragment = event.request.url_fragment.as_deref().unwrap_or_default();
                let url = format!("{}{fragment}", event.request.url);
                let request = event.network_id.as_ref().map(|id| id.inner().clone());
                let id = event.request_id.inner().clone();
                let preflight =
                    Preflight::asked(&event.request.method, event.request.headers.inner());
                let headers = Vec::new();
                if paused.send(Paused { id, request, url, preflight, headers }).is_err() {
                    break;
                }
            }
        });
        let answers = Answers { page: self.page.clone(), bound: self.bound.clone(), http_auth };
        Ok((answers, Listening(task)))
    }
}

/// Answers to the requests `Tab::intercept` paused, through the Fetch domain.
#[derive(Clone)]
pub struct Answers {
    page: Page,
    bound: Arc<Bound>,
    http_auth: Option<Arc<super::auth::HttpAuth>>,
}

impl Answers {
    async fn execute<T: Command>(
        &self,
        command: T,
    ) -> Result<CommandResponse<T::Response>, CdpError> {
        execute(&self.page, &self.bound, command).await
    }

    /// Fulfills the request, fails it as a network error does, or with no reply continues it
    /// (adding `--http-auth`'s Basic `Authorization` header when the URL's origin is allowed).
    pub async fn answer(&self, paused: &Paused, reply: Option<&Reply>) -> Result<()> {
        let id = fetch::RequestId::new(paused.id.clone());
        match reply {
            None => {
                let mut params = ContinueRequestParams::new(id);
                if let Some(http_auth) = &self.http_auth
                    && let Some(headers) = basic_auth_headers(
                        &paused.headers,
                        &paused.url,
                        paused.preflight.as_ref(),
                        http_auth,
                    )
                {
                    params.headers = Some(headers);
                }
                drop(self.execute(params).await?);
            }
            Some(Reply::Abort) => {
                drop(self.execute(FailRequestParams::new(id, ErrorReason::Failed)).await?)
            }
            Some(Reply::Fulfill { status, headers, body }) => {
                let mut params = FulfillRequestParams::new(id, *status);
                let headers = headers.iter().map(|(name, value)| HeaderEntry::new(name, value));
                params.response_headers = Some(headers.collect());
                let body = base64::engine::general_purpose::STANDARD.encode(body);
                params.body = Some(body.into());
                drop(self.execute(params).await?);
            }
        }
        Ok(())
    }
}

/// `Fetch.enable` parameters for `--http-auth` origin patterns at the Request stage.
fn auth_fetch_params(patterns: &[String]) -> fetch::EnableParams {
    let mut builder = fetch::EnableParams::builder();
    for url_pattern in patterns {
        builder = builder.pattern(
            RequestPattern::builder()
                .url_pattern(url_pattern)
                .request_stage(RequestStage::Request)
                .build(),
        );
    }
    builder.build()
}

/// Extracts string request headers from a CDP `Headers` JSON object.
fn request_headers(headers: &serde_json::Value) -> Vec<(String, String)> {
    let Some(map) = headers.as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect()
}

/// Builds `Fetch.continueRequest` headers adding `Authorization: Basic ...` when `url` is an
/// allowed origin, the request is not a CORS preflight, and no `Authorization` header is
/// already set.
fn basic_auth_headers(
    headers: &[(String, String)],
    url: &str,
    preflight: Option<&Preflight>,
    http_auth: &super::auth::HttpAuth,
) -> Option<Vec<HeaderEntry>> {
    if preflight.is_some() || !http_auth.allows(url) {
        return None;
    }
    if headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization")) {
        return None;
    }
    let mut entries: Vec<HeaderEntry> =
        headers.iter().map(|(name, value)| HeaderEntry::new(name, value)).collect();
    entries.push(HeaderEntry::new("Authorization", http_auth.header()));
    Some(entries)
}

/// `Network.setCookies`'s cookies: one with a domain set as Playwright sets it, one without
/// for its URL's host.
fn cookie_params(cookies: &[Cookie]) -> Result<Vec<CookieParam>> {
    let cookies = cookies.iter().map(|cookie| {
        let set = CookieParam::builder().name(&cookie.name).value(&cookie.value);
        let set = match &cookie.domain {
            Some(domain) => set.domain(domain),
            None => set.url(&cookie.url),
        };
        let mut set = set.path(&cookie.path).secure(cookie.secure).http_only(cookie.http_only);
        if let Some(expires) = cookie.expires {
            set = set.expires(TimeSinceEpoch::new(expires));
        }
        if let Some(same_site) = cookie.same_site {
            set = set.same_site(match same_site {
                "Strict" => CookieSameSite::Strict,
                "None" => CookieSameSite::None,
                _ => CookieSameSite::Lax,
            });
        }
        // The builder names a missing field, never a name or value.
        set.build().map_err(|error| anyhow!(error))
    });
    cookies.collect()
}

/// Sends `command` to `page` within the time `bound` gives a call (`Bound::run`); a call it cuts
/// short fails with the bound's text as a `CdpError::ChromeMessage`.
async fn execute<T: Command>(
    page: &Page,
    bound: &Bound,
    command: T,
) -> Result<CommandResponse<T::Response>, CdpError> {
    bound.run(async |_| page.execute(command).await, timed_out, ping(page), CdpError::msg).await
}

/// Whether chromiumoxide gave up waiting for Chromium's answer, as it does after its own
/// request timeout, which may come before the bound's end.
fn timed_out(error: &CdpError) -> bool {
    matches!(error, CdpError::Timeout)
}

/// Whether `page` answers a trivial script, with an error too, before chromiumoxide gives up.
async fn ping(page: &Page) -> bool {
    !matches!(page.execute(EvaluateParams::new("0")).await, Err(CdpError::Timeout))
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

/// Network.getAllCookies sent to a tab, which lists the cookies of the tab's own browser
/// context: Storage.getCookies takes `browserContextId` only from the browser's session, and
/// from a tab's lists the default context's. kit reads the answer as plain JSON.
#[derive(serde::Serialize, Debug)]
struct ContextCookies {}

impl chromiumoxide::Method for ContextCookies {
    fn identifier(&self) -> chromiumoxide::types::MethodId {
        "Network.getAllCookies".into()
    }
}

impl chromiumoxide::Command for ContextCookies {
    type Response = serde_json::Value;
}

/// How many moves a drag or a swipe takes.
const MOVES: u32 = 10;

/// The points of the moves from `from` to `to`, the last one `to`.
pub(crate) fn moves(from: [f64; 2], to: [f64; 2]) -> impl Iterator<Item = [f64; 2]> {
    (1..=MOVES).map(move |step| {
        let part = f64::from(step) / f64::from(MOVES);
        [from[0] + (to[0] - from[0]) * part, from[1] + (to[1] - from[1]) * part]
    })
}

/// The failure of a point in a frame that left the page, as `through` reports it, which `downcast_ref`
/// tells from a point the parents' documents do not show.
#[derive(Debug)]
pub(crate) struct FrameGone;

impl std::fmt::Display for FrameGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the frame left the page")
    }
}

impl std::error::Error for FrameGone {}

/// `at`, a point of the visual viewport of the innermost frame `holders` hold, as a point of the
/// page's visual viewport in its CSS pixels, which mouse and touch input take at any zoom, and
/// that viewport's width, height and scale once a frame element was passed. `held` calls
/// `HOLDER_BOX` on a frame element with a point of its document. A point of a frame that its
/// parents' documents do not show there, being off the screen or under another element, fails.
pub(crate) async fn through<H>(
    holders: &[H],
    at: [f64; 2],
    held: impl AsyncFn(&H, [f64; 2]) -> Result<Option<serde_json::Value>, Stop>,
) -> Result<([f64; 2], Option<[f64; 3]>), Stop> {
    type Seen = (f64, f64, f64, f64, f64, f64, Option<String>, f64);
    let [mut x, mut y] = at;
    let mut top = None;
    // From the innermost frame out, each frame element's document hit-tests the point.
    for holder in holders.iter().rev() {
        let value = held(holder, [x, y]).await?;
        let seen = value.and_then(|value| serde_json::from_value::<Seen>(value).ok());
        let Some(seen) = seen else {
            return Err(Stop::Failed(FrameGone.into()));
        };
        let why = match seen.6.as_deref() {
            None => None,
            Some("") => Some("stayed outside the viewport".to_owned()),
            Some(cover) => Some(format!("stayed covered by {cover}")),
        };
        if let Some(why) = why {
            return Err(Stop::Failed(anyhow!("the frame's element {why}")));
        }
        x += seen.0;
        y += seen.1;
        top = Some(seen);
    }
    let Some((_, _, left, up, width, height, _, scale)) = top else { return Ok((at, None)) };
    let [x, y] = [x - left, y - up];
    if x < 0.0 || y < 0.0 || x >= width || y >= height {
        return Err(Stop::Failed(anyhow!("the frame's element stayed outside the viewport")));
    }
    Ok(([x, y], Some([width, height, scale])))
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
        // A null's value reads back as none, and it has no description.
        None if object.subtype == Some(RemoteObjectSubtype::Null) => "null".to_owned(),
        None => object.description.clone().unwrap_or_default(),
    }
}
