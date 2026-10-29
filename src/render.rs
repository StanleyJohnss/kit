//! `kit render`: images from an HTML or SVG template, the way the projects' `render-og.mjs`,
//! `render-email-assets.mjs` and logo builds make them. Chromium captures an HTML template once
//! it is ready; resvg draws an SVG.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use chromiumoxide::Page;
use chromiumoxide::cdp::browser_protocol::dom::Rgba;
use chromiumoxide::cdp::browser_protocol::emulation::SetDefaultBackgroundColorOverrideParams;
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, CaptureScreenshotParams, Viewport,
};
use image::DynamicImage;
use serde::Serialize;

use crate::Ctx;
use crate::browser::{self, View};
use crate::img::{self, Format};
use crate::output::{FileResult, file_line, missing, print_json, usage};
use crate::page::{self, Load, Stop, evaluate};
use crate::project::{absolute, default_out, words};
use crate::shot::{Scheme, element_clip};
use crate::{slot, tools};

#[derive(clap::Args)]
pub struct Args {
    /// An HTML or SVG template.
    template: PathBuf,
    /// og, email, card or icons: sizes, schemes, format and size limit for that kind of image.
    #[arg(long, value_enum)]
    preset: Option<Preset>,
    /// A template parameter, repeatable. `dark:K=V` sets it for the dark version only.
    #[arg(long = "param", value_name = "K=V", value_parser = param)]
    params: Vec<Param>,
    /// Capture the first element that matches a CSS selector instead of the viewport.
    #[arg(long, value_name = "CSS")]
    selector: Option<String>,
    /// The viewport width of an HTML template, or the width an SVG is drawn at.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    width: Option<u32>,
    /// The viewport height of an HTML template.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    height: Option<u32>,
    /// Device pixel ratio.
    #[arg(long)]
    dpr: Option<f64>,
    /// Color schemes of an HTML template, comma-separated.
    #[arg(long, value_delimiter = ',', ignore_case = true)]
    scheme: Vec<Scheme>,
    /// png, jpeg with an optional quality such as jpeg:90, or webp (lossless).
    #[arg(long)]
    format: Option<Format>,
    /// Exit 1 when a file is larger than this many KB; 0 turns the preset's limit off.
    #[arg(long, value_name = "KB")]
    max_kb: Option<u64>,
    /// The output file, or a directory for several [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Seconds to wait for a browser slot, the page and `window.ready`.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Preset {
    Og,
    Email,
    Card,
    Icons,
}

/// What a preset, or no preset, sets unless a flag says otherwise.
struct Defaults {
    width: u32,
    height: u32,
    dpr: f64,
    schemes: &'static [Scheme],
    format: Format,
    selector: Option<&'static str>,
    max_kb: u64,
}

/// The first element of the body that shows: the one thing an email image or card template holds.
const FIRST: &str = "body > :not(script):not(style):not(link):not(template)";

fn defaults(preset: Option<Preset>) -> Defaults {
    let base = Defaults {
        width: 1200,
        height: 630,
        dpr: 1.0,
        schemes: &[Scheme::Light],
        format: Format::Png,
        selector: None,
        max_kb: 0,
    };
    match preset {
        Some(Preset::Og) => Defaults { max_kb: 250, ..base },
        Some(Preset::Email) => Defaults {
            width: 600,
            height: 600,
            dpr: 2.0,
            schemes: &[Scheme::Light, Scheme::Dark],
            selector: Some(FIRST),
            ..base
        },
        Some(Preset::Card) => Defaults {
            width: 1080,
            height: 1920,
            format: Format::Webp,
            selector: Some(FIRST),
            ..base
        },
        None | Some(Preset::Icons) => base,
    }
}

/// The icon files drawn from one square SVG: name and side.
const ICONS: &[(&str, u32)] =
    &[("favicon-16", 16), ("favicon-32", 32), ("apple-touch-icon", 180), ("icon-1024", 1024)];

#[derive(Clone)]
struct Param {
    dark: bool,
    key: String,
    value: String,
}

fn param(text: &str) -> Result<Param, String> {
    let (key, value) = text.split_once('=').ok_or_else(|| format!("{text}: use K=V"))?;
    let (dark, key) = key.strip_prefix("dark:").map_or((false, key), |key| (true, key));
    if key.is_empty() {
        return Err(format!("{text}: the name is empty"));
    }
    Ok(Param { dark, key: key.into(), value: value.into() })
}

