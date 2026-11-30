//! `kit img`: image operations inside the binary, so agents need no Pillow, ImageMagick, sharp
//! or sips.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, Rgb, RgbImage, Rgba};
use serde::Serialize;

use crate::output::{FileResult, missing, print_files, print_json, size, usage};
use crate::project::{default_out, uid};
use crate::{Ctx, doctor, film};

mod dirs;
mod level;
mod sheet;
mod stats;
mod svg;

pub use sheet::{Capture, SheetArgs, capture_sheet, draw_sheet};
pub use svg::{draw_source as draw_svg, is_svg, size as svg_size};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the dimensions and size of each image.
    Info {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Cut a box out of images, and with --sheet lay the crops out under their names.
    Crop(CropArgs),
    /// Scale images: nearest-neighbour to enlarge icons up to 64 px, smooth otherwise.
    Zoom(ZoomArgs),
    /// Cut tall images into strips.
    Slice(SliceArgs),
    /// Compare two images or two folders, draw where they differ and exit 1 when they do.
    Diff(DiffArgs),
    /// Write images in another format.
    Convert(ConvertArgs),
    /// Lay images out in a grid, each under its label.
    Sheet(SheetArgs),
    /// Print the content box, coverage, mean luma and main colours of images, and pixels.
    Stats(stats::StatsArgs),
    /// Bring images to a mean luma: blend darker ones toward a colour, darken lighter ones.
    Level(level::LevelArgs),
}

#[derive(clap::Args)]
pub struct CropArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// A box in pixels; repeat for more, which take NAME-crop-1, NAME-crop-2 … of each file.
    #[arg(long = "box", value_name = "X,Y,W,H", value_parser = four::<u32>)]
    #[arg(required_unless_present = "frac")]
    area: Vec<[u32; 4]>,
    /// A box in fractions of the image, from 0 to 1; repeat for more, after the --box ones.
    #[arg(long, value_name = "X,Y,W,H", value_parser = four::<f64>)]
    frac: Vec<[f64; 4]>,
    /// Enlarge each crop this many times, with the filter of zoom.
    #[arg(long, value_name = "N")]
    zoom: Option<f64>,
    /// nearest or smooth (Lanczos) for --zoom [default: nearest for a crop up to 64 px].
    #[arg(long, requires = "zoom")]
    filter: Option<Filter>,
    /// Flatten onto this colour: #rgb, #rrggbb, #rrggbbaa, white or black.
    #[arg(long, value_parser = color)]
    bg: Option<Rgba<u8>>,
    /// Also lay the crops out on a sheet, a row for each file, each crop under its name:
    /// crop-sheet.png beside them, or the file --out names, with the crops beside it.
    #[arg(long)]
    sheet: bool,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct ZoomArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// The scale factor, such as 8 or 0.5.
    #[arg(long, required_unless_present = "width", conflicts_with = "width")]
    scale: Option<f64>,
    /// The widths to scale to, comma-separated, keeping the aspect ratio.
    #[arg(long, value_delimiter = ',', value_parser = clap::value_parser!(u32).range(1..))]
    width: Vec<u32>,
    /// nearest or smooth (Lanczos) [default: nearest to enlarge an image up to 64 px].
    #[arg(long)]
    filter: Option<Filter>,
    /// Flatten onto this colour: #rgb, #rrggbb, #rrggbbaa, white or black.
    #[arg(long, value_parser = color)]
    bg: Option<Rgba<u8>>,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum Filter {
    Nearest,
    Smooth,
}

#[derive(clap::Args)]
pub struct SliceArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// The height of a strip in pixels.
    #[arg(long, default_value_t = 2400, value_parser = clap::value_parser!(u32).range(1..))]
    height: u32,
    /// Pixels each strip repeats from the one before.
    #[arg(long, default_value_t = 0)]
    overlap: u32,
    /// Scale each strip, such as 0.5.
    #[arg(long)]
    scale: Option<f64>,
    /// The output directory, or a file name the strips take with -part1, -part2…
    #[arg(long)]
    out: Option<PathBuf>,
}

/// The default `--threshold` of `kit img diff`.
const THRESHOLD: u8 = 24;

#[derive(clap::Args)]
pub struct DiffArgs {
    /// An image, or a folder whose images are paired with B's by relative path.
    a: PathBuf,
    b: PathBuf,
    /// The largest channel difference, 0 to 255, that still counts as the same.
    #[arg(long, default_value_t = THRESHOLD)]
    threshold: u8,
    /// The file or directory for the picture of the difference; for folders, the directory of
    /// the pictures and the sheet [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(clap::Args)]
pub struct ConvertArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// png, png8 (256 colours), jpeg with an optional quality such as jpeg:70, webp
    /// (lossless) or webp:QUALITY (lossy, through ffmpeg).
    #[arg(long)]
    format: Format,
    /// Widths to scale to, comma-separated; each result is NAME-WIDTH, and a width above an
    /// image's own is skipped.
    #[arg(long, value_delimiter = ',', value_parser = clap::value_parser!(u32).range(1..))]
    width: Vec<u32>,
    /// Flatten onto this colour: #rgb, #rrggbb, #rrggbbaa, white or black.
    #[arg(long, value_parser = color)]
    bg: Option<Rgba<u8>>,
    /// Keep a result that is not older than its input.
    #[arg(long)]
    fresh: bool,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// An image format kit writes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Png,
    /// PNG with a palette of 256 colours, dithered.
    Png8,
    Jpeg(u8),
    /// WebP, lossless without a quality; ffmpeg's libwebp encodes the lossy one.
    Webp(Option<u8>),
}

impl FromStr for Format {
    type Err = String;

    fn from_str(text: &str) -> Result<Format, String> {
        let (name, quality) = text.split_once(':').map_or((text, None), |(n, q)| (n, Some(q)));
        match (name.to_ascii_lowercase().as_str(), quality) {
            ("png", None) => Ok(Format::Png),
            ("png8", None) => Ok(Format::Png8),
            ("webp", None) => Ok(Format::Webp(None)),
            ("jpeg" | "jpg", None) => Ok(Format::Jpeg(80)),
            ("jpeg" | "jpg" | "webp", Some(quality)) => match quality.parse() {
                Ok(quality @ 1..=100) if name.eq_ignore_ascii_case("webp") => {
                    Ok(Format::Webp(Some(quality)))
                }
                Ok(quality @ 1..=100) => Ok(Format::Jpeg(quality)),
                _ => Err(format!("the quality must be 1 to 100, not {quality}")),
            },
            ("png" | "png8", Some(_)) => Err(format!("{text}: PNG takes no quality")),
            _ => Err(format!("{text}: use png, png8, jpeg, jpeg:QUALITY, webp or webp:QUALITY")),
        }
    }
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Png | Format::Png8 => "png",
            Format::Jpeg(_) => "jpg",
            Format::Webp(_) => "webp",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Format::Png | Format::Png8 => "PNG",
            Format::Jpeg(_) => "JPEG",
            Format::Webp(_) => "WebP",
        }
    }

    /// The most pixels the format holds on a side.
    fn max_side(self) -> u32 {
        match self {
            Format::Png | Format::Png8 => u32::MAX,
            Format::Jpeg(_) => 65_535,
            // Lossy WebP stores a side in 14 bits, lossless stores the side less one.
            Format::Webp(Some(_)) => 16_383,
            Format::Webp(None) => 16_384,
        }
    }

    /// The format a file name asks for: `None` without an image extension, an error for one kit
    /// does not write.
    pub fn of_path(path: &Path) -> Result<Option<Format>> {
        let extension = path.extension().and_then(|extension| extension.to_str());
        match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("png") => Ok(Some(Format::Png)),
            Some("jpg" | "jpeg") => Ok(Some(Format::Jpeg(80))),
            Some("webp") => Ok(Some(Format::Webp(None))),
            Some("gif" | "avif" | "bmp" | "tif" | "tiff" | "svg" | "svgz") => {
                Err(usage(format!("{}: kit writes .png, .jpg or .webp", path.display())))
            }
            _ => Ok(None),
        }
    }

    /// The format of a result: the one a flag asks for, which must match the extension of
    /// `--out`; else the one that extension names; else `fallback`. A fallback of the
    /// extension's format wins over it, so a JPEG keeps its quality.
    pub fn choose(
        asked: Option<Format>,
        named: Option<Format>,
        fallback: Format,
    ) -> Result<Format> {
        match (asked, named) {
            (Some(asked), Some(named)) if asked.extension() != named.extension() => {
                Err(usage("--format does not match the extension of --out"))
            }
            (Some(asked), _) => Ok(asked),
            (None, Some(named)) if named.extension() != fallback.extension() => Ok(named),
            (None, _) => Ok(fallback),
        }
    }
}

/// Parses `X,Y,W,H`.
pub fn four<T: FromStr>(text: &str) -> Result<[T; 4], String> {
    numbers(text)
}

/// Parses N comma-separated numbers: `X,Y`, or `X,Y,W,H` for four.
pub fn numbers<T: FromStr, const N: usize>(text: &str) -> Result<[T; N], String> {
    let form = ["X", "Y", "W", "H"]
        .get(..N)
        .map_or_else(|| format!("{N} numbers"), |names| names.join(","));
    let wrong = || format!("{text}: use {form}");
    let parts: Vec<T> = text
        .split(',')
        .map(|part| part.trim().parse().map_err(|_| wrong()))
        .collect::<Result<_, _>>()?;
    parts.try_into().map_err(|_| wrong())
}

