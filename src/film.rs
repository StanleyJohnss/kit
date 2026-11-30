//! `kit film`: video from an HTML scene that draws every frame as a pure function of time, the
//! pipeline the Sundial, polyshop, ratecard and folio renderers each wrote for themselves.
//! The scene sets `window.renderFrame(t)` and `window.assetsReady` and draws into `#stage`;
//! `film.json` next to it sets the size, the length and the frame rate and reaches the scene
//! as `window.FILM`.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::{Child, Command as Process, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, Viewport,
};
use futures::future::Either;
use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::{Notify, mpsc};

use crate::Ctx;
use crate::browser::{self, Browser, View};
use crate::img::{self, SheetArgs};
use crate::output::{FileResult, missing, print_files, print_json, short, size, usage};
use crate::page::{self, Clip, Load, Page, Setup, Stop, evaluate};
use crate::project::{self, default_out};
use crate::shot::enclosing;
use crate::soundtrack::{Mix, MusicArgs, Temp};
use crate::{doctor, process, slot, soundtrack, tools};

mod frames;
mod music;
pub(crate) mod video;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Render the scene to an H.264 MP4 with its soundtrack.
    Render(RenderArgs),
    /// Save frames at chosen times as PNG, optionally on one labelled sheet.
    Stills(StillsArgs),
    /// Check that the scene draws each chosen frame the same after drawing other frames.
    Check(CheckArgs),
    /// Save frames of an MP4 at chosen times as PNG, cropped, zoomed or on one sheet.
    Look(video::LookArgs),
    /// Report an MP4's streams, loudness, black and frozen spans and freshness.
    Probe(video::ProbeArgs),
    /// Check a video for single-frame glitches, or compare two renders frame by frame via PSNR.
    Verify(video::VerifyArgs),
    /// Encode an MP4 for a site at a fixed size, with AAC 128k and an optional JPEG poster.
    Web(video::WebArgs),
    /// Mix the soundtrack alone to an M4A, or measure its loudness.
    Sound(SoundArgs),
    /// Measure a track's tempo, its drop and the drums' offset from it, for film.json's music.
    Music(music::Args),
}

#[derive(clap::Args)]
pub struct SceneArgs {
    /// The film's directory with scene.html and film.json, a scene's HTML file, or the http://
    /// or https:// URL of a page that draws frames, such as a dev server's route.
    film: PathBuf,
    /// A JavaScript expression that draws the frame at `t` seconds, and may give a promise
    /// [default: window.renderFrame(t)].
    #[arg(long, value_name = "EXPR")]
    seek: Option<String>,
    /// The CSS selector of the element each frame captures.
    #[arg(long, value_name = "CSS", default_value = "#stage")]
    stage: String,
    /// A JavaScript expression that gives the film's length in seconds once the page has loaded,
    /// instead of film.json's or --param's duration. kit waits until it gives a number over 0.
    #[arg(long, value_name = "EXPR")]
    duration: Option<String>,
    /// The device pixel ratio frames are drawn at [default: film.json's scale, else 1]. render
    /// scales the video back to the film's size.
    #[arg(long)]
    scale: Option<f64>,
    /// Set FILM.KEY, a dotted path, to VALUE: JSON when it parses as JSON, else text.
    #[arg(long = "param", value_name = "KEY=VALUE", value_parser = param)]
    params: Vec<(String, Value)>,
    /// Set FILM.captions to false.
    #[arg(long)]
    no_captions: bool,
    /// Seconds to wait for each slot (render's video slot, a browser slot) and for the scene to
    /// load.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(clap::Args)]
pub struct RenderArgs {
    #[command(flatten)]
    scene: SceneArgs,
    /// The MP4 file [default: kit's output directory, film/NAME.mp4].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Frames per second, also set as FILM.fps [default: film.json's fps, else 30].
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=240))]
    fps: Option<u32>,
    /// x264 quality from 0 to 51, lower is better.
    #[arg(long, default_value_t = 18, value_parser = clap::value_parser!(u8).range(0..=51))]
    crf: u8,
    /// Tabs drawing frames side by side, each taking a browser slot, at most the machine's
    /// slots. The scene must draw a frame the same whatever it drew before: see `film check`.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u16).range(1..=32))]
    jobs: u16,
    /// Render twice and compare every frame via PSNR (exit 1 on any frame under 45 dB).
    #[arg(long)]
    verify: bool,
    #[command(flatten)]
    music: MusicArgs,
}

#[derive(clap::Args)]
pub struct SoundArgs {
    #[command(flatten)]
    scene: SceneArgs,
    #[command(flatten)]
    music: MusicArgs,
    /// The M4A file [default: kit's output directory, film/NAME.m4a].
    #[arg(long, conflicts_with = "measure")]
    out: Option<PathBuf>,
    /// Print the finished soundtrack's loudness, true peak and range instead of saving it.
    #[arg(long)]
    measure: bool,
}

#[derive(clap::Args)]
pub struct StillsArgs {
    #[command(flatten)]
    scene: SceneArgs,
    /// Times in seconds, comma-separated.
    #[arg(
        long,
        value_delimiter = ',',
        required_unless_present = "every",
        conflicts_with = "every"
    )]
    at: Vec<f64>,
    /// A still every this many seconds, from 0 to the end of the film.
    #[arg(long, value_name = "SECONDS")]
    every: Option<f64>,
    /// Also lay the stills out on one sheet, each under its time.
    #[arg(long)]
    sheet: bool,
    /// The directory for the stills [default: kit's output directory, film/NAME].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct CheckArgs {
    #[command(flatten)]
    scene: SceneArgs,
    /// Times in seconds, comma-separated: the frame at each is drawn, then other frames, then
    /// it again, and the two drawings must match.
    #[arg(long, value_delimiter = ',', required = true)]
    pure: Vec<f64>,
    /// The directory for both drawings of a frame that changed [default: kit's output
    /// directory, film/NAME].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// The most stills one call takes.
const MAX_STILLS: usize = 200;

/// Shows the frames rendered so far after every this many.
const PROGRESS: usize = 300;

/// Chromium switches on top of `kit shot`'s. The first lets scenes read sibling files with XHR
/// and fetch; the second disables glyph hinting for consistent text rendering; the last three keep
/// Chromium's compositor from drawing a frame while tiles or images are still rasterizing
/// (`browser::Shared` hashes these switches, so `film` gets its own shared Chromium without
/// affecting `shot`, `probe`, `site` or `render`).
pub(crate) const SWITCHES: [&str; 5] = [
    "allow-file-access-from-files",
    "font-render-hinting=none",
    "run-all-compositor-stages-before-draw",
    "disable-new-content-rendering-timeout",
    "disable-checker-imaging",
];

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Render(args) => render(ctx, args),
        Command::Stills(args) => stills(ctx, args),
        Command::Check(args) => check(ctx, args),
        Command::Look(args) => video::look(ctx, args),
        Command::Probe(args) => video::probe(ctx, args),
        Command::Verify(args) => video::verify(ctx, args),
        Command::Web(args) => video::web(ctx, args),
        Command::Sound(args) => sound(ctx, args),
        Command::Music(args) => music::measure(ctx, args),
    }
}

