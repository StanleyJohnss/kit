//! `kit docs show`: prints the sections, lines or files REFs name, under one limit.

use anyhow::Result;
use serde::Serialize;

use super::find;
use super::refs::{self, Library, Target};
use super::{Common, Doc, Docs, LIMIT, size};
use crate::Ctx;
use crate::output::{print_json, usage};

#[derive(clap::Args)]
#[command(group(
    clap::ArgGroup::new("what").required(true).multiple(true).args(["refs", "section", "search"])
))]
pub struct ShowArgs {
    /// What to print: PATH#ANCHOR or a link, #ANCHOR, a heading such as '## Verification',
    /// PATH:LINE, PATH:FROM-TO or PATH. With --section or --search, limits the lookup to these
    /// Markdown files or folders.
    #[arg(value_name = "REF")]
    refs: Vec<String>,
    /// Print this section (heading, anchor or section number) from the given PATHs or all docs;
    /// repeatable.
    #[arg(long, value_name = "SECTION", conflicts_with = "search")]
    section: Vec<String>,
    /// Find sections holding every word of QUERY (as `kit docs find` does) in the given PATHs or
    /// all docs, and print the matches under --max-bytes.
    #[arg(long, value_name = "QUERY", conflicts_with = "section")]
    search: Option<String>,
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
    let (report, no_match) = execute(&docs, &args, !ctx.json)?;
    if ctx.json {
        return print_json(&report);
    }
    if let Some(line) = no_match {
        println!("{line}");
    }
    Ok(())
}

