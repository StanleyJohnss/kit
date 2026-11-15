//! `kit render`: images from an HTML or SVG template, the way the projects' `render-og.mjs`,
//! `render-email-assets.mjs` and logo builds make them. Chromium captures an HTML template once
//! it is ready; resvg draws an SVG.

use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use base64::Engine;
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
use crate::page::{self, Clip, Load, Page, Setup, Stop, evaluate};
use crate::project::{Project, absolute, default_out, words};
use crate::shot::{Scheme, element_clip};
use crate::{serve, slot, tools};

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
    /// png, png8 (256 colours), jpeg or webp, with an optional quality such as jpeg:90 or
    /// webp:86 (lossy).
    #[arg(long)]
    format: Option<Format>,
    /// The icon sides in pixels, comma-separated [default: 16,32,180,1024].
    #[arg(long, value_delimiter = ',', value_parser = clap::value_parser!(u32).range(1..))]
    sizes: Vec<u32>,
    /// A colour behind the icon's mark: #rgb, #rrggbb, #rrggbbaa, white or black.
    #[arg(long, value_name = "COLOR", value_parser = img::color)]
    bg: Option<image::Rgba<u8>>,
    /// The margin around the icon's mark, as a share of the side: 0 or more, under 0.5.
    #[arg(long, value_name = "RATIO", value_parser = pad)]
    pad: Option<f64>,
    /// Exit 1 when a file is larger than this many KB; 0 turns the preset's limit off.
    #[arg(long, value_name = "KB")]
    max_kb: Option<u64>,
    /// The output file, or a directory for several [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// A JSON array of objects, each an image to make: `out`, its file name without an
    /// extension, and its parameters.
    #[arg(long, value_name = "JSON")]
    batch: Option<PathBuf>,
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
        Some(Preset::Og) => Defaults { format: Format::Png8, max_kb: 250, ..base },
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
            format: Format::Webp(Some(86)),
            selector: Some(FIRST),
            ..base
        },
        None | Some(Preset::Icons) => base,
    }
}

/// The icon sides drawn from one square SVG without `--sizes`.
const ICON_SIZES: &[u32] = &[16, 32, 180, 1024];

/// The file name of the icon with `side` pixels.
fn icon_name(side: u32) -> String {
    match side {
        180 => "apple-touch-icon".into(),
        16 | 32 | 48 => format!("favicon-{side}"),
        side => format!("icon-{side}"),
    }
}

fn pad(text: &str) -> Result<f64, String> {
    match text.parse::<f64>() {
        Ok(pad) if (0.0..0.5).contains(&pad) => Ok(pad),
        _ => Err(format!("{text}: use a ratio of 0 or more and under 0.5, such as 0.19")),
    }
}

/// How icons are drawn: their sides, the colour behind the mark and the margin around it.
struct Icons {
    sizes: Vec<u32>,
    bg: Option<image::Rgba<u8>>,
    pad: f64,
}

#[derive(Clone)]
struct Param {
    dark: bool,
    key: String,
    value: String,
}

fn param(text: &str) -> Result<Param, String> {
    let (key, value) = text.split_once('=').ok_or_else(|| format!("{text}: use K=V"))?;
    named_param(key, value.into()).map_err(|problem| format!("{text}: {problem}"))
}

/// A parameter from its name, `dark:` first for the dark version only, and its value.
fn named_param(key: &str, value: String) -> Result<Param, String> {
    let (dark, key) = key.strip_prefix("dark:").map_or((false, key), |key| (true, key));
    if key.is_empty() {
        return Err("the name is empty".into());
    }
    if key.contains('=') {
        return Err(format!("the name {key:?} has ="));
    }
    Ok(Param { dark, key: key.into(), value })
}

/// The parameters of one version: the shared ones, with the `dark:` ones over them when dark.
fn values(params: &[Param], dark: bool) -> Vec<(String, String)> {
    let mut values: Vec<(String, String)> = Vec::new();
    let shared = params.iter().filter(|param| !param.dark);
    for param in shared.chain(params.iter().filter(|param| param.dark && dark)) {
        values.retain(|(key, _)| *key != param.key);
        values.push((param.key.clone(), param.value.clone()));
    }
    values
}

/// One image to make: its name, empty for the template's own, and its parameters.
struct Job {
    name: String,
    params: Vec<Param>,
}

