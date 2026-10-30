//! Chromium over CDP with the switches and emulation of Playwright 1.64, so kit's captures
//! match the ones the projects' Playwright scripts take. One Chromium per executable, switches
//! and rendering environment serves the whole machine: the first kit call starts it under a
//! hidden `kit browser-keeper`, later calls connect to it, and each call gives every page a
//! fresh browser context of its own. The keeper shuts Chromium down once it stands unused.

use std::cell::RefCell;
use std::fs::{self, File, TryLockError};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::browser::BrowserContextId;
use chromiumoxide::cdp::browser_protocol::emulation::{
    MediaFeature, ScreenOrientation, ScreenOrientationType, SetDeviceMetricsOverrideParams,
    SetEmulatedMediaParams, SetFocusEmulationEnabledParams, SetTimezoneOverrideParams,
    SetTouchEmulationEnabledParams,
};
use chromiumoxide::cdp::browser_protocol::page::{
    AddScriptToEvaluateOnNewDocumentParams, FontFamilies, SetFontFamiliesParams,
};
use chromiumoxide::cdp::browser_protocol::target::{
    CreateBrowserContextParams, CreateTargetParams,
};
use chromiumoxide::handler::{Handler, HandlerConfig};
use futures::StreamExt;
use futures::future::{Either, select, select_all};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::JoinHandle;

use crate::output::usage;
use crate::page::{Engine, Setup};
use crate::process;
use crate::project::state_dir;
use crate::tools;
use crate::{dev, task};

/// How long the shared browser may stand unused before it exits, unless `KIT_BROWSER_IDLE`
/// gives other seconds.
const IDLE: u64 = 120;
/// How long Chromium may take to start and write its DevTools endpoint.
const LAUNCH: Duration = Duration::from_secs(30);
/// The size at which the keeper empties Chromium's log.
const LOG_LIMIT: u64 = 16 << 20;
/// How long another shared browser's directory may stand unused before a start removes it.
const STALE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Playwright's `chromiumSwitches` and headless switches, without the leading dashes.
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

/// Widths under this are a phone's: device pixel ratio 2, and `kit site check` emulates a phone.
pub const PHONE: u32 = 600;

impl View {
    /// A view at the device pixel ratio the projects' scripts used unless `dpr` gives one: 2 for
    /// widths under PHONE, else 1.
    pub fn new(width: u32, height: u32, dpr: Option<f64>, mobile: bool, dark: bool) -> View {
        let dpr = dpr.unwrap_or(if width < PHONE { 2.0 } else { 1.0 });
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

/// A connection to the machine's shared Chromium.
pub struct Browser {
    cdp: chromiumoxide::Browser,
    handler: JoinHandle<()>,
    /// The browser contexts this call created and has not disposed yet.
    contexts: RefCell<Vec<BrowserContextId>>,
    /// A shared lock on the browser's `use.lock`: while a call holds it, the keeper leaves
    /// Chromium running.
    using: File,
}

/// Connects to the shared Chromium with `switches` on top of Playwright's, starting it if none
/// runs, runs `work` with it and disposes the browser contexts `work` opened. Ctrl-C, SIGTERM
/// and SIGHUP dispose them too, and kit then exits with 128 + the signal; Chromium stays for
/// the next call.
pub fn run<T>(
    executable: &Path,
    timeout: Duration,
    switches: &[&str],
    work: impl AsyncFnOnce(&Browser) -> T,
) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(async {
        let mut signals = Signals::catch();
        // A signal `process::catch_signals` caught before this point never reaches `signals`.
        if process::interrupted() != 0 {
            interrupted(128 + process::interrupted());
        }
        // An interrupted connection is dropped with this statement. A Chromium it started runs
        // on under its keeper.
        let connect = Browser::connect(executable, timeout, switches);
        let browser = match signals.race(connect).await {
            Ok(browser) => browser?,
            Err(code) => interrupted(code),
        };
        let outcome = signals.race(work(&browser)).await;
        browser.release().await;
        match outcome {
            Ok(value) => Ok(value),
            Err(code) => interrupted(code),
        }
    })
}

/// Leaves kit after a signal, once its browser contexts are disposed, and stops the dev servers
/// `--serve` started and removes the temporary worktree of `--compare`, since exiting skips
/// their drops.
pub(crate) fn interrupted(code: i32) -> ! {
    dev::stop_served();
    task::remove_temporary();
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted");
    std::process::exit(code)
}

impl Browser {
    /// Connects to the Chromium for `executable`, `switches` and the proxy from the
    /// environment, starting it when none runs or the recorded one does not answer.
    async fn connect(executable: &Path, timeout: Duration, switches: &[&str]) -> Result<Browser> {
        let idle = idle_limit()?;
        let mut command = command(executable, switches)?;
        let shared = Shared::new(&command)?;
        command.push(format!("--user-data-dir={}", shared.profile().display()));
        // Calls connect one at a time, so two never start two browsers, and the keeper cannot
        // shut Chromium down between a call's check and its connection.
        let launch = shared.launch(timeout.max(LAUNCH)).await?;
        let running = process::read(&shared.name)?.filter(process::Record::leader_running);
        let found = match running.and_then(|_| endpoint(&shared.profile())) {
            Some(url) => attach(&url, timeout).await.ok(),
            None => None,
        };
        let (cdp, mut handler) = match found {
            Some(connection) => connection,
            None => {
                let url = shared.start(&command, idle).await?;
                attach(&url, timeout).await?
            }
        };
        let using = shared.lock("use")?;
        take(&using, true, timeout.max(LAUNCH)).await?;
        let _ = using.set_modified(SystemTime::now());
        drop(launch);
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        Ok(Browser { cdp, handler, contexts: RefCell::default(), using })
    }

