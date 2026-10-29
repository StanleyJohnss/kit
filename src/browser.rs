//! Chromium over CDP with the switches and emulation of Playwright 1.64, so kit's captures
//! match the ones the projects' Playwright scripts take. Each kit call starts its own browser
//! and gives every page a fresh browser context.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::pin;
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
use futures::future::{Either, select, select_all};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::JoinHandle;

use crate::output::usage;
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

impl View {
    /// A view at the device pixel ratio the projects' scripts used unless `dpr` gives one: 2 for
    /// widths under 600, else 1.
    pub fn new(width: u32, height: u32, dpr: Option<f64>, mobile: bool, dark: bool) -> View {
        let dpr = dpr.unwrap_or(if width < 600 { 2.0 } else { 1.0 });
        View { width, height, dpr, mobile, dark }
    }
}

/// Refuses widths and a height kit does not emulate: under 1 or over 10000 pixels.
pub fn check_sizes(widths: &[u32], height: u32) -> Result<()> {
    if widths.iter().chain([&height]).any(|&size| !(1..=10_000).contains(&size)) {
        return Err(usage("widths and the height must be 1 to 10000 pixels"));
    }
    Ok(())
}

pub struct Browser {
    cdp: chromiumoxide::Browser,
    handler: JoinHandle<()>,
    profile: PathBuf,
}

/// Starts Chromium with `switches` on top of Playwright's, runs `work` with it and closes it.
/// Ctrl-C, SIGTERM and SIGHUP close Chromium too, also during the launch, and kit then exits
/// with 128 + the signal.
pub fn run<T>(
    executable: &Path,
    timeout: Duration,
    switches: &[&str],
    work: impl AsyncFnOnce(&Browser) -> T,
) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut signals = Signals::catch();
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let profile = private_temp()?.join(format!("chromium-{}-{stamp}", std::process::id()));
        // An interrupted launch is dropped with this statement, which kills its Chromium.
        let launch = Browser::launch(executable, &profile, timeout, switches);
        let launched = match select(pin!(launch), pin!(signals.next())).await {
            Either::Left((browser, _)) => Ok(browser),
            Either::Right((code, _)) => Err(code),
        };
        let browser = match launched {
            Ok(browser) => browser?,
            Err(code) => {
                let _ = std::fs::remove_dir_all(&profile);
                interrupted(code)
            }
        };
        let outcome = match select(pin!(work(&browser)), pin!(signals.next())).await {
            Either::Left((value, _)) => Ok(value),
            Either::Right((code, _)) => Err(code),
        };
        browser.close().await;
        match outcome {
            Ok(value) => Ok(value),
            Err(code) => interrupted(code),
        }
    })
}

/// Leaves kit after a signal, once Chromium is closed.
fn interrupted(code: i32) -> ! {
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted");
    std::process::exit(code)
}

