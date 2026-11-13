//! What `kit issue show` and `kit pr show` print of a body and its comments: whole sections
//! picked by heading, under a byte limit that ends at a line, with a last line that says what
//! is left and how to print it, as `kit docs show` does.

use std::path::Path;

use percent_encoding::percent_decode_str;

use crate::Ctx;
use crate::docs::{LIMIT, anchor_at, size, titled};
use crate::markdown::Heading;
use crate::output::usage;
use crate::project::Project;
use crate::shell::word;

/// How many unshown headings the last line names, and gives a flag each in its command.
const NAMED: usize = 8;

/// The flags both commands share.
#[derive(clap::Args)]
pub struct Select {
    /// Print only the section under this heading, from its line to the next heading of the same
    /// or a higher level: '## Tasks', 'Tasks' or '#tasks'. Repeat it for several; on `pr show`
    /// it implies --body.
    #[arg(long, value_name = "HEADING")]
    pub section: Vec<String>,
    /// Stop the printed text (body, sections and comments) at N bytes, at a line end; 0 prints
    /// all. --json is never cut.
    #[arg(long, value_name = "N", default_value_t = LIMIT)]
    pub max_bytes: u64,
}

/// What to print of one body.
pub struct Input<'a> {
    /// The body without its trailing white space; None when the command does not print it.
    pub body: Option<&'a str>,
    pub headings: &'a [Heading],
    /// The sections picked, as indexes into `headings`; None for the whole body.
    pub picks: Option<&'a [usize]>,
    /// Each comment as it prints: its line, then its text.
    pub comments: &'a [String],
    pub select: &'a Select,
    /// The command that prints this call again, without --section and --max-bytes.
    pub command: &'a str,
    /// What the command needs to print the whole body, after the command (`--body`).
    pub whole: &'a str,
}

/// The sections `wanted` name, as indexes into `headings` in the order given, each once.
/// A heading the body lacks exits 2 with the body's headings. A heading several sections have
/// names the first.
pub fn pick(headings: &[Heading], wanted: &[String], who: &str) -> anyhow::Result<Vec<usize>> {
    let mut found: Vec<usize> = Vec::new();
    for raw in wanted {
        let at = find(headings, raw)?.ok_or_else(|| missing(headings, raw, who))?;
        if !found.contains(&at) {
            found.push(at);
        }
    }
    // A section inside another one picked prints as part of it.
    let inside = |inner: &Heading, outer: &Heading| {
        outer.start <= inner.start && inner.end <= outer.end && outer.start != inner.start
    };
    let kept: Vec<usize> = found
        .iter()
        .copied()
        .filter(|&at| !found.iter().any(|&other| inside(&headings[at], &headings[other])))
        .collect();
    Ok(kept)
}

/// The heading `raw` names, as `kit docs show` reads a heading (its own matching): `## Title`
/// at that level, `Title` at any, in any case, or `#anchor`.
fn find(headings: &[Heading], raw: &str) -> anyhow::Result<Option<usize>> {
    let text = raw.trim();
    let hashes = text.bytes().take_while(|&byte| byte == b'#').count();
    let marked = hashes >= 2 || (hashes == 1 && text[1..].starts_with([' ', '\t']));
    let (title, level) = match marked {
        true => (text[hashes..].trim(), Some(hashes)),
        false => (text, None),
    };
    if title.is_empty() {
        return Err(usage(format!("--section {raw:?}: no heading text")));
    }
    if !marked && let Some(anchor) = text.strip_prefix('#') {
        if anchor.is_empty() {
            return Err(usage(format!("--section {raw:?}: no anchor after the #")));
        }
        // The anchor as written (a slug may hold a %), else percent-decoded.
        let decoded = percent_decode_str(anchor).decode_utf8_lossy();
        return Ok(anchor_at(headings, anchor).or_else(|| anchor_at(headings, &decoded)));
    }
    Ok(headings.iter().position(titled(title, level)))
}

/// The usage error for a heading the body lacks.
fn missing(headings: &[Heading], raw: &str, who: &str) -> anyhow::Error {
    let mut text = format!("--section {raw:?}: {who} has no such heading");
    if headings.is_empty() {
        text.push_str(" (its body has no headings)");
    } else {
        text.push_str("; its headings:");
        for heading in headings {
            text.push_str(&format!("\n  {}  {}", name(heading), size(heading.end - heading.start)));
        }
    }
    usage(text)
}

/// The heading as its line reads.
fn name(heading: &Heading) -> String {
    format!("{} {}", "#".repeat(heading.level), heading.title)
}

/// The `--section` word that prints `heading` and no other: its line, or its anchor when an
/// earlier heading has the same title; None when neither names it alone.
fn spec(headings: &[Heading], heading: &Heading) -> Option<String> {
    let anchor = format!("#{}", heading.slug);
    [name(heading), anchor].into_iter().find(
        |word| matches!(find(headings, word), Ok(Some(at)) if headings[at].start == heading.start),
    )
}

