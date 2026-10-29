//! `kit img sheet`: images in a grid, each under its label.

use std::path::{Path, PathBuf};

use anyhow::Result;
use image::{DynamicImage, GenericImageView, Rgb, RgbImage, Rgba, RgbaImage, imageops};

use super::{
    Format, Input, Job, LOOK_SIDE, check_paths, check_size, filter_for, finish, look_height,
    name_results, resize, save, scale_side, stem, svg,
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
    draw(inputs, &labels, &sizes, None, &layout, args.dark, &path, format)
}

/// One capture of `kit shot --sheet`: its file, device pixel ratio and label.
pub struct Capture {
    pub path: PathBuf,
    pub dpr: f64,
    pub label: String,
}

/// `kit shot --sheet`: the captures of a target, `cols` across and row by row, each under its
/// label, written to `path` as PNG within the budget of an image an agent looks at (see
/// `look_height`). Every capture is scaled by one factor of its CSS pixels, the largest that fits
/// the sheet's width, so the widths compare. A capture taller than its share of the height shows
/// its top, and a second line of its label says how much, in CSS pixels; when every capture fits
/// whole at up to a quarter less, they are scaled down instead.
pub fn capture_sheet(captures: Vec<Capture>, cols: usize, path: &Path) -> Result<FileResult> {
    let inputs = captures.iter().map(|capture| Input::open(&capture.path));
    let inputs = inputs.collect::<Result<Vec<_>>>()?;
    let css: Vec<(f64, f64)> = inputs
        .iter()
        .zip(&captures)
        .map(|(input, capture)| {
            (f64::from(input.width) / capture.dpr, f64::from(input.height) / capture.dpr)
        })
        .collect();
    let rows = captures.len().div_ceil(cols) as u32;
    let column_widths = |scale: f64| -> Vec<u32> {
        (0..cols)
            .map(|column| {
                let widest = css.iter().skip(column).step_by(cols).map(|&(width, _)| width);
                scale_side(widest.fold(1.0, f64::max), scale)
            })
            .collect()
    };
    // The type and gaps shrink with the columns, so a scale that fits stays fitting.
    let total: f64 = column_widths(1.0).iter().map(|&width| f64::from(width)).sum();
    let mut scale = (f64::from(LOOK_SIDE) / total).min(1.0);
    let tallest = css.iter().map(|&(_, height)| height).fold(1.0, f64::max);
    let mut shrunk = false;
    // A cut capture's label takes a second line, which a narrow column has room for.
    let mut lines = 1;
    for _ in 0..20 {
        let probe = Layout::with_columns(&[], column_widths(scale), lines);
        if probe.width > LOOK_SIDE {
            scale *= f64::from(LOOK_SIDE) / f64::from(probe.width) * 0.999;
            continue;
        }
        let captions = rows * (probe.caption + probe.gap) + probe.gap;
        let cell = (look_height(probe.width).saturating_sub(captions) / rows).max(1);
        let whole = f64::from(cell) / tallest * 0.999;
        if !shrunk && whole < scale && whole >= scale * 0.75 {
            (scale, shrunk) = (whole, true);
            continue;
        }
        let mut sizes = Vec::new();
        let mut shown = Vec::new();
        let mut labels = Vec::new();
        for ((input, capture), &(width, height)) in inputs.iter().zip(&captures).zip(&css) {
            let size = (scale_side(width, scale), scale_side(height, scale));
            // The rows of the capture that fill the cell at the capture's own scale. A capture
            // a rounding taller than the cell that keeps every row is whole, not cut, at the
            // height its width's scale gives.
            let factor = f64::from(size.0) / f64::from(input.width);
            let kept = ((f64::from(cell) / factor) as u32).clamp(1, input.height);
            if size.1 <= cell || kept == input.height {
                let whole = (f64::from(input.height) * factor).round() as u32;
                sizes.push((size.0, if size.1 <= cell { size.1 } else { whole }));
                shown.push(input.height);
                labels.push(capture.label.clone());
                continue;
            }
            sizes.push((size.0, cell));
            shown.push(kept);
            let top = (f64::from(kept) / capture.dpr).round();
            labels.push(format!("{}\ntop {top} of {} px", capture.label, height.round()));
        }
        if lines == 1 && shown.iter().zip(&inputs).any(|(&rows, input)| rows < input.height) {
            lines = 2;
            continue;
        }
        let layout = Layout::with_columns(&sizes, column_widths(scale), lines);
        check_size(layout.width, layout.height, Format::Png)?;
        return draw(inputs, &labels, &sizes, Some(&shown), &layout, false, path, Format::Png);
    }
    Err(usage(format!("--sheet: {cols} widths do not fit in {LOOK_SIDE} px across")))
}

