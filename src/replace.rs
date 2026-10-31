//! `kit replace`: replaces text, a regular expression or a Markdown section in files, all or
//! nothing, without a heredoc, `sed -i` or a scratch script.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap::ArgGroup;
use memchr::memmem;
use regex::bytes::Regex;
use serde::{Deserialize, Serialize, Serializer};

use crate::output::{missing, print_json, usage};
use crate::{Ctx, img, output, slot};

#[derive(clap::Args)]
#[command(group(
    ArgGroup::new("from").required(true).multiple(true).args(["old", "old_file", "section", "pairs"])
))]
#[command(group(ArgGroup::new("to").required(true).multiple(true).args(["new", "new_file", "pairs"])))]
pub struct Args {
    /// Files, folders (their files under git) or quoted globs such as 'docs/**/*.md'.
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<String>,
    /// The text to replace; repeat --old and --new for several pairs, applied in order.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    old: Vec<String>,
    /// Replace this file's text; repeatable like --old, but not mixed with it.
    #[arg(long, value_name = "FILE")]
    old_file: Vec<PathBuf>,
    /// Replace the Markdown section under this heading, heading included, such as '## Usage'.
    #[arg(long, value_name = "HEADING", allow_hyphen_values = true)]
    #[arg(conflicts_with_all = ["regex", "count", "old", "old_file", "pairs"])]
    section: Option<String>,
    /// The text to put in.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    new: Vec<String>,
    /// Put in this file's text; repeatable like --new, but not mixed with it.
    #[arg(long, value_name = "FILE")]
    new_file: Vec<PathBuf>,
    /// A TOML file of [[pair]] tables with old, new and optional count and regex.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["old", "old_file", "new", "new_file"])]
    pairs: Option<PathBuf>,
    /// How many matches each pair finds in all files together [default: at least one in each
    /// named file]; with --pairs, the count of pairs that set none.
    #[arg(long, value_name = "N")]
    count: Option<usize>,
    /// Read the old texts as regular expressions; the new text may use $1 and ${name}. With
    /// --pairs, the default of pairs that set no regex.
    #[arg(long)]
    regex: bool,
    /// Seconds to wait while another kit replace runs.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// What to find and what to put in its place.
enum Edit {
    Text { old: Vec<u8>, new: Vec<u8> },
    Regex { old: Regex, new: Vec<u8> },
    Section { heading: String, level: usize, new: String },
}

/// One edit of a call, the matches it must find in all files together, and the label that
/// names it in a failure: the first non-blank line of its old text, quoted, or the escaped
/// text when it has no such line.
struct Pair {
    edit: Edit,
    count: Option<usize>,
    label: String,
}

/// A `--pairs` file: `[[pair]]` tables applied in order.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairsFile {
    #[serde(default)]
    pair: Vec<PairEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairEntry {
    old: String,
    new: String,
    count: Option<usize>,
    regex: Option<bool>,
}

/// A file to edit; `named` when a PATH named it rather than a folder or a glob.
struct Target {
    path: PathBuf,
    named: bool,
}

#[derive(Serialize)]
struct Change {
    #[serde(serialize_with = "lossy")]
    path: PathBuf,
    #[serde(skip)]
    named: bool,
    count: usize,
    /// The replacements of each pair, in order, shown only when a call has several pairs.
    #[serde(skip_serializing_if = "single")]
    pairs: Vec<usize>,
    /// Matches whose replacements left the text as it was, so kit does not write the file.
    #[serde(rename = "unchanged", skip_serializing_if = "std::ops::Not::not")]
    same_text: bool,
    /// The new text of a file kit writes; None for a file without matches or an unchanged one.
    #[serde(skip)]
    text: Option<Vec<u8>>,
    #[serde(skip)]
    stamp: Stamp,
    /// The hash of the text kit read, for a write that left the stamp as it was.
    #[serde(skip)]
    hash: u64,
}

/// A path for `--json`; bytes of a name that are not UTF-8 show as U+FFFD.
fn lossy<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

fn single(counts: &[usize]) -> bool {
    counts.len() < 2
}

/// What tells that a file changed after kit read it: device, inode, size and modification time.
type Stamp = (u64, u64, u64, i64, i64);

fn stamp(meta: &fs::Metadata) -> Stamp {
    (meta.dev(), meta.ino(), meta.size(), meta.mtime(), meta.mtime_nsec())
}

fn hash(data: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

/// Whether the file still has the stamp kit read it with and, when `content`, the same text:
/// a same-size write within one tick of a coarse clock leaves the stamp as it was.
fn unchanged(change: &Change, content: bool) -> bool {
    let same = fs::metadata(&change.path).is_ok_and(|meta| stamp(&meta) == change.stamp);
    same && (!content || read(&change.path).is_ok_and(|(data, _)| hash(&data) == change.hash))
}

#[derive(Serialize)]
struct Report<'a> {
    files: Vec<&'a Change>,
    total: usize,
    written: bool,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let pairs = Pair::from_args(&args)?;
    let targets = expand(&args.paths)?;
    // kit replace calls on this machine take turns, so two of them on one file keep both edits.
    let _lock = slot::replace(Duration::from_secs(args.timeout))?;
    let (changes, written, failure) = replace(&targets, &pairs)?;
    // On a mismatch the named files show with their zeros, so the agent sees which one missed.
    // After a failed rename only the files already written show.
    let shown: Vec<&Change> = match written {
        Written::Some(files) => {
            changes.iter().filter(|change| change.text.is_some()).take(files).collect()
        }
        _ => changes
            .iter()
            .filter(|change| change.count > 0 || (failure.is_some() && change.named))
            .collect(),
    };
    // The total counts only the files kit writes, or would write, so pairs that undo each
    // other do not read as edits.
    let edited: Vec<&&Change> = shown.iter().filter(|change| change.text.is_some()).collect();
    let total = edited.iter().map(|change| change.count).sum();
    let written = written != Written::None;
    if ctx.json {
        print_json(&Report { files: shown, total, written })?;
    } else {
        for change in &shown {
            let path = change.path.display();
            // A failed call writes nothing, so the note would tell nothing.
            let note = match change.same_text && failure.is_none() {
                true => ", text unchanged, not written",
                false => "",
            };
            if single(&change.pairs) {
                println!("{path}: {}{note}", change.count);
            } else {
                let counts: Vec<String> = change.pairs.iter().map(usize::to_string).collect();
                println!("{path}: {} (pairs: {}){note}", change.count, counts.join(", "));
            }
        }
        let files = edited.len();
        let plural = if files == 1 { "" } else { "s" };
        println!("total: {total} in {files} file{plural}");
    }
    failure.map_or(Ok(()), Err)
}

/// Which files a run wrote: all changed files, none, or the first N of them when a rename
/// failed after the others.
#[derive(PartialEq)]
enum Written {
    All,
    None,
    Some(usize),
}

/// Reads every target and applies the pairs in order in memory, each to the text the ones
/// before it left, then writes the changed files only when every pair's count is as expected:
/// each to a temporary file first, and only when all of them are written, renames them over
/// the files. Returns the changes, what was written and the error that stopped the run, if any.
fn replace(
    targets: &[Target],
    pairs: &[Pair],
) -> Result<(Vec<Change>, Written, Option<anyhow::Error>)> {
    let mut changes = Vec::new();
    for target in targets {
        let (data, stamp) = read(&target.path)?;
        if pairs.iter().any(|pair| matches!(pair.edit, Edit::Section { .. }))
            && target.named
            && std::str::from_utf8(&data).is_err()
        {
            return Err(usage(format!(
                "{}: not UTF-8 text, so no sections",
                target.path.display()
            )));
        }
        let hash = hash(&data);
        let mut counts = Vec::with_capacity(pairs.len());
        let mut text: Option<Vec<u8>> = None;
        for pair in pairs {
            let (count, edited) = pair.edit.apply(text.as_deref().unwrap_or(&data));
            counts.push(count);
            text = edited.or(text);
        }
        let count = counts.iter().sum();
        // Pairs that undo each other leave the file as it was: kit does not write it, so it
        // keeps its inode and hard links. Only the files that change keep their text.
        let same_text = text.as_ref().is_some_and(|text| *text == data);
        let text = text.filter(|_| !same_text);
        let path = target.path.clone();
        let named = target.named;
        let pairs = counts;
        changes.push(Change { path, named, count, pairs, same_text, text, stamp, hash });
    }
    let problems: Vec<String> = pairs
        .iter()
        .enumerate()
        .filter_map(|(index, pair)| {
            let problem = mismatch(&changes, index, pair)?;
            Some(match pairs.len() {
                1 => problem,
                _ => format!("{}: {problem}", pair_name(index, &pair.label)),
            })
        })
        .collect();
    if !problems.is_empty() {
        let error = anyhow!("nothing written: {}", problems.join("; "));
        return Ok((changes, Written::None, Some(error)));
    }
    let written: Vec<(&Change, &[u8])> =
        changes.iter().filter_map(|change| Some((change, change.text.as_deref()?))).collect();
    // Pairs that left every file's text as it was write nothing.
    if written.is_empty() {
        return Ok((changes, Written::None, None));
    }
    let mut staged = Vec::new();
    for &(change, text) in &written {
        match img::stage_file(&change.path, |mut file| Ok(file.write_all(text)?)) {
            Ok(file) => staged.push(file),
            // Dropping the staged files removes their temporary files.
            Err(error) => {
                return Ok((changes, Written::None, Some(error.context("nothing written"))));
            }
        }
    }
    // Another program may have written a file since kit read it; its edit would be lost.
    if let Some((change, _)) = written.iter().find(|(change, _)| !unchanged(change, true)) {
        let error = anyhow!("nothing written: {} changed while kit ran", change.path.display());
        return Ok((changes, Written::None, Some(error)));
    }
    // The stamp is checked once more right before each rename, which takes far less time than
    // reading every file again.
    let mut failure = None;
    for (index, (file, &(change, _))) in staged.into_iter().zip(&written).enumerate() {
        let result = if unchanged(change, false) {
            file.commit().map(drop)
        } else {
            Err(anyhow!("{} changed while kit ran", change.path.display()))
        };
        if let Err(error) = result {
            failure = Some((index, error));
            break;
        }
    }
    match failure {
        None => Ok((changes, Written::All, None)),
        // A failure at the first file leaves every file as it was.
        Some((0, error)) => Ok((changes, Written::None, Some(error.context("nothing written")))),
        Some((index, error)) => {
            let error = error.context("the files listed above were written, the rest were not");
            Ok((changes, Written::Some(index), Some(error)))
        }
    }
}

/// What breaks the all-or-nothing rule for the pair at `index`: its count for all files
/// together, else at least one match in each named file; a section must be found once per file.
fn mismatch(changes: &[Change], index: usize, pair: &Pair) -> Option<String> {
    let found = |change: &Change| change.pairs[index];
    let total: usize = changes.iter().map(found).sum();
    if let Some(expected) = pair.count {
        if total == expected {
            return None;
        }
        let problem = format!("expected {expected} matches, found {total}");
        let files: Vec<String> = changes
            .iter()
            .filter(|change| found(change) > 0)
            .map(|change| format!("{}: {}", change.path.display(), found(change)))
            .collect();
        return Some(match (changes, files.is_empty()) {
            ([only], _) => format!("{}: {problem}", only.path.display()),
            (_, true) => problem,
            (_, false) => format!("{problem} ({})", files.join(", ")),
        });
    }
    if let Edit::Section { heading, .. } = &pair.edit
        && let Some(change) = changes.iter().find(|change| found(change) > 1)
    {
        return Some(format!("{}: '{heading}' {} times", change.path.display(), found(change)));
    }
    if let Some(change) = changes.iter().find(|change| change.named && found(change) == 0) {
        return Some(format!("{}: no match", change.path.display()));
    }
    (total == 0).then(|| "no match".to_owned())
}

impl Pair {
    /// The pairs of a call: a section, the --old and --new pairs in order, or a --pairs file.
    fn from_args(args: &Args) -> Result<Vec<Pair>> {
        if let Some(path) = &args.pairs {
            return Pair::from_file(path, args.count, args.regex);
        }
        // --section conflicts with --pairs, so the hint goes only to a call without it.
        let news = texts(&args.new, &args.new_file, "--new", args.section.is_none())?;
        if let Some(heading) = &args.section {
            let [new] = <[String; 1]>::try_from(news)
                .map_err(|_| usage("--section takes one --new or --new-file"))?;
            let heading = heading.trim().to_owned();
            let Some(level) = heading_level(&heading) else {
                return Err(usage(format!("--section '{heading}': not a heading like '## Name'")));
            };
            let label = format!("'{heading}'");
            return Ok(vec![Pair {
                edit: Edit::Section { heading, level, new },
                count: None,
                label,
            }]);
        }
        let olds = texts(&args.old, &args.old_file, "--old", true)?;
        if olds.len() != news.len() {
            let (olds, news) = (olds.len(), news.len());
            return Err(usage(format!(
                "{olds} old texts and {news} new texts: give them in pairs"
            )));
        }
        let several = olds.len() > 1;
        let pairs = olds.into_iter().zip(news).enumerate();
        pairs
            .map(|(index, (old, new))| Pair::new(index, several, old, new, args.count, args.regex))
            .collect()
    }

