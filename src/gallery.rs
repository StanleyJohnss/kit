//! `kit gallery`: options to choose from on one HTML page. Each image, GIF, video, SVG or HTML
//! fragment is a card with a letter, its name and a button to pick it, and the bar at the bottom holds the
//! choice to copy into the chat. The page carries everything in itself.

use std::cmp::Ordering;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::film::video::{Media, quick_media};
use crate::img::{self, Format};
use crate::output::{print_json, size, usage};
use crate::process;
use crate::project::{default_out, words};
use crate::{Ctx, css, doctor, tools};

const CSS: &str = include_str!("gallery.css");
const SCRIPT: &str = include_str!("gallery.js");

/// Marks kit's own pages, which a folder of options leaves out.
const GENERATOR: &str = "<meta name=\"generator\" content=\"kit gallery\">";

/// Images up to this size are icons, shown at 16 to 48 px on light and dark.
const ICON: u32 = 128;

/// A page larger than this opens slowly on a phone.
const HEAVY: u64 = 25 * 1024 * 1024;

#[derive(clap::Args)]
pub struct Args {
    /// Images (PNG, JPEG, WebP, GIF, SVG), videos (MP4, M4V, WebM), HTML fragments, or folders of
    /// them, in order.
    #[arg(required = true)]
    files: Vec<PathBuf>,
    /// Show every option, image or video, as Telegram shows a profile picture: a large circle
    /// and a dark and a light chat-list row with it at 54 and 34 px.
    #[arg(long)]
    avatar: bool,
    /// The page title [default: meta.json's title, or the folder of the first option].
    #[arg(long)]
    title: Option<String>,
    /// The options' names, notes, ranks, swatches and wordmarks [default: meta.json in the
    /// first option's folder, when it has one].
    #[arg(long, value_name = "FILE")]
    meta: Option<PathBuf>,
    /// A stylesheet put before each HTML fragment's own styles; repeatable, in order.
    #[arg(long, value_name = "FILE")]
    css: Vec<PathBuf>,
    /// The output .html file, or a directory for it [default: kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
}

/// kit's meta.json: a title and the options by file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetaFile {
    title: Option<String>,
    #[serde(default)]
    options: serde_json::Map<String, serde_json::Value>,
}

/// What meta.json says of one option.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Meta {
    name: Option<String>,
    notes: Option<String>,
    rank: Option<i64>,
    #[serde(default)]
    swatches: Vec<String>,
    wordmark: Option<Wordmark>,
    /// The option's key in meta.json, which the copied choice keeps beside `name`.
    #[serde(skip)]
    key: String,
}

/// Text set beside the mark, in a font file relative to meta.json.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wordmark {
    text: String,
    font: Option<PathBuf>,
    /// The font's family on the page.
    #[serde(skip)]
    family: Option<String>,
}