    /// A blank page in a fresh browser context, emulated as `view` and `setup`, that runs the
    /// setup's scripts before the scripts of every document it loads. A page that fails to start is closed
    /// with its context.
    pub async fn page(&self, view: View, setup: &Setup) -> Result<Tab> {
        let context = self
            .cdp
            .create_browser_context(CreateBrowserContextParams {
                // Chromium disposes the context itself when kit's connection drops.
                dispose_on_detach: Some(true),
                ..Default::default()
            })
            .await?;
        self.contexts.borrow_mut().push(context.clone());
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
                self.dispose(context).await;
                return Err(error);
            }
        };
        let tab = Tab { page, context };
        if let Err(error) = tab.emulate(view, setup).await {
            tab.close(self).await;
            return Err(error);
        }
        Ok(tab)
    }

    async fn dispose(&self, context: BrowserContextId) {
        self.contexts.borrow_mut().retain(|id| *id != context);
        briefly(self.cdp.dispose_browser_context(context)).await;
    }

    /// Disposes the contexts this call left open and lets go of Chromium without closing it.
    async fn release(self) {
        for context in self.contexts.take() {
            briefly(self.cdp.dispose_browser_context(context)).await;
        }
        // The keeper counts the idle time from here.
        let _ = self.using.set_modified(SystemTime::now());
        self.handler.abort();
    }
}

/// Chromium's command line without its profile: Playwright's switches, the extra `switches`,
/// the proxy from the environment, and the switches chromiumoxide adds when it launches
/// Chromium itself.
fn command(executable: &Path, switches: &[&str]) -> Result<Vec<String>> {
    let mut values: Vec<(&str, String)> =
        VALUES.iter().map(|(key, value)| (*key, value.to_string())).collect();
    // Chromium ignores the proxy variables; it bypasses loopback by itself.
    if let Some((proxy, variable)) = tools::proxy() {
        values.push(("proxy-server", proxy_server(&proxy, variable, Engine::Chromium)?));
        if let Some(bypass) = tools::no_proxy() {
            values.push(("proxy-bypass-list", bypass_list(&bypass)));
        }
    }
    let launch = [
        "remote-debugging-port=0",
        "disable-extensions",
        "no-sandbox",
        "disable-setuid-sandbox",
        "headless",
        "hide-scrollbars",
        "mute-audio",
    ];
    let mut command = vec![executable.to_string_lossy().into_owned()];
    command.extend(FLAGS.iter().chain(switches).map(|flag| format!("--{flag}")));
    command.extend(values.iter().map(|(key, value)| format!("--{key}={value}")));
    command.extend(launch.iter().map(|flag| format!("--{flag}")));
    Ok(command)
}