/// Where a sheet puts its images.
pub(super) struct Layout {
    /// The left edge and width of each column.
    columns: Vec<(u32, u32)>,
    text: u32,
    gap: u32,
    caption: u32,
    /// The lines of each label.
    lines: u32,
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
        Layout::columns(sizes, vec![cell; cols as usize], cell, 1)
    }

    /// Lays images of `sizes` out row by row in columns of `widths`, under labels of up to
    /// `lines` lines. The type grows with the narrowest column, so a label fits under the image.
    pub fn with_columns(sizes: &[(u32, u32)], widths: Vec<u32>, lines: u32) -> Layout {
        let narrowest = widths.iter().copied().min().unwrap_or(1);
        Layout::columns(sizes, widths, narrowest, lines)
    }

    fn columns(sizes: &[(u32, u32)], widths: Vec<u32>, cell: u32, lines: u32) -> Layout {
        let text = (cell / 40).clamp(14, 40);
        // A line is 1.25 of the type size, and the caption keeps some space under the last one.
        let (gap, caption) = (text, text * (1 + lines));
        let mut columns = Vec::new();
        let mut right = u64::from(gap);
        for width in widths {
            columns.push((side(right), width));
            right += u64::from(width) + u64::from(gap);
        }
        let mut tops = Vec::new();
        let mut bottom = u64::from(gap);
        for row in sizes.chunks(columns.len()) {
            tops.push(bottom);
            let tallest = row.iter().map(|&(_, height)| height).max().unwrap_or(0);
            bottom += u64::from(caption) + u64::from(tallest) + u64::from(gap);
        }
        let (width, height) = (side(right), side(bottom));
        Layout { columns, text, gap, caption, lines, tops, width, height }
    }
}

fn side(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Draws the sheet of `inputs`, each at its size in `sizes` under its label, and writes it. With
/// `shown`, an input shows only that many rows from its top. A label takes a line per `\n`, up to
/// the layout's lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    inputs: Vec<Input>,
    labels: &[String],
    sizes: &[(u32, u32)],
    shown: Option<&[u32]>,
    layout: &Layout,
    dark: bool,
    path: &Path,
    format: Format,
) -> Result<FileResult> {
    let Layout { text, caption, lines, .. } = *layout;
    let cols = layout.columns.len();
    let theme = if dark { DARK } else { LIGHT };
    let mut sheet = RgbImage::from_pixel(layout.width, layout.height, theme.background);
    let mut warnings = Vec::new();
    for (index, (mut input, label)) in inputs.into_iter().zip(labels).enumerate() {
        let (x, cell) = layout.columns[index % cols];
        let row = index / cols;
        let y = side(layout.tops[row]);
        let label: Vec<&str> = label.splitn(lines as usize, '\n').collect();
        match svg::label(&label, cell, text, theme.text)? {
            Some(images) => {
                for (number, line) in (0..).zip(&images) {
                    blend(&mut sheet, line, x, y + number * (text * 5 / 4));
                }
            }
            None if warnings.is_empty() => warnings.push("no fonts for the labels".to_owned()),
            None => {}
        }
        let (to_width, to_height) = sizes[index];
        input.draw_at((to_width, to_height));
        let mut image = input.load()?;
        if let Some(&rows) = shown.and_then(|shown| shown.get(index))
            && rows < image.height()
        {
            image = image.crop_imm(0, 0, image.width(), rows);
        }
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
