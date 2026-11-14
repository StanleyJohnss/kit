//! `kit code find`: the lines that match a pattern, each printed with the definition that
//! holds it, from the working tree or a commit, in this checkout or another.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::{Result, anyhow};
use regex::{RegexBuilder, bytes};
use serde::Serialize;

use super::show::{self, Range, Shown};
use super::{Places, Source, Spot, defs, lines_of};
use crate::Ctx;
use crate::docs::{Docs, LIMIT, from_home, quote, size};
use crate::output::{Fail, missing, print_json, usage};
use crate::project::git;

#[derive(clap::Args)]
pub struct Args {
    /// A regex in Rust's syntax, `a|b` for either, or text with --fixed-strings.
    pattern: String,
    /// Files and folders to search, the current directory by default; also absolute or `~/`,
    /// into another checkout.
    #[arg(value_name = "PATH")]
    paths: Vec<String>,
    /// Search the files of this commit, such as origin/main, instead of the working tree.
    #[arg(long, value_name = "REV")]
    at: Option<String>,
    /// PATTERN is text, not a regex.
    #[arg(short = 'F', long)]
    fixed_strings: bool,
    /// Match in any case.
    #[arg(short = 'i', long)]
    ignore_case: bool,
    /// The lines on each side of a match that no definition kit reads holds.
    #[arg(long, value_name = "N", default_value_t = CONTEXT)]
    context: usize,
    /// Leave out the first N matches, which a cut output printed.
    #[arg(long, value_name = "N", default_value_t = 0)]
    skip: usize,
    /// Stop the output at N bytes and name the command that prints the rest.
    #[arg(long, value_name = "N", default_value_t = LIMIT,
        value_parser = clap::value_parser!(u64).range(1..))]
    max_bytes: u64,
}

/// The lines around a match outside definitions: the median of the `grep -A` agents use.
const CONTEXT: usize = 15;
/// The lines a match prints of a longer definition, besides its first line.
const CAP: usize = 80;
/// The lines above a match that a cut definition prints.
const LEAD: usize = 20;

/// A file to search and how kit prints it.
struct File {
    path: String,
    rev: Option<(String, String)>,
    from: From,
}

enum From {
    Tree(PathBuf),
    /// A blob of the repository at the toplevel.
    Blob(PathBuf, String),
}