    /// The pairs of a TOML file of `[[pair]]` tables; `count` and `regex` are the defaults of
    /// the pairs that set none.
    fn from_file(path: &Path, count: Option<usize>, regex: bool) -> Result<Vec<Pair>> {
        let text = read_text(path)?;
        let file: PairsFile = toml::from_str(&text).map_err(|error| {
            let line = error.span().map(|span| text[..span.start].matches('\n').count() + 1);
            let at = line.map_or(String::new(), |line| format!(" line {line}:"));
            usage(format!("{}:{at} {}", path.display(), error.message().trim_end()))
        })?;
        if file.pair.is_empty() {
            return Err(usage(format!("{}: no [[pair]] tables", path.display())));
        }
        let several = file.pair.len() > 1;
        let entries = file.pair.into_iter().enumerate();
        entries
            .map(|(index, entry)| {
                let regex = entry.regex.unwrap_or(regex);
                let count = entry.count.or(count);
                Pair::new(index, several, entry.old, entry.new, count, regex)
            })
            .collect()
    }

    /// One text or regex pair; errors name the pair when the call has several.
    fn new(
        index: usize,
        several: bool,
        old: String,
        new: String,
        count: Option<usize>,
        regex: bool,
    ) -> Result<Pair> {
        // An old text of blank lines only shows its escapes, such as "\n  ".
        let first = old.lines().map(str::trim).find(|line| !line.is_empty());
        let label = match first {
            Some(line) => format!("'{}'", cut(line, 60)),
            None => cut(&format!("{old:?}"), 40),
        };
        let fail = |problem: String| match several {
            true => usage(format!("{}: {problem}", pair_name(index, &label))),
            false => usage(problem),
        };
        if old.is_empty() {
            return Err(fail("the old text is empty".to_owned()));
        }
        if !regex {
            let edit = Edit::Text { old: old.into_bytes(), new: new.into_bytes() };
            return Ok(Pair { edit, count, label });
        }
        let old = Regex::new(&old)
            .map_err(|error| fail(format!("--regex: {}", output::regex_error(error))))?;
        check_groups(&old, &new).map_err(|error| fail(error.to_string()))?;
        Ok(Pair { edit: Edit::Regex { old, new: new.into_bytes() }, count, label })
    }
}

/// How errors name a pair when a call has several: its number and its label.
fn pair_name(index: usize, label: &str) -> String {
    format!("pair {} {label}", index + 1)
}

/// `text` cut to `max` characters, with `…` when it was longer.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The texts of one side of the pairs: the --old (or --new) values, or the texts of the
/// --old-file (or --new-file) files, in order; the two forms do not mix in one call, and
/// `hint` points to --pairs instead.
fn texts(values: &[String], files: &[PathBuf], flag: &str, hint: bool) -> Result<Vec<String>> {
    match (values.is_empty(), files.is_empty()) {
        (_, true) => Ok(values.to_vec()),
        (true, false) => files.iter().map(|path| read_text(path)).collect(),
        (false, false) => {
            let hint = if hint { "; use --pairs FILE" } else { "" };
            Err(usage(format!("{flag} and {flag}-file do not mix in one call{hint}")))
        }
    }
}

impl Edit {
    /// The number of matches in `data` and the text with them replaced, or None when nothing
    /// was replaced.
    fn apply(&self, data: &[u8]) -> (usize, Option<Vec<u8>>) {
        match self {
            Edit::Text { old, new } => {
                let found: Vec<usize> = memmem::find_iter(data, old).collect();
                if found.is_empty() {
                    return (0, None);
                }
                let mut text = Vec::with_capacity(data.len() + found.len() * new.len());
                let mut last = 0;
                for &start in &found {
                    text.extend_from_slice(&data[last..start]);
                    text.extend_from_slice(new);
                    last = start + old.len();
                }
                text.extend_from_slice(&data[last..]);
                (found.len(), Some(text))
            }
            Edit::Regex { old, new } => {
                let count = old.find_iter(data).count();
                if count == 0 {
                    return (0, None);
                }
                (count, Some(old.replace_all(data, new.as_slice()).into_owned()))
            }
            Edit::Section { heading, level, new } => {
                let Ok(text) = std::str::from_utf8(data) else {
                    return (0, None);
                };
                let found = sections(text, heading, *level);
                let Some(range) = found.first().filter(|_| found.len() == 1) else {
                    return (found.len(), None);
                };
                let mut text = text.to_owned();
                // A file with CRLF line endings gets the new text with them too.
                let new = new.trim_end();
                let new = if text.contains("\r\n") {
                    new.replace("\r\n", "\n").replace('\n', "\r\n")
                } else {
                    new.to_owned()
                };
                text.replace_range(range.clone(), &new);
                (1, Some(text.into_bytes()))
            }
        }
    }
}

/// The level of a Markdown heading line (`## Name` is 2), or None for other lines.
fn heading_level(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && (rest.is_empty() || rest.starts_with([' ', '\t'])))
        .then_some(level)
}

