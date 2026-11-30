//! `kit replace`: replaces text, a regular expression or a Markdown section in files, all or
//! nothing, without a heredoc, `sed -i` or a scratch script.

use std::borrow::Cow;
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
use clap::{ArgGroup, ArgMatches, FromArgMatches};
use memchr::memmem;
use regex::bytes::Regex;
use serde::{Deserialize, Serialize, Serializer};

use crate::output::{missing, print_json, usage};
use crate::{Ctx, img, markdown, output, slot};

mod miss;
mod span;

use span::{Needle, Span};

/// A value with its place among the values of all the text flags of the command line, so
/// `--old` and `--old-file` (or `--new` and `--new-file`) pair by the order the agent wrote
/// them in.
#[derive(Clone)]
struct Given<T> {
    at: usize,
    value: T,
}

/// The values of the text flags with their command-line places.
#[derive(Default)]
struct Placed {
    old: Vec<Given<String>>,
    old_file: Vec<Given<PathBuf>>,
    new: Vec<Given<String>>,
    new_file: Vec<Given<PathBuf>>,
    span_from: Vec<Given<String>>,
    until: Vec<Given<String>>,
    through: Vec<Given<String>>,
}

/// The arguments of `kit replace`: the flags, and where each text flag stood.
pub struct Args {
    flags: Flags,
    placed: Placed,
}

impl FromArgMatches for Args {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let flags = Flags::from_arg_matches(matches)?;
        let placed = Placed {
            old: place(matches, "old", &flags.old),
            old_file: place(matches, "old_file", &flags.old_file),
            new: place(matches, "new", &flags.new),
            new_file: place(matches, "new_file", &flags.new_file),
            span_from: place(matches, "span_from", &flags.span_from),
            until: place(matches, "until", &flags.until),
            through: place(matches, "through", &flags.through),
        };
        Ok(Args { flags, placed })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

impl clap::Args for Args {
    fn augment_args(command: clap::Command) -> clap::Command {
        Flags::augment_args(command)
    }

    fn augment_args_for_update(command: clap::Command) -> clap::Command {
        Flags::augment_args_for_update(command)
    }
}

/// The values of flag `id` with their places on the command line.
fn place<T: Clone>(matches: &ArgMatches, id: &str, values: &[T]) -> Vec<Given<T>> {
    let places = matches.indices_of(id).into_iter().flatten();
    places.zip(values).map(|(at, value)| Given { at, value: value.clone() }).collect()
}

#[derive(clap::Args)]
#[command(group(
    ArgGroup::new("target")
        .required(true)
        .multiple(true)
        .args(["old", "old_file", "section", "span_from", "pairs"])
))]
#[command(group(ArgGroup::new("put").required(true).multiple(true).args(["new", "new_file", "pairs"])))]
struct Flags {
    /// Files, folders (their files under git) or quoted globs such as 'docs/**/*.md'.
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<String>,
    /// The text to replace; repeat --old and --new for several pairs, applied in order.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    old: Vec<String>,
    /// Replace this file's text; repeatable, and mixes with --old: the n-th old text goes with
    /// the n-th new text in command-line order.
    #[arg(long, value_name = "FILE", value_parser = existing)]
    old_file: Vec<PathBuf>,
    /// Replace the Markdown section under this heading, heading included, such as '## Usage'.
    #[arg(long, value_name = "HEADING", allow_hyphen_values = true)]
    #[arg(conflicts_with_all = ["regex", "count", "old", "old_file", "span_from", "pairs"])]
    section: Option<String>,
    /// Replace a span, from the start of the first match of this anchor; --until or --through
    /// ends it.
    #[arg(long = "from", value_name = "TEXT", allow_hyphen_values = true)]
    #[arg(conflicts_with_all = ["old", "old_file", "section", "pairs"])]
    span_from: Vec<String>,
    /// End the span at the start of the first match of this anchor after --from, which stays.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    #[arg(requires = "span_from")]
    until: Vec<String>,
    /// End the span after the first match of this anchor after --from.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    #[arg(requires = "span_from")]
    through: Vec<String>,
    /// The text to put in.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    new: Vec<String>,
    /// Put in this file's text; repeatable, and mixes with --new.
    #[arg(long, value_name = "FILE", value_parser = existing)]
    new_file: Vec<PathBuf>,
    /// A TOML file of [[pair]] (or [[pairs]]) tables with old (or from and until or through),
    /// new, and optional count and regex.
    #[arg(long, value_name = "FILE", value_parser = existing)]
    #[arg(conflicts_with_all = ["old", "old_file", "new", "new_file"])]
    pairs: Option<PathBuf>,
    /// How many matches (spans) each pair finds in all files together [default: at least one
    /// in each named file, one span]; with --pairs, the count of pairs that set none.
    #[arg(long, value_name = "N")]
    count: Option<usize>,
    /// Replace every match: every span of a span call, in place of one per file; a text or
    /// regex call replaces every match without it too.
    #[arg(long, conflicts_with_all = ["count", "section", "pairs"])]
    all: bool,
    /// Read the old texts, or the anchors of a span, as regular expressions; the new text may
    /// use $1 and ${name}, except in a span. With --pairs, the default of pairs that set no regex.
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
    Section { heading: String, new: String },
    Span(Span),
}

