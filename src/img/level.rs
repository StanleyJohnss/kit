//! `kit img level`: brings images to one mean luma, as folio's `normalize.sh` does, so a set of
//! panels sits at the same value.

use std::path::PathBuf;

use anyhow::Result;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, GenericImageView, Rgba};
use serde::Serialize;

use super::{check_paths, check_size, color, name_results, resize, scale_side, stats, write_all};
use crate::Ctx;
use crate::output::{FileResult, file_line, print_json, usage};

#[derive(clap::Args)]
pub struct LevelArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// The mean luma to reach, 0 to 255: the YAVG of the visible pixels of the image scaled to
    /// 400 px wide.
    #[arg(long, value_name = "L")]
    mean_luma: f64,
    /// The opaque colour a darker image is blended toward: #rgb, #rrggbb, white or black.
    #[arg(long, default_value = "white", value_parser = color)]
    toward: Rgba<u8>,
    /// Then scale each result to this width with Lanczos.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    width: Option<u32>,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// How an image is brought to the mean luma.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    /// Blended toward `--toward`; the amount is the opacity of the image, 0 to 1.
    Lift,
    /// Darkened with a gamma, the amount, from 0.5 to 1.
    Darken,
}

impl Mode {
    /// The smallest amount: the most a lift or a darkening does.
    fn bound(self) -> f64 {
        match self {
            Mode::Lift => 0.0,
            Mode::Darken => 0.5,
        }
    }
}

/// What `level_image` did to an image.
#[derive(Serialize)]
struct Level {
    yavg_before: f64,
    yavg_after: f64,
    mode: Mode,
    amount: f64,
}

