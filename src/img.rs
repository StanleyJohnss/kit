//! `kit img`: image operations inside the binary, so agents need no Pillow, ImageMagick, sharp
//! or sips.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, Rgb, RgbImage};

use crate::Ctx;
use crate::output::{FileResult, print_files, usage};
use crate::project::{absolute, default_out};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the dimensions and size of each image.
    Info {
        #[arg(required = true)]
        files: Vec<PathBuf>,
    },
    /// Cut a box out of an image.
    Crop(CropArgs),
    /// Scale images: nearest-neighbour to enlarge icons up to 64 px, smooth otherwise.
    Zoom(ZoomArgs),
    /// Write images in another format.
    Convert(ConvertArgs),
}

#[derive(clap::Args)]
pub struct CropArgs {
    file: PathBuf,
    /// The box in pixels.
    #[arg(long = "box", value_name = "X,Y,W,H", value_parser = four::<u32>)]
    #[arg(required_unless_present = "frac", conflicts_with = "frac")]
    area: Option<[u32; 4]>,
    /// The box in fractions of the image, from 0 to 1.
    #[arg(long, value_name = "X,Y,W,H", value_parser = four::<f64>)]
    frac: Option<[f64; 4]>,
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
    /// The width to scale to, keeping the aspect ratio.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    width: Option<u32>,
    /// nearest or smooth (Lanczos) [default: nearest to enlarge an image up to 64 px].
    #[arg(long)]
    filter: Option<Filter>,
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
pub struct ConvertArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// png, jpeg with an optional quality such as jpeg:70, or webp (lossless).
    #[arg(long)]
    format: Format,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// An image format kit writes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Png,
    Jpeg(u8),
    Webp,
}

impl FromStr for Format {
    type Err = String;

    fn from_str(text: &str) -> Result<Format, String> {
        let (name, quality) = text.split_once(':').map_or((text, None), |(n, q)| (n, Some(q)));
        match (name.to_ascii_lowercase().as_str(), quality) {
            ("png", None) => Ok(Format::Png),
            ("webp", None) => Ok(Format::Webp),
            ("jpeg" | "jpg", None) => Ok(Format::Jpeg(80)),
            ("jpeg" | "jpg", Some(quality)) => match quality.parse() {
                Ok(quality @ 1..=100) => Ok(Format::Jpeg(quality)),
                _ => Err(format!("JPEG quality must be 1 to 100, not {quality}")),
            },
            _ => Err(format!("{text}: use png, jpeg, jpeg:QUALITY or webp")),
        }
    }
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg(_) => "jpg",
            Format::Webp => "webp",
        }
    }

    /// The format a file name asks for: `None` without an image extension, an error for one kit
    /// does not write.
    pub fn of_path(path: &Path) -> Result<Option<Format>> {
        let extension = path.extension().and_then(|extension| extension.to_str());
        match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("png") => Ok(Some(Format::Png)),
            Some("jpg" | "jpeg") => Ok(Some(Format::Jpeg(80))),
            Some("webp") => Ok(Some(Format::Webp)),
            Some("gif" | "avif" | "bmp" | "tif" | "tiff") => {
                Err(usage(format!("{}: kit writes .png, .jpg or .webp", path.display())))
            }
            _ => Ok(None),
        }
    }
}

/// Parses `X,Y,W,H`.
fn four<T: FromStr>(text: &str) -> Result<[T; 4], String> {
    let wrong = || format!("{text}: use X,Y,W,H");
    let parts: Vec<T> = text
        .split(',')
        .map(|part| part.trim().parse().map_err(|_| wrong()))
        .collect::<Result<_, _>>()?;
    parts.try_into().map_err(|_| wrong())
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Info { files } => info(ctx, &files),
        Command::Crop(args) => crop(ctx, args),
        Command::Zoom(args) => zoom(ctx, args),
        Command::Convert(args) => convert(ctx, args),
    }
}

