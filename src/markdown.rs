//! Markdown sections cut at `#` and `##` headings: the Checks section of `kit pr` and the PR
//! template `kit pr open --template` fills. Also the outline of a file as Gitea renders it,
//! with every heading's anchor and section, for `kit docs` and `kit replace --section`.

use std::collections::HashSet;
use std::sync::LazyLock;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;

/// The line ending `line` ends with: CRLF, or LF also when it has none.
pub fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else { "\n" }
}

/// `text` with every line break, CRLF or LF, written as `eol`.
pub fn with_ending(text: &str, eol: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', eol)
}

/// The level and title of `text`, a line without its indent and trailing spaces, when it is
/// an ATX heading: one to six `#`s, then a space or tab before the title, whose closing `#`s
/// are left out.
fn heading(text: &str) -> Option<(usize, &str)> {
    let level = text.bytes().take_while(|&byte| byte == b'#').count();
    let rest = &text[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let title = rest.trim_matches([' ', '\t']);
    let open = title.trim_end_matches('#');
    if open.is_empty() || open.ends_with([' ', '\t']) {
        return Some((level, open.trim_end_matches([' ', '\t'])));
    }
    Some((level, title))
}

/// A part of a Markdown body: the text before its first heading, or a `#` heading of level 1 or
/// 2 outside a code fence or HTML comment, with its level and title, up to the next such heading.
struct Part<'a> {
    from: usize,
    to: usize,
    heading: Option<(usize, &'a str)>,
}

impl Part<'_> {
    /// Whether the part is the level-2 section titled `title`, in any case.
    fn titled(&self, title: &str) -> bool {
        self.heading.is_some_and(|(level, own)| level == 2 && own.eq_ignore_ascii_case(title))
    }
}

/// `body` cut at its `#` headings of level 1 or 2 outside code fences and HTML comments; the
/// first part, the text before them, may be empty. A heading underlined with `=` or `-` cuts
/// nothing. A comment runs from a line that starts with `<!--` to the first `-->`.
fn split(body: &str) -> Vec<Part<'_>> {
    // The marker and length of the open code fence, which only a fence as long closes.
    let mut fence: Option<(u8, usize)> = None;
    let mut comment = false;
    let mut parts = vec![Part { from: 0, to: body.len(), heading: None }];
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let text = unindent(line.trim_end());
        if let Some((mark, len)) = fence {
            if text.is_some_and(|text| {
                fence_run(text, mark).is_some_and(|(n, rest)| n >= len && rest.is_empty())
            }) {
                fence = None;
            }
        } else if comment {
            comment = !line.contains("-->");
        } else if let Some(text) = text.filter(|text| text.starts_with("<!--")) {
            // `<!-->` and `<!--->` close on their own line too.
            comment = !text.contains("-->");
        } else if let Some(text) = text {
            fence = b"`~".iter().copied().find_map(|mark| {
                let (len, info) = fence_run(text, mark)?;
                (mark == b'~' || !info.contains('`')).then_some((mark, len))
            });
            if let Some(found) = heading(text).filter(|&(level, _)| level <= 2) {
                if let Some(last) = parts.last_mut() {
                    last.to = offset;
                }
                parts.push(Part { from: offset, to: body.len(), heading: Some(found) });
            }
        }
        offset += line.len();
    }
    parts
}

/// The bytes of `body`'s first level-2 section titled `title` in any case: from its heading to
/// the next `#` heading of level 1 or 2, or to the end.
pub fn section(body: &str, title: &str) -> Option<(usize, usize)> {
    split(body).iter().find(|part| part.titled(title)).map(|part| (part.from, part.to))
}

/// The titles of `body`'s level-2 sections.
pub fn titles(body: &str) -> Vec<&str> {
    let headings = split(body).into_iter().filter_map(|part| part.heading);
    headings.filter(|&(level, _)| level == 2).map(|(_, title)| title).collect()
}