/// A scene and its `window.FILM`, with the flags applied.
#[derive(Clone)]
struct Scene {
    name: String,
    /// Where the soundtrack looks for music and sfx.json: the film's directory, or for a URL
    /// the current directory.
    dir: PathBuf,
    url: String,
    film: Map<String, Value>,
    /// The film's size, 0 until the first tab measures the stage when `measure_size` is set.
    width: u32,
    height: u32,
    /// The film's length, 0 until the first tab reads it with `duration_expr` when
    /// `measure_duration` is set.
    duration: f64,
    measure_size: bool,
    measure_duration: bool,
    /// `--duration`, which every tab waits for, even once the length is known.
    duration_expr: Option<String>,
    seek: Option<String>,
    stage: String,
    /// A URL, whose page may build its stage after it loads: kit waits for it. A file scene's
    /// stage and `renderFrame` are there once its assets are.
    poll: bool,
    scale: f64,
    timeout: Duration,
}

/// The view a scene whose size comes from its stage loads in first.
const MEASURE_VIEW: (u32, u32) = (1920, 1080);

/// A URL film's name: the words of its path, else of its host, and a hash of the query when it
/// has one, and of the fragment, so that `?id=1` and `?id=2` get files of their own.
fn url_name(url: &url::Url) -> String {
    let mut name = project::words(url.path());
    if name.is_empty() {
        name = project::words(url.host_str().unwrap_or(""));
    }
    if name.is_empty() {
        name = "film".to_owned();
    }
    // A hash router keeps the route in the fragment: `#/render/a` and `#/render/b` differ.
    let (query, fragment) = (url.query().unwrap_or(""), url.fragment().unwrap_or(""));
    let hashed = match (query, fragment) {
        ("", "") => return name,
        (query, "") => query.to_owned(),
        (query, fragment) => format!("{query}#{fragment}"),
    };
    format!("{name}-{:08x}", crate::dev::fnv1a(hashed.as_bytes()) as u32)
}

impl Scene {
    fn load(args: &SceneArgs, fps: Option<u32>) -> Result<Scene> {
        let remote = video::remote(&args.film);
        let poll = remote.is_some();
        let (name, dir, url, mut film) = match remote {
            Some(url) => {
                let dir = std::env::current_dir().context("reading the current directory")?;
                (url_name(&url), dir, url.into(), Map::new())
            }
            None => Scene::file(&args.film)?,
        };
        if args.no_captions {
            film.insert("captions".into(), Value::Bool(false));
        }
        for (key, value) in &args.params {
            set(&mut film, key, value.clone())?;
        }
        if let Some(fps) = fps {
            film.insert("fps".into(), fps.into());
        }
        let number = |key: &str| film.get(key).and_then(Value::as_f64);
        let (width, height, measure_size) = match (number("width"), number("height")) {
            (Some(width), Some(height)) => {
                let (width, height) = film_size(width, height)?;
                (width, height, false)
            }
            (None, None) => (0, 0, true),
            _ => {
                return Err(usage(
                    "set both the film's width and height, or neither to take the stage's size",
                ));
            }
        };
        let duration = match (&args.duration, number("duration")) {
            (Some(_), _) => 0.0,
            (None, Some(duration)) => film_duration(duration)?,
            (None, None) => {
                return Err(usage(format!(
                    "{name}: film.json or --param must set the duration, or --duration read it \
                     from the page"
                )));
            }
        };
        let scale = args.scale.or(number("scale")).unwrap_or(1.0);
        browser::check_dpr(Some(scale))?;
        Ok(Scene {
            name,
            dir,
            url,
            film,
            width,
            height,
            duration,
            measure_size,
            measure_duration: args.duration.is_some(),
            duration_expr: args.duration.clone(),
            seek: args.seek.clone(),
            stage: args.stage.clone(),
            poll,
            scale,
            timeout: Duration::from_secs(args.timeout),
        })
    }