#[derive(Serialize, Default)]
struct Report {
    /// The files searched, the ones with matches and the matches.
    searched: usize,
    files: usize,
    matches: usize,
    skipped: usize,
    /// The matches printed, as `PATH:LINE` refs.
    hits: Vec<String>,
    ranges: Vec<Shown>,
    /// The lines of definitions longer than the cap left out, as `kit code show` refs.
    definitions_left: Vec<String>,
    matches_left: usize,
    /// The command that prints the matches the limit left out.
    rest: Option<String>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let source = match args.fixed_strings {
        true => regex::escape(&args.pattern),
        false => args.pattern.clone(),
    };
    let bad = |error: regex::Error| usage(format!("PATTERN: {error}"));
    let line =
        RegexBuilder::new(&source).case_insensitive(args.ignore_case).build().map_err(bad)?;
    // Whether a file matches at all: a match of a line is one in the file around it.
    let whole = bytes::RegexBuilder::new(&source)
        .case_insensitive(args.ignore_case)
        .multi_line(true)
        .crlf(true)
        .build()
        .map_err(bad)?;
    let mut places = Places::new(ctx)?;
    let given = match args.paths.is_empty() {
        true => vec![".".to_owned()],
        false => args.paths.clone(),
    };
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    for raw in &given {
        list(&mut places, raw, args.at.as_deref(), &mut files, &mut seen)?;
    }
    let texts = contents(&files, &whole)?;
    let mut sources: Vec<Source> = Vec::new();
    let mut hits: Vec<(usize, usize)> = Vec::new();
    for (file, text) in files.into_iter().zip(texts) {
        let Some(text) = text else { continue };
        let lines = lines_of(text, &file.path)?;
        let at = sources.len();
        let before = hits.len();
        let found = lines.iter().enumerate().filter(|(_, text)| line.is_match(text));
        hits.extend(found.map(|(number, _)| (at, number + 1)));
        if hits.len() > before {
            sources.push(Source { path: file.path, rev: file.rev, lines });
        }
    }
    let searched = seen.len();
    if hits.is_empty() {
        if ctx.json {
            print_json(&Report { searched, skipped: args.skip, ..Report::default() })?;
        } else if searched == 0 {
            println!("no files to search: git ignores or does not track what the PATHs hold");
        } else {
            println!("no match for {} in {searched} files", word(&args.pattern));
        }
        return Err(Fail::Exit(1, String::new()).into());
    }
    let shown = &hits[args.skip.min(hits.len())..];
    let mut ranges = Vec::new();
    // The definitions longer than the cap, by match.
    let mut long: Vec<Option<(usize, usize)>> = Vec::new();
    let mut outlines: HashMap<usize, Vec<defs::Def>> = HashMap::new();
    let limit = args.max_bytes as usize;
    // The bytes the ranges so far print at least, each line its text and six more, and the
    // file and line they reach: past the limit no further range prints.
    let mut least = 0;
    let mut reach = (usize::MAX, 0);
    let mut computed = 0;
    for &(file, line) in shown {
        if least > limit {
            break;
        }
        computed += 1;
        let before = ranges.len();
        let source = &sources[file];
        let outline =
            outlines.entry(file).or_insert_with(|| defs::definitions(&source.path, &source.lines));
        let span = defs::around(outline, line);
        long.push(span.filter(|(from, _, to)| to - from >= CAP).map(|(from, _, to)| (from, to)));
        match span {
            Some((from, _, to)) if to - from < CAP => ranges.push(Range { file, from, to }),
            Some((from, head, to)) => {
                // Past the first lines, the definition's own line and the lines at the match.
                let start = match line < from + CAP - LEAD {
                    true => from,
                    false => {
                        ranges.push(Range { file, from: head, to: head });
                        line - LEAD
                    }
                };
                ranges.push(Range { file, from: start, to: (start + CAP - 1).min(to) });
            }
            None => {
                let from = line.saturating_sub(args.context).max(1);
                let to = (line + args.context).min(source.lines.len());
                ranges.push(Range { file, from, to });
            }
        }
        for range in &ranges[before..] {
            let seen = if reach.0 == file { reach.1 } else { 0 };
            let lines =
                source.lines.get(range.from.max(seen + 1) - 1..range.to).unwrap_or_default();
            least += lines.iter().map(|line| line.len() + 6).sum::<usize>();
            reach = (file, seen.max(range.to));
        }
    }
    let computed = &shown[..computed];
    let ranges = show::merged(ranges);
    let marks: HashSet<(usize, usize)> = computed.iter().copied().collect();
    let report = show::emit(&sources, &ranges, limit, &marks, !ctx.json);
    // The ranges printed whole, and the matches inside them, which come first.
    let complete = match report.rest {
        None => ranges.len(),
        Some(_) => report.ranges.iter().take_while(|range| !range.cut).count(),
    };
    let mut range = 0;
    let done = computed
        .iter()
        .take_while(|&&(file, line)| {
            while ranges[range].file != file || ranges[range].to < line {
                range += 1;
            }
            range < complete
        })
        .count();
    let mut definitions_left: Vec<String> = Vec::new();
    for (&(file, _), &span) in shown.iter().zip(&long).take(done) {
        let Some((from, to)) = span else { continue };
        let mut next = from;
        let mut pieces = Vec::new();
        for range in ranges.iter().filter(|range| range.file == file && range.to >= from) {
            if range.from > to {
                break;
            }
            if range.from > next {
                pieces.push((next, range.from - 1));
            }
            next = next.max(range.to + 1);
        }
        if next <= to {
            pieces.push((next, to));
        }
        for (from, to) in pieces {
            let reference = quote(&sources[file].reference(from, to));
            if !definitions_left.contains(&reference) {
                definitions_left.push(reference);
            }
        }
    }
    let left = &shown[done..];
    let rest = match (left.is_empty(), done) {
        (true, _) => None,
        // Nothing printed whole, so the same call would print the same.
        (false, 0) => report.rest.clone(),
        (false, _) => Some(command(&args, args.skip + done)),
    };
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        _ => format!("{n} {many}"),
    };
    if ctx.json {
        let printed = &computed[..done];
        return print_json(&Report {
            searched,
            files: sources.len(),
            matches: hits.len(),
            skipped: args.skip,
            hits: printed
                .iter()
                .map(|&(file, line)| format!("{}:{line}", sources[file].name()))
                .collect(),
            ranges: report.ranges,
            definitions_left,
            matches_left: left.len(),
            rest,
        });
    }
    let mut summary = format!(
        "{} in {}",
        plural(hits.len(), "match", "matches"),
        plural(sources.len(), "file", "files")
    );
    if args.skip > 0 {
        summary.push_str(&format!(", {} after --skip {}", shown.len(), args.skip));
    }
    if let Some(rest) = &rest {
        let files = left.iter().map(|(file, _)| file).collect::<HashSet<_>>().len();
        summary = format!(
            "cut at the {} limit: {} of {}, in {files} of {}, left: {rest}",
            size(limit),
            left.len(),
            plural(hits.len(), "match", "matches"),
            plural(sources.len(), "file", "files")
        );
    }
    if !definitions_left.is_empty() {
        let refs = definitions_left.join(" ");
        summary.push_str(&format!("; definitions past {CAP} lines: kit code show {refs}"));
    }
    println!("[{summary}]");
    Ok(())
}