/// Parses a colour: `#rgb`, `#rrggbb`, `#rrggbbaa`, `white` or `black`.
pub fn color(text: &str) -> Result<Rgba<u8>, String> {
    let wrong = || format!("{text}: use #rgb, #rrggbb, #rrggbbaa, white or black");
    match text.to_ascii_lowercase().as_str() {
        "white" => return Ok(Rgba([255, 255, 255, 255])),
        "black" => return Ok(Rgba([0, 0, 0, 255])),
        _ => {}
    }
    let hex = text.strip_prefix('#').ok_or_else(wrong)?;
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()
        .ok_or_else(wrong)?;
    let mut channels: Vec<u8> = match digits.len() {
        3 => digits.iter().map(|digit| digit * 17).collect(),
        6 | 8 => digits.chunks(2).map(|pair| pair[0] * 16 + pair[1]).collect(),
        _ => return Err(wrong()),
    };
    channels.resize(4, u8::MAX);
    Ok(Rgba(channels.try_into().expect("four channels")))
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Info { files } => info(ctx, &files),
        Command::Crop(args) => crop(ctx, args),
        Command::Zoom(args) => zoom(ctx, args),
        Command::Slice(args) => slice(ctx, args),
        Command::Diff(args) => diff(ctx, args),
        Command::Convert(args) => convert(ctx, args),
        Command::Sheet(args) => sheet::sheet(ctx, args),
        Command::Stats(args) => stats::stats(ctx, args),
        Command::Level(args) => level::level(ctx, args),
    }
}

fn info(ctx: &Ctx, files: &[PathBuf]) -> Result<()> {
    let mut results = Vec::new();
    for file in files {
        let Input { path, width, height, .. } = Input::open(file)?;
        let bytes = fs::metadata(&path)?.len();
        results.push(FileResult {
            path,
            width,
            height,
            bytes,
            warnings: Vec::new(),
            timings: None,
        });
    }
    print_files(ctx.json, &results)
}

/// The widest a crop is laid out on `crop --sheet`, as on the sheet of `diff DIR_A DIR_B`.
const CROP_SHEET_WIDTH: u32 = 720;

fn crop(ctx: &Ctx, args: CropArgs) -> Result<()> {
    let zoom = match args.zoom {
        Some(zoom) if zoom.is_finite() && zoom > 0.0 => zoom,
        Some(_) => return Err(usage("--zoom must be above 0")),
        None => 1.0,
    };
    let specs: Vec<Area> = (args.area.iter().map(|&area| Area::Pixels(area)))
        .chain(args.frac.iter().map(|&frac| Area::Fraction(frac)))
        .collect();
    // With `--sheet` a file `--out` names the sheet, and the crops go beside it; without it a
    // file `--out` for several crops is refused with the directory form.
    let mut sheet = None;
    let mut out = args.out.clone();
    if let Some(file) = args.out.as_deref()
        && let Some(format) = Format::of_path(file)?
    {
        if args.sheet {
            sheet = Some((shown(file)?, format));
            out = Some(parent(file));
        } else if args.files.len() > 1 || specs.len() > 1 {
            let shown = file.display();
            return Err(usage(format!(
                "several crops go to a directory: {}\nor add --sheet to lay them out on {shown}",
                out_dir_form(file, &args.files)
            )));
        }
    }
    let named_sheet = sheet.is_some();
    let out = out.as_deref();
    let (mut jobs, exact) = name_results(ctx, &args.files, out, "-crop", None, None)?;
    let names = distinct_names(&args.files)?;
    if jobs.len() > 1 {
        for (job, name) in jobs.iter_mut().zip(&names) {
            let file = format!("{}-crop.{}", name.replace('/', "-"), job.format.extension());
            job.path = parent(&job.path).join(file);
        }
    }
    // Every box and the sheet are checked and sized before anything is written. The jobs of a
    // file's boxes follow each other, so the file is decoded once.
    let mut crops = Vec::new();
    let mut labels = Vec::new();
    let several = args.files.len() > 1;
    for (job, name) in jobs.into_iter().zip(&names) {
        for (number, &spec) in specs.iter().enumerate() {
            let area = region(spec, &job.input, several)?;
            let side = |side: u32| scale_side(f64::from(side), zoom);
            let to = (side(area[2]), side(area[3]));
            check_size(to.0, to.1, job.format)?;
            let path = match specs.len() {
                1 => job.path.clone(),
                _ => numbered(&job.path, number + 1, job.format),
            };
            let mut crop = Job::new(job.input.clone(), path, job.format);
            crop.to = to;
            crop.area = Some(area);
            crops.push(crop);
            labels.push(match specs.len() {
                1 => name.clone(),
                _ => format!("{name} #{}", number + 1),
            });
        }
        // Crops of an earlier run that this one does not replace pass for its results.
        let next = match specs.len() {
            1 => numbered(&job.path, 1, job.format),
            count => numbered(&job.path, count + 1, job.format),
        };
        if !exact {
            // The single `NAME-crop` of an earlier one-box run passes for a result too.
            let single = (specs.len() > 1).then(|| stale_after(&job.path, "crops")).flatten();
            let last = crops.last_mut().expect("a file has a box");
            last.warnings.extend(stale_after(&next, "crops").into_iter().chain(single));
        }
    }
    check_paths(&crops, &[], exact)?;
    let (sheet, sheet_format) =
        sheet.unwrap_or_else(|| (parent(&crops[0].path).join("crop-sheet.png"), Format::Png));
    let key = |path: &Path| {
        let name = path.to_string_lossy();
        if cfg!(target_os = "macos") { name.to_lowercase() } else { name.into_owned() }
    };
    let replaced = |path: &&PathBuf| key(path) == key(&sheet) || same_file(path, &sheet);
    let paths = crops.iter().flat_map(|job| [&job.input.path, &job.path]);
    if let Some(path) = paths.filter(|_| args.sheet).find(replaced) {
        let path = path.display();
        return Err(usage(format!("{path}: the sheet would replace it; pass another --out")));
    }
    let layout = match args.sheet {
        true => crop_layout(&crops, specs.len(), &sheet, sheet_format, named_sheet)?,
        false => None,
    };
    let (filter, bg) = (args.filter, args.bg);
    // The SVG whose boxes are being drawn, parsed once for them.
    let mut tree: Option<(PathBuf, resvg::usvg::Tree)> = None;
    // The warning of each SVG whose boxes were cut from the raster, for its first result.
    let mut fallbacks: Vec<(PathBuf, String)> = Vec::new();
    let (mut files, mut failure) = write_all_lazy(&crops, None, |job, image| {
        let [x, y, w, h] = job.area.expect("crop gives each job its box");
        // An SVG enlarged without an asked filter has only its box drawn at the zoomed size, so
        // the crop is sharp, and is not drawn whole; it falls back to the raster, with a
        // warning, when that drawing fails. An SVG that does not parse fails as it would drawn
        // whole.
        let vector = job.input.svg.filter(|_| job.to != (w, h) && filter.is_none());
        if let Some(Svg { drawn, .. }) = vector {
            if tree.as_ref().is_none_or(|(path, _)| *path != job.input.path) {
                tree = Some((job.input.path.clone(), svg::parse(&job.input.path)?));
            }
            let parsed = &tree.as_ref().expect("parsed above").1;
            match svg::draw_region(parsed, drawn, [x, y, w, h], job.to) {
                Ok(region) => {
                    let cut = DynamicImage::ImageRgba8(region);
                    return Ok(Some(remake(job, &cut, filter, bg).unwrap_or(cut)));
                }
                Err(error) => {
                    if !fallbacks.iter().any(|(path, _)| *path == job.input.path) {
                        let warning = format!(
                            "{}: boxes cut from the raster, as drawing them from the vectors \
                             failed: {error:#}",
                            job.input.path.display()
                        );
                        fallbacks.push((job.input.path.clone(), warning));
                    }
                }
            }
        }
        let cut = image.get()?.crop_imm(x, y, w, h);
        Ok(Some(remake(job, &cut, filter, bg).unwrap_or(cut)))
    });
    // `files` holds the crops' results in their order, up to a failure.
    for (path, warning) in fallbacks {
        let first = crops.iter().zip(&mut files).find(|(job, _)| job.input.path == path);
        if let Some((_, file)) = first {
            file.warnings.push(warning);
        }
    }
    if let Some((sizes, layout)) = layout.filter(|_| failure.is_none()) {
        let inputs = files.iter().map(|file| Input::open(&file.path)).collect::<Result<_>>();
        let drawn = inputs.and_then(|inputs| {
            sheet::draw(inputs, &labels, &sizes, None, &layout, false, &sheet, sheet_format)
        });
        match drawn {
            Ok(file) => files.push(file),
            Err(error) => failure = Some(error),
        }
    }
    finish(ctx, (files, failure))
}

/// `path` with `-N` before its extension: `home-crop.png` is `home-crop-2.png`.
fn numbered(path: &Path, number: usize, format: Format) -> PathBuf {
    parent(path).join(format!("{}-{number}.{}", stem(path), format.extension()))
}

/// The sizes of the crops on a sheet and its layout.
type CropLayout = (Vec<(u32, u32)>, sheet::Layout);