/// An image's result: the image to write, or `None` to write it as it is, what was done, and
/// the warnings for its line.
struct Leveling {
    made: Option<DynamicImage>,
    level: Option<Level>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Leveled {
    #[serde(flatten)]
    file: FileResult,
    /// None for a fully transparent image.
    #[serde(flatten)]
    level: Option<Level>,
}

/// The bisection steps for the gamma on the 400 px copy: they leave it within 0.5 / 4096.
const STEPS: usize = 12;
/// The steps that measure full-size results when the first one misses by more than `MISS`.
const FULL_STEPS: usize = 3;
const MISS: f64 = 1.0;
/// The width YAVG is measured at, as in `normalize.sh`.
const MEASURE_WIDTH: u32 = 400;

pub fn level(ctx: &Ctx, args: LevelArgs) -> Result<()> {
    let (target, toward) = (args.mean_luma, args.toward);
    if !(0.0..=255.0).contains(&target) {
        return Err(usage("--mean-luma takes 0 to 255"));
    }
    if toward[3] < u8::MAX {
        return Err(usage("--toward takes an opaque colour"));
    }
    // A blend toward the colour brings an image no lighter than the colour's own luma.
    let [r, g, b, _] = toward.0.map(u64::from);
    let ceiling = stats::mean_luma([r, g, b], 1.0);
    let (mut jobs, exact) =
        name_results(ctx, &args.files, args.out.as_deref(), "-level", None, None)?;
    for job in &mut jobs {
        if let Some(width) = args.width {
            job.to = job.input.at_width(width);
        }
        check_size(job.to.0, job.to.1, job.format)?;
    }
    check_paths(&jobs, &[], exact)?;
    // When a blend cannot reach the mean luma, an image that needs one stops the run before
    // anything is written. The first image is decoded once.
    let mut first = None;
    if target > ceiling {
        for job in &jobs {
            let image = job.input.load()?;
            if visible_yavg(&shrink(&eight_bit(&image))).is_some_and(|before| before < target) {
                return Err(usage(format!(
                    "{}: --mean-luma {target} lies above the luma of --toward, {ceiling:.1}, the \
                     most a blend toward it reaches",
                    job.input.path.display()
                )));
            }
            first.get_or_insert(image);
        }
    }
    let mut outcomes = Vec::new();
    let (results, failure) = write_all(&jobs, first, |job, image| {
        let Leveling { made, level, warnings } =
            level_image(image, job.to, target, ceiling, toward);
        outcomes.push((level, warnings));
        made
    });
    let leveled: Vec<Leveled> = results
        .into_iter()
        .zip(outcomes)
        .map(|(mut file, (level, warnings))| {
            file.warnings.extend(warnings);
            Leveled { file, level }
        })
        .collect();
    if ctx.json {
        print_json(&leveled)?;
    } else {
        for Leveled { mut file, level } in leveled {
            if let Some(Level { yavg_before, yavg_after, mode, amount }) = level {
                let mode = match mode {
                    Mode::Lift => "lift",
                    Mode::Darken => "darken",
                };
                let before = yavg_before;
                let suffix = format!("yavg {before:.1} → {yavg_after:.1} ({mode} {amount:.2})");
                file.warnings.insert(0, suffix);
            }
            println!("{}", file_line(&file));
        }
    }
    failure.map_or(Ok(()), Err)
}

/// `image` brought to the mean luma `target` and scaled to `to`. A darker image is blended
/// toward `toward`, whose luma is `ceiling`, a lighter one darkened with a gamma below 1. The
/// amount is found on the 400 px copy; when the full-size result misses by more than `MISS`, up
/// to `FULL_STEPS` more amounts are tried on full-size results, and the closest one is kept.
fn level_image(
    image: &DynamicImage,
    to: (u32, u32),
    target: f64,
    ceiling: f64,
    toward: Rgba<u8>,
) -> Leveling {
    let base = eight_bit(image);
    let small = shrink(&base);
    let Some(before) = visible_yavg(&small) else {
        let warnings = vec!["fully transparent, left as is".to_owned()];
        return Leveling { made: None, level: None, warnings };
    };
    let mut warnings = Vec::new();
    if !matches!(image.color(), ColorType::Rgb8 | ColorType::Rgba8) {
        let kind = if image.color().has_alpha() { "RGBA" } else { "RGB" };
        warnings.push(format!("written as 8-bit {kind}"));
    }
    let mode = if before < target { Mode::Lift } else { Mode::Darken };
    let render = |amount: f64| {
        let mut made = apply(base.clone(), mode, amount, toward);
        if made.dimensions() != to {
            made = resize(&made, to.0, to.1, FilterType::Lanczos3);
        }
        let after = visible_yavg(&shrink(&made)).unwrap_or(before);
        (made, after)
    };
    let mut amount = plan(&small, mode, before, target, ceiling, toward);
    let (mut made, mut after) = render(amount);
    let mut tried = vec![(amount, after)];
    for _ in 0..FULL_STEPS {
        if (after - target).abs() <= MISS {
            break;
        }
        // First the copy's amount for a target moved by the miss, then secant steps between
        // the last two full-size results.
        let next = match tried[..] {
            [(_, missed)] => plan(&small, mode, before, 2.0 * target - missed, ceiling, toward),
            [.., (a0, y0), (a1, y1)] if y1 != y0 => a1 + (target - y1) * (a1 - a0) / (y1 - y0),
            _ => break,
        };
        let next = next.clamp(mode.bound(), 1.0);
        if tried.iter().any(|&(tried, _)| tried == next) {
            break;
        }
        let (candidate, measured) = render(next);
        tried.push((next, measured));
        if (measured - target).abs() < (after - target).abs() {
            (made, after, amount) = (candidate, measured, next);
        }
    }
    let missed = (after - target).abs() > MISS;
    match mode {
        Mode::Darken if missed && after > target && amount == mode.bound() => {
            warnings.push(format!("mean luma {target} is out of reach"));
        }
        _ if missed => warnings.push(format!("landed at {after:.1}")),
        Mode::Lift if amount < 0.05 => {
            warnings.push(format!("only {:.1}% of the image is left", amount * 100.0));
        }
        _ => {}
    }
    let level = Level { yavg_before: before, yavg_after: after, mode, amount };
    Leveling { made: Some(made), level: Some(level), warnings }
}

/// The amount that brings `small`, the 400 px copy with a mean luma of `before`, to `target`.
/// A lift is solved: the luma is affine in the opacity, `before` at 1 and `ceiling`, the luma of
/// `toward`, at 0. A gamma is found by bisection, and is 0.5 when even that leaves the copy
/// lighter than `target`.
fn plan(
    small: &DynamicImage,
    mode: Mode,
    before: f64,
    target: f64,
    ceiling: f64,
    toward: Rgba<u8>,
) -> f64 {
    if let Mode::Lift = mode {
        return ((ceiling - target) / (ceiling - before)).clamp(0.0, 1.0);
    }
    let (mut low, mut high) = (0.5, 1.0);
    for _ in 0..STEPS {
        let gamma = (low + high) / 2.0;
        // A smaller gamma is darker.
        let made = apply(small.clone(), Mode::Darken, gamma, toward);
        if visible_yavg(&made).is_some_and(|luma| luma > target) {
            high = gamma;
        } else {
            low = gamma;
        }
    }
    if low == 0.5 { low } else { (low + high) / 2.0 }
}

/// `image` as 8-bit RGBA when it has transparency, else as 8-bit RGB.
fn eight_bit(image: &DynamicImage) -> DynamicImage {
    match image.color().has_alpha() {
        true => DynamicImage::ImageRgba8(image.to_rgba8()),
        false => DynamicImage::ImageRgb8(image.to_rgb8()),
    }
}

/// `image` scaled to 400 px wide, as `normalize.sh` measures it, in 8 bits.
fn shrink(image: &DynamicImage) -> DynamicImage {
    let (width, height) = image.dimensions();
    let scale = f64::from(MEASURE_WIDTH) / f64::from(width);
    let height = scale_side(f64::from(height), scale);
    eight_bit(&resize(image, MEASURE_WIDTH, height, FilterType::CatmullRom))
}

/// The mean luma of what shows of `image`: each pixel weighed by its alpha, so the hidden
/// colour of transparent pixels counts for nothing, and an opaque image gets ffmpeg's YAVG.
/// None when nothing shows.
fn visible_yavg(image: &DynamicImage) -> Option<f64> {
    let (mut sums, mut weight) = ([0u64; 3], 0u64);
    for (_, _, Rgba([r, g, b, alpha])) in image.pixels() {
        let alpha = u64::from(alpha);
        for (sum, channel) in sums.iter_mut().zip([r, g, b]) {
            *sum += u64::from(channel) * alpha;
        }
        weight += alpha;
    }
    (weight > 0).then(|| stats::mean_luma(sums, weight as f64))
}

/// `made` (8 bits, RGB or RGBA) lifted or darkened by `amount`, its alpha kept. A lift is
/// ffmpeg's `blend` of the image at opacity `amount` over `toward`. A darkening is ffmpeg's
/// `eq=gamma=amount`: the gamma bends the limited-range luma of BT.601 and keeps the chroma.
fn apply(mut made: DynamicImage, mode: Mode, amount: f64, toward: Rgba<u8>) -> DynamicImage {
    let (bytes, channels): (&mut [u8], usize) = match &mut made {
        DynamicImage::ImageRgba8(image) => (image, 4),
        DynamicImage::ImageRgb8(image) => (image, 3),
        _ => unreachable!("level works on 8-bit RGB or RGBA"),
    };
    match mode {
        Mode::Lift => {
            let lut: [[u8; 256]; 3] = [0, 1, 2].map(|channel| {
                let under = f64::from(toward[channel]) * (1.0 - amount);
                std::array::from_fn(|value| (value as f64 * amount + under).round() as u8)
            });
            for pixel in bytes.chunks_exact_mut(channels) {
                for (value, lut) in pixel.iter_mut().zip(&lut) {
                    *value = lut[usize::from(*value)];
                }
            }
        }
        Mode::Darken => {
            // eq's table: 256 times the bent luma, cut to whole steps and to 255.
            let lut: [f64; 256] = std::array::from_fn(|luma| {
                (256.0 * (luma as f64 / 255.0).powf(1.0 / amount)).floor().min(255.0)
            });
            for pixel in bytes.chunks_exact_mut(channels) {
                let [r, g, b] = [0, 1, 2].map(|channel| f64::from(pixel[channel]));
                let luma = (16.0 + (0.299 * r + 0.587 * g + 0.114 * b) * 219.0 / 255.0).round();
                let shift = (lut[luma as usize] - luma) * 255.0 / 219.0;
                for value in &mut pixel[..3] {
                    *value = (f64::from(*value) + shift).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    made
}
