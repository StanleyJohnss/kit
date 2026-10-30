//! Markdown sections cut at `#` and `##` headings: the Checks section of `kit pr` and the PR
//! template `kit pr open --template` fills.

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

/// Whether `line` is an ATX heading of any level.
pub fn is_heading(line: &str) -> bool {
    unindent(line.trim_end()).and_then(heading).is_some()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_opener_with_its_closer_ends_on_its_line() {
        for opener in ["<!-- x -->", "<!-->", "<!--->"] {
            let body = format!("{opener}\n## What\nx\n");
            assert_eq!(titles(&body), ["What"], "{opener}");
        }
        assert!(titles("<!--\n## Hidden\n-->\n").is_empty());
    }
}