/// The sizes of the crops of `jobs` on the sheet at `path` and its layout: a row for each file
/// of `per_file` crops, or four across when each file has one. Crops wider than
/// `CROP_SHEET_WIDTH` are scaled down to it, and all narrower until the sheet fits the pixel
/// limit, as on the sheet of `diff DIR_A DIR_B`, and `format`'s side. When it fits at
/// no width: an exit with 2 for a sheet `--out` names, else `None` with a warning.
fn crop_layout(
    jobs: &[Job],
    per_file: usize,
    path: &Path,
    format: Format,
    named: bool,
) -> Result<Option<CropLayout>> {
    let mut widest = CROP_SHEET_WIDTH;
    let cols = if per_file > 1 { per_file as u32 } else { 4 };
    loop {
        let size = |&(w, h): &(u32, u32)| match w > widest {
            true => (widest, scale_side(f64::from(h), f64::from(widest) / f64::from(w))),
            false => (w, h),
        };
        let sizes: Vec<_> = jobs.iter().map(|job| size(&job.to)).collect();
        let layout = sheet::Layout::new(&sizes, cols);
        let fits = !too_many_pixels(layout.width, layout.height)
            && layout.width.max(layout.height) <= format.max_side();
        if fits || widest <= 16 {
            if let Err(error) = check_size(layout.width, layout.height, format) {
                if named {
                    return Err(usage(format!("{}: {error:#}", path.display())));
                }
                eprintln!("kit: {} is not written: {error}", path.display());
                return Ok(None);
            }
            return Ok(Some((sizes, layout)));
        }
        widest = widest * 3 / 4;
    }
}

/// Names that tell `files` apart: the file name without its extension, or, when another file
/// has the same, with as many of its folders as it takes, as `before/home`.
fn distinct_names(files: &[PathBuf]) -> Result<Vec<String>> {
    let mut parts = Vec::new();
    for file in files {
        let path = shown(file)?;
        let folders = path.parent().into_iter().flat_map(Path::components);
        let mut own: Vec<String> = folders
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        own.push(stem(&path));
        parts.push(own);
    }
    let tail = |own: &[String], count: usize| {
        let name = own[own.len().saturating_sub(count)..].join("/");
        if cfg!(target_os = "macos") { name.to_lowercase() } else { name }
    };
    let name = |own: &Vec<String>| {
        let unique = |&count: &usize| {
            parts.iter().filter(|other| tail(other, count) == tail(own, count)).count() == 1
        };
        let count = (1..=own.len()).find(unique).unwrap_or(1);
        own[own.len() - count..].join("/")
    };
    Ok(parts.iter().map(name).collect())
}

/// A box as the user wrote it.
#[derive(Clone, Copy)]
enum Area {
    Pixels([u32; 4]),
    /// Fractions of the image, from 0 to 1.
    Fraction([f64; 4]),
}

/// The box `spec` asks for in `input`, refused when it is not inside it. With `several` inputs
/// the error names the input.
fn region(spec: Area, input: &Input, several: bool) -> Result<[u32; 4]> {
    let (width, height) = (input.width, input.height);
    let [x, y, w, h] = match spec {
        Area::Pixels(area) => area,
        Area::Fraction(frac) => {
            if frac.iter().any(|part| !(0.0..=1.0).contains(part)) {
                return Err(usage("--frac takes fractions from 0 to 1"));
            }
            // Rounding the edges rather than the sizes keeps a box that ends at 1 inside.
            let [fx, fy, fw, fh] = frac;
            let edge = |part: f64, side: u32| (part * f64::from(side)).round() as u32;
            let (left, top) = (edge(fx, width), edge(fy, height));
            let (right, bottom) = (edge(fx + fw, width), edge(fy + fh, height));
            [left, top, right.saturating_sub(left), bottom.saturating_sub(top)]
        }
    };
    let inside = u64::from(x) + u64::from(w) <= u64::from(width)
        && u64::from(y) + u64::from(h) <= u64::from(height);
    if w == 0 || h == 0 || !inside {
        let input = if several { format!("{}: ", input.path.display()) } else { String::new() };
        return Err(usage(format!(
            "{input}the box {x},{y} {w}x{h} is not inside the {width}x{height} image"
        )));
    }
    Ok([x, y, w, h])
}

fn zoom(ctx: &Ctx, args: ZoomArgs) -> Result<()> {
    let sizes: Vec<_> = match args.scale {
        Some(scale) if scale > 0.0 => vec![(format!("-x{scale}"), Some(Resize::Scale(scale)))],
        Some(_) => return Err(usage("--scale must be above 0")),
        None => args.width.iter().map(|&w| (format!("-w{w}"), Some(Resize::Width(w)))).collect(),
    };
    let Sized { jobs, exact, .. } =
        sized_jobs(ctx, &args.files, args.out.as_deref(), None, &sizes, true)?;
    check_paths(&jobs, &[], exact)?;
    let (filter, bg) = (args.filter, args.bg);
    finish(ctx, write_all(&jobs, None, |job, image| remake(job, image, filter, bg)))
}

/// How a result is scaled.
#[derive(Clone, Copy)]
enum Resize {
    Scale(f64),
    Width(u32),
}

/// The jobs of every input at every size of `sizes`, each with the suffix of its name, input by
/// input, so that `write_all` decodes a picture once for all its sizes. Unless `enlarge`, a
/// width above a picture's own is skipped with a warning, as folio's optimize-images.mjs skips
/// it. Each job's size is checked, and an SVG is drawn at it. Returns the jobs, the inputs every
/// width skipped, the warnings and whether `--out` named the file, as `Sized`.
fn sized_jobs(
    ctx: &Ctx,
    files: &[PathBuf],
    out: Option<&Path>,
    asked: Option<Format>,
    sizes: &[(String, Option<Resize>)],
    enlarge: bool,
) -> Result<Sized> {
    let (bases, exact) = name_results(ctx, files, out, "", asked, None)?;
    if exact && sizes.len() > 1 {
        return Err(usage(format!(
            "several widths go to a directory: {}",
            out_dir_form(out.expect("a named --out"), files)
        )));
    }
    let (mut jobs, mut skipped, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
    for (base, file) in bases.into_iter().zip(files) {
        let before = jobs.len();
        for (suffix, resize) in sizes {
            let input = &base.input;
            if let (Some(Resize::Width(to)), None, false) = (resize, input.svg, enlarge)
                && *to > input.width
            {
                let (path, width) = (input.path.display(), input.width);
                warnings.push(format!("{path}: {to} px is wider than the image, {width} px"));
                continue;
            }
            let to = match resize {
                Some(Resize::Scale(scale)) => input.scaled(*scale),
                Some(Resize::Width(width)) => input.at_width(*width),
                None => (input.width, input.height),
            };
            check_size(to.0, to.1, base.format)?;
            let path = match exact {
                true => base.path.clone(),
                false => parent(&base.path).join(format!(
                    "{}{suffix}.{}",
                    stem(file),
                    base.format.extension()
                )),
            };
            let mut job = Job::new(input.clone(), path, base.format);
            job.input.draw_at(to);
            job.to = to;
            jobs.push(job);
        }
        if jobs.len() == before {
            skipped.push(base.input);
        }
    }
    Ok(Sized { jobs, skipped, warnings, exact })
}

/// What `sized_jobs` plans.
struct Sized {
    jobs: Vec<Job>,
    /// The inputs every width skipped.
    skipped: Vec<Input>,
    /// A line for each skipped width.
    warnings: Vec<String>,
    /// Whether `--out` named the file.
    exact: bool,
}

/// The result of a job of `zoom`, `convert` or `crop` (of the cut box): the image at the
/// job's size, flattened onto `bg`, or `None` for the image as it is.
fn remake(
    job: &Job,
    image: &DynamicImage,
    filter: Option<Filter>,
    bg: Option<Rgba<u8>>,
) -> Option<DynamicImage> {
    let (to_width, to_height) = job.to;
    let resized = (image.dimensions() != job.to).then(|| {
        let filter = filter_for(image.dimensions(), to_width, filter);
        resize(image, to_width, to_height, filter)
    });
    match bg {
        Some(bg) => Some(flatten(resized.as_ref().unwrap_or(image), bg)),
        None => resized,
    }
}

/// `image` over a background of `bg`: opaque, unless `bg` is not.
pub(crate) fn flatten(image: &DynamicImage, bg: Rgba<u8>) -> DynamicImage {
    let mut rgba = image.to_rgba8();
    let [r, g, b, back] = bg.0.map(u32::from);
    for pixel in rgba.pixels_mut() {
        let front = u32::from(pixel[3]);
        // Alpha in 255ths of 255ths: the front's own and what the background adds below it.
        let (own, below) = (front * 255, back * (255 - front));
        let alpha = own + below;
        if alpha == 0 {
            continue;
        }
        for (channel, under) in pixel.0[..3].iter_mut().zip([r, g, b]) {
            *channel = ((u32::from(*channel) * own + under * below + alpha / 2) / alpha) as u8;
        }
        pixel[3] = ((alpha + 127) / 255) as u8;
    }
    if back == 255 {
        DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(rgba).to_rgb8())
    } else {
        DynamicImage::ImageRgba8(rgba)
    }
}

/// Nearest-neighbour to enlarge an image of up to 64 px, such as an icon, and Lanczos otherwise,
/// unless `asked` picks one.
pub fn filter_for((width, height): (u32, u32), to_width: u32, asked: Option<Filter>) -> FilterType {
    match asked {
        Some(Filter::Nearest) => FilterType::Nearest,
        Some(Filter::Smooth) => FilterType::Lanczos3,
        None if width.max(height) <= 64 && to_width > width => FilterType::Nearest,
        None => FilterType::Lanczos3,
    }
}

