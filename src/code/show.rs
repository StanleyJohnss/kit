//! `kit code show`: prints the line ranges REFs name, numbered, under one limit.

use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde::Serialize;

use super::{Places, Source};
use crate::Ctx;
use crate::docs::{LIMIT, quote, size};
use crate::output::{print_json, usage};

#[derive(clap::Args)]
pub struct Args {
    /// What to print: PATH:FROM-TO, PATH:LINE (the lines around it) or PATH, each also as
    /// REV:PATH:FROM-TO; PATH may be absolute, into another checkout.
    #[arg(required = true, value_name = "REF")]
    refs: Vec<String>,
    /// Read every REF without a REV of its own at this commit, such as origin/main.
    #[arg(long, value_name = "REV")]
    at: Option<String>,
    /// The lines PATH:LINE prints before and after LINE.
    #[arg(long, value_name = "N", default_value_t = CONTEXT)]
    context: usize,
    /// Stop the output at N bytes and name the command that prints the rest.
    #[arg(long, value_name = "N", default_value_t = LIMIT,
        value_parser = clap::value_parser!(u64).range(1..))]
    max_bytes: u64,
}

/// The lines PATH:LINE prints on each side of LINE: about a function's worth, a little over
/// the median of the `grep -A` agents use.
const CONTEXT: usize = 20;

/// `:LINE`, `:FROM-TO` or `:FROM,TO` at a REF's end, also with `rg -n`'s `:text` after it.
static SPAN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?):(\d+)(?:[-,](\d+))?(?::.*)?$").expect("valid regex"));

/// A range to print: the file's index and its first and last line.
#[derive(Clone, Copy)]
pub(super) struct Range {
    pub file: usize,
    pub from: usize,
    pub to: usize,
}

#[derive(Serialize)]
pub(super) struct Shown {
    #[serde(rename = "ref")]
    reference: String,
    path: String,
    rev: Option<String>,
    commit: Option<String>,
    from: usize,
    to: usize,
    /// The lines the file has.
    lines: usize,
    text: String,
    /// Whether the limit cut the range.
    pub cut: bool,
}

#[derive(Serialize)]
pub(super) struct Report {
    pub ranges: Vec<Shown>,
    /// The command that prints what the limit left out.
    pub rest: Option<String>,
    pub left_bytes: usize,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let mut places = Places::new(ctx)?;
    let mut spots = Vec::new();
    let mut spans = Vec::new();
    for raw in &args.refs {
        let (head, span) = match SPAN.captures(raw) {
            Some(found) => {
                let number = |at: usize| found.get(at).and_then(|n| n.as_str().parse().ok());
                (found.get(1).map_or("", |m| m.as_str()), Some((number(2), number(3))))
            }
            None => (raw.as_str(), None),
        };
        spots.push((places.locate(head, args.at.as_deref(), raw)?, raw.as_str()));
        spans.push(span);
    }
    let (sources, files) = places.read(&spots)?;
    let mut ranges: Vec<Range> = Vec::new();
    for ((raw, span), file) in args.refs.iter().zip(spans).zip(files) {
        let lines = sources[file].lines.len();
        let (from, to) = match span {
            None => (1, lines),
            Some((Some(line), None)) if (1..=lines).contains(&line) => {
                let to = line.saturating_add(args.context).min(lines);
                (line.saturating_sub(args.context).max(1), to)
            }
            Some((Some(from), Some(to))) if from >= 1 && from <= to && from <= lines => {
                (from, to.min(lines))
            }
            Some(_) => {
                return Err(usage(format!("{raw}: no such lines, the file has {lines}")));
            }
        };
        ranges.push(Range { file, from, to });
    }
    let ranges = merged(ranges);
    let limit = args.max_bytes as usize;
    let report = emit(&sources, &ranges, limit, &HashSet::new(), !ctx.json);
    if ctx.json {
        return print_json(&report);
    }
    if let Some(rest) = &report.rest {
        println!("[cut at the {} limit, {} left: {rest}]", size(limit), size(report.left_bytes));
    }
    Ok(())
}

/// The ranges by file, in the order the files came, each file's in order, overlapping and
/// adjacent ones joined.
pub(super) fn merged(mut ranges: Vec<Range>) -> Vec<Range> {
    ranges.sort_by_key(|range| (range.file, range.from));
    let mut joined: Vec<Range> = Vec::new();
    for range in ranges {
        match joined.last_mut() {
            Some(last) if last.file == range.file && range.from <= last.to + 1 => {
                last.to = last.to.max(range.to);
            }
            _ => joined.push(range),
        }
    }
    joined
}

