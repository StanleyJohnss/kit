//! `kit replace`: replaces text, a regular expression or a Markdown section in files, all or
//! nothing, without a heredoc, `sed -i` or a scratch script.

use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow};
use clap::ArgGroup;
use regex::bytes::{NoExpand, Regex};
use serde::Serialize;

use crate::Ctx;
use crate::img;
use crate::output::{missing, print_json, usage};

#[derive(clap::Args)]
#[command(group(ArgGroup::new("from").required(true).args(["old", "old_file", "section"])))]
#[command(group(ArgGroup::new("to").required(true).args(["new", "new_file"])))]
pub struct Args {
    /// Files, folders (their files under git) or quoted globs such as 'docs/**/*.md'.
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<String>,
    /// The text to replace.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    old: Option<String>,
    /// Replace this file's text.
    #[arg(long, value_name = "FILE")]
    old_file: Option<PathBuf>,
    /// Replace the Markdown section under this heading, heading included, such as '## Usage'.
    #[arg(long, value_name = "HEADING", allow_hyphen_values = true)]
    #[arg(conflicts_with_all = ["regex", "count"])]
    section: Option<String>,
    /// The text to put in.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    new: Option<String>,
    /// Put in this file's text.
    #[arg(long, value_name = "FILE")]
    new_file: Option<PathBuf>,
    /// How many matches all files hold together [default: at least one in each named file].
    #[arg(long, value_name = "N")]
    count: Option<usize>,
    /// Read the old text as a regular expression; the new text may use $1 and ${name}.
    #[arg(long)]
    regex: bool,
}

/// What to find and what to put in its place.
enum Edit {
    Text { old: Regex, new: Vec<u8>, expand: bool },
    Section { heading: String, level: usize, new: String },
}

/// A file to edit; `named` when a PATH named it rather than a folder or a glob.
struct Target {
    path: PathBuf,
    named: bool,
}

#[derive(Serialize)]
struct Change {
    path: PathBuf,
    #[serde(skip)]
    named: bool,
    count: usize,
    #[serde(skip)]
    text: Vec<u8>,
}