/// The `--project` flag that keeps a rerun in the project this call read, when the current
/// directory's own project is another.
pub fn project_flag(ctx: &Ctx) -> Option<String> {
    let project = ctx.project.as_ref()?;
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let cwd = std::env::current_dir().ok()?;
    let here = Project::find(&cwd).map(|found| real(&found.root));
    (here != Some(real(&project.root)))
        .then(|| format!("--project {}", word(&project.root.to_string_lossy())))
}

/// One piece of the printed text: where it starts, how long it is and, for body text, the
/// bytes of the body it is.
struct Chunk {
    start: usize,
    len: usize,
    span: Option<(usize, usize)>,
}

/// The printed text, after the first line, and the note that ends it when it is a part.
pub struct Printed {
    pub text: String,
    pub note: Option<String>,
}

/// The text to print and the last line that says what it leaves out.
pub fn render(input: &Input) -> Printed {
    let mut text = String::new();
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut add = |piece: &str, span: Option<(usize, usize)>| {
        if !chunks.is_empty() {
            text.push('\n');
        }
        text.push('\n');
        chunks.push(Chunk { start: text.len(), len: piece.len(), span });
        text.push_str(piece);
    };
    if let Some(body) = input.body {
        match input.picks {
            Some(picks) => {
                for &at in picks {
                    let heading = &input.headings[at];
                    add(&body[heading.start..heading.end], Some((heading.start, heading.end)));
                }
            }
            None if !body.trim().is_empty() => add(body, Some((0, body.len()))),
            None => {}
        }
    }
    for comment in input.comments {
        add(comment, None);
    }
    let limit = input.select.max_bytes as usize;
    let cut = cut(&text, limit);
    let total = input.body.map_or(0, str::len);
    let cut_text = cut < text.len();

    // The bytes of the body that print.
    let shown: Vec<(usize, usize)> = chunks
        .iter()
        .filter_map(|chunk| {
            let (from, _) = chunk.span?;
            let kept = chunk.len.min(cut.saturating_sub(chunk.start));
            (kept > 0).then_some((from, from + kept))
        })
        .collect();
    let covers = |heading: &Heading| {
        shown.iter().any(|&(from, to)| from <= heading.start && heading.own_end <= to)
    };
    let touches = |heading: &Heading| {
        shown.iter().any(|&(from, to)| from < heading.end && heading.start < to)
    };
    // Whether the body has text in `from..to` that does not print: blank lines do not count.
    let body = input.body.unwrap_or_default();
    let unshown = |from: usize, to: usize| {
        let mut spans: Vec<(usize, usize)> = shown
            .iter()
            .filter(|&&(a, b)| a < to && from < b)
            .map(|&(a, b)| (a.max(from), b.min(to)))
            .collect();
        spans.sort_unstable();
        let blank = |a: usize, b: usize| body.get(a..b).is_some_and(|t| t.trim().is_empty());
        let mut at = from;
        for (a, b) in spans {
            if a > at && !blank(at, a) {
                return true;
            }
            at = at.max(b);
        }
        at < to && !blank(at, to)
    };
    // The headings whose own text is not all printed, without those inside another one listed
    // (its section holds them). When the limit cut a call that picked sections, only the ones
    // picked.
    let within = |heading: &Heading| match (cut_text, input.picks) {
        (true, Some(picks)) => picks.iter().any(|&at| {
            let pick = &input.headings[at];
            pick.start <= heading.start && heading.end <= pick.end
        }),
        _ => true,
    };
    let candidates: Vec<&Heading> = match input.body {
        Some(_) => {
            input.headings.iter().filter(|heading| within(heading) && !covers(heading)).collect()
        }
        None => Vec::new(),
    };
    let left: Vec<&Heading> = candidates
        .iter()
        .copied()
        .filter(|&heading| {
            !candidates.iter().any(|&outer| outer.start < heading.start && heading.end <= outer.end)
        })
        .collect();
    // Text outside every heading (before the first, or the whole body of one without headings)
    // that does not print. It is named only when no heading is left: while headings are, the
    // rest command names them. A cut call that picked sections leaves it out.
    let intro_end = input.headings.first().map_or(total, |heading| heading.start);
    let outside = input.body.is_some()
        && left.is_empty()
        && !(cut_text && input.picks.is_some())
        && unshown(0, intro_end);
    let hidden: Vec<&Chunk> =
        chunks.iter().filter(|c| c.span.is_none() && cut < c.start + c.len).collect();
    let shown_bytes: usize = shown.iter().map(|&(from, to)| to - from).sum();
    let part = unshown(0, total);
    if !cut_text && !part {
        return Printed { text, note: None };
    }

    let mut notes: Vec<String> = Vec::new();
    if !left.is_empty() || outside {
        let mut items: Vec<String> = Vec::new();
        if outside {
            let what = match input.headings.is_empty() {
                true => "the rest of the body",
                false => "the text before the first heading",
            };
            items.push(what.to_owned());
        }
        for heading in left.iter().take(NAMED) {
            let partly = if touches(heading) { ", partly shown" } else { "" };
            items.push(format!("{} {}{partly}", name(heading), size(heading.end - heading.start)));
        }
        if left.len() > NAMED {
            let rest: usize = left[NAMED..].iter().map(|heading| heading.end - heading.start).sum();
            items.push(format!("and {} more ({})", left.len() - NAMED, size(rest)));
        }
        notes.push(format!("not shown: {}", items.join(", ")));
    }
    if !hidden.is_empty() {
        let all = input.comments.len();
        notes.push(format!("{} of {all} comments not shown", hidden.len()));
    }

    // The rest command names the headings left, outermost first. A heading whose first line
    // printed is partly shown: when all its own text printed, its unshown subsections are named
    // instead; otherwise, or when it has none, it itself, with room to reach its end.
    let started =
        |heading: &Heading| shown.iter().any(|&(a, b)| a <= heading.start && heading.start < b);
    let inside =
        |inner: &Heading, outer: &Heading| outer.start < inner.start && inner.end <= outer.end;
    let mut named: Vec<(&Heading, bool)> = Vec::new();
    let mut todo: Vec<&Heading> = left.iter().rev().copied().collect();
    while let Some(heading) = todo.pop() {
        if !started(heading) {
            named.push((heading, false));
            continue;
        }
        if unshown(heading.start, heading.own_end) {
            named.push((heading, true));
            continue;
        }
        let inner: Vec<&Heading> = candidates
            .iter()
            .copied()
            .filter(|&c| inside(c, heading))
            .filter(|&c| !candidates.iter().any(|&d| inside(d, heading) && inside(c, d)))
            .collect();
        match inner.is_empty() {
            true => named.push((heading, true)),
            false => todo.extend(inner.into_iter().rev()),
        }
    }
    let nameable: Vec<(&Heading, bool, String)> = named
        .iter()
        .filter_map(|&(heading, more)| spec(input.headings, heading).map(|s| (heading, more, s)))
        .collect();
    if nameable.len() < named.len() {
        let k = named.len() - nameable.len();
        notes.push(format!("{k} without a name of their own, left out of the command"));
    }
    let take = nameable.len().min(NAMED);
    let mut parts = vec![input.command.to_owned()];
    let mut max = input.select.max_bytes;
    if take > 0 {
        let mut need = 1;
        for (heading, more, spec) in nameable.iter().take(take) {
            parts.push(format!("--section {}", word(spec)));
            need += heading.end - heading.start + 2;
            if *more && max != 0 {
                max = max.max(need as u64);
            }
        }
    } else {
        if input.body.is_some() {
            parts.push(input.whole.to_owned());
        }
        // Only text outside every heading is left: all of it. Otherwise the whole text.
        max = if outside { 0 } else { text.len() as u64 };
    }
    if max != LIMIT {
        parts.push(format!("--max-bytes {max}"));
    }
    let command = parts.into_iter().filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");

    let sections = if input.picks.is_some() { "sections only, " } else { "" };
    let head = match cut_text {
        true => {
            format!("{sections}cut at the {} limit, {} left", size(limit), size(text.len() - cut))
        }
        false => format!("{sections}{} of the {} body", size(shown_bytes), size(total)),
    };
    let notes = notes.into_iter().map(|note| format!("; {note}")).collect::<String>();
    let note = format!("[{head}{notes}: {command}]");
    text.truncate(cut);
    Printed { text, note: Some(note) }
}

