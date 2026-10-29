//! `kit img sheet`: images in a grid, each under its label.

use std::path::PathBuf;

use anyhow::Result;
use image::{DynamicImage, GenericImageView, Rgba, RgbaImage, imageops};

use super::{
    Format, Input, Job, check_paths, check_size, filter_for, finish, name_results, resize, save,
    scale_side, stem, svg,
};
use crate::Ctx;
use crate::output::usage;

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
    background: Rgba<u8>,
    text: [u8; 3],
    border: Rgba<u8>,
}

const LIGHT: Theme = Theme {
    background: Rgba([255, 255, 255, 255]),
    text: [34, 34, 34],
    border: Rgba([208, 208, 208, 255]),
};

const DARK: Theme = Theme {
    background: Rgba([30, 30, 34, 255]),
    text: [230, 230, 230],
    border: Rgba([72, 72, 78, 255]),
};

pub fn sheet(ctx: &Ctx, args: SheetArgs) -> Result<()> {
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
            Some(width) => {
                (width, scale_side(input.height, f64::from(width) / f64::from(input.width)))
            }
            None => (input.width, input.height),
        })
        .collect();

    // Every column is as wide as the widest image. The type and the gaps grow with it, so the
    // labels stay readable when the sheet is shown smaller.
    let cols = args.cols.unwrap_or(4).min(sizes.len() as u32);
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
    let side = |value: u64| u32::try_from(value).unwrap_or(u32::MAX);
    let width = side(u64::from(gap) + u64::from(cols) * (u64::from(cell) + u64::from(gap)));
    let height = side(bottom);
    check_size(width, height, format)?;

    let theme = if args.dark { DARK } else { LIGHT };
    let mut sheet = RgbaImage::from_pixel(width, height, theme.background);
    let mut warnings = Vec::new();
    for (index, (mut input, label)) in inputs.into_iter().zip(&labels).enumerate() {
        let (column, row) = (index as u32 % cols, index / cols as usize);
        let x = gap + column * (cell + gap);
        let y = side(tops[row]);
        match svg::label(label, cell, text, theme.text)? {
            Some(label) => imageops::overlay(&mut sheet, &label, i64::from(x), i64::from(y)),
            None if warnings.is_empty() => warnings.push("no font for the labels".to_owned()),
            None => {}
        }
        // An SVG is drawn at its size on the sheet rather than scaled from its own.
        let (to_width, to_height) = sizes[index];
        if let Some(drawn) = &mut input.drawn {
            *drawn = (to_width, to_height);
        }
        let mut image = input.load()?;
        if image.dimensions() != (to_width, to_height) {
            let filter = filter_for(image.dimensions(), to_width, None);
            image = resize(&image, to_width, to_height, filter);
        }
        let y = y + caption;
        frame(&mut sheet, x, y, to_width, to_height, theme.border);
        match image.color().has_alpha() {
            true => imageops::overlay(&mut sheet, &image, i64::from(x), i64::from(y)),
            false => imageops::replace(&mut sheet, &image, i64::from(x), i64::from(y)),
        }
    }
    let sheet = DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(sheet).into_rgb8());
    let mut file = save(&sheet, &path, format)?;
    file.warnings = warnings;
    finish(ctx, (vec![file], None))
}

/// Draws a line of `color` around the box at `x`, `y`, inside the gap that surrounds it.
fn frame(sheet: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32, color: Rgba<u8>) {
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
