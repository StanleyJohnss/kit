//! `kit img stats`: the content box and its centre, coverage, mean luma, main colours and chosen
//! pixels of images or of a region of them, read without writing anything.

use std::path::PathBuf;

use anyhow::Result;
use image::Rgba;
use serde::Serialize;

use super::{Area, Input, THRESHOLD, color, four, numbers, region};
use crate::Ctx;
use crate::output::{print_json, usage};

#[derive(clap::Args)]
pub struct StatsArgs {
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Measure inside this box in pixels; coordinates stay the image's.
    #[arg(long = "box", value_name = "X,Y,W,H", value_parser = four::<u32>)]
    #[arg(conflicts_with = "frac")]
    area: Option<[u32; 4]>,
    /// Measure inside this box in fractions of each image, from 0 to 1.
    #[arg(long, value_name = "X,Y,W,H", value_parser = four::<f64>)]
    frac: Option<[f64; 4]>,
    /// Content is the pixels whose alpha, 0 to 255, is above this.
    #[arg(long, default_value_t = 0, conflicts_with_all = ["bg", "brighter"])]
    alpha: u8,
    /// Content is the pixels that, laid over this opaque colour, differ from it by more than 24
    /// in a channel: #rgb, #rrggbb, white or black.
    #[arg(long, value_parser = color, conflicts_with = "brighter")]
    bg: Option<Rgba<u8>>,
    /// Content is the pixels whose brightest channel, 0 to 255, is above this, as shown over
    /// black: a light mark on a dark frame.
    #[arg(long)]
    brighter: Option<u8>,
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
    /// X, Y, width and height of the region measured: the whole image unless `--box` or
    /// `--frac` names one.
    region: [u32; 4],
    /// X, Y, width and height of the box around the content; none when there is none.
    #[serde(rename = "box")]
    area: Option<[u32; 4]>,
    /// The box's centre minus the region's centre, x right and y down, in pixels.
    centre: Option<[f64; 2]>,
    /// The content's share of the region's pixels, in percent.
    coverage: f64,
    /// The mean colour of the content, `#rrggbb`; none when there is none.
    content_color: Option<String>,
    /// The mean colour of the rest of the region; none when the content fills it.
    rest_color: Option<String>,
    /// The mean luma, 0 to 255, as ffmpeg's `format=gray,signalstats` YAVG.
    yavg: f64,
    colors: Vec<Share>,
    points: Vec<Point>,
}

/// The last element of `--json`, for one file too: the box around the content of all.
#[derive(Serialize)]
struct Combined {
    /// How many files.
    all: usize,
    #[serde(rename = "box")]
    area: Option<[u32; 4]>,
    /// The box's centre minus the regions' centre; none when the box is.
    centre: Option<[f64; 2]>,
    /// Why there is no box: the files' `regions differ`, so their boxes don't compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    File(Box<Stats>),
    All(Combined),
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
    let spec = match (args.area, args.frac) {
        (Some(area), _) => Some(Area::Pixels(area)),
        (None, Some(frac)) => Some(Area::Fraction(frac)),
        (None, None) => None,
    };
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
    // Every region is checked too, so a box outside the last image stops the run before the
    // first line.
    let regions: Vec<[u32; 4]> = inputs
        .iter()
        .map(|input| match spec {
            Some(spec) => region(spec, input, inputs.len() > 1),
            None => Ok([0, 0, input.width, input.height]),
        })
        .collect::<Result<_>>()?;
    let mut all = Vec::new();
    let mut combined = Combined { all: inputs.len(), area: None, centre: None, reason: None };
    let mut union: Option<[u32; 4]> = None;
    for (input, region) in inputs.iter().zip(&regions) {
        let stats = measure(input, &args, *region)?;
        if let Some(found) = stats.area {
            union = Some(union.map_or(found, |seen| join(seen, found)));
        }
        if ctx.json {
            all.push(Entry::File(Box::new(stats)));
        } else {
            print_stats(&stats);
        }
    }
    // Boxes of other pixel regions are not in the same coordinates.
    combined.reason =
        regions.iter().any(|region| *region != regions[0]).then_some("regions differ");
    if combined.reason.is_none() {
        combined.area = union;
        combined.centre = union.map(|found| offset(found, regions[0]));
    }
    // `--json` ends in the combined element for one file too, so its shape does not depend on
    // the count; the text gives its line only for several.
    if ctx.json {
        all.push(Entry::All(combined));
    } else if inputs.len() > 1 {
        print_combined(&combined);
    }
    if ctx.json { print_json(&all) } else { Ok(()) }
}

