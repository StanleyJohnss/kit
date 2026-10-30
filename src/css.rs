//! `--css FILE` of `kit shot` and `kit gallery`: shared stylesheets for local HTML fragments,
//! with the files their `url(...)`s name embedded, put before the fragment's own styles.

use std::path::{Path, PathBuf};

use anyhow::Result;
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
    // The depth of parentheses inside `image-set(`, where a string right inside it is a URL
    // too; one inside `type(…)` or another function is not.
    let mut image_set = 0_usize;
    while at < css.len() {
        let rest = &css[at..];
        // Comments and other strings are text: a `url(` or `/*` in them is not one.
        if rest.starts_with("/*") {
            at += rest.find("*/").map_or(rest.len(), |end| end + 2);
            continue;
        }
        if let Some(quote @ ('"' | '\'')) = rest.chars().next() {
            let Some((value, end)) = quoted(rest, quote) else {
                at += rest.find('\n').unwrap_or(rest.len());
                continue;
            };
            if image_set == 1
                && let Some(url) = resolved(&base, &value, &shown)
            {
                out.push_str(&css[copied..at]);
                out.push_str(&format!("\"{}\"", url.replace('"', "%22")));
                copied = at + end;
            }
            at += end;
            continue;
        }
        let before = &css[..at];
        let word = before.ends_with(|c: char| c.is_alphanumeric() || c == '-' || c == '_');
        let starts =
            |name: &str| rest.get(..name.len()).is_some_and(|it| it.eq_ignore_ascii_case(name));
        let webkit = before
            .get(at.saturating_sub(8)..)
            .is_some_and(|it| it.eq_ignore_ascii_case("-webkit-"));
        if starts("image-set(") && (!word || webkit) {
            image_set += 1;
            at += "image-set(".len();
            continue;
        }
        if image_set > 0 && rest.starts_with('(') {
            image_set += 1;
        } else if image_set > 0 && rest.starts_with(')') {
            image_set -= 1;
        } else if rest.starts_with([';', '}']) {
            // A declaration or block ends any image-set an unbalanced `(` left open.
            image_set = 0;
        }
        import |= starts("@import");
        let found = if starts("url(") && !word { url_token(&rest[4..]) } else { None };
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

/// Where the `<style>` goes in an HTML page: past a byte order mark, whitespace, comments and
/// the doctype, so the page keeps its mode; without a doctype, right after the `<head>` or else
/// the `<html>` start tag, or else where the content starts. It is never before a doctype.
fn style_at(html: &[u8]) -> usize {
    let mut at = if html.starts_with(BOM) { BOM.len() } else { 0 };
    loop {
        at += html[at..].iter().take_while(|c| c.is_ascii_whitespace()).count();
        if !html[at..].starts_with(b"<!--") {
            break;
        }
        match find(&html[at..], b"-->") {
            Some(end) => at += end + 3,
            None => return at,
        }
    }
    let after = |start: usize| find(&html[start..], b">").map_or(html.len(), |end| start + end + 1);
    if html.get(at..at + 9).is_some_and(|it| it.eq_ignore_ascii_case(b"<!doctype")) {
        return after(at);
    }
    for tag in [&b"<head"[..], b"<html"] {
        let mut from = at;
        while let Some(start) = find(&html[from..], tag).map(|start| from + start) {
            let next = html.get(start + tag.len()).copied().unwrap_or(b'>');
            if next == b'>' || next == b'/' || next.is_ascii_whitespace() {
                return after(start);
            }
            from = start + tag.len();
        }
    }
    at
}

/// Where `needle` first stands in `hay`, ASCII case ignored.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|window| window.eq_ignore_ascii_case(needle))
}

/// The `<style>` element of the stylesheets. A `</` would end it; `<\/` is the same in CSS.
fn style(css: &str) -> String {
    format!("\n<style>\n{}</style>\n", css.replace("</", "<\\/"))
}

/// The HTML with the stylesheets in a `<style>` that comes first in the document, so the
/// page's own rules come later.
pub fn splice(html: &str, css: &str) -> String {
    let at = style_at(html.as_bytes());
    format!("{}{}{}", &html[..at], style(css), &html[at..])
}

/// `splice` of a page in any encoding, as `kit shot --css` serves it.
pub fn splice_bytes(html: &[u8], css: &str) -> Vec<u8> {
    let at = style_at(html);
    [&html[..at], style(css).as_bytes(), &html[at..]].concat()
}