/// The byte ranges of the sections under `heading` in `text`: from the heading line to the last
/// line that is not blank before the next heading of the same or a higher level. Lines in
/// fenced code blocks are not headings.
fn sections(text: &str, heading: &str, level: usize) -> Vec<Range<usize>> {
    let mut headings = Vec::new();
    let mut open: Option<(u8, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end();
        match (open, fence(trimmed)) {
            (None, Some((mark, len, _))) => open = Some((mark, len)),
            // A fence closes only with its own character, at least as long, and nothing after.
            (Some((mark, len)), Some((other, other_len, true)))
                if other == mark && other_len >= len =>
            {
                open = None;
            }
            (None, None) => {
                if let Some(found) = heading_level(trimmed) {
                    headings.push((offset, found, trimmed == heading));
                }
            }
            _ => {}
        }
        offset += line.len();
    }
    let mut found = Vec::new();
    for (index, &(start, _, matched)) in headings.iter().enumerate() {
        if !matched {
            continue;
        }
        let next = headings[index + 1..].iter().find(|&&(_, other, _)| other <= level);
        let end = next.map_or(text.len(), |&(next, _, _)| next);
        found.push(start..start + text[start..end].trim_end().len());
    }
    found
}

/// The fence character of a fence line, its length, and whether nothing follows it. A backtick
/// fence has no backtick after it, or the line is inline code.
fn fence(line: &str) -> Option<(u8, usize, bool)> {
    let line = line.trim_start();
    let mark = *line.as_bytes().first().filter(|&&b| b == b'`' || b == b'~')?;
    let len = line.bytes().take_while(|&b| b == mark).count();
    let rest = &line[len..];
    (len >= 3 && !(mark == b'`' && rest.contains('`'))).then_some((mark, len, rest.is_empty()))
}

