//! `kit img`: image operations inside the binary, so agents need no Pillow, ImageMagick, sharp
//! or sips.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, Rgb, RgbImage};

use crate::Ctx;
use crate::output::{FileResult, print_files, usage};
use crate::project::{default_out, uid};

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
            ("png" | "webp", Some(_)) => Err(format!("{text}: only JPEG takes a quality")),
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

    fn name(self) -> &'static str {
        match self {
            Format::Png => "PNG",
            Format::Jpeg(_) => "JPEG",
            Format::Webp => "WebP",
        }
    }

    /// The most pixels the format holds on a side.
    fn max_side(self) -> u32 {
        match self {
            Format::Png => u32::MAX,
            Format::Jpeg(_) => 65_535,
            Format::Webp => 16_384,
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
        let Input { path, width, height, .. } = Input::open(file)?;
        let bytes = fs::metadata(&path)?.len();
        results.push(FileResult { path, width, height, bytes, warnings: Vec::new() });
    }
    print_files(ctx.json, &results)
}

fn crop(ctx: &Ctx, args: CropArgs) -> Result<()> {
    let jobs = plan(ctx, std::slice::from_ref(&args.file), args.out.as_deref(), "-crop", None)?;
    let (width, height, format) = (jobs[0].input.width, jobs[0].input.height, jobs[0].format);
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
    check_size(w, h, format)?;
    write_all(ctx, &jobs, |_, image| image.crop_imm(x, y, w, h))
}

fn zoom(ctx: &Ctx, args: ZoomArgs) -> Result<()> {
    let suffix = match (args.scale, args.width) {
        (Some(scale), _) if scale > 0.0 => format!("-x{scale}"),
        (Some(_), _) => return Err(usage("--scale must be above 0")),
        (None, Some(width)) => format!("-w{width}"),
        (None, None) => unreachable!("clap requires --scale or --width"),
    };
    let scaled = |side: u32, scale: f64| (f64::from(side) * scale).round() as u32;
    let size = |input: &Input| match (args.scale, args.width) {
        (Some(scale), _) => (scaled(input.width, scale), scaled(input.height, scale)),
        (None, to_width) => {
            let to_width = to_width.unwrap_or(input.width);
            (to_width, scaled(input.height, f64::from(to_width) / f64::from(input.width)))
        }
    };
    let jobs = plan(ctx, &args.files, args.out.as_deref(), &suffix, None)?;
    for job in &jobs {
        let (to_width, to_height) = size(&job.input);
        check_size(to_width, to_height, job.format)?;
    }
    write_all(ctx, &jobs, |job, image| {
        let ((width, height), (to_width, to_height)) = (image.dimensions(), size(&job.input));
        let filter = match args.filter {
            Some(Filter::Nearest) => FilterType::Nearest,
            Some(Filter::Smooth) => FilterType::Lanczos3,
            None if width.max(height) <= 64 && to_width > width => FilterType::Nearest,
            None => FilterType::Lanczos3,
        };
        resize(&image, to_width, to_height, filter)
    })
}

fn convert(ctx: &Ctx, args: ConvertArgs) -> Result<()> {
    let jobs = plan(ctx, &args.files, args.out.as_deref(), "", Some(args.format))?;
    for job in &jobs {
        check_size(job.input.width, job.input.height, job.format)?;
    }
    write_all(ctx, &jobs, |_, image| image)
}

/// An image to read: its absolute path, the format its results keep (a JPEG at quality 90) and
/// its size from the header.
struct Input {
    path: PathBuf,
    format: Format,
    width: u32,
    height: u32,
}

impl Input {
    /// Reads the header. A file that is missing or is not an image is a usage error.
    fn open(path: &Path) -> Result<Input> {
        let reader = reader(path)?;
        let format = match reader.format() {
            Some(ImageFormat::Jpeg) => Format::Jpeg(90),
            Some(ImageFormat::WebP) => Format::Webp,
            _ => Format::Png,
        };
        let (width, height) = reader.into_dimensions().map_err(|error| unreadable(path, &error))?;
        Ok(Input { path: shown(path)?, format, width, height })
    }

    fn load(&self) -> Result<DynamicImage> {
        reader(&self.path)?.decode().map_err(|error| unreadable(&self.path, &error))
    }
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
}

/// Names every result before anything is written. A `--out` with an image extension is the file
/// for a single input and sets the format; any other `--out` is a directory, and without `--out`
/// it is `img/` in kit's output directory. There a result is `<input name><suffix>` with the
/// extension of its format: `asked` by a flag, or else the input's.
fn plan(
    ctx: &Ctx,
    files: &[PathBuf],
    out: Option<&Path>,
    suffix: &str,
    asked: Option<Format>,
) -> Result<Vec<Job>> {
    let named = match out {
        Some(out) => Format::of_path(out)?,
        None => None,
    };
    let dir = match (out, named) {
        (Some(_), Some(_)) if files.len() > 1 => {
            return Err(usage("with several images, --out must be a directory"));
        }
        (Some(file), Some(_)) => parent(file),
        (Some(dir), None) => dir.to_path_buf(),
        (None, _) => default_out(ctx.project.as_ref(), "img")?,
    };
    let mut jobs = Vec::new();
    for file in files {
        let input = Input::open(file)?;
        let format = Format::choose(asked, named, input.format)?;
        let path = match (out, named) {
            (Some(file), Some(_)) => shown(file)?,
            _ => shown(&dir.join(format!("{}{suffix}.{}", stem(file), format.extension())))?,
        };
        jobs.push(Job { input, path, format });
    }
    check_paths(&jobs, named.is_some())?;
    Ok(jobs)
}