/// The box around two boxes.
fn join([ax, ay, aw, ah]: [u32; 4], [bx, by, bw, bh]: [u32; 4]) -> [u32; 4] {
    let (left, top) = (ax.min(bx), ay.min(by));
    let (right, bottom) = ((ax + aw).max(bx + bw), (ay + ah).max(by + bh));
    [left, top, right - left, bottom - top]
}

/// The centre of `area` minus the centre of `region`, in pixels, to the half pixel.
fn offset(area: [u32; 4], region: [u32; 4]) -> [f64; 2] {
    // Twice the centre is whole: the origin doubled plus the size.
    let twice = |[x, y, w, h]: [u32; 4]| [i64::from(2 * x + w), i64::from(2 * y + h)];
    let (a, r) = (twice(area), twice(region));
    [(a[0] - r[0]) as f64 / 2.0, (a[1] - r[1]) as f64 / 2.0]
}

/// A pixel laid over the opaque `bg`.
fn over(pixel: &Rgba<u8>, bg: &Rgba<u8>) -> [u8; 3] {
    let alpha = u32::from(pixel[3]);
    [0, 1, 2].map(|channel| {
        let (top, under) = (u32::from(pixel[channel]), u32::from(bg[channel]));
        ((top * alpha + under * (255 - alpha) + 127) / 255) as u8
    })
}

/// A pixel as it is counted, and whether it is content: with `--bg`, laid over the colour, and
/// content when it then differs from it; with `--brighter`, laid over black, and content when
/// its brightest channel is above the limit; else as stored, and content when its alpha is above
/// `--alpha`.
fn classify(pixel: &Rgba<u8>, args: &StatsArgs) -> ([u8; 3], bool) {
    if let Some(bg) = &args.bg {
        let shown = over(pixel, bg);
        let differs = shown.iter().zip(&bg.0).any(|(&p, &q)| p.abs_diff(q) > THRESHOLD);
        return (shown, differs);
    }
    if let Some(limit) = args.brighter {
        let shown = over(pixel, &Rgba([0, 0, 0, 255]));
        return (shown, shown.iter().max().is_some_and(|&brightest| brightest > limit));
    }
    ([pixel[0], pixel[1], pixel[2]], pixel[3] > args.alpha)
}

/// The mean of `count` colours that add up to `sums`, as `#rrggbb`; none for no colours.
fn mean_color(sums: [u64; 3], count: u64) -> Option<String> {
    let [r, g, b] = sums.map(|sum| (sum + count / 2).checked_div(count).unwrap_or(0));
    (count > 0).then(|| format!("#{r:02x}{g:02x}{b:02x}"))
}