/// The options' meta.json, read.
#[derive(Default)]
struct Metas {
    /// The file read, if any.
    path: PathBuf,
    title: Option<String>,
    /// Per option, in the options' order.
    options: Vec<Meta>,
    /// The file, for the page key.
    bytes: Vec<u8>,
    /// The `@font-face` rules of the wordmarks' fonts, which carry the fonts' bytes.
    fonts: String,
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
    /// A video that plays muted and looped, as it is, and its first frame.
    Video { uri: String, poster: Option<String>, facts: String, dimensions: Option<(u32, u32)> },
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
    let folder = first_folder(&args.files)?;
    let mut metas = read_meta(args.meta.as_deref(), &folder, &files)?;
    let css = css::stylesheets(&args.css)?;
    if args.avatar
        && let Some(file) = files.iter().find(|file| matches!(kind(file), Some(Kind::Html)))
    {
        let shown = file.display();
        return Err(usage(format!("--avatar: {shown}: an HTML fragment is not a picture")));
    }
    let ffprobe = tools::on_path("ffprobe");
    let ffmpeg = tools::on_path("ffmpeg");
    let videos = files.iter().any(|file| matches!(kind(file), Some(Kind::Video(_))));
    if videos && ffprobe.is_none() {
        let hint = doctor::install_hint("ffprobe");
        eprintln!("kit: warning: no ffprobe, so video durations and sizes are left out: {hint}");
    }
    if videos && ffmpeg.is_none() {
        let hint = doctor::install_hint("ffmpeg");
        eprintln!("kit: warning: no ffmpeg, so a video shows no frame until it loads: {hint}");
    }
    if args.avatar && metas.options.iter().any(|meta| meta.wordmark.is_some()) {
        eprintln!("kit: warning: --avatar: a picture has no wordmark, so meta.json's are left out");
    }
    if !css.is_empty() && !files.iter().any(|file| matches!(kind(file), Some(Kind::Html))) {
        eprintln!("kit: warning: --css: no HTML options to style");
    }
    // `--title` wins over meta.json's; whichever is used must say something.
    let (title, from) = match args.title.clone() {
        Some(title) => (Some(title), "--title".to_owned()),
        None => (metas.title.take(), format!("{}: title", metas.path.display())),
    };
    if title.as_ref().is_some_and(|title| title.trim().is_empty()) {
        return Err(usage(format!("{from}: empty")));
    }
    let title = title.unwrap_or_else(|| folder_name(&folder));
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
    // the same title starts afresh; meta.json and --css count too. FNV-1a stays the same
    // across Rust releases.
    let mut key = 0xcbf2_9ce4_8422_2325_u64;
    let mut hash = |part: &[u8]| {
        for &byte in (part.len() as u64).to_le_bytes().iter().chain(part) {
            key = (key ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    let names = names(&files);
    // Ranked options come first, by rank, then the rest in their order.
    let mut order: Vec<usize> = (0..files.len()).collect();
    let rank = |index: usize| metas.options[index].rank;
    order.sort_by_key(|&index| (rank(index).is_none(), rank(index)));
    // Each file is read once, and a video is checked before ffprobe and ffmpeg read it.
    let mut contents = Vec::with_capacity(files.len());
    for file in &files {
        let bytes =
            std::fs::read(file).map_err(|error| usage(format!("{}: {error}", file.display())))?;
        if let Some(Kind::Video(mime)) = kind(file) {
            check_video(file, mime, &bytes)?;
        }
        contents.push(bytes);
    }
    let mut probes = probe_videos(ffprobe.as_deref(), ffmpeg.as_deref(), &files);
    if process::interrupted() != 0 {
        return Err(anyhow::anyhow!("interrupted"));
    }
    let mut cards = String::new();
    for (index, &option) in order.iter().enumerate() {
        let (file, name, bytes) = (&files[option], &names[option], &contents[option]);
        hash(name.as_bytes());
        hash(bytes);
        let meta = &metas.options[option];
        let body = body(file, bytes, &css, std::mem::take(&mut probes[option]))?;
        cards.push_str(&card(&label(index), name, &body, meta, args.avatar));
    }
    // An avatar page shows no wordmark, so it carries and counts no wordmark font.
    if args.avatar {
        metas.fonts.clear();
    }
    if !metas.bytes.is_empty() {
        hash(&metas.bytes);
        hash(metas.fonts.as_bytes());
    }
    if !css.is_empty() {
        hash(css.as_bytes());
    }
    let head = format!(
        "<!doctype html>\n<html lang=\"ru\" data-key=\"{key:016x}\">\n<meta charset=\"utf-8\">\n\
         {GENERATOR}\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n<style>\n{CSS}{fonts}</style>\n<div class=\"wrap\">\n\
         <header class=\"top\"><h1>{title}</h1><p>Вариантов: {count}</p>\
         <button type=\"button\" class=\"btn\" id=\"theme\">Переключить тему</button></header>\n\
         <div class=\"list\">",
        title = escape(&title),
        count = files.len(),
        fonts = metas.fonts,
    );
    let tail = format!(
        "</div>\n\
         <div class=\"bar\" role=\"status\"><p><span id=\"choice\" data-prefix=\"Вариант\" \
         data-empty=\"Выберите вариант\"></span><small>Скопируйте строку и отправьте её в чат\
         </small></p><button type=\"button\" class=\"btn\" id=\"copy\" data-idle=\"Скопировать\" \
         data-done=\"Скопировано\">Скопировать</button></div>\n</div>\n<script>\n{SCRIPT}</script>\n"
    );
    // The cards, which hold the options' bytes, are written as they are, not copied into a page.
    let length = (head.len() + cards.len() + tail.len()) as u64;
    if length > HEAVY {
        let shown = size(length);
        eprintln!(
            "kit: warning: the page is {shown}, over {}: a phone opens it slowly",
            size(HEAVY)
        );
    }
    let bytes = img::write_file(&path, |mut file| {
        for part in [&head, &cards, &tail] {
            file.write_all(part.as_bytes())?;
        }
        Ok(())
    })?;
    let written = Page { path, options: files.len(), bytes };
    if ctx.json {
        return print_json(&written);
    }
    let noun = if written.options == 1 { "option" } else { "options" };
    println!("{} {} {noun} {}", written.path.display(), written.options, size(written.bytes));
    Ok(())
}

/// What ffprobe reads of each video among `files`, and its first frame from ffmpeg as a small
/// JPEG data address, a few videos at a time; nothing for the other files, or for what kit has
/// no program for. A Ctrl-C stops taking videos, and kit exits once each program's group is
/// killed.
fn probe_videos(ffprobe: Option<&Path>, ffmpeg: Option<&Path>, files: &[PathBuf]) -> Vec<Probed> {
    let videos: Vec<usize> = (0..files.len())
        .filter(|&index| matches!(kind(&files[index]), Some(Kind::Video(_))))
        .collect();
    if ffprobe.is_none() && ffmpeg.is_none() {
        return files.iter().map(|_| Probed::default()).collect();
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
    let read = process::parallel(&videos, workers, |&index| {
        let path = &files[index];
        let media = ffprobe.map(|ffprobe| quick_media(ffprobe, path));
        // A video ffprobe refused exits with that error, without a frame.
        let refused = media.as_ref().is_some_and(Result::is_err);
        let poster = ffmpeg.filter(|_| !refused).and_then(|ffmpeg| match poster(ffmpeg, path) {
            Ok(poster) => Some(poster),
            Err(error) => {
                eprintln!("kit: warning: {}: no poster frame: {error:#}", path.display());
                None
            }
        });
        Probed { media, poster }
    });
    let mut probes: Vec<Probed> = files.iter().map(|_| Probed::default()).collect();
    for (index, probed) in videos.into_iter().zip(read) {
        probes[index] = probed;
    }
    probes
}

/// What `probe_videos` read of a video.
#[derive(Default)]
struct Probed {
    /// From ffprobe, when kit found it.
    media: Option<Result<Media>>,
    /// The first frame, when kit found ffmpeg and it made one.
    poster: Option<String>,
}

/// The first frame of the video at `path`, at most 640 px wide, as a JPEG data address: what
/// the video shows before the page's script gives it its source.
fn poster(ffmpeg: &Path, path: &Path) -> Result<String> {
    let mut command = std::process::Command::new(ffmpeg);
    command.args(["-v", "error", "-nostdin", "-i"]).arg(tools::ffmpeg_url(path)).args([
        "-frames:v",
        "1",
        "-vf",
        "scale='min(640,iw)':-2",
        "-pix_fmt",
        "yuvj420p",
        "-c:v",
        "mjpeg",
        "-q:v",
        "5",
        "-f",
        "image2pipe",
        "-",
    ]);
    let output = crate::film::video::run(&mut command, None)?;
    if output.stdout.is_empty() {
        anyhow::bail!("ffmpeg gave no frame");
    }
    Ok(data_uri("image/jpeg", &output.stdout))
}

/// The files to show, in order: a folder gives its images, videos and HTML files by name, counting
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
                return Err(usage(format!("{}: no images, videos or HTML files", input.display())));
            }
            found.sort_by(|a, b| natural(&a.to_string_lossy(), &b.to_string_lossy()));
            files.extend(found);
        } else if kind(&input).is_some() {
            files.push(input);
        } else {
            let shown = input.display();
            let what =
                "kit gallery shows images, GIFs, MP4, M4V and WebM videos, SVG and HTML files";
            return Err(usage(format!("{shown}: {what}")));
        }
    }
    Ok(files)
}

