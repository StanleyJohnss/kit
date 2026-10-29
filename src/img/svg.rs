//! SVG through resvg: SVG inputs of `kit img` and the labels of `kit img sheet`.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow};
use image::RgbaImage;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, ImageHrefResolver, fontdb};

use super::unreadable;

/// Whether kit reads `path` as an SVG: by its extension, as image tools do.
pub fn is_svg(path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    matches!(extension.map(str::to_ascii_lowercase).as_deref(), Some("svg" | "svgz"))
}

/// The size an SVG declares, in fractions of a pixel. Neither fonts nor the images it links to
/// change it, so neither is loaded.
pub fn size(path: &Path) -> Result<(f64, f64)> {
    let data = std::fs::read(path).map_err(|error| unreadable(path, &error))?;
    let image_href_resolver = ImageHrefResolver {
        resolve_data: Box::new(|_, _, _| None),
        resolve_string: Box::new(|_, _| None),
    };
    let options = usvg::Options { image_href_resolver, ..Default::default() };
    let size = parse(path, &data, &options)?.size();
    Ok((f64::from(size.width()), f64::from(size.height())))
}

/// Draws an SVG file at `width`×`height`, stretched from its own size.
pub fn draw(path: &Path, (width, height): (u32, u32)) -> Result<RgbaImage> {
    let data = std::fs::read(path).map_err(|error| unreadable(path, &error))?;
    // Only text needs the system fonts, which take a while to load. A compressed SVG cannot be
    // searched for text, so it gets them.
    let has = |word: &[u8]| data.windows(word.len()).any(|window| window == word);
    let text = data.starts_with(&[0x1f, 0x8b]) || has(b"<text") || has(b":text");
    let fonts = if text { fonts() } else { Arc::new(fontdb::Database::new()) };
    let options = usvg::Options {
        // Images an SVG links to are found next to it.
        resources_dir: path.parent().map(Path::to_path_buf),
        font_family: fonts.family_name(&fontdb::Family::SansSerif).to_owned(),
        fontdb: fonts,
        ..Default::default()
    };
    render(&parse(path, &data, &options)?, width, height)
}

/// Draws `text` on one line of `size` px type, `width` px wide: what does not fit is cut off.
/// Returns `None` when the machine has no fonts.
pub fn label(text: &str, width: u32, size: u32, [r, g, b]: [u8; 3]) -> Result<Option<RgbaImage>> {
    let fonts = fonts();
    if fonts.is_empty() {
        return Ok(None);
    }
    // XML has no place for control characters, U+FFFE and U+FFFF.
    let allowed = |c: &char| !c.is_control() && !matches!(c, '\u{FFFE}' | '\u{FFFF}');
    let text = text.chars().filter(allowed).fold(String::new(), |mut text, c| {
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
         <text x=\"0\" y=\"{size}\" xml:space=\"preserve\" font-family=\"sans-serif\" \
         font-size=\"{size}\" fill=\"rgb({r},{g},{b})\">{text}</text></svg>"
    );
    let options = usvg::Options { fontdb: fonts, ..Default::default() };
    Ok(Some(render(&usvg::Tree::from_str(&svg, &options)?, width, height)?))
}

fn parse(path: &Path, data: &[u8], options: &usvg::Options) -> Result<usvg::Tree> {
    usvg::Tree::from_data(data, options).map_err(|error| unreadable(path, &error))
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
        // Else a face for running text: not monospaced, emoji or symbols.
        let plain = || {
            let face = fonts.faces().find(|face| {
                let name = face.families.first().map_or("", |(name, _)| name.as_str());
                !face.monospaced && !name.contains("Emoji") && !name.contains("Symbol")
            })?;
            Some(face.families.first()?.0.clone())
        };
        if let Some(sans) = sans.or_else(plain) {
            if !installed(&fonts, fonts.family_name(&fontdb::Family::Serif)) {
                fonts.set_serif_family(sans.clone());
            }
            fonts.set_sans_serif_family(sans);
        }
        Arc::new(fonts)
    };
    FONTS.get_or_init(load).clone()
}
