//! `kit docs find`: the sections that hold every word of a query, best first.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::Serialize;

use super::refs::{self, Library, Target};
use super::show::{self, Report};
use super::{Common, Doc, Docs, size};
use crate::Ctx;
use crate::markdown;
use crate::output::{cut, print_json, usage};
use crate::project::absolute;

#[derive(clap::Args)]
pub struct FindArgs {
    /// Words a section must all hold, in any case, each at the start of a word, so `migrat`
    /// finds "migrations"; `a|b` in a word gives alternatives.
    #[arg(required = true, value_name = "QUERY")]
    query: Vec<String>,
    /// Also print the text of the first N results [default: 1].
    #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "1",
        value_parser = clap::value_parser!(u64).range(1..))]
    show: Option<u64>,
    /// How many results to list.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Search this Markdown file or folder instead of the docs; repeatable.
    #[arg(long = "in", value_name = "PATH")]
    within: Vec<String>,
    #[command(flatten)]
    common: Common,
}

/// A part of a file a result can be: a section, the text before the first heading, or a
/// paragraph of a section too large to print.
#[derive(Clone)]
pub(super) struct Unit {
    doc: usize,
    heading: Option<usize>,
    from: usize,
    to: usize,
    first: usize,
    last: usize,
}

/// A unit that holds every word, with what ranks it.
pub(super) struct Hit {
    pub(super) unit: Unit,
    /// Words in its own heading, and in the headings it sits under, its own included.
    own: usize,
    chain: usize,
    /// Whether it links to a section that holds a result four times its size, as a summary that
    /// points to the full text does.
    points: bool,
    /// Matches per square root of its KB, in halves of powers of two, so close weights tie.
    weight: i64,
}

/// Ranked results of searching a set of docs for a query, shared by `find` and `show --search`.
pub(super) struct Search {
    pub(super) words: Vec<(String, Regex)>,
    pub(super) hits: Vec<Hit>,
    pub(super) closest: Vec<String>,
    pub(super) missing: Vec<String>,
}

#[derive(Serialize)]
struct Found {
    #[serde(rename = "ref")]
    reference: String,
    path: String,
    from: usize,
    to: usize,
    bytes: usize,
    /// The titles of the headings above it, outermost first.
    headings: Vec<String>,
    lines: Vec<Line>,
}

#[derive(Serialize)]
struct Line {
    line: usize,
    text: String,
}

#[derive(Serialize)]
struct FindReport {
    results: Vec<Found>,
    matched: usize,
    files: usize,
    more: usize,
    /// Headings close to the query's words, when nothing matched.
    closest: Vec<String>,
    /// The words no file holds.
    missing: Vec<String>,
    shown: Option<Report>,
}

pub(super) fn search(
    docs: &Docs,
    library: &Library,
    files: &[usize],
    query: &[String],
) -> Result<Search> {
    let words: Vec<(String, Regex)> = query
        .iter()
        .flat_map(|part| part.split_whitespace())
        .map(|word| Ok((word.to_owned(), pattern(word)?)))
        .collect::<Result<_>>()?;
    if words.is_empty() {
        return Err(usage("QUERY: no words"));
    }
    let limit = docs.limit as usize;
    let regexes: Vec<&Regex> = words.iter().map(|(_, regex)| regex).collect();
    let mut hits: Vec<Hit> = Vec::new();
    for &file in files {
        let doc = &library.docs[file];
        let matching: Vec<Unit> =
            units(doc, file).into_iter().filter(|unit| holds(doc, unit, &regexes, true)).collect();
        // The innermost: a unit with a matching one inside it gives way to it.
        let inner = matching.iter().filter(|unit| {
            !matching.iter().any(|other| {
                (other.from, other.to) != (unit.from, unit.to)
                    && unit.from <= other.from
                    && other.to <= unit.to
            })
        });
        for unit in inner {
            for unit in paragraphs(doc, unit, &regexes, limit) {
                hits.push(rank(doc, unit, &regexes));
            }
        }
    }
    let points: Vec<bool> = hits.iter().map(|hit| points(library, hit, &hits)).collect();
    for (hit, points) in hits.iter_mut().zip(points) {
        hit.points = points;
    }
    hits.sort_by(|a, b| {
        let key = |hit: &Hit| {
            let bytes = hit.unit.to - hit.unit.from;
            (Reverse(hit.own), Reverse(hit.chain), hit.points, Reverse(hit.weight), bytes)
        };
        (key(a), a.unit.doc, a.unit.from).cmp(&(key(b), b.unit.doc, b.unit.from))
    });
    let (closest, missing) = match hits.len() {
        0 => near(library, files, &words),
        _ => (Vec::new(), Vec::new()),
    };
    Ok(Search { words, hits, closest, missing })
}