/// `template` filled from `body`: each `## Title` section becomes `body`'s first section of that
/// title in any case, and `body`'s text before its first heading, when not blank, takes the
/// place of the template's. `body`'s other sections follow at the end, after a blank line. The
/// template's other bytes stay; the text from `body` takes the line ending of the heading it
/// replaces, or else of the template's last line. Also returns the titles of the template's
/// sections `body` lacks, which stay as they are.
pub fn fill(template: &str, body: &str) -> (String, Vec<String>) {
    let given = split(body);
    // Blank text counts as used: it neither replaces nor follows.
    let mut used: Vec<bool> =
        given.iter().map(|part| body[part.from..part.to].trim().is_empty()).collect();
    let mut take = |matches: &dyn Fn(&Part) -> bool| {
        let at = (0..given.len()).find(|&at| !used[at] && matches(&given[at]))?;
        used[at] = true;
        Some(&body[given[at].from..given[at].to])
    };
    // `text` without its trailing blank lines, in `eol` lines, the last one ended too.
    let lines = |text: &str, eol: &str| with_ending(text.trim_end(), eol) + eol;
    let parts = split(template);
    let (mut out, mut missing) = (String::new(), Vec::new());
    for (at, part) in parts.iter().enumerate() {
        let text = &template[part.from..part.to];
        let new = match part.heading {
            None => take(&|given| given.heading.is_none()),
            Some((2, title)) => {
                let found = take(&|given| given.titled(title));
                if found.is_none() {
                    missing.push(title.to_owned());
                }
                found
            }
            Some(_) => None,
        };
        let Some(new) = new else {
            out.push_str(text);
            continue;
        };
        let eol = line_ending(template[part.from..].split_inclusive('\n').next().unwrap_or(""));
        out.push_str(&lines(new, eol));
        if at + 1 < parts.len() {
            out.push_str(eol);
        }
    }
    let eol = line_ending(&template[..template.rfind('\n').map_or(0, |at| at + 1)]);
    for (at, part) in given.iter().enumerate() {
        if used[at] {
            continue;
        }
        if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("\n\r\n") {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(eol);
        }
        out.push_str(&lines(&body[part.from..part.to], eol));
    }
    (out, missing)
}

/// `line` without the up to three spaces a heading or a fence may start with; None when it has
/// more, so it is indented code.
fn unindent(line: &str) -> Option<&str> {
    let text = line.trim_start_matches(' ');
    (line.len() - text.len() <= 3).then_some(text)
}

/// The length of the run of three or more `mark`s `text` starts with, and the rest trimmed.
fn fence_run(text: &str, mark: u8) -> Option<(usize, &str)> {
    let len = text.bytes().take_while(|&byte| byte == mark).count();
    (len >= 3).then(|| (len, text[len..].trim()))
}

/// A heading as Gitea renders it, with the section it opens: an ATX heading, or a setext one
/// under a paragraph, outside code fences, HTML comments and the YAML front matter at the top.
#[derive(Clone, Debug)]
pub struct Heading {
    pub level: usize,
    /// The text as written, without an ATX heading's marks and an attribute block such as
    /// `{#id}`; a setext heading's lines joined with spaces.
    pub title: String,
    /// The anchor Gitea gives the heading, without `user-content-`; empty when it gives none.
    pub anchor: String,
    /// The anchor kit names it by: Gitea's for the first heading of each anchor, which a link
    /// opens, and the anchor with -1, -2 for the repeats, which Gitea leaves without their own.
    pub slug: String,
    /// How `kit replace --section` names the heading: an ATX heading by its line, trimmed, a
    /// setext one as `## Title` at its level; None inside a list item or a quote, whose
    /// markers a replacement would cut.
    pub name: Option<String>,
    /// The byte offset and number (from 1) of the heading's first line.
    pub start: usize,
    pub line: usize,
    /// The end of the section: the byte after its last line that is not blank before the next
    /// heading of the same or a higher level, or the end of the file, and that line's number.
    pub end: usize,
    pub last: usize,
    /// The same for the section's own text, which ends at its first subheading.
    pub own_end: usize,
    pub own_last: usize,
}

impl Heading {
    /// Whether `kit replace --section HEADING` names this heading.
    pub fn named(&self, heading: &str) -> bool {
        self.name.as_deref() == Some(heading)
    }
}

/// The options Gitea's goldmark renders Markdown with, as pulldown-cmark names them.
fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_HEADING_ATTRIBUTES
}

/// The targets of `text`'s Markdown links and images, reference-style ones resolved, with the
/// byte offset where each starts; none in code. Raw HTML's links are left out: telling them
/// from text and comments needs an HTML parser.
pub fn links(text: &str) -> Vec<(usize, String)> {
    let parser = Parser::new_ext(text, options()).into_offset_iter();
    parser
        .filter_map(|(event, range)| match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                Some((range.start, dest_url.to_string()))
            }
            _ => None,
        })
        .collect()
}

