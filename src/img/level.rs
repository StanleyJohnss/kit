//! `kit img level`: brings images to one mean luma, as folio's `normalize.sh` does, so a set of
//! panels sits at the same value.

use std::path::PathBuf;

use anyhow::Result;
use image::imageops::{self, FilterType};
use image::{DynamicImage, GenericImageView, Rgb, RgbImage, Rgba};
use serde::Serialize;

use super::{check_paths, check_size, color, name_results, resize, stats, write_all};
use crate::Ctx;
use crate::output::{FileResult, file_line, print_json, usage};

#[derive(clap::Args)]
pub struct LevelArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// The mean luma to reach, 0 to 255: ffmpeg's YAVG of the image scaled to 400 px wide.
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

/// How an image was brought to the mean luma.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    /// Blended toward `--toward`; the amount is the opacity of the image, 0 to 1.
    Lift,
    /// Darkened with a gamma, the amount, from 0.5 to 1.
    Darken,
}

/// What `level_image` did to an image.
#[derive(Serialize)]
struct Level {
    yavg_before: f64,
    yavg_after: f64,
    mode: Mode,
    amount: f64,
    /// Whether the mean luma lies beyond what the mode reaches: darker than a gamma of 0.5
    /// makes the image, or so close to `--toward` that the image all but vanishes.
    #[serde(skip)]
    short: bool,
}

#[derive(Serialize)]
struct Leveled {
    #[serde(flatten)]
    file: FileResult,
    #[serde(flatten)]
    level: Level,
}

/// The bisection steps, as in `normalize.sh`.
const STEPS: usize = 7;
/// The width YAVG is measured at, as in `normalize.sh`.
const MEASURE_WIDTH: u32 = 400;

pub fn level(ctx: &Ctx, args: LevelArgs) -> Result<()> {
    let target = args.mean_luma;
    if !(0.0..=255.0).contains(&target) {
        return Err(usage("--mean-luma takes 0 to 255"));
    }
    if args.toward[3] < u8::MAX {
        return Err(usage("--toward takes an opaque colour"));
    }
    // A blend toward the colour brings an image no lighter than the colour's own luma.
    let [r, g, b, _] = args.toward.0;
    let ceiling = stats::yavg(&RgbImage::from_pixel(1, 1, Rgb([r, g, b])));
    if target > ceiling {
        let problem =
            format!("lies above the luma of --toward, {ceiling:.1}, the most a lift reaches");
        return Err(usage(format!("--mean-luma {target} {problem}")));
    }
    let (mut jobs, exact) =
        name_results(ctx, &args.files, args.out.as_deref(), "-level", None, None)?;
    for job in &mut jobs {
        if let Some(width) = args.width {
            job.to = job.input.at_width(width);
        }
        check_size(job.to.0, job.to.1, job.format)?;
    }
    check_paths(&jobs, &[], exact)?;
    let mut levels = Vec::new();
    let (results, failure) = write_all(&jobs, None, |job, image| {
        let (made, level) = level_image(image, job.to, target, args.toward);
        levels.push(level);
        Some(made)
    });
    let leveled: Vec<Leveled> = results
        .into_iter()
        .zip(levels)
        .map(|(mut file, level)| {
            if level.short {
                file.warnings.push(format!("mean luma {target} is out of reach"));
            }
            Leveled { file, level }
        })
        .collect();
    if ctx.json {
        print_json(&leveled)?;
    } else {
        for Leveled { mut file, level } in leveled {
            let Level { yavg_before, yavg_after, mode, amount, .. } = level;
            let mode = match mode {
                Mode::Lift => "lift",
                Mode::Darken => "darken",
            };
            let suffix = format!("yavg {yavg_before:.1} → {yavg_after:.1} ({mode} {amount:.2})");
            file.warnings.insert(0, suffix);
            println!("{}", file_line(&file));
        }
    }
    failure.map_or(Ok(()), Err)
}

/// `image` brought to the mean luma `target`, then scaled to `to`, and what was done. A darker
/// image is blended toward `toward`, a lighter one darkened with a gamma below 1; seven steps of
/// bisection find the amount, as in `normalize.sh`.
fn level_image(
    image: &DynamicImage,
    to: (u32, u32),
    target: f64,
    toward: Rgba<u8>,
) -> (DynamicImage, Level) {
    let base = match image.color().has_alpha() {
        true => DynamicImage::ImageRgba8(image.to_rgba8()),
        false => DynamicImage::ImageRgb8(image.to_rgb8()),
    };
    let before = measure(&base);
    let (mode, start, mut high) =
        if before < target { (Mode::Lift, 0.0, 1.0) } else { (Mode::Darken, 0.5, 1.0) };
    let mut low = start;
    let (mut amount, mut made) = (high, base.clone());
    for _ in 0..STEPS {
        amount = (low + high) / 2.0;
        made = apply(&base, mode, amount, toward);
        // A larger opacity of the image is darker; so is a smaller gamma.
        let lighter = measure(&made) > target;
        match (mode, lighter) {
            (Mode::Lift, true) | (Mode::Darken, false) => low = amount,
            _ => high = amount,
        }
    }
    if made.dimensions() != to {
        made = resize(&made, to.0, to.1, FilterType::Lanczos3);
    }
    let after = measure(&made);
    // Every step fell short of the target, and the result misses it by more than a step.
    let short = low == start && (after - target).abs() > 1.0;
    (made, Level { yavg_before: before, yavg_after: after, mode, amount, short })
}

/// The YAVG of `image` scaled to 400 px wide, as `normalize.sh` measures it.
fn measure(image: &DynamicImage) -> f64 {
    let (width, height) = image.dimensions();
    let to_height = (f64::from(height) * f64::from(MEASURE_WIDTH) / f64::from(width)).round();
    let small = imageops::resize(
        &image.to_rgb8(),
        MEASURE_WIDTH,
        (to_height as u32).max(1),
        FilterType::CatmullRom,
    );
    stats::yavg(&small)
}

/// `base` (8 bits, RGB or RGBA) lifted or darkened by `amount`. A lift is ffmpeg's `blend` of
/// the image at opacity `amount` over `toward`. A darkening is ffmpeg's `eq=gamma=amount`: the
/// gamma bends the limited-range luma of BT.601 and keeps the chroma, so the hue stays.
fn apply(base: &DynamicImage, mode: Mode, amount: f64, toward: Rgba<u8>) -> DynamicImage {
    let mut made = base.clone();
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
