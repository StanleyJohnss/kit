//! `kit film web` from a sequence of PNG or JPEG frames: the folder or printf pattern that
//! names them, the check that they share a size and carry no transparency kit cannot flatten,
//! and the loop seam. The agents' loop.py and seam.py did these by hand in acme-mascot.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Result, bail};
use image::codecs::jpeg::JpegDecoder;
use image::codecs::png::PngDecoder;
use image::{DynamicImage, ImageDecoder, Limits, Rgba};
use regex::Regex;

use super::music::median;
use crate::gallery::natural;
use crate::img;
use crate::output::usage;
use crate::process;

/// A mean difference under this (of 255) between the last frame and the first is a repeat.
const REPEAT: f64 = 0.01;

/// The seam is a problem above this many times the median step between frames.
const SEAM_LIMIT: f64 = 2.0;

/// `%d` or `%0Nd` in a pattern's file name. A space-padded `%4d` is not a pattern kit counts.
fn spec() -> Regex {
    Regex::new(r"%(0(\d*))?d").expect("static pattern")
}

/// Whether `web`'s input is a sequence of frames: a folder, or a file name holding `%d` or
/// `%0Nd` that is no existing file (a `%` in a folder name or in an MP4's name is just a
/// character). A PNG or JPEG name with another `%` is a pattern too, for `pattern` to refuse.
pub fn is_frames(input: &Path) -> bool {
    let file = input.file_name().map(|name| name.to_string_lossy());
    input.is_dir()
        || file.is_some_and(|file| {
            file.contains('%')
                && !input.exists()
                && (kind(&file).is_some() || spec().is_match(&file))
        })
}

/// The frames `resolve` found: the files in playing order, the name the default output takes,
/// their kind and a warning about files it skipped.
pub struct Sequence {
    pub paths: Vec<PathBuf>,
    pub label: String,
    pub kind: Kind,
    pub skipped: Option<String>,
}

/// The frames of a folder or a pattern. A folder's frames are its PNG files or its JPEG files,
/// as ffmpeg's concat demuxer reads one codec: the kind with more files plays and the others
/// are skipped with a warning; as many of each exits with 2.
pub fn resolve(input: &Path) -> Result<Sequence> {
    if !input.is_dir() {
        return pattern(input);
    }
    let (mut pngs, mut jpegs) = (Vec::new(), Vec::new());
    let bad = |e: std::io::Error| usage(format!("{}: {e}", input.display()));
    for entry in fs::read_dir(input).map_err(bad)? {
        let entry = entry.map_err(bad)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        match kind(&name).filter(|_| !name.starts_with('.') && entry.path().is_file()) {
            Some(Kind::Png) => pngs.push(name),
            Some(Kind::Jpeg) => jpegs.push(name),
            None => {}
        }
    }
    let shown = input.display();
    let (mut names, kind, others) = match (pngs.len(), jpegs.len()) {
        (0, 0) => return Err(usage(format!("{shown}: no PNG or JPEG frames in the folder"))),
        (png, jpeg) if png == jpeg => {
            return Err(usage(format!(
                "{shown}: {png} PNG and {jpeg} JPEG frames in one folder; keep one kind"
            )));
        }
        (png, jpeg) if png > jpeg => (pngs, Kind::Png, jpeg),
        (png, _) => (jpegs, Kind::Jpeg, png),
    };
    let skipped = (others > 0).then(|| {
        let (used, other) = match kind {
            Kind::Png => ("PNG", "JPEG"),
            Kind::Jpeg => ("JPEG", "PNG"),
        };
        let files = if others == 1 { "file" } else { "files" };
        format!("{others} {other} {files} skipped: the frames are the {} {used} files", names.len())
    });
    names.sort_by(|a, b| natural(a, b));
    let paths = names.iter().map(|name| input.join(name)).collect();
    Ok(Sequence { paths, label: folder_name(input), kind, skipped })
}