/// The `id` and `name` values of `text`'s raw HTML, which a link's anchor may name too. Read
/// leniently, so at worst a missing anchor passes, never a present one fails.
pub fn html_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (event, _) in Parser::new_ext(text, options()).into_offset_iter() {
        if let Event::Html(html) | Event::InlineHtml(html) = event {
            ids.extend(attributes(&html, &["id", "name"]).into_iter().map(|(_, value)| value));
        }
    }
    ids
}

/// The values of the attributes `names` in the tags of an HTML chunk, outside comments, with
/// their offsets: quoted or not, character references decoded.
fn attributes(html: &str, names: &[&str]) -> Vec<(usize, String)> {
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)[\s/]([a-z][a-z0-9_:.-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
            .expect("valid regex")
    });
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<!--.*?(?:-->|$)").expect("valid regex"));
    // Comments become spaces, so the offsets stay.
    let mut plain = html.to_owned();
    for found in COMMENT.find_iter(html) {
        plain.replace_range(found.range(), &" ".repeat(found.len()));
    }
    let mut values = Vec::new();
    for found in ATTRIBUTE.captures_iter(&plain) {
        let name = &found[1];
        if !names.iter().any(|wanted| wanted.eq_ignore_ascii_case(name)) {
            continue;
        }
        let value = found.get(2).or(found.get(3)).or(found.get(4)).expect("one value matches");
        values.push((found.get(1).map_or(0, |m| m.start()), references(value.as_str())));
    }
    values
}

/// `value` with its HTML character references decoded: numeric ones, and `&amp;`, `&lt;`,
/// `&gt;`, `&quot;` and `&apos;`.
fn references(value: &str) -> String {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:#([0-9]{1,7})|#[xX]([0-9a-fA-F]{1,6})|(amp|lt|gt|quot|apos));")
            .expect("valid regex")
    });
    REFERENCE
        .replace_all(value, |found: &regex::Captures| {
            let code = match (found.get(1), found.get(2), found.get(3)) {
                (Some(decimal), _, _) => decimal.as_str().parse().ok(),
                (_, Some(hex), _) => u32::from_str_radix(hex.as_str(), 16).ok(),
                (_, _, Some(name)) => Some(match name.as_str() {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    _ => '\'',
                } as u32),
                _ => None,
            };
            code.and_then(char::from_u32).map_or_else(|| found[0].to_owned(), String::from)
        })
        .into_owned()
}

/// A heading the parser is reading.
struct Reading {
    level: usize,
    /// The id of a `{#id}` block.
    id: Option<String>,
    /// The start of its first line, and whether the heading starts after a list marker or `>`
    /// there, or spans lines as a setext heading does.
    line: usize,
    contained: bool,
    setext: bool,
    /// Its inline source, its text as shown, and how deep in nested inlines the parser is.
    title: String,
    shown: String,
    depth: usize,
}

/// A heading found: its level, title as written, text as shown, `{#id}`, the start of its
/// first line, and how `kit replace --section` names it.
struct Found {
    level: usize,
    title: String,
    shown: String,
    id: Option<String>,
    start: usize,
    name: Option<String>,
}