fn convert(ctx: &Ctx, args: ConvertArgs) -> Result<()> {
    let sizes: Vec<_> = match args.width.as_slice() {
        [] => vec![(String::new(), None)],
        widths => widths.iter().map(|&w| (format!("-{w}"), Some(Resize::Width(w)))).collect(),
    };
    let out = args.out.as_deref();
    let Sized { mut jobs, skipped, warnings, exact } =
        sized_jobs(ctx, &args.files, out, Some(args.format), &sizes, false)?;
    check_paths(&jobs, &skipped.iter().collect::<Vec<_>>(), exact)?;
    if args.fresh && jobs.iter().any(|job| same_file(&job.path, &job.input.path)) {
        return Err(usage("--fresh compares a result with its input: --out names the input"));
    }
    for job in &mut jobs {
        job.fresh = args.fresh;
    }
    let encodes = jobs.iter().any(|job| !job.fresh || fresh(job).is_none());
    if let (Format::Webp(Some(_)), true) = (args.format, encodes) {
        webp_ffmpeg()?;
    }
    for warning in &warnings {
        eprintln!("kit: warning: {warning}; skipped");
    }
    if jobs.is_empty() {
        print_files(ctx.json, &[])?;
        bail!("nothing written: every width is wider than its image");
    }
    finish(ctx, write_all(&jobs, None, |job, image| remake(job, image, None, args.bg)))
}

/// ffmpeg with the libwebp encoder, which writes lossy WebP; looked up once.
pub(crate) fn webp_ffmpeg() -> Result<PathBuf> {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    if let Some(ffmpeg) = FOUND.get() {
        return Ok(ffmpeg.clone());
    }
    let hint = doctor::install_hint("ffmpeg");
    let ffmpeg = film::video::program("ffmpeg").map_err(|_| {
        missing(format!(
            "no ffmpeg, which lossy WebP needs: {hint}; lossless --format webp works without it"
        ))
    })?;
    let mut command = Process::new(&ffmpeg);
    let encoders = film::video::run(command.args(["-hide_banner", "-encoders"]), None)
        .map_err(|error| missing(format!("{error:#}, so kit cannot encode lossy WebP")))?;
    let listed = String::from_utf8_lossy(&encoders.stdout);
    if !listed.lines().any(|line| line.split_whitespace().nth(1) == Some("libwebp")) {
        return Err(missing(format!(
            "{} has no libwebp encoder for lossy WebP: {hint}, or use webp for lossless",
            ffmpeg.display()
        )));
    }
    Ok(FOUND.get_or_init(|| ffmpeg).clone())
}

/// Writes `image` to `path` as lossy WebP at `quality` through ffmpeg's libwebp, with the effort
/// folio's sharp uses, keeping transparency. Returns the size written.
fn lossy_webp(image: &DynamicImage, path: &Path, quality: u8) -> Result<u64> {
    let ffmpeg = webp_ffmpeg()?;
    let (width, height) = image.dimensions();
    let raw = match image.as_rgba8() {
        Some(rgba) => rgba.as_raw().clone(),
        None => image.to_rgba8().into_raw(),
    };
    film::video::write_with(&ffmpeg, path, Some(raw), |command| {
        let size = format!("{width}x{height}");
        command.args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-i", "pipe:0"]);
        command.args(["-frames:v", "1", "-c:v", "libwebp", "-quality", &quality.to_string()]);
        command.args(["-compression_level", "6", "-f", "webp"]);
    })
}

fn slice(ctx: &Ctx, args: SliceArgs) -> Result<()> {
    if args.overlap >= args.height {
        return Err(usage("--overlap must be smaller than --height"));
    }
    if args.scale.is_some_and(|scale| scale.is_nan() || scale <= 0.0) {
        return Err(usage("--scale must be above 0"));
    }
    let (bases, _) = name_results(ctx, &args.files, args.out.as_deref(), "", None, None)?;
    let jobs = strip_jobs(bases, args.height, args.overlap, args.scale)?;
    check_paths(&jobs, &[], false)?;
    finish(ctx, write_all(&jobs, None, |job, image| cut_strip(job, image, args.scale)))
}

/// Cuts a capture `kit shot` has just written and listed last in `files` into strips of
/// `height` rows next to it, in its format, with the checks of `kit img slice`, and lists them
/// after it. `pixels` gives the capture's pixels, which are not read from its file again. A
/// capture that fits in one strip gets none.
pub fn slice_capture(
    path: &Path,
    height: u32,
    format: Format,
    pixels: impl FnOnce() -> Result<DynamicImage>,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let capture = files.last_mut().expect("the capture is listed");
    if capture.height <= height {
        capture.warnings.extend(stale_parts(path, 0, format));
        return Ok(());
    }
    cut_capture(path, pixels()?, height, format, files)
}

/// The longest side of an image kit makes for an agent to look at. Claude Code's Read keeps an
/// image whole up to 2000 px a side and Codex's image view up to 2048; kit leaves a margin.
pub const LOOK_SIDE: u32 = 1568;

/// The most 32 px patches in such an image: Codex keeps up to 2500, Claude Code up to 4784 of
/// 28 px.
const LOOK_PATCHES: u32 = 2400;

/// The tallest image `width` px wide (at most `LOOK_SIDE`) that keeps within the budget of
/// `LOOK_SIDE` and `LOOK_PATCHES`: 1568 for 1440, 1536 for 1568.
pub fn look_height(width: u32) -> u32 {
    (LOOK_PATCHES / width.div_ceil(32).max(1) * 32).min(LOOK_SIDE)
}

/// `kit shot --look`: replaces the line of the capture `kit shot` has just written and listed
/// last in `files` with strips an agent sees whole. A capture wider than `LOOK_SIDE` is scaled
/// down to it, then cut into strips of `look_height` rows named as `--slice` names them; the
/// capture stays on disk and its warnings go on the first strip. A capture within the budget
/// stays listed and gets no strips.
pub fn look_capture(
    path: &Path,
    format: Format,
    pixels: impl FnOnce() -> Result<DynamicImage>,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let capture = files.last_mut().expect("the capture is listed");
    if capture.width <= LOOK_SIDE && capture.height <= look_height(capture.width) {
        capture.warnings.extend(stale_parts(path, 0, format));
        return Ok(());
    }
    let mut image = pixels()?;
    let (width, height) = image.dimensions();
    if width > LOOK_SIDE {
        let height = scale_side(f64::from(height), f64::from(LOOK_SIDE) / f64::from(width));
        image = resize(&image, LOOK_SIDE, height, FilterType::Lanczos3);
    }
    let capture = files.pop().expect("the capture is listed");
    let first = files.len();
    let strip_height = look_height(image.width());
    let result = cut_capture(path, image, strip_height, format, files);
    match files.get_mut(first) {
        Some(strip) => drop(strip.warnings.splice(0..0, capture.warnings)),
        None => files.push(capture),
    }
    result
}

/// Cuts `image`, the pixels of the capture at `path`, into strips of `height` rows next to it
/// and lists them in `files`.
fn cut_capture(
    path: &Path,
    image: DynamicImage,
    height: u32,
    format: Format,
    files: &mut Vec<FileResult>,
) -> Result<()> {
    let (width, total) = image.dimensions();
    let input = Input { path: path.to_path_buf(), format, width, height: total, svg: None };
    let base = Job::new(input, path.to_path_buf(), format);
    let jobs = strip_jobs(vec![base], height, 0, None)?;
    check_paths(&jobs, &[], false)?;
    let (strips, failure) = write_all(&jobs, Some(image), |job, image| cut_strip(job, image, None));
    files.extend(strips);
    failure.map_or(Ok(()), Err)
}

/// The strips of each base result: `<base name>-part1`, `-part2`… next to it.
fn strip_jobs(bases: Vec<Job>, height: u32, overlap: u32, scale: Option<f64>) -> Result<Vec<Job>> {
    let mut jobs = Vec::new();
    for base in bases {
        let rows = strip_rows(base.input.height, height, overlap);
        let count = rows.len();
        for (index, (top, rows)) in rows.into_iter().enumerate() {
            let (width, strip_height) = scaled_size(base.input.width, rows, scale);
            check_size(width, strip_height, base.format)?;
            let path = part_path(&base.path, index + 1, base.format);
            let job = Job::new(base.input.clone(), path, base.format);
            jobs.push(Job { rows: Some((top, rows)), ..job });
        }
        if let Some(warning) = stale_parts(&base.path, count, base.format) {
            jobs.last_mut().expect("an image has a strip").warnings.push(warning);
        }
    }
    Ok(jobs)
}

/// The top row and height of each strip of an image `total` rows tall: `height` rows each, the
/// next one starting `overlap` rows before the end of the last.
fn strip_rows(total: u32, height: u32, overlap: u32) -> Vec<(u32, u32)> {
    let mut rows = Vec::new();
    let mut top = 0;
    loop {
        rows.push((top, height.min(total - top)));
        if u64::from(top) + u64::from(height) >= u64::from(total) {
            return rows;
        }
        top += height - overlap;
    }
}

/// The file of strip `index` of `base`: `<base name>-part<index>` next to it.
fn part_path(base: &Path, index: usize, format: Format) -> PathBuf {
    parent(base).join(format!("{}-part{index}.{}", stem(base), format.extension()))
}

/// A warning when a strip after the last `count` of `base` exists: a longer image sliced there
/// before left strips that would pass for this one's.
fn stale_parts(base: &Path, count: usize, format: Format) -> Option<String> {
    stale_after(&part_path(base, count + 1, format), "parts")
}

/// A warning when `next`, the file a run would write after its last, exists: an earlier run
/// left it, with the `what` after it.
fn stale_after(next: &Path, what: &str) -> Option<String> {
    let name = next.file_name().unwrap_or_default().to_string_lossy().into_owned();
    next.exists().then(|| format!("{name} and later {what} are from an earlier run"))
}