/// `dir/name%04d.png` or `.jpg`: every file the pattern matches, counted from the lowest number,
/// which may be any; a number missing between the first and the last exits with 2.
fn pattern(input: &Path) -> Result<Sequence> {
    let shown = input.display();
    let file = input.file_name().map(|name| name.to_string_lossy().into_owned());
    let found = file.as_deref().and_then(kind);
    let (Some(file), Some(kind)) = (file, found) else {
        return Err(usage(format!("{shown}: a pattern of frames ends in .png, .jpg or .jpeg")));
    };
    let caps = spec().captures(&file).filter(|_| file.matches('%').count() == 1);
    let Some(caps) = caps else {
        return Err(usage(format!("{shown}: the file name needs one %d or %04d")));
    };
    let spec_at = caps.get(0).expect("the whole match");
    let width: usize = caps.get(2).and_then(|n| n.as_str().parse().ok()).unwrap_or_default();
    let zero = caps.get(1).is_some();
    let (before, after) = (&file[..spec_at.start()], &file[spec_at.end()..]);
    let dir = img::parent(input);
    let name = |number: u64| match zero {
        true => format!("{before}{number:0width$}{after}"),
        false => format!("{before}{number}{after}"),
    };
    let mut numbers = Vec::new();
    let read = fs::read_dir(&dir).map_err(|e| usage(format!("{}: {e}", dir.display())))?;
    for entry in read {
        let entry = entry.map_err(|e| usage(format!("{}: {e}", dir.display())))?;
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        let digits = entry_name.strip_prefix(before).and_then(|rest| rest.strip_suffix(after));
        let number = digits.filter(|d| d.bytes().all(|b| b.is_ascii_digit()) && !d.is_empty());
        // The name printf would give that number: no number is read from a differently padded name.
        if let Some(number) = number.and_then(|d| d.parse::<u64>().ok())
            && name(number) == entry_name
        {
            numbers.push(number);
        }
    }
    numbers.sort_unstable();
    let Some(&first) = numbers.first() else {
        return Err(usage(format!("{shown}: no file matches the pattern")));
    };
    for (expected, &number) in (first..).zip(&numbers) {
        if number != expected {
            return Err(usage(format!(
                "{shown}: frame {} is missing (the numbering runs {first} to {} with a gap)",
                name(expected),
                numbers.last().copied().unwrap_or(first),
            )));
        }
    }
    let paths = numbers.iter().map(|&number| dir.join(name(number))).collect();
    let stem = before.trim_end_matches(['-', '_', '.', ' ']);
    let label = match stem.is_empty() {
        true => folder_name(&dir),
        false => stem.to_owned(),
    };
    Ok(Sequence { paths, label, kind, skipped: None })
}

fn folder_name(dir: &Path) -> String {
    let name = fs::canonicalize(dir)
        .ok()
        .and_then(|dir| dir.file_name().map(|name| name.to_string_lossy().into_owned()));
    name.filter(|name| !name.is_empty()).unwrap_or_else(|| "frames".into())
}

/// The kinds of frame `web` reads, which ffmpeg also tells by the extension.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Png,
    Jpeg,
}

/// The kind of frame a file name ends in: .png, .jpg or .jpeg in any case.
pub fn kind(name: &str) -> Option<Kind> {
    let ext = Path::new(name).extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(Kind::Png),
        "jpg" | "jpeg" => Some(Kind::Jpeg),
        _ => None,
    }
}

/// What looking through the frames found.
pub struct Scan {
    /// Some frame has a pixel that is not opaque, so `web` flattens the frames onto `--bg`.
    pub transparent: bool,
    /// The step from the last frame to the first against the median step, with `--loop`.
    pub seam: Option<Seam>,
}

pub struct Seam {
    step: f64,
    median: f64,
    /// The last frame's path.
    last: PathBuf,
}

impl Seam {
    /// The result line's text for a seam within the limit, or the problem the seam is.
    pub fn verdict(&self) -> Result<String, String> {
        let last = self.last.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
        if self.step < REPEAT {
            return Err(format!("loop: the last frame {last} repeats the first: drop it"));
        }
        if self.median <= 0.0 {
            return Err(format!(
                "loop seam {:.2} where the frames before it do not change from one to the next",
                self.step
            ));
        }
        let ratio = self.step / self.median;
        if ratio > SEAM_LIMIT {
            return Err(format!(
                "loop seam {ratio:.1}x the median step: the last frame {last} jumps to the first"
            ));
        }
        Ok(format!("loop seam {ratio:.1}x the median step"))
    }
}