    /// The name, directory, file:// URL and film.json of a scene on disk.
    fn file(path: &Path) -> Result<(String, PathBuf, String, Map<String, Value>)> {
        let (html, dir) = if path.is_dir() {
            (path.join("scene.html"), path.to_path_buf())
        } else {
            let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
            (path.to_path_buf(), dir.unwrap_or(Path::new(".")).to_path_buf())
        };
        if !html.is_file() {
            return Err(usage(format!("{}: no such scene", html.display())));
        }
        let dir = dir.canonicalize().with_context(|| format!("reading {}", dir.display()))?;
        let json = dir.join("film.json");
        let film = match fs::read_to_string(&json) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(Value::Object(film)) => film,
                Ok(_) => return Err(usage(format!("{}: not a JSON object", json.display()))),
                Err(error) => return Err(usage(format!("{}: {error}", json.display()))),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(error) => return Err(error).with_context(|| format!("reading {}", json.display())),
        };
        let url = url::Url::from_file_path(dir.join(html.file_name().unwrap_or_default()))
            .map_err(|()| anyhow!("{}: cannot open it as a file:// URL", html.display()))?;
        // A film's directory names it. A scene file of another name adds its stem, so that the
        // scenes in one directory get files of their own and `a/index.html` and `b/index.html`
        // do not share one.
        let dir_name = dir.file_name().unwrap_or("film".as_ref()).to_string_lossy();
        let name = match (html.file_name(), html.file_stem()) {
            (Some(file), Some(stem)) if file != "scene.html" => {
                format!("{dir_name}-{}", stem.to_string_lossy())
            }
            _ => dir_name.into_owned(),
        };
        Ok((name, dir, url.into(), film))
    }

    /// The frame rate, which only `render` uses, so that stills of a 29.97 fps film work.
    fn fps(&self) -> Result<u32> {
        match self.film.get("fps").and_then(Value::as_f64) {
            None => Ok(30),
            Some(fps) => whole(fps).filter(|&fps| fps <= 240).ok_or_else(|| {
                usage("the film's fps must be a whole number from 1 to 240".to_owned())
            }),
        }
    }

    /// Opens the scene, waits for it to be ready and runs `work` with the page, the scene with
    /// its measured size and length, and the stage's box. The browser and its slot are kit's
    /// for the whole run.
    fn open<T>(
        &self,
        work: impl AsyncFn(&Page, &Scene, Clip) -> Result<T, Stop>,
    ) -> Result<Visit<T>> {
        self.open_tabs(1, async |_, _, page, scene, stage| work(page, scene, stage).await)
    }

    /// `open` with `jobs` browser slots, at most the machine's, for `work` to open that many
    /// tabs of the scene in all with `visit`. `work` also gets the browser and the tab count.
    fn open_tabs<T>(
        &self,
        jobs: usize,
        work: impl AsyncFn(&Browser, usize, &Page, &Scene, Clip) -> Result<T, Stop>,
    ) -> Result<Visit<T>> {
        let chromium = tools::chromium().map_err(missing)?;
        let (jobs, _slots) = slot::browsers(jobs, self.timeout)?;
        browser::run(&chromium.path, self.timeout, &SWITCHES, async |browser| {
            let visit = self.visit(browser, async |page, scene, stage| {
                work(browser, jobs, page, scene, stage).await
            });
            let visit = visit.await?;
            let mut warnings = visit.warnings;
            warnings.extend(visit.errors);
            Ok(Visit { value: visit.value, warnings })
        })?
    }

    /// Opens the scene in a new tab, waits for it to be ready and runs `work` there. A scene
    /// whose size comes from its stage loads at 1920x1080, then the view takes the stage's size
    /// and the stage must keep it; `--duration` is read in every tab.
    async fn visit<T>(
        &self,
        browser: &Browser,
        work: impl AsyncFn(&Page, &Scene, Clip) -> Result<T, Stop>,
    ) -> Result<page::Visit<T>> {
        let film = serde_json::to_string(&self.film)?;
        let load = Load {
            url: self.url.clone(),
            wait_for: None,
            wait_js: None,
            settle: page::Settle::Pause(Duration::ZERO),
            timeout: self.timeout,
            setup: Setup {
                scripts: vec![
                    // Keep the native rAF before scene scripts run, in case a scene stubs
                    // window.requestAnimationFrame for deterministic playback.
                    "Object.defineProperty(window, '__kitRaf', { value: window.requestAnimationFrame.bind(window) });"
                        .to_owned(),
                    format!("window.FILM = {film};"),
                ],
                ..Setup::default()
            },
        };
        let (width, height) = match self.measure_size {
            true => MEASURE_VIEW,
            false => (self.width, self.height),
        };
        let view = View::new(width, height, Some(self.scale), false, false);
        let ready = self.ready();
        page::visit(browser, &load, view, async |page| {
            let (mut stage, duration): ([f64; 4], Option<f64>) =
                evaluate(page, ready.clone()).await?;
            let mut scene = self.clone();
            if self.measure_duration {
                let duration = duration.ok_or_else(|| usage("--duration gave no number"));
                scene.duration = duration.and_then(film_duration).map_err(Stop::Failed)?;
                scene.measure_duration = false;
            }
            if self.measure_size {
                let (width, height) = film_size(stage[2], stage[3]).map_err(Stop::Failed)?;
                page.resize(View { width, height, ..view }).await?;
                page.bound(Instant::now() + self.timeout, self.timeout);
                let (again, _): ([f64; 4], Option<f64>) = evaluate(page, ready.clone()).await?;
                if again[2..] != stage[2..] {
                    return Err(Stop::Failed(usage(format!(
                        "{} covers {width}x{height} in a {}x{} view and {}x{} in a \
                         {width}x{height} one: set the film's size with --param width= and \
                         height=",
                        self.stage, view.width, view.height, again[2], again[3]
                    ))));
                }
                // The capture takes the stage's box, so it must lie inside the view.
                let shown = enclosing(again[0], again[1], again[2], again[3]);
                if shown.x < 0.0
                    || shown.y < 0.0
                    || shown.x + shown.width > f64::from(width)
                    || shown.y + shown.height > f64::from(height)
                {
                    return Err(Stop::Failed(usage(format!(
                        "{} sits at {},{} in a {width}x{height} view of its own size, so part \
                         of it is outside: it must start at the view's top left corner",
                        self.stage, shown.x, shown.y
                    ))));
                }
                (scene.width, scene.height, scene.measure_size) = (width, height, false);
                stage = again;
            }
            let [x, y, width, height] = stage;
            work(page, &scene, enclosing(x, y, width, height)).await
        })
        .await
    }

    /// The script that waits up to the timeout for the scene's assets, the stage with a size,
    /// `window.renderFrame` without `--seek` and `--duration`'s finite number over 0, and gives
    /// the stage's box and that number. Only a URL's page is asked again until all are there.
    /// The timeout ends before the CDP request's, so the error is kit's. Marks the document,
    /// which a reload replaces with one that lacks the mark: see `DRAWN`.
    fn ready(&self) -> String {
        let duration = match &self.duration_expr {
            Some(expr) => format!("async () => ({expr}\n)"),
            None => "null".to_owned(),
        };
        let kit = serde_json::json!({
            "ms": self.timeout.as_millis() as u64,
            "stage": self.stage,
            "renderFrame": self.seek.is_none(),
            "poll": self.poll,
        });
        format!("({READY})({duration}, {kit})")
    }
}

/// `value` as a whole number of at least 1.
fn whole(value: f64) -> Option<u32> {
    (value.fract() == 0.0 && value >= 1.0).then_some(value as u32)
}

/// The film's size from film.json, `--param` or the stage's box.
fn film_size(width: f64, height: f64) -> Result<(u32, u32)> {
    let (Some(width), Some(height)) = (whole(width), whole(height)) else {
        return Err(usage(format!(
            "a {width}x{height} film: the width and height must be whole numbers of pixels"
        )));
    };
    browser::check_sizes(&[width], height)?;
    Ok((width, height))
}

/// The film's length from film.json, `--param` or `--duration`.
fn film_duration(duration: f64) -> Result<f64> {
    if !(duration > 0.0 && duration <= 3600.0) {
        return Err(usage("the film's duration must be over 0 and up to 3600 seconds"));
    }
    Ok(duration)
}

struct Visit<T> {
    value: T,
    warnings: Vec<String>,
}

/// `Scene::ready`'s function, called with `--duration`'s expression as a function made outside
/// kit's own, so it sees the page's globals alone, and kit's settings as one JSON object.
const READY: &str = "async (duration, kit) => {
  const deadline = Date.now() + kit.ms;
  const bounded = (promise, what) => {
    let timer;
    const late = new Promise((_, fail) => {
      timer = setTimeout(() => fail(new Error(`${what} did not settle in ${kit.ms / 1000} s`)),
        Math.max(0, deadline - Date.now()));
    });
    return Promise.race([promise, late]).finally(() => clearTimeout(timer));
  };
  for (;;) {
    // A route may set assetsReady after it loads: each pass awaits the one there is now.
    await bounded(window.assetsReady, 'window.assetsReady');
    let missing = null, seconds = null;
    const stage = document.querySelector(kit.stage);
    const box = stage && stage.getBoundingClientRect();
    if (!stage) missing = `the page has no ${kit.stage}`;
    else if (!box.width || !box.height) missing = `${kit.stage} has no size`;
    else if (kit.renderFrame && typeof window.renderFrame !== 'function') missing = 'the scene has no window.renderFrame';
    else if (duration) {
      try { seconds = await bounded(duration(), '--duration'); } catch (error) { missing = `--duration failed: ${error}`; }
      if (!missing && !(Number.isFinite(seconds) && seconds > 0)) missing = `--duration gave ${seconds}`;
    }
    if (!missing) {
      window.__kitReady = true;
      return [[box.x + scrollX, box.y + scrollY, box.width, box.height], seconds];
    }
    if (!kit.poll || Date.now() >= deadline) throw new Error(missing);
    await new Promise((done) => setTimeout(done, 50));
  }
}";

/// Whether the tab still shows the document READY marked. Asked after a capture: a document
/// only gives way to a newer one, so a marked document now means the frame was drawn on it.
const DRAWN: &str = "window.__kitReady === true";

/// The scene's sound effects.
const CUES: &str = "window.CUES ?? null";