/// The files the PATHs name: files as they are, the git-tracked files of a folder, and the
/// git-tracked files a glob matches. A file named twice is edited once.
fn expand(paths: &[String]) -> Result<Vec<Target>> {
    let mut targets: Vec<Target> = Vec::new();
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for path in paths {
        let (files, named) = match fs::metadata(path) {
            Ok(meta) if meta.is_file() => (vec![PathBuf::from(path)], true),
            Ok(meta) if meta.is_dir() => (tracked(path, Path::new(path), None)?, false),
            Ok(_) => return Err(usage(format!("{path}: not a file or a folder"))),
            Err(error) if error.kind() == ErrorKind::NotFound && is_glob(path) => {
                // git runs in the folder before the first part with a wildcard, so the glob is
                // looked up in the repository that holds it.
                // A part with brackets that names an existing folder, such as `app/[id]`, is that
                // folder rather than a character class.
                let parts: Vec<&str> = path.split('/').collect();
                let mut fixed = 0;
                while fixed + 1 < parts.len()
                    && (!is_glob(parts[fixed]) || Path::new(&parts[..=fixed].join("/")).is_dir())
                {
                    fixed += 1;
                }
                let dir = match parts[..fixed].join("/") {
                    dir if dir.is_empty() && path.starts_with('/') => "/".to_owned(),
                    dir if dir.is_empty() => ".".to_owned(),
                    dir => dir,
                };
                if !Path::new(&dir).is_dir() {
                    return Err(usage(format!("{path}: no files under git")));
                }
                let pattern = format!(":(glob){}", parts[fixed..].join("/"));
                (tracked(path, Path::new(&dir), Some(&pattern))?, false)
            }
            Err(error) => return Err(usage(format!("{path}: {error}"))),
        };
        for file in files {
            let key = fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
            match seen.get(&key) {
                Some(&index) => targets[index].named |= named,
                None => {
                    seen.insert(key, targets.len());
                    targets.push(Target { path: file, named });
                }
            }
        }
    }
    Ok(targets)
}