/// Adds the files `raw` names to `files`, each once: at `at` the blobs `git ls-tree` lists; in
/// the working tree a file as named, or a folder's files git tracks and the untracked ones it
/// does not ignore.
fn list(
    places: &mut Places,
    raw: &str,
    at: Option<&str>,
    files: &mut Vec<File>,
    seen: &mut HashSet<(PathBuf, String)>,
) -> Result<()> {
    if let Some(at) = at {
        let Spot::Rev { top, rel, rev, sha, .. } = places.at(at, raw, raw)? else {
            unreachable!("a spot at a revision");
        };
        let spec = match rel.trim_end_matches('/') {
            "" => ".",
            rel => rel,
        };
        let entries = git_list(&top, &["ls-tree", "-r", "-z", "--full-tree", &sha, "--", spec])?;
        if entries.is_empty() {
            return Err(usage(format!("{raw}: not at {at}")));
        }
        for entry in entries {
            // `MODE TYPE ID<TAB>PATH`; links and submodules hold no text to search.
            let Some((meta, path)) = entry.split_once('\t') else { continue };
            let words: Vec<&str> = meta.split(' ').collect();
            let [mode, "blob", id] = words[..] else { continue };
            if mode == "120000" || !seen.insert((top.join(path), sha.clone())) {
                continue;
            }
            let shown = match places.top_here && places.top.as_ref() == Some(&top) {
                true => path.to_owned(),
                false => from_home(&top.join(path)),
            };
            let from = From::Blob(top.clone(), id.to_owned());
            files.push(File { path: shown, rev: Some((rev.clone(), sha.clone())), from });
        }
        return Ok(());
    }
    let Some(found) = places.candidates(raw).into_iter().find(|path| path.exists()) else {
        return Err(usage(format!("{raw}: no such file or folder")));
    };
    let mut push = |file: PathBuf| {
        let key = file.canonicalize().unwrap_or_else(|_| file.clone());
        if seen.insert((key, String::new())) {
            files.push(File { path: places.shown(&file), rev: None, from: From::Tree(file) });
        }
    };
    if found.is_file() {
        push(found);
        return Ok(());
    }
    let no_git = || usage(format!("{raw}: a folder in no git repository; name its files"));
    let top = PathBuf::from(git(&found, &["rev-parse", "--show-toplevel"]).ok_or_else(no_git)?);
    let real = found.canonicalize()?;
    let rel = real.strip_prefix(&top).map_err(|_| no_git())?.to_string_lossy().into_owned();
    let spec = format!(":(literal){rel}");
    let mut command = vec!["ls-files", "-co", "--exclude-standard", "-z", "--"];
    if !rel.is_empty() {
        command.push(&spec);
    }
    for path in git_list(&top, &command)? {
        let file = top.join(path);
        if fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            push(file);
        }
    }
    Ok(())
}