/// The headings of `text` in order, with their sections, by a CommonMark parser with
/// GitHub's tables, strikethrough, task lists and footnotes, YAML front matter and goldmark's
/// `{#id}` heading attributes, as Gitea renders Markdown.
pub fn outline(text: &str) -> Vec<Heading> {
    let mut found: Vec<Found> = Vec::new();
    let mut open: Option<Reading> = None;
    // How deep in an image the parser is, whose alt text Gitea leaves out of the anchor.
    let mut image = 0;
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        match &event {
            Event::Start(Tag::Heading { level, id, .. }) => {
                let line = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
                open = Some(Reading {
                    level: *level as usize,
                    id: id.as_ref().map(|id| id.to_string()),
                    line,
                    contained: !text[line..range.start].trim().is_empty(),
                    setext: text[range.clone()].trim_end().contains('\n'),
                    title: String::new(),
                    shown: String::new(),
                    depth: 0,
                });
                continue;
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(heading) = open.take() {
                    // An inline element that spans lines keeps its line breaks in its source.
                    let title = heading.title.lines().map(str::trim).collect::<Vec<_>>();
                    let title = title.join(" ").trim().to_owned();
                    let first = text[heading.line..].lines().next().unwrap_or_default().trim();
                    let name = match (heading.contained, heading.setext) {
                        (true, _) => None,
                        (false, true) => Some(format!("{} {title}", "#".repeat(heading.level))),
                        (false, false) => Some(first.to_owned()),
                    };
                    let (level, shown, id, start) =
                        (heading.level, heading.shown, heading.id, heading.line);
                    found.push(Found { level, title, shown, id, start, name });
                }
                continue;
            }
            Event::Start(Tag::Image { .. }) => image += 1,
            Event::End(TagEnd::Image) => image -= 1,
            _ => {}
        }
        let Some(heading) = open.as_mut() else { continue };
        if heading.depth == 0 {
            match &event {
                Event::SoftBreak | Event::HardBreak => heading.title.push(' '),
                _ => heading.title.push_str(&text[range.clone()]),
            }
        }
        match event {
            Event::Start(_) => heading.depth += 1,
            Event::End(_) => heading.depth -= 1,
            Event::Text(part) | Event::Code(part) if image == 0 => heading.shown.push_str(&part),
            Event::SoftBreak | Event::HardBreak if image == 0 => heading.shown.push(' '),
            _ => {}
        }
    }
    let starts: Vec<usize> =
        std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let line_of = |byte: usize| starts.partition_point(|&start| start < byte).max(1);
    // Where a span from `start` up to `next` ends without its trailing blank lines.
    let trim = |start: usize, next: usize| start + text[start..next].trim_end().len();
    let mut used: HashSet<String> = HashSet::new();
    let mut headings: Vec<Heading> = Vec::with_capacity(found.len());
    for (index, heading) in found.iter().enumerate() {
        let anchor = heading.id.clone().unwrap_or_else(|| anchor(&heading.shown));
        let next = found[index + 1..].iter().find(|other| other.level <= heading.level);
        let end = trim(heading.start, next.map_or(text.len(), |other| other.start));
        let sub = found.get(index + 1).map_or(text.len(), |other| other.start);
        let own_end = trim(heading.start, sub);
        used.insert(anchor.clone());
        headings.push(Heading {
            level: heading.level,
            title: heading.title.clone(),
            slug: String::new(),
            anchor,
            name: heading.name.clone(),
            start: heading.start,
            line: line_of(heading.start + 1),
            end,
            last: line_of(end),
            own_end,
            own_last: line_of(own_end),
        });
    }
    // The first heading of each anchor keeps it; a repeat takes the first free -N.
    let mut taken: HashSet<String> = HashSet::new();
    for heading in &mut headings {
        if heading.anchor.is_empty() {
            continue;
        }
        let mut slug = heading.anchor.clone();
        let mut n = 0;
        while taken.contains(&slug) || (n > 0 && used.contains(&slug)) {
            n += 1;
            slug = format!("{}-{n}", heading.anchor);
        }
        taken.insert(slug.clone());
        heading.slug = slug;
    }
    headings
}

/// The anchor Gitea makes of a heading's plain text: lower case, letters, digits, `_` and `-`
/// kept, each space a `-`, the rest dropped.
pub fn anchor(plain: &str) -> String {
    let mut id = String::new();
    for c in plain.trim().chars() {
        if c.is_whitespace() {
            id.push('-');
        } else if c.is_alphanumeric() || c == '_' || c == '-' {
            id.extend(c.to_lowercase());
        }
    }
    id
}

#[cfg(test)]
mod tests {
    use super::outline;

    /// The spans `kit replace --section` overwrites: no heading in front matter, a fence or an
    /// HTML block, a setext heading starts at its paragraph, and a section ends before the
    /// next heading of its level without its trailing blank lines.
    #[test]
    fn sections_end_at_the_next_heading_gitea_renders() {
        let text = "---\n# yaml\n---\n# A\n\n```\n# code\n```\n<div>\n# html\n</div>\n\n\
                    ## B\ntext\n\nSetext\nC\n---\n\n- # D\n";
        let headings = outline(text);
        let found: Vec<(usize, &str, &str)> = headings
            .iter()
            .map(|h| (h.level, h.title.as_str(), text[h.start..h.end].lines().last().unwrap()))
            .collect();
        let expected =
            [(1, "A", "---"), (2, "B", "text"), (2, "Setext C", "---"), (1, "D", "- # D")];
        assert_eq!(found, expected);
    }
}