fn is_glob(path: &str) -> bool {
    path.contains(['*', '?', '['])
}

/// The regular files under git in `dir`, all of them or the ones `pathspec` names relative to
/// `dir`, as paths from the current directory. git runs in `dir`, so it uses the repository
/// that holds it. Symlinks, submodules and files deleted from the worktree are left out.
fn tracked(path: &str, dir: &Path, pathspec: Option<&str>) -> Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args(["ls-files", "-z", "--"])
        .args(pathspec)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(usage(format!("{path}: git ls-files: {}", stderr.trim())));
    }
    let files: Vec<PathBuf> = output
        .stdout
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| Path::new(OsStr::from_bytes(name)))
        .map(|name| if dir == Path::new(".") { name.to_path_buf() } else { dir.join(name) })
        .filter(|file| fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()))
        .collect();
    if files.is_empty() {
        return Err(usage(format!("{path}: no files under git")));
    }
    Ok(files)
}

/// The text of a file to edit and its stamp at the time kit read it. A file kit cannot read is
/// a bad argument, as a missing one is.
fn read(path: &Path) -> Result<(Vec<u8>, Stamp)> {
    let fail = |error: std::io::Error| usage(format!("{}: {error}", path.display()));
    let mut file = File::open(path).map_err(fail)?;
    let stamp = stamp(&file.metadata().map_err(fail)?);
    let mut data = Vec::new();
    file.read_to_end(&mut data).map_err(fail)?;
    Ok((data, stamp))
}