pub(super) fn no_match_line(
    words: &[(String, Regex)],
    missing: &[String],
    closest: &[String],
) -> String {
    let query: Vec<&str> = words.iter().map(|(word, _)| word.as_str()).collect();
    let mut line = format!("no section holds all of: {}", query.join(" "));
    if !missing.is_empty() {
        line.push_str(&format!("; no file holds: {}", missing.join(" ")));
    }
    if !closest.is_empty() {
        line.push_str(&format!("; closest headings: {}", closest.join(", ")));
    }
    line
}

pub fn run(ctx: &Ctx, args: FindArgs) -> Result<()> {
    let docs = Docs::new(ctx, &args.common)?;
    let mut library = Library::default();
    let files = match args.within.is_empty() {
        true => library.everything(&docs)?,
        false => {
            let mut files = Vec::new();
            for path in &args.within {
                for loc in docs.named(path)? {
                    let index = library.load(&docs, &loc)?;
                    if !files.contains(&index) {
                        files.push(index);
                    }
                }
            }
            files
        }
    };
    let Search { words, hits, closest, missing } = search(&docs, &library, &files, &args.query)?;
    let regexes: Vec<&Regex> = words.iter().map(|(_, regex)| regex).collect();
    let matched = hits.len();
    let in_files = hits.iter().map(|hit| hit.unit.doc).collect::<HashSet<_>>().len();
    let shown_count = (args.limit as usize).min(matched);
    let results: Vec<Found> =
        hits.iter().take(shown_count).map(|hit| found(&library, &hit.unit, &regexes)).collect();
    let targets: Vec<Target> =
        hits.iter().take(args.show.unwrap_or(0) as usize).map(|hit| target(&hit.unit)).collect();
    if !ctx.json {
        for result in &results {
            let above = match result.headings.is_empty() {
                true => String::new(),
                false => format!("  {}", result.headings.join(" > ")),
            };
            println!("{}  {}{above}", result.reference, size(result.bytes));
            for line in &result.lines {
                println!("  {}: {}", line.line, line.text);
            }
        }
        if matched == 0 {
            println!("{}", no_match_line(&words, &missing, &closest));
        } else {
            let plural = |n: usize, one: &str, many: &str| match n {
                1 => format!("{n} {one}"),
                _ => format!("{n} {many}"),
            };
            let more = matched - shown_count;
            let mut line = format!(
                "{} in {}",
                plural(matched, "match", "matches"),
                plural(in_files, "file", "files")
            );
            if more > 0 {
                line.push_str(&format!(", {more} more past --limit {}", args.limit));
            }
            println!("{line}");
        }
    }
    let shown = match targets.is_empty() {
        true => None,
        false => Some(show::emit(&docs, &library, &targets, false, !ctx.json)?),
    };
    if ctx.json {
        let more = matched - shown_count;
        let report =
            FindReport { results, matched, files: in_files, more, closest, missing, shown };
        return print_json(&report);
    }
    Ok(())
}

/// The regex of one query word: its alternatives, each at the start of a word, in any case.
fn pattern(word: &str) -> Result<Regex> {
    let alternatives: Vec<String> =
        word.split('|').filter(|alt| !alt.is_empty()).map(regex::escape).collect();
    if alternatives.is_empty() {
        return Err(usage(format!("QUERY: '{word}' has no text")));
    }
    let source = format!(r"(?i)(?:^|[^\p{{L}}\p{{M}}\p{{N}}_])(?:{})", alternatives.join("|"));
    Regex::new(&source).map_err(|error| usage(format!("QUERY: {error}")))
}

/// The sections of a file, and the text before its first heading or the whole file when it
/// has none.
fn units(doc: &Doc, index: usize) -> Vec<Unit> {
    let mut units: Vec<Unit> = doc
        .headings
        .iter()
        .enumerate()
        .map(|(at, heading)| Unit {
            doc: index,
            heading: Some(at),
            from: heading.start,
            to: heading.end,
            first: heading.line,
            last: heading.last,
        })
        .collect();
    let before = doc.headings.first().map_or(doc.text.len(), |first| first.start);
    let to = doc.text[..before].trim_end().len();
    if to > 0 {
        let last = doc.text[..to].matches('\n').count() + 1;
        units.push(Unit { doc: index, heading: None, from: 0, to, first: 1, last });
    }
    units
}

