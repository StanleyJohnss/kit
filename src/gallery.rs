//! `kit gallery`: options to choose from on one HTML page. Each image, SVG or HTML fragment is
//! a card with a letter, its name and a button to pick it, and the bar at the bottom holds the
//! choice to copy into the chat. The page carries everything in itself.

use std::cmp::Ordering;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use base64::Engine;
use serde::Serialize;

use crate::Ctx;
use crate::img::{self, Format};
use crate::output::{print_json, size, usage};
use crate::project::{default_out, words};

const CSS: &str = include_str!("gallery.css");
const SCRIPT: &str = include_str!("gallery.js");

/// Marks kit's own pages, which a folder of options leaves out.
const GENERATOR: &str = "<meta name=\"generator\" content=\"kit gallery\">";

/// Images up to this size are icons, shown at 16 to 48 px on light and dark.
const ICON: u32 = 128;

#[derive(clap::Args)]
pub struct Args {
    /// Images (PNG, JPEG, WebP, SVG), HTML fragments, or folders of them, in order.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// The page title [default: the folder of the first option].
    #[arg(long)]
    title: Option<String>,
    /// The output .html file, or a directory for it [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// How an option shows on its card.
enum Body {
    /// An icon-sized image, large and at 16 to 48 px on light and dark: an SVG in each one's ink,
    /// a raster image (without `dark`) as it is on both.
    Icon { light: String, dark: Option<String> },
    /// A larger SVG on light and dark.
    Art { light: String, dark: String },
    /// A larger raster image, as it is.
    Image { uri: String, width: u32, height: u32 },
    /// An HTML fragment in a frame of its own.
    Html(String),
}

/// What `kit gallery` wrote.
#[derive(Serialize)]
struct Page {
    path: PathBuf,
    options: usize,
    bytes: u64,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let files = options(&args.files)?;
    let title = match &args.title {
        Some(title) => title.clone(),
        None => default_title(&args.files)?,
    };
    let stem = Some(words(&title)).filter(|stem| !stem.is_empty());
    let name = format!("{}.html", stem.as_deref().unwrap_or("gallery"));
    // An .html name is the page; any other, or one that ends in `/` or `/.`, names a directory
    // for it, as in `kit img`.
    let path = match &args.out {
        Some(out) => {
            let raw = out.as_os_str().as_encoded_bytes();
            let directory = raw.ends_with(b"/") || raw.ends_with(b"/.");
            let out = img::shown(out)?;
            if !directory && matches!(kind(&out), Some(Kind::Html)) && !out.is_dir() {
                out
            } else if out.exists() && !out.is_dir() {
                let what = if directory {
                    "not a directory"
                } else {
                    "neither a directory nor an .html file"
                };
                return Err(usage(format!("--out {}: {what}", out.display())));
            } else {
                out.join(name)
            }
        }
        None => default_out(ctx.project.as_ref(), "gallery")?.join(name),
    };
    if files.iter().any(|file| img::same_file(file, &path)) {
        return Err(usage(format!("{}: the page would replace an option", path.display())));
    }
    // The page keeps its choice under a key of its options' names and contents, each after its
    // length so that no two sets of options run together, and a page of other options with
    // the same title starts afresh. FNV-1a stays the same across Rust releases.
    let mut key = 0xcbf2_9ce4_8422_2325_u64;
    let mut cards = String::new();
    for (index, (file, name)) in files.iter().zip(names(&files)).enumerate() {
        let bytes =
            std::fs::read(file).map_err(|error| usage(format!("{}: {error}", file.display())))?;
        let lengths = [name.len(), bytes.len()].map(|length| (length as u64).to_le_bytes());
        for part in [&lengths[0][..], name.as_bytes(), &lengths[1][..], &bytes] {
            for &byte in part {
                key = (key ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
            }
        }
        cards.push_str(&card(&label(index), &name, &body(file, &bytes)?));
    }
    let page = format!(
        "<!doctype html>\n<html lang=\"ru\" data-key=\"{key:016x}\">\n<meta charset=\"utf-8\">\n\
         {GENERATOR}\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n<style>\n{CSS}</style>\n<div class=\"wrap\">\n\
         <header class=\"top\"><h1>{title}</h1><p>Вариантов: {count}</p>\
         <button type=\"button\" class=\"btn\" id=\"theme\">Переключить тему</button></header>\n\
         <div class=\"list\">{cards}</div>\n\
         <div class=\"bar\" role=\"status\"><p><span id=\"choice\" data-prefix=\"Вариант\" \
         data-empty=\"Выберите вариант\"></span><small>Скопируйте строку и отправьте её в чат\
         </small></p><button type=\"button\" class=\"btn\" id=\"copy\" data-idle=\"Скопировать\" \
         data-done=\"Скопировано\">Скопировать</button></div>\n</div>\n<script>\n{SCRIPT}</script>\n",
        title = escape(&title),
        count = files.len(),
    );
    let bytes = img::write_file(&path, |mut file| Ok(file.write_all(page.as_bytes())?))?;
    let written = Page { path, options: files.len(), bytes };
    if ctx.json {
        return print_json(&written);
    }
    let noun = if written.options == 1 { "option" } else { "options" };
    println!("{} {} {noun} {}", written.path.display(), written.options, size(written.bytes));
    Ok(())
}

/// The files to show, in order: a folder gives its images and HTML files by name, counting
/// numbers (`v2` before `v10`), and leaves out kit's own pages.
fn options(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for input in inputs {
        let input = img::shown(input)?;
        if input.is_dir() {
            let entries = std::fs::read_dir(&input)
                .map_err(|error| usage(format!("{}: {error}", input.display())))?;
            let mut found: Vec<PathBuf> = entries
                .filter_map(|entry| Some(entry.ok()?.path()))
                .filter(|path| path.is_file() && kind(path).is_some() && !own_page(path))
                .collect();
            if found.is_empty() {
                return Err(usage(format!("{}: no images or HTML files", input.display())));
            }
            found.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
            files.extend(found);
        } else if kind(&input).is_some() {
            files.push(input);
        } else {
            let shown = input.display();
            return Err(usage(format!("{shown}: kit gallery shows images, SVG and HTML files")));
        }
    }
    Ok(files)
}

enum Kind {
    Svg,
    Raster,
    Html,
}

fn kind(path: &Path) -> Option<Kind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "svg" => Some(Kind::Svg),
        "png" | "jpg" | "jpeg" | "webp" => Some(Kind::Raster),
        "html" | "htm" => Some(Kind::Html),
        _ => None,
    }
}