fn info(ctx: &Ctx, files: &[PathBuf]) -> Result<()> {
    let mut results = Vec::new();
    for file in files {
        let unreadable =
            |error: &dyn std::fmt::Display| usage(format!("{}: {error}", file.display()));
        let reader = ImageReader::open(file).map_err(|error| unreadable(&error))?;
        let reader = reader.with_guessed_format().map_err(|error| unreadable(&error))?;
        let (width, height) = reader.into_dimensions().map_err(|error| unreadable(&error))?;
        let bytes = fs::metadata(file)?.len();
        results.push(FileResult { path: shown(file)?, width, height, bytes, warnings: Vec::new() });
    }
    print_files(ctx.json, &results)
}

fn crop(ctx: &Ctx, args: CropArgs) -> Result<()> {
    let (image, format) = load(&args.file)?;
    let (width, height) = image.dimensions();
    let [x, y, w, h] = match (args.area, args.frac) {
        (Some(area), _) => area,
        (None, Some(frac)) => {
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
        (None, None) => unreachable!("clap requires --box or --frac"),
    };
    let inside = u64::from(x) + u64::from(w) <= u64::from(width)
        && u64::from(y) + u64::from(h) <= u64::from(height);
    if w == 0 || h == 0 || !inside {
        return Err(usage(format!(
            "the box {x},{y} {w}x{h} is not inside the {width}x{height} image"
        )));
    }
    let (path, format) =
        destination(ctx, args.out.as_deref(), true, &args.file, "-crop", None, format)?;
    let saved = save(&image.crop_imm(x, y, w, h), &path, format)?;
    print_files(ctx.json, &[saved])
}

fn zoom(ctx: &Ctx, args: ZoomArgs) -> Result<()> {
    let single = distinct_names(&args.files)?;
    let mut results = Vec::new();
    for file in &args.files {
        let (image, format) = load(file)?;
        let (width, height) = image.dimensions();
        let (to_width, to_height, suffix) = match (args.scale, args.width) {
            (Some(scale), _) if scale > 0.0 => {
                let side = |side: u32| (f64::from(side) * scale).round() as u32;
                (side(width), side(height), format!("-x{scale}"))
            }
            (Some(_), _) => return Err(usage("--scale must be above 0")),
            (None, Some(to_width)) => {
                let to_height = f64::from(height) * f64::from(to_width) / f64::from(width);
                (to_width, to_height.round() as u32, format!("-w{to_width}"))
            }
            (None, None) => unreachable!("clap requires --scale or --width"),
        };
        check_size(to_width, to_height)?;
        let filter = match args.filter {
            Some(Filter::Nearest) => FilterType::Nearest,
            Some(Filter::Smooth) => FilterType::Lanczos3,
            None if width.max(height) <= 64 && to_width > width => FilterType::Nearest,
            None => FilterType::Lanczos3,
        };
        let (path, format) =
            destination(ctx, args.out.as_deref(), single, file, &suffix, None, format)?;
        results.push(save(&image.resize_exact(to_width, to_height, filter), &path, format)?);
    }
    print_files(ctx.json, &results)
}

/// Results above this many pixels on a side are refused rather than allocated.
const MAX_SIDE: u32 = 30_000;

fn check_size(width: u32, height: u32) -> Result<()> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(usage(format!(
            "the result would be {width}x{height} pixels; each side must be 1 to {MAX_SIDE}"
        )));
    }
    Ok(())
}

fn convert(ctx: &Ctx, args: ConvertArgs) -> Result<()> {
    let single = distinct_names(&args.files)?;
    let mut results = Vec::new();
    for file in &args.files {
        let (image, _) = load(file)?;
        let out = args.out.as_deref();
        let (path, format) =
            destination(ctx, out, single, file, "", Some(args.format), args.format)?;
        results.push(save(&image, &path, format)?);
    }
    print_files(ctx.json, &results)
}

/// Reads an image, with the format its results keep: PNG, JPEG at quality 90, or WebP. A file
/// that is missing or is not an image is a usage error.
fn load(path: &Path) -> Result<(DynamicImage, Format)> {
    let unreadable = |error: &dyn std::fmt::Display| usage(format!("{}: {error}", path.display()));
    let reader = ImageReader::open(path).map_err(|error| unreadable(&error))?;
    let reader = reader.with_guessed_format().map_err(|error| unreadable(&error))?;
    let format = match reader.format() {
        Some(ImageFormat::Jpeg) => Format::Jpeg(90),
        Some(ImageFormat::WebP) => Format::Webp,
        _ => Format::Png,
    };
    let image = reader.decode().map_err(|error| unreadable(&error))?;
    Ok((image, format))
}