/// Cuts the strip of `job` out of `image`, scaled by `scale`.
fn cut_strip(job: &Job, image: &DynamicImage, scale: Option<f64>) -> Option<DynamicImage> {
    let (top, rows) = job.rows?;
    let strip = image.crop_imm(0, top, image.width(), rows);
    let (width, height) = scaled_size(strip.width(), strip.height(), scale);
    Some(match scale {
        Some(_) => resize(&strip, width, height, FilterType::Lanczos3),
        None => strip,
    })
}

/// A size scaled by `scale`.
fn scaled_size(width: u32, height: u32, scale: Option<f64>) -> (u32, u32) {
    let Some(scale) = scale else { return (width, height) };
    (scale_side(f64::from(width), scale), scale_side(f64::from(height), scale))
}

/// A side scaled by `scale` and rounded, at least a pixel.
fn scale_side(side: f64, scale: f64) -> u32 {
    ((side * scale).round() as u32).max(1)
}

#[derive(Serialize)]
struct DiffReport {
    a: PathBuf,
    b: PathBuf,
    a_size: [u32; 2],
    b_size: [u32; 2],
    /// The compared area: both images over each other.
    width: u32,
    height: u32,
    pixels: u64,
    threshold: u8,
    /// Pixels with a channel that differs by more than the threshold, or that one image lacks.
    differing: u64,
    /// Pixels that differ by the threshold or less.
    close: u64,
    /// The box around the differing pixels: x, y, width, height.
    #[serde(rename = "box")]
    area: Option<[u32; 4]>,
    picture: Option<FileResult>,
    /// A picture an earlier run left where this one would be, when the images are identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    earlier_picture: Option<PathBuf>,
}

/// `kit img diff DIR_A DIR_B --out OUT` with the default threshold.
pub fn diff_dirs(ctx: &Ctx, a: &Path, b: &Path, out: &Path) -> Result<()> {
    let (a, b, out) = (a.to_owned(), b.to_owned(), Some(out.to_owned()));
    dirs::diff(ctx, DiffArgs { a, b, threshold: THRESHOLD, out })
}

fn diff(ctx: &Ctx, args: DiffArgs) -> Result<()> {
    if args.a.is_dir() || args.b.is_dir() {
        return dirs::diff(ctx, args);
    }
    // The picture is a PNG unless --out names another format, and replaces neither image.
    let a = std::slice::from_ref(&args.a);
    let (jobs, _) = name_results(ctx, a, args.out.as_deref(), "-diff", None, Some(Format::Png))?;
    let b = Input::open(&args.b)?;
    check_paths(&jobs, &[&b], false)?;
    let job = jobs.into_iter().next().expect("one image, one job");
    let report = compare(job, &b, args.threshold)?;
    if ctx.json {
        print_json(&report)?;
    } else {
        print_diff(&report);
    }
    if report.differing > 0 { Err(anyhow!("the images differ")) } else { Ok(()) }
}

/// The size of the picture of the difference between `a` and `b`: both over each other.
fn diff_size(a: &Input, b: &Input) -> (u32, u32) {
    (a.width.max(b.width), a.height.max(b.height))
}

/// Compares the input of `job` with `b` and writes the picture of the difference to the job's
/// file when they differ at all.
fn compare(job: Job, b: &Input, threshold: u8) -> Result<DiffReport> {
    let Job { input: a, path, format, .. } = job;
    // Images of different sizes are compared over each other, and the rows or columns only one
    // of them has count as differing.
    let (width, height) = diff_size(&a, b);
    check_size(width, height, format)?;
    let (pixels_a, pixels_b) = (a.load()?.into_rgba8(), b.load()?.into_rgba8());
    let mut picture = RgbImage::new(width, height);
    let (mut differing, mut close) = (0u64, 0u64);
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    for (x, y, shown) in picture.enumerate_pixels_mut() {
        let delta = match (pixels_a.get_pixel_checked(x, y), pixels_b.get_pixel_checked(x, y)) {
            (Some(pa), Some(pb)) => Some(visible_delta(pa, pb)),
            _ => None,
        };
        *shown = match delta {
            Some(0) => faded(pixels_a.get_pixel(x, y)),
            Some(delta) if delta <= threshold => {
                close += 1;
                Rgb([255, 190, 0])
            }
            _ => {
                differing += 1;
                (left, top, right, bottom) = (left.min(x), top.min(y), right.max(x), bottom.max(y));
                Rgb([255, 0, 0])
            }
        };
    }
    let area = (differing > 0).then(|| [left, top, right - left + 1, bottom - top + 1]);
    let picture = match differing + close {
        0 => None,
        _ => Some(save(&DynamicImage::ImageRgb8(picture), &path, format)?),
    };
    let earlier_picture = (picture.is_none() && path.exists()).then_some(path);
    let pixels = u64::from(width) * u64::from(height);
    let (a_size, b_size) = ([a.width, a.height], [b.width, b.height]);
    Ok(DiffReport {
        a: a.path,
        b: b.path.clone(),
        a_size,
        b_size,
        width,
        height,
        pixels,
        threshold,
        differing,
        close,
        area,
        picture,
        earlier_picture,
    })
}

/// One line: the picture of the difference with what it shows, or `A = B` for identical images.
fn print_diff(report: &DiffReport) {
    let (width, height, pixels, threshold) =
        (report.width, report.height, report.pixels, report.threshold);
    let Some(picture) = &report.picture else {
        let (a, b) = (report.a.display(), report.b.display());
        let earlier = match &report.earlier_picture {
            Some(path) => format!("; {} is from an earlier run", path.display()),
            None => String::new(),
        };
        println!("{a} = {b}: identical, {width}x{height}{earlier}");
        return;
    };
    let share = |count: u64| match count as f64 * 100.0 / pixels as f64 {
        share if share < 0.01 => "<0.01%".to_owned(),
        share => format!("{share:.2}%"),
    };
    let (sizes, lacking) = match (report.a_size, report.b_size) {
        (a, b) if a != b => (
            format!("sizes {}x{} and {}x{}; ", a[0], a[1], b[0], b[1]),
            " or are in one image only",
        ),
        _ => (String::new(), ""),
    };
    let found = match report.area {
        Some([x, y, w, h]) => format!(
            "{} of {pixels} pixels ({}) differ by more than {threshold}{lacking}, box {x},{y} \
             {w}x{h}; {} more by {threshold} or less",
            report.differing,
            share(report.differing),
            report.close
        ),
        None => format!(
            "{} of {pixels} pixels ({}) differ by {threshold} or less",
            report.close,
            share(report.close)
        ),
    };
    let (path, bytes) = (picture.path.display(), size(picture.bytes));
    println!("{path} {width}x{height} {bytes}  {sizes}{found}");
}

/// The largest channel difference between two pixels as they show: colours are weighed by
/// alpha, so transparent pixels match whatever colour they hide.
fn visible_delta(a: &Rgba<u8>, b: &Rgba<u8>) -> u8 {
    let shown = |pixel: &Rgba<u8>| {
        let alpha = u16::from(pixel[3]);
        let [r, g, b, _] = pixel.0.map(|channel| ((u16::from(channel) * alpha + 127) / 255) as u8);
        [r, g, b, pixel[3]]
    };
    let (a, b) = (shown(a), shown(b));
    a.iter().zip(b).map(|(&p, q)| p.abs_diff(q)).max().unwrap_or(0)
}

/// A light grey version of an unchanged pixel, so the differences stand out.
fn faded(pixel: &Rgba<u8>) -> Rgb<u8> {
    let [r, g, b, alpha] = pixel.0.map(u32::from);
    // The pixel as it shows on white.
    let [r, g, b] = [r, g, b].map(|channel| (channel * alpha + 255 * (255 - alpha)) / 255);
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    let grey = (255 - (255 - luma) / 4) as u8;
    Rgb([grey, grey, grey])
}

/// An image to read: its absolute path, the format its results keep (a JPEG at quality 90) and
/// its size from the header.
#[derive(Clone)]
struct Input {
    path: PathBuf,
    format: Format,
    width: u32,
    height: u32,
    svg: Option<Svg>,
}

/// What an SVG input adds.
#[derive(Clone, Copy)]
struct Svg {
    /// The size it declares, in fractions of a pixel.
    size: (f64, f64),
    /// The size `load` draws it at: its own unless a command scales it.
    drawn: (u32, u32),
}

impl Input {
    /// Reads the header, or the size an SVG declares, rounded to whole pixels. A file that is
    /// missing or is not an image is a usage error. Results of an SVG are PNG.
    fn open(path: &Path) -> Result<Input> {
        if svg::is_svg(path) {
            let size = svg::size(path)?;
            let (width, height) = (scale_side(size.0, 1.0), scale_side(size.1, 1.0));
            let svg = Some(Svg { size, drawn: (width, height) });
            return Ok(Input { path: shown(path)?, format: Format::Png, width, height, svg });
        }
        let reader = reader(path)?;
        let format = match reader.format() {
            Some(ImageFormat::Jpeg) => Format::Jpeg(90),
            Some(ImageFormat::WebP) => Format::Webp(None),
            _ => Format::Png,
        };
        let (width, height) = reader.into_dimensions().map_err(|error| unreadable(path, &error))?;
        Ok(Input { path: shown(path)?, format, width, height, svg: None })
    }

    /// The size before rounding, which an SVG declares in fractions of a pixel.
    fn exact(&self) -> (f64, f64) {
        self.svg.map_or((f64::from(self.width), f64::from(self.height)), |svg| svg.size)
    }

