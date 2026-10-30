//! `kit img stats`: the content box, coverage, mean luma, main colours and chosen pixels of
//! images, read without writing anything.

use std::path::PathBuf;

use anyhow::Result;
use image::{RgbImage, Rgba};
use serde::Serialize;

use super::{Input, THRESHOLD, color, numbers};
use crate::Ctx;
use crate::output::{print_json, usage};

#[derive(clap::Args)]
pub struct StatsArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Content is the pixels whose alpha, 0 to 255, is above this.
    #[arg(long, default_value_t = 0, conflicts_with = "bg")]
    alpha: u8,
    /// Content is the pixels that, laid over this opaque colour, differ from it by more than 24
    /// in a channel: #rgb, #rrggbb, white or black.
    #[arg(long, value_parser = color)]
    bg: Option<Rgba<u8>>,
    /// Also print the pixel at this point; repeat for more.
    #[arg(long, value_name = "X,Y", value_parser = numbers::<u32, 2>)]
    at: Vec<[u32; 2]>,
    /// How many of the most common colours to print.
    #[arg(long, default_value_t = 5)]
    colors: usize,
}

#[derive(Serialize)]
struct Stats {
    path: PathBuf,
    width: u32,
    height: u32,
    /// X, Y, width and height of the box around the content; none when there is none.
    #[serde(rename = "box")]
    area: Option<[u32; 4]>,
    /// The content's share of the image's pixels, in percent.
    coverage: f64,
    /// The mean luma, 0 to 255, as ffmpeg's `format=gray,signalstats` YAVG.
    yavg: f64,
    colors: Vec<Share>,
    points: Vec<Point>,
}

#[derive(Serialize)]
struct Share {
    color: String,
    /// The share of the content pixels, in percent.
    share: f64,
}

#[derive(Serialize)]
struct Point {
    x: u32,
    y: u32,
    color: String,
}

pub fn stats(ctx: &Ctx, args: StatsArgs) -> Result<()> {
    if args.bg.is_some_and(|bg| bg[3] < u8::MAX) {
        return Err(usage("--bg takes an opaque colour"));
    }
    // Every file's header and every point are checked before anything is printed; a file that
    // fails to decode stops the run after the lines of the files before it.
    let inputs: Vec<Input> =
        args.files.iter().map(|file| Input::open(file)).collect::<Result<_>>()?;
    for input in &inputs {
        if let Some([x, y]) = args.at.iter().find(|[x, y]| *x >= input.width || *y >= input.height)
        {
            let (path, width, height) = (input.path.display(), input.width, input.height);
            return Err(usage(format!("{path}: {x},{y} lies outside its {width}x{height}")));
        }
    }
    let mut all = Vec::new();
    for input in &inputs {
        let stats = measure(input, &args)?;
        if ctx.json {
            all.push(stats);
        } else {
            print_stats(&stats);
        }
    }
    if ctx.json { print_json(&all) } else { Ok(()) }
}

/// A pixel laid over the opaque `bg`.
fn over(pixel: &Rgba<u8>, bg: &Rgba<u8>) -> [u8; 3] {
    let alpha = u32::from(pixel[3]);
    [0, 1, 2].map(|channel| {
        let (top, under) = (u32::from(pixel[channel]), u32::from(bg[channel]));
        ((top * alpha + under * (255 - alpha) + 127) / 255) as u8
    })
}

