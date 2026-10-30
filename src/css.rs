//! `--css FILE` of `kit shot` and `kit gallery`: shared stylesheets for local HTML fragments,
//! with the files their `url(...)`s name embedded, put before the fragment's own styles.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use base64::Engine;

use crate::output::usage;
use crate::project::absolute;

const BOM: &[u8] = b"\xEF\xBB\xBF";

/// Whether a path names an HTML file: `.html` or `.htm`.
pub fn html(path: &Path) -> bool {
    let extension = path.extension().and_then(|it| it.to_str()).map(str::to_ascii_lowercase);
    matches!(extension.as_deref(), Some("html" | "htm"))
}

/// A font file's MIME type, CSS format and the first bytes such a file starts with, by its
/// extension. A .ttf and an .otf are both sfnt files, with either outline.
pub fn font_type(path: &Path) -> Option<(&'static str, &'static str, &'static [&'static [u8]])> {
    const SFNT: &[&[u8]] = &[b"\0\x01\0\0", b"true", b"OTTO"];
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "woff2" => Some(("font/woff2", "woff2", &[b"wOF2"])),
        "woff" => Some(("font/woff", "woff", &[b"wOFF"])),
        "ttf" => Some(("font/ttf", "truetype", SFNT)),
        "otf" => Some(("font/otf", "opentype", SFNT)),
        _ => None,
    }
}

/// The MIME type of a font or image a stylesheet's `url(...)` may name, by its extension.
fn mime(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "svg" => Some("image/svg+xml"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => font_type(path).map(|(mime, ..)| mime),
    }
}

/// The `--css` files' stylesheets, in order, as one.
pub fn stylesheets(paths: &[PathBuf]) -> Result<String> {
    let sheets: Vec<String> = paths.iter().map(|path| stylesheet(path)).collect::<Result<_>>()?;
    Ok(sheets.join("\n"))
}

/// A `--css` file, read as UTF-8 with any other bytes replaced, with each relative `url(...)`
/// turned into a data: URI of its file, because Chromium refuses file:// fonts to a file://
/// page and a gallery carries everything in itself. A relative file kit cannot embed gets its
/// file:// URL, with a warning; other URLs stay, and `@import` is not followed. A file that
/// cannot be read exits 2.
fn stylesheet(path: &Path) -> Result<String> {
    let shown = path.display();
    let bytes = std::fs::read(path).map_err(|error| usage(format!("--css {shown}: {error}")))?;
    let css = String::from_utf8_lossy(bytes.strip_prefix(BOM).unwrap_or(&bytes)).into_owned();
    let folder = absolute(&std::env::current_dir()?.join(path));
    let folder = folder.parent().unwrap_or(Path::new("/"));
    let base = url::Url::from_directory_path(folder)
        .map_err(|()| usage(format!("--css {shown}: cannot make a file:// URL of its folder")))?;
    let (mut out, mut copied, mut at, mut import) = (String::new(), 0, 0, false);
    while at < css.len() {
        let rest = &css[at..];
        // Comments and strings are text: a `url(` or `/*` in them is not one.
        if rest.starts_with("/*") {
            at += rest.find("*/").map_or(rest.len(), |end| end + 2);
            continue;
        }
        if let Some(quote @ ('"' | '\'')) = rest.chars().next() {
            let unclosed = || rest.find('\n').unwrap_or(rest.len());
            at += quoted(rest, quote).map_or_else(unclosed, |(_, end)| end);
            continue;
        }
        import |= rest.get(..7).is_some_and(|word| word.eq_ignore_ascii_case("@import"));
        let named = rest.get(..4).is_some_and(|word| word.eq_ignore_ascii_case("url("));
        let word = css[..at].ends_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_');
        let found = if named && !word { url_token(&rest[4..]) } else { None };
        let Some((value, length)) = found else {
            at += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        if let Some(url) = resolved(&base, &value, &shown) {
            out.push_str(&css[copied..at]);
            out.push_str(&format!("url(\"{}\")", url.replace('"', "%22")));
            copied = at + 4 + length;
        }
        at += 4 + length;
    }
    if import {
        eprintln!("kit: warning: --css {shown}: @import is not followed");
    }
    out.push_str(&css[copied..]);
    Ok(out)
}

/// A CSS string that starts `text` with `quote`: its value, escapes resolved, and the length
/// through the closing quote. A newline or the end of the text ends it unclosed.
fn quoted(text: &str, quote: char) -> Option<(String, usize)> {
    let mut escaped = false;
    for (at, c) in text.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\n' => return None,
            _ if c == quote => return Some((unescape(&text[1..at]), at + 1)),
            _ => {}
        }
    }
    None
}

/// The URL of a `url(` token, escapes resolved, and the length of the rest of the token
/// through its `)`.
fn url_token(rest: &str) -> Option<(String, usize)> {
    let start = rest.len() - rest.trim_start().len();
    let inner = &rest[start..];
    let (value, after) = match inner.chars().next()? {
        quote @ ('"' | '\'') => {
            let (value, end) = quoted(inner, quote)?;
            (value, start + end)
        }
        _ => {
            let mut escaped = false;
            let end = inner.char_indices().find_map(|(at, c)| match c {
                _ if escaped => {
                    escaped = false;
                    None
                }
                '\\' => {
                    escaped = true;
                    None
                }
                ')' => Some(at),
                _ => None,
            })?;
            (unescape(inner[..end].trim_end()), start + end)
        }
    };
    let close = rest[after..].trim_start();
    close.starts_with(')').then(|| (value, rest.len() - close.len() + 1))
}

