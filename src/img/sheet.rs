//! `kit img sheet`: images in a grid, each under its label.

use std::path::{Path, PathBuf};

use anyhow::Result;
use image::{DynamicImage, GenericImageView, Rgb, RgbImage, Rgba, RgbaImage, imageops};

use super::{
    Format, Input, Job, check_paths, check_size, filter_for, finish, name_results, resize, save,
    stem, svg,
};
use crate::Ctx;
use crate::output::{FileResult, usage};

#[derive(clap::Args)]
pub struct SheetArgs {
    /// The images in reading order: row by row.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Columns [default: one per image, up to 4].
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    cols: Option<u32>,
    /// The width every image is scaled to [default: its own].
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    width: Option<u32>,
    /// One label per image, separated by commas [default: the file names].
    #[arg(long, value_delimiter = ',')]
    labels: Option<Vec<String>>,
    /// A dark background, for dark themes and light icons.
    #[arg(long)]
    dark: bool,
    /// The output file or directory [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

struct Theme {
    background: Rgb<u8>,
    text: [u8; 3],
    border: Rgb<u8>,
}

const LIGHT: Theme =
    Theme { background: Rgb([255, 255, 255]), text: [34, 34, 34], border: Rgb([208, 208, 208]) };

const DARK: Theme =
    Theme { background: Rgb([30, 30, 34]), text: [230, 230, 230], border: Rgb([72, 72, 78]) };

impl SheetArgs {
    /// A sheet of `files` under `labels`, each scaled to `width`, written to `out`.
    pub fn new(files: Vec<PathBuf>, labels: Vec<String>, width: u32, out: PathBuf) -> SheetArgs {
        let (width, labels, out) = (Some(width), Some(labels), Some(out));
        SheetArgs { files, cols: None, width, labels, dark: false, out }
    }
}

pub fn sheet(ctx: &Ctx, args: SheetArgs) -> Result<()> {
    let file = draw_sheet(ctx, args)?;
    finish(ctx, (vec![file], None))
}

/// Draws and writes the sheet without printing it.
pub fn draw_sheet(ctx: &Ctx, args: SheetArgs) -> Result<FileResult> {
    // The sheet is named after the first image and replaces none of them.
    let first = std::slice::from_ref(&args.files[0]);
    let out = args.out.as_deref();
    let (jobs, _) = name_results(ctx, first, out, "-sheet", None, Some(Format::Png))?;
    let others = args.files[1..].iter().map(|file| Input::open(file));
    let others = others.collect::<Result<Vec<_>>>()?;
    check_paths(&jobs, &others.iter().collect::<Vec<_>>(), false)?;
    let Job { input, path, format, .. } = jobs.into_iter().next().expect("one image, one job");
    let inputs: Vec<_> = std::iter::once(input).chain(others).collect();
    let labels = match args.labels {
        Some(labels) if labels.len() != inputs.len() => {
            let (labels, images) = (labels.len(), inputs.len());
            return Err(usage(format!("--labels gives {labels} labels for {images} images")));
        }
        Some(labels) => labels,
        None => inputs.iter().map(|input| stem(&input.path)).collect(),
    };
    let sizes: Vec<_> = inputs
        .iter()
        .map(|input| match args.width {
            Some(width) => input.at_width(width),
            None => (input.width, input.height),
        })
        .collect();
    let layout = Layout::new(&sizes, args.cols.unwrap_or(4));
    check_size(layout.width, layout.height, format)?;
    let file = draw(inputs, &labels, &sizes, &layout, args.dark, &path, format)?;
    finish(ctx, (vec![file], None))
}

/// Where a sheet puts its images.
pub(super) struct Layout {
    cols: u32,
    cell: u32,
    text: u32,
    gap: u32,
    caption: u32,
    /// The top of each row.
    tops: Vec<u64>,
    pub width: u32,
    pub height: u32,
}

impl Layout {
    /// Lays images of `sizes` out in up to `cols` columns, row by row. Every column is as wide as
    /// the widest image. The type and the gaps grow with it, so the labels stay readable when the
    /// sheet is shown smaller.
    pub fn new(sizes: &[(u32, u32)], cols: u32) -> Layout {
        let cols = cols.min(sizes.len() as u32).max(1);
        let cell = sizes.iter().map(|&(width, _)| width).max().unwrap_or(1);
        let text = (cell / 40).clamp(14, 40);
        let (gap, caption) = (text, text * 2);
        let mut tops = Vec::new();
        let mut bottom = u64::from(gap);
        for row in sizes.chunks(cols as usize) {
            tops.push(bottom);
            let tallest = row.iter().map(|&(_, height)| height).max().unwrap_or(0);
            bottom += u64::from(caption) + u64::from(tallest) + u64::from(gap);
        }
        let width = side(u64::from(gap) + u64::from(cols) * (u64::from(cell) + u64::from(gap)));
        Layout { cols, cell, text, gap, caption, tops, width, height: side(bottom) }
    }
}

fn side(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Draws the sheet of `inputs`, each at its size in `sizes` under its label, and writes it.
pub(super) fn draw(
    inputs: Vec<Input>,
    labels: &[String],
    sizes: &[(u32, u32)],
    layout: &Layout,
    dark: bool,
    path: &Path,
    format: Format,
) -> Result<FileResult> {
    let Layout { cols, cell, text, gap, caption, .. } = *layout;
    let theme = if dark { DARK } else { LIGHT };
    let mut sheet = RgbImage::from_pixel(layout.width, layout.height, theme.background);
    let mut warnings = Vec::new();
    for (index, (mut input, label)) in inputs.into_iter().zip(labels).enumerate() {
        let (column, row) = (index as u32 % cols, index / cols as usize);
        let x = gap + column * (cell + gap);
        let y = side(layout.tops[row]);
        match svg::label(label, cell, text, theme.text)? {
            Some(label) => blend(&mut sheet, &label, x, y),
            None if warnings.is_empty() => warnings.push("no fonts for the labels".to_owned()),
            None => {}
        }
        let (to_width, to_height) = sizes[index];
        input.draw_at((to_width, to_height));
        let mut image = input.load()?;
        if image.dimensions() != (to_width, to_height) {
            let filter = filter_for(image.dimensions(), to_width, None);
            image = resize(&image, to_width, to_height, filter);
        }
        let y = y + caption;
        frame(&mut sheet, x, y, to_width, to_height, theme.border);
        paint(&mut sheet, &image, x, y);
    }
    let mut file = save(&DynamicImage::ImageRgb8(sheet), path, format)?;
    file.warnings = warnings;
    Ok(file)
}

/// Paints `image` onto the sheet at `x`, `y`: an opaque one row by row, one with transparency
/// over the background.
fn paint(sheet: &mut RgbImage, image: &DynamicImage, x: u32, y: u32) {
    match image {
        // A screenshot is RGB already and needs no copy.
        DynamicImage::ImageRgb8(rgb) => imageops::replace(sheet, rgb, i64::from(x), i64::from(y)),
        image if !image.color().has_alpha() => {
            imageops::replace(sheet, &image.to_rgb8(), i64::from(x), i64::from(y));
        }
        image => blend(sheet, &image.to_rgba8(), x, y),
    }
}

/// Lays `image` over the sheet at `x`, `y`, weighing its colours by alpha.
fn blend(sheet: &mut RgbImage, image: &RgbaImage, x: u32, y: u32) {
    for (dx, dy, &Rgba([r, g, b, alpha])) in image.enumerate_pixels() {
        let under = sheet.get_pixel_mut(x + dx, y + dy);
        let alpha = u16::from(alpha);
        for (channel, over) in under.0.iter_mut().zip([r, g, b]) {
            let mixed = u16::from(over) * alpha + u16::from(*channel) * (255 - alpha);
            *channel = ((mixed + 127) / 255) as u8;
        }
    }
}

/// Draws a line of `color` around the box at `x`, `y`, inside the gap that surrounds it.
fn frame(sheet: &mut RgbImage, x: u32, y: u32, width: u32, height: u32, color: Rgb<u8>) {
    let (left, top, right, bottom) = (x - 1, y - 1, x + width, y + height);
    for column in left..=right {
        sheet.put_pixel(column, top, color);
        sheet.put_pixel(column, bottom, color);
    }
    for row in top..=bottom {
        sheet.put_pixel(left, row, color);
        sheet.put_pixel(right, row, color);
    }
}
