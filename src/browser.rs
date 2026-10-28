//! Chromium over CDP with the switches and emulation of Playwright 1.64, so kit's captures
//! match the ones the projects' Playwright scripts take. Each kit call starts its own browser
//! and gives every page a fresh browser context.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use chromiumoxide::cdp::browser_protocol::browser::BrowserContextId;
use chromiumoxide::cdp::browser_protocol::emulation::{
    MediaFeature, ScreenOrientation, ScreenOrientationType, SetDeviceMetricsOverrideParams,
    SetEmulatedMediaParams, SetFocusEmulationEnabledParams, SetTouchEmulationEnabledParams,
};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, FontFamilies, SetFontFamiliesParams,
};
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams,
};
use chromiumoxide::{BrowserConfig, Page};
use futures::StreamExt;
use tokio::task::JoinHandle;

use crate::project::private_temp;
use crate::tools;

/// Playwright's `chromiumSwitches` and headless switches, without the leading dashes.
/// chromiumoxide adds `--headless`, `--hide-scrollbars`, `--mute-audio`, `--no-sandbox` and
/// `--disable-extensions` itself.
const FLAGS: &[&str] = &[
    "disable-field-trial-config",
    "disable-background-networking",
    "disable-background-timer-throttling",
    "disable-backgrounding-occluded-windows",
    "disable-back-forward-cache",
    "disable-breakpad",
    "disable-client-side-phishing-detection",
    "disable-component-extensions-with-background-pages",
    "disable-component-update",
    "no-default-browser-check",
    "disable-default-apps",
    "disable-dev-shm-usage",
    "allow-pre-commit-input",
    "disable-hang-monitor",
    "disable-ipc-flooding-protection",
    "disable-popup-blocking",
    "disable-prompt-on-repost",
    "disable-renderer-backgrounding",
    "metrics-recording-only",
    "no-first-run",
    "use-mock-keychain",
    "no-service-autorun",
    "export-tagged-pdf",
    "disable-search-engine-choice-screen",
    "unsafely-disable-devtools-self-xss-warnings",
    "disable-infobars",
    "disable-sync",
    "enable-unsafe-swiftshader",
];
const VALUES: &[(&str, &str)] = &[
    (
        "disable-features",
        "AvoidUnnecessaryBeforeUnloadCheckSync,DestroyProfileOnBrowserClose,\
         DialMediaRouteProvider,GlobalMediaControls,HttpsUpgrades,LensOverlay,MediaRouter,\
         PaintHolding,ThirdPartyStoragePartitioning,BlockOriginHeaderModificationOnRedirect,\
         Translate,AutoDeElevate,OptimizationHints,NetworkTimeServiceQuerying,AimEnabled",
    ),
    ("enable-features", "CDPScreenshotNewSurface"),
    ("force-color-profile", "srgb"),
    ("password-store", "basic"),
    // Headless Chromium otherwise reports no hover and no fine pointer to media queries.
    (
        "blink-settings",
        "primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4",
    ),
];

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

/// How a page is emulated.
#[derive(Clone, Copy)]
pub struct View {
    pub width: u32,
    pub height: u32,
    pub dpr: f64,
    /// isMobile and touch, as in Playwright's `isMobile` and `hasTouch`.
    pub mobile: bool,
    pub dark: bool,
}

pub struct Browser {
    cdp: chromiumoxide::Browser,
    handler: JoinHandle<()>,
    profile: PathBuf,
}