enum Kind {
    Svg,
    Raster,
    Gif,
    /// A video, with its MIME type.
    Video(&'static str),
    Html,
}

fn kind(path: &Path) -> Option<Kind> {
    if css::html(path) {
        return Some(Kind::Html);
    }
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "svg" => Some(Kind::Svg),
        "png" | "jpg" | "jpeg" | "webp" => Some(Kind::Raster),
        "gif" => Some(Kind::Gif),
        "mp4" | "m4v" => Some(Kind::Video("video/mp4")),
        "webm" => Some(Kind::Video("video/webm")),
        _ => None,
    }
}

/// The first option's folder, or the folder given first.
fn first_folder(inputs: &[PathBuf]) -> Result<PathBuf> {
    let first = img::shown(&inputs[0])?;
    Ok(if first.is_dir() { first.clone() } else { first.parent().unwrap_or(&first).to_path_buf() })
}

/// The default title: the folder's name.
fn folder_name(folder: &Path) -> String {
    let mut folder = folder.to_path_buf();
    if folder.file_name().is_none() {
        // A name that ends in `..` after a symlink: the folder the kernel lands in.
        folder = folder.canonicalize().unwrap_or(folder);
    }
    let name = folder.file_name().map(|name| name.to_string_lossy().into_owned());
    name.unwrap_or_else(|| "gallery".into())
}