/// Prints the ranges under `limit` bytes, unless not `print`, with a `>` before the lines
/// `marks` holds by file and line, and returns them as `--json` gives them, with the command
/// for the rest. The first range prints at least the head of its first line, cut to the limit,
/// and the rest names that line again with a `--max-bytes` it fits in; a range that starts no
/// line within the limit goes to the rest whole.
pub(super) fn emit(
    sources: &[Source],
    ranges: &[Range],
    limit: usize,
    marks: &HashSet<(usize, usize)>,
    print: bool,
) -> Report {
    let mut shown = Vec::new();
    let mut printed = 0;
    let mut rest: Vec<String> = Vec::new();
    let mut left = 0;
    // The limit of the rest command: more than this one when a line is longer.
    let mut needed = limit;
    let entry = |source: &Source, from: usize, to: usize, text: String, cut: bool| Shown {
        reference: if to == 0 { source.name() } else { source.reference(from, to) },
        path: source.path.clone(),
        rev: source.rev.as_ref().map(|(rev, _)| rev.clone()),
        commit: source.rev.as_ref().map(|(_, sha)| sha.clone()),
        from,
        to,
        lines: source.lines.len(),
        text,
        cut,
    };
    for range in ranges {
        let source = &sources[range.file];
        let lines = &source.lines;
        if lines.is_empty() {
            let header = format!("{}  empty", source.name());
            if rest.is_empty() && (printed == 0 || printed + header.len() < limit) {
                printed += header.len() + 1;
                if print {
                    println!("{header}");
                }
                shown.push(entry(source, 0, 0, String::new(), false));
            } else {
                rest.push(quote(&source.name()));
            }
            continue;
        }
        let all = &lines[range.from - 1..range.to];
        let width = range.to.to_string().len();
        let number = |at: usize, line: &str| {
            let mark = if marks.contains(&(range.file, range.from + at)) { '>' } else { ' ' };
            format!("{mark} {:>width$}  {line}", range.from + at)
        };
        // The header is `[REV:]PATH:FROM-TO`, of what follows; its length differs by a few
        // digits from the one the cut gives.
        let header =
            |to: usize| format!("{}  of {} lines", source.reference(range.from, to), lines.len());
        let mut room = limit.saturating_sub(printed + header(range.to).len() + 1);
        let mut body: Vec<String> = Vec::new();
        // The head of a line cut inside, when the first line is over the whole limit.
        let mut head = None;
        if rest.is_empty() {
            for (at, line) in all.iter().enumerate() {
                let numbered = number(at, line);
                if numbered.len() < room {
                    room -= numbered.len() + 1;
                    body.push(numbered);
                    continue;
                }
                if printed == 0 && body.is_empty() {
                    // As in minified code: its head now, the whole line in the rest.
                    let mut end = room.min(numbered.len());
                    while !numbered.is_char_boundary(end) {
                        end -= 1;
                    }
                    // The number before the text is ASCII, so the cut falls on a boundary
                    // of the text too.
                    let margin = numbered.len() - line.len();
                    head = Some(line[..end.saturating_sub(margin)].to_owned());
                    body.push(numbered[..end].to_owned());
                    needed = needed.max(header(range.to).len() + numbered.len() + 2);
                }
                break;
            }
        }
        let whole = body.len() - usize::from(head.is_some());
        if whole < all.len() {
            let next = range.from + whole;
            left += all[whole..].iter().map(|line| line.len() + 1).sum::<usize>();
            left -= head.as_ref().map_or(0, String::len);
            rest.push(quote(&source.reference(next, range.to)));
        }
        if body.is_empty() {
            continue;
        }
        let last = range.from + body.len() - 1;
        let header = header(last);
        printed += header.len() + 1 + body.iter().map(|line| line.len() + 1).sum::<usize>();
        if print {
            println!("{header}");
            for line in &body {
                println!("{line}");
            }
        }
        let cut = last < range.to || head.is_some();
        let text = head.unwrap_or_else(|| all[..whole].join("\n"));
        shown.push(entry(source, range.from, last, text, cut));
    }
    let rest = (!rest.is_empty()).then(|| {
        let mut words = vec!["kit code show".to_owned()];
        words.extend(rest);
        if needed as u64 != LIMIT {
            words.push(format!("--max-bytes {needed}"));
        }
        words.join(" ")
    });
    Report { ranges: shown, rest, left_bytes: left }
}