impl Browser {
    /// Starts Chromium with the profile directory `profile` and the extra `switches`, through
    /// the proxy from the environment.
    async fn launch(
        executable: &Path,
        profile: &Path,
        timeout: Duration,
        switches: &[&str],
    ) -> Result<Browser> {
        let profile = profile.to_path_buf();
        let mut values: Vec<(&str, String)> =
            VALUES.iter().map(|(key, value)| (*key, value.to_string())).collect();
        // Chromium ignores the proxy variables; it bypasses loopback by itself.
        if let Some((proxy, _)) = tools::proxy() {
            values.push(("proxy-server", chromium_proxy(&proxy)));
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
            // chromiumoxide drops a command that has waited this long; it stays above the
            // command's own --timeout, which reports the failure.
            .request_timeout(timeout.max(Duration::from_secs(30)) + Duration::from_secs(5))
            .args(FLAGS.iter().chain(switches).copied())
            .args(values.iter().map(|(key, value)| (*key, value.as_str())))
            .build()
            .map_err(|error| anyhow!(error))?;
        let (cdp, mut handler) = match chromiumoxide::Browser::launch(config).await {
            Ok(launched) => launched,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&profile);
                return Err(error).with_context(|| format!("starting {}", executable.display()));
            }
        };
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Ok(Browser { cdp, handler, profile })
    }

    /// A blank page in a fresh browser context, emulated as `view`, that runs `init_scripts`
    /// before the scripts of every document it loads. A page that fails to start is closed
    /// with its context.
    pub async fn page(&self, view: View, init_scripts: &[String]) -> Result<Tab> {
        let context = self
            .cdp
            .create_browser_context(CreateBrowserContextParams {
                dispose_on_detach: Some(true),
                ..Default::default()
            })
            .await?;
        let page = async {
            let target = CreateTargetParams::builder()
                .url("about:blank")
                .browser_context_id(context.clone())
                .build()
                .map_err(|error| anyhow!(error))?;
            Ok(self.cdp.new_page(target).await?)
        };
        let page = match page.await {
            Ok(page) => page,
            Err(error) => {
                briefly(self.cdp.dispose_browser_context(context)).await;
                return Err(error);
            }
        };
        let tab = Tab { page, context };
        if let Err(error) = tab.emulate(view, init_scripts).await {
            tab.close(self).await;
            return Err(error);
        }
        Ok(tab)
    }

    /// Closes Chromium, killing it when it has not exited in 5 seconds, and removes its profile.
    async fn close(mut self) {
        let close = async {
            let _ = self.cdp.close().await;
            let _ = self.cdp.wait().await;
        };
        if tokio::time::timeout(Duration::from_secs(5), close).await.is_err() {
            let _ = self.cdp.kill().await;
        }
        self.handler.abort();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// The signals that stop kit, caught so that Chromium does not outlive it.
struct Signals(Vec<(Signal, i32)>);

impl Signals {
    fn catch() -> Signals {
        let kinds = [
            (SignalKind::interrupt(), 130),
            (SignalKind::terminate(), 143),
            (SignalKind::hangup(), 129),
        ];
        Signals(
            kinds.into_iter().filter_map(|(kind, code)| Some((signal(kind).ok()?, code))).collect(),
        )
    }

    /// The exit code for the first signal that arrives.
    async fn next(&mut self) -> i32 {
        if self.0.is_empty() {
            return std::future::pending().await;
        }
        let waits = self.0.iter_mut().map(|(signal, code)| {
            Box::pin(async move {
                signal.recv().await;
                *code
            })
        });
        select_all(waits).await.0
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
        // The orientations Playwright sets.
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
        briefly(self.page.close()).await;
        briefly(browser.cdp.dispose_browser_context(self.context)).await;
    }
}

/// Cleanup that waits 5 seconds at most, so a browser that stopped answering does not hold up
/// the error or the result.
async fn briefly(cleanup: impl Future) {
    let _ = tokio::time::timeout(Duration::from_secs(5), cleanup).await;
}

/// The proxy URL as `--proxy-server` takes it. Chromium cannot log in with a user name and
/// password from there, and they would show in `ps`, so they are left out. Chromium does not
/// know `socks5h` and `socks4a`: `socks5h` becomes `socks5`, through which Chromium resolves
/// names on the proxy anyway, and `socks4a` becomes `socks4`.
fn chromium_proxy(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    // A host has no `@`, and a raw password may have a `/`.
    let rest = match rest.rsplit_once('@') {
        Some((_, rest)) => {
            eprintln!("kit: Chromium cannot log in to the proxy, so its password is left out");
            rest
        }
        None => rest,
    };
    let host = rest.split('/').next().unwrap_or_default();
    let scheme = scheme.to_ascii_lowercase();
    let scheme = match scheme.as_str() {
        "socks5h" => "socks5",
        "socks4a" => "socks4",
        other => other,
    };
    format!("{scheme}://{host}")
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