/// The options' meta.json: `--meta`, or else the one in the first option's folder. A found one
/// that cannot be read or is not JSON exits 2, as a typo in kit's would; JSON with neither
/// `options` nor `title` is another tool's and is passed over with a warning. Its `options`
/// are keyed by files relative to it: a file left off this page is passed over, and a key that
/// names no file, an unknown field, a bad colour or a font that cannot be read exits 2 naming
/// the key.
fn read_meta(given: Option<&Path>, folder: &Path, files: &[PathBuf]) -> Result<Metas> {
    let mut metas = Metas { options: vec![Meta::default(); files.len()], ..Metas::default() };
    let path = match given {
        Some(path) => img::shown(path)?,
        None if folder.join("meta.json").is_file() => folder.join("meta.json"),
        None => return Ok(metas),
    };
    let shown = path.display();
    let bytes = std::fs::read(&path).map_err(|error| usage(format!("{shown}: {error}")))?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| usage(format!("{shown}: {error}")))?;
    if given.is_none() && value.get("options").is_none() && value.get("title").is_none() {
        eprintln!(
            "kit: warning: {shown}: neither \"options\" nor \"title\", so not kit's; passed over"
        );
        return Ok(metas);
    }
    let file: MetaFile =
        serde_json::from_value(value).map_err(|error| usage(format!("{shown}: {error}")))?;
    let base = path.parent().unwrap_or(Path::new("/"));
    let mut named = vec![false; files.len()];
    // Keys and options meet by their real paths, so a symlink names its target; a hard link is
    // a file of its own.
    let real: Vec<Option<PathBuf>> = files.iter().map(|file| file.canonicalize().ok()).collect();
    // Each font file once, by its family on the page.
    let mut families: Vec<(PathBuf, String)> = Vec::new();
    for (key, value) in file.options {
        let wrong = |what: &dyn std::fmt::Display| usage(format!("{shown}: {key}: {what}"));
        let Ok(target) = base.join(&key).canonicalize() else {
            return Err(wrong(&"no such option file"));
        };
        let indices: Vec<usize> =
            (0..files.len()).filter(|&index| real[index].as_ref() == Some(&target)).collect();
        if indices.is_empty() {
            // A file left off this page, as when a few of a folder's options are given.
            continue;
        }
        if indices.iter().any(|&index| named[index]) {
            return Err(wrong(&"names an option named before"));
        }
        let mut meta: Meta = serde_json::from_value(value).map_err(|error| wrong(&error))?;
        if let Some(swatch) = meta.swatches.iter().find(|swatch| !colour(swatch)) {
            return Err(wrong(&format!("swatches: {swatch}: not a hex colour such as #1f5fd1")));
        }
        if let Some(Wordmark { font: Some(font), family, .. }) = &mut meta.wordmark {
            let font = base.join(&*font);
            let bad = |what: &dyn std::fmt::Display| {
                wrong(&format!("wordmark.font: {}: {what}", font.display()))
            };
            let real = font.canonicalize().ok();
            if let Some((_, known)) = families.iter().find(|(path, _)| real.as_ref() == Some(path))
            {
                *family = Some(known.clone());
            } else {
                let Some((mime, format, magic)) = css::font_type(&font) else {
                    return Err(bad(&"not a woff2, woff, ttf or otf"));
                };
                let data = std::fs::read(&font).map_err(|error| bad(&error))?;
                if !magic.iter().any(|magic| data.starts_with(magic)) {
                    return Err(bad(&format!("not a {format} font inside")));
                }
                let name = format!("kit-wordmark-{}", families.len() + 1);
                let data = base64::engine::general_purpose::STANDARD.encode(data);
                metas.fonts.push_str(&format!(
                    "@font-face {{ font-family: \"{name}\"; \
                     src: url(\"data:{mime};base64,{data}\") format(\"{format}\"); }}\n"
                ));
                *family = Some(name.clone());
                families.extend(real.map(|real| (real, name)));
            }
        }
        meta.key = key.clone();
        for index in indices {
            named[index] = true;
            metas.options[index] = meta.clone();
        }
    }
    metas.title = file.title;
    metas.bytes = bytes;
    metas.path = path.clone();
    Ok(metas)
}

