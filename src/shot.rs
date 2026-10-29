//! `kit shot`: screenshots of a page at several widths and color schemes, taken the way the
//! projects' `scripts/shot.mjs` takes them with Playwright.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, GetLayoutMetricsParams, Viewport,
};
use serde::Deserialize;

use crate::Ctx;
use crate::browser::{self, Browser, View};
use crate::img::{self, Format};
use crate::output::{FileResult, missing, print_files, usage};
use crate::page::{self, Load, Stop, evaluate};
use crate::project::{absolute, default_out};
use crate::{slot, tools};

#[derive(clap::Args)]
pub struct Args {
    /// A URL or a local HTML file.
    target: String,
    /// The output file, or a directory for several [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Viewport widths, comma-separated [default: 1440].
    #[arg(long, value_delimiter = ',')]
    width: Vec<u32>,
    /// Viewport height [default: 900].
    #[arg(long)]
    height: Option<u32>,
    /// Device pixel ratio [default: 2 for widths under 600, else 1].
    #[arg(long)]
    dpr: Option<f64>,
    /// Emulate a phone: isMobile and touch. --mobile=false turns off kit.toml's mobile.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    mobile: Option<bool>,
    /// Color schemes, comma-separated [default: light].
    #[arg(long, value_delimiter = ',', ignore_case = true)]
    scheme: Vec<Scheme>,
    /// Capture the whole page instead of the viewport. --full=false turns off kit.toml's full.
    #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true)]
    #[arg(default_missing_value = "true")]
    full: Option<bool>,
    /// Capture the first element that matches a CSS selector.
    #[arg(long, value_name = "CSS")]
    selector: Option<String>,
    /// Wait until an element that matches a CSS selector is visible.
    #[arg(long, value_name = "CSS")]
    wait_for: Option<String>,
    /// Milliseconds to wait once fonts have loaded [default: 400].
    #[arg(long, value_name = "MS")]
    settle: Option<u64>,
    /// png, or jpeg with an optional quality such as jpeg:70 [default: png, or jpeg for a .jpg --out].
    #[arg(long, value_parser = capture_format)]
    format: Option<Format>,
    /// Also cut each capture into strips of this many pixels: `-part1`, `-part2`…
    #[arg(long, value_name = "PX", value_parser = clap::value_parser!(u32).range(1..))]
    slice: Option<u32>,
    /// Take defaults from `[shot.preset.NAME]` in kit.toml.
    #[arg(long)]
    preset: Option<String>,
    /// Seconds to wait for a browser slot, the page and network idle; --wait-for gets at least
    /// 5 more.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Scheme {
    Light,
    Dark,
}

impl<'de> Deserialize<'de> for Scheme {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Scheme, D::Error> {
        let text = String::deserialize(deserializer)?;
        <Scheme as clap::ValueEnum>::from_str(&text, true)
            .map_err(|_| serde::de::Error::custom(format!("{text}: use light or dark")))
    }
}

/// A list in kit.toml that cannot be empty: an empty width or scheme asks for no screenshots.
fn non_empty<'de, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    let list = Vec::<T>::deserialize(deserializer)?;
    if list.is_empty() {
        return Err(serde::de::Error::custom("the list needs at least one value"));
    }
    Ok(Some(list))
}

/// `--format` of kit shot: PNG or JPEG, the formats Chromium captures.
fn capture_format(text: &str) -> Result<Format, String> {
    let name = text.split(':').next().unwrap_or(text);
    if !["png", "jpeg", "jpg"].iter().any(|known| name.eq_ignore_ascii_case(known)) {
        return Err(format!("{text}: use png, jpeg or jpeg:QUALITY; kit img convert writes webp"));
    }
    text.parse()
}

/// `format` in `[shot]` and its presets.
fn capture_format_setting<'de, D>(deserializer: D) -> Result<Option<Format>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    capture_format(&text).map(Some).map_err(serde::de::Error::custom)
}