/// Whether every word is in the unit's text or, with `above` and a word in the unit's own
/// heading, in a heading it sits under: "Rollback" under "Deploy and resume" holds `deploy`.
fn holds(doc: &Doc, unit: &Unit, regexes: &[&Regex], above: bool) -> bool {
    let text = &doc.text[unit.from..unit.to];
    let own = unit.heading.map(|at| doc.headings[at].title.as_str());
    let titled = own.is_some_and(|own| regexes.iter().any(|regex| regex.is_match(own)));
    let titles: Vec<&str> = match above && titled {
        true => {
            refs::chain(doc, unit.first).iter().map(|&at| doc.headings[at].title.as_str()).collect()
        }
        false => Vec::new(),
    };
    regexes
        .iter()
        .all(|regex| regex.is_match(text) || titles.iter().any(|title| regex.is_match(title)))
}

/// The unit itself, or, when its own text is too large to print, the paragraphs of it that
/// hold every word; the unit when none does.
fn paragraphs(doc: &Doc, unit: &Unit, regexes: &[&Regex], limit: usize) -> Vec<Unit> {
    let own_end = unit.heading.map_or(unit.to, |at| doc.headings[at].own_end);
    if own_end - unit.from <= limit {
        return vec![unit.clone()];
    }
    let mut found = Vec::new();
    let mut start: Option<(usize, usize)> = None;
    let mut offset = unit.from;
    let mut line = unit.first;
    let close = |from: usize, first: usize, to: usize, last: usize, found: &mut Vec<Unit>| {
        let piece = Unit { doc: unit.doc, heading: None, from, to, first, last };
        if holds(doc, &piece, regexes, true) {
            found.push(piece);
        }
    };
    for text in doc.text[unit.from..own_end].split_inclusive('\n') {
        let blank = text.trim().is_empty();
        match (start, blank) {
            (None, false) => start = Some((offset, line)),
            (Some((from, first)), true) => {
                close(from, first, offset - 1, line - 1, &mut found);
                start = None;
            }
            _ => {}
        }
        offset += text.len();
        line += 1;
    }
    if let Some((from, first)) = start {
        // The section's own text ends without its last line's trailing spaces; the paragraph,
        // a line range, keeps them.
        let to = doc.text[own_end..].find('\n').map_or(doc.text.len(), |at| own_end + at);
        close(from, first, to, line - 1, &mut found);
    }
    match found.is_empty() {
        true => vec![unit.clone()],
        false => found,
    }
}

/// How well a unit answers the query: words in its heading, in the headings above it, and how
/// densely its text holds them.
fn rank(doc: &Doc, unit: Unit, regexes: &[&Regex]) -> Hit {
    let chain = refs::chain(doc, unit.first);
    let title = |at: usize| doc.headings[at].title.as_str();
    let in_title = |title: &str| regexes.iter().filter(|regex| regex.is_match(title)).count();
    let own = match unit.heading {
        Some(at) => in_title(title(at)),
        None => 0,
    };
    let titles: Vec<&str> = chain.iter().map(|&at| title(at)).collect();
    let chain = regexes.iter().filter(|regex| titles.iter().any(|t| regex.is_match(t))).count();
    let text = &doc.text[unit.from..unit.to];
    let count: usize = regexes.iter().map(|regex| regex.find_iter(text).count()).sum();
    let weight = count.max(1) as f64 / (text.len().max(512) as f64 / 1024.0).sqrt();
    let weight = (weight.log2() * 2.0).floor() as i64;
    Hit { unit, own, chain, points: false, weight }
}

/// Whether `hit` links to a file, or a section of one, in the library that holds another of
/// `hits` at least four times its size, as a summary that points to the full text does. Links
/// are the parser's, so reference-style ones count and link-shaped code does not.
fn points(library: &Library, hit: &Hit, hits: &[Hit]) -> bool {
    let doc = &library.docs[hit.unit.doc];
    let dir = Path::new(&doc.path).parent().unwrap_or(Path::new(""));
    let links = markdown::links(&doc.text);
    let inside_hit = links.iter().filter(|(at, _)| (hit.unit.from..hit.unit.to).contains(at));
    for (_, target) in inside_hit {
        let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
        let path = percent_decode_str(path).decode_utf8_lossy();
        let path = match path.is_empty() {
            true => doc.path.clone(),
            false => absolute(&dir.join(path.as_ref())).to_string_lossy().into_owned(),
        };
        let Some(file) = library.docs.iter().position(|other| other.path == path) else {
            continue;
        };
        let target_doc = &library.docs[file];
        let anchor = percent_decode_str(anchor).decode_utf8_lossy();
        // The lines of the linked section, found as `show` finds it, or of the whole file.
        let lines = match anchor.is_empty() {
            true => 1..=target_doc.lines().max(1),
            false => match refs::anchored(target_doc, &anchor) {
                Some(section) => section.line..=section.last,
                None => continue,
            },
        };
        let larger = |other: &Hit| {
            other.unit.doc == file
                && lines.contains(&other.unit.first)
                && lines.contains(&other.unit.last)
                && other.unit.to - other.unit.from >= 4 * (hit.unit.to - hit.unit.from)
        };
        if hits.iter().any(larger) {
            return true;
        }
    }
    false
}