/// Refuses a `$name` or `${name}` in the new text that names no group of `old`: the regex crate
/// puts nothing in its place, and reads `$1_x` as the group `1_x` rather than `$1` and `_x`.
fn check_groups(old: &Regex, new: &str) -> Result<()> {
    let mut rest = new;
    while let Some(at) = rest.find('$') {
        rest = &rest[at + 1..];
        // `$$` is a dollar sign.
        if let Some(after) = rest.strip_prefix('$') {
            rest = after;
            continue;
        }
        // A bare `$` before a character that starts no name stays a dollar sign; an empty
        // `${}` names the group "" and puts nothing in its place.
        let (name, problem, bare) = match rest.strip_prefix('{') {
            Some(braced) => match braced.find('}') {
                Some(end) => {
                    let name = &braced[..end];
                    (name, format!("${{{name}}} names no group"), false)
                }
                None => continue,
            },
            None => {
                let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
                let name = &rest[..end.unwrap_or(rest.len())];
                (name, format!("${name} names no group (write ${{1}}x for group 1 and x)"), true)
            }
        };
        let known = match name.parse::<usize>() {
            Ok(index) => index < old.captures_len(),
            Err(_) if name.is_empty() => bare,
            Err(_) => old.capture_names().any(|group| group == Some(name)),
        };
        if !known {
            return Err(usage(format!("--new: {problem}")));
        }
    }
    Ok(())
}

fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|error| usage(format!("{}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mismatch in one file, or a file that cannot be written, writes no file, the ones that
    /// matched included.
    #[test]
    fn mismatch_writes_nothing() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("kit-replace-test-{}", std::process::id()));
        let locked = dir.join("locked");
        fs::create_dir_all(&locked).unwrap();
        let (a, b, c) = (dir.join("a.txt"), dir.join("b.txt"), locked.join("c.txt"));
        fs::write(&a, "old old\n").unwrap();
        fs::write(&b, "nothing here\n").unwrap();
        fs::write(&c, "old\n").unwrap();
        let target = |path: &Path| Target { path: path.to_path_buf(), named: true };
        let edit = |count| [pair("old", "new", count)];

        let (_, written, failure) = replace(&[target(&a), target(&b)], &edit(None)).unwrap();
        assert!(failure.is_some() && written == Written::None);
        let (_, written, failure) = replace(&[target(&a)], &edit(Some(3))).unwrap();
        assert!(failure.is_some() && written == Written::None);
        // The folder is read-only only for this call; root writes into it anyway, so the case
        // runs only where the folder refuses a write.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let refuses = fs::write(locked.join("probe"), "").is_err();
        let result = refuses.then(|| replace(&[target(&a), target(&c)], &edit(None)));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(locked.join("probe"));
        if let Some(result) = result {
            let (_, written, failure) = result.unwrap();
            assert!(failure.is_some() && written == Written::None);
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "old old\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "nothing here\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);

        let (_, written, failure) = replace(&[target(&a)], &edit(Some(2))).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(fs::read_to_string(&a).unwrap(), "new new\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn pair(old: &str, new: &str, count: Option<usize>) -> Pair {
        Pair::new(0, false, old.to_owned(), new.to_owned(), count, false).unwrap()
    }

    /// Pairs apply in order, each to the text the earlier ones left, and a later pair that
    /// misses leaves every file as it was, though the earlier pairs matched.
    #[test]
    fn later_pair_failure_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("kit-replace-pairs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&a, "one two\n").unwrap();
        fs::write(&b, "one\n").unwrap();
        let targets = [&a, &b].map(|path| Target { path: path.clone(), named: true });

        let pairs = [pair("one", "three", None), pair("two", "four", Some(1))];
        let (changes, written, failure) = replace(&targets, &pairs).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(changes.iter().map(|c| c.pairs.clone()).collect::<Vec<_>>(), [[1, 1], [1, 0]]);
        assert_eq!(fs::read_to_string(&a).unwrap(), "three four\n");

        let pairs = [pair("three", "five", None), pair("five four", "six", None)];
        let (_, written, failure) = replace(&targets, &pairs).unwrap();
        assert!(failure.is_some() && written == Written::None);
        assert_eq!(fs::read_to_string(&a).unwrap(), "three four\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "three\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