/// A swatch: `#` and 3, 4, 6 or 8 hex digits.
fn colour(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 4 | 6 | 8) && digits.chars().all(|c| c.is_ascii_hexdigit())
    })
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
/// Zero padding decides only between names that tie in everything else, so `f01_a` comes before
/// `f1_b`, and `f1_a` before `f01_a`.
pub(crate) fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    let mut padding = Ordering::Equal;
    loop {
        let order = match (a.peek(), b.peek()) {
            (None, None) => return padding,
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
                padding = padding.then(x.len().cmp(&y.len()));
                short_x.len().cmp(&short_y.len()).then(short_x.cmp(short_y))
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

/// `css` is the `--css` stylesheets, which an HTML fragment gets before its own styles;
/// `probe` is what ffprobe and ffmpeg read of a video.
fn body(path: &Path, bytes: &[u8], css: &str, probe: Probed) -> Result<Body> {
    let bad = |what: &str| usage(format!("{}: not {what}", path.display()));
    match kind(path) {
        Some(Kind::Gif) => {
            // The image crate here has no GIF decoder; the logical screen's size is in the header.
            let size = (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"))
                .then(|| bytes.get(6..10))
                .flatten()
                .map(|b| {
                    (
                        u32::from(u16::from_le_bytes([b[0], b[1]])),
                        u32::from(u16::from_le_bytes([b[2], b[3]])),
                    )
                })
                .filter(|&(width, height)| width > 0 && height > 0);
            let Some((width, height)) = size else { return Err(bad("a GIF")) };
            let uri = data_uri("image/gif", bytes);
            if width.max(height) <= ICON {
                Ok(Body::Icon { light: uri, dark: None })
            } else {
                Ok(Body::Image { uri, width, height })
            }
        }
        Some(Kind::Video(mime)) => {
            // `run` checked the bytes.
            let mut facts = Vec::new();
            let mut dimensions = None;
            if let Some(video) = probe.media {
                // A file ffprobe rejects exits 2, a broken ffprobe 1, as in `kit film`. A length
                // it does not find, as in a one-frame video, is left off the card.
                let video = video?;
                dimensions = Some((video.width, video.height));
                facts.push(format!("{}\u{d7}{}", video.width, video.height));
                if video.duration.is_finite() && video.duration > 0.0 {
                    facts.push(format!("{:.1} s", video.duration));
                }
            }
            facts.push(size(bytes.len() as u64));
            Ok(Body::Video {
                uri: data_uri(mime, bytes),
                poster: probe.poster,
                facts: facts.join(" \u{b7} "),
                dimensions,
            })
        }
        Some(Kind::Html) => {
            // A fragment without a doctype renders in quirks mode, where the page fills its
            // frame and the frame cannot shrink to it.
            let html = String::from_utf8_lossy(bytes).into_owned();
            let doctype = html
                .trim_start()
                .get(..9)
                .is_some_and(|start| start.eq_ignore_ascii_case("<!doctype"));
            let html = if doctype { html } else { format!("<!doctype html>\n{html}") };
            if css.is_empty() {
                return Ok(Body::Html(html));
            }
            Ok(Body::Html(css::splice(&html, css)))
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
            let uri = data_uri(mime, bytes);
            if width.max(height) <= ICON {
                Ok(Body::Icon { light: uri, dark: None })
            } else {
                Ok(Body::Image { uri, width, height })
            }
        }
    }
}

/// Refuses with exit 2 a video at `path` whose `bytes` do not start as a video of type `mime`.
fn check_video(path: &Path, mime: &str, bytes: &[u8]) -> Result<()> {
    let (known, what) = if mime == "video/webm" {
        (bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]), "a WebM video")
    } else {
        // The first box is usually `ftyp`; other files start with one of these.
        let known = bytes.get(4..8).is_some_and(|kind| {
            [b"ftyp", b"moov", b"wide", b"free", b"skip", b"mdat"].iter().any(|k| *k == kind)
        });
        (known, "an MP4 video")
    };
    if !known {
        return Err(usage(format!("{}: not {what}", path.display())));
    }
    Ok(())
}

fn svg_uri(svg: &str) -> String {
    data_uri("image/svg+xml", svg.as_bytes())
}

/// A data address of `bytes`, encoded straight into the address's own string.
fn data_uri(mime: &str, bytes: &[u8]) -> String {
    let mut uri = String::with_capacity(mime.len() + 13 + bytes.len().div_ceil(3) * 4);
    uri.push_str("data:");
    uri.push_str(mime);
    uri.push_str(";base64,");
    base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut uri);
    uri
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

fn card(label: &str, name: &str, body: &Body, meta: &Meta, avatar: bool) -> String {
    // A name from meta.json keeps the file beside it in the copied choice, so the files can be
    // told apart: `Вариант B · Round seal (seal.svg)`.
    let (name, choice) = match &meta.name {
        Some(given) => (escape(given), escape(&format!("{given} ({})", meta.key))),
        None => (escape(name), escape(name)),
    };
    // The wordmark stands beside an icon or a larger SVG in each pane, and on a line of its own
    // above a picture or a fragment; a generic family stands in when its font cannot show.
    let wordmark = meta.wordmark.as_ref().map(|wordmark| {
        let style = wordmark
            .family
            .as_ref()
            .map(|family| format!(" style=\"font-family: {family}, ui-sans-serif, sans-serif\""));
        let text = escape(&wordmark.text);
        format!("<span class=\"wordmark\"{}>{text}</span>", style.unwrap_or_default())
    });
    let lockup = |mark: String| match &wordmark {
        Some(wordmark) => format!("<div class=\"lockup\">{mark}{wordmark}</div>"),
        None => mark,
    };
    let view = match body {
        _ if avatar => avatar_view(body, &name),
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
                let hero = lockup(format!("<img class=\"hero{pixel}\" src=\"{uri}\" alt=\"\">"));
                format!(
                    "<div class=\"pane {theme}\">{hero}<div class=\"sizes\">{sizes}</div></div>"
                )
            };
            let dark = dark.as_ref().unwrap_or(light);
            format!("<div class=\"panes\">{}{}</div>", pane("light", light), pane("dark", dark))
        }
        Body::Art { light, dark } => {
            let pane = |theme: &str, uri: &str| {
                let art = lockup(format!("<img class=\"art\" src=\"{uri}\" alt=\"\">"));
                format!("<div class=\"pane {theme}\">{art}</div>")
            };
            format!("<div class=\"panes\">{}{}</div>", pane("light", light), pane("dark", dark))
        }
        Body::Image { uri, width, height } => format!(
            "{}<div class=\"shot\"><img src=\"{uri}\" width=\"{width}\" height=\"{height}\" \
             alt=\"\"></div>",
            lockup(String::new())
        ),
        Body::Video { uri, poster, dimensions, .. } => format!(
            "{}<div class=\"shot\">{}</div>",
            lockup(String::new()),
            video(Some(uri), poster.as_deref(), "", *dimensions)
        ),
        Body::Html(html) => format!(
            "{}<iframe srcdoc=\"{}\" title=\"{label}\"></iframe>",
            lockup(String::new()),
            escape(html)
        ),
    };
    let mut notes =
        meta.notes.as_ref().map(|notes| format!("<p class=\"notes\">{}</p>", escape(notes)));
    if let Body::Video { facts, .. } = body {
        notes.get_or_insert_default().push_str(&format!("<p class=\"facts\">{facts}</p>"));
    }
    let swatches: String = meta
        .swatches
        .iter()
        .map(|hex| format!("<li><span style=\"background: {hex}\"></span>{hex}</li>"))
        .collect();
    let swatches = if swatches.is_empty() {
        swatches
    } else {
        format!("<ul class=\"swatches\">{swatches}</ul>")
    };
    format!(
        "\n<article class=\"card\" data-label=\"{label}\" data-name=\"{choice}\"><header>\
         <span class=\"label\">{label}</span><div class=\"name\"><h2>{name}</h2>{}</div>\
         <button type=\"button\" class=\"btn pick\" data-off=\"Выбрать\" data-on=\"Выбрано\" \
         aria-pressed=\"false\">Выбрать</button></header>{view}{swatches}</article>",
        notes.unwrap_or_default()
    )
}