/// The first option's folder, or the folder given first.
fn default_title(inputs: &[PathBuf]) -> Result<String> {
    let first = img::shown(&inputs[0])?;
    let mut folder =
        if first.is_dir() { first.clone() } else { first.parent().unwrap_or(&first).to_path_buf() };
    if folder.file_name().is_none() {
        // A name that ends in `..` after a symlink: the folder the kernel lands in.
        folder = folder.canonicalize().unwrap_or(folder);
    }
    let name = folder.file_name().map(|name| name.to_string_lossy().into_owned());
    Ok(name.unwrap_or_else(|| "gallery".into()))
}

/// Whether an HTML file is a page of kit's: its head, where kit puts the mark, carries it.
fn own_page(path: &Path) -> bool {
    if !matches!(kind(path), Some(Kind::Html)) {
        return false;
    }
    let mut head = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(512).read_to_end(&mut head));
    read.is_ok() && String::from_utf8_lossy(&head).contains(GENERATOR)
}

/// Orders names as people count: runs of digits by their number, so `v2` comes before `v10`.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |chars: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                        digits.push(digit);
                    }
                    digits
                };
                let (x, y) = (number(&mut a), number(&mut b));
                let (short_x, short_y) = (x.trim_start_matches('0'), y.trim_start_matches('0'));
                short_x
                    .len()
                    .cmp(&short_y.len())
                    .then(short_x.cmp(short_y))
                    .then(x.len().cmp(&y.len()))
            }
            (x, y) => {
                let order = x.cmp(&y);
                a.next();
                b.next();
                order
            }
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Each option's name: its file stem. Where stems repeat, every option is named by its path
/// from the folder that holds them all, with extensions when only those tell them apart.
fn names(files: &[PathBuf]) -> Vec<String> {
    let unique = |names: &[String]| {
        names.iter().all(|name| names.iter().filter(|other| *other == name).count() == 1)
    };
    let stems: Vec<String> = files
        .iter()
        .map(|file| file.file_stem().unwrap_or_default().to_string_lossy().into_owned())
        .collect();
    if unique(&stems) {
        return stems;
    }
    let mut common = files[0].parent().unwrap_or(Path::new("/")).to_path_buf();
    while !files.iter().all(|file| file.starts_with(&common)) && common.pop() {}
    let paths = |extension: bool| -> Vec<String> {
        let path = |file: &PathBuf| {
            let path = file.strip_prefix(&common).unwrap_or(file);
            let path = if extension { path.to_path_buf() } else { path.with_extension("") };
            path.to_string_lossy().into_owned()
        };
        files.iter().map(path).collect()
    };
    let short = paths(false);
    if unique(&short) { short } else { paths(true) }
}