/// What one worker found in its run of frames.
struct Part {
    transparent: bool,
    /// The step from each frame of the run to the one before it.
    steps: Vec<f64>,
    first: Option<Vec<u8>>,
    last: Option<Vec<u8>>,
}

/// Opens every frame: all must be `(width, height)`, the first frame's size, and transparent
/// ones need `bg`. With `looped` (and at least two frames) it also measures the steps. Runs of
/// frames go to a few threads of their own.
pub fn scan(
    paths: &[PathBuf],
    (width, height): (u32, u32),
    bg: Option<Rgba<u8>>,
    looped: bool,
) -> Result<Scan> {
    let workers = thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
    let run = paths.len().div_ceil(workers);
    let parts: Vec<Result<Part>> = thread::scope(|scope| {
        let handles: Vec<_> = (0..paths.len().div_ceil(run))
            .map(|worker| {
                let range = worker * run..((worker + 1) * run).min(paths.len());
                scope.spawn(move || part(paths, range, (width, height), bg, looped))
            })
            .collect();
        handles.into_iter().map(|handle| handle.join().expect("scan thread")).collect()
    });
    let mut parts = parts.into_iter().collect::<Result<Vec<_>>>()?;
    let transparent = parts.iter().any(|part| part.transparent);
    let seam = if looped {
        // The median takes the steps in any order.
        let steps: Vec<f64> = parts.iter().flat_map(|part| part.steps.iter().copied()).collect();
        let first = parts.first_mut().and_then(|part| part.first.take());
        let last = parts.last_mut().and_then(|part| part.last.take());
        let (first, last) = first.zip(last).expect("a looped scan keeps both ends");
        let path = paths.last().expect("a scan has frames").clone();
        Some(Seam { step: difference(&last, &first), median: median(&steps), last: path })
    } else {
        None
    };
    Ok(Scan { transparent, seam })
}

fn part(
    paths: &[PathBuf],
    range: std::ops::Range<usize>,
    size: (u32, u32),
    bg: Option<Rgba<u8>>,
    looped: bool,
) -> Result<Part> {
    let mut part = Part { transparent: false, steps: Vec::new(), first: None, last: None };
    let mut previous = None;
    // A run after the first needs the frame before it for its first step.
    if looped && range.start > 0 {
        previous = load(&paths[range.start - 1], size, bg, true)?.pixels;
    }
    for index in range.clone() {
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let frame = load(&paths[index], size, bg, looped)?;
        part.transparent |= frame.transparent;
        if let Some(pixels) = frame.pixels {
            if let Some(previous) = &previous {
                part.steps.push(difference(previous, &pixels));
            }
            if index == 0 {
                part.first = Some(pixels.clone());
            }
            if index + 1 == paths.len() {
                part.last = Some(pixels.clone());
            }
            previous = Some(pixels);
        }
    }
    Ok(part)
}

struct Frame {
    transparent: bool,
    /// The RGB bytes, over `bg` where the frame is transparent; only when asked for.
    pixels: Option<Vec<u8>>,
}

/// The size of a frame, from its header.
pub fn dimensions(path: &Path) -> Result<(u32, u32)> {
    match is_jpeg(path) {
        true => jpeg_size(path),
        false => Ok(decoder(path)?.dimensions()),
    }
}

fn is_jpeg(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    kind(&name) == Some(Kind::Jpeg)
}

/// A JPEG's size from its frame header (SOF), read without the rest of the file: the image
/// crate's JPEG decoder reads the whole file before it gives the size. Without `--loop`, kit does
/// not decode JPEG pixels (ffmpeg reads them directly), so lossless (SOF3), 12-bit and over-512-MiB
/// JPEG frames are accepted from their SOF header here. A file the header scan cannot follow
/// (bytes between segments, which the decoder skips, or a non-JPEG file) falls back to the
/// decoder, which reads such a file or refuses it with its own message.
fn jpeg_size(path: &Path) -> Result<(u32, u32)> {
    match jpeg_header(path) {
        Some((_, width, height)) => Ok((width, height)),
        None => Ok(decoder(path)?.dimensions()),
    }
}