/// What a pair looks for: a text or regex, or a span between two anchors.
enum Source {
    Old(String),
    Span { from: String, end: String, through: bool },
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
    #[serde(default, alias = "pairs")]
    pair: Vec<PairEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairEntry {
    old: Option<String>,
    from: Option<String>,
    until: Option<String>,
    through: Option<String>,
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
    /// The text kit read, kept for a named file or the first one when a pair found nothing in
    /// it, so a failure can say which anchor or text is missing and where its closest line is.
    #[serde(skip)]
    source: Option<Vec<u8>>,
    /// The pairs that found nothing in a kept file after a pair before them changed the text;
    /// the text they ran on is rebuilt only when the run fails.
    #[serde(skip)]
    missed: Vec<usize>,
    #[serde(skip)]
    stamp: Stamp,
    /// The hash of the text kit read, for a write that left the stamp as it was.
    #[serde(skip)]
    hash: u64,
}

impl Change {
    /// Why the pair at `index` found nothing in this file. A pair that ran after earlier pairs
    /// changed the text is judged on the text it ran on, rebuilt from the file as read, and the
    /// message says so; when its text is in the file as read, it also names the first pair after
    /// which the text is gone. None when kit kept no text or has no more to say.
    fn why(&self, pairs: &[Pair], index: usize) -> Option<String> {
        let source = self.source.as_deref()?;
        let edit = &pairs[index].edit;
        if !self.missed.contains(&index) {
            return edit.why(source);
        }
        let in_source = edit.found(source);
        let mut text = Cow::Borrowed(source);
        let mut changer = None;
        for (at, pair) in pairs[..index].iter().enumerate() {
            if let (_, Some(edited)) = pair.edit.apply(&text) {
                text = Cow::Owned(edited);
                if in_source && changer.is_none() && !edit.found(&text) {
                    changer = Some(at + 1);
                }
            }
        }
        let after = match index {
            1 => "pair 1".to_owned(),
            _ => format!("pairs 1-{index}"),
        };
        let own = edit.why(&text).map(|why| format!("{why} (in the text after {after})"));
        let earlier =
            changer.map(|at| format!("found in the file as read; pair {at} before it changed it"));
        match (own, earlier) {
            (Some(own), Some(earlier)) => Some(format!("{own}; {earlier}")),
            (own, earlier) => own.or(earlier),
        }
    }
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

/// The words after `kit replace` of a call with its texts as positional words, which clap
/// refused, rewritten with --old and --new: `FILE OLD NEW` when only the first word names an
/// existing file or folder, `OLD NEW PATH...` when only the words after the first two do or
/// are globs. A usage error that gives the two commands it may mean when neither fits; None
/// when the call uses a text flag, `--`, or has fewer than three positional words, so clap's
/// error stands. `command` is replace's, which tells a flag's value from a positional word.
pub fn positional(command: &clap::Command, tail: &[String]) -> Option<Result<Vec<String>>> {
    const TEXT: [&str; 7] =
        ["--old", "--old-file", "--new", "--new-file", "--from", "--pairs", "--section"];
    let text =
        |word: &String| word == "--" || TEXT.contains(&word.split('=').next().unwrap_or(word));
    if tail.iter().any(text) {
        return None;
    }
    let plain = crate::plain_words(command, tail);
    let words = plain.iter().map(|&at| tail[at].as_str()).collect::<Vec<_>>();
    let flags = tail.iter().enumerate().filter(|(at, _)| !plain.contains(at));
    let flags = flags.map(|(_, flag)| flag.clone()).collect::<Vec<_>>();
    let n = words.len();
    if n < 3 {
        return None;
    }
    // A reading runs only when it is the one possible: its paths are files that exist as
    // written (no glob, which could match files meant as text), and its texts name no path.
    // Any other call is refused with both forms, so a guess never writes a file.
    let file = |word: &&str| {
        !word.contains(['*', '?', '[']) && fs::metadata(word).is_ok_and(|meta| meta.is_file())
    };
    let text = |word: &&str| fs::metadata(word).is_err();
    let call = |paths: &[&str], old: &str, new: &str| {
        let mut call = paths.iter().map(|path| path.to_string()).collect::<Vec<_>>();
        call.extend(["--old".to_owned(), old.to_owned(), "--new".to_owned(), new.to_owned()]);
        call.extend(flags.iter().cloned());
        call
    };
    let texts_last = call(&words[..n - 2], words[n - 2], words[n - 1]);
    let texts_first = call(&words[2..], words[0], words[1]);
    if n == 3 && file(&words[0]) && text(&words[1]) && text(&words[2]) {
        return Some(Ok(texts_last));
    }
    if text(&words[0]) && text(&words[1]) && words[2..].iter().all(file) {
        return Some(Ok(texts_first));
    }
    // No reading is clear: both, for the agent to pick.
    let shown = |call: &[String]| {
        let call = call.iter().map(|word| crate::shell::word(word)).collect::<Vec<_>>();
        format!("kit replace {}", call.join(" "))
    };
    Some(Err(usage(format!(
        "kit replace takes the texts as --old and --new, after the paths: {}, or {}",
        shown(&texts_last),
        shown(&texts_first)
    ))))
}

#[derive(Serialize)]
struct Report<'a> {
    files: Vec<&'a Change>,
    total: usize,
    written: bool,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let pairs = Pair::from_args(&args)?;
    let targets = expand(&args.flags.paths)?;
    // kit replace calls on this machine take turns, so two of them on one file keep both edits.
    let _lock = slot::replace(Duration::from_secs(args.flags.timeout))?;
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
        // A failure is explained on a named file or the first one, so only they note the pairs
        // that found nothing after a pair before them changed the text.
        let keep = target.named || changes.is_empty();
        let (mut missed, mut changed) = (Vec::new(), false);
        for (index, pair) in pairs.iter().enumerate() {
            let now = text.as_deref().unwrap_or(&data);
            let (count, edited) = pair.edit.apply(now);
            if count == 0 && keep && changed {
                missed.push(index);
            }
            changed |= edited.is_some();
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
        let source = (keep && counts.contains(&0)).then_some(data);
        let pairs = counts;
        changes.push(Change {
            path,
            named,
            count,
            pairs,
            same_text,
            text,
            source,
            missed,
            stamp,
            hash,
        });
    }
    let problems: Vec<String> = pairs
        .iter()
        .enumerate()
        .filter_map(|(index, pair)| {
            let problem = mismatch(&changes, index, pairs)?;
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
/// together, else at least one match in each named file; a section or a span must be found
/// once per file, a span any number of times with --all. A text that is not found comes with
/// the closest line of the file.
fn mismatch(changes: &[Change], index: usize, pairs: &[Pair]) -> Option<String> {
    let pair = &pairs[index];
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
            ([only], true) => {
                let why = only.why(pairs, index).map_or(String::new(), |why| format!("; {why}"));
                format!("{}: {problem}{why}", only.path.display())
            }
            ([only], false) => format!("{}: {problem}", only.path.display()),
            (_, true) => {
                let first = &changes[0];
                let why = first
                    .why(pairs, index)
                    .map_or(String::new(), |why| format!("; {}: {why}", first.path.display()));
                format!("{problem}{why}")
            }
            (_, false) => format!("{problem} ({})", files.join(", ")),
        });
    }
    if let Edit::Section { heading, .. } = &pair.edit
        && let Some(change) = changes.iter().find(|change| found(change) > 1)
    {
        return Some(format!("{}: '{heading}' {} times", change.path.display(), found(change)));
    }
    if let Edit::Span(span) = &pair.edit
        && !span.all
        && let Some(change) = changes.iter().find(|change| found(change) > 1)
    {
        let path = change.path.display();
        let n = found(change);
        return Some(format!("{path}: {n} spans, one expected (--all or --count N allows more)"));
    }
    if let Some(change) = changes.iter().find(|change| change.named && found(change) == 0) {
        let path = change.path.display();
        let why = change.why(pairs, index);
        return Some(match (why, &pair.edit) {
            (Some(why), Edit::Span(_)) => format!("{path}: {why}"),
            (Some(why), _) => format!("{path}: no match; {why}"),
            (None, _) => format!("{path}: no match"),
        });
    }
    (total == 0).then(|| "no match".to_owned())
}

impl Pair {
    /// The pairs of a call: a section, the --old and --new pairs in order, the spans, or a
    /// --pairs file.
    fn from_args(args: &Args) -> Result<Vec<Pair>> {
        if let Some(path) = &args.flags.pairs {
            return Pair::from_file(path, args.flags.count, args.flags.regex);
        }
        let news = texts(&args.placed.new, &args.placed.new_file)?;
        if let Some(heading) = &args.flags.section {
            let [new] = <[String; 1]>::try_from(news)
                .map_err(|_| usage("--section takes one --new or --new-file"))?;
            let heading = heading.trim().to_owned();
            if heading_level(&heading).is_none() {
                return Err(usage(format!("--section '{heading}': not a heading like '## Name'")));
            }
            let label = format!("'{heading}'");
            return Ok(vec![Pair { edit: Edit::Section { heading, new }, count: None, label }]);
        }
        let put = &args.placed;
        let sources: Vec<Source> = if put.span_from.is_empty() {
            texts(&put.old, &put.old_file)?.into_iter().map(Source::Old).collect()
        } else {
            spans(put)?
        };
        if sources.len() != news.len() {
            let (olds, news) = (sources.len(), news.len());
            return Err(usage(format!(
                "{olds} old texts and {news} new texts: give them in pairs"
            )));
        }
        let several = sources.len() > 1;
        let pairs = sources.into_iter().zip(news).enumerate();
        let flags = &args.flags;
        pairs
            .map(|(index, (source, new))| {
                Pair::new(index, several, source, new, flags.count, flags.all, flags.regex)
            })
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
                let wrong = |problem: &str| {
                    usage(format!("{}: pair {}: {problem}", path.display(), index + 1))
                };
                let source = match (entry.old, entry.from, entry.until, entry.through) {
                    (Some(old), None, None, None) => Source::Old(old),
                    (None, Some(from), Some(end), None) => {
                        Source::Span { from, end, through: false }
                    }
                    (None, Some(from), None, Some(end)) => {
                        Source::Span { from, end, through: true }
                    }
                    (Some(_), ..) => {
                        return Err(wrong("old does not go with from, until or through"));
                    }
                    (None, None, ..) => {
                        return Err(wrong("needs old, or from with until or through"));
                    }
                    (None, Some(_), None, None) => {
                        return Err(wrong("from needs until or through"));
                    }
                    (None, Some(_), Some(_), Some(_)) => {
                        return Err(wrong("until and through do not go together"));
                    }
                };
                Pair::new(index, several, source, entry.new, count, false, regex)
            })
            .collect()
    }

    /// One text, regex or span pair; `all` lets a span pair replace every span in a file.
    /// Errors name the pair when the call has several.
    fn new(
        index: usize,
        several: bool,
        source: Source,
        new: String,
        count: Option<usize>,
        all: bool,
        regex: bool,
    ) -> Result<Pair> {
        let label = match &source {
            Source::Old(old) => name(old),
            Source::Span { from, end, .. } => format!("{}..{}", name(from), name(end)),
        };
        let fail = |problem: String| match several {
            true => usage(format!("{}: {problem}", pair_name(index, &label))),
            false => usage(problem),
        };
        let needle = |text: String, flag: &str| -> Result<Needle> {
            if text.is_empty() {
                return Err(fail(format!("{flag}: the anchor is empty")));
            }
            if !regex {
                return Ok(Needle::Text(text.into_bytes()));
            }
            Regex::new(&text)
                .map(Needle::Regex)
                .map_err(|error| fail(format!("--regex: {}", output::regex_error(error))))
        };
        let old = match source {
            Source::Old(old) => old,
            Source::Span { from, end, through } => {
                let flag = if through { "--through" } else { "--until" };
                let span = Span {
                    from: needle(from.clone(), "--from")?,
                    from_source: from,
                    until: needle(end.clone(), flag)?,
                    until_source: end,
                    through,
                    new: new.into_bytes(),
                    all,
                };
                return Ok(Pair { edit: Edit::Span(span), count, label });
            }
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

/// How a text is named in a message: its first non-blank line, quoted; a text of blank lines
/// only shows its escapes, such as "\n  ".
fn name(text: &str) -> String {
    match headline(text) {
        Some(line) => format!("'{}'", cut(line, 60)),
        None => cut(&format!("{text:?}"), 40),
    }
}

/// The first line of a text that is not blank, trimmed.
fn headline(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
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

/// The spans of a call: each --from with the --until or --through that follows it, so
/// `--from A --until B --from C --through D`; any other order is a usage error.
fn spans(put: &Placed) -> Result<Vec<Source>> {
    // Each flag of the call by its place; Some(through) for an end, None for a --from.
    let mut flags: Vec<(usize, &String, Option<bool>)> = Vec::new();
    flags.extend(put.span_from.iter().map(|given| (given.at, &given.value, None)));
    flags.extend(put.until.iter().map(|given| (given.at, &given.value, Some(false))));
    flags.extend(put.through.iter().map(|given| (given.at, &given.value, Some(true))));
    flags.sort_by_key(|flag| flag.0);
    let (froms, ends) = (put.span_from.len(), put.until.len() + put.through.len());
    if froms != ends {
        return Err(usage(format!(
            "{froms} --from and {ends} --until or --through: give them in pairs"
        )));
    }
    flags
        .chunks(2)
        .map(|pair| match pair {
            [(_, from, None), (_, end, Some(through))] => {
                Ok(Source::Span { from: (*from).clone(), end: (*end).clone(), through: *through })
            }
            _ => Err(usage(
                "give each --from before its --until or --through, as in \
                 --from A --until B --from C --through D",
            )),
        })
        .collect()
}

/// The texts of one side of the pairs, in command-line order: the --old (or --new) values
/// and the texts of the --old-file (or --new-file) files, mixed as they were written.
fn texts(values: &[Given<String>], files: &[Given<PathBuf>]) -> Result<Vec<String>> {
    let mut all: Vec<(usize, Result<String>)> =
        values.iter().map(|given| (given.at, Ok(given.value.clone()))).collect();
    all.extend(files.iter().map(|given| (given.at, read_text(&given.value))));
    all.sort_by_key(|(at, _)| *at);
    all.into_iter().map(|(_, text)| text).collect()
}

impl Edit {
    /// Why this edit finds nothing in `data`: the anchor or text that is not there and its
    /// closest line. None when it has no more to say than "no match".
    fn why(&self, data: &[u8]) -> Option<String> {
        match self {
            Edit::Text { old, .. } => {
                let old = String::from_utf8_lossy(old);
                Some(miss::closest_line("old text", &old, data, 0))
            }
            Edit::Span(span) => Some(span.explain(data)),
            Edit::Regex { .. } | Edit::Section { .. } => None,
        }
    }

    /// Whether this edit finds anything in `data`, without building the edited text.
    fn found(&self, data: &[u8]) -> bool {
        match self {
            Edit::Text { old, .. } => memmem::find(data, old).is_some(),
            Edit::Regex { old, .. } => old.is_match(data),
            Edit::Span(span) => span.found(data),
            Edit::Section { heading, .. } => std::str::from_utf8(data)
                .is_ok_and(|text| markdown::outline(text).iter().any(|at| at.named(heading))),
        }
    }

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
            Edit::Span(span) => span.apply(data),
            Edit::Section { heading, new } => {
                let Ok(text) = std::str::from_utf8(data) else {
                    return (0, None);
                };
                let found: Vec<Range<usize>> = markdown::outline(text)
                    .into_iter()
                    .filter(|found| found.named(heading))
                    .map(|found| found.start..found.end)
                    .collect();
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

/// The files the PATHs name: files as they are, the git-tracked files of a folder, and the
/// git-tracked files a glob matches. A file named twice is edited once.
fn expand(paths: &[String]) -> Result<Vec<Target>> {
    let mut targets: Vec<Target> = Vec::new();
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for path in paths {
        let (files, named) = match fs::metadata(path) {
            Ok(meta) if meta.is_file() => (vec![PathBuf::from(path)], true),
            Ok(meta) if meta.is_dir() => (tracked(path, Path::new(path), &[])?, false),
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
                // git's `:(glob)` takes no braces, so a glob with `{` becomes one pathspec per
                // alternate, `{,x}` included, all for one git call; git judges each of them.
                let glob = parts[fixed..].join("/");
                let globs = match glob.contains('{') {
                    true => alternates(&glob).map_err(|error| usage(format!("{path}: {error}")))?,
                    false => vec![glob.clone()],
                };
                let globs: Vec<String> = globs.iter().map(|glob| tidy(glob)).collect();
                if globs.iter().any(|glob| glob.is_empty() || glob.starts_with('/')) {
                    return Err(usage(rooted(path, &parts[..fixed].join("/"), &glob, &globs)));
                }
                let mut specs: Vec<String> = Vec::new();
                for glob in globs {
                    let spec = format!(":(glob){glob}");
                    if !specs.contains(&spec) {
                        specs.push(spec);
                    }
                }
                (tracked(path, Path::new(&dir), &specs)?, false)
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
    path.contains(['*', '?', '[', '{'])
}

/// The globs without braces that a glob with them stands for, in order:
/// `vite{,.studio}.config.ts` is `vite.config.ts` and `vite.studio.config.ts`. Braces nest; a
/// backslash and a `[...]` class keep what they hold, and a `}` outside braces is a literal,
/// as in git. A `{` left open is an error.
fn alternates(glob: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = glob.chars().collect();
    sequence(&chars, &mut 0, false)
}

/// An alternate with repeated `/` collapsed into one.
fn tidy(glob: &str) -> String {
    let mut tidy = String::with_capacity(glob.len());
    for c in glob.chars() {
        if c != '/' || !tidy.ends_with('/') {
            tidy.push(c);
        }
    }
    tidy
}

/// The usage error for a brace glob with an alternate that is empty or starts with `/`. When
/// the `/` comes only from empty alternates, as in `{,src}/*.ts`, it names the form that
/// means the same files: `{*.ts,src/*.ts}`.
fn rooted(path: &str, dir: &str, glob: &str, globs: &[String]) -> String {
    let error = format!("{path}: brace alternates must be relative paths");
    let written_rooted = glob.contains("{/") || glob.contains(",/");
    let odd = |glob: &String| glob.is_empty() || glob.contains([',', '{', '}', '\\']);
    if written_rooted || globs.iter().any(odd) {
        return error;
    }
    let mut relative: Vec<&str> = Vec::new();
    for glob in globs {
        let glob = glob.trim_start_matches('/');
        if !glob.is_empty() && !relative.contains(&glob) {
            relative.push(glob);
        }
    }
    let braces = format!("{{{}}}", relative.join(","));
    let form = match dir {
        "" => braces,
        dir => format!("{dir}/{braces}"),
    };
    format!("{error}; use '{form}'")
}

/// The expansions of `chars` from `at` to the end, or inside braces (`nested`) to the `,` or
/// `}` that ends the alternate, which stays unread.
fn sequence(chars: &[char], at: &mut usize, nested: bool) -> Result<Vec<String>, String> {
    let mut heads = vec![String::new()];
    let push = |heads: &mut Vec<String>, text: &[char]| {
        for head in heads.iter_mut() {
            head.extend(text);
        }
    };
    while let Some(&c) = chars.get(*at) {
        match c {
            ',' | '}' if nested => break,
            '\\' => {
                let end = (*at + 2).min(chars.len());
                push(&mut heads, &chars[*at..end]);
                *at = end;
            }
            '[' => {
                // A class runs to the first `]` after its first character, `!` or `^` aside.
                let mut end = *at + 1;
                if matches!(chars.get(end), Some('!' | '^')) {
                    end += 1;
                }
                end += 1;
                while end < chars.len() && chars[end] != ']' {
                    end += 1;
                }
                let end = (end + 1).min(chars.len());
                push(&mut heads, &chars[*at..end]);
                *at = end;
            }
            '{' => {
                *at += 1;
                let mut options = sequence(chars, at, true)?;
                while chars.get(*at) == Some(&',') {
                    *at += 1;
                    options.extend(sequence(chars, at, true)?);
                }
                if chars.get(*at) != Some(&'}') {
                    return Err("a '{' without its '}'".to_owned());
                }
                *at += 1;
                heads = heads
                    .iter()
                    .flat_map(|head| options.iter().map(move |option| format!("{head}{option}")))
                    .collect();
            }
            c => {
                push(&mut heads, &[c]);
                *at += 1;
            }
        }
    }
    Ok(heads)
}

/// The regular files under git in `dir`, all of them or the ones `pathspecs` name relative to
/// `dir`, as paths from the current directory. git runs in `dir`, so it uses the repository
/// that holds it. Symlinks, submodules and files deleted from the worktree are left out.
fn tracked(path: &str, dir: &Path, pathspecs: &[String]) -> Result<Vec<PathBuf>> {
    let output = Command::new("git")
        .args(["ls-files", "-z", "--"])
        .args(pathspecs)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(crate::output::foreign_usage(format!("{path}: git ls-files"), stderr.trim()));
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

/// Accepts an --old-file, --new-file or --pairs file that exists, so clap reports a missing
/// one, with its path in clap's own words, before kit's own checks of the call.
fn existing(value: &str) -> Result<PathBuf, String> {
    fs::metadata(value).map(|_| PathBuf::from(value)).map_err(|error| error.to_string())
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

    /// An old text with a glob character and a PATH that does not exist is refused, instead of
    /// read as FILE OLD NEW, which would expand the old text over files and write them.
    #[test]
    fn glob_old_text_is_no_file() {
        let dir = std::env::temp_dir().join(format!("kit-replace-glob-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (file, notes) = (dir.join("foo1.txt"), dir.join("notes.md"));
        fs::write(&file, "bar\n").unwrap();
        let command = clap::Command::new("replace");
        let old = dir.join("foo*").display().to_string();
        let tail = [old, "bar".to_owned(), notes.display().to_string()];
        assert!(positional(&command, &tail).unwrap().is_err());
        fs::write(&notes, "").unwrap();
        let call = positional(&command, &tail).unwrap().unwrap();
        assert_eq!(call[..3], [tail[2].clone(), "--old".to_owned(), tail[0].clone()]);
        // A glob is never taken as a path: it could match the file meant as text.
        fs::write(dir.join("a1"), "x\n").unwrap();
        let glob = |name: &str| dir.join(name).display().to_string();
        let tail = [glob("src*.rs"), "x".to_owned(), glob("a[0-9]")];
        assert!(positional(&command, &tail).unwrap().is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    fn pair(old: &str, new: &str, count: Option<usize>) -> Pair {
        Pair::new(0, false, Source::Old(old.to_owned()), new.to_owned(), count, false, false)
            .unwrap()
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

    /// A pair that misses because a pair before it consumed its text says so, instead of
    /// pointing at a closest line as if the text were missing from the file as read.
    #[test]
    fn miss_diagnosed_on_text_pair_ran_on() {
        let dir = std::env::temp_dir().join(format!("kit-replace-miss-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        fs::write(&a, "let a = alpha;\nlet b = 1;\n").unwrap();
        let targets = [Target { path: a.clone(), named: true }];

        let pairs = [pair("alpha", "omega", None), pair("let a = alpha;", "x", None)];
        let (_, written, failure) = replace(&targets, &pairs).unwrap();
        assert!(written == Written::None);
        let message = format!("{:#}", failure.unwrap());
        let hint = "no match; closest line 1: \"let a = omega;\" (in the text after pair 1); \
                    found in the file as read; pair 1 before it changed it";
        assert!(message.contains(hint), "{message}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "let a = alpha;\nlet b = 1;\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn span(from: &str, end: &str, through: bool, new: &str, count: Option<usize>) -> Pair {
        let source = Source::Span { from: from.to_owned(), end: end.to_owned(), through };
        Pair::new(0, false, source, new.to_owned(), count, false, false).unwrap()
    }

    /// A span missing from one of two files writes neither, and the error names the anchor,
    /// the file and the closest line; a call where both files hold the span replaces it.
    #[test]
    fn span_miss_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("kit-replace-span-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&a, "x\ndef one():\n    1\ndef two():\n    2\n").unwrap();
        fs::write(&b, "x\ndef one():\n    1\n").unwrap();
        let targets = [&a, &b].map(|path| Target { path: path.clone(), named: true });

        let pairs = [span("def one", "def two", false, "def uno():\n    0\n", None)];
        let (_, written, failure) = replace(&targets, &pairs).unwrap();
        assert!(written == Written::None);
        let message = format!("{:#}", failure.unwrap());
        assert!(message.contains("b.txt: --until 'def two' not found"), "{message}");
        fs::write(&b, "x\ndef  one():\n    1\ndef two():\n").unwrap();
        let pairs = [span("def one():", "def two", false, "", None)];
        let (_, _, failure) = replace(&targets, &pairs).unwrap();
        let message = format!("{:#}", failure.unwrap());
        assert!(message.contains("b.txt: --from 'def one():' not found; closest line 2:"));
        assert!(message.contains("(only the spacing differs)"), "{message}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "x\ndef one():\n    1\ndef two():\n    2\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "x\ndef  one():\n    1\ndef two():\n");

        // Without b.txt the span goes; the second anchor stays, or goes with --through.
        let one = [Target { path: a.clone(), named: true }];
        let pairs = [span("def one", "def two", false, "def uno():\n    0\n", None)];
        let (_, written, failure) = replace(&one, &pairs).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(fs::read_to_string(&a).unwrap(), "x\ndef uno():\n    0\ndef two():\n    2\n");
        let pairs = [span("def uno", "    0\n", true, "", None)];
        replace(&one, &pairs).unwrap();
        assert_eq!(fs::read_to_string(&a).unwrap(), "x\ndef two():\n    2\n");

        // Two spans in one file: refused as one per file, both replaced with --all.
        fs::write(&a, "<a>1</a>\n<a>2</a>\n").unwrap();
        let (_, written, failure) = replace(&one, &[span("<a>", "</a>", true, "-", None)]).unwrap();
        assert!(failure.is_some() && written == Written::None);
        let source = Source::Span { from: "<a>".to_owned(), end: "</a>".to_owned(), through: true };
        let all = Pair::new(0, false, source, "-".to_owned(), None, true, false).unwrap();
        let (_, written, failure) = replace(&one, &[all]).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(fs::read_to_string(&a).unwrap(), "-\n-\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A PATH glob with braces, an empty alternate inside a name included, edits the files under
    /// git it matches and no other; an alternate that would start with `/` exits 2 with the
    /// relative form, a `{` left open exits 2 and a lone `}` is a literal.
    #[test]
    fn brace_glob_edits_matching_files() {
        /// Removes the fixture folder when the test ends, passed or failed.
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let unique =
            format!("kit-replace-brace-{}-{}", std::process::id(), nanos.unwrap().as_nanos());
        let fixture = Fixture(std::env::temp_dir().join(unique));
        let dir = fixture.0.clone();
        let front = dir.join("frontend");
        fs::create_dir_all(&front).unwrap();
        for folder in ["src", "lib"] {
            fs::create_dir_all(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join("x.ts"), "b\n").unwrap();
        }
        fs::write(dir.join("x.ts"), "b\n").unwrap();
        let names = ["vite.config.ts", "vite.studio.config.ts", "vite.other.config.ts"];
        for name in names {
            fs::write(front.join(name), "b\n").unwrap();
        }
        let git = |args: &[&str]| {
            let status = Command::new("git").args(args).current_dir(&dir).output().unwrap();
            assert!(status.status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        let glob = front.join("vite{,.studio}.config.ts").display().to_string();
        let targets = expand(&[glob]).unwrap();
        let (_, written, failure) = replace(&targets, &[pair("b", "c", None)]).unwrap();
        assert!(failure.is_none() && written == Written::All);
        let text = |name: &str| fs::read_to_string(front.join(name)).unwrap();
        assert_eq!([text(names[0]), text(names[1]), text(names[2])], ["c\n", "c\n", "b\n"]);

        let glob = dir.join("{,src}/*.ts").display().to_string();
        let error = expand(&[glob]).err().unwrap().to_string();
        let form = dir.join("{*.ts,src/*.ts}").display().to_string();
        assert!(error.contains(&format!("use '{form}'")), "{error}");
        let text = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!([text("x.ts"), text("src/x.ts"), text("lib/x.ts")], ["b\n", "b\n", "b\n"]);

        let glob = dir.join("{src,lib/*.ts").display().to_string();
        assert!(expand(&[glob]).is_err());
        fs::write(dir.join("src").join("a}.ts"), "b\n").unwrap();
        git(&["add", "."]);
        let glob = dir.join("{src,lib}/a}.ts").display().to_string();
        let targets = expand(&[glob]).unwrap();
        assert_eq!(targets.len(), 1);
    }
}