/// Where the text stops under `limit`: at a line end, with a line of text at least.
fn cut(text: &str, limit: usize) -> usize {
    if limit == 0 || text.len() <= limit {
        return text.len();
    }
    let bytes = text.as_bytes();
    let first = bytes.iter().position(|&byte| byte != b'\n').unwrap_or(0);
    let least =
        bytes[first..].iter().position(|&byte| byte == b'\n').map_or(text.len(), |at| first + at);
    let fit = match bytes[limit] == b'\n' {
        true => Some(limit),
        false => bytes[..limit].iter().rposition(|&byte| byte == b'\n'),
    };
    fit.map_or(least, |at| at.max(least))
}

/// The `sections` of `--json`: each picked heading with its text.
pub fn json_sections(body: &str, headings: &[Heading], picks: &[usize]) -> serde_json::Value {
    picks
        .iter()
        .map(|&at| {
            let heading = &headings[at];
            serde_json::json!({
                "heading": heading.title,
                "level": heading.level,
                "text": &body[heading.start..heading.end],
            })
        })
        .collect()
}

/// Prints the first line, the text and the note.
pub fn print(first: &str, input: &Input) {
    let printed = render(input);
    println!("{first}");
    if !printed.text.is_empty() {
        println!("{}", printed.text);
    }
    if let Some(note) = printed.note {
        println!("{note}");
    }
}