/// The first frame header's marker and size, or `None` where the segments do not follow each
/// other as the standard lays them out.
fn jpeg_header(path: &Path) -> Option<(u8, u32, u32)> {
    let mut reader = std::io::BufReader::new(fs::File::open(path).ok()?);
    let byte = |reader: &mut std::io::BufReader<fs::File>| -> Option<u8> {
        let mut one = [0u8];
        reader.read_exact(&mut one).ok()?;
        Some(one[0])
    };
    if (byte(&mut reader)?, byte(&mut reader)?) != (0xFF, 0xD8) {
        return None;
    }
    loop {
        if byte(&mut reader)? != 0xFF {
            return None;
        }
        let mut marker = byte(&mut reader)?;
        while marker == 0xFF {
            marker = byte(&mut reader)?;
        }
        // Markers without a length: TEM, the restart markers and a second start of image.
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        // End of image or start of scan before any frame header.
        if matches!(marker, 0xD9 | 0xDA) {
            return None;
        }
        let length = u16::from_be_bytes([byte(&mut reader)?, byte(&mut reader)?]);
        // Start of frame, baseline to lossless (SOF0..=SOF15); C4 (DHT), C8 (JPG) and CC (DAC) are
        // not frame headers. ITU-T T.81 B.2.2: Lf = 8 + 3 * Nf, precision 2..=16, Nf >= 1.
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let mut header = [0u8; 6];
            reader.read_exact(&mut header).ok()?;
            let precision = header[0];
            let height = u32::from(u16::from_be_bytes([header[1], header[2]]));
            let width = u32::from(u16::from_be_bytes([header[3], header[4]]));
            let components = header[5];
            let valid_len = components >= 1 && length == 8 + 3 * u16::from(components);
            let valid_bits = (2..=16).contains(&precision);
            return (valid_len && valid_bits && width > 0 && height > 0)
                .then_some((marker, width, height));
        }
        reader.seek_relative(i64::from(length.checked_sub(2)?)).ok()?;
    }
}

/// A frame is what its name says, a PNG or a JPEG: a JPEG named .png exits 2, as ffmpeg would
/// read it by its extension too.
fn decoder(path: &Path) -> Result<Box<dyn ImageDecoder>> {
    let is_jpeg = is_jpeg(path);
    let what = if is_jpeg { "JPEG" } else { "PNG" };
    let bad =
        |e: &dyn std::fmt::Display| usage(format!("{}: not a {what} frame: {e}", path.display()));
    let file = fs::File::open(path).map_err(|e| usage(format!("{}: {e}", path.display())))?;
    // The decoder's own limits do not cover the pixels `from_decoder` allocates from the header's
    // size, so the decoded size is held to the default allocation limit here: a header that
    // claims 40000x40000 fails at once, not in every scan thread's allocation.
    let limits = Limits::default();
    let max = limits.max_alloc.unwrap_or(u64::MAX);
    let reader = std::io::BufReader::new(file);
    let decoder: Box<dyn ImageDecoder> = if is_jpeg {
        let mut decoder = JpegDecoder::new(reader).map_err(|e| bad(&e))?;
        decoder.set_limits(limits).map_err(|e| bad(&e))?;
        Box::new(decoder)
    } else {
        Box::new(PngDecoder::with_limits(reader, limits).map_err(|e| bad(&e))?)
    };
    if decoder.total_bytes() > max {
        let (width, height) = decoder.dimensions();
        return Err(usage(format!(
            "{}: {width}x{height} is too large to decode (over {} MiB)",
            path.display(),
            max >> 20
        )));
    }
    Ok(decoder)
}