/// `KEY=VALUE` with the value read as JSON when it parses, else as text.
fn param(text: &str) -> Result<(String, Value), String> {
    let (key, value) = text.split_once('=').ok_or("expected KEY=VALUE")?;
    if key.split('.').any(str::is_empty) {
        return Err(format!("{key}: not a dotted path of names"));
    }
    let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.to_owned()));
    Ok((key.to_owned(), value))
}

/// Sets the dotted path `key` in `film`, making the objects on the way.
fn set(film: &mut Map<String, Value>, key: &str, value: Value) -> Result<()> {
    let (parents, last) =
        key.rsplit_once('.').map_or((None, key), |(head, last)| (Some(head), last));
    let mut object = film;
    for name in parents.into_iter().flat_map(|head| head.split('.')) {
        let entry = object.entry(name).or_insert_with(|| Value::Object(Map::new()));
        object = entry
            .as_object_mut()
            .ok_or_else(|| usage(format!("--param {key}: FILM.{name} is not an object")))?;
    }
    object.insert(last.to_owned(), value);
    Ok(())
}

/// Draws the frame at `t` seconds with `--seek`, waits for fonts and images (including inside
/// same-origin iframes) to load and decode, waits two animation frames so Blink commits and the
/// compositor rasterizes all layers, and captures the stage. The seek is a function made outside
/// kit's, so it sees `t` and the page's globals.
async fn frame(
    page: &Page,
    scene: &Scene,
    stage: &Clip,
    t: f64,
    format: CaptureScreenshotFormat,
) -> Result<Vec<u8>, Stop> {
    let seek = scene.seek.as_deref().unwrap_or("window.renderFrame(t)");
    let draw = format!(
        "(async (seek) => {{
  await seek({t});
  const docs = [];
  const seen = new Set();
  const collect = (doc, ox, oy, visible) => {{
    if (!doc || seen.has(doc)) return;
    seen.add(doc);
    docs.push({{ doc, ox, oy, visible }});
    for (const el of doc.querySelectorAll('iframe, frame')) {{
      try {{
        if (!el.contentDocument) continue;
        const shown = visible && el.getClientRects().length > 0;
        const r = el.getBoundingClientRect();
        collect(el.contentDocument, ox + r.left, oy + r.top, shown);
      }} catch {{}}
    }}
  }};
  collect(document, 0, 0, true);
  const hasSource = (img) => Boolean(
    img.currentSrc ||
    img.getAttribute('src') ||
    img.getAttribute('srcset') ||
    img.closest('picture')?.querySelector('source[srcset]')
  );
  const inView = (img, ox, oy, visible) => {{
    if (!visible || img.getClientRects().length === 0) return false;
    const r = img.getBoundingClientRect();
    return r.bottom + oy >= 0 && r.right + ox >= 0
      && r.top + oy < window.innerHeight && r.left + ox < window.innerWidth;
  }};
  await Promise.all(docs.flatMap(({{ doc, ox, oy, visible }}) => [
    doc.fonts ? doc.fonts.ready.catch(() => {{}}) : Promise.resolve(),
    ...[...doc.images].map(async (image) => {{
      if (!image.complete && hasSource(image) && (image.loading !== 'lazy' || inView(image, ox, oy, visible))) {{
        await new Promise((done) => {{
          image.addEventListener('load', done, {{ once: true }});
          image.addEventListener('error', done, {{ once: true }});
        }});
      }}
      if (image.naturalWidth > 0 && typeof image.decode === 'function') {{
        await image.decode().catch(() => {{}});
      }}
    }}),
  ]));
  const raf = window.__kitRaf || window.requestAnimationFrame.bind(window);
  await new Promise((done) => raf(() => raf(done)));
  return true;
}})(async (t) => ({seek}\n))"
    );
    let _: bool = evaluate(page, draw).await?;
    let quality = (format == CaptureScreenshotFormat::Jpeg).then_some(95);
    let params = CaptureScreenshotParams {
        format: Some(format),
        quality,
        clip: Some(Viewport::from(*stage)),
        ..Default::default()
    };
    let data = page.cdp()?.execute(params).await?.result.data;
    base64::engine::general_purpose::STANDARD
        .decode(AsRef::<str>::as_ref(&data))
        .map_err(|error| Stop::Failed(anyhow!("decoding the frame: {error}")))
}

fn ffmpeg() -> Result<PathBuf> {
    tools::on_path("ffmpeg")
        .ok_or_else(|| missing(format!("no ffmpeg: {}", doctor::install_hint("ffmpeg"))))
}

