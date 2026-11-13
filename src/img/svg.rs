//! SVG through resvg: SVG inputs of `kit img` and the labels of `kit img sheet`.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow};
use image::RgbaImage;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, fontdb};

use super::unreadable;

/// Whether kit reads `path` as an SVG: by its extension, as image tools do.
pub fn is_svg(path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    matches!(extension.map(str::to_ascii_lowercase).as_deref(), Some("svg" | "svgz"))
}

/// The size of an SVG, in fractions of a pixel. It is read the way `draw` reads the file: an
/// SVG with a size in percent and no viewBox measures its content, text and images included.
pub fn size(path: &Path) -> Result<(f64, f64)> {
    let size = parse(path)?.size();
    Ok((f64::from(size.width()), f64::from(size.height())))
}

/// Draws an SVG file at `width`×`height`, stretched from its own size.
pub fn draw(path: &Path, (width, height): (u32, u32)) -> Result<RgbaImage> {
    render(&parse(path)?, width, height)
}

/// Draws only the box `[x, y, w, h]` of an SVG, parsed by `parse`, drawn at `drawn`, at `to`: a
/// crop enlarged from the vectors rather than from the pixels.
pub fn draw_region(
    tree: &usvg::Tree,
    drawn: (u32, u32),
    [x, y, w, h]: [u32; 4],
    to: (u32, u32),
) -> Result<RgbaImage> {
    let mut pixmap = Pixmap::new(to.0, to.1).ok_or_else(|| anyhow!("cannot draw {to:?}"))?;
    let own = tree.size();
    // From the SVG's units to the drawn image's pixels, then to the result's, with the box's
    // corner at the origin.
    let (zx, zy) = (to.0 as f32 / w as f32, to.1 as f32 / h as f32);
    let (sx, sy) = (drawn.0 as f32 / own.width() * zx, drawn.1 as f32 / own.height() * zy);
    let transform = Transform::from_row(sx, 0.0, 0.0, sy, -(x as f32) * zx, -(y as f32) * zy);
    resvg::render(tree, transform, &mut pixmap.as_mut());
    let pixels = pixmap.take_demultiplied();
    Ok(RgbaImage::from_raw(to.0, to.1, pixels).expect("a pixmap has width × height pixels"))
}

/// Draws SVG source read from `path`, at the size `size` picks from its own size.
pub fn draw_source(
    path: &Path,
    data: &[u8],
    size: impl FnOnce(f64, f64) -> Result<(u32, u32)>,
) -> Result<RgbaImage> {
    let tree = parse_data(path, data)?;
    let own = tree.size();
    let (width, height) = size(f64::from(own.width()), f64::from(own.height()))?;
    render(&tree, width, height)
}

/// Reads an SVG file into the tree `draw_region` draws.
pub fn parse(path: &Path) -> Result<usvg::Tree> {
    let data = std::fs::read(path).map_err(|error| unreadable(path, &error))?;
    parse_data(path, &data)
}

fn parse_data(path: &Path, data: &[u8]) -> Result<usvg::Tree> {
    let options = usvg::Options {
        // Images an SVG links to are found next to it.
        resources_dir: path.parent().map(Path::to_path_buf),
        // The database starts empty, which lazy_fonts relies on.
        fontdb: Arc::new(fontdb::Database::new()),
        font_resolver: lazy_fonts(),
        ..Default::default()
    };
    usvg::Tree::from_data(data, &options).map_err(|error| unreadable(path, &error))
}

/// usvg's font choice, with the system fonts loaded when text first asks for a font: they take
/// a while to load, and only text needs them, also in the SVGs an SVG links to. The database
/// it gets must start empty: replacing one that has handed out faces would break them.
fn lazy_fonts() -> usvg::FontResolver<'static> {
    let (select, fallback) = (
        usvg::FontResolver::default_font_selector(),
        usvg::FontResolver::default_fallback_selector(),
    );
    let load = |fonts: &mut Arc<fontdb::Database>| {
        if fonts.is_empty() {
            *fonts = system_fonts();
        }
    };
    usvg::FontResolver {
        select_font: Box::new(move |font, fonts| {
            load(fonts);
            select(font, fonts)
        }),
        select_fallback: Box::new(move |c, used, fonts| {
            load(fonts);
            fallback(c, used, fonts)
        }),
    }
}