fn body(path: &Path, bytes: &[u8]) -> Result<Body> {
    match kind(path) {
        Some(Kind::Html) => {
            // A fragment without a doctype renders in quirks mode, where the page fills its
            // frame and the frame cannot shrink to it.
            let html = String::from_utf8_lossy(bytes).into_owned();
            let doctype = html
                .trim_start()
                .get(..9)
                .is_some_and(|start| start.eq_ignore_ascii_case("<!doctype"));
            Ok(Body::Html(if doctype { html } else { format!("<!doctype html>\n{html}") }))
        }
        Some(Kind::Svg) => {
            let size = img::svg_size(path)?;
            let text = String::from_utf8_lossy(bytes).into_owned();
            let [light, dark] = ["#14161a", "#f3f4f6"].map(|ink| svg_uri(&inked(&text, ink, size)));
            if size.0.max(size.1).round() <= f64::from(ICON) {
                Ok(Body::Icon { light, dark: Some(dark) })
            } else {
                Ok(Body::Art { light, dark })
            }
        }
        _ => {
            let (width, height, format) = img::describe(path)?;
            let mime = match format {
                Format::Jpeg(_) => "image/jpeg",
                Format::Webp(_) => "image/webp",
                Format::Png | Format::Png8 => "image/png",
            };
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            let uri = format!("data:{mime};base64,{data}");
            if width.max(height) <= ICON {
                Ok(Body::Icon { light: uri, dark: None })
            } else {
                Ok(Body::Image { uri, width, height })
            }
        }
    }
}

fn svg_uri(svg: &str) -> String {
    let data = base64::engine::general_purpose::STANDARD.encode(svg);
    format!("data:image/svg+xml;base64,{data}")
}

/// The SVG with an ink for `currentColor`, which is also the fill of a mark that sets none, and
/// a viewBox, so that an <img> of it takes the colour of its background's text and scales;
/// attributes the root has stay as they are.
fn inked(svg: &str, ink: &str, (width, height): (f64, f64)) -> String {
    let Some(start) = svg
        .match_indices("<svg")
        .map(|(at, _)| at)
        .find(|&at| svg[at + 4..].starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/'))
    else {
        return svg.to_owned();
    };
    let tag = &svg[start..start + svg[start..].find('>').unwrap_or(svg.len() - start)];
    let mut added = String::new();
    if !has_attribute(tag, "color") {
        added.push_str(&format!(" color=\"{ink}\""));
    }
    if !has_attribute(tag, "fill") {
        added.push_str(" fill=\"currentColor\"");
    }
    if !has_attribute(tag, "viewBox") {
        added.push_str(&format!(" viewBox=\"0 0 {width} {height}\""));
    }
    let at = start + 4;
    format!("{}{added}{}", &svg[..at], &svg[at..])
}

fn has_attribute(tag: &str, name: &str) -> bool {
    tag.match_indices(name).any(|(at, _)| {
        let before = tag[..at].chars().next_back().is_some_and(char::is_whitespace);
        before && tag[at + name.len()..].trim_start().starts_with('=')
    })
}

/// A, B … Z, then AA, AB … ZZ, then AAA.
fn label(index: usize) -> String {
    let mut letters = Vec::new();
    let mut rest = index + 1;
    while rest > 0 {
        rest -= 1;
        letters.push(char::from(b'A' + (rest % 26) as u8));
        rest /= 26;
    }
    letters.iter().rev().collect()
}

fn card(label: &str, name: &str, body: &Body) -> String {
    let name = escape(name);
    let view = match body {
        Body::Icon { light, dark } => {
            // Each pane holds its image once, in the large view, and the page's script shows it
            // at the sizes. A raster icon grows with its pixels showing; the sizes show it as a
            // page would.
            let pixel = if dark.is_none() { " pixel" } else { "" };
            let sizes: String = [16, 24, 32, 48]
                .map(|px| {
                    format!(
                        "<figure><img width=\"{px}\" height=\"{px}\" alt=\"\">\
                         <figcaption>{px}</figcaption></figure>"
                    )
                })
                .concat();
            let pane = |theme: &str, uri: &str| {
                format!(
                    "<div class=\"pane {theme}\"><img class=\"hero{pixel}\" src=\"{uri}\" \
                     alt=\"\"><div class=\"sizes\">{sizes}</div></div>"
                )
            };
            let dark = dark.as_ref().unwrap_or(light);
            format!("<div class=\"panes\">{}{}</div>", pane("light", light), pane("dark", dark))
        }
        Body::Art { light, dark } => {
            let pane = |theme: &str, uri: &str| {
                format!(
                    "<div class=\"pane {theme}\"><img class=\"art\" src=\"{uri}\" alt=\"\"></div>"
                )
            };
            format!("<div class=\"panes\">{}{}</div>", pane("light", light), pane("dark", dark))
        }
        Body::Image { uri, width, height } => format!(
            "<div class=\"shot\"><img src=\"{uri}\" width=\"{width}\" height=\"{height}\" \
             alt=\"\"></div>"
        ),
        Body::Html(html) => {
            format!("<iframe srcdoc=\"{}\" title=\"{label}\"></iframe>", escape(html))
        }
    };
    format!(
        "\n<article class=\"card\" data-label=\"{label}\" data-name=\"{name}\"><header>\
         <span class=\"label\">{label}</span><h2>{name}</h2><button type=\"button\" \
         class=\"btn pick\" data-off=\"Выбрать\" data-on=\"Выбрано\" aria-pressed=\"false\">\
         Выбрать</button></header>{view}</article>"
    )
}

/// Text for HTML, in content or in a quoted attribute.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