/// The idle time after which the keeper shuts Chromium down: `KIT_BROWSER_IDLE` seconds.
fn idle_limit() -> Result<u64> {
    match std::env::var("KIT_BROWSER_IDLE") {
        Ok(value) => value.parse().ok().filter(|&seconds: &u64| seconds > 0).ok_or_else(|| {
            usage(format!("KIT_BROWSER_IDLE={value} is not a positive number of seconds"))
        }),
        Err(_) => Ok(IDLE),
    }
}

/// The variables that change what a page sees or how it renders: the time zone, the locale and
/// fontconfig's settings. Chromium inherits them from the call that starts it, so they are part
/// of the shared browser's hash and a call with other values gets a Chromium of its own.
fn rendering_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .map(|(key, value)| {
            (key.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())
        })
        .filter(|(key, _)| {
            ["TZ", "LANG", "LANGUAGE"].contains(&key.as_str())
                || key.starts_with("LC_")
                || key.starts_with("FONTCONFIG_")
        })
        .collect();
    env.sort();
    env
}

/// Connects to Chromium's DevTools endpoint `url`.
async fn attach(url: &str, timeout: Duration) -> Result<(chromiumoxide::Browser, Handler)> {
    let config = HandlerConfig {
        viewport: None,
        // chromiumoxide drops a command that has waited this long; it stays above the
        // command's own --timeout, which reports the failure.
        request_timeout: timeout.max(Duration::from_secs(30)) + Duration::from_secs(5),
        ..HandlerConfig::default()
    };
    let connect = chromiumoxide::Browser::connect_with_config(url, config);
    match tokio::time::timeout(Duration::from_secs(10), connect).await {
        Ok(connected) => connected.with_context(|| format!("connecting to Chromium at {url}")),
        Err(_) => bail!("Chromium at {url} did not answer in 10s"),
    }
}

/// The endpoint Chromium writes into its profile once it listens: the port, then the path.
fn endpoint(profile: &Path) -> Option<String> {
    let text = fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port: u16 = lines.next()?.parse().ok()?;
    let path = lines.next().filter(|path| path.starts_with("/devtools/browser/"))?;
    Some(format!("ws://127.0.0.1:{port}{path}"))
}

/// Takes `lock`, shared or exclusive, within `limit`. It polls, so a signal still stops kit.
async fn take(lock: &File, shared: bool, limit: Duration) -> Result<()> {
    take_by(lock, shared, Instant::now() + limit, limit).await
}

