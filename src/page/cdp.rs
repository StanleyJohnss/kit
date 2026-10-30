//! The Chromium side of a page: a tab in a browser context of its own, driven over CDP.

use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::browser::BrowserContextId;
use chromiumoxide::cdp::browser_protocol::emulation::{
    MediaFeature, ScreenOrientation, ScreenOrientationType, SetDeviceMetricsOverrideParams,
    SetEmulatedMediaParams, SetFocusEmulationEnabledParams, SetLocaleOverrideParams,
    SetTimezoneOverrideParams, SetTouchEmulationEnabledParams, SetUserAgentOverrideParams,
};
use chromiumoxide::cdp::browser_protocol::network::{CookieParam, SetCookiesParams};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, FontFamilies, GetFrameTreeParams,
    RemoveScriptToEvaluateOnNewDocumentParams, ScriptIdentifier, SetFontFamiliesParams,
};
use chromiumoxide::cdp::js_protocol::runtime::EvaluateParams;
use chromiumoxide::error::CdpError;

use super::{Cookie, Engine, Setup, Shown, Stop, exception_text};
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
}