/// `[shot]` in kit.toml: defaults for every shot, consent and presets.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShotConfig {
    #[serde(default, deserialize_with = "non_empty")]
    width: Option<Vec<u32>>,
    height: Option<u32>,
    dpr: Option<f64>,
    mobile: Option<bool>,
    #[serde(default, deserialize_with = "non_empty")]
    scheme: Option<Vec<Scheme>>,
    full: Option<bool>,
    settle: Option<u64>,
    #[serde(default, deserialize_with = "capture_format_setting")]
    format: Option<Format>,
    /// `false` turns consent off; a table sets the localStorage key and value.
    consent: Option<ConsentSetting>,
    #[serde(default)]
    preset: HashMap<String, Preset>,
}

/// `[shot.preset.NAME]`: defaults that `--preset NAME` applies over `[shot]`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    #[serde(default, deserialize_with = "non_empty")]
    width: Option<Vec<u32>>,
    height: Option<u32>,
    dpr: Option<f64>,
    mobile: Option<bool>,
    #[serde(default, deserialize_with = "non_empty")]
    scheme: Option<Vec<Scheme>>,
    full: Option<bool>,
    settle: Option<u64>,
    #[serde(default, deserialize_with = "capture_format_setting")]
    format: Option<Format>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "true, false or a table with key and value")]