/// Refuses results that would replace an input or one another, by name (on the Mac in any case)
/// or as one file through a symlink or hard link. Only a `--out` that names the single input
/// itself may replace it. Names that do not exist yet can still be one file, and `write_all`
/// catches those.
fn check_paths(jobs: &[Job], exact: bool) -> Result<()> {
    let inputs: Vec<_> = jobs.iter().map(|job| identity(&job.input.path)).collect();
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
        for (other, input) in jobs.iter().zip(&inputs) {
            let own = std::ptr::eq(other, job);
            if *input != Some(target) || own && exact {
                continue;
            }
            let replaced = other.input.path.display();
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

/// Refuses a result that kit could not read back or its format cannot hold.
fn check_size(width: u32, height: u32, format: Format) -> Result<()> {
    let pixels = u64::from(width) * u64::from(height);
    let problem = if pixels == 0 {
        "has no pixels".to_owned()
    } else if pixels > MAX_PIXELS {
        format!("has more than {MAX_PIXELS} pixels")
    } else if width.max(height) > format.max_side() {
        format!("does not fit {}, which holds {} px on a side", format.name(), format.max_side())
    } else {
        return Ok(());
    };
    Err(usage(format!("the result, {width}x{height}, {problem}")))
}

/// Makes and writes the image of each job. The files written before a failure are listed too.
fn write_all(
    ctx: &Ctx,
    jobs: &[Job],
    mut make: impl FnMut(&Job, DynamicImage) -> DynamicImage,
) -> Result<()> {
    let mut results = Vec::new();
    let mut written = HashSet::new();
    let mut failure = None;
    for job in jobs {
        // Names that did not exist can turn out to be one file, as APFS ignores Unicode
        // normalization: no result replaces another one of this run.
        let saved = if identity(&job.path).is_some_and(|file| written.contains(&file)) {
            Err(usage(format!(
                "{}: another result has just been written there",
                job.path.display()
            )))
        } else {
            let image = job.input.load().map(|image| make(job, image));
            image.and_then(|image| save(&image, &job.path, job.format))
        };
        match saved {
            Ok(result) => {
                written.extend(identity(&job.path));
                results.push(result);
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    print_files(ctx.json, &results)?;
    failure.map_or(Ok(()), Err)
}

/// Resizes `image`. A smooth filter mixes neighbouring pixels, so with transparency it works on
/// colours premultiplied by alpha: otherwise the hidden colour of transparent pixels, often
/// black, fringes the edges. 16 bits keep the colour of faint pixels, which 8 bits would round
/// away.
fn resize(image: &DynamicImage, width: u32, height: u32, filter: FilterType) -> DynamicImage {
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

/// Writes `image` as `format` to a new temporary file next to the result and renames it over the
/// result, so a failed write leaves the old file, which may be the input, as it was. An existing
/// file keeps its permissions, without set-id bits.
fn save(image: &DynamicImage, path: &Path, format: Format) -> Result<FileResult> {
    let target = link_target(path)?;
    let dir = parent(&target);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let (temp, file) = temp_file(&dir)?;
    let written = encode(image, file, format).and_then(|()| {
        if let Ok(meta) = fs::symlink_metadata(&target)
            && meta.is_file()
        {
            fs::set_permissions(&temp, fs::Permissions::from_mode(meta.mode() & 0o777))?;
        }
        Ok(fs::rename(&temp, &target)?)
    });
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written.with_context(|| format!("writing {}", path.display()))?;
    let bytes = fs::metadata(&target)?.len();
    let (width, height) = image.dimensions();
    Ok(FileResult { path: path.to_path_buf(), width, height, bytes, warnings: Vec::new() })
}

/// Where a write to `path` goes: through the symlinks of this user, as other image tools write,
/// also when the last one points at nothing yet. Somebody else's symlink is replaced rather than
/// followed, so a link planted in a shared directory cannot aim the image at another file.
fn link_target(path: &Path) -> Result<PathBuf> {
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
fn temp_file(dir: &Path) -> Result<(PathBuf, File)> {
    for attempt in 0..100 {
        let temp = dir.join(format!(".kit-{}-{attempt}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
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
            let color = image.color();
            if color.bytes_per_pixel() == color.channel_count() {
                image.write_with_encoder(PngEncoder::new(&mut writer))?;
            } else if color.has_alpha() {
                image.to_rgba8().write_with_encoder(PngEncoder::new(&mut writer))?;
            } else {
                image.to_rgb8().write_with_encoder(PngEncoder::new(&mut writer))?;
            }
        }
        Format::Webp => {
            image.to_rgba8().write_with_encoder(WebPEncoder::new_lossless(&mut writer))?;
        }
        Format::Jpeg(quality) => {
            let rgb = if see_through(image) { on_white(image) } else { image.to_rgb8() };
            rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut writer, quality))?;
        }
    }
    writer.flush()?;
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
fn shown(path: &Path) -> Result<PathBuf> {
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

fn stem(path: &Path) -> String {
    path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

fn parent(path: &Path) -> PathBuf {
    path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf()
}