    /// The size scaled by `scale`.
    fn scaled(&self, scale: f64) -> (u32, u32) {
        let (width, height) = self.exact();
        (scale_side(width, scale), scale_side(height, scale))
    }

    /// The size scaled to `width`, of the same shape.
    fn at_width(&self, to_width: u32) -> (u32, u32) {
        let (width, height) = self.exact();
        (to_width, scale_side(height, f64::from(to_width) / width))
    }

    /// Makes `load` draw an SVG at `size` rather than at its own size to be scaled after.
    fn draw_at(&mut self, size: (u32, u32)) {
        if let Some(svg) = &mut self.svg {
            svg.drawn = size;
        }
    }

    fn load(&self) -> Result<DynamicImage> {
        if let Some(Svg { drawn: (width, height), .. }) = self.svg {
            // The image crate limits what it decodes; an SVG that declares a huge size gets the
            // limit of results.
            if too_many_pixels(width, height) {
                let path = self.path.display();
                let problem =
                    format!("drawn at {width}x{height}, it has more than {MAX_PIXELS} pixels");
                return Err(usage(format!("{path}: {problem}")));
            }
            return Ok(DynamicImage::ImageRgba8(svg::draw(&self.path, (width, height))?));
        }
        reader(&self.path)?.decode().map_err(|error| unreadable(&self.path, &error))
    }
}

/// An image's size from its header, or the size an SVG declares in whole pixels, and the format
/// of its results: a missing file or one that is not an image is a usage error.
pub fn describe(path: &Path) -> Result<(u32, u32, Format)> {
    let Input { width, height, format, .. } = Input::open(path)?;
    Ok((width, height, format))
}

fn reader(path: &Path) -> Result<ImageReader<BufReader<File>>> {
    let reader = ImageReader::open(path).map_err(|error| unreadable(path, &error))?;
    reader.with_guessed_format().map_err(|error| unreadable(path, &error))
}

fn unreadable(path: &Path, error: &dyn std::fmt::Display) -> anyhow::Error {
    usage(format!("{}: {error}", path.display()))
}

/// An input and the file its result goes to.
struct Job {
    input: Input,
    path: PathBuf,
    format: Format,
    /// For a strip: its top row and height in the input.
    rows: Option<(u32, u32)>,
    /// For a crop: its box in the image `load` returns.
    area: Option<[u32; 4]>,
    /// The size of the result of `zoom`, `convert` and `crop`.
    to: (u32, u32),
    /// Whether a result that is not older than the input is kept.
    fresh: bool,
    /// Warnings for the result's line.
    warnings: Vec<String>,
}

impl Job {
    fn new(input: Input, path: PathBuf, format: Format) -> Job {
        let to = (input.width, input.height);
        Job { input, path, format, rows: None, area: None, to, fresh: false, warnings: Vec::new() }
    }
}

/// Names the result of every input. A `--out` with an image extension is the file for a single
/// input and sets the format; any other `--out` is a directory, and without `--out` it is `img/`
/// in kit's output directory. There a result is `<input name><suffix>` with the extension of its
/// format: `asked` by a flag, or else `fallback`, or else the input's. Returns them, and whether
/// `--out` named the file.
fn name_results(
    ctx: &Ctx,
    files: &[PathBuf],
    out: Option<&Path>,
    suffix: &str,
    asked: Option<Format>,
    fallback: Option<Format>,
) -> Result<(Vec<Job>, bool)> {
    let named = match out {
        Some(out) => Format::of_path(out)?,
        None => None,
    };
    let dir = match (out, named) {
        (Some(_), Some(_)) if files.len() > 1 => {
            let form = out_dir_form(out.expect("a named --out"), files);
            return Err(usage(format!("several images go to a directory: {form}")));
        }
        (Some(file), Some(_)) => parent(file),
        (Some(dir), None) => dir.to_path_buf(),
        (None, _) => default_out(ctx.project.as_ref(), "img")?,
    };
    if out.is_some() {
        check_dir(&dir)?;
    }
    let mut jobs = Vec::new();
    for file in files {
        let input = Input::open(file)?;
        let format = Format::choose(asked, named, fallback.unwrap_or(input.format))?;
        let path = match (out, named) {
            (Some(file), Some(_)) => shown(file)?,
            _ => shown(&dir.join(format!("{}{suffix}.{}", stem(file), format.extension())))?,
        };
        jobs.push(Job::new(input, path, format));
    }
    Ok((jobs, named.is_some()))
}

/// The command as typed, with its file `--out` replaced by the directory of the same name
/// without the extension: the ready form when a file `--out` would get several results. A
/// directory sets no format, so without `--format` a second line says the results keep the
/// formats of `files`, an SVG's becoming PNG, unless those are already the one `out` names.
fn out_dir_form(out: &Path, files: &[PathBuf]) -> String {
    let typed: Vec<String> =
        std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    out_dir_form_for(&typed, out, files)
}

fn out_dir_form_for(typed: &[String], out: &Path, files: &[PathBuf]) -> String {
    let dir = crate::shell::word(&out.with_extension("").to_string_lossy());
    let mut words = vec!["kit".to_owned()];
    let format = Format::of_path(out).ok().flatten();
    let asked = typed.iter().any(|arg| arg == "--format" || arg.starts_with("--format="));
    let mut args = typed.iter();
    while let Some(arg) = args.next() {
        if arg == "--out" || arg.starts_with("--out=") {
            if arg == "--out" {
                args.next();
            }
            words.push(format!("--out {dir}"));
        } else {
            words.push(crate::shell::word(arg));
        }
    }
    let mut form = words.join(" ");
    let same = |format: &Format| {
        files
            .iter()
            .all(|file| detected_format(file).is_some_and(|k| k.extension() == format.extension()))
    };
    if let Some(format) = format.filter(|format| !asked && !same(format)) {
        let name = format.name();
        let svg = match files.iter().any(|file| svg::is_svg(file)) {
            true => ", SVG ones becoming PNG",
            false => "",
        };
        form.push_str(&format!(
            "\nthere the results keep their inputs' formats{svg}; `kit img convert` makes them {name}"
        ));
    }
    form
}

/// The format a result keeps for `path`, matching `Input::open` by inspecting the file's magic
/// bytes rather than trusting its extension alone (so GIF, BMP or renamed files are not mistaken
/// for PNG/JPEG/WebP).
fn detected_format(path: &Path) -> Option<Format> {
    if svg::is_svg(path) {
        return Some(Format::Png);
    }
    let file = File::open(path).ok()?;
    let reader = ImageReader::new(BufReader::new(file)).with_guessed_format().ok()?;
    match reader.format()? {
        ImageFormat::Png => Some(Format::Png),
        ImageFormat::Jpeg => Some(Format::Jpeg(90)),
        ImageFormat::WebP => Some(Format::Webp(None)),
        _ => None,
    }
}

/// Refuses an `--out` directory that is a file or lies under one, before anything is written.
fn check_dir(dir: &Path) -> Result<()> {
    let found = dir.ancestors().find_map(|path| fs::metadata(path).ok().map(|meta| (path, meta)));
    match found {
        Some((path, meta)) if !meta.is_dir() => {
            Err(usage(format!("--out: {} is not a directory", path.display())))
        }
        _ => Ok(()),
    }
}

/// Refuses results that would replace an input, of a job or among `others`, or one another, by
/// name (on the Mac in any case) or as one file through a symlink or hard link. Only a `--out`
/// that names the single input itself may replace it. Names that do not exist yet can still be
/// one file, and `write_all` catches those.
fn check_paths(jobs: &[Job], others: &[&Input], exact: bool) -> Result<()> {
    let inputs = jobs.iter().map(|job| &job.input).chain(others.iter().copied());
    let inputs: Vec<_> = inputs.map(|input| (input, identity(&input.path))).collect();
    let (mut names, mut files) = (HashMap::new(), HashMap::new());
    for job in jobs {
        let name = job.path.to_string_lossy();
        let name = if cfg!(target_os = "macos") { name.to_lowercase() } else { name.into_owned() };
        let target = identity(&job.path);
        let same_name = names.insert(name, &job.input.path);
        let same_file = target.and_then(|file| files.insert(file, &job.input.path));
        if let Some(other) = same_name.or(same_file) {
            let (other, input, path) =
                (other.display(), job.input.path.display(), job.path.display());
            return Err(usage(format!("{other} and {input} would both write {path}")));
        }
        let Some(target) = target else { continue };
        for &(input, file) in &inputs {
            let own = std::ptr::eq(input, &job.input);
            if file != Some(target) || own && exact {
                continue;
            }
            let replaced = input.path.display();
            return Err(usage(if own {
                format!("{replaced}: the result would replace it; pass another --out")
            } else {
                let input = job.input.path.display();
                format!("{replaced}: the result of {input} would replace it; pass another --out")
            }));
        }
    }
    Ok(())
}

/// The most pixels kit writes in one image: in RGBA that is 400 MB, under the 512 MiB the image
/// crate reads by default, so kit can open its own results again.
const MAX_PIXELS: u64 = 100_000_000;

fn too_many_pixels(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) > MAX_PIXELS
}

/// Refuses a result that kit could not read back or its format cannot hold.
pub fn check_size(width: u32, height: u32, format: Format) -> Result<()> {
    let problem = if u64::from(width) * u64::from(height) == 0 {
        "has no pixels".to_owned()
    } else if too_many_pixels(width, height) {
        format!("has more than {MAX_PIXELS} pixels")
    } else if width.max(height) > format.max_side() {
        format!("does not fit {}, which holds {} px on a side", format.name(), format.max_side())
    } else {
        return Ok(());
    };
    Err(usage(format!("the result, {width}x{height}, {problem}")))
}