/// The parameters of one version: the shared ones, with the `dark:` ones over them when dark.
fn values(params: &[Param], dark: bool) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> = Vec::new();
    for param in params.iter().filter(|param| !param.dark || dark) {
        values.retain(|(key, _)| *key != param.key);
        values.push((param.key.clone(), param.value.clone()));
    }
    values
}

/// One image before it is written: the file name's suffix, the pixels, the size in CSS pixels.
struct Drawn {
    name: String,
    image: DynamicImage,
    css: (u32, u32),
    warnings: Vec<String>,
}

/// A written file and, at a pixel ratio other than 1, the size to show it at.
#[derive(Serialize)]
struct Rendered {
    #[serde(flatten)]
    file: FileResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    img: Option<ImgSize>,
}

#[derive(Serialize)]
struct ImgSize {
    width: u32,
    height: u32,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let template = &args.template;
    if !template.is_file() {
        return Err(usage(format!("{}: no such file", template.display())));
    }
    let svg = img::is_svg(template);
    let html = template
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension.to_ascii_lowercase().as_str(), "html" | "htm"));
    if !svg && !html {
        return Err(usage(format!("{}: a template is .html or .svg", template.display())));
    }
    let preset = defaults(args.preset);
    let dpr = args.dpr.unwrap_or(preset.dpr);
    if !(0.25..=8.0).contains(&dpr) {
        return Err(usage("the device pixel ratio must be 0.25 to 8"));
    }
    let named = args.out.as_deref().map(Format::of_path).transpose()?.flatten();
    let format = Format::choose(args.format, named, preset.format)?;
    let max_kb = args.max_kb.unwrap_or(preset.max_kb);
    let drawn = match (args.preset, svg) {
        (Some(Preset::Icons), false) => return Err(usage("--preset icons draws an SVG")),
        (Some(Preset::Icons), true) if named.is_some() => {
            return Err(usage("--preset icons writes several files: --out takes a directory"));
        }
        (Some(Preset::Icons), true) => {
            let dark = args.params.iter().any(|param| param.dark);
            if args.width.is_some()
                || args.height.is_some()
                || args.dpr.is_some()
                || !args.scheme.is_empty()
                || args.selector.is_some()
                || dark
            {
                return Err(usage(
                    "--preset icons has fixed sizes and one version: --width, --height, --dpr, \
                     --scheme, --selector and --param dark:K=V do not apply",
                ));
            }
            icons(template, &args.params, format)?
        }
        (_, true) => {
            if !args.scheme.is_empty() || args.selector.is_some() || args.height.is_some() {
                return Err(usage(
                    "--scheme, --selector and --height are for HTML; an SVG's dark version \
                     comes from --param dark:K=V",
                ));
            }
            draw_svg(template, &args.params, args.width, dpr, format)?
        }
        (_, false) => capture_html(ctx, &args, &preset, dpr)?,
    };
    for drawn in &drawn {
        img::check_size(drawn.image.width(), drawn.image.height(), format)?;
    }
    let mut files = Vec::new();
    let paths = output_paths(ctx, template, args.out.as_deref(), named.is_some(), &drawn, format)?;
    let mut over = Vec::new();
    // The files written before a failed save are on disk, so they are listed too.
    let mut failure = None;
    for (drawn, path) in drawn.into_iter().zip(paths) {
        let mut file = match img::save(&drawn.image, &path, format) {
            Ok(file) => file,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        file.warnings = drawn.warnings;
        if args.preset == Some(Preset::Og) && (file.width, file.height) != (1200, 630) {
            file.warnings.push("a link preview is 1200x630".into());
        }
        if max_kb > 0 && file.bytes > max_kb.saturating_mul(1024) {
            file.warnings.push(format!("over {max_kb} KB"));
            over.push(path.display().to_string());
        }
        let img = (dpr != 1.0 && args.preset != Some(Preset::Icons))
            .then_some(ImgSize { width: drawn.css.0, height: drawn.css.1 });
        files.push(Rendered { file, img });
    }
    if ctx.json {
        print_json(&files)?;
    } else {
        for rendered in &files {
            match &rendered.img {
                Some(img) => println!(
                    "{}  <img width=\"{}\" height=\"{}\">",
                    file_line(&rendered.file),
                    img.width,
                    img.height
                ),
                None => println!("{}", file_line(&rendered.file)),
            }
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if !over.is_empty() {
        return Err(anyhow!("over {max_kb} KB: {}", over.join(", ")));
    }
    Ok(())
}

/// The template's SVG source with each `{{K}}`, or `{{ K }}`, replaced by its value, escaped for
/// XML. A `{{NAME}}` left without a value is an error.
fn fill_svg(source: &str, values: &[(String, String)]) -> Result<String> {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    let mut filled = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find("{{") {
        filled.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some((inside, tail)) = rest[2..].split_once("}}") else { break };
        let name = inside.trim();
        match values.iter().find(|(key, _)| key == name) {
            Some((_, value)) => {
                let escaped = value
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
                    .replace('"', "&quot;")
                    .replace('\'', "&apos;");
                filled.push_str(&escaped);
                rest = tail;
            }
            None if !name.is_empty() && name.chars().all(word) => {
                return Err(usage(format!("the template needs --param {name}=VALUE")));
            }
            // Not a placeholder: one brace on, so the `{{K}}` in `{{{K}}}` is still found.
            None => {
                filled.push('{');
                rest = &rest[1..];
            }
        }
    }
    filled.push_str(rest);
    Ok(filled)
}

/// The SVG source of a template, gunzipped when it is an `.svgz`.
fn read_svg(path: &Path) -> Result<String> {
    let read = || -> Result<String> {
        let data = std::fs::read(path)?;
        let data = match data.starts_with(&[0x1f, 0x8b]) {
            true => resvg::usvg::decompress_svgz(&data).map_err(|error| anyhow!("{error}"))?,
            false => data,
        };
        Ok(String::from_utf8(data)?)
    };
    read()
        .with_context(|| format!("reading {}", path.display()))
        .map_err(|error| usage(format!("{error:#}")))
}

/// The SVG drawn at `width` CSS pixels, or its own size, times `dpr`: the light version, and a
/// dark one when a `dark:` parameter is given.
fn draw_svg(
    path: &Path,
    params: &[Param],
    width: Option<u32>,
    dpr: f64,
    format: Format,
) -> Result<Vec<Drawn>> {
    let source = read_svg(path)?;
    let dark = params.iter().any(|param| param.dark);
    let mut drawn = Vec::new();
    for (scheme, suffix) in [(false, ""), (true, "-dark")].into_iter().take(1 + usize::from(dark)) {
        let filled = fill_svg(&source, &values(params, scheme))?;
        let mut css = (0, 0);
        let image = img::draw_svg(path, filled.as_bytes(), |own_width, own_height| {
            let (w, h) = match width {
                Some(width) => (f64::from(width), own_height * f64::from(width) / own_width),
                None => (own_width, own_height),
            };
            css = (w.round().max(1.0) as u32, h.round().max(1.0) as u32);
            let pixels = |side: u32| (f64::from(side) * dpr).round().max(1.0) as u32;
            let pixels = (pixels(css.0), pixels(css.1));
            img::check_size(pixels.0, pixels.1, format)?;
            Ok(pixels)
        })?;
        let image = DynamicImage::ImageRgba8(image);
        drawn.push(Drawn { name: suffix.into(), image, css, warnings: Vec::new() });
    }
    Ok(drawn)
}

/// The icon files from a square SVG. iOS fills the transparent pixels of a home-screen icon
/// with black, so the 180 px one warns about them unless JPEG puts them on white.
fn icons(path: &Path, params: &[Param], format: Format) -> Result<Vec<Drawn>> {
    let source = read_svg(path)?;
    let filled = fill_svg(&source, &values(params, false))?;
    let opaque = matches!(format, Format::Jpeg(_));
    let mut drawn: Vec<Drawn> = Vec::new();
    for &(name, side) in ICONS {
        let mut warnings = Vec::new();
        let first = drawn.is_empty();
        let image = img::draw_svg(path, filled.as_bytes(), |width, height| {
            if first && (width - height).abs() > 0.01 {
                warnings.push(format!("the SVG is {width}x{height}, stretched to a square"));
            }
            img::check_size(side, side, format)?;
            Ok((side, side))
        })?;
        let transparent = || image.pixels().any(|pixel| pixel[3] < u8::MAX);
        if name == "apple-touch-icon" && !opaque && transparent() {
            warnings.push("transparent pixels, which iOS shows black".into());
        }
        let image = DynamicImage::ImageRgba8(image);
        drawn.push(Drawn { name: name.into(), image, css: (side, side), warnings });
    }
    Ok(drawn)
}

/// Captures the HTML template in each scheme once it is ready: network idle, `window.ready`
/// and fonts. The parameters reach the page as its query string and as `window.KIT_PARAMS`.
fn capture_html(ctx: &Ctx, args: &Args, preset: &Defaults, dpr: f64) -> Result<Vec<Drawn>> {
    let (width, height) =
        (args.width.unwrap_or(preset.width), args.height.unwrap_or(preset.height));
    browser::check_sizes(&[width], height)?;
    // A `dark:` parameter adds the dark version, as it does for an SVG.
    let dark = args.params.iter().any(|param| param.dark);
    let wanted = match args.scheme.is_empty() {
        true if dark => vec![preset.schemes[0], Scheme::Dark],
        true => preset.schemes.to_vec(),
        false => args.scheme.clone(),
    };
    let mut schemes = Vec::new();
    for scheme in wanted {
        if !schemes.contains(&scheme) {
            schemes.push(scheme);
        }
    }
    if dark && !schemes.contains(&Scheme::Dark) {
        return Err(usage("--param dark:K=V needs the dark scheme: add dark to --scheme"));
    }
    let selector = args.selector.as_deref().or(preset.selector);
    let file = absolute(&std::env::current_dir()?.join(&args.template));
    let timeout = Duration::from_secs(args.timeout);
    let chromium = tools::chromium().map_err(missing)?;
    let slot = slot::browser(timeout)?;
    let drawn = browser::run(&chromium.path, timeout, &[], async |browser| {
        let mut drawn = Vec::new();
        for &scheme in &schemes {
            let dark = scheme == Scheme::Dark;
            let values = values(&args.params, dark);
            let mut url = url::Url::from_file_path(&file)
                .map_err(|()| anyhow!("{}: cannot open it as a file:// URL", file.display()))?;
            if !values.is_empty() {
                url.query_pairs_mut().extend_pairs(&values);
            }
            let object: serde_json::Map<String, serde_json::Value> =
                values.into_iter().map(|(key, value)| (key, value.into())).collect();
            let mut init_scripts = page::init_scripts(ctx.project.as_ref());
            init_scripts.push(format!("window.KIT_PARAMS = {};", serde_json::Value::from(object)));
            let load = Load {
                url: url.into(),
                wait_for: None,
                settle: page::SETTLE,
                timeout,
                init_scripts,
            };
            let view = View::new(width, height, Some(dpr), false, dark);
            // The visit's own deadline: window.ready gets what the load leaves of it.
            let deadline = Instant::now() + timeout;
            let visit = page::visit(browser, &load, view, async |page| {
                capture(page, selector, view, deadline).await
            });
            let visit = visit.await.with_context(|| if dark { "dark" } else { "light" })?;
            let ((bytes, css, late), mut warnings) = (visit.value, visit.warnings);
            warnings.extend(late);
            warnings.extend(visit.errors);
            let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
                .context("decoding the screenshot")?;
            let name = if dark { "-dark" } else { "" };
            drawn.push(Drawn { name: name.into(), image, css, warnings });
        }
        anyhow::Ok(drawn)
    })?;
    drop(slot);
    drawn
}

/// Waits for `window.ready` (a promise, or a function that returns one) and the fonts it adds,
/// then takes the element or the viewport as PNG, transparent where the template paints no
/// background, as an SVG is. Returns the bytes, the size in CSS pixels and the warnings.
async fn capture(
    page: &Page,
    selector: Option<&str>,
    view: View,
    deadline: Instant,
) -> Result<(Vec<u8>, (u32, u32), Vec<String>), Stop> {
    // A page that never goes idle has used the timeout up; window.ready still gets 5 s, as
    // fonts do.
    let left = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(5));
    let wait = left();
    let ready = evaluate::<bool>(page, READY.into());
    match tokio::time::timeout(wait, ready).await {
        Ok(ready) => ready?,
        Err(_) => {
            let seconds = wait.as_secs_f64();
            return Err(Stop::Failed(anyhow!("window.ready did not settle in {seconds:.0}s")));
        }
    };
    // As in page::visit, a font request that never ends is a warning, given once: page::visit
    // has warned about the fonts that were loading before window.ready.
    let mut warnings = Vec::new();
    let fonts = evaluate::<bool>(page, FONTS.into());
    match tokio::time::timeout(left(), fonts).await {
        Ok(loaded) => _ = loaded?,
        Err(_) => warnings.push("fonts were still loading".into()),
    }
    let (clip, fits) = match selector {
        Some(selector) => element_clip(page, selector, view).await?,
        None => {
            let (width, height) = (f64::from(view.width), f64::from(view.height));
            (Viewport { x: 0.0, y: 0.0, width, height, scale: 1.0 }, true)
        }
    };
    let css = (clip.width as u32, clip.height as u32);
    let clear = Rgba { r: 0, g: 0, b: 0, a: Some(0.0) };
    page.execute(SetDefaultBackgroundColorOverrideParams { color: Some(clear) }).await?;
    let params = CaptureScreenshotParams {
        format: Some(CaptureScreenshotFormat::Png),
        clip: Some(clip),
        capture_beyond_viewport: Some(!fits),
        ..Default::default()
    };
    let data = page.execute(params).await?.result.data;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(AsRef::<str>::as_ref(&data))
        .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))?;
    Ok((bytes, css, warnings))
}

