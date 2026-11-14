//! `kit code show`: prints the line ranges REFs name, numbered, under one limit.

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
struct Range {
    file: usize,
    from: usize,
    to: usize,
}

#[derive(Serialize)]
struct Shown {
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
    cut: bool,
}

#[derive(Serialize)]
struct Report {
    ranges: Vec<Shown>,
    /// The command that prints what the limit left out.
    rest: Option<String>,
    left_bytes: usize,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let places = Places::new(ctx)?;
    let mut sources: Vec<Source> = Vec::new();
    let mut ranges: Vec<Range> = Vec::new();
    for raw in &args.refs {
        let (head, span) = match SPAN.captures(raw) {
            Some(found) => {
                let number = |at: usize| found.get(at).and_then(|n| n.as_str().parse().ok());
                (found.get(1).map_or("", |m| m.as_str()), Some((number(2), number(3))))
            }
            None => (raw.as_str(), None),
        };
        let source = places.source(head, args.at.as_deref(), raw)?;
        let file = match sources.iter().position(|known| known.key == source.key) {
            Some(file) => file,
            None => {
                sources.push(source);
                sources.len() - 1
            }
        };
        let lines = sources[file].text.lines().count();
        let (from, to) = match span {
            None => (1, lines),
            Some((Some(line), None)) if (1..=lines).contains(&line) => {
                (line.saturating_sub(args.context).max(1), (line + args.context).min(lines))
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
    let report = emit(&sources, &ranges, args.max_bytes as usize, !ctx.json);
    if ctx.json {
        return print_json(&report);
    }
    Ok(())
}

/// The ranges by file, in the order the files came, each file's in order, overlapping and
/// adjacent ones joined.
fn merged(mut ranges: Vec<Range>) -> Vec<Range> {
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

/// Prints the ranges under `limit` bytes, unless not `print`, and returns them as `--json`
/// gives them. The first range prints at least its first line, cut to the limit, so the rest
/// moves on; a range that starts no line within the limit goes to the rest whole.
fn emit(sources: &[Source], ranges: &[Range], limit: usize, print: bool) -> Report {
    let mut shown = Vec::new();
    let mut printed = 0;
    let mut rest: Vec<String> = Vec::new();
    let mut left = 0;
    for range in ranges {
        let source = &sources[range.file];
        let lines: Vec<&str> = source.text.lines().collect();
        if lines.is_empty() {
            if rest.is_empty() {
                let header = format!("{}  empty", source.name());
                printed += header.len() + 1;
                if print {
                    println!("{header}");
                }
            }
            continue;
        }
        let all = &lines[range.from - 1..range.to];
        let width = range.to.to_string().len();
        let number = |at: usize, line: &str| format!("  {:>width$}  {line}", range.from + at);
        // The header is `[REV:]PATH:FROM-TO`, of what follows; its length differs by a few
        // digits from the one the cut gives.
        let header =
            |to: usize| format!("{}  of {} lines", source.reference(range.from, to), lines.len());
        let mut room = limit.saturating_sub(printed + header(range.to).len() + 1);
        let mut body: Vec<String> = Vec::new();
        if rest.is_empty() {
            for (at, line) in all.iter().enumerate() {
                let line = number(at, line);
                if line.len() < room {
                    room -= line.len() + 1;
                    body.push(line);
                } else if printed == 0 && body.is_empty() {
                    // A line over the whole limit, as in minified code: its head.
                    let mut end = room.min(line.len());
                    while !line.is_char_boundary(end) {
                        end -= 1;
                    }
                    body.push(line[..end].to_owned());
                    break;
                } else {
                    break;
                }
            }
        }
        if body.len() < all.len() {
            let next = range.from + body.len();
            left += all[body.len()..].iter().map(|line| line.len() + 1).sum::<usize>();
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
        let text = all[..body.len()].join("\n");
        shown.push(Shown {
            reference: source.reference(range.from, last),
            path: source.path.clone(),
            rev: source.rev.as_ref().map(|(rev, _)| rev.clone()),
            commit: source.rev.as_ref().map(|(_, sha)| sha.clone()),
            from: range.from,
            to: last,
            lines: lines.len(),
            text,
            cut: last < range.to,
        });
    }
    let rest = (!rest.is_empty()).then(|| {
        let mut words = vec!["kit code show".to_owned()];
        words.extend(rest);
        if limit as u64 != LIMIT {
            words.push(format!("--max-bytes {limit}"));
        }
        words.join(" ")
    });
    if print && let Some(rest) = &rest {
        println!("[cut at the {} limit, {} left: {rest}]", size(limit), size(left));
    }
    Report { ranges: shown, rest, left_bytes: left }
}