fn measure(input: &Input, args: &StatsArgs, region: [u32; 4]) -> Result<Stats> {
    let image = input.load()?.into_rgba8();
    let (width, height) = image.dimensions();
    let [rx, ry, rw, rh] = region;
    let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0, 0);
    let mut covered = 0u64;
    let mut sums = [0u64; 3];
    let (mut inside, mut outside) = ([0u64; 3], [0u64; 3]);
    // The content's colours by 5 bits a channel: the pixels and the sums of their channels.
    let mut buckets = vec![[0u64; 4]; 1 << 15];
    // The region's rows are read as slices of the buffer, which `get_pixel` would index and
    // bounds-check pixel by pixel.
    let row_bytes = rw as usize * 4;
    let rows = (ry..ry + rh).map(|y| {
        let start = (y as usize * width as usize + rx as usize) * 4;
        (y, &image.as_raw()[start..start + row_bytes])
    });
    let cells =
        rows.flat_map(|(y, row)| (rx..).zip(row.as_chunks::<4>().0).map(move |(x, p)| (x, y, p)));
    for (x, y, pixel) in cells {
        let pixel = &Rgba(*pixel);
        let [r, g, b, _] = pixel.0;
        for (sum, channel) in sums.iter_mut().zip([r, g, b]) {
            *sum += u64::from(channel);
        }
        let ([r, g, b], is_content) = classify(pixel, args);
        let side = if is_content { &mut inside } else { &mut outside };
        for (sum, channel) in side.iter_mut().zip([r, g, b]) {
            *sum += u64::from(channel);
        }
        if !is_content {
            continue;
        }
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
    let pixels = (u64::from(rw) * u64::from(rh)).max(1);
    let yavg = mean_luma(sums, pixels as f64);
    let area = (covered > 0).then(|| [left, top, right - left + 1, bottom - top + 1]);
    let centre = area.map(|found| offset(found, region));
    let mut common: Vec<&[u64; 4]> = buckets.iter().filter(|bucket| bucket[0] > 0).collect();
    common.sort_by(|a, b| b[0].cmp(&a[0]));
    let colors = common
        .into_iter()
        .take(args.colors)
        .map(|&[count, r, g, b]| Share {
            color: mean_color([r, g, b], count).expect("a kept bucket has pixels"),
            share: count as f64 * 100.0 / covered as f64,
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
        region,
        area,
        centre,
        coverage: covered as f64 * 100.0 / pixels as f64,
        content_color: mean_color(inside, covered),
        rest_color: mean_color(outside, pixels - covered),
        yavg,
        colors,
        points,
    })
}

/// The mean luma, 0 to 255, of `pixels` whose red, green and blue add up to `sums`: ffmpeg's
/// `format=gray,signalstats` YAVG.
pub(super) fn mean_luma(sums: [u64; 3], pixels: f64) -> f64 {
    let [r, g, b] = sums.map(|sum| sum as f64);
    (0.299 * r + 0.587 * g + 0.114 * b) / pixels
}

fn print_stats(stats: &Stats) {
    let Stats {
        path,
        width,
        height,
        region,
        area,
        centre,
        coverage,
        content_color,
        rest_color,
        yavg,
        colors,
        points,
    } = stats;
    let boxed = |[x, y, w, h]: &[u32; 4]| format!("{x},{y},{w},{h}");
    let area = area.as_ref().map_or("none".to_string(), boxed);
    let mut line = format!("{} {width}x{height}", path.display());
    if *region != [0, 0, *width, *height] {
        line.push_str(&format!(" region {}", boxed(region)));
    }
    line.push_str(&format!(" box {area} centre {}", shift(centre.as_ref())));
    line.push_str(&format!(" coverage {} yavg {yavg:.2}", percent(*coverage)));
    let color = |color: &Option<String>| color.clone().unwrap_or_else(|| "none".to_owned());
    line.push_str(&format!(" content {} rest {}", color(content_color), color(rest_color)));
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

/// An offset as `+3.5,-1.0`, or `none`.
fn shift(centre: Option<&[f64; 2]>) -> String {
    // Adding 0.0 turns a negative zero into a plain one.
    centre.map_or("none".to_owned(), |[x, y]| format!("{:+.1},{:+.1}", x + 0.0, y + 0.0))
}

fn print_combined(Combined { all, area, centre, reason }: &Combined) {
    let area = area.map_or("none".to_owned(), |[x, y, w, h]| format!("{x},{y},{w},{h}"));
    let reason = reason.map_or(String::new(), |reason| format!(" ({reason})"));
    println!("all {all} files box {area} centre {}{reason}", shift(centre.as_ref()));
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
