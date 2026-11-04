//! Markdown sections cut at `#` and `##` headings: the Checks section of `kit pr` and the PR
//! template `kit pr open --template` fills. Also the outline of a file as Gitea renders it,
//! with every heading's anchor and section, for `kit docs` and `kit replace --section`.

use std::collections::HashSet;

/// The line ending `line` ends with: CRLF, or LF also when it has none.
pub fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else { "\n" }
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
    let lines =
        |text: &str, eol: &str| text.trim_end().replace("\r\n", "\n").replace('\n', eol) + eol;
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
    /// An ATX heading's line, trimmed, as `kit replace --section` names it, a list marker or
    /// `>` before it included; None for setext.
    pub written: Option<String>,
    /// The byte offset and number (from 1) of the heading's first line.
    pub start: usize,
    pub line: usize,
    /// The end of the section: the byte after its last line that is not blank before the next
    /// heading of the same or a higher level, or the end of the file, and that line's number.
    pub end: usize,
    pub last: usize,
}

impl Heading {
    /// Whether `kit replace --section HEADING` names this heading: an ATX heading by its line,
    /// a setext one as `## Title` at its level.
    pub fn named(&self, heading: &str) -> bool {
        match &self.written {
            Some(line) => line == heading,
            None => format!("{} {}", "#".repeat(self.level), self.title) == heading,
        }
    }
}