/// The file for `input`'s result and its format. A `--out` with an image extension is the file
/// when there is one input; any other `--out` is a directory, and without `--out` it is `img/` in
/// kit's output directory, with the name `<input stem><suffix>.<extension>`. `asked` is a
/// format from the flags, which must match the extension of `--out`; `kept` is the input's.
/// Only a `--out` that names the input itself may write over it.
fn destination(
    ctx: &Ctx,
    out: Option<&Path>,
    single: bool,
    input: &Path,
    suffix: &str,
    asked: Option<Format>,
    kept: Format,
) -> Result<(PathBuf, Format)> {
    let named = match out {
        Some(out) => Format::of_path(out)?,
        None => None,
    };
    let exact = out.is_some() && named.is_some() && single;
    let (path, format) = match (out, named) {
        (Some(out), Some(named)) if single => match asked {
            Some(asked) if asked.extension() != named.extension() => {
                return Err(usage("--format does not match the extension of --out"));
            }
            Some(asked) => (out.to_path_buf(), asked),
            None if named.extension() == kept.extension() => (out.to_path_buf(), kept),
            None => (out.to_path_buf(), named),
        },
        (Some(_), Some(_)) => return Err(usage("with several images, --out must be a directory")),
        (Some(dir), None) => {
            let format = asked.unwrap_or(kept);
            (dir.join(format!("{}{suffix}.{}", stem(input), format.extension())), format)
        }
        (None, _) => {
            let format = asked.unwrap_or(kept);
            let dir = default_out(ctx.project.as_ref(), "img")?;
            (dir.join(format!("{}{suffix}.{}", stem(input), format.extension())), format)
        }
    };
    let path = absolute(&std::env::current_dir()?.join(path));
    if !exact && path == shown(input)? {
        let input = input.display();
        return Err(usage(format!("{input}: the result would replace it; name a file with --out")));
    }
    let dir = parent(&path);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok((path, format))
}

/// Writes `image` as `format`. JPEG has no transparency, so transparent pixels go on white.
fn save(image: &DynamicImage, path: &Path, format: Format) -> Result<FileResult> {
    let file = File::create(path).with_context(|| format!("writing {}", path.display()))?;
    let mut writer = BufWriter::new(file);
    let written = match format {
        Format::Png => image.write_with_encoder(PngEncoder::new(&mut writer)),
        Format::Webp => image.to_rgba8().write_with_encoder(WebPEncoder::new_lossless(&mut writer)),
        Format::Jpeg(quality) => {
            let mut rgb = RgbImage::new(image.width(), image.height());
            for (x, y, pixel) in image.to_rgba8().enumerate_pixels() {
                let [r, g, b, alpha] = pixel.0.map(u32::from);
                let over_white =
                    |channel: u32| ((channel * alpha + 255 * (255 - alpha)) / 255) as u8;
                rgb.put_pixel(x, y, Rgb([over_white(r), over_white(g), over_white(b)]));
            }
            rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut writer, quality))
        }
    };
    written.with_context(|| format!("writing {}", path.display()))?;
    writer.flush().with_context(|| format!("writing {}", path.display()))?;
    let bytes = fs::metadata(path)?.len();
    Ok(FileResult {
        path: path.to_path_buf(),
        width: image.width(),
        height: image.height(),
        bytes,
        warnings: Vec::new(),
    })
}

/// Whether there is a single input. Several inputs write `<name><suffix>` into one directory, so
/// their names must differ.
fn distinct_names(files: &[PathBuf]) -> Result<bool> {
    let mut names = HashSet::new();
    if let Some(file) = files.iter().find(|file| !names.insert(stem(file))) {
        return Err(usage(format!(
            "two inputs are named {}: their results would collide",
            stem(file)
        )));
    }
    Ok(files.len() == 1)
}

/// The absolute path to print for a file the user named.
fn shown(path: &Path) -> Result<PathBuf> {
    Ok(absolute(&std::env::current_dir()?.join(path)))
}

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn parent(path: &Path) -> PathBuf {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf()
}