/// Makes and writes the image of each job: `make` returns it, or `None` for the input as it is.
/// `taken` is the image of the first job's input when the caller has it already. Returns the
/// files written and the error that stopped the run, if any.
fn write_all(
    jobs: &[Job],
    taken: Option<DynamicImage>,
    mut make: impl FnMut(&Job, &DynamicImage) -> Option<DynamicImage>,
) -> (Vec<FileResult>, Option<anyhow::Error>) {
    write_all_lazy(jobs, taken, |job, image| Ok(make(job, image.get()?)))
}

/// `write_all` with the input decoded only when `make` asks `Decoded::get` for it, or returns
/// `None`.
fn write_all_lazy(
    jobs: &[Job],
    taken: Option<DynamicImage>,
    mut make: impl FnMut(&Job, &mut Decoded) -> Result<Option<DynamicImage>>,
) -> (Vec<FileResult>, Option<anyhow::Error>) {
    let mut results = Vec::new();
    let mut written = HashSet::new();
    let mut decoded = jobs.first().zip(taken).map(|(job, image)| (&job.input, image));
    for job in jobs {
        match write_job(job, &written, &mut decoded, &mut make) {
            Ok(mut result) => {
                result.warnings.extend(job.warnings.iter().cloned());
                written.extend(identity(&job.path));
                results.push(result);
            }
            Err(error) => return (results, Some(error)),
        }
    }
    (results, None)
}

/// Writes the image of one job. The strips of an input come one after another, so `decoded`
/// keeps the input of the job before, unless it is an SVG drawn at another size.
fn write_job<'a>(
    job: &'a Job,
    written: &HashSet<(u64, u64)>,
    decoded: &mut Option<(&'a Input, DynamicImage)>,
    make: &mut impl FnMut(&Job, &mut Decoded) -> Result<Option<DynamicImage>>,
) -> Result<FileResult> {
    // Names that did not exist can turn out to be one file, as APFS ignores Unicode
    // normalization: no result replaces another one of this run.
    if identity(&job.path).is_some_and(|file| written.contains(&file)) {
        let path = job.path.display();
        return Err(usage(format!("{path}: another result has just been written there")));
    }
    if job.fresh
        && let Some(kept) = fresh(job)
    {
        return Ok(kept);
    }
    let mut image = Decoded { input: &job.input, decoded };
    match make(job, &mut image)? {
        Some(made) => save(&made, &job.path, job.format),
        None => save(image.get()?, &job.path, job.format),
    }
}

/// A job's input, decoded on the first `get` unless the job before left it decoded.
struct Decoded<'a, 'b> {
    input: &'a Input,
    decoded: &'b mut Option<(&'a Input, DynamicImage)>,
}

impl Decoded<'_, '_> {
    fn get(&mut self) -> Result<&DynamicImage> {
        let drawn = |input: &Input| (input.path.clone(), input.svg.map(|svg| svg.drawn));
        if self.decoded.as_ref().is_none_or(|(input, _)| drawn(input) != drawn(self.input)) {
            *self.decoded = None;
            *self.decoded = Some((self.input, self.input.load()?));
        }
        Ok(&self.decoded.as_ref().expect("decoded above").1)
    }
}

/// The result of `job` as it is, when it is an image not older than the input: `convert --fresh`
/// keeps it, as folio's optimize-images.mjs does.
fn fresh(job: &Job) -> Option<FileResult> {
    let modified = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
    if modified(&job.path)? < modified(&job.input.path)? {
        return None;
    }
    let (width, height) = reader(&job.path).ok()?.into_dimensions().ok()?;
    let (path, bytes) = (job.path.clone(), fs::metadata(&job.path).ok()?.len());
    Some(FileResult {
        path,
        width,
        height,
        bytes,
        warnings: vec!["fresh, kept".into()],
        timings: None,
    })
}

/// Prints the files a run wrote, the ones before a failure too, then returns its error.
fn finish(ctx: &Ctx, (results, failure): (Vec<FileResult>, Option<anyhow::Error>)) -> Result<()> {
    print_files(ctx.json, &results)?;
    failure.map_or(Ok(()), Err)
}

/// Resizes `image`. A smooth filter mixes neighbouring pixels, so with transparency it works on
/// colours premultiplied by alpha: otherwise the hidden colour of transparent pixels, often
/// black, fringes the edges. 16 bits keep the colour of faint pixels, which 8 bits would round
/// away.
pub fn resize(image: &DynamicImage, width: u32, height: u32, filter: FilterType) -> DynamicImage {
    if filter == FilterType::Nearest || !see_through(image) {
        return image.resize_exact(width, height, filter);
    }
    let mut rgba = image.to_rgba16();
    for pixel in rgba.pixels_mut() {
        let alpha = u64::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u64::from(*channel) * alpha + 32_767) / 65_535) as u16;
        }
    }
    let mut resized = imageops::resize(&rgba, width, height, filter);
    for pixel in resized.pixels_mut().filter(|pixel| pixel[3] > 0) {
        let alpha = u64::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u64::from(*channel) * 65_535 + alpha / 2) / alpha).min(65_535) as u16;
        }
    }
    DynamicImage::ImageRgba16(resized)
}

/// Whether some pixel is not fully opaque.
fn see_through(image: &DynamicImage) -> bool {
    match image.as_rgba8() {
        Some(rgba) => rgba.pixels().any(|pixel| pixel[3] < u8::MAX),
        None => image.color().has_alpha() && image.pixels().any(|(_, _, pixel)| pixel[3] < u8::MAX),
    }
}

/// Writes `image` as `format` to `path` through `write_file`, or lossy WebP through ffmpeg's
/// libwebp, which stages the file the same way.
pub fn save(image: &DynamicImage, path: &Path, format: Format) -> Result<FileResult> {
    let bytes = match format {
        Format::Webp(Some(quality)) => lossy_webp(image, path, quality)?,
        _ => write_file(path, |file| encode(image, file, format))?,
    };
    let (width, height) = image.dimensions();
    Ok(FileResult {
        path: path.to_path_buf(),
        width,
        height,
        bytes,
        warnings: Vec::new(),
        timings: None,
    })
}

/// Writes a file through `write` to a new temporary file next to `path` and renames it over
/// `path`, so a failed write leaves the old file, which may be the input, as it was. An existing
/// file keeps its permissions, without set-id bits. Returns the size written.
pub fn write_file(path: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<u64> {
    stage_file(path, write)?.commit()
}

/// A file written to its temporary name next to its path, not yet renamed over it. Dropping it
/// removes the temporary file, so a run that stops leaves the old files as they were.
pub struct Staged {
    path: PathBuf,
    target: PathBuf,
    temp: Option<PathBuf>,
}

/// The first half of `write_file`: writes the temporary file and gives it the permissions of
/// the existing file, without renaming it.
pub fn stage_file(path: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<Staged> {
    let staged = stage(path, write)?;
    staged.keep_mode()?;
    Ok(staged)
}

/// Writes the temporary file through `write` with its own permissions, for a writer such as
/// ffmpeg that opens it again by name and could not open a read-only copy of the old mode;
/// `Staged::keep_mode` copies that mode once the file is written.
pub fn stage(path: &Path, write: impl FnOnce(File) -> Result<()>) -> Result<Staged> {
    let staged = (|| -> Result<Staged> {
        let target = link_target(path)?;
        let dir = parent(&target);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let (temp, file) = temp_file(&dir)?;
        let staged = Staged { path: path.to_path_buf(), target, temp: Some(temp) };
        write(file)?;
        Ok(staged)
    })();
    staged.with_context(|| format!("writing {}", path.display()))
}

/// Gives `temp` the permissions of the regular file at `target`, if there is one, so that
/// renaming it over `target` keeps them.
fn keep_mode(temp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() => {
            fs::set_permissions(temp, fs::Permissions::from_mode(meta.mode() & 0o777))
        }
        _ => Ok(()),
    }
}

/// Renames a finished temporary file over `path`, keeping the permissions of the file it
/// replaces, and returns the size written.
pub fn rename_over(temp: &Path, path: &Path) -> Result<u64> {
    (|| -> std::io::Result<u64> {
        keep_mode(temp, path)?;
        fs::rename(temp, path)?;
        Ok(fs::metadata(path)?.len())
    })()
    .with_context(|| format!("writing {}", path.display()))
}

impl Staged {
    /// `temp`, a file `temp_file` created next to `path`, to be renamed over `path` itself: a
    /// link there is replaced rather than followed.
    pub fn at(path: &Path, temp: PathBuf) -> Staged {
        Staged { path: path.to_path_buf(), target: path.to_path_buf(), temp: Some(temp) }
    }

    /// The temporary file.
    pub fn temp(&self) -> &Path {
        self.temp.as_deref().expect("set until commit")
    }

    /// Gives the temporary file the permissions of the existing file, without set-id bits.
    pub fn keep_mode(&self) -> Result<()> {
        keep_mode(self.temp(), &self.target)
            .with_context(|| format!("writing {}", self.path.display()))
    }

    /// Renames the temporary file over the path and returns the size written.
    pub fn commit(mut self) -> Result<u64> {
        let temp = self.temp.take().expect("taken only here");
        if let Err(error) = fs::rename(&temp, &self.target) {
            let _ = fs::remove_file(&temp);
            return Err(error).with_context(|| format!("writing {}", self.path.display()));
        }
        Ok(fs::metadata(&self.target)?.len())
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(temp) = self.temp.take() {
            let _ = fs::remove_file(temp);
        }
    }
}

/// Where a write to `path` goes: through the symlinks of this user, as other image tools write,
/// also when the last one points at nothing yet. Somebody else's symlink is replaced rather than
/// followed, so a link planted in a shared directory cannot aim the image at another file.
pub(crate) fn link_target(path: &Path) -> Result<PathBuf> {
    let mut target = path.to_path_buf();
    for _ in 0..40 {
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() && meta.uid() == uid() => {
                let link = fs::read_link(&target)
                    .with_context(|| format!("reading {}", target.display()))?;
                target = parent(&target).join(link);
            }
            _ => return Ok(target),
        }
    }
    Err(usage(format!("{}: too many levels of symlinks", path.display())))
}

