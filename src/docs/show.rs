//! `kit docs show`: prints the sections, lines or files REFs name, under one limit.

use anyhow::Result;
use serde::Serialize;

use super::refs::{self, Library, Target};
use super::{Common, Doc, Docs, LIMIT, size};
use crate::Ctx;
use crate::output::print_json;

#[derive(clap::Args)]
pub struct ShowArgs {
    /// What to print: PATH#ANCHOR or a link, #ANCHOR, a heading such as '## Verification',
    /// PATH:LINE, PATH:FROM-TO or PATH.
    #[arg(required = true, value_name = "REF")]
    refs: Vec<String>,
    /// Print each section's own text, up to its first subheading.
    #[arg(long)]
    no_sub: bool,
    #[command(flatten)]
    common: Common,
}

/// One part to print: a span of a file's text, or a file's map when the file is over the
/// limit.
struct Piece {
    doc: usize,
    /// The ref that prints it again.
    reference: String,
    /// The bytes and lines it prints, whole lines.
    from: usize,
    to: usize,
    first: usize,
    last: usize,
    header: String,
    map: bool,
}

#[derive(Serialize)]
struct Shown {
    #[serde(rename = "ref")]
    reference: String,
    path: String,
    from: usize,
    to: usize,
    bytes: usize,
    /// The titles of the headings the text sits under, outermost first.
    headings: Vec<String>,
    subsections: Vec<Sub>,
    text: String,
    /// Whether the limit cut the text.
    cut: bool,
    /// Whether the text is the file's map, the file being over the limit.
    map: bool,
}

#[derive(Serialize)]
struct Sub {
    #[serde(rename = "ref")]
    reference: String,
    bytes: usize,
}

#[derive(Serialize)]
pub struct Report {
    sections: Vec<Shown>,
    /// The command that prints what the limit left out, and its size.
    rest: Option<String>,
    left_bytes: usize,
}