const READY: &str = "(async () => {
  window.KIT_LOADING = new Set([...document.fonts].filter(font => font.status === 'loading'));
  const ready = window.ready;
  if (typeof ready === 'function') await ready(window.KIT_PARAMS);
  else await ready;
  return true;
})()";

/// The fonts window.ready adds: all of document.fonts.ready when no font was loading before it,
/// otherwise only the fonts that started loading since.
const FONTS: &str = "(() => {
  const before = window.KIT_LOADING;
  if (!before || before.size === 0) return document.fonts.ready.then(() => true);
  const added = [...document.fonts].filter(font => font.status === 'loading' && !before.has(font));
  return Promise.all(added.map(font => font.loaded.catch(() => null))).then(() => true);
})()";

/// One path per image. `--out` with an image extension (`named`) is the file of a single image;
/// with several, their suffixes go before its extension. Any other `--out` is a directory.
/// Icons keep their names; other images are named after the template.
fn output_paths(
    ctx: &Ctx,
    template: &Path,
    out: Option<&Path>,
    named: bool,
    drawn: &[Drawn],
    format: Format,
) -> Result<Vec<PathBuf>> {
    let (dir, stem) = match out {
        Some(out) if named => {
            let dir = out.parent().filter(|dir| !dir.as_os_str().is_empty());
            let stem = out.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            (dir.unwrap_or(Path::new(".")).to_path_buf(), stem)
        }
        Some(out) => (out.to_path_buf(), String::new()),
        None => (default_out(ctx.project.as_ref(), "render")?, String::new()),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let dir = absolute(&std::env::current_dir()?.join(dir));
    if let (Some(out), true, [_]) = (out, named, drawn) {
        return Ok(vec![dir.join(out.file_name().unwrap_or_default())]);
    }
    let stem = match stem {
        stem if !stem.is_empty() => stem,
        _ => match words(&template.file_stem().unwrap_or_default().to_string_lossy()) {
            stem if stem.is_empty() => "render".into(),
            stem => stem,
        },
    };
    // A named --out keeps its own extension, .jpeg or .PNG as given.
    let extension = match out.and_then(Path::extension) {
        Some(extension) if named => extension.to_string_lossy().into_owned(),
        _ => format.extension().to_owned(),
    };
    let paths = drawn.iter().map(|drawn| {
        let icon = ICONS.iter().any(|(name, _)| *name == drawn.name);
        let name = if icon { drawn.name.clone() } else { format!("{stem}{}", drawn.name) };
        dir.join(format!("{name}.{extension}"))
    });
    Ok(paths.collect())
}
