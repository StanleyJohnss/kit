//! The span mode of `kit replace`: the text from one anchor up to a second one.

use std::ops::Range;

use memchr::memmem;
use regex::bytes::Regex;

use crate::replace::miss::closest_line;

/// An anchor: a text or a regular expression.
pub enum Needle {
    Text(Vec<u8>),
    Regex(Regex),
}

impl Needle {
    /// The first match that starts at or after `from`.
    fn find(&self, data: &[u8], from: usize) -> Option<Range<usize>> {
        if from > data.len() {
            return None;
        }
        match self {
            Needle::Text(text) => {
                memmem::find(&data[from..], text).map(|at| from + at..from + at + text.len())
            }
            Needle::Regex(regex) => regex.find_at(data, from).map(|found| found.range()),
        }
    }

    /// How a miss of this anchor, called `what`, reads: the closest line of the file, after
    /// `skip` lines, for a text; a regex has none.
    fn near(&self, what: &str, source: &str, data: &[u8], skip: usize) -> String {
        match self {
            Needle::Text(_) => format!("; {}", closest_line(what, source, data, skip)),
            Needle::Regex(_) => String::new(),
        }
    }
}

/// From the start of the first match of `from` to the start of the first match of `until`
/// after it, or to the end of that match with `through`; the second anchor's text stays
/// unless `through`.
pub struct Span {
    pub from: Needle,
    pub from_source: String,
    pub until: Needle,
    pub until_source: String,
    pub through: bool,
    pub new: Vec<u8>,
    /// Any number of spans in a file (`--all`), in place of one.
    pub all: bool,
}

impl Span {
    /// The number of spans in `data` and the text with them replaced, or None when there is
    /// none. Spans do not overlap: the search for the next one starts where the last one ends.
    pub fn apply(&self, data: &[u8]) -> (usize, Option<Vec<u8>>) {
        let (mut text, mut last, mut at, mut count) = (Vec::new(), 0, 0, 0);
        while let Some(start) = self.from.find(data, at) {
            let Some(stop) = self.until.find(data, start.end) else { break };
            let end = if self.through { stop.end } else { stop.start };
            text.extend_from_slice(&data[last..start.start]);
            text.extend_from_slice(&self.new);
            last = end;
            count += 1;
            // An empty span must not search the same place again.
            at = if end > start.start { end } else { end + 1 };
        }
        if count == 0 {
            return (0, None);
        }
        text.extend_from_slice(&data[last..]);
        (count, Some(text))
    }

    /// Whether `data` holds a span, without building the edited text.
    pub fn found(&self, data: &[u8]) -> bool {
        self.from.find(data, 0).is_some_and(|start| self.until.find(data, start.end).is_some())
    }

    /// Why `data` holds no span: the anchor that is not found, with the closest line.
    pub fn explain(&self, data: &[u8]) -> String {
        let flag = if self.through { "--through" } else { "--until" };
        let quote = crate::replace::name;
        let Some(start) = self.from.find(data, 0) else {
            let near = self.from.near("--from anchor", &self.from_source, data, 0);
            return format!("--from {} not found{near}", quote(&self.from_source));
        };
        let line_of = |at: usize| data[..at].iter().filter(|&&byte| byte == b'\n').count() + 1;
        // The line where the --from match ends: the anchor is searched for after it.
        let line = line_of(start.end.saturating_sub(1).max(start.start));
        let until = quote(&self.until_source);
        let what = format!("{flag} anchor");
        // An anchor that is in the file, but ahead of where the span could end; the closest
        // line after the match is still given, as the real anchor below may hold a typo. The
        // last such anchor is named. When it sits on the line where the match ends, that line
        // is left out, or it would be the closest one.
        let (mut before, mut at) = (None, 0);
        while let Some(found) = self.until.find(data, at)
            && found.start < start.end
        {
            at = found.start + 1;
            before = Some(found);
        }
        if let Some(before) = before {
            let seen = line_of(before.start);
            let skip = if seen == line { line } else { line - 1 };
            let lines = data.iter().filter(|&&byte| byte == b'\n').count()
                + usize::from(!data.is_empty() && !data.ends_with(b"\n"));
            let near = match skip < lines {
                true => self.until.near(&what, &self.until_source, data, skip),
                false => String::new(),
            };
            return format!(
                "{flag} {until} is found only at line {seen}, before the end of the --from match \
                 (line {line}){near}"
            );
        }
        let near = self.until.near(&what, &self.until_source, data, line - 1);
        format!("{flag} {until} not found after --from at line {line}{near}")
    }
}
