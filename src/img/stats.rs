//! `kit img stats`: the content box, coverage, mean luma, main colours and chosen pixels of
//! images, read without writing anything.

use std::path::PathBuf;

use anyhow::Result;
use image::Rgba;
use serde::Serialize;

use super::{Input, THRESHOLD, color, visible_delta};
use crate::Ctx;
use crate::output::{print_json, usage};

#[derive(clap::Args)]
pub struct StatsArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Content is the pixels whose alpha, 0 to 255, is above this.
    #[arg(long, default_value_t = 0, conflicts_with = "bg")]
    alpha: u8,
    /// Content is the pixels that differ from this colour by more than 24 in a channel:
    /// #rgb, #rrggbb, #rrggbbaa, white or black.
    #[arg(long, value_parser = color)]
    bg: Option<Rgba<u8>>,
    /// Also print the pixel at this point; repeat for more.
    #[arg(long, value_name = "X,Y", value_parser = point)]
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
    /// The share of the visible pixels, in percent.
    share: f64,
}

#[derive(Serialize)]
struct Point {
    x: u32,
    y: u32,
    color: String,
}

/// Parses `X,Y`.
fn point(text: &str) -> Result<[u32; 2], String> {
    let wrong = || format!("{text}: use X,Y");
    let parts: Vec<u32> = text
        .split(',')
        .map(|part| part.trim().parse().map_err(|_| wrong()))
        .collect::<Result<_, _>>()?;
    parts.try_into().map_err(|_| wrong())
}

pub fn stats(ctx: &Ctx, args: StatsArgs) -> Result<()> {
    // Every file and point is checked before anything is read or printed.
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
        if !ctx.json {
            print_stats(&stats);
        }
        all.push(stats);
    }
    if ctx.json { print_json(&all) } else { Ok(()) }
}

fn measure(input: &Input, args: &StatsArgs) -> Result<Stats> {
    let image = input.load()?.to_rgba8();
    let (width, height) = image.dimensions();
    let content = |pixel: &Rgba<u8>| match args.bg {
        Some(bg) => visible_delta(pixel, &bg) > THRESHOLD,
        None => pixel[3] > args.alpha,
    };
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    let mut covered = 0u64;
    let mut luma = 0f64;
    // Colours by 5 bits a channel: the pixels and the sums of their channels.
    let mut buckets = vec![[0u64; 4]; 1 << 15];
    let mut visible = 0u64;
    for (x, y, pixel) in image.enumerate_pixels() {
        let [r, g, b, a] = pixel.0;
        luma += 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
        if content(pixel) {
            covered += 1;
            (left, top) = (left.min(x), top.min(y));
            (right, bottom) = (right.max(x), bottom.max(y));
        }
        if a > args.alpha {
            visible += 1;
            let key = usize::from(r >> 3) << 10 | usize::from(g >> 3) << 5 | usize::from(b >> 3);
            let bucket = &mut buckets[key];
            bucket[0] += 1;
            bucket[1] += u64::from(r);
            bucket[2] += u64::from(g);
            bucket[3] += u64::from(b);
        }
    }
    let pixels = (u64::from(width) * u64::from(height)).max(1) as f64;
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
                share: count as f64 * 100.0 / visible as f64,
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
        yavg: luma / pixels,
        colors,
        points,
    })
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

/// A share with one decimal, or more when that would show a share above 0 as 0.0%.
fn percent(share: f64) -> String {
    if share > 0.0 && share < 0.05 { format!("{share:.3}%") } else { format!("{share:.1}%") }
}
