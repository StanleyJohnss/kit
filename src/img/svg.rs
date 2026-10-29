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
    let options = usvg::Options {
        // Images an SVG links to are found next to it.
        resources_dir: path.parent().map(Path::to_path_buf),
        font_resolver: lazy_fonts(),
        ..Default::default()
    };
    render(&parse(path, &data, &options)?, width, height)
}

/// usvg's font choice, with the system fonts loaded when text first asks for a font: they take
/// a while to load, and only text needs them, also in the SVGs an SVG links to.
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

/// Draws `text` on one line of `size` px type, `width` px wide: what does not fit is cut off.
/// Returns `None` when no font on the machine draws it.
pub fn label(text: &str, width: u32, size: u32, [r, g, b]: [u8; 3]) -> Result<Option<RgbaImage>> {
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
    let options = usvg::Options { fontdb: system_fonts(), ..Default::default() };
    let tree = usvg::Tree::from_str(&svg, &options)?;
    // usvg leaves out text that no font can draw, and blank text, which needs none.
    match tree.root().has_children() || text.trim().is_empty() {
        true => Ok(Some(render(&tree, width, height)?)),
        false => Ok(None),
    }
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