enum ConsentSetting {
    Enabled(bool),
    Item(ConsentItem),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsentItem {
    key: String,
    value: String,
}

/// Everything one run needs, resolved from the flags, the preset, `[shot]` and the defaults.
struct Plan {
    load: Load,
    views: Vec<View>,
    full: bool,
    selector: Option<String>,
    format: Format,
    slice: Option<u32>,
    paths: Vec<PathBuf>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let plan = plan(ctx, args)?;
    let chromium = tools::chromium().map_err(missing)?;
    let slot = slot::browser(plan.load.timeout)?;
    // Each capture is followed by its strips. The files written before a failure are on disk, so
    // they are listed too.
    let (files, failure) = browser::run(&chromium.path, plan.load.timeout, async |browser| {
        let mut files = Vec::new();
        for (&view, path) in plan.views.iter().zip(&plan.paths) {
            if let Err(error) = capture(browser, &plan, view, path, &mut files).await {
                let scheme = if view.dark { " dark" } else { "" };
                return (files, Some(error.context(format!("{}px{scheme}", view.width))));
            }
        }
        (files, None)
    })?;
    drop(slot);
    print_files(ctx.json, &files)?;
    failure.map_or(Ok(()), Err)
}

fn plan(ctx: &Ctx, args: Args) -> Result<Plan> {
    let config = ctx.project.as_ref().map(|project| &project.config.shot);
    let empty = ShotConfig::default();
    let shot = config.unwrap_or(&empty);
    let preset = match &args.preset {
        Some(name) => Some(shot.preset.get(name).ok_or_else(|| {
            let mut names: Vec<_> = shot.preset.keys().map(String::as_str).collect();
            names.sort_unstable();
            let config = ctx.project.as_ref().and_then(|project| project.config_path.as_ref());
            usage(match (config, names.is_empty()) {
                (None, _) => format!("--preset {name}: there is no kit.toml"),
                (Some(_), true) => format!("--preset {name}: kit.toml has no [shot.preset.*]"),
                (Some(_), false) => format!(
                    "--preset {name}: no [shot.preset.{name}] in kit.toml (presets: {})",
                    names.join(", ")
                ),
            })
        })?),
        None => None,
    };
    // A flag wins over the preset, and the preset over [shot].
    macro_rules! pick {
        ($field:ident) => {
            preset.and_then(|preset| preset.$field.clone()).or_else(|| shot.$field.clone())
        };
    }
    let widths = Some(args.width).filter(|widths| !widths.is_empty()).or(pick!(width));
    let widths = widths.unwrap_or_else(|| vec![1440]);
    let height = args.height.or(pick!(height)).unwrap_or(900);
    if widths.iter().chain([&height]).any(|&size| !(1..=10_000).contains(&size)) {
        return Err(usage("widths and the height must be 1 to 10000 pixels"));
    }
    let dpr = args.dpr.or(pick!(dpr));
    if dpr.is_some_and(|dpr| !(0.25..=8.0).contains(&dpr)) {
        return Err(usage("the device pixel ratio must be 0.25 to 8"));
    }
    let mobile = args.mobile.or(pick!(mobile)).unwrap_or(false);
    let schemes = Some(args.scheme).filter(|schemes| !schemes.is_empty()).or(pick!(scheme));
    let schemes = schemes.unwrap_or_else(|| vec![Scheme::Light]);
    // A file name in --out picks the format unless --format says otherwise.
    let named = args.out.as_deref().map(named_format).transpose()?.flatten();
    let format = Format::choose(args.format, named, pick!(format).unwrap_or(Format::Png))?;
    let mut views = Vec::new();
    for &width in &widths {
        for &scheme in &schemes {
            let dpr = dpr.unwrap_or(if width < 600 { 2.0 } else { 1.0 });
            views.push(View { width, height, dpr, mobile, dark: scheme == Scheme::Dark });
        }
    }
    let url = page::target_url(&args.target)?;
    let out = args.out.as_deref().map(|out| (out, named.is_some()));
    let paths = output_paths(ctx, out, &url, &views, schemes.len() > 1, format)?;
    let load = Load {
        url,
        wait_for: args.wait_for,
        settle: Duration::from_millis(args.settle.or(pick!(settle)).unwrap_or(400)),
        timeout: Duration::from_secs(args.timeout),
        init_scripts: consent_script(ctx, shot).into_iter().collect(),
    };
    Ok(Plan {
        load,
        views,
        full: args.full.or(pick!(full)).unwrap_or(false),
        selector: args.selector,
        format,
        slice: args.slice,
        paths,
    })
}

/// The script that records cookie consent before the page loads, so no banner covers it:
/// `<project>:consent` = `essential` unless kit.toml says otherwise.
fn consent_script(ctx: &Ctx, shot: &ShotConfig) -> Option<String> {
    let (key, value) = match &shot.consent {
        Some(ConsentSetting::Enabled(false)) => return None,
        Some(ConsentSetting::Item(ConsentItem { key, value })) => (key.clone(), value.clone()),
        Some(ConsentSetting::Enabled(true)) | None => {
            (format!("{}:consent", ctx.project.as_ref()?.name), "essential".to_owned())
        }
    };
    let (key, value) = (serde_json::to_string(&key).ok()?, serde_json::to_string(&value).ok()?);
    Some(format!("try {{ localStorage.setItem({key}, {value}); }} catch {{}}"))
}

/// The format a file name in `--out` asks for; `None` when `--out` names a directory.
fn named_format(out: &Path) -> Result<Option<Format>> {
    match Format::of_path(out) {
        Ok(Some(Format::Webp)) | Err(_) => {
            Err(usage(format!("--out {}: kit shot writes .png or .jpg", out.display())))
        }
        named => named,
    }
}

/// One path per view. `--out` with an image extension (`out` with `true`) names the file of a
/// single view, and several views add `-WIDTH` and the scheme before the extension; any other
/// `--out` is a directory.
fn output_paths(
    ctx: &Ctx,
    out: Option<(&Path, bool)>,
    url: &str,
    views: &[View],
    several_schemes: bool,
    format: Format,
) -> Result<Vec<PathBuf>> {
    let (dir, stem, extension) = match out {
        Some((out, true)) => {
            let stem = out.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let extension = out.extension().unwrap_or_default().to_string_lossy().into_owned();
            let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty());
            (dir.unwrap_or(Path::new(".")).to_path_buf(), stem, extension)
        }
        Some((out, false)) => (out.to_path_buf(), url_stem(url), format.extension().into()),
        None => {
            let dir = default_out(ctx.project.as_ref(), "shot")?;
            (dir, url_stem(url), format.extension().into())
        }
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let dir = absolute(&std::env::current_dir()?.join(dir));
    if let Some((out, true)) = out
        && views.len() == 1
    {
        return Ok(vec![dir.join(out.file_name().unwrap_or_default())]);
    }
    let paths = views.iter().map(|view| {
        let scheme = match (view.dark, several_schemes) {
            (true, _) => "-dark",
            (false, true) => "-light",
            (false, false) => "",
        };
        dir.join(format!("{stem}-{}{scheme}.{extension}", view.width))
    });
    let paths: Vec<PathBuf> = paths.collect();
    if paths.iter().collect::<HashSet<_>>().len() < paths.len() {
        return Err(usage("the same width or scheme is listed twice"));
    }
    Ok(paths)
}

/// A file name from the URL: `/` is `index`, `/docs/intro/` is `docs-intro`, and a local file
/// is named after its file name without the extension.
fn url_stem(url: &str) -> String {
    let url = url::Url::parse(url).ok();
    let stem = match url.as_ref() {
        Some(url) if url.scheme() == "file" => {
            let path = url.to_file_path().unwrap_or_default();
            words(&path.file_stem().unwrap_or_default().to_string_lossy())
        }
        Some(url) if matches!(url.scheme(), "http" | "https") => {
            let path = percent_encoding::percent_decode_str(url.path()).decode_utf8_lossy();
            words(path.strip_suffix(".html").unwrap_or(&path))
        }
        _ => String::new(),
    };
    let stem: String = stem.chars().take(60).collect();
    if stem.is_empty() { "index".into() } else { stem }
}

/// The letters, digits and underscores of `text`, with a dash between the runs.
fn words(text: &str) -> String {
    let words = text.split(|c: char| !c.is_alphanumeric() && c != '_');
    words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join("-")
}

/// Takes one view and lists it in `files`, followed by its strips.
async fn capture(
    browser: &Browser,
    plan: &Plan,
    view: View,
    path: &Path,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let visit = page::visit(browser, &plan.load, view, async |page| {
        let _: bool = evaluate(page, HIDE_CARET.into()).await?;
        let bytes = screenshot(page, plan, view).await?;
        let overflow: i64 = evaluate(
            page,
            "document.documentElement.scrollWidth - document.documentElement.clientWidth".into(),
        )
        .await?;
        Ok((bytes, overflow))
    })
    .await?;
    let ((bytes, overflow), mut warnings) = (visit.value, visit.warnings);
    if overflow > 0 {
        warnings.push(format!("horizontal overflow {overflow}px"));
    }
    warnings.extend(visit.errors);
    write_capture(&bytes, warnings, plan, path, files)
}

/// Writes the screenshot as the capture and, with `--slice`, its strips from the same pixels.
fn write_capture(
    bytes: &[u8],
    warnings: Vec<String>,
    plan: &Plan,
    path: &Path,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let decode = || {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .context("decoding the screenshot")
    };
    let (mut capture, image) = if plan.format == sent_format(plan) {
        let (width, height) = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()
            .context("reading the screenshot")?;
        let size = img::write_file(path, |mut file| Ok(file.write_all(bytes)?))?;
        let path = path.to_path_buf();
        (FileResult { path, width, height, bytes: size, warnings: Vec::new() }, None)
    } else {
        // With --slice a JPEG capture comes as a PNG, and kit compresses it.
        let image = decode()?;
        (img::save(&image, path, plan.format)?, Some(image))
    };
    capture.warnings = warnings;
    files.push(capture);
    let Some(height) = plan.slice else { return Ok(()) };
    let pixels = || image.map_or_else(decode, Ok);
    img::slice_capture(path, height, plan.format, pixels, files).context("slicing")
}

/// The format Chromium sends: the capture's, or PNG with `--slice`, so that a JPEG capture and
/// its strips are each compressed once from the same pixels.
fn sent_format(plan: &Plan) -> Format {
    if plan.slice.is_some() { Format::Png } else { plan.format }
}

/// What Playwright does before a screenshot: a style without the text caret in the document,
/// its shadow roots and the frames kit can reach.
const HIDE_CARET: &str = "(() => {
  const hide = (root) => {
    const document = root.ownerDocument || root;
    const style = document.createElement('style');
    style.textContent = '*:not(#kit-caret.kit-caret) { caret-color: transparent !important; }';
    (root.head || root.documentElement || root).appendChild(style);
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      if (node.shadowRoot) hide(node.shadowRoot);
      try {
        if (node.contentDocument) hide(node.contentDocument);
      } catch {}
    }
  };
  hide(document);
  return true;
})()";