pub fn run(ctx: &Ctx, args: ShowArgs) -> Result<()> {
    let docs = Docs::new(ctx, &args.common)?;
    let mut library = Library::default();
    let mut targets: Vec<Target> = Vec::new();
    for raw in &args.refs {
        let target = refs::resolve(&docs, &mut library, raw)?;
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    let report = emit(&docs, &library, &targets, args.no_sub, !ctx.json)?;
    if ctx.json {
        return print_json(&report);
    }
    Ok(())
}

/// Prints the texts `targets` name under the limit, unless `quiet`, and returns them as
/// `--json` gives them.
pub fn emit(
    docs: &Docs,
    library: &Library,
    targets: &[Target],
    no_sub: bool,
    print: bool,
) -> Result<Report> {
    let limit = docs.limit as usize;
    let mut pieces: Vec<Piece> =
        targets.iter().map(|&target| piece(library, target, no_sub, limit)).collect();
    // A section and one of its subsections, or lines inside it, print as the section; two
    // pieces of the same span, as the first.
    let within = |inner: &Piece, outer: &Piece| {
        !inner.map
            && !outer.map
            && inner.doc == outer.doc
            && outer.from <= inner.from
            && inner.to <= outer.to
    };
    let kept: Vec<bool> = (0..pieces.len())
        .map(|at| {
            let piece = &pieces[at];
            !pieces.iter().enumerate().any(|(other, outer)| {
                other != at
                    && within(piece, outer)
                    && ((outer.from, outer.to) != (piece.from, piece.to) || other < at)
            })
        })
        .collect();
    let mut keep = kept.into_iter();
    pieces.retain(|_| keep.next().unwrap_or(true));

    let mut shown: Vec<Shown> = Vec::new();
    let mut printed = 0;
    let mut rest: Vec<String> = Vec::new();
    let mut left = 0;
    for (index, piece) in pieces.iter().enumerate() {
        let doc = &library.docs[piece.doc];
        let room = limit.saturating_sub(printed + piece.header.len());
        let map = piece.map.then(|| map(doc, room, limit));
        let text = map.as_deref().unwrap_or(&doc.text[piece.from..piece.to]);
        if !rest.is_empty() || (printed > 0 && printed + piece.header.len() + 1 > limit) {
            rest.push(docs.stable(&piece.reference));
            left += text.len();
            continue;
        }
        printed += piece.header.len() + 1;
        // The whole lines that fit what the limit leaves, the first one at least, so the rest
        // moves on; `taken` counts the line break after the last of them. A map is never cut.
        let room = limit.saturating_sub(printed);
        let taken = match piece.map || text.len() < room {
            true => text.len(),
            false => {
                let fit = text.as_bytes()[..room].iter().rposition(|&byte| byte == b'\n');
                match fit.map(|at| at + 1) {
                    Some(taken) => taken,
                    None if index == 0 => text.find('\n').map_or(text.len(), |at| at + 1),
                    None => 0,
                }
            }
        };
        if taken == 0 && !text.is_empty() {
            // Not even a line of it fits after the pieces before it.
            printed -= piece.header.len() + 1;
            rest.push(docs.stable(&piece.reference));
            left += text.len();
            continue;
        }
        let cut = match taken < text.len() {
            true => taken - 1,
            false => text.len(),
        };
        printed += cut + 1;
        if taken < text.len() {
            let next = piece.first + text[..taken].matches('\n').count();
            rest.push(docs.stable(&format!("{}:{next}-{}", doc.path, piece.last)));
            left += text.len() - taken;
        }
        let chain = refs::chain(doc, piece.first);
        shown.push(Shown {
            reference: piece.reference.clone(),
            path: doc.path.clone(),
            from: piece.first,
            to: piece.last,
            bytes: text.len(),
            headings: chain.iter().map(|&at| doc.headings[at].title.clone()).collect(),
            subsections: subsections(doc, piece)
                .into_iter()
                .map(|at| Sub {
                    reference: doc.reference(&doc.headings[at]),
                    bytes: doc.headings[at].end - doc.headings[at].start,
                })
                .collect(),
            text: text[..cut].to_owned(),
            cut: cut < text.len(),
            map: piece.map,
        });
        if print {
            println!("{}", piece.header);
            println!("{}", &text[..cut]);
        }
    }
    let rest = (!rest.is_empty()).then(|| command(docs, no_sub, &rest));
    if print && let Some(rest) = &rest {
        println!("[cut at the {} limit, {} left: {rest}]", size(limit), size(left));
    }
    Ok(Report { sections: shown, rest, left_bytes: left })
}

/// What a target prints, with its header line.
fn piece(library: &Library, target: Target, no_sub: bool, limit: usize) -> Piece {
    match target {
        Target::Section(index, at) => {
            let doc = &library.docs[index];
            let heading = &doc.headings[at];
            let reference = doc.reference(heading);
            let (to, last) = match no_sub {
                true => (heading.own_end, heading.own_last),
                false => (heading.end, heading.last),
            };
            let mut header = format!(
                "{reference}  lines {}-{}  {}",
                heading.line,
                heading.last,
                size(heading.end - heading.start)
            );
            let span = Piece {
                doc: index,
                reference: reference.clone(),
                from: heading.start,
                to: heading.end,
                first: heading.line,
                last: heading.last,
                header: String::new(),
                map: false,
            };
            let subs: Vec<String> = subsections(doc, &span)
                .into_iter()
                .map(|at| {
                    let sub = &doc.headings[at];
                    format!("{} {}", Doc::name(sub), size(sub.end - sub.start))
                })
                .collect();
            if !subs.is_empty() {
                let own = size(heading.own_end - heading.start);
                header.push_str(&format!(", own text {own}; subsections: {}", subs.join(", ")));
            }
            Piece { to, last, header, ..span }
        }
        Target::Lines(index, first, last) => {
            let doc = &library.docs[index];
            let (from, to) = span(&doc.text, first, last);
            let chain: Vec<&str> =
                refs::chain(doc, first).iter().map(|&at| doc.headings[at].title.as_str()).collect();
            let reference = format!("{}:{first}-{last}", doc.path);
            let mut header = format!("{reference}  {}", size(to - from));
            if !chain.is_empty() {
                header.push_str(&format!(", under {}", chain.join(" > ")));
            }
            Piece { doc: index, reference, from, to, first, last, header, map: false }
        }
        Target::File(index) => {
            let doc = &library.docs[index];
            let text = doc.text.trim_end();
            let lines = doc.lines();
            if text.len() <= limit {
                let header = format!("{}  lines 1-{lines}  {}", doc.path, size(text.len()));
                return Piece {
                    doc: index,
                    reference: doc.path.clone(),
                    from: 0,
                    to: text.len(),
                    first: 1,
                    last: lines,
                    header,
                    map: false,
                };
            }
            let header = format!(
                "{}  {}, over the {} limit, so its map; show a section by its ref:",
                doc.path,
                size(doc.text.len()),
                size(limit)
            );
            Piece {
                doc: index,
                reference: doc.path.clone(),
                from: 0,
                to: 0,
                first: 1,
                last: lines,
                header,
                map: true,
            }
        }
    }
}

/// A file's map without its first line, which the header says: its headings to the deepest
/// level that fits in `room`, else level 1; sections over `limit` marked.
fn map(doc: &Doc, room: usize, limit: usize) -> String {
    let at = |depth: usize| doc.map(depth, limit)[1..].join("\n");
    (1..=6).rev().map(at).find(|map| map.len() < room).unwrap_or_else(|| at(1))
}

/// The byte span of lines `first` to `last`, without the last line's line break.
fn span(text: &str, first: usize, last: usize) -> (usize, usize) {
    let mut starts = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1));
    let from = starts.nth(first - 1).unwrap_or(text.len());
    let to =
        text[from..].match_indices('\n').nth(last - first).map_or(text.len(), |(at, _)| from + at);
    (from, to)
}