/// One image before it is written: the file name, or its suffix after the template's name, the
/// pixels, the file Chromium encoded when kit cannot, and the size in CSS pixels.
struct Drawn {
    name: String,
    whole: bool,
    image: DynamicImage,
    encoded: Option<Vec<u8>>,
    css: (u32, u32),
    warnings: Vec<String>,
}

impl Drawn {
    fn new(name: String, image: DynamicImage, css: (u32, u32), warnings: Vec<String>) -> Drawn {
        Drawn { whole: false, name, image, encoded: None, css, warnings }
    }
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
    // Chromium would only fail on it after starting, with net::ERR_ACCESS_DENIED.
    if let Err(error) = std::fs::File::open(template) {
        return Err(usage(format!("{}: {error}", template.display())));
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
    browser::check_dpr(Some(dpr))?;
    let named = args.out.as_deref().map(Format::of_path).transpose()?.flatten();
    let mut format = Format::choose(args.format, named, preset.format)?;
    let max_kb = args.max_kb.unwrap_or(preset.max_kb);
    if args.preset != Some(Preset::Icons)
        && (!args.sizes.is_empty() || args.bg.is_some() || args.pad.is_some())
    {
        return Err(usage("--sizes, --bg and --pad are for --preset icons"));
    }
    // Chromium encodes an HTML template's lossy WebP; ffmpeg encodes an SVG's. Without it the
    // card preset's own lossy WebP falls back to lossless, and a --format asked for exits 3.
    let mut notes = Vec::new();
    if let (Format::Webp(Some(_)), true) = (format, svg) {
        match img::webp_ffmpeg() {
            Err(_) if args.format.is_none() => {
                notes.push("lossless WebP: no ffmpeg with libwebp for lossy".to_owned());
                format = Format::Webp(None);
            }
            found => _ = found?,
        }
    }
    let jobs = match &args.batch {
        Some(_) if args.preset == Some(Preset::Icons) => {
            return Err(usage("--preset icons names its files itself: drop --batch"));
        }
        Some(_) if named.is_some() => {
            return Err(usage("--batch writes several files: --out takes a directory"));
        }
        Some(batch) => read_batch(batch, &args.params)?,
        None => vec![Job { name: String::new(), params: args.params.clone() }],
    };
    let drawn = match (args.preset, svg) {
        (Some(Preset::Icons), false) => return Err(usage("--preset icons draws an SVG")),
        (Some(Preset::Icons), true) if named.is_some() => {
            return Err(usage("--preset icons writes several files: --out takes a directory"));
        }
        (Some(Preset::Icons), true) => {
            if args.width.is_some()
                || args.height.is_some()
                || args.dpr.is_some()
                || !args.scheme.is_empty()
                || args.selector.is_some()
            {
                return Err(usage(
                    "--preset icons takes its sides from --sizes: --width, --height, --dpr, \
                     --scheme and --selector do not apply; the dark set comes from the SVG's \
                     prefers-color-scheme style or --param dark:K=V",
                ));
            }
            let sizes = match args.sizes.is_empty() {
                true => ICON_SIZES.to_vec(),
                false => args.sizes.clone(),
            };
            let settings = Icons { sizes, bg: args.bg, pad: args.pad.unwrap_or(0.0) };
            icons(template, &args.params, &settings, format)?
        }
        (_, true) => {
            if !args.scheme.is_empty() || args.selector.is_some() || args.height.is_some() {
                return Err(usage(
                    "--scheme, --selector and --height are for HTML; an SVG's dark version \
                     comes from its prefers-color-scheme style or --param dark:K=V",
                ));
            }
            let mut drawn = Vec::new();
            for job in &jobs {
                let made = draw_svg(template, &job.params, args.width, dpr, format);
                drawn.extend(named_after(job, made)?);
            }
            drawn
        }
        (_, false) => capture_html(ctx, &args, &jobs, &preset, dpr, format)?,
    };
    for drawn in &drawn {
        img::check_size(drawn.image.width(), drawn.image.height(), format)?;
    }
    let mut files = Vec::new();
    let out = args.out.as_deref();
    let paths = output_paths(ctx, template, out, named.is_some(), &args.params, &drawn, format)?;
    if let Some(path) = repeated(&paths) {
        return Err(usage(format!("two images would be written to {}", path.display())));
    }
    let mut over = Vec::new();
    // The files written before a failed save are on disk, so they are listed too.
    let mut failure = None;
    for (drawn, path) in drawn.into_iter().zip(paths) {
        let saved = match &drawn.encoded {
            Some(bytes) => {
                img::write_file(&path, |mut file| Ok(file.write_all(bytes)?)).map(|bytes| {
                    let (width, height) = (drawn.image.width(), drawn.image.height());
                    FileResult {
                        path: path.clone(),
                        width,
                        height,
                        bytes,
                        warnings: Vec::new(),
                        timings: None,
                    }
                })
            }
            None => img::save(&drawn.image, &path, format),
        };
        let mut file = match saved {
            Ok(file) => file,
            Err(error) => {
                failure = Some(error);
                break;
            }
        };
        file.warnings = drawn.warnings;
        file.warnings.extend(notes.iter().cloned());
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
        return Err(crate::output::found(format!("over {max_kb} KB: {}", over.join(", "))));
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

/// The images of `--batch`: a JSON array of objects, each with `out`, the file's name without
/// its extension, and parameters that go over the `--param` ones.
fn read_batch(path: &Path, params: &[Param]) -> Result<Vec<Job>> {
    let wrong = |problem: String| usage(format!("{}: {problem}", path.display()));
    let text = std::fs::read_to_string(path).map_err(|error| wrong(error.to_string()))?;
    let items: Vec<serde_json::Map<String, serde_json::Value>> = serde_json::from_str(&text)
        .map_err(|error| wrong(format!("not an array of objects: {error}")))?;
    let mut jobs: Vec<Job> = Vec::new();
    for (number, item) in (1..).zip(items) {
        let (mut name, mut params) = (None, params.to_vec());
        for (key, value) in item {
            let value = match value {
                serde_json::Value::String(text) => text,
                serde_json::Value::Number(_) | serde_json::Value::Bool(_) => value.to_string(),
                _ => return Err(wrong(format!("item {number}: {key} is not text or a number"))),
            };
            if key == "out" {
                name = Some(value);
                continue;
            }
            let param = named_param(&key, value);
            params.push(param.map_err(|error| wrong(format!("item {number}: {key}: {error}")))?);
        }
        let name = name.ok_or_else(|| wrong(format!("item {number} has no out")))?;
        let plain = Path::new(&name).components().all(|part| matches!(part, Component::Normal(_)));
        // An extension kit refuses to write, such as .gif, counts too.
        let extension = !matches!(Format::of_path(Path::new(&name)), Ok(None));
        if name.is_empty() || name.ends_with('/') || !plain || extension {
            let problem = "a relative file name without .. or an extension";
            return Err(wrong(format!("item {number}: out {name:?} is not {problem}")));
        }
        if jobs.iter().any(|job| job.name == name) {
            return Err(wrong(format!("two items have out {name:?}")));
        }
        jobs.push(Job { name, params });
    }
    if jobs.is_empty() {
        return Err(wrong("the array is empty".into()));
    }
    Ok(jobs)
}

/// The images of a `--batch` job, named after its `out`.
fn named_after(job: &Job, made: Result<Vec<Drawn>>) -> Result<Vec<Drawn>> {
    if job.name.is_empty() {
        return made;
    }
    let mut drawn = made.with_context(|| job.name.clone())?;
    for drawn in &mut drawn {
        drawn.name = format!("{}{}", job.name, drawn.name);
        drawn.whole = true;
    }
    Ok(drawn)
}

/// The SVG source as one scheme shows it. resvg skips `@media`, so each `@media` rule on
/// `prefers-color-scheme` is unwrapped when it names the scheme and dropped when it does not.
/// `None` when the source has no such rule.
fn scheme_source(source: &str, dark: bool) -> Option<String> {
    let wanted = if dark { "prefers-color-scheme:dark" } else { "prefers-color-scheme:light" };
    let (mut styled, mut rest, mut found) = (String::with_capacity(source.len()), source, false);
    while let Some(start) = rest.find("@media") {
        let Some(open) = rest[start..].find('{').map(|open| start + open) else { break };
        let mut depth = 0;
        let close = rest[open..].char_indices().find_map(|(at, c)| {
            depth += match c {
                '{' => 1,
                '}' => -1,
                _ => 0,
            };
            (depth == 0).then_some(open + at)
        });
        let Some(close) = close else { break };
        let condition: String = rest[start + "@media".len()..open]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .to_ascii_lowercase();
        styled.push_str(&rest[..start]);
        if !condition.contains("prefers-color-scheme:") {
            styled.push_str(&rest[start..=close]);
        } else if condition.contains(wanted) {
            styled.push_str(&rest[open + 1..close]);
        }
        found |= condition.contains("prefers-color-scheme:");
        rest = &rest[close + 1..];
    }
    styled.push_str(rest);
    found.then_some(styled)
}

/// The filled sources of an SVG template: the light version, and a dark one, suffixed `-dark`,
/// when its style has a `prefers-color-scheme` rule or a `dark:` parameter is given.
fn versions(source: &str, params: &[Param]) -> Result<Vec<(&'static str, String)>> {
    let mut versions = Vec::new();
    for (dark, suffix) in [(false, ""), (true, "-dark")] {
        let styled = scheme_source(source, dark);
        if dark && styled.is_none() && !params.iter().any(|param| param.dark) {
            break;
        }
        let source = styled.as_deref().unwrap_or(source);
        versions.push((suffix, fill_svg(source, &values(params, dark))?));
    }
    Ok(versions)
}

/// The SVG drawn at `width` CSS pixels, or its own size, times `dpr`, in each of its versions.
fn draw_svg(
    path: &Path,
    params: &[Param],
    width: Option<u32>,
    dpr: f64,
    format: Format,
) -> Result<Vec<Drawn>> {
    let mut drawn = Vec::new();
    for (suffix, filled) in versions(&read_svg(path)?, params)? {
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
        drawn.push(Drawn::new(suffix.into(), image, css, Vec::new()));
    }
    Ok(drawn)
}

/// The icon files from a square SVG, in each of its versions: the mark (1 − 2·pad) of the side,
/// centred, over the background. iOS fills the transparent pixels of a home-screen icon with
/// black, so the 180 px one warns about them unless an opaque background or JPEG fills them.
fn icons(path: &Path, params: &[Param], settings: &Icons, format: Format) -> Result<Vec<Drawn>> {
    let opaque = matches!(format, Format::Jpeg(_));
    let mut drawn: Vec<Drawn> = Vec::new();
    for (suffix, filled) in versions(&read_svg(path)?, params)? {
        for &side in &settings.sizes {
            let mut warnings = Vec::new();
            let first = drawn.is_empty();
            let mark = (f64::from(side) * (1.0 - 2.0 * settings.pad)).round().max(1.0) as u32;
            let image = img::draw_svg(path, filled.as_bytes(), |width, height| {
                if first && (width - height).abs() > 0.01 {
                    warnings.push(format!("the SVG is {width}x{height}, stretched to a square"));
                }
                img::check_size(side, side, format)?;
                Ok((mark, mark))
            })?;
            let mut canvas = image::RgbaImage::new(side, side);
            let at = i64::from((side - mark) / 2);
            image::imageops::replace(&mut canvas, &image, at, at);
            let image = match settings.bg {
                Some(bg) => img::flatten(&DynamicImage::ImageRgba8(canvas), bg),
                None => DynamicImage::ImageRgba8(canvas),
            };
            let name = icon_name(side);
            let transparent =
                || image.as_rgba8().is_some_and(|image| image.pixels().any(|p| p[3] < u8::MAX));
            if name == "apple-touch-icon" && !opaque && transparent() {
                warnings.push("transparent pixels, which iOS shows black".into());
            }
            let mut icon = Drawn::new(format!("{name}{suffix}"), image, (side, side), warnings);
            icon.whole = true;
            drawn.push(icon);
        }
    }
    Ok(drawn)
}

/// Captures the HTML template for each job in each scheme once it is ready, all in one browser:
/// network idle, `window.ready` and fonts. The parameters reach the page as its query string
/// and as `window.KIT_PARAMS`.
fn capture_html(
    ctx: &Ctx,
    args: &Args,
    jobs: &[Job],
    preset: &Defaults,
    dpr: f64,
    format: Format,
) -> Result<Vec<Drawn>> {
    let (width, height) =
        (args.width.unwrap_or(preset.width), args.height.unwrap_or(preset.height));
    browser::check_sizes(&[width], height)?;
    // A `dark:` parameter, from --param or a --batch item, adds the dark version, as it does
    // for an SVG.
    let dark = jobs.iter().flat_map(|job| &job.params).any(|param| param.dark);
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
    let timeout = Duration::from_secs(args.timeout);
    // The [page] settings are for the project's pages, which a template is not.
    let setup = page::setup(None, None, &page::clock::Time::default())?;
    let chromium = tools::chromium().map_err(missing)?;
    let url = served(ctx, &args.template)?;
    let slot = slot::browser(timeout)?;
    let drawn = browser::run(&chromium.path, timeout, &[], async |browser| {
        let mut drawn = Vec::new();
        for job in jobs {
            let made = async || {
                let mut made = Vec::new();
                for &scheme in &schemes {
                    let dark = scheme == Scheme::Dark;
                    let load = template_load(&setup, &url, &job.params, dark, timeout)?;
                    let view = View::new(width, height, Some(dpr), false, dark);
                    // The visit's own deadline: window.ready gets what the load leaves of it.
                    let deadline = Instant::now() + timeout;
                    let visit = page::visit(browser, &load, view, async |page| {
                        capture(page, selector, view, format, deadline).await
                    });
                    let visit = visit.await.with_context(|| if dark { "dark" } else { "light" })?;
                    let ((bytes, css, late), mut warnings) = (visit.value, visit.warnings);
                    warnings.extend(late);
                    warnings.extend(visit.errors);
                    let image =
                        image::load_from_memory(&bytes).context("decoding the screenshot")?;
                    let name = if dark { "-dark" } else { "" };
                    let mut one = Drawn::new(name.into(), image, css, warnings);
                    one.encoded = matches!(format, Format::Webp(Some(_))).then_some(bytes);
                    made.push(one);
                }
                anyhow::Ok(made)
            };
            drawn.extend(named_after(job, made().await)?);
        }
        anyhow::Ok(drawn)
    })?;
    drop(slot);
    drawn
}

/// The template's URL on kit's server in this process, on 127.0.0.1. The server serves the
/// repository the template lies in, so links to `../` resolve and its stylesheets are
/// same-origin, or the template's folder outside a repository. The URL keeps the template's own
/// name, so a symlinked template finds its links next to the link. A page on http:// cannot
/// load `file://` URLs, which file:// pages could.
fn served(ctx: &Ctx, template: &Path) -> Result<url::Url> {
    let unread = |error: std::io::Error| usage(format!("{}: {error}", template.display()));
    let file = absolute(&std::env::current_dir()?.join(template));
    let real = file.canonicalize().map_err(unread)?;
    let folder = file.parent().unwrap_or(Path::new("/")).canonicalize().map_err(unread)?;
    let link = folder.join(file.file_name().unwrap_or_default());
    let top =
        |project: &Project| project.worktree.as_deref().and_then(|top| top.canonicalize().ok());
    let holds = |top: &PathBuf| folder.starts_with(top);
    let repo = match ctx.project.as_ref().and_then(top).filter(holds) {
        Some(top) => Some(top),
        None => Project::find(&folder).as_ref().and_then(top).filter(holds),
    };
    let root = repo.unwrap_or_else(|| folder.clone());
    if !real.starts_with(&root) {
        let (template, root) = (template.display(), root.display());
        return Err(usage(format!("{template} is a link out of {root}, which kit serves")));
    }
    let page = link.strip_prefix(&root).unwrap_or(&link).to_path_buf();
    let parts: Vec<String> = page.iter().map(|part| part.to_string_lossy().into_owned()).collect();
    let options = serve::Options { css: None, hide_dotfiles: true, quiet: true, page: Some(page) };
    let port = serve::styled(&root, options)?;
    let mut url = url::Url::parse(&format!("http://127.0.0.1:{port}/"))?;
    let no_path = || anyhow!("{}: no path", file.display());
    url.path_segments_mut().map_err(|()| no_path())?.clear().extend(parts);
    Ok(url)
}

/// How the template opens with the parameters of one version.
fn template_load(
    setup: &Setup,
    url: &url::Url,
    params: &[Param],
    dark: bool,
    timeout: Duration,
) -> Result<Load> {
    let values = values(params, dark);
    let mut url = url.clone();
    if !values.is_empty() {
        url.query_pairs_mut().extend_pairs(&values);
    }
    let object: serde_json::Map<String, serde_json::Value> =
        values.into_iter().map(|(key, value)| (key, value.into())).collect();
    let mut setup = setup.clone();
    setup.scripts.push(format!("window.KIT_PARAMS = {};", serde_json::Value::from(object)));
    Ok(Load {
        url: url.into(),
        wait_for: None,
        wait_js: None,
        settle: page::Settle::Pause(page::PAUSE),
        timeout,
        setup,
    })
}

/// Waits for `window.ready` (a promise, or a function that returns one) and the fonts it adds,
/// then takes the element or the viewport as PNG, or as lossy WebP, transparent where the
/// template paints no background, as an SVG is. Returns the bytes, the size in CSS pixels and
/// the warnings.
async fn capture(
    page: &Page,
    selector: Option<&str>,
    view: View,
    format: Format,
    deadline: Instant,
) -> Result<(Vec<u8>, (u32, u32), Vec<String>), Stop> {
    // A page that never goes idle has used the timeout up; window.ready still gets 5 s, as
    // fonts do.
    let left = || deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(5));
    let status = evaluate::<i64>(page, STATUS.into()).await?;
    if status != 0 && !(200..300).contains(&status) {
        return Err(Stop::Failed(anyhow!("the template answered {status}")));
    }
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
            (Clip { x: 0.0, y: 0.0, width, height }, true)
        }
    };
    let css = (clip.width as u32, clip.height as u32);
    let clear = Rgba { r: 0, g: 0, b: 0, a: Some(0.0) };
    page.cdp()?.execute(SetDefaultBackgroundColorOverrideParams { color: Some(clear) }).await?;
    let (format, quality) = match format {
        Format::Webp(Some(quality)) => (CaptureScreenshotFormat::Webp, Some(i64::from(quality))),
        _ => (CaptureScreenshotFormat::Png, None),
    };
    let params = CaptureScreenshotParams {
        format: Some(format),
        quality,
        clip: Some(Viewport::from(clip)),
        capture_beyond_viewport: Some(!fits),
        ..Default::default()
    };
    let data = page.cdp()?.execute(params).await?.result.data;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(AsRef::<str>::as_ref(&data))
        .map_err(|error| Stop::Failed(anyhow!("decoding the screenshot: {error}")))?;
    Ok((bytes, css, warnings))
}