/// Resolves `args` against `docs` and formats/prints them under `docs.limit`; returns the report
/// and, when `--search` found nothing, the diagnostic line to print in text mode.
fn execute(docs: &Docs, args: &ShowArgs, print: bool) -> Result<(Report, Option<String>)> {
    let mut library = Library::default();
    let mut targets: Vec<Target> = Vec::new();
    if !args.section.is_empty() {
        let files = match args.refs.is_empty() {
            true => None,
            false => Some(load_paths(docs, &mut library, &args.refs, "--section")?),
        };
        for raw in &args.section {
            let target = refs::resolve_section(docs, &mut library, files.as_deref(), raw)?;
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    } else if let Some(query) = &args.search {
        let files = match args.refs.is_empty() {
            true => library.everything(docs)?,
            false => load_paths(docs, &mut library, &args.refs, "--search")?,
        };
        let found = find::search(docs, &library, &files, std::slice::from_ref(query))?;
        if found.hits.is_empty() {
            let line = find::no_match_line(&found.words, &found.missing, &found.closest);
            let empty = Report { sections: Vec::new(), rest: None, left_bytes: 0 };
            return Ok((empty, Some(line)));
        }
        for hit in &found.hits {
            let target = find::target(&hit.unit);
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    } else {
        for raw in &args.refs {
            let target = refs::resolve(docs, &mut library, raw)?;
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    let report = emit(docs, &library, &targets, args.no_sub, print)?;
    Ok((report, None))
}

/// Loads Markdown files named by `paths` (files or folders) into `library`, once each.
fn load_paths(
    docs: &Docs,
    library: &mut Library,
    paths: &[String],
    flag: &str,
) -> Result<Vec<usize>> {
    let mut files = Vec::new();
    for path in paths {
        let locs = docs.named(path).map_err(|error| {
            if path.contains(['#', ':']) {
                usage(format!(
                    "{path}: with {flag}, name files or folders (not a section or line range)"
                ))
            } else {
                error
            }
        })?;
        for loc in locs {
            let index = library.load(docs, &loc)?;
            if !files.contains(&index) {
                files.push(index);
            }
        }
    }
    Ok(files)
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
    if docs.limit == u64::MAX {
        words.push("--max-bytes 0".to_owned());
    } else if docs.limit != LIMIT {
        words.push(format!("--max-bytes {}", docs.limit));
    }
    if crate::project::elsewhere(&docs.root, &docs.start, &docs.cwd) {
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use clap::Parser;
    use globset::GlobSet;

    use super::*;

    fn temp_docs() -> (PathBuf, Docs) {
        let root = std::env::temp_dir().join(format!(
            "kit-docs-show-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(
            root.join("docs/guide.md"),
            "# Guide\n\n## Verification\n\nRun checks before merging.\n\n### Fast checks\n\nUse cargo fmt.\n\n## 7. Rollback\n\nSwitch the release symlink back.\n",
        )
        .unwrap();
        fs::write(
            root.join("docs/notes.md"),
            "# Notes\n\n## Caching\n\nKeep the cache warm across runs.\n\n## Duplicate\n\nFirst copy.\n\n### Duplicate\n\nSecond copy.\n",
        )
        .unwrap();
        let docs = Docs {
            root: root.clone(),
            start: root.clone(),
            cwd: root.clone(),
            git: false,
            at: None,
            paths: vec!["docs".to_owned()],
            exclude: GlobSet::empty(),
            limit: LIMIT,
        };
        (root, docs)
    }

    fn args(refs: &[&str], section: &[&str], search: Option<&str>, no_sub: bool) -> ShowArgs {
        ShowArgs {
            refs: refs.iter().map(|s| (*s).to_owned()).collect(),
            section: section.iter().map(|s| (*s).to_owned()).collect(),
            search: search.map(str::to_owned),
            no_sub,
            common: Common { at: None, max_bytes: LIMIT },
        }
    }

    #[test]
    fn cli_accepts_section_and_search_and_rejects_invalid_combos() {
        assert!(crate::Cli::try_parse_from(["kit", "docs", "show"]).is_err());
        assert!(
            crate::Cli::try_parse_from([
                "kit",
                "docs",
                "show",
                "--section",
                "Foo",
                "--search",
                "bar",
            ])
            .is_err()
        );
        assert!(
            crate::Cli::try_parse_from([
                "kit",
                "docs",
                "show",
                "docs/guide.md",
                "--section",
                "Verification",
                "--section",
                "7",
            ])
            .is_ok()
        );
        assert!(
            crate::Cli::try_parse_from(["kit", "docs", "show", "--search", "rollback symlink"])
                .is_ok()
        );
    }

    #[test]
    fn show_section_resolves_titles_anchors_numbers_and_scopes() {
        let (root, docs) = temp_docs();

        // Scoped to one file by title, with --no-sub.
        let (report, no_match) =
            execute(&docs, &args(&["docs/guide.md"], &["Verification"], None, true), false)
                .unwrap();
        assert!(no_match.is_none());
        assert_eq!(report.sections.len(), 1);
        assert_eq!(report.sections[0].reference, "docs/guide.md#verification");
        assert!(report.sections[0].text.contains("Run checks before merging."));
        assert!(!report.sections[0].text.contains("Use cargo fmt."));

        // Repeatable --section with section number and heading level syntax.
        let (report, _) = execute(
            &docs,
            &args(&["docs/guide.md"], &["### Fast checks", "7"], None, false),
            false,
        )
        .unwrap();
        assert_eq!(report.sections.len(), 2);
        assert_eq!(report.sections[0].reference, "docs/guide.md#fast-checks");
        assert_eq!(report.sections[1].reference, "docs/guide.md#7-rollback");

        // Without positional PATH, looks up across all docs; PATH#anchor also works.
        let (report, _) =
            execute(&docs, &args(&[], &["Caching", "guide.md#7"], None, false), false).unwrap();
        assert_eq!(report.sections.len(), 2);
        assert_eq!(report.sections[0].reference, "docs/notes.md#caching");
        assert_eq!(report.sections[1].reference, "docs/guide.md#7-rollback");

        // Repeated heading name errors; exact repeated slug `-1` selects the second copy.
        assert!(
            execute(&docs, &args(&["docs/notes.md"], &["Duplicate"], None, false), false).is_err()
        );
        let (report, _) =
            execute(&docs, &args(&["docs/notes.md"], &["duplicate-1"], None, false), false)
                .unwrap();
        assert_eq!(report.sections[0].reference, "docs/notes.md#duplicate-1");
        assert!(report.sections[0].text.contains("Second copy."));

        // Positional section ref with --section fails with a clear usage error.
        let err = execute(
            &docs,
            &args(&["docs/guide.md#verification"], &["Fast checks"], None, false),
            false,
        )
        .err()
        .expect("should reject section ref as path");
        assert!(err.to_string().contains("name files or folders"), "{err}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn show_search_finds_and_prints_matching_sections_and_handles_no_match() {
        let (root, docs) = temp_docs();

        // Search across all docs.
        let (report, no_match) =
            execute(&docs, &args(&[], &[], Some("rollback symlink"), false), false).unwrap();
        assert!(no_match.is_none());
        assert_eq!(report.sections.len(), 1);
        assert_eq!(report.sections[0].reference, "docs/guide.md#7-rollback");
        assert!(report.sections[0].text.contains("Switch the release symlink back."));

        // Search scoped to a file excludes matches in other files.
        let (report, no_match) =
            execute(&docs, &args(&["docs/guide.md"], &[], Some("cache warm"), false), false)
                .unwrap();
        assert!(report.sections.is_empty());
        assert!(no_match.as_deref().unwrap_or_default().starts_with("no section holds all of:"));

        // Same search scoped to the folder finds docs/notes.md#caching.
        let (report, no_match) =
            execute(&docs, &args(&["docs"], &[], Some("cache warm"), false), false).unwrap();
        assert!(no_match.is_none());
        assert_eq!(report.sections.len(), 1);
        assert_eq!(report.sections[0].reference, "docs/notes.md#caching");

        // Empty query exits with a usage error.
        assert!(execute(&docs, &args(&[], &[], Some("   "), false), false).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