/// CSS escapes resolved: `\` and up to six hex digits with one optional whitespace after them
/// is that code point, `\` and a newline is nothing, `\` and another character is that one.
fn unescape(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6 {
            match chars.next_if(char::is_ascii_hexdigit) {
                Some(digit) => hex.push(digit),
                None => break,
            }
        }
        if hex.is_empty() {
            out.extend(chars.next().filter(|&c| c != '\n'));
            continue;
        }
        chars.next_if(char::is_ascii_whitespace);
        let code = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32);
        out.push(code.filter(|&c| c != '\0').unwrap_or('\u{FFFD}'));
    }
    out
}

/// A relative `url(...)` of a stylesheet in `base`, its folder: a data: URI of its file with
/// its `#` fragment, or the file's file:// URL with a warning when kit cannot embed it.
/// Other URLs, `/…` and `#…` stay (`None`).
fn resolved(base: &url::Url, value: &str, shown: &dyn std::fmt::Display) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.starts_with(['/', '#']) || url::Url::parse(value).is_ok() {
        return None;
    }
    let url = base.join(value).ok()?;
    let skipped = |why: &dyn std::fmt::Display| {
        eprintln!("kit: warning: --css {shown}: url({value}): {why}, so not embedded");
        Some(url.to_string())
    };
    let Ok(file) = url.to_file_path() else {
        return skipped(&"not a file path");
    };
    let Some(mime) = mime(&file) else {
        return skipped(&"not a font or an image");
    };
    match std::fs::read(&file) {
        Ok(data) => {
            let data = base64::engine::general_purpose::STANDARD.encode(data);
            let fragment = url.fragment().map(|fragment| format!("#{fragment}"));
            Some(format!("data:{mime};base64,{data}{}", fragment.unwrap_or_default()))
        }
        Err(error) => skipped(&error),
    }
}

/// The HTML with the stylesheet in a `<style>` right after its doctype, or at its start (after
/// a byte order mark) without one, so it comes first in the document and the page's own rules
/// come later. A `</` would end the element; `<\/` is the same text in CSS.
pub fn splice(html: &[u8], css: &str) -> Vec<u8> {
    let start = if html.starts_with(BOM) { BOM.len() } else { 0 };
    let start = start + html[start..].iter().take_while(|c| c.is_ascii_whitespace()).count();
    let doctype =
        html.get(start..start + 9).is_some_and(|it| it.eq_ignore_ascii_case(b"<!doctype"));
    let end = match html[start..].iter().position(|&c| c == b'>') {
        Some(at) if doctype => start + at + 1,
        _ => start,
    };
    let style = format!("\n<style>\n{}</style>\n", css.replace("</", "<\\/"));
    [&html[..end], style.as_bytes(), &html[end..]].concat()
}

/// The copies `kit shot --css` wrote and has not removed yet.
static COPIES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// `kit shot --css`: a copy of a local HTML target with the stylesheets spliced in, which kit
/// opens instead, so they apply before the page's scripts run. It sits beside the target, so
/// the target's relative URLs still resolve.
pub struct Copy {
    path: PathBuf,
    bytes: Vec<u8>,
    /// The copy's file:// URL, with the target's query and fragment.
    pub url: String,
}

impl Copy {
    /// Checks that `target` is a local HTML file and reads it and the `--css` files; exits 2
    /// otherwise. Nothing is written yet.
    pub fn new(target: &str, paths: &[PathBuf]) -> Result<Copy> {
        let url = url::Url::parse(target).ok().filter(|url| url.scheme() == "file");
        let file = url.as_ref().and_then(|url| url.to_file_path().ok()).filter(|file| html(file));
        let (Some(mut url), Some(file)) = (url, file) else {
            return Err(usage("--css goes with a local .html or .htm file as the target"));
        };
        let css = stylesheets(paths)?;
        let page = std::fs::read(&file).map_err(|error| usage(format!("{target}: {error}")))?;
        // The stylesheet may push the page's `<meta charset>` past the bytes a browser reads
        // for it, so a UTF-8 page says so with a byte order mark.
        let mark = std::str::from_utf8(&page).is_ok() && !page.starts_with(BOM);
        let bytes = [if mark { BOM } else { b"" }, &splice(&page, &css)].concat();
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let path = file.with_file_name(format!(".kit-{}-{name}", std::process::id()));
        let copy =
            url::Url::from_file_path(&path).map_err(|()| usage(format!("{target}: no path")))?;
        url.set_path(copy.path());
        Ok(Copy { path, bytes, url: url.into() })
    }

    /// Writes the copy; it goes when the guard is dropped, or by `remove_copies` on a signal.
    pub fn write(&self) -> Result<Written> {
        let context = || format!("writing {}, the target with --css", self.path.display());
        let mut open = std::fs::OpenOptions::new();
        let mut file = open.write(true).create_new(true).open(&self.path).with_context(context)?;
        COPIES.lock().unwrap_or_else(PoisonError::into_inner).push(self.path.clone());
        let guard = Written(self.path.clone());
        file.write_all(&self.bytes).with_context(context)?;
        Ok(guard)
    }
}

/// A copy on disk, removed when dropped.
pub struct Written(PathBuf);

impl Drop for Written {
    fn drop(&mut self) {
        let mut copies = COPIES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = copies.iter().position(|path| *path == self.0) {
            copies.remove(at);
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// Removes the copies not removed yet, when a signal ends kit without drops.
pub fn remove_copies() {
    for path in std::mem::take(&mut *COPIES.lock().unwrap_or_else(PoisonError::into_inner)) {
        let _ = std::fs::remove_file(path);
    }
}