async fn screenshot(page: &chromiumoxide::Page, plan: &Plan, view: View) -> Result<Vec<u8>, Stop> {
    let (clip, fits) = if let Some(selector) = &plan.selector {
        let script = format!(
            "(() => {{
  const element = document.querySelector({selector});
  if (!element) return null;
  element.scrollIntoViewIfNeeded(true);
  const box = element.getBoundingClientRect();
  return [box.x + scrollX, box.y + scrollY, box.width, box.height];
}})()",
            selector = serde_json::to_string(selector).unwrap_or_default()
        );
        let found: Option<[f64; 4]> = evaluate(page, script).await?;
        let [x, y, width, height] =
            found.ok_or_else(|| Stop::Failed(anyhow!("no element matches {selector}")))?;
        if width == 0.0 || height == 0.0 {
            return Err(Stop::Failed(anyhow!("{selector} has no size")));
        }
        let fits = width <= f64::from(view.width) && height <= f64::from(view.height);
        (enclosing(x, y, width, height), fits)
    } else if plan.full {
        let [width, height]: [f64; 2] = evaluate(page, FULL_PAGE_SIZE.into()).await?;
        let fits = width <= f64::from(view.width) && height <= f64::from(view.height);
        (Viewport { x: 0.0, y: 0.0, width, height, scale: 1.0 }, fits)
    } else {
        let metrics = page.execute(GetLayoutMetricsParams::default()).await?.result;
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
        (clip, true)
    };
    let (format, quality) = match sent_format(plan) {
        Format::Png => (CaptureScreenshotFormat::Png, None),
        Format::Jpeg(quality) => (CaptureScreenshotFormat::Jpeg, Some(i64::from(quality))),
        Format::Webp => unreachable!("capture_format and named_format refuse WebP"),
    };
    let params = CaptureScreenshotParams {
        format: Some(format),
        quality,
        clip: Some(clip),
        capture_beyond_viewport: Some(!fits),
        ..Default::default()
    };
    let data = page.execute(params).await?.result.data;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(AsRef::<str>::as_ref(&data))
        .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))?;
    Ok(bytes)
}

/// Playwright's full-page size: the largest of the body's and the root's scroll, offset and
/// client sizes.
const FULL_PAGE_SIZE: &str = "(() => {
  const body = document.body, root = document.documentElement;
  if (!body || !root) return [root ? root.clientWidth : 0, root ? root.clientHeight : 0];
  return [
    Math.max(body.scrollWidth, root.scrollWidth, body.offsetWidth, root.offsetWidth, body.clientWidth, root.clientWidth),
    Math.max(body.scrollHeight, root.scrollHeight, body.offsetHeight, root.offsetHeight, body.clientHeight, root.clientHeight),
  ];
})()";

/// The smallest whole-pixel rectangle around a box, as Playwright's `enclosingIntRect`.
fn enclosing(x: f64, y: f64, width: f64, height: f64) -> Viewport {
    let (left, top) = ((x + 1e-3).floor(), (y + 1e-3).floor());
    let (right, bottom) = ((x + width - 1e-3).ceil(), (y + height - 1e-3).ceil());
    Viewport { x: left, y: top, width: right - left, height: bottom - top, scale: 1.0 }
}