/// A video that plays muted and looped, inline on an iPhone. It has no source in the page, so
/// the browser loads nothing until the page's script gives it one: `uri` is the video's bytes
/// as a data address in `data-src`, which the script turns into a blob address, which WebKit
/// plays and seeks where it would not a data address; without `uri` the script gives it that
/// address from another video of the same option. So the page reads each video once. `poster`,
/// its first frame, shows until then, at once. Its size, when known, reserves the card's room
/// as the video loads; the page's styles give the box the picture's proportions.
fn video(
    uri: Option<&str>,
    poster: Option<&str>,
    class: &str,
    dimensions: Option<(u32, u32)>,
) -> String {
    let size = dimensions
        .map(|(width, height)| {
            format!(" width=\"{width}\" height=\"{height}\" style=\"--w: {width}; --h: {height}\"")
        })
        .unwrap_or_default();
    let data = uri.map(|uri| format!(" data-src=\"{uri}\"")).unwrap_or_default();
    let poster = poster.map(|poster| format!(" poster=\"{poster}\"")).unwrap_or_default();
    format!(
        "<video{class}{size}{data}{poster} muted loop playsinline preload=\"auto\" \
         disablepictureinpicture></video>"
    )
}

/// An option as a profile picture: a large circle, and a dark and a light chat-list row with it
/// at 54 and 34 px beside the name. The media is in the page once, in the large circle; the
/// page's script shows it in the small ones, a video as a video of each circle.
fn avatar_view(body: &Body, name: &str) -> String {
    // An SVG has an ink for each background, as on its cards: the night row and a dark page show
    // the `dark` variant, the day row and a light page the `light` one.
    let big = match body {
        Body::Video { uri, poster, dimensions, .. } => {
            video(Some(uri), poster.as_deref(), " class=\"source\"", *dimensions)
        }
        Body::Icon { light, dark: Some(dark) } | Body::Art { light, dark } => format!(
            "<img class=\"source ink-light\" src=\"{light}\" alt=\"\">\
             <img class=\"source ink-dark\" src=\"{dark}\" alt=\"\">"
        ),
        Body::Icon { light: uri, .. } | Body::Image { uri, .. } => {
            format!("<img class=\"source\" src=\"{uri}\" alt=\"\">")
        }
        Body::Html(_) => String::new(),
    };
    let small = if matches!(body, Body::Video { .. }) {
        |_: u32| video(None, None, "", None)
    } else {
        |px: u32| format!("<img width=\"{px}\" height=\"{px}\" alt=\"\">")
    };
    let row = |px: u32| {
        format!(
            "<div class=\"row\"><span class=\"pic p{px}\">{}</span><b>{name}</b></div>",
            small(px)
        )
    };
    let chat = |theme: &str| format!("<div class=\"chat {theme}\">{}{}</div>", row(54), row(34));
    format!(
        "<div class=\"avatar\"><div class=\"pic big\">{big}</div>\
         <div class=\"chats\">{}{}</div></div>",
        chat("night"),
        chat("day")
    )
}

/// Text for HTML, in content or in a quoted attribute.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}