/// Creates a file in `dir` that did not exist before, so that no file or symlink someone else put
/// there in advance receives the image.
pub fn temp_file(dir: &Path) -> Result<(PathBuf, File)> {
    temp_file_mode(dir, 0o666)
}

/// `temp_file` created with `mode` (before the umask), so a file of secrets is never readable
/// by others, even empty.
pub fn temp_file_mode(dir: &Path, mode: u32) -> Result<(PathBuf, File)> {
    use std::os::unix::fs::OpenOptionsExt;
    // A process-wide counter, since `kit replace` stages many files in one folder at once.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    for _ in 0..100 {
        let attempt = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".kit-{}-{attempt}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).mode(mode).open(&temp) {
            Ok(file) => return Ok((temp, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("creating {}", temp.display()));
            }
        }
    }
    bail!("{}: no free name for a temporary file", dir.display())
}

/// Encodes `image` with 8 bits per channel, so kit reads back what it writes within its pixel
/// limit. JPEG has no transparency, so transparent pixels go on white.
fn encode(image: &DynamicImage, file: File, format: Format) -> Result<()> {
    let mut writer = BufWriter::new(file);
    match format {
        Format::Png => {
            // The image crate's default is a fast mode that writes a gradient 35 times larger
            // than Chromium does; zlib's usual level comes close to Chromium.
            let png = PngEncoder::new_with_quality(
                &mut writer,
                CompressionType::Default,
                PngFilter::Adaptive,
            );
            let color = image.color();
            if color.bytes_per_pixel() == color.channel_count() {
                image.write_with_encoder(png)?;
            } else if color.has_alpha() {
                image.to_rgba8().write_with_encoder(png)?;
            } else {
                image.to_rgb8().write_with_encoder(png)?;
            }
        }
        Format::Png8 => palette_png(image, &mut writer)?,
        Format::Webp(None) => {
            image.to_rgba8().write_with_encoder(WebPEncoder::new_lossless(&mut writer))?;
        }
        Format::Webp(Some(_)) => unreachable!("save encodes lossy WebP through ffmpeg"),
        Format::Jpeg(quality) => {
            let rgb = if see_through(image) { on_white(image) } else { image.to_rgb8() };
            rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut writer, quality))?;
        }
    }
    writer.flush()?;
    Ok(())
}

/// A PNG of 256 colours, which NeuQuant picks, with Floyd-Steinberg dithering: what sharp's
/// `png({ palette: true, dither: 1 })` writes for folio's link previews.
fn palette_png(image: &DynamicImage, writer: &mut impl Write) -> Result<()> {
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let quant = color_quant::NeuQuant::new(10, 256, rgba.as_raw());
    let row = width as usize;
    // The error each channel carries to this row and the next one.
    let (mut here, mut next) = (vec![[0f32; 4]; row + 2], vec![[0f32; 4]; row + 2]);
    let mut indices = Vec::with_capacity(row * height as usize);
    for y in 0..height {
        for x in 0..width {
            let pixel = rgba.get_pixel(x, y).0;
            let i = x as usize + 1;
            let wanted = std::array::from_fn::<f32, 4, _>(|c| {
                (f32::from(pixel[c]) + here[i][c]).clamp(0.0, 255.0)
            });
            let index = quant.index_of(&wanted.map(|channel| channel.round() as u8));
            let got = quant.lookup(index).unwrap_or(pixel);
            for c in 0..4 {
                let error = wanted[c] - f32::from(got[c]);
                here[i + 1][c] += error * 7.0 / 16.0;
                next[i - 1][c] += error * 3.0 / 16.0;
                next[i][c] += error * 5.0 / 16.0;
                next[i + 1][c] += error / 16.0;
            }
            indices.push(index as u8);
        }
        std::mem::swap(&mut here, &mut next);
        next.fill([0.0; 4]);
    }
    let mut png = png::Encoder::new(writer, width, height);
    png.set_color(png::ColorType::Indexed);
    png.set_depth(png::BitDepth::Eight);
    png.set_palette(quant.color_map_rgb());
    let alpha: Vec<u8> = quant.color_map_rgba().chunks(4).map(|color| color[3]).collect();
    if alpha.iter().any(|&alpha| alpha < u8::MAX) {
        png.set_trns(alpha);
    }
    png.set_compression(png::Compression::High);
    // Filters predict neighbouring values, which palette indices are not.
    png.set_filter(png::Filter::NoFilter);
    let mut png = png.write_header()?;
    png.write_image_data(&indices)?;
    png.finish()?;
    Ok(())
}

fn on_white(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (out, pixel) in rgb.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, alpha] = pixel.0.map(u32::from);
        let over = |channel: u32| ((channel * alpha + 255 * (255 - alpha)) / 255) as u8;
        *out = Rgb([over(r), over(g), over(b)]);
    }
    rgb
}

/// The absolute form of a path the user named. `..` after a real directory folds away. After a
/// symlinked one it stays, because the kernel follows the link first and lands somewhere else
/// than the name says; after a name that does not exist it is refused, so that creating the
/// result's directory creates no other.
pub fn shown(path: &Path) -> Result<PathBuf> {
    let mut shown = PathBuf::new();
    for part in std::env::current_dir()?.join(path).components() {
        if part == Component::ParentDir {
            match fs::symlink_metadata(&shown) {
                Ok(meta) if meta.is_dir() => {
                    shown.pop();
                    continue;
                }
                Ok(_) => {}
                Err(_) => return Err(usage(format!("{}: no such directory", shown.display()))),
            }
        }
        shown.push(part);
    }
    Ok(shown)
}

/// The device and inode of the file a path leads to, if it exists.
fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|meta| (meta.dev(), meta.ino()))
}

/// Whether two existing paths lead to one file: through a symlink, a hard link, or a name in
/// another case on a volume that ignores case.
pub fn same_file(a: &Path, b: &Path) -> bool {
    identity(a).is_some_and(|file| identity(b) == Some(file))
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

pub(crate) fn parent(path: &Path) -> PathBuf {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_dir_form_inspects_magic_bytes_not_extension() {
        let dir = std::env::temp_dir().join(format!("kit-img-ready-form-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let pixel = RgbImage::from_pixel(2, 2, Rgb([10, 20, 30]));
        // Real JPEG named .png: must NOT be treated as PNG.
        let jpeg_as_png = dir.join("photo.png");
        pixel.save_with_format(&jpeg_as_png, ImageFormat::Jpeg).unwrap();
        // Real PNG named .gif and .bmp: actual format is PNG.
        let png_as_gif = dir.join("frame.gif");
        pixel.save_with_format(&png_as_gif, ImageFormat::Png).unwrap();
        let png_as_bmp = dir.join("frame.bmp");
        pixel.save_with_format(&png_as_bmp, ImageFormat::Png).unwrap();
        // Real GIF and BMP bytes named .png: must NOT be treated as PNG.
        let real_gif = dir.join("anim.png");
        fs::write(&real_gif, b"GIF89a\x01\x00\x01\x00\x00\x00\x00;").unwrap();
        let real_bmp = dir.join("bitmap.png");
        fs::write(&real_bmp, b"BM\x3a\x00\x00\x00\x00\x00\x00\x00\x36\x00\x00\x00").unwrap();

        assert!(matches!(detected_format(&jpeg_as_png), Some(Format::Jpeg(_))));
        assert!(matches!(detected_format(&png_as_gif), Some(Format::Png)));
        assert!(matches!(detected_format(&png_as_bmp), Some(Format::Png)));
        assert!(detected_format(&real_gif).is_none());
        assert!(detected_format(&real_bmp).is_none());

        let args = |out: &str| {
            ["img", "zoom", "a", "b", "--scale", "2", "--out", out]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };

        // JPEG bytes named .png with --out out.png: keeps JPEG, so must include the format note.
        let form = out_dir_form_for(
            &args("out.png"),
            Path::new("out.png"),
            &[jpeg_as_png.clone(), jpeg_as_png.clone()],
        );
        assert!(form.contains("keep their inputs' formats"), "{form}");

        // PNG bytes named .gif/.bmp with --out out.png: actual inputs are PNG, so omit the note.
        let form = out_dir_form_for(
            &args("out.png"),
            Path::new("out.png"),
            &[png_as_gif.clone(), png_as_bmp.clone()],
        );
        assert!(!form.contains("keep their inputs' formats"), "{form}");

        // Real GIF/BMP bytes named .png with --out out.png: not PNG, so do not claim they match.
        let form = out_dir_form_for(&args("out.png"), Path::new("out.png"), &[real_gif, real_bmp]);
        assert!(form.contains("keep their inputs' formats"), "{form}");

        let _ = fs::remove_dir_all(&dir);
    }
}
