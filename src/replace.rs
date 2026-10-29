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
use serde::{Serialize, Serializer};

use crate::output::{missing, print_json, usage};
use crate::{Ctx, img, slot};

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
    #[serde(skip)]
    text: Vec<u8>,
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
    let edit = Edit::from_args(&args)?;
    let targets = expand(&args.paths)?;
    // kit replace calls on this machine take turns, so two of them on one file keep both edits.
    let _lock = slot::replace(Duration::from_secs(args.timeout))?;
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
        let (data, stamp) = read(&target.path)?;
        if matches!(edit, Edit::Section { .. })
            && target.named
            && std::str::from_utf8(&data).is_err()
        {
            return Err(usage(format!(
                "{}: not UTF-8 text, so no sections",
                target.path.display()
            )));
        }
        let hash = hash(&data);
        let (count, text) = edit.apply(data);
        let path = target.path.clone();
        changes.push(Change { path, named: target.named, count, text, stamp, hash });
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
    // Another program may have written a file since kit read it; its edit would be lost.
    let written: Vec<&Change> = changes.iter().filter(|change| change.count > 0).collect();
    if let Some(change) = written.iter().find(|change| !unchanged(change, true)) {
        let error = anyhow!("nothing written: {} changed while kit ran", change.path.display());
        return Ok((changes, Written::None, Some(error)));
    }
    // The stamp is checked once more right before each rename, which takes far less time than
    // reading every file again.
    let mut failure = None;
    for (index, (file, change)) in staged.into_iter().zip(&written).enumerate() {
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
        if !args.regex {
            return Ok(Edit::Text { old: old.into_bytes(), new: new.into_bytes() });
        }
        let old = Regex::new(&old).map_err(|error| usage(format!("--regex: {error}")))?;
        check_groups(&old, &new)?;
        Ok(Edit::Regex { old, new: new.into_bytes() })
    }

    /// The number of matches in `data` and the text with them replaced.
    fn apply(&self, data: Vec<u8>) -> (usize, Vec<u8>) {
        match self {
            // Only the files that change keep their text until the write.
            Edit::Text { old, new } => {
                let found: Vec<usize> = memmem::find_iter(&data, old).collect();
                if found.is_empty() {
                    return (0, Vec::new());
                }
                let mut text = Vec::with_capacity(data.len() + found.len() * new.len());
                let mut last = 0;
                for &start in &found {
                    text.extend_from_slice(&data[last..start]);
                    text.extend_from_slice(new);
                    last = start + old.len();
                }
                text.extend_from_slice(&data[last..]);
                (found.len(), text)
            }
            Edit::Regex { old, new } => {
                let count = old.find_iter(&data).count();
                if count == 0 {
                    return (0, Vec::new());
                }
                (count, old.replace_all(&data, new.as_slice()).into_owned())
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
                // A file with CRLF line endings gets the new text with them too.
                let new = new.trim_end();
                let new = if text.contains("\r\n") {
                    new.replace("\r\n", "\n").replace('\n', "\r\n")
                } else {
                    new.to_owned()
                };
                text.replace_range(range.clone(), &new);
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
        let edit = |old: &str| Edit::Text { old: old.as_bytes().to_vec(), new: b"new".to_vec() };

        let (_, written, failure) = replace(&[target(&a), target(&b)], &edit("old"), None).unwrap();
        assert!(failure.is_some() && written == Written::None);
        let (_, written, failure) = replace(&[target(&a)], &edit("old"), Some(3)).unwrap();
        assert!(failure.is_some() && written == Written::None);
        // The folder is read-only only for this call; root writes into it anyway, so the case
        // runs only where the folder refuses a write.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        let refuses = fs::write(locked.join("probe"), "").is_err();
        let result = refuses.then(|| replace(&[target(&a), target(&c)], &edit("old"), None));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_file(locked.join("probe"));
        if let Some(result) = result {
            let (_, written, failure) = result.unwrap();
            assert!(failure.is_some() && written == Written::None);
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "old old\n");
        assert_eq!(fs::read_to_string(&b).unwrap(), "nothing here\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);

        let (_, written, failure) = replace(&[target(&a)], &edit("old"), Some(2)).unwrap();
        assert!(failure.is_none() && written == Written::All);
        assert_eq!(fs::read_to_string(&a).unwrap(), "new new\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