/// Reads one frame. A JPEG, or a PNG without an alpha channel, is opaque and, unless the pixels
/// are wanted, is not decoded (a JPEG's header alone is read); a PNG with a channel is checked
/// for a pixel that is not opaque.
fn load(path: &Path, size: (u32, u32), bg: Option<Rgba<u8>>, pixels: bool) -> Result<Frame> {
    let check = |found: (u32, u32)| match found == size {
        true => Ok(()),
        false => Err(usage(format!(
            "{}: {}x{}, but the first frame is {}x{}",
            path.display(),
            found.0,
            found.1,
            size.0,
            size.1
        ))),
    };
    if is_jpeg(path) && !pixels {
        check(jpeg_size(path)?)?;
        return Ok(Frame { transparent: false, pixels: None });
    }
    let decoder = decoder(path)?;
    check(decoder.dimensions())?;
    let alpha = decoder.color_type().has_alpha();
    if !alpha && !pixels {
        return Ok(Frame { transparent: false, pixels: None });
    }
    let image = DynamicImage::from_decoder(decoder)
        .map_err(|e| usage(format!("{}: {e}", path.display())))?;
    let transparent = alpha && !opaque(&image);
    let Some(bg) = bg.filter(|_| transparent) else {
        if transparent {
            return Err(usage(format!(
                "{}: the frame has transparency and an MP4 carries no alpha: \
                 pass --bg COLOR to flatten the frames onto",
                path.display()
            )));
        }
        return Ok(Frame { transparent, pixels: pixels.then(|| image.to_rgb8().into_raw()) });
    };
    let flat = img::flatten(&image, bg);
    Ok(Frame { transparent, pixels: pixels.then(|| flat.to_rgb8().into_raw()) })
}

/// Whether every pixel of `image` is opaque, read from its own buffer: the PNG decoder gives
/// grey or RGB with alpha, at 8 or 16 bits.
fn opaque(image: &DynamicImage) -> bool {
    // A 16-bit alpha this high rounds to 255 at 8 bits, and counts as opaque.
    const OPAQUE16: u16 = 65407;
    match image {
        DynamicImage::ImageRgba8(buffer) => buffer.pixels().all(|pixel| pixel[3] == u8::MAX),
        DynamicImage::ImageLumaA8(buffer) => buffer.pixels().all(|pixel| pixel[1] == u8::MAX),
        DynamicImage::ImageRgba16(buffer) => buffer.pixels().all(|pixel| pixel[3] >= OPAQUE16),
        DynamicImage::ImageLumaA16(buffer) => buffer.pixels().all(|pixel| pixel[1] >= OPAQUE16),
        other => other.to_rgba8().pixels().all(|pixel| pixel[3] == u8::MAX),
    }
}

/// The mean absolute difference of two frames' bytes, 0 to 255.
fn difference(a: &[u8], b: &[u8]) -> f64 {
    let total: u64 = a.iter().zip(b).map(|(&x, &y)| u64::from(x.abs_diff(y))).sum();
    total as f64 / a.len().max(1) as f64
}

/// The concat demuxer's list for ffmpeg's stdin: each frame shown for one step of `fps`. The
/// `file:` makes a path ffmpeg's own, since a list read from a pipe would otherwise open the
/// frames as pipes. Single quotes in a name are escaped for the list's quoting; a name with a
/// newline would add directives and exits with 2. Each frame would keep the image demuxer's
/// 1/25 s time base, which rounds frame times to 40 ms and makes the fps filter drop and repeat
/// frames above 25 fps, so `option framerate` gives it the frame rate. `option pattern_type none`
/// keeps a `%d` in the folder's path from being read as a sequence pattern. The demuxer ignores the
/// time of the last entry, so the last frame is listed twice and the encode stops after the
/// frames there are (`-frames:v`).
pub fn list(paths: &[PathBuf], fps: f64) -> Result<Vec<u8>> {
    let mut text = String::from("ffconcat version 1.0\n");
    for path in paths.iter().chain(paths.last()) {
        let absolute = fs::canonicalize(path)?;
        let name = absolute.to_string_lossy();
        if name.contains(['\n', '\r']) {
            return Err(usage(format!("{}: a newline in a frame's path", path.display())));
        }
        let quoted = name.replace('\'', "'\\''");
        text.push_str(&format!(
            "file 'file:{quoted}'\noption pattern_type none\noption framerate {fps}\nduration {:.9}\n",
            1.0 / fps
        ));
    }
    Ok(text.into_bytes())
}

/// ffmpeg's colour for `bg`, which `web` draws the frames over.
pub fn ffmpeg_color(bg: Rgba<u8>) -> String {
    format!("0x{:02x}{:02x}{:02x}", bg[0], bg[1], bg[2])
}