fn render(ctx: &Ctx, args: RenderArgs) -> Result<()> {
    let ffmpeg = ffmpeg()?;
    let scene = Scene::load(&args.scene, args.fps)?;
    let fps = scene.fps()?;
    // The browser's handlers stay installed after its run and chain to these, so a signal
    // while the encoder finishes and the soundtrack goes in still stops kit.
    let _signals = process::Signals::catch();
    let out = match args.out {
        Some(out) if out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("mp4")) => out,
        Some(out) => {
            return Err(usage(format!("--out {}: kit film render writes .mp4", out.display())));
        }
        None => default_out(ctx.project.as_ref(), "film")?.join(format!("{}.mp4", scene.name)),
    };
    let out = img::shown(&out)?;
    let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // A size or length the page gives is measured in one tab first, so that the checks below
    // run before the render takes its slots and it opens no more tabs than the film has frames.
    let scene = match scene.measure_size || scene.measure_duration {
        true => scene.open(async |_, scene, _| Ok(scene.clone()))?.value,
        false => scene,
    };
    // yuv420p keeps colour for 2×2 pixel blocks, so x264 refuses odd sides.
    if scene.width % 2 == 1 || scene.height % 2 == 1 {
        return Err(usage(format!(
            "a {}x{} film: an H.264 video needs an even width and height",
            scene.width, scene.height
        )));
    }
    let mix = Mix::new(&scene.film, &scene.dir, &args.music, scene.duration)?;
    // The video slot before the browser's, after the measuring tab, and held until the
    // soundtrack and PSNR checks finish: ffmpeg encodes on after the last frame. The wait is
    // web's and probe's at least.
    let (threads, video_slot) = slot::video(scene.timeout.max(video::VIDEO_WAIT))?;
    let total = (scene.duration * f64::from(fps)).round().max(1.0) as usize;
    let jobs = usize::from(args.jobs).min(total);
    let visit = scene.open_tabs(jobs, async |browser, jobs, page, _, stage| {
        // The video and the size kit reports are the film's, so the frames must be its size.
        if (stage.width, stage.height) != (f64::from(scene.width), f64::from(scene.height)) {
            return Err(Stop::Failed(usage(format!(
                "{} covers {}x{} pixels, the film is {}x{}: it must sit on whole pixels \
                 and have the film's size",
                scene.stage, stage.width, stage.height, scene.width, scene.height
            ))));
        }
        // The soundtrack first, so a bad cue, effect or music file fails before the frames.
        let cues: Value = evaluate(page, CUES.into()).await?;
        let mut mix = mix.clone();
        mix.add_cues(&ffmpeg, cues).await?;
        let audio = if mix.is_empty() {
            None
        } else {
            let audio = Temp::new(dir)?;
            let _guard = video::InterruptGuard::new(&audio.0);
            mix.write(&ffmpeg, &audio.0).await?;
            Some(audio)
        };
        let _audio_guard = audio.as_ref().map(|a| video::InterruptGuard::new(&a.0));
        let mut encoder = Encoder::start(&ffmpeg, &scene, fps, args.crf, threads, &out)?;
        let tabs = Tabs { scene: &scene, browser, jobs, total, fps, dir };
        let warnings = tabs.draw(page, &stage, &mut encoder).await?;
        encoder.end_input();
        Ok((encoder, audio, warnings))
    })?;
    let (encoder, audio, tab_warnings) = visit.value;
    let first = Temp::new(dir)?;
    let first_guard = video::InterruptGuard::new(&first.0);
    match audio {
        None => {
            encoder.finish(&first.0)?;
        }
        Some(audio) => {
            // The video goes to one temporary file, the video with the soundtrack to `first`.
            let _audio_guard = video::InterruptGuard::new(&audio.0);
            let video = Temp::new(dir)?;
            let _video_guard = video::InterruptGuard::new(&video.0);
            encoder.finish(&video.0)?;
            soundtrack::mux(&ffmpeg, &video.0, &audio.0, &first.0)?;
            if process::interrupted() != 0 {
                bail!("interrupted");
            }
        }
    }
    let mut warnings = mix.warnings;
    warnings.extend(visit.warnings);
    warnings.extend(tab_warnings);
    let mut problems = Vec::new();
    // Automatic fast single-file PSNR check for unpainted-layer / single-frame glitches.
    let single = video::verify_single(&ffmpeg, &first.0, total, f64::from(fps), threads)?;
    if let Some(problem) = single.problem() {
        warnings.push(problem.clone());
        problems.push(problem);
    }
    // With `--verify`, render a second take in fresh tabs and compare frame by frame via PSNR.
    if args.verify {
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let verify_visit = scene.open_tabs(jobs, async |browser, jobs, page, _, stage| {
            if (stage.width, stage.height) != (f64::from(scene.width), f64::from(scene.height)) {
                return Err(Stop::Failed(usage(format!(
                    "{} covers {}x{} pixels, the film is {}x{}: it must sit on whole pixels \
                     and have the film's size",
                    scene.stage, stage.width, stage.height, scene.width, scene.height
                ))));
            }
            let mut encoder = Encoder::start(&ffmpeg, &scene, fps, args.crf, threads, &out)?;
            let tabs = Tabs { scene: &scene, browser, jobs, total, fps, dir };
            let warnings = tabs.draw(page, &stage, &mut encoder).await?;
            encoder.end_input();
            Ok((encoder, warnings))
        })?;
        let (encoder2, tab_warnings2) = verify_visit.value;
        let second = Temp::new(dir)?;
        let second_guard = video::InterruptGuard::new(&second.0);
        encoder2.finish(&second.0)?;
        warnings.extend(verify_visit.warnings);
        warnings.extend(tab_warnings2);
        let pair = video::verify_pair(
            &ffmpeg,
            &first.0,
            &second.0,
            total,
            total,
            f64::from(fps),
            threads,
        )?;
        drop(second_guard);
        drop(second);
        match pair.verdict() {
            Ok(note) => {
                if problems.is_empty() {
                    warnings.push(note);
                } else {
                    warnings.push(note.replacen("verified", "takes match", 1));
                }
            }
            Err(problem) => {
                warnings.push(problem.clone());
                problems.push(problem);
            }
        }
    }
    drop(video_slot);
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    // Commit the finished MP4 even when a check found glitches so it can be inspected with `look`.
    let bytes = first.keep(&out)?;
    drop(first_guard);
    let (width, height) = (scene.width, scene.height);
    // Every tab reports the same broken asset or page error.
    let mut seen = HashSet::new();
    warnings.retain(|warning| seen.insert(warning.clone()));
    let file = FileResult { path: out, width, height, bytes, warnings, timings: None };
    print_files(ctx.json, &[file])?;
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    Ok(())
}

/// Frames tab 0 may draw ahead of the encoder before backpressure pauses it.
const AHEAD: usize = 16;

/// Contiguous frame range `[start, end)` assigned to `worker` of `jobs` workers for `total` frames.
fn slice_range(total: usize, jobs: usize, worker: usize) -> std::ops::Range<usize> {
    let start = worker * total / jobs;
    let end = (worker + 1) * total / jobs;
    start..end
}

/// Creates an immediately-unlinked `0o600` read/write spool file in `dir`, so non-leading tabs
/// buffer contiguous frame slices off the heap and leave zero files behind even on `SIGKILL`.
fn spool_file(dir: &Path) -> Result<File> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for _ in 0..100 {
        let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".kit-spool-{}-{attempt}.tmp", std::process::id()));
        match OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => {
                let _ = fs::remove_file(&path);
                return Ok(file);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("creating {}", path.display()));
            }
        }
    }
    bail!("{}: no free name for a temporary spool file", dir.display())
}

/// The film's frames drawn in `jobs` tabs of the scene at once, each tab owning a contiguous range
/// of frames so per-tab composited layer rasters never alternate between neighbouring frames.
struct Tabs<'a> {
    scene: &'a Scene,
    browser: &'a Browser,
    jobs: usize,
    total: usize,
    fps: u32,
    dir: &'a Path,
}

