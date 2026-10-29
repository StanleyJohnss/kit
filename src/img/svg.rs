//! SVG through resvg: SVG inputs of `kit img` and the labels of `kit img sheet`.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow};
use image::RgbaImage;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, fontdb};

use crate::output::usage;

/// Whether kit reads `path` as an SVG: by its extension, as image tools do.
pub fn is_svg(path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    matches!(extension.map(str::to_ascii_lowercase).as_deref(), Some("svg" | "svgz"))
}

/// The size an SVG declares, rounded up to whole pixels. Its text needs no fonts for that.
pub fn size(path: &Path) -> Result<(u32, u32)> {
    let size = parse(path, Arc::new(fontdb::Database::new()))?.size().to_int_size();
    Ok((size.width(), size.height()))
}

/// Draws an SVG file at `width`×`height`, stretched from its own size.
pub fn draw(path: &Path, (width, height): (u32, u32)) -> Result<RgbaImage> {
    render(&parse(path, fonts())?, width, height)
}

/// Draws `text` on one line of `size` px type, `width` px wide: what does not fit is cut off.
/// Returns `None` when the machine has no font for it.
pub fn label(text: &str, width: u32, size: u32, [r, g, b]: [u8; 3]) -> Result<Option<RgbaImage>> {
    let text = text.chars().filter(|c| !c.is_control()).fold(String::new(), |mut text, c| {
        match c {
            '&' => text.push_str("&amp;"),
            '<' => text.push_str("&lt;"),
            '>' => text.push_str("&gt;"),
            c => text.push(c),
        }
        text
    });
    // A line is 1.25 of the type size, which leaves room for descenders.
    let height = size * 5 / 4;
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\">\
         <text x=\"0\" y=\"{size}\" font-family=\"sans-serif\" font-size=\"{size}\" \
         fill=\"rgb({r},{g},{b})\">{text}</text></svg>"
    );
    let options = usvg::Options { fontdb: fonts(), ..Default::default() };
    let tree = usvg::Tree::from_str(&svg, &options)?;
    // usvg leaves out text that no font can draw.
    match tree.root().has_children() {
        true => Ok(Some(render(&tree, width, height)?)),
        false => Ok(None),
    }
}

fn parse(path: &Path, fonts: Arc<fontdb::Database>) -> Result<usvg::Tree> {
    let unreadable = |error: &dyn std::fmt::Display| usage(format!("{}: {error}", path.display()));
    let data = std::fs::read(path).map_err(|error| unreadable(&error))?;
    let options = usvg::Options {
        // Images an SVG links to are found next to it.
        resources_dir: path.parent().map(Path::to_path_buf),
        font_family: fonts.family_name(&fontdb::Family::SansSerif).to_owned(),
        fontdb: fonts,
        ..Default::default()
    };
    usvg::Tree::from_data(&data, &options).map_err(|error| unreadable(&error))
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
fn fonts() -> Arc<fontdb::Database> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    let load = || {
        let mut fonts = fontdb::Database::new();
        fonts.load_system_fonts();
        let installed = |fonts: &fontdb::Database, name: &str| {
            fonts.faces().any(|face| face.families.iter().any(|(family, _)| family == name))
        };
        let preferred = ["Helvetica", "Arial", "Noto Sans", "DejaVu Sans", "Liberation Sans"];
        let sans = preferred.into_iter().find(|name| installed(&fonts, name)).map(str::to_owned);
        let first = || Some(fonts.faces().next()?.families.first()?.0.clone());
        if let Some(sans) = sans.or_else(first) {
            if !installed(&fonts, fonts.family_name(&fontdb::Family::Serif)) {
                fonts.set_serif_family(sans.clone());
            }
            fonts.set_sans_serif_family(sans);
        }
        Arc::new(fonts)
    };
    FONTS.get_or_init(load).clone()
}