/// The graph that puts the frames at the frame rate (`fps`; none for a single frame, such as a
/// poster) and, when `bg` is given, over its colour; `scale` is the end of it. Without `bg` the
/// frames go straight to `scale`.
pub fn graph(
    bg: Option<Rgba<u8>>,
    (width, height): (u32, u32),
    fps: Option<f64>,
    scale: &str,
) -> (&'static str, String) {
    let rate = fps.map(|fps| format!("fps={fps},")).unwrap_or_default();
    match bg {
        None => ("-vf", format!("{rate}{scale}")),
        Some(bg) => {
            let source_rate = fps.map(|fps| format!(":r={fps}")).unwrap_or_default();
            (
                "-filter_complex",
                format!(
                    "color=c={}:s={width}x{height}{source_rate},format=rgb24[bg];\
                     [0:v]{rate}format=rgba[fg];[bg][fg]overlay=shortest=1:format=rgb,{scale}",
                    ffmpeg_color(bg)
                ),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes between two segments stop the header scan, and the decoder, which skips them,
    /// still gives the size.
    #[test]
    fn jpeg_with_bytes_between_segments() {
        let image = image::RgbImage::from_pixel(7, 5, image::Rgb([10, 20, 30]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg).encode_image(&image).unwrap();
        // After SOI and the first segment, which the encoder writes as APP0 or DQT.
        let first = 4 + usize::from(u16::from_be_bytes([jpeg[4], jpeg[5]]));
        jpeg.splice(first..first, [0x00, 0x00]);
        let path = std::env::temp_dir().join(format!("kit-frame-{}.jpg", std::process::id()));
        fs::write(&path, &jpeg).unwrap();
        let (scanned, size) = (jpeg_header(&path), dimensions(&path));
        fs::remove_file(&path).unwrap();
        assert!(scanned.is_none());
        assert_eq!(size.unwrap(), (7, 5));
    }

    /// Minimal JPEG with the given SOF marker, bit precision and dimensions.
    fn minimal_sof_jpeg(marker: u8, precision: u8, width: u16, height: u16) -> Vec<u8> {
        let [hh, hl] = height.to_be_bytes();
        let [wh, wl] = width.to_be_bytes();
        // SOI, SOF (Lf = 8 + 3*3 = 17), 3 component specs, EOI.
        vec![
            0xFF, 0xD8, 0xFF, marker, 0x00, 17, precision, hh, hl, wh, wl, 3, 1, 0x11, 0, 2, 0x11,
            0, 3, 0x11, 0, 0xFF, 0xD9,
        ]
    }

    /// Lossless (SOF3), 12-bit and over-512-MiB JPEGs are accepted without `--loop`, where ffmpeg
    /// reads them directly, while `--loop` still refuses frames the Rust decoder cannot decode.
    #[test]
    fn jpeg_lossless_12bit_and_huge_accepted_without_loop() {
        let dir = std::env::temp_dir().join(format!("kit-jpeg-variants-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let cases = [
            ("sof3.jpg", minimal_sof_jpeg(0xC3, 8, 640, 480), (640, 480)),
            ("12bit.jpg", minimal_sof_jpeg(0xC1, 12, 800, 600), (800, 600)),
            ("huge.jpg", minimal_sof_jpeg(0xC0, 8, 16_000, 12_000), (16_000, 12_000)),
        ];
        for (name, bytes, expected) in cases {
            let path = dir.join(name);
            fs::write(&path, bytes).unwrap();
            assert_eq!(dimensions(&path).unwrap(), expected, "{name} dimensions");
            let scanned = scan(std::slice::from_ref(&path), expected, None, false).unwrap();
            assert!(!scanned.transparent);
            assert!(scanned.seam.is_none());
            // With `--loop`, decoding must refuse unsupported/oversized JPEGs cleanly with exit 2.
            let err = scan(&[path.clone(), path], expected, None, true).err().unwrap();
            assert!(crate::output::is_usage(&err), "{name} with --loop: {err:#}");
        }

        // A PNG renamed .jpg is still refused as not a JPEG frame.
        let fake = dir.join("fake.jpg");
        let png_img = image::RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3]));
        png_img.save_with_format(&fake, image::ImageFormat::Png).unwrap();
        let err = dimensions(&fake).unwrap_err();
        assert!(crate::output::is_usage(&err), "fake jpg: {err:#}");

        let _ = fs::remove_dir_all(&dir);
    }
}