/// Draws the lines of a label, each on one line of `size` px type, `width` px wide. When a line
/// does not fit, every line is set smaller, to one size and down to half, and what still does
/// not fit is cut off. Returns `None` when the machine has no font for them.
pub fn label(
    lines: &[&str],
    width: u32,
    size: u32,
    [r, g, b]: [u8; 3],
) -> Result<Option<Vec<RgbaImage>>> {
    // The label asks for sans-serif, and usvg falls back to serif.
    let fonts = system_fonts();
    let families = [fontdb::Family::SansSerif, fontdb::Family::Serif];
    if fonts.query(&fontdb::Query { families: &families, ..Default::default() }).is_none() {
        return Ok(None);
    }
    // XML has no place for control characters, U+FFFE and U+FFFF.
    let allowed = |c: &char| !c.is_control() && !matches!(c, '\u{FFFE}' | '\u{FFFF}');
    let escape = |line: &str| {
        line.chars().filter(allowed).fold(String::new(), |mut text, c| {
            match c {
                '&' => text.push_str("&amp;"),
                '<' => text.push_str("&lt;"),
                '>' => text.push_str("&gt;"),
                c => text.push(c),
            }
            text
        })
    };
    // A line is 1.25 of the type size, which leaves room for descenders.
    let height = size * 5 / 4;
    let svg = |text: &str, type_size: f32| {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\">\
             <text x=\"0\" y=\"{size}\" xml:space=\"preserve\" font-family=\"sans-serif\" \
             font-size=\"{type_size}\" fill=\"rgb({r},{g},{b})\">{text}</text></svg>"
        )
    };
    let options = usvg::Options { fontdb: fonts, ..Default::default() };
    let texts: Vec<String> = lines.iter().map(|line| escape(line)).collect();
    let tree = |text: &str, type_size: f32| usvg::Tree::from_str(&svg(text, type_size), &options);
    let mut trees =
        texts.iter().map(|text| tree(text, size as f32)).collect::<Result<Vec<_>, _>>()?;
    // The widest line sets the size of all, down to half, before what is left is cut.
    let right = trees.iter().map(|tree| tree.root().bounding_box().right()).fold(0.0, f32::max);
    if right > width as f32 {
        let fit = (size as f32 * width as f32 / right).floor();
        let smaller = fit.max(size as f32 / 2.0);
        trees = texts.iter().map(|text| tree(text, smaller)).collect::<Result<Vec<_>, _>>()?;
    }
    let images = trees.iter().map(|tree| render(tree, width, height)).collect::<Result<_>>()?;
    Ok(Some(images))
}

fn render(tree: &usvg::Tree, width: u32, height: u32) -> Result<RgbaImage> {
    let mut pixmap =
        Pixmap::new(width, height).ok_or_else(|| anyhow!("cannot draw {width}x{height}"))?;
    let own = tree.size();
    let scale = Transform::from_scale(width as f32 / own.width(), height as f32 / own.height());
    resvg::render(tree, scale, &mut pixmap.as_mut());
    let pixels = pixmap.take_demultiplied();
    Ok(RgbaImage::from_raw(width, height, pixels).expect("a pixmap has width × height pixels"))
}

/// The system fonts, loaded once. The generic families point at an installed sans-serif face,
/// since usvg falls back to the serif family and Times New Roman is often missing.
fn system_fonts() -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    let load = || {
        let mut fonts = fontdb::Database::new();
        fonts.load_system_fonts();
        let installed = |fonts: &fontdb::Database, name: &str| {
            fonts.faces().any(|face| face.families.iter().any(|(family, _)| family == name))
        };
        let preferred = ["Helvetica", "Arial", "Noto Sans", "DejaVu Sans", "Liberation Sans"];
        let sans = preferred.into_iter().find(|name| installed(&fonts, name)).map(str::to_owned);
        // Else a face for text rather than pictures, proportional if there is one.
        let pictures = ["Emoji", "Symbol", "Icons", "Awesome", "Dingbat", "Wingding", "Webding"];
        let family = |face: &fontdb::FaceInfo| face.families.first().map(|(name, _)| name.clone());
        let text = |face: &&fontdb::FaceInfo| {
            family(face).is_some_and(|name| !pictures.iter().any(|word| name.contains(word)))
        };
        let other = || {
            let proportional = fonts.faces().filter(text).find(|face| !face.monospaced);
            proportional.or_else(|| fonts.faces().find(text)).and_then(family)
        };
        if let Some(sans) = sans.or_else(other) {
            if !installed(&fonts, fonts.family_name(&fontdb::Family::Serif)) {
                fonts.set_serif_family(sans.clone());
            }
            fonts.set_sans_serif_family(sans);
        }
        Arc::new(fonts)
    };
    FONTS.get_or_init(load).clone()
}