impl Tabs<'_> {
    /// Draws every frame in `page` and `jobs - 1` more tabs and writes them to `encoder` in
    /// order. Gives the warnings and page errors of the other tabs.
    async fn draw(
        &self,
        page: &Page,
        stage: &Clip,
        encoder: &mut Encoder,
    ) -> Result<Vec<String>, Stop> {
        let (total, jobs, fps, started) =
            (self.total, self.jobs, f64::from(self.fps), Instant::now());
        let completed = Cell::new(0usize);
        let note_progress = || {
            let done = completed.get() + 1;
            completed.set(done);
            if done.is_multiple_of(PROGRESS) {
                let seconds = started.elapsed().as_secs();
                eprintln!("kit: frame {done}/{total}, {seconds}s");
            }
        };
        // The first error, after which every part stops. A tab stops inside its visit, which
        // closes it, so no tab outlives a failed or restarted render.
        let (failure, halt) = (RefCell::new(None::<Stop>), Notify::new());
        let fail = |stop: Stop| {
            failure.borrow_mut().get_or_insert(stop);
            halt.notify_waiters();
        };
        let halted = async || {
            let notified = halt.notified();
            if failure.borrow().is_none() {
                notified.await;
            }
        };

        // Tab 0 streams its contiguous prefix directly over a bounded channel to `encoder`.
        let range0 = slice_range(total, jobs, 0);
        let (tx0, mut rx0) = mpsc::channel::<Vec<u8>>(AHEAD);

        // Tabs 1..jobs each write their contiguous slice to an unlinked spool file so they run
        // concurrently without stalling on tab 0 and without holding hundreds of frames in RAM.
        let mut spools_write = Vec::with_capacity(jobs.saturating_sub(1));
        let mut spools_read = Vec::with_capacity(jobs.saturating_sub(1));
        for worker in 1..jobs {
            let range = slice_range(total, jobs, worker);
            let writer = spool_file(self.dir).map_err(Stop::Failed)?;
            let reader = writer.try_clone().context("cloning spool file").map_err(Stop::Failed)?;
            let (tx, rx) = mpsc::unbounded_channel::<(u64, usize)>();
            spools_write.push((range.clone(), writer, tx));
            spools_read.push((range, reader, rx));
        }

        let draw_one = async |page: &Page, stage: &Clip, index: usize| -> Result<Vec<u8>, Stop> {
            let t = index as f64 / fps;
            let jpeg = frame(page, self.scene, stage, t, CaptureScreenshotFormat::Jpeg).await?;
            // A frame of a reloaded document, whose assets nobody awaited, is dropped.
            let ready: bool = evaluate(page, DRAWN.into()).await?;
            if ready { Ok(jpeg) } else { Err(Stop::Reloaded(None)) }
        };

        let first = async {
            let tx0 = tx0;
            let work = async {
                for index in range0.clone() {
                    let jpeg = draw_one(page, stage, index).await?;
                    note_progress();
                    if tx0.send(jpeg).await.is_err() {
                        return Err(Stop::Failed(anyhow!("another part of the render failed")));
                    }
                }
                Ok(())
            };
            let result = match futures::future::select(pin!(work), pin!(halted())).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => Err(Stop::Failed(anyhow!("another part of the render failed"))),
            };
            if let Err(stop) = result {
                fail(stop);
            }
        };

        let warnings = RefCell::new(Vec::new());
        let warnings_ref = &warnings;
        let others: Vec<_> = spools_write
            .into_iter()
            .map(|(range, writer, tx)| async move {
                // Keep `cursor` and `write_pos` outside `visit` so a tab that reloads resumes
                // from the failed frame without duplicating earlier spooled frames.
                let cursor = Cell::new(range.start);
                let write_pos = Cell::new(0u64);
                let tx = tx;
                let result = async {
                    let visit = self.scene.visit(self.browser, async |other, _, box_| {
                        if box_ != *stage {
                            let stage = &self.scene.stage;
                            let message = format!("{stage} moved to {box_:?} in another tab");
                            return Err(Stop::Failed(anyhow!(message)));
                        }
                        let work = async {
                            while cursor.get() < range.end {
                                let index = cursor.get();
                                let jpeg = draw_one(other, stage, index).await?;
                                let offset = write_pos.get();
                                writer
                                    .write_all_at(&jpeg, offset)
                                    .context("writing spooled frame")
                                    .map_err(Stop::Failed)?;
                                write_pos.set(offset + jpeg.len() as u64);
                                cursor.set(index + 1);
                                note_progress();
                                if tx.send((offset, jpeg.len())).is_err() {
                                    return Err(Stop::Failed(anyhow!(
                                        "another part of the render failed"
                                    )));
                                }
                            }
                            Ok(())
                        };
                        match futures::future::select(pin!(work), pin!(halted())).await {
                            Either::Left((result, _)) => result,
                            Either::Right(_) => {
                                Err(Stop::Failed(anyhow!("another part of the render failed")))
                            }
                        }
                    });
                    let visit = visit.await.map_err(Stop::Failed)?;
                    warnings_ref
                        .borrow_mut()
                        .extend(visit.warnings.into_iter().chain(visit.errors));
                    Ok::<_, Stop>(())
                }
                .await;
                if let Err(stop) = result {
                    fail(stop);
                }
            })
            .collect();

        let write = async {
            let work = async {
                for index in range0.clone() {
                    let Some(jpeg) = rx0.recv().await else {
                        return Err(Stop::Failed(anyhow!("the tabs stopped before frame {index}")));
                    };
                    encoder.write(&jpeg).await?;
                }
                let mut buf = Vec::new();
                for (range, reader, mut rx) in spools_read {
                    for index in range {
                        let Some((offset, len)) = rx.recv().await else {
                            return Err(Stop::Failed(anyhow!(
                                "the tabs stopped before frame {index}"
                            )));
                        };
                        buf.resize(len, 0);
                        reader
                            .read_exact_at(&mut buf, offset)
                            .context("reading spooled frame")
                            .map_err(Stop::Failed)?;
                        encoder.write(&buf).await?;
                    }
                    drop(reader);
                }
                Ok::<_, Stop>(())
            };
            let (work, halted) = (pin!(work), pin!(halted()));
            if let Either::Left((Err(stop), _)) = futures::future::select(work, halted).await {
                fail(stop);
            }
        };

        // Every part runs to its end, so the other tabs close before a reload restarts the
        // render; the writer stops waiting for frames once a part failed.
        futures::join!(write, first, futures::future::join_all(others));
        match failure.into_inner() {
            Some(stop) => Err(stop),
            None => Ok(warnings.into_inner()),
        }
    }
}

/// ffmpeg encoding the JPEG frames piped to it into a temporary file next to the MP4. Dropped
/// before `finish`, it kills ffmpeg and removes the file, so a failed render leaves the old MP4.
/// It is started and fed inside the browser's run, where the frames' pipe is asynchronous, so a
/// signal stops the render while ffmpeg is not reading.
struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    temp: PathBuf,
    /// ffmpeg has been waited for, so its pid and group id may already be another process's.
    reaped: bool,
    done: bool,
}

impl Encoder {
    /// `threads` caps the decoding of the frames, the filters and libx264: the video slot's.
    fn start(
        ffmpeg: &Path,
        scene: &Scene,
        fps: u32,
        crf: u8,
        threads: usize,
        out: &Path,
    ) -> Result<Encoder> {
        let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        // A new file of kit's own, so ffmpeg's -y cannot follow a symlink planted at the name.
        let (temp, _) = img::temp_file(dir)?;
        let child = Self::spawn(ffmpeg, scene, fps, crf, threads, &temp);
        if child.is_err() {
            let _ = fs::remove_file(&temp);
        }
        let mut encoder = Encoder { child: child?, stdin: None, temp, reaped: false, done: false };
        let stdin = encoder.child.stdin.take().context("ffmpeg has no input")?;
        encoder.stdin = Some(ChildStdin::from_std(stdin)?);
        Ok(encoder)
    }