/// The headings of `text` in order, with their sections.
pub fn outline(text: &str) -> Vec<Heading> {
    // (level, title as written, start offset, ATX line)
    let mut found: Vec<(usize, String, usize, Option<String>)> = Vec::new();
    let mut starts = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut comment = false;
    let mut front = text.lines().next().is_some_and(|first| first.trim_end() == "---")
        && text.lines().skip(1).any(|line| matches!(line.trim_end(), "---" | "..."));
    // The paragraph the current line may underline: its first line's offset and its lines.
    let mut paragraph: Option<(usize, Vec<&str>)> = None;
    // Inside a list, quote, table or HTML block, whose lines start no paragraph.
    let mut block = false;
    // Inside an HTML block, which runs to a blank line and has no Markdown.
    let mut html = false;
    // The labels of reference definitions, which make `[text][label]` a link.
    let mut labels: HashSet<String> = HashSet::new();
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        let at = offset;
        starts.push(at);
        offset += line.len();
        let trimmed = line.trim_end();
        if front {
            front = index == 0 || !matches!(trimmed, "---" | "...");
            continue;
        }
        let unindented = unindent(trimmed);
        if let Some((mark, len)) = fence {
            if unindented.is_some_and(|text| {
                fence_run(text, mark).is_some_and(|(n, rest)| n >= len && rest.is_empty())
            }) {
                fence = None;
            }
            continue;
        }
        if comment {
            comment = !line.contains("-->");
            continue;
        }
        if trimmed.trim_start().is_empty() {
            (paragraph, block, html) = (None, false, false);
            continue;
        }
        if html {
            continue;
        }
        let Some(text) = unindented else {
            // Indented code, or a paragraph's continuation.
            if let Some((_, lines)) = &mut paragraph {
                lines.push(trimmed.trim());
            }
            continue;
        };
        if text.starts_with("<!--") {
            comment = !text.contains("-->");
            paragraph = None;
            continue;
        }
        fence = b"`~".iter().copied().find_map(|mark| {
            let (len, info) = fence_run(text, mark)?;
            (mark == b'~' || !info.contains('`')).then_some((mark, len))
        });
        if fence.is_some() {
            paragraph = None;
            continue;
        }
        if let Some((level, title)) = heading(text) {
            found.push((level, title.to_owned(), at, Some(text.to_owned())));
            (paragraph, block) = (None, false);
            continue;
        }
        if let Some((level, title)) = contained(text).and_then(heading) {
            found.push((level, title.to_owned(), at, Some(text.to_owned())));
            (paragraph, block) = (None, true);
            continue;
        }
        if paragraph.is_none()
            && let Some(label) = text.strip_prefix('[').and_then(|rest| rest.split_once("]:"))
            && !label.0.trim().is_empty()
        {
            labels.insert(label.0.trim().to_lowercase());
            continue;
        }
        if html_block(text) {
            (paragraph, block, html) = (None, true, true);
            continue;
        }
        if let Some(level) = underline(text)
            && let Some((start, lines)) = paragraph.take()
        {
            found.push((level, lines.join(" "), start, None));
            continue;
        }
        if breaks(text) {
            paragraph = None;
            continue;
        }
        if opens_block(text) {
            (paragraph, block) = (None, true);
            continue;
        }
        match &mut paragraph {
            Some((_, lines)) => lines.push(text.trim()),
            None if !block => paragraph = Some((at, vec![text.trim()])),
            None => {}
        }
    }
    let line_of = |byte: usize| starts.partition_point(|&start| start < byte).max(1);
    // Where a span from `start` up to `next` ends without its trailing blank lines.
    let trim = |start: usize, next: usize| start + text[start..next].trim_end().len();
    let mut used: HashSet<String> = HashSet::new();
    let mut headings: Vec<Heading> = Vec::with_capacity(found.len());
    for (index, (level, written_title, start, written)) in found.iter().enumerate() {
        let (title, id) = attributes(written_title);
        let shown = plain(&title, &labels);
        let anchor = id.unwrap_or_else(|| anchor(&shown));
        let next = found[index + 1..].iter().find(|other| other.0 <= *level);
        let end = trim(*start, next.map_or(text.len(), |other| other.2));
        used.insert(anchor.clone());
        headings.push(Heading {
            level: *level,
            title,
            slug: String::new(),
            anchor,
            written: written.clone(),
            start: *start,
            line: line_of(*start + 1),
            end,
            last: line_of(end),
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

/// The level of a setext underline: a run of `=` (1) or `-` (2), trailing spaces allowed.
fn underline(text: &str) -> Option<usize> {
    let mark = text.bytes().next()?;
    let level = match mark {
        b'=' => 1,
        b'-' => 2,
        _ => return None,
    };
    text.trim_end().bytes().all(|byte| byte == mark).then_some(level)
}

/// Whether `text` is a thematic break: three or more `-`, `*` or `_`, spaces between allowed.
fn breaks(text: &str) -> bool {
    let marks: Vec<u8> = text.bytes().filter(|byte| !matches!(byte, b' ' | b'\t')).collect();
    marks.len() >= 3
        && matches!(marks[0], b'-' | b'*' | b'_')
        && marks.iter().all(|&b| b == marks[0])
}

/// What follows the list markers and `>`s `text` starts with; None when it starts with none.
fn contained(text: &str) -> Option<&str> {
    let mut rest = text;
    loop {
        let bytes = rest.as_bytes();
        let digits = bytes.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let marker = match bytes.first() {
            Some(b'>') => 1,
            Some(b'-' | b'*' | b'+') if bytes.get(1) == Some(&b' ') => 2,
            _ if (1..=9).contains(&digits)
                && matches!(bytes.get(digits), Some(b'.' | b')'))
                && bytes.get(digits + 1) == Some(&b' ') =>
            {
                digits + 2
            }
            _ => break,
        };
        rest = rest[marker..].trim_start_matches(' ');
    }
    (rest.len() < text.len()).then_some(rest)
}

/// Whether `text` opens an HTML block, by CommonMark's rules: a block-level tag such as
/// `<div>` or `</details>`, `<script>`, `<pre>` or `<style>`, or any tag alone on its line.
fn html_block(text: &str) -> bool {
    const BLOCK: [&str; 37] = [
        "address",
        "article",
        "aside",
        "blockquote",
        "body",
        "center",
        "dd",
        "details",
        "dialog",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "iframe",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "script",
        "section",
        "style",
        "summary",
        "table",
    ];
    const MORE: [&str; 8] = ["tbody", "td", "textarea", "tfoot", "th", "thead", "tr", "ul"];
    let Some(rest) = text.strip_prefix('<') else { return false };
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest.chars().take_while(char::is_ascii_alphanumeric).collect();
    if name.is_empty() || !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let after = rest[name.len()..].chars().next();
    let ends = after.is_none_or(|c| c == '>' || c == '/' || c.is_whitespace());
    ends && (BLOCK.contains(&lower.as_str())
        || MORE.contains(&lower.as_str())
        || (text.ends_with('>') && text.matches('<').count() == 1))
}

/// Whether `text` opens a block whose lines start no paragraph: a list item, a quote, an HTML
/// block or a table's delimiter row.
fn opens_block(text: &str) -> bool {
    let bytes = text.as_bytes();
    let spaced = |at: usize| bytes.get(at).is_none_or(|&byte| byte == b' ' || byte == b'\t');
    let digits = bytes.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let table = text.contains(['|', ':'])
        && text.contains('-')
        && text.bytes().all(|byte| matches!(byte, b'|' | b':' | b'-' | b' ' | b'\t'));
    (matches!(bytes[0], b'-' | b'*' | b'+') && spaced(1))
        || ((1..=9).contains(&digits)
            && matches!(bytes.get(digits), Some(b'.' | b')'))
            && spaced(digits + 1))
        || bytes[0] == b'>'
        || table
}

/// A heading's title without the attribute block goldmark reads at its end, such as
/// `{#id .class}`, and the id the block sets.
fn attributes(title: &str) -> (String, Option<String>) {
    let trimmed = title.trim_end();
    let Some(open) = trimmed.strip_suffix('}').and_then(|inner| inner.rfind('{')) else {
        return (trimmed.to_owned(), None);
    };
    let block = &trimmed[open + 1..trimmed.len() - 1];
    let valid = |word: &str| {
        (word.len() > 1 && (word.starts_with('#') || word.starts_with('.'))) || word.contains('=')
    };
    if block.trim().is_empty() || !block.split_whitespace().all(valid) {
        return (trimmed.to_owned(), None);
    }
    let id = block.split_whitespace().find_map(|word| word.strip_prefix('#')).map(str::to_owned);
    (trimmed[..open].trim_end().to_owned(), id)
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

/// The text Gitea shows for inline Markdown: code spans' content, a link's text without its
/// target, no images, raw HTML or emphasis marks, entities and escapes resolved. `labels` are
/// the file's reference definitions, without which `[text][label]` is no link.
fn plain(inline: &str, labels: &HashSet<String>) -> String {
    let chars: Vec<char> = inline.chars().collect();
    let mut out = Vec::new();
    inline_text(&chars, labels, &mut out);
    drop_emphasis(&mut out);
    out.into_iter().map(|(c, _)| c).collect()
}

/// The characters `chars` shows, each with whether it is literal: escaped, or in code, so
/// never an emphasis mark.
fn inline_text(chars: &[char], labels: &HashSet<String>, out: &mut Vec<(char, bool)>) {
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        match c {
            '\\' if chars.get(at + 1).is_some_and(char::is_ascii_punctuation) => {
                out.push((chars[at + 1], true));
                at += 2;
            }
            '`' => {
                let len = chars[at..].iter().take_while(|&&c| c == '`').count();
                let close = (at + len..chars.len()).find(|&from| {
                    chars[from] == '`'
                        && (from == 0 || chars[from - 1] != '`')
                        && chars[from..].iter().take_while(|&&c| c == '`').count() == len
                });
                match close {
                    Some(close) => {
                        out.extend(chars[at + len..close].iter().map(|&c| (c, true)));
                        at = close + len;
                    }
                    None => {
                        out.extend(chars[at..at + len].iter().map(|&c| (c, true)));
                        at += len;
                    }
                }
            }
            '!' if chars.get(at + 1) == Some(&'[') => match link(chars, at + 1, labels) {
                Some((_, after)) => at = after,
                None => {
                    out.push(('!', false));
                    at += 1;
                }
            },
            '[' => match link(chars, at, labels) {
                Some((close, after)) => {
                    inline_text(&chars[at + 1..close], labels, out);
                    at = after;
                }
                None => {
                    out.push(('[', false));
                    at += 1;
                }
            },
            '<' => {
                let end = chars[at + 1..].iter().position(|&c| c == '>').map(|p| at + 1 + p);
                let inner: Option<String> = end.map(|end| chars[at + 1..end].iter().collect());
                match (end, inner) {
                    (Some(end), Some(inner)) if autolink(&inner) => {
                        out.extend(inner.chars().map(|c| (c, true)));
                        at = end + 1;
                    }
                    (Some(end), Some(inner)) if html_tag(&inner) => at = end + 1,
                    _ => {
                        out.push(('<', false));
                        at += 1;
                    }
                }
            }
            '&' => match entity(&chars[at..]) {
                Some((decoded, len)) => {
                    out.extend(decoded.map(|c| (c, true)));
                    at += len;
                }
                None => {
                    out.push(('&', false));
                    at += 1;
                }
            },
            '*' => at += 1,
            '~' if chars.get(at + 1) == Some(&'~') => at += 2,
            _ => {
                out.push((c, false));
                at += 1;
            }
        }
    }
}

/// The link that opens at `chars[open]`, a `[`: the index of its `]` and of the character
/// after its `(target)` or its `[label]` that `labels` defines; None for any other brackets.
fn link(chars: &[char], open: usize, labels: &HashSet<String>) -> Option<(usize, usize)> {
    let close = matching(chars, open, '[', ']')?;
    match chars.get(close + 1) {
        Some('(') => Some((close, matching(chars, close + 1, '(', ')')? + 1)),
        Some('[') => {
            let end = matching(chars, close + 1, '[', ']')?;
            let label: String = match end == close + 2 {
                true => chars[open + 1..close].iter().collect(),
                false => chars[close + 2..end].iter().collect(),
            };
            labels.contains(&label.trim().to_lowercase()).then_some((close, end + 1))
        }
        _ => None,
    }
}

/// The index of the bracket that closes the one at `chars[open]`, skipping escaped ones.
fn matching(chars: &[char], open: usize, left: char, right: char) -> Option<usize> {
    let mut depth = 0;
    let mut at = open;
    while at < chars.len() {
        match chars[at] {
            '\\' => at += 1,
            c if c == left => depth += 1,
            c if c == right => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// Whether `<inner>` is an autolink: a URL with a scheme, or an email address.
fn autolink(inner: &str) -> bool {
    if inner.contains(|c: char| c.is_whitespace() || c == '<') {
        return false;
    }
    let scheme = inner.split_once(':').map(|(scheme, _)| scheme);
    let is_scheme = scheme.is_some_and(|scheme| {
        (2..=32).contains(&scheme.len())
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    });
    is_scheme
        || inner.split_once('@').is_some_and(|(user, host)| !user.is_empty() && host.contains('.'))
}

/// Whether `<inner>` is a raw HTML tag, comment or declaration.
fn html_tag(inner: &str) -> bool {
    let name = inner.strip_prefix('/').unwrap_or(inner);
    name.starts_with(|c: char| c.is_ascii_alphabetic()) || inner.starts_with(['!', '?'])
}

/// The character an HTML entity at the start of `chars` stands for, and its length; None for
/// text that is no entity. A named entity kit does not know stands for nothing: most are
/// punctuation, which an anchor drops.
fn entity(chars: &[char]) -> Option<(Option<char>, usize)> {
    let end = chars.iter().take(34).position(|&c| c == ';')?;
    let name: String = chars[1..end].iter().collect();
    let decoded = match name.as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()) => {
            return Some((None, end + 1));
        }
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    };
    Some((Some(decoded), end + 1))
}

/// Drops the runs of `_` that open and close emphasis, by CommonMark's flanking rules: a run
/// inside a word, as in snake_case, stays, and so does one without a partner.
fn drop_emphasis(out: &mut Vec<(char, bool)>) {
    let mut runs: Vec<(usize, usize, bool, bool)> = Vec::new();
    let mut at = 0;
    while at < out.len() {
        if out[at] != ('_', false) {
            at += 1;
            continue;
        }
        let end = at + out[at..].iter().take_while(|&&item| item == ('_', false)).count();
        let before = at.checked_sub(1).map(|index| out[index].0);
        let after = out.get(end).map(|item| item.0);
        let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
        let punct = |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace());
        let left = !space(after) && (!punct(after) || space(before) || punct(before));
        let right = !space(before) && (!punct(before) || space(after) || punct(after));
        let opens = left && (!right || punct(before));
        let closes = right && (!left || punct(after));
        runs.push((at, end, opens, closes));
        at = end;
    }
    let mut open: Vec<usize> = Vec::new();
    let mut dropped: Vec<(usize, usize)> = Vec::new();
    for (index, &(_, _, opens, closes)) in runs.iter().enumerate() {
        if closes && let Some(opener) = open.pop() {
            dropped.extend([(runs[opener].0, runs[opener].1), (runs[index].0, runs[index].1)]);
            continue;
        }
        if opens {
            open.push(index);
        }
    }
    dropped.sort_unstable();
    for &(from, to) in dropped.iter().rev() {
        out.drain(from..to);
    }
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