/// The HTTP status of the template's document; 0 when the browser has none.
const STATUS: &str = "performance.getEntriesByType('navigation')[0]?.responseStatus || 0";

const READY: &str = "(async () => {
  window.KIT_LOADING = new Set([...document.fonts].filter(font => font.status === 'loading'));
  const ready = window.ready;
  if (typeof ready === 'function') await ready(window.KIT_PARAMS);
  else await ready;
  return true;
})()";

/// Eight hex digits of FNV-1a over the parameters' last values, sorted; None without any.
fn params_hash(params: &[Param]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for param in params.iter().rev() {
        let key = format!("{}{}=", if param.dark { "dark:" } else { "" }, param.key);
        if !lines.iter().any(|line| line.starts_with(&key)) {
            lines.push(format!("{key}{}", param.value));
        }
    }
    lines.sort();
    let hash = crate::dev::fnv1a(lines.join("\0").as_bytes()) as u32;
    (!lines.is_empty()).then(|| format!("{hash:08x}"))
}

/// The first path that names the same file as an earlier one: `a//b` is `a/b`, and on the Mac's
/// case-insensitive disk `Post` is `post`.
fn repeated(paths: &[PathBuf]) -> Option<&PathBuf> {
    let key = |path: &PathBuf| {
        let path: PathBuf = path.components().collect();
        let path = path.to_string_lossy().into_owned();
        if cfg!(target_os = "macos") { path.to_lowercase() } else { path }
    };
    let mut seen = std::collections::HashSet::new();
    paths.iter().find(|path| !seen.insert(key(path)))
}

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
/// Icons and `--batch` images keep their names; other images are named after the template, and
/// without `--out` also after a hash of the parameters, so renders with other values keep theirs.
fn output_paths(
    ctx: &Ctx,
    template: &Path,
    out: Option<&Path>,
    named: bool,
    params: &[Param],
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
    let stem = match (out, params_hash(params)) {
        (None, Some(hash)) => format!("{stem}-{hash}"),
        _ => stem,
    };
    // A named --out keeps its own extension, .jpeg or .PNG as given.
    let extension = match out.and_then(Path::extension) {
        Some(extension) if named => extension.to_string_lossy().into_owned(),
        _ => format.extension().to_owned(),
    };
    let paths = drawn.iter().map(|drawn| {
        let name = if drawn.whole { drawn.name.clone() } else { format!("{stem}{}", drawn.name) };
        dir.join(format!("{name}.{extension}"))
    });
    Ok(paths.collect())
}