#[derive(Serialize)]
struct Report<'a> {
    files: Vec<&'a Change>,
    total: usize,
    written: bool,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let edit = Edit::from_args(&args)?;
    let targets = expand(&args.paths)?;
    let (changes, written, failure) = replace(&targets, &edit, args.count)?;
    // On a mismatch the named files show with their zeros, so the agent sees which one missed.
    // After a failed rename only the files already written show.
    let shown: Vec<&Change> = match written {
        Written::Some(files) => {
            changes.iter().filter(|change| change.count > 0).take(files).collect()
        }
        _ => changes
            .iter()
            .filter(|change| change.count > 0 || (failure.is_some() && change.named))
            .collect(),
    };
    let total = shown.iter().map(|change| change.count).sum();
    let written = written != Written::None;
    if ctx.json {
        print_json(&Report { files: shown, total, written })?;
    } else {
        for change in &shown {
            println!("{}: {}", change.path.display(), change.count);
        }
        let files = shown.iter().filter(|change| change.count > 0).count();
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

/// Reads every target and applies `edit` in memory, then writes the changed files only when
/// the counts are as expected: each to a temporary file first, and only when all of them are
/// written, renames them over the files. Returns the changes, what was written and the error
/// that stopped the run, if any.
fn replace(
    targets: &[Target],
    edit: &Edit,
    expected: Option<usize>,
) -> Result<(Vec<Change>, Written, Option<anyhow::Error>)> {
    let mut changes = Vec::new();
    for target in targets {
        let data =
            fs::read(&target.path).with_context(|| format!("reading {}", target.path.display()))?;
        let (count, text) = edit.apply(data);
        changes.push(Change { path: target.path.clone(), named: target.named, count, text });
    }
    if let Some(problem) = mismatch(&changes, edit, expected) {
        return Ok((changes, Written::None, Some(anyhow!("nothing written: {problem}"))));
    }
    let mut staged = Vec::new();
    for change in changes.iter().filter(|change| change.count > 0) {
        match img::stage_file(&change.path, |mut file| Ok(file.write_all(&change.text)?)) {
            Ok(file) => staged.push(file),
            // Dropping the staged files removes their temporary files.
            Err(error) => {
                return Ok((changes, Written::None, Some(error.context("nothing written"))));
            }
        }
    }
    for (index, file) in staged.into_iter().enumerate() {
        if let Err(error) = file.commit() {
            // A failed first rename leaves every file as it was.
            if index == 0 {
                return Ok((changes, Written::None, Some(error.context("nothing written"))));
            }
            let error = error.context("the files listed above were written, the rest were not");
            return Ok((changes, Written::Some(index), Some(error)));
        }
    }
    Ok((changes, Written::All, None))
}

/// What breaks the all-or-nothing rule: `--count` for all files together, else at least one
/// match in each named file; a section must be found once per file.
fn mismatch(changes: &[Change], edit: &Edit, expected: Option<usize>) -> Option<String> {
    let total: usize = changes.iter().map(|change| change.count).sum();
    if let Some(expected) = expected {
        return (total != expected).then(|| format!("expected {expected} matches, found {total}"));
    }
    if let Edit::Section { heading, .. } = edit
        && let Some(change) = changes.iter().find(|change| change.count > 1)
    {
        return Some(format!("{}: '{heading}' {} times", change.path.display(), change.count));
    }
    if let Some(change) = changes.iter().find(|change| change.named && change.count == 0) {
        return Some(format!("{}: no match", change.path.display()));
    }
    (total == 0).then(|| "no match".to_owned())
}

impl Edit {
    fn from_args(args: &Args) -> Result<Edit> {
        let new = match (&args.new, &args.new_file) {
            (Some(text), _) => text.clone(),
            (None, Some(path)) => read_text(path)?,
            (None, None) => unreachable!("clap requires --new or --new-file"),
        };
        if let Some(heading) = &args.section {
            let heading = heading.trim().to_owned();
            let Some(level) = heading_level(&heading) else {
                return Err(usage(format!("--section '{heading}': not a heading like '## Name'")));
            };
            return Ok(Edit::Section { heading, level, new });
        }
        let old = match (&args.old, &args.old_file) {
            (Some(text), _) => text.clone(),
            (None, Some(path)) => read_text(path)?,
            (None, None) => unreachable!("clap requires --old, --old-file or --section"),
        };
        if old.is_empty() {
            return Err(usage("the old text is empty"));
        }
        let pattern = if args.regex { old } else { regex::escape(&old) };
        let old = Regex::new(&pattern).map_err(|error| usage(format!("--regex: {error}")))?;
        Ok(Edit::Text { old, new: new.into_bytes(), expand: args.regex })
    }

    /// The number of matches in `data` and the text with them replaced.
    fn apply(&self, data: Vec<u8>) -> (usize, Vec<u8>) {
        match self {
            Edit::Text { old, new, expand } => {
                let count = old.find_iter(&data).count();
                // Only the files that change keep their text until the write.
                if count == 0 {
                    return (0, Vec::new());
                }
                let text = if *expand {
                    old.replace_all(&data, new.as_slice())
                } else {
                    old.replace_all(&data, NoExpand(new))
                };
                (count, text.into_owned())
            }
            Edit::Section { heading, level, new } => {
                let Ok(text) = String::from_utf8(data) else {
                    return (0, Vec::new());
                };
                let found = sections(&text, heading, *level);
                let Some(range) = found.first().filter(|_| found.len() == 1) else {
                    return (found.len(), Vec::new());
                };
                let mut text = text;
                text.replace_range(range.clone(), new.trim_end());
                (1, text.into_bytes())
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
                let parts: Vec<&str> = path.split('/').collect();
                let fixed = parts.iter().position(|part| is_glob(part)).unwrap_or(0);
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
    let files: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(|name| if dir == Path::new(".") { PathBuf::from(name) } else { dir.join(name) })
        .filter(|file| fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()))
        .collect();
    if files.is_empty() {
        return Err(usage(format!("{path}: no files under git")));
    }
    Ok(files)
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
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let target = |path: &Path| Target { path: path.to_path_buf(), named: true };
        let edit = |old: &str| Edit::Text {
            old: Regex::new(&regex::escape(old)).unwrap(),
            new: b"new".to_vec(),
            expand: false,
        };

        let (_, written, failure) = replace(&[target(&a), target(&b)], &edit("old"), None).unwrap();
        assert!(failure.is_some() && written == Written::None);
        let (_, written, failure) = replace(&[target(&a)], &edit("old"), Some(3)).unwrap();
        assert!(failure.is_some() && written == Written::None);
        let (_, written, failure) = replace(&[target(&a), target(&c)], &edit("old"), None).unwrap();
        assert!(failure.is_some() && written == Written::None);
        assert_eq!(fs::read_to_string(&a).unwrap(), "old old\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "nothing here\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);

        let (_, written, failure) = replace(&[target(&a)], &edit("old"), Some(2)).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(fs::read_to_string(&a).unwrap(), "new new\n");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