/// Takes `lock` by `deadline`; a lock still held then is reported as held for `limit`.
async fn take_by(lock: &File, shared: bool, deadline: Instant, limit: Duration) -> Result<()> {
    loop {
        match if shared { lock.try_lock_shared() } else { lock.try_lock() } {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(TryLockError::WouldBlock) => {
                bail!("the shared browser stayed locked for {}s", limit.as_secs())
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// A shared Chromium's files: the keeper's pidfile `browser-<hash>`, and `<state>/browser/<hash>/`
/// with the profile, Chromium's log, `launch.lock`, `use.lock` and `exited`. The hash, FNV-1a so
/// that every kit build gives the same, covers the executable, the switches and the rendering
/// environment.
struct Shared {
    name: String,
    dir: PathBuf,
}

impl Shared {
    fn new(command: &[String]) -> Result<Shared> {
        let env = rendering_env();
        let parts = command
            .iter()
            .map(String::as_str)
            .chain(env.iter().flat_map(|(key, value)| [key.as_str(), value.as_str()]));
        // Each part ends with a 0 byte, which no argument or variable holds.
        let bytes: Vec<u8> = parts.flat_map(|part| part.bytes().chain([0])).collect();
        let hash = dev::fnv1a(&bytes);
        Shared::named(&format!("browser-{hash:016x}"))
    }

    fn named(name: &str) -> Result<Shared> {
        let hash = name.strip_prefix("browser-").context("not a shared browser's name")?;
        Ok(Shared { name: name.to_owned(), dir: state_dir()?.join("browser").join(hash) })
    }

    fn profile(&self) -> PathBuf {
        self.dir.join("profile")
    }

    /// The file where the keeper writes Chromium's exit status before it waits for the launch
    /// lock, which the call that started Chromium holds while it waits for the endpoint.
    fn exited(&self) -> PathBuf {
        self.dir.join("exited")
    }

    /// Chromium's and the keeper's output.
    fn log(&self) -> PathBuf {
        self.dir.join("chromium.log")
    }

    fn lock(&self, name: &str) -> Result<File> {
        let path = self.dir.join(format!("{name}.lock"));
        File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))
    }

    /// Creates the directory and takes its launch lock within `limit`. A start that sweeps old
    /// directories may remove this one meanwhile, and a lock on a removed file guards nothing,
    /// so the lock counts only while its path still names the file held.
    async fn launch(&self, limit: Duration) -> Result<File> {
        let deadline = Instant::now() + limit;
        let path = self.dir.join("launch.lock");
        loop {
            fs::create_dir_all(&self.dir)
                .with_context(|| format!("creating {}", self.dir.display()))?;
            match self.lock("launch") {
                Ok(lock) => {
                    take_by(&lock, false, deadline, limit).await?;
                    if current(&lock, &path) {
                        return Ok(lock);
                    }
                }
                Err(_) if !self.dir.exists() => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                bail!("{} kept disappearing", self.dir.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Starts the keeper, which runs Chromium in its process group, and returns Chromium's
    /// DevTools endpoint. The group of a keeper that was killed, Chromium with it, is stopped
    /// first, and its profile removed. Starting is rare, so it also removes the directories of
    /// other shared browsers unused for `STALE`, on a thread of its own whose failure never
    /// fails the command.
    async fn start(&self, command: &[String], idle: u64) -> Result<String> {
        let own = self.dir.clone();
        // A plain thread nobody joins: the runtime would wait for a blocking task at exit.
        drop(thread::spawn(move || sweep(&own)));
        self.stop().await?;
        let _ = fs::remove_file(self.exited());
        let log = self.log();
        let _ = fs::remove_file(&log);
        let kit = std::env::current_exe().context("finding kit's own path")?;
        let mut keeper = vec![
            kit.to_string_lossy().into_owned(),
            "browser-keeper".to_owned(),
            format!("--name={}", self.name),
            format!("--idle={idle}"),
            "--".to_owned(),
        ];
        keeper.extend_from_slice(command);
        let record = process::spawn(&self.name, &keeper, &self.dir, &log, None, None)?;
        let deadline = Instant::now() + LAUNCH;
        loop {
            if let Some(url) = endpoint(&self.profile()) {
                return Ok(url);
            }
            if let Ok(status) = fs::read_to_string(self.exited()) {
                bail!("Chromium exited at start ({status}); its output is in {}", log.display());
            }
            if !record.leader_running() {
                bail!("Chromium exited at start; its output is in {}", log.display());
            }
            if Instant::now() >= deadline {
                self.stop().await?;
                bail!("Chromium did not start in 30s; its output is in {}", log.display());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Stops the keeper's process group, Chromium with it, and removes the profile. Both wait
    /// for seconds, so they run on a blocking thread and a signal still stops kit meanwhile.
    async fn stop(&self) -> Result<()> {
        let (name, profile) = (self.name.clone(), self.profile());
        tokio::task::spawn_blocking(move || {
            process::stop(&name, Duration::from_secs(2))?;
            remove_profile(&profile);
            Ok(())
        })
        .await?
    }

    /// The launch lock, held, when no call uses Chromium or is connecting to it and the last
    /// call let go of it at least `idle` ago. A call takes the use lock only under the launch
    /// lock, so none starts using Chromium while the keeper holds it.
    fn idle(&self, idle: Duration) -> Option<File> {
        let launch = self.lock("launch").ok()?;
        launch.try_lock().ok()?;
        let using = self.lock("use").ok()?;
        using.try_lock().ok()?;
        let used = using.metadata().ok()?.modified().ok()?;
        (used.elapsed().unwrap_or_default() >= idle).then_some(launch)
    }
}

/// Removes a profile, retrying for 2 seconds while Chromium's helper processes may still write
/// into it after the browser process ended.
fn remove_profile(profile: &Path) {
    for _ in 0..20 {
        match fs::remove_dir_all(profile) {
            Err(error) if error.kind() == ErrorKind::NotFound => return,
            Ok(()) if !profile.exists() => return,
            _ => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Removes the sibling directories of `own` under `<state>/browser/` whose shared browser has
/// stood unused for `STALE`, and the leftovers of removals a killed kit did not finish. Any
/// error leaves a directory alone.
fn sweep(own: &Path) {
    let Some(entries) = own.parent().and_then(|parent| fs::read_dir(parent).ok()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == own || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        match name.split_once(".removing-").and_then(|(_, tail)| tail.split_once('-')) {
            Some((pid, nanos)) => {
                let since =
                    nanos.parse().map(|nanos| SystemTime::UNIX_EPOCH + Duration::from_nanos(nanos));
                let old = since.is_ok_and(|since| since.elapsed().is_ok_and(|age| age > STALE));
                if old || pid.parse().is_ok_and(|pid| !process::alive(pid)) {
                    let _ = fs::remove_dir_all(&path);
                }
            }
            None => {
                remove_stale(&path, process::read);
            }
        }
    }
}

/// Removes `dir` when no keeper runs for it by its pidfile, which `keeper` reads, no call holds
/// its locks and nothing in it changed for `STALE`. Under the directory's launch lock it renames
/// the directory to `<hash>.removing-<pid>-<nanos>` first, so a call that starts that browser
/// meanwhile finds its lock file gone once it gets the lock and makes a new directory, which the
/// removal never touches.
fn remove_stale(
    dir: &Path,
    keeper: impl FnOnce(&str) -> Result<Option<process::Record>>,
) -> Option<()> {
    let hash = dir.file_name()?.to_str()?;
    let name = format!("browser-{hash}");
    let path = dir.join("launch.lock");
    let launch = File::open(&path).ok()?;
    launch.try_lock().ok()?;
    if !current(&launch, &path) {
        return None;
    }
    // A pidfile kit cannot read names no keeper it could reach.
    let keeper = keeper(&name).unwrap_or(None);
    if keeper.as_ref().is_some_and(process::Record::leader_running) {
        return None;
    }
    if let Ok(using) = File::open(dir.join("use.lock")) {
        using.try_lock().ok()?;
    }
    if newest(dir)?.elapsed().ok()? < STALE {
        return None;
    }
    // While the lock still names this directory, no new keeper can have written the pidfile.
    if let Some(keeper) = keeper {
        let _ = process::forget(&name, keeper.pid);
    }
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos();
    let tomb = dir.with_file_name(format!("{hash}.removing-{}-{nanos}", std::process::id()));
    fs::rename(dir, &tomb).ok()?;
    // A launcher waiting on the lock need not wait for the deletion too.
    drop(launch);
    fs::remove_dir_all(&tomb).ok()
}

/// The newest modification time of `dir` and the entries directly in it.
fn newest(dir: &Path) -> Option<SystemTime> {
    let mut newest = fs::symlink_metadata(dir).ok()?.modified().ok()?;
    for entry in fs::read_dir(dir).ok()? {
        newest = newest.max(entry.ok()?.metadata().ok()?.modified().ok()?);
    }
    Some(newest)
}

/// Whether the open `lock` is still the file at `path`, which a sweep may have removed.
fn current(lock: &File, path: &Path) -> bool {
    match (lock.metadata(), fs::metadata(path)) {
        (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
        _ => false,
    }
}

/// The hidden `kit browser-keeper`, which a browser command starts in a process group of its
/// own: it runs Chromium in that group and ends it, removing its profile, once no call has
/// used it for `--idle` seconds or when Chromium exits by itself.
#[derive(clap::Args)]
pub struct KeeperArgs {
    #[arg(long)]
    name: String,
    #[arg(long)]
    idle: u64,
    /// Chromium's command line.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

pub fn keep(args: KeeperArgs) -> Result<()> {
    #[cfg(target_os = "macos")]
    watch_keeper();
    let shared = Shared::named(&args.name)?;
    let (program, rest) = args.command.split_first().context("no Chromium command")?;
    let mut command = std::process::Command::new(program);
    // A TMPDIR inside a job's directory would outlive that job in the shared Chromium.
    command.args(rest).stdin(Stdio::null()).env_remove("TMPDIR");
    // On Linux Chromium dies with its keeper, so a keeper killed outright leaves no browser
    // running; the next call removes the profile.
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let mut chromium = command.spawn().with_context(|| format!("starting {program}"))?;
    let idle = Duration::from_secs(args.idle);
    // The launch lock stays held until the keeper exits, so no call connects to a Chromium
    // that is shutting down or starts one whose profile the keeper would remove.
    let _launch = loop {
        thread::sleep(Duration::from_secs(1));
        if let Some(status) = chromium.try_wait()? {
            // Through a temporary file, so a starter never reads it empty.
            let temp = shared.dir.join("exited.tmp");
            if fs::write(&temp, status.to_string()).is_ok() {
                let _ = fs::rename(&temp, shared.exited());
            }
            let launch = shared.lock("launch")?;
            launch.lock()?;
            break launch;
        }
        if let Some(launch) = shared.idle(idle) {
            terminate(&mut chromium);
            // Nothing went wrong, so the log goes too. No call opens use.lock without the
            // launch lock, which the keeper holds; launch.lock itself stays, since a call may
            // hold it open already.
            let _ = fs::remove_file(shared.log());
            let _ = fs::remove_file(shared.dir.join("use.lock"));
            break launch;
        }
        // Chromium appends to its log, so emptying it keeps the log bounded on a machine that
        // never idles.
        if fs::metadata(shared.log()).is_ok_and(|log| log.len() > LOG_LIMIT) {
            let _ = File::options().write(true).open(shared.log()).and_then(|log| log.set_len(0));
        }
    };
    process::forget(&shared.name, i32::try_from(std::process::id())?)?;
    remove_profile(&shared.profile());
    Ok(())
}

/// On macOS nothing ends Chromium with a keeper that was killed outright, so the keeper first
/// forks a watchdog into its process group: once the keeper is gone, the watchdog kills the
/// group, Chromium and itself with it.
#[cfg(target_os = "macos")]
fn watch_keeper() {
    // SAFETY: getpid and getpgrp have no preconditions.
    let keeper = unsafe { libc::getpid() };
    // A keeper that does not lead its group would take other processes down with it.
    if unsafe { libc::getpgrp() } != keeper {
        return;
    }
    // SAFETY: the keeper has only its main thread yet, and the child calls only
    // async-signal-safe functions.
    if unsafe { libc::fork() } == 0 {
        loop {
            // SAFETY: as above.
            unsafe {
                libc::sleep(1);
                if libc::getppid() != keeper {
                    libc::kill(-keeper, libc::SIGKILL);
                    libc::_exit(0);
                }
            }
        }
    }
}

/// Sends Chromium SIGTERM and kills it when it has not exited in 5 seconds.
fn terminate(chromium: &mut Child) {
    // SAFETY: kill takes plain integers; Chromium is not reaped yet, so its pid is still its own.
    unsafe { libc::kill(chromium.id() as libc::pid_t, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Ok(None) = chromium.try_wait() {
        if Instant::now() >= deadline {
            let _ = chromium.kill();
            let _ = chromium.wait();
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The signals that stop kit, caught so that it disposes its browser contexts, or closes its
/// WebKit, first.
pub(crate) struct Signals(Vec<(Signal, i32)>);

impl Signals {
    pub(crate) fn catch() -> Signals {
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
    pub(crate) async fn next(&mut self) -> i32 {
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

    /// `work`'s output, or the exit code of a signal that came first; `work` is then dropped.
    pub(crate) async fn race<T>(&mut self, work: impl Future<Output = T>) -> Result<T, i32> {
        match select(pin!(work), pin!(self.next())).await {
            Either::Left((value, _)) => Ok(value),
            Either::Right((code, _)) => Err(code),
        }
    }
}

/// Sets the page's viewport, screen and device pixel ratio to the view's.
pub async fn resize(page: &Page, view: View) -> Result<()> {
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
    Ok(())
}

/// A page and the browser context that only it uses.
pub struct Tab {
    pub page: Page,
    context: BrowserContextId,
}

impl Tab {
    async fn emulate(&self, view: View, setup: &Setup) -> Result<()> {
        let page = &self.page;
        page.execute(SetFocusEmulationEnabledParams::new(true)).await?;
        resize(page, view).await?;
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
            let set = page.execute(SetTimezoneOverrideParams::new(zone.name.clone())).await;
            // The tz database knew the name, Chromium's ICU did not.
            match set {
                Err(error) if error.to_string().contains("Invalid timezone") => {
                    let (from, name) = (zone.from, &zone.name);
                    return Err(usage(format!("{from}: {name}: Chromium does not know it")));
                }
                set => set?,
            };
        }
        for script in crate::page::scripts(setup, Engine::Chromium) {
            page.execute(AddScriptToEvaluateOnNewDocumentParams::new(script)).await?;
        }
        Ok(())
    }

    pub async fn close(self, browser: &Browser) {
        briefly(self.page.close()).await;
        browser.dispose(self.context).await;
    }
}

/// Cleanup that waits 5 seconds at most, so a browser that stopped answering does not hold up
/// the error or the result.
async fn briefly(cleanup: impl Future) {
    let _ = tokio::time::timeout(Duration::from_secs(5), cleanup).await;
}

/// The proxy as Chromium's `--proxy-server` and WebKit's `--proxy` take it, without the user
/// name and password, which `engine` cannot log in with. Neither knows `socks5h`, which becomes
/// `socks5`, through which Chromium resolves names on the proxy anyway. Only WebKit on Linux
/// (GIO) knows `socks4a`; elsewhere `socks4a` becomes `socks4`.
pub(crate) fn proxy_server(value: &str, variable: &str, engine: Engine) -> Result<String> {
    let proxy = tools::proxy_url(value)
        .ok_or_else(|| usage(format!("{variable} is not a proxy URL kit can parse")))?;
    if proxy.login {
        let name = match engine {
            Engine::Chromium => "Chromium",
            Engine::Webkit => "WebKit",
        };
        eprintln!("kit: {name} cannot log in to the proxy, so its password is left out");
    }
    let gio = engine == Engine::Webkit && !tools::MAC;
    let scheme = match proxy.scheme.as_str() {
        "socks5h" => "socks5",
        "socks4a" if !gio => "socks4",
        other => other,
    };
    Ok(format!("{scheme}://{}", proxy.host))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A shared browser's directory whose launch.lock and the directory itself were last
    /// changed `age` ago.
    fn browser_dir(base: &Path, hash: &str, age: Duration) -> PathBuf {
        let dir = base.join(hash);
        fs::create_dir_all(&dir).unwrap();
        let when = SystemTime::now() - age;
        File::create(dir.join("launch.lock")).unwrap().set_modified(when).unwrap();
        File::open(&dir).unwrap().set_modified(when).unwrap();
        dir
    }

    #[test]
    fn remove_stale_removes_only_unused_directories() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let base = std::env::temp_dir().join(format!("kit-browser-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let _cleanup = Cleanup(base.clone());
        let old = STALE + Duration::from_secs(3600);
        let none = |_: &str| Ok(None);

        let stale = browser_dir(&base, "stale", old);
        assert!(remove_stale(&stale, none).is_some());
        assert!(!stale.exists());
        assert!(fs::read_dir(&base).unwrap().next().is_none(), "no tombstone stays");

        let locked = browser_dir(&base, "locked", old);
        let held = File::open(locked.join("launch.lock")).unwrap();
        held.lock().unwrap();
        assert!(remove_stale(&locked, none).is_none());
        assert!(locked.exists());
        drop(held);

        let kept = browser_dir(&base, "keeper", old);
        let me = i32::try_from(std::process::id()).unwrap();
        let live = |name: &str| {
            assert_eq!(name, "browser-keeper");
            Ok(Some(process::Record {
                pid: me,
                pgid: me,
                started: 0,
                command: vec![],
                cwd: PathBuf::new(),
                log: PathBuf::new(),
                url: None,
                ready: false,
            }))
        };
        assert!(remove_stale(&kept, live).is_none());
        assert!(kept.exists());

        let fresh = browser_dir(&base, "fresh", Duration::from_secs(3600));
        assert!(remove_stale(&fresh, none).is_none());
        assert!(fresh.exists());
    }
}