impl Browser {
    /// Starts Chromium with a profile of its own, through the proxy from the environment.
    pub async fn launch(executable: &Path) -> Result<Browser> {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let profile = private_temp()?.join(format!("chromium-{}-{stamp}", std::process::id()));
        let mut values: Vec<(&str, String)> =
            VALUES.iter().map(|(key, value)| (*key, value.to_string())).collect();
        // Chromium ignores the proxy variables; it bypasses loopback by itself.
        if let Some((proxy, _)) = tools::proxy() {
            values.push(("proxy-server", proxy));
            if let Some(bypass) = tools::no_proxy() {
                values.push(("proxy-bypass-list", bypass_list(&bypass)));
            }
        }
        let config = BrowserConfig::builder()
            .chrome_executable(executable)
            .disable_default_args()
            .no_sandbox()
            .viewport(None)
            .user_data_dir(&profile)
            .launch_timeout(Duration::from_secs(30))
            .args(FLAGS.iter().copied())
            .args(values.iter().map(|(key, value)| (*key, value.as_str())))
            .build()
            .map_err(|error| anyhow!(error))?;
        let (cdp, mut handler) = chromiumoxide::Browser::launch(config)
            .await
            .with_context(|| format!("starting {}", executable.display()))?;
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Ok(Browser { cdp, handler, profile })
    }

    /// A blank page in a fresh browser context, emulated as `view`, that runs `init_scripts`
    /// before the scripts of every document it loads.
    pub async fn page(&self, view: View, init_scripts: &[String]) -> Result<Tab> {
        let context = self
            .cdp
            .create_browser_context(CreateBrowserContextParams {
                dispose_on_detach: Some(true),
                ..Default::default()
            })
            .await?;
        let target = CreateTargetParams::builder()
            .url("about:blank")
            .browser_context_id(context.clone())
            .build()
            .map_err(|error| anyhow!(error))?;
        let page = self.cdp.new_page(target).await?;
        let tab = Tab { page, context };
        tab.emulate(view, init_scripts).await?;
        Ok(tab)
    }

    pub async fn close(mut self) {
        let _ = self.cdp.close().await;
        let _ = self.cdp.wait().await;
        self.handler.abort();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// A page and the browser context that only it uses.
pub struct Tab {
    pub page: Page,
    context: BrowserContextId,
}

impl Tab {
    async fn emulate(&self, view: View, init_scripts: &[String]) -> Result<()> {
        let page = &self.page;
        page.execute(SetFocusEmulationEnabledParams::new(true)).await?;
        let mut metrics =
            SetDeviceMetricsOverrideParams::new(view.width, view.height, view.dpr, view.mobile);
        metrics.screen_width = Some(view.width.into());
        metrics.screen_height = Some(view.height.into());
        let orientation = match (view.mobile, view.width > view.height) {
            (true, true) => ScreenOrientation::new(ScreenOrientationType::LandscapePrimary, 90),
            (true, false) => ScreenOrientation::new(ScreenOrientationType::PortraitPrimary, 0),
            (false, _) => ScreenOrientation::new(ScreenOrientationType::LandscapePrimary, 0),
        };
        metrics.screen_orientation = Some(orientation);
        page.execute(metrics).await?;
        if view.mobile {
            page.execute(SetTouchEmulationEnabledParams::new(true)).await?;
        }
        page.execute(SetFontFamiliesParams::new(font_families())).await?;
        let scheme = if view.dark { "dark" } else { "light" };
        let features = [
            ("prefers-color-scheme", scheme),
            ("prefers-reduced-motion", "no-preference"),
            ("forced-colors", "none"),
            ("prefers-contrast", "no-preference"),
        ];
        page.execute(SetEmulatedMediaParams {
            media: Some(String::new()),
            features: Some(features.map(|(name, value)| MediaFeature::new(name, value)).to_vec()),
        })
        .await?;
        for script in init_scripts {
            page.execute(AddScriptToEvaluateOnNewDocumentParams::new(script.clone())).await?;
        }
        Ok(())
    }

    pub async fn close(self, browser: &Browser) {
        let _ = self.page.close().await;
        let _ = browser.cdp.dispose_browser_context(self.context).await;
    }
}

/// NO_PROXY as Chromium's bypass list, converted the way Playwright converts its `bypass`.
fn bypass_list(no_proxy: &str) -> String {
    let rules: Vec<String> = no_proxy
        .split(',')
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
        .map(|rule| if rule.starts_with('.') { format!("*{rule}") } else { rule.to_owned() })
        .collect();
    rules.join(";")
}