/// The indexes of the direct subsections of the section `piece` spans.
fn subsections(doc: &Doc, piece: &Piece) -> Vec<usize> {
    let Some(own) = doc.headings.iter().position(|heading| heading.start == piece.from) else {
        return Vec::new();
    };
    let level = doc.headings[own].level;
    let mut highest = usize::MAX;
    let mut found = Vec::new();
    for (at, heading) in doc.headings.iter().enumerate().skip(own + 1) {
        if heading.start >= doc.headings[own].end || heading.level <= level {
            break;
        }
        if heading.level <= highest {
            highest = heading.level;
            found.push(at);
        }
    }
    found
}

/// The `kit docs show` command that prints `refs`, with the flags of this call that change
/// what it prints.
fn command(docs: &Docs, no_sub: bool, refs: &[String]) -> String {
    let mut words = vec!["kit docs show".to_owned()];
    words.extend(refs.iter().map(|reference| quote(reference)));
    if no_sub {
        words.push("--no-sub".to_owned());
    }
    if let Some((at, _)) = &docs.at {
        words.push(format!("--at {}", quote(at)));
    }
    if docs.limit != LIMIT {
        words.push(format!("--max-bytes {}", docs.limit));
    }
    let real = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let here = crate::project::Project::find(&docs.cwd).map(|project| real(&project.root));
    if here != Some(real(&docs.root)) {
        words.push(format!("--project {}", quote(&docs.root.to_string_lossy())));
    }
    words.join(" ")
}

/// `word` as one shell word that a shell leaves as it is: unquoted when it holds only safe
/// characters and starts with none a shell expands (`#`, `=`, `~` but `~/`), else in single
/// quotes; a word starting with `-`, which kit would read as a flag, after `./`.
pub fn quote(word: &str) -> String {
    let word = match word.starts_with('-') {
        true => format!("./{word}"),
        false => word.to_owned(),
    };
    let safe = |c: char| c.is_alphanumeric() || "_./:@%+=,-~#".contains(c);
    let expands =
        word.starts_with(['#', '=']) || (word.starts_with('~') && !word.starts_with("~/"));
    match !word.is_empty() && !expands && word.chars().all(safe) {
        true => word,
        false => format!("'{}'", word.replace('\'', r"'\''")),
    }
}