/// The NUL-separated entries `git ARGS` prints in `top`.
fn git_list(top: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = Process::new("git")
        .arg("-C")
        .arg(top)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("git {}: {}", args.join(" "), stderr.trim()));
    }
    let entries = output.stdout.split(|&byte| byte == 0).filter(|entry| !entry.is_empty());
    Ok(entries.map(|entry| String::from_utf8_lossy(entry).into_owned()).collect())
}

/// The contents of the files `whole` matches, None for the rest and for binary files: the
/// working tree's read on several threads, each repository's blobs in one batch.
fn contents(files: &[File], whole: &bytes::Regex) -> Result<Vec<Option<Vec<u8>>>> {
    let keep = |text: Vec<u8>| (!text.contains(&0) && whole.is_match(&text)).then_some(text);
    let mut texts: Vec<Option<Vec<u8>>> = vec![None; files.len()];
    let tree: Vec<(usize, &PathBuf)> = files
        .iter()
        .enumerate()
        .filter_map(|(at, file)| match &file.from {
            From::Tree(path) => Some((at, path)),
            From::Blob(..) => None,
        })
        .collect();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    std::thread::scope(|scope| {
        let parts = tree.chunks(tree.len().div_ceil(threads).max(1));
        let readers: Vec<_> = parts
            .map(|part| {
                scope.spawn(move || {
                    let read = |&(at, path): &(usize, &PathBuf)| (at, fs::read(path).ok());
                    part.iter().map(read).map(|(at, text)| (at, text.and_then(keep))).collect()
                })
            })
            .collect();
        for reader in readers {
            let found: Vec<(usize, Option<Vec<u8>>)> = reader.join().expect("a reader thread");
            for (at, text) in found {
                texts[at] = text;
            }
        }
    });
    let mut batches: Vec<(&Path, Vec<usize>, Vec<String>)> = Vec::new();
    for (at, file) in files.iter().enumerate() {
        let From::Blob(top, id) = &file.from else { continue };
        match batches.iter_mut().find(|(known, ..)| known == top) {
            Some((_, ats, ids)) => {
                ats.push(at);
                ids.push(id.clone());
            }
            None => batches.push((top, vec![at], vec![id.clone()])),
        }
    }
    for (top, ats, ids) in batches {
        Docs::each_blob(top, &ids, |index, blob| texts[ats[index]] = blob.and_then(keep))?;
    }
    Ok(texts)
}

/// The call that prints the matches after the first `skip`.
fn command(args: &Args, skip: usize) -> String {
    let mut options = Vec::new();
    if let Some(at) = &args.at {
        options.push(format!("--at {}", quote(at)));
    }
    if args.fixed_strings {
        options.push("-F".to_owned());
    }
    if args.ignore_case {
        options.push("-i".to_owned());
    }
    if args.context != CONTEXT {
        options.push(format!("--context {}", args.context));
    }
    if args.max_bytes != LIMIT {
        options.push(format!("--max-bytes {}", args.max_bytes));
    }
    options.push(format!("--skip {skip}"));
    let mut words = vec![word(&args.pattern)];
    words.extend(args.paths.iter().map(|path| quote(path)));
    match args.pattern.starts_with('-') {
        true => format!("kit code find {} -- {}", options.join(" "), words.join(" ")),
        false => format!("kit code find {} {}", words.join(" "), options.join(" ")),
    }
}

/// `pattern` as a shell word.
fn word(pattern: &str) -> String {
    match pattern.starts_with('-') {
        true => format!("'{}'", pattern.replace('\'', r"'\''")),
        false => quote(pattern),
    }
}