    fn spawn(
        ffmpeg: &Path,
        scene: &Scene,
        fps: u32,
        crf: u8,
        threads: usize,
        temp: &Path,
    ) -> Result<Child> {
        let fps = fps.to_string();
        let mut command = Process::new(ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
        video::limit_threads(&mut command, threads);
        command.args(["-f", "image2pipe", "-framerate", &fps, "-c:v", "mjpeg", "-i", "-"]);
        // Frames drawn at a higher pixel ratio are scaled down to the film's size. The JPEG
        // frames are full range, which ffmpeg 9 keeps in the H.264 stream (6.1 converted them),
        // and BT.601, while players assume BT.709 for HD, so the filter converts them to the
        // limited range and the BT.709 matrix, and the flags tag the stream.
        let scale = if scene.scale != 1.0 {
            format!("scale={}:{}:flags=lanczos:{TO_BT709}", scene.width, scene.height)
        } else {
            format!("scale={TO_BT709}")
        };
        command.args(["-vf", &scale]).args(BT709);
        command.args(["-c:v", "libx264", "-preset", "slow", "-crf", &crf.to_string()]);
        command.args(["-threads", &threads.to_string()]);
        command.args(["-pix_fmt", "yuv420p", "-profile:v", "high", "-fps_mode", "cfr"]);
        command.args(["-movflags", "+faststart", "-f", "mp4"]).arg(tools::ffmpeg_url(temp));
        command.stdin(Stdio::piped()).stdout(Stdio::null());
        process::own_group(&mut command)
            .spawn()
            .with_context(|| format!("starting {}", ffmpeg.display()))
    }

    async fn write(&mut self, frame: &[u8]) -> Result<()> {
        let stdin = self.stdin.as_mut().context("ffmpeg's input is closed")?;
        if stdin.write_all(frame).await.is_err() {
            let status = self.kill()?;
            bail!("ffmpeg stopped taking frames ({status})");
        }
        Ok(())
    }

    /// Closes ffmpeg's input, inside the run its pipe belongs to.
    fn end_input(&mut self) {
        drop(self.stdin.take());
    }

    /// Waits for ffmpeg, whose input `end_input` closed, and moves the video to `out`. Returns
    /// its size. A signal kit caught meanwhile stops ffmpeg, as dropping the encoder does.
    fn finish(mut self, out: &Path) -> Result<u64> {
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if process::interrupted() != 0 {
                bail!("interrupted");
            }
            thread::sleep(Duration::from_millis(10));
        };
        self.reaped = true;
        if !status.success() {
            bail!("ffmpeg failed ({status})");
        }
        let bytes = img::rename_over(&self.temp, out)?;
        self.done = true;
        Ok(bytes)
    }

    /// Kills ffmpeg's group and reaps ffmpeg, in this order: until it is reaped, its pid, which
    /// is the group id, cannot be reused by an unrelated process.
    fn kill(&mut self) -> std::io::Result<std::process::ExitStatus> {
        // SAFETY: kill takes plain integers and touches no memory of ours.
        unsafe { libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL) };
        let status = self.child.wait();
        self.reaped = status.is_ok();
        status
    }
}

/// The end of a `scale` filter that converts the frames to limited-range BT.709 and tags their
/// primaries and transfer, which ffmpeg 9 takes from the frames rather than from the flags.
pub const TO_BT709: &str =
    "out_color_matrix=bt709:out_range=tv,setparams=color_primaries=bt709:color_trc=bt709";