fn measure(input: &Input, args: &StatsArgs) -> Result<Stats> {
    let image = input.load()?.into_rgba8();
    let (width, height) = image.dimensions();
    // The colour of a content pixel as it is counted: with --bg, laid over the colour, and
    // content when it then differs from it.
    let content = |pixel: &Rgba<u8>| match &args.bg {
        Some(bg) => {
            let shown = over(pixel, bg);
            let differs = shown.iter().zip(&bg.0).any(|(&p, &q)| p.abs_diff(q) > THRESHOLD);
            differs.then_some(shown)
        }
        None => (pixel[3] > args.alpha).then(|| [pixel[0], pixel[1], pixel[2]]),
    };
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    let mut covered = 0u64;
    let mut sums = [0u64; 3];
    // The content's colours by 5 bits a channel: the pixels and the sums of their channels.
    let mut buckets = vec![[0u64; 4]; 1 << 15];
    for (x, y, pixel) in image.enumerate_pixels() {
        let [r, g, b, _] = pixel.0;
        for (sum, channel) in sums.iter_mut().zip([r, g, b]) {
            *sum += u64::from(channel);
        }
        let Some([r, g, b]) = content(pixel) else {
            continue;
        };
        covered += 1;
        (left, top) = (left.min(x), top.min(y));
        (right, bottom) = (right.max(x), bottom.max(y));
        let key = usize::from(r >> 3) << 10 | usize::from(g >> 3) << 5 | usize::from(b >> 3);
        let bucket = &mut buckets[key];
        bucket[0] += 1;
        bucket[1] += u64::from(r);
        bucket[2] += u64::from(g);
        bucket[3] += u64::from(b);
    }
    let pixels = (u64::from(width) * u64::from(height)).max(1) as f64;
    let yavg = mean_luma(sums, pixels);
    let area = (covered > 0).then(|| [left, top, right - left + 1, bottom - top + 1]);
    let mut common: Vec<&[u64; 4]> = buckets.iter().filter(|bucket| bucket[0] > 0).collect();
    common.sort_by(|a, b| b[0].cmp(&a[0]));
    let colors = common
        .into_iter()
        .take(args.colors)
        .map(|&[count, r, g, b]| {
            let mean = |sum: u64| (sum + count / 2) / count;
            Share {
                color: format!("#{:02x}{:02x}{:02x}", mean(r), mean(g), mean(b)),
                share: count as f64 * 100.0 / covered as f64,
            }
        })
        .collect();
    let points = args
        .at
        .iter()
        .map(|&[x, y]| {
            let [r, g, b, a] = image.get_pixel(x, y).0;
            Point { x, y, color: format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
        })
        .collect();
    Ok(Stats {
        path: input.path.clone(),
        width,
        height,
        area,
        coverage: covered as f64 * 100.0 / pixels,
        yavg,
        colors,
        points,
    })
}

/// The mean luma of an image, 0 to 255, as ffmpeg's `format=gray,signalstats` YAVG.
pub(super) fn yavg(image: &RgbImage) -> f64 {
    let mut sums = [0u64; 3];
    for pixel in image.pixels() {
        for (sum, &channel) in sums.iter_mut().zip(&pixel.0) {
            *sum += u64::from(channel);
        }
    }
    let (width, height) = image.dimensions();
    mean_luma(sums, (u64::from(width) * u64::from(height)).max(1) as f64)
}

/// The mean luma of `pixels` whose red, green and blue add up to `sums`.
fn mean_luma(sums: [u64; 3], pixels: f64) -> f64 {
    let [r, g, b] = sums.map(|sum| sum as f64);
    (0.299 * r + 0.587 * g + 0.114 * b) / pixels
}

fn print_stats(stats: &Stats) {
    let Stats { path, width, height, area, coverage, yavg, colors, points } = stats;
    let area = area.map_or("none".to_string(), |[x, y, w, h]| format!("{x},{y},{w},{h}"));
    let mut line = format!(
        "{} {width}x{height} box {area} coverage {} yavg {yavg:.2}",
        path.display(),
        percent(*coverage)
    );
    if !colors.is_empty() {
        line.push_str(" colors");
        for Share { color, share } in colors {
            line.push_str(&format!(" {color} {}", percent(*share)));
        }
    }
    println!("{line}");
    for Point { x, y, color } in points {
        println!("  {x},{y} {color}");
    }
}

/// A share with one decimal, never rounded to 0 when above it or to 100 when below it: as
/// `<0.01%` (as `kit img diff` writes it), with two decimals below 0.1, and as `>99.9%`.
fn percent(share: f64) -> String {
    match share {
        0.0 => "0.0%".to_owned(),
        share if share < 0.01 => "<0.01%".to_owned(),
        share if share < 0.1 => format!("{share:.2}%"),
        share if share > 99.9 && share < 100.0 => ">99.9%".to_owned(),
        share => format!("{share:.1}%"),
    }
}