/// A unit as a result: its ref, the headings above it and its best lines.
fn found(library: &Library, unit: &Unit, regexes: &[&Regex]) -> Found {
    let doc = &library.docs[unit.doc];
    let mut chain = refs::chain(doc, unit.first);
    if unit.heading.is_some() {
        chain.pop();
    }
    let text = &doc.text[unit.from..unit.to];
    // Lines that hold the most words, the heading's own line aside, first ones first.
    let mut lines: Vec<(usize, usize, &str)> = text
        .lines()
        .enumerate()
        .skip(usize::from(unit.heading.is_some()))
        .map(|(at, line)| {
            let words = regexes.iter().filter(|regex| regex.is_match(line)).count();
            (words, unit.first + at, line)
        })
        .filter(|(words, _, _)| *words > 0)
        .collect();
    lines.sort_by_key(|&(words, number, _)| (std::cmp::Reverse(words), number));
    lines.truncate(2);
    lines.sort_by_key(|&(_, number, _)| number);
    Found {
        reference: reference(doc, unit),
        path: doc.path.clone(),
        from: unit.first,
        to: unit.last,
        bytes: unit.to - unit.from,
        headings: chain.iter().map(|&at| doc.headings[at].title.clone()).collect(),
        lines: lines
            .into_iter()
            .map(|(_, line, text)| Line { line, text: around(text.trim(), regexes) })
            .collect(),
    }
}

/// The ref that prints a unit with `kit docs show`.
fn reference(doc: &Doc, unit: &Unit) -> String {
    match unit.heading {
        Some(at) => doc.reference(&doc.headings[at]),
        None => format!("{}:{}-{}", doc.path, unit.first, unit.last),
    }
}

pub(super) fn target(unit: &Unit) -> Target {
    match unit.heading {
        Some(at) => Target::Section(unit.doc, at),
        None => Target::Lines(unit.doc, unit.first, unit.last),
    }
}

/// A long line cut to about 160 characters around its first match.
fn around(line: &str, regexes: &[&Regex]) -> String {
    const WIDTH: usize = 160;
    if line.chars().count() <= WIDTH {
        return line.to_owned();
    }
    let at = regexes.iter().filter_map(|regex| regex.find(line)).map(|m| m.start()).min();
    let start_char = line[..at.unwrap_or(0)].chars().count().saturating_sub(WIDTH / 3);
    let rest: String = line.chars().skip(start_char).collect();
    // The ellipses count toward the width.
    match start_char {
        0 => cut(&rest, WIDTH - 1),
        _ => format!("…{}", cut(&rest, WIDTH - 2)),
    }
}

/// When nothing matched: the three headings closest to the query's words, as refs, and the
/// words no file holds at all.
fn near(
    library: &Library,
    files: &[usize],
    words: &[(String, Regex)],
) -> (Vec<String>, Vec<String>) {
    let missing: Vec<String> = words
        .iter()
        .filter(|(_, regex)| files.iter().all(|&file| !regex.is_match(&library.docs[file].text)))
        .map(|(word, _)| word.clone())
        .collect();
    let mut scored: Vec<(usize, String)> = Vec::new();
    for &file in files {
        let doc = &library.docs[file];
        for heading in &doc.headings {
            let title = heading.title.to_lowercase();
            let title_words: Vec<&str> =
                title.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
            let score: usize = words
                .iter()
                .map(|(word, _)| {
                    let word = word.to_lowercase();
                    let best = word.split('|').flat_map(|alt| {
                        title_words.iter().map(move |own| {
                            let own: String = own.chars().take(alt.chars().count()).collect();
                            super::distance(alt, &own)
                        })
                    });
                    best.min().unwrap_or(64)
                })
                .fold(0, usize::saturating_add);
            scored.push((score, doc.reference(heading)));
        }
    }
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    (scored.into_iter().take(3).map(|(_, reference)| reference).collect(), missing)
}