/// The flags that tag an H.264 stream as limited-range BT.709, as `film render` and `film web`
/// write it.
pub const BT709: [&str; 8] = [
    "-color_range",
    "tv",
    "-colorspace",
    "bt709",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
];

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.kill();
        }
        if !self.done {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

fn stills(ctx: &Ctx, args: StillsArgs) -> Result<()> {
    let scene = Scene::load(&args.scene, None)?;
    let dir = match args.out {
        Some(dir) => dir,
        None => default_out(ctx.project.as_ref(), "film")?.join(&scene.name),
    };
    let dir = img::shown(&dir)?;
    // Only --every needs the length, which a page may give once it loads.
    let early = match scene.measure_duration && args.every.is_some() {
        true => None,
        false => Some(moments(&args.at, args.every, scene.duration)?),
    };
    let visit = scene.open(async |page, scene, stage| {
        let (times, stamps) = match &early {
            Some(early) => early.clone(),
            None => moments(&args.at, args.every, scene.duration)?,
        };
        let mut frames = Vec::new();
        for &t in &times {
            frames.push(frame(page, scene, &stage, t, CaptureScreenshotFormat::Png).await?);
        }
        Ok((frames, stamps))
    })?;
    let (frames, stamps) = visit.value;
    let mut files = Vec::new();
    let mut labels = Vec::new();
    for (stamp, png) in stamps.iter().zip(&frames) {
        let path = dir.join(format!("still-{stamp}.png"));
        let bytes = img::write_file(&path, |mut file| Ok(file.write_all(png)?))?;
        let reader =
            image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
        let (width, height) = reader.into_dimensions().context("reading a frame")?;
        files.push(FileResult { path, width, height, bytes, warnings: Vec::new(), timings: None });
        labels.push(format!("{stamp}s"));
    }
    if let Some(first) = files.first_mut() {
        first.warnings = visit.warnings;
    }
    if args.sheet {
        let paths = files.iter().map(|file| file.path.clone()).collect();
        let width = files[0].width.min(480);
        let sheet = SheetArgs::new(paths, labels, width, dir.join("sheet.png"));
        files.push(img::draw_sheet(ctx, sheet)?);
    }
    print_files(ctx.json, &files)
}

/// The frames drawn between the two drawings of each time `check --pure` names: this many,
/// spread over the film.
const BETWEEN: usize = 10;

fn check(ctx: &Ctx, args: CheckArgs) -> Result<()> {
    let scene = Scene::load(&args.scene, None)?;
    if args.pure.len() > MAX_STILLS || args.pure.iter().any(|t| !(t.is_finite() && *t >= 0.0)) {
        return Err(usage(format!("--pure takes up to {MAX_STILLS} times of 0 seconds or more")));
    }
    let (times, stamps) = moments(&args.pure, None, scene.duration)?;
    let dir = match args.out {
        Some(dir) => dir,
        None => default_out(ctx.project.as_ref(), "film")?.join(&scene.name),
    };
    let png = CaptureScreenshotFormat::Png;
    // The times in order, frames over the whole film, then the times again backwards, so each
    // is drawn again after all the others.
    let visit = scene.open(async |page, scene, stage| {
        let mut first = Vec::new();
        for &t in &times {
            first.push(frame(page, scene, &stage, t, png.clone()).await?);
        }
        for index in 0..BETWEEN {
            let t = scene.duration * index as f64 / BETWEEN as f64;
            frame(page, scene, &stage, t, CaptureScreenshotFormat::Jpeg).await?;
        }
        let mut again = Vec::new();
        for &t in times.iter().rev() {
            again.push(frame(page, scene, &stage, t, png.clone()).await?);
        }
        again.reverse();
        Ok((first, again))
    })?;
    let (first, again) = visit.value;
    let mut results = Vec::new();
    for ((&t, stamp), (a, b)) in times.iter().zip(&stamps).zip(first.iter().zip(&again)) {
        let (differing, area) = if a == b { (0, None) } else { changed(a, b)? };
        let paths = match differing {
            0 => None,
            _ => {
                let (a_path, b_path) = (
                    dir.join(format!("pure-{stamp}-first.png")),
                    dir.join(format!("pure-{stamp}-again.png")),
                );
                img::write_file(&a_path, |mut file| Ok(file.write_all(a)?))?;
                img::write_file(&b_path, |mut file| Ok(file.write_all(b)?))?;
                Some([a_path, b_path])
            }
        };
        results.push((t, stamp, differing, area, paths));
    }
    let impure = results.iter().filter(|result| result.2 > 0).count();
    if ctx.json {
        let frames: Vec<Value> = results
            .iter()
            .map(|(t, _, differing, area, paths)| {
                serde_json::json!({ "t": t, "pure": *differing == 0, "differing": differing,
                    "box": area, "drawings": paths })
            })
            .collect();
        print_json(&serde_json::json!({ "frames": frames, "warnings": visit.warnings }))?;
    } else {
        for (index, (_, stamp, differing, area, paths)) in results.iter().enumerate() {
            let line = match (area, paths) {
                (Some([x, y, w, h]), Some([a, b])) => format!(
                    "{stamp}s: {differing} pixels changed, box {x},{y} {w}x{h}: {} {}",
                    a.display(),
                    b.display()
                ),
                _ => format!("{stamp}s: pure"),
            };
            print_line(line, if index == 0 { &visit.warnings } else { &[] })?;
        }
    }
    match impure {
        0 => Ok(()),
        _ => bail!("{impure} of {} frames changed when drawn again", results.len()),
    }
}

/// The pixels that differ between two PNG frames of one size, and the box around them.
fn changed(a: &[u8], b: &[u8]) -> Result<(u64, Option<[u32; 4]>)> {
    let decode = |png: &[u8]| {
        image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .context("reading a frame")
            .map(|image| image.into_rgba8())
    };
    let (a, b) = (decode(a)?, decode(b)?);
    let mut differing = 0;
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for ((x, y, pa), pb) in a.enumerate_pixels().zip(b.pixels()) {
        if pa != pb {
            differing += 1;
            (left, top, right, bottom) = (left.min(x), top.min(y), right.max(x), bottom.max(y));
        }
    }
    let area = (differing > 0).then(|| [left, top, right - left + 1, bottom - top + 1]);
    Ok((differing, area))
}

/// The times `--at` lists, or one every `every` seconds from 0 to `duration`, each with the
/// name it gives a file: its seconds to two decimals.
fn moments(at: &[f64], every: Option<f64>, duration: f64) -> Result<(Vec<f64>, Vec<String>)> {
    let times = match every {
        Some(every) if !(every.is_finite() && every > 0.0) => {
            return Err(usage("--every must be over 0 seconds"));
        }
        Some(every) => {
            let count = (duration / every).ceil() as usize;
            if count > MAX_STILLS {
                let message = format!("--every {every} gives {count} frames, at most {MAX_STILLS}");
                return Err(usage(message));
            }
            (0..count).map(|index| index as f64 * every).collect()
        }
        None if at.iter().any(|t| !(t.is_finite() && *t >= 0.0)) => {
            return Err(usage("--at takes times of 0 seconds or more"));
        }
        None if at.len() > MAX_STILLS => {
            return Err(usage(format!("--at gives over {MAX_STILLS} frames")));
        }
        // -0 passes as 0 seconds, and is named so.
        None => at.iter().map(|t| t.abs()).collect(),
    };
    // A file is named by its time to two decimals, so two times that round alike would write
    // one file.
    let mut stamps: Vec<String> = Vec::new();
    for t in &times {
        let stamp = format!("{t:.2}");
        if stamps.contains(&stamp) {
            return Err(usage(format!("two of the times round to {stamp} seconds")));
        }
        stamps.push(stamp);
    }
    Ok((times, stamps))
}

fn sound(ctx: &Ctx, args: SoundArgs) -> Result<()> {
    let ffmpeg = ffmpeg()?;
    let scene = Scene::load(&args.scene, None)?;
    // The music is checked before the browser starts unless the page gives the length.
    let early = match scene.measure_duration {
        true => None,
        false => Some(Mix::new(&scene.film, &scene.dir, &args.music, scene.duration)?),
    };
    let out = match args.out {
        Some(out) if out.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("m4a")) => out,
        Some(out) => {
            return Err(usage(format!("--out {}: kit film sound writes .m4a", out.display())));
        }
        None => default_out(ctx.project.as_ref(), "film")?.join(format!("{}.m4a", scene.name)),
    };
    let out = img::shown(&out)?;
    let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // The fetches and the mix run in the browser's run, where a signal stops them.
    let visit = scene.open(async |page, scene, _| {
        let mut mix = match &early {
            Some(mix) => mix.clone(),
            None => Mix::new(&scene.film, &scene.dir, &args.music, scene.duration)?,
        };
        let mix_warnings = mix.warnings.clone();
        let cues = evaluate::<Value>(page, CUES.into()).await?;
        mix.add_cues(&ffmpeg, cues).await?;
        if mix.is_empty() {
            // The one warning of the mix is that film.json's music file was not found.
            let music =
                mix.warnings.first().map(|warning| warning.trim_end_matches(": effects only"));
            let music = music.unwrap_or("no music");
            let message = format!("{}: {music} and no window.CUES, nothing to mix", scene.name);
            return Err(Stop::Failed(usage(message)));
        }
        let temp = Temp::new(dir)?;
        mix.write(&ffmpeg, &temp.0).await?;
        // The file as it is delivered: the AAC encode can push the true peak over the limit.
        let measured = match args.measure {
            true => Some(soundtrack::measure(&ffmpeg, &temp.0).await?),
            false => None,
        };
        Ok((temp, measured, mix_warnings, scene.duration))
    })?;
    let (temp, measured, mut warnings, duration) = visit.value;
    warnings.extend(visit.warnings);
    if let Some(measured) = measured {
        if ctx.json {
            return print_json(&serde_json::json!({ "measured": measured, "warnings": warnings }));
        }
        let line = format!(
            "{:.1} LUFS, true peak {:.1} dBTP, range {:.1} LU",
            measured.lufs, measured.true_peak, measured.range
        );
        return print_line(line, &warnings);
    }
    let bytes = temp.keep(&out)?;
    if ctx.json {
        return print_json(
            &serde_json::json!([{ "path": out, "seconds": duration, "bytes": bytes, "warnings": warnings }]),
        );
    }
    print_line(format!("{} {}s {}", out.display(), duration, size(bytes)), &warnings)
}

/// A line of output with the warnings after it, as `print_files` prints them.
fn print_line(mut line: String, warnings: &[String]) -> Result<()> {
    if !warnings.is_empty() {
        let warnings: Vec<String> = warnings.iter().map(|warning| short(warning)).collect();
        line.push_str("  ");
        line.push_str(&warnings.join("; "));
    }
    println!("{line}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_range_partitions_contiguously() {
        for (total, jobs) in [(1, 1), (10, 1), (10, 2), (11, 2), (10, 3), (10, 4), (5, 5), (451, 2)]
        {
            let mut covered = Vec::new();
            for worker in 0..jobs {
                let range = slice_range(total, jobs, worker);
                assert!(!range.is_empty(), "total={total} jobs={jobs} worker={worker}");
                covered.extend(range);
            }
            assert_eq!(covered, (0..total).collect::<Vec<_>>(), "total={total} jobs={jobs}");
        }
    }

    #[test]
    fn spool_file_is_unlinked_and_readable() {
        let dir = std::env::temp_dir().join(format!("kit-film-spool-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = spool_file(&dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "unlinked immediately");
        file.write_all_at(b"frame-a", 0).unwrap();
        file.write_all_at(b"frame-b!", 7).unwrap();
        let reader = file.try_clone().unwrap();
        let mut buf = [0u8; 8];
        reader.read_exact_at(&mut buf, 7).unwrap();
        assert_eq!(&buf, b"frame-b!");
        let _ = fs::remove_dir_all(&dir);
    }
}
