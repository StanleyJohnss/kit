//! `kit docs`: finds and prints the parts of a project's Markdown docs an agent needs, by the
//! sections Gitea shows. It only reads.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::Result;
use globset::GlobSet;
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::markdown::{self, Heading};
use crate::output::{missing, print_json, usage};
use crate::project::{absolute, home};

mod check;
mod find;
mod refs;
pub(crate) use refs::{anchor_at, heading_ref, titled};
mod rules;
mod show;
pub(crate) use show::quote;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print sections, lines or files of the docs by a link's target, an anchor, a heading or
    /// line numbers.
    Show(show::ShowArgs),
    /// Find the sections that hold every word of a query, best first.
    #[command(alias = "search")]
    Find(find::FindArgs),
    /// Print the doc sections that `[[docs.rule]]` in kit.toml ties to changed files or PATHs.
    #[command(name = "for")]
    For(rules::ForArgs),
    /// Check the docs' relative links and anchors, the `[[docs.rule]]`s and the size limits.
    Check(check::CheckArgs),
    /// Print the map of the docs: each file, its headings, their refs, lines and sizes.
    Toc(TocArgs),
}

/// What the commands share.
#[derive(clap::Args)]
pub struct Common {
    /// Read the docs as they are in this commit, such as origin/main, instead of the working
    /// tree.
    #[arg(long, value_name = "REF")]
    at: Option<String>,
    /// Stop the text at N bytes (0 for all); sections over it are marked in maps.
    #[arg(long, value_name = "N", default_value_t = LIMIT)]
    max_bytes: u64,
}

/// The default limit: most sections fit, and it stays well under what Claude Code and Codex
/// pass to the model from one command.
pub(crate) const LIMIT: u64 = 16_384;

/// The longest anchor a map prints.
const LONG: usize = 48;

#[derive(clap::Args)]
pub struct TocArgs {
    /// Markdown files or folders [default: the project's docs].
    #[arg(value_name = "PATH")]
    paths: Vec<String>,
    /// The deepest heading level to list [default: 2, all for a file].
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(1..=6))]
    depth: Option<u8>,
    #[command(flatten)]
    common: Common,
}

/// `[docs]` in kit.toml.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocsConfig {
    /// The files and folders that hold the docs, from the project root.
    paths: Option<Vec<String>>,
    /// Globs of paths, from the project root, that searches, maps and checks leave out.
    #[serde(default)]
    exclude: Vec<String>,
    /// The bytes a doc may have, for `check`: one number, or a table of globs to numbers in
    /// which the first glob that matches counts.
    max_file: Option<MaxFile>,
    /// The bytes a section's own text may have, for `check`.
    max_section: Option<u64>,
    /// The sections that apply to changes of paths, for `for`.
    #[serde(default)]
    rule: Vec<Rule>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaxFile {
    All(u64),
    By(toml::Table),
}

/// `[[docs.rule]]`: a section, the path globs whose changes it applies to, and a note.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    section: toml::Spanned<String>,
    paths: Vec<toml::Spanned<String>>,
    note: Option<String>,
}

/// The docs a project has without `[docs] paths`.
const DEFAULT_PATHS: [&str; 4] = ["AGENTS.md", "CLAUDE.md", "README.md", "docs"];

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Show(args) => show::run(ctx, args),
        Command::Find(args) => find::run(ctx, args),
        Command::For(args) => rules::run(ctx, args),
        Command::Check(args) => check::run(ctx, args),
        Command::Toc(args) => toc(ctx, args),
    }
}

/// Where the docs are read from: the project, its commit or the working tree, and its
/// exclusions.
pub struct Docs {
    /// The project root, or the current directory outside a project.
    root: PathBuf,
    /// Where kit looked for the project, which `--project` may have moved from `cwd`.
    start: PathBuf,
    cwd: PathBuf,
    git: bool,
    /// The commit `--at` names, as given and as a SHA.
    at: Option<(String, String)>,
    paths: Vec<String>,
    exclude: GlobSet,
    limit: u64,
}

/// A Markdown file read whole, with its outline.
pub struct Doc {
    /// The path kit prints and refs use: from the project root, or else from `~` or `/`.
    pub path: String,
    pub text: String,
    pub headings: Vec<Heading>,
}

/// A file or folder a PATH names.
enum Place {
    File(Loc),
    Folder(Loc),
}

/// What a PATH names: one file or folder, several docs that end with it, or none, with the
/// closest docs.
enum Lookup {
    Found(Place),
    Several(Vec<String>),
    Missing(Vec<String>),
}

/// Where a file or folder is: from the project root inside it, or an absolute path.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Loc {
    Rel(String),
    Abs(PathBuf),
}

impl Docs {
    pub fn new(ctx: &Ctx, common: &Common) -> Result<Docs> {
        let cwd = std::env::current_dir()?;
        let (root, git, config) = match &ctx.project {
            Some(project) => (project.root.clone(), project.git, Some(&project.config.docs)),
            None => (cwd.clone(), false, None),
        };
        let paths = config.and_then(|config| config.paths.clone());
        let paths = paths.unwrap_or_else(|| DEFAULT_PATHS.map(str::to_owned).to_vec());
        let exclude = config.map_or(&[][..], |config| &config.exclude[..]);
        let mut patterns = Vec::new();
        for pattern in exclude {
            let pattern = pattern.trim_end_matches('/');
            patterns.extend([pattern.to_owned(), format!("{pattern}/**")]);
        }
        let exclude = crate::test::glob_set(&patterns)
            .map_err(|error| usage(format!("[docs] exclude: {error}")))?;
        let mut docs = Docs {
            root,
            start: ctx.start.clone(),
            cwd,
            git,
            at: None,
            paths,
            exclude,
            // 0 means all, as in `kit issue show`.
            limit: if common.max_bytes == 0 { u64::MAX } else { common.max_bytes },
        };
        if let Some(at) = &common.at {
            if !git {
                return Err(usage(format!("--at {at}: the project is not in git")));
            }
            let sha = docs.git(&["rev-parse", "--verify", "--quiet", &format!("{at}^{{commit}}")]);
            let sha = sha.map_err(|_| usage(format!("--at {at}: no such commit")))?;
            docs.at = Some((at.clone(), String::from_utf8_lossy(&sha).trim().to_owned()));
        }
        Ok(docs)
    }

    /// The project's docs: the Markdown files `[docs] paths` names, without what git ignores
    /// or `exclude` leaves out, untracked files included; in config order, sorted per entry.
    pub fn listed(&self) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        for path in &self.paths {
            for file in self.markdown_under(path)? {
                if seen.insert(file.clone()) {
                    files.push(file);
                }
            }
        }
        Ok(files)
    }

    /// The Markdown files at or under `path`, from the project root, without excluded ones.
    fn markdown_under(&self, path: &str) -> Result<Vec<String>> {
        let mut files = self.files_under(path)?;
        // A name with a line break would split `git cat-file --batch`'s requests.
        files.retain(|file| {
            is_markdown(file) && !file.contains('\n') && !self.exclude.is_match(file)
        });
        Ok(files)
    }

    /// Every path of the project, as git lists them, symlinks and submodules included, for
    /// the masks of `[[docs.rule]]`.
    fn all_files(&self) -> Result<Vec<String>> {
        self.listing(".", true)
    }

    /// The files at or under `path`, from the project root: tracked and untracked ones git
    /// does not ignore, or those of `--at`'s commit, or outside git the ones on disk; without
    /// symlinks and submodules.
    fn files_under(&self, path: &str) -> Result<Vec<String>> {
        self.listing(path, false)
    }

    /// The paths `files_under` lists, with `all` symlinks and submodules too.
    fn listing(&self, path: &str, all: bool) -> Result<Vec<String>> {
        let sha = self.at.as_ref().map(|(_, sha)| sha.as_str());
        match sha.is_some() || self.git {
            true => {
                let files = git_files(&self.root, sha, path, all)?;
                Ok(files.into_iter().map(|(path, _)| path).collect())
            }
            false => {
                let mut files = walk(&self.root, &self.root.join(path));
                files.sort();
                Ok(files)
            }
        }
    }

    /// The file or folder `arg` names: from the current directory, then from the project root,
    /// then as the unique tail of a docs path.
    fn place(&self, arg: &str) -> Result<Place> {
        match self.lookup(arg)? {
            Lookup::Found(place) => Ok(place),
            Lookup::Several(found) => {
                Err(usage(format!("{arg}: several files: {}", found.join(", "))))
            }
            Lookup::Missing(near) => Err(usage(format!("{arg}: no such file{}", among(&near)))),
        }
    }

    /// What `arg` names, as `place` looks it up; a tail that several docs end with, or none,
    /// gives those docs or the closest ones, for the caller to choose from.
    fn lookup(&self, arg: &str) -> Result<Lookup> {
        let expanded = match arg.strip_prefix("~/") {
            Some(rest) => home()?.join(rest),
            None => PathBuf::from(arg),
        };
        let mut tried = Vec::new();
        if expanded.is_absolute() {
            tried.push(absolute(&expanded));
        } else {
            // The current directory comes first inside the project; with --project naming
            // another one, its root does.
            let (cwd, root) =
                (absolute(&self.cwd.join(&expanded)), absolute(&self.root.join(&expanded)));
            tried.extend(match self.inside() {
                true => [cwd, root],
                false => [root, cwd],
            });
        }
        // A link from a doc in another folder starts with ../ or ./; what follows may be a
        // path from the root, or the tail of a docs path.
        let tail = arg.trim_start_matches("../").trim_start_matches("./");
        if tail.len() < arg.len() && !expanded.is_absolute() {
            tried.push(absolute(&self.root.join(tail)));
        }
        for path in &tried {
            let loc = self.loc(path);
            if let Some(place) = self.exists(&loc)? {
                return Ok(Lookup::Found(place));
            }
        }
        let listed = self.listed()?;
        let found: Vec<String> = listed
            .iter()
            .filter(|file| *file == tail || file.ends_with(&format!("/{tail}")))
            .cloned()
            .collect();
        Ok(match &found[..] {
            [one] => Lookup::Found(Place::File(Loc::Rel(one.clone()))),
            [] => {
                let near = closest(tail, listed.iter().map(String::as_str), 3);
                Lookup::Missing(near.into_iter().map(str::to_owned).collect())
            }
            _ => Lookup::Several(found),
        })
    }

    /// A ref printed from the project root, made to name the same file when run again from the
    /// current directory, where the same relative path may name another file: absolute then.
    fn stable(&self, reference: &str) -> String {
        let path = reference.split(['#', ':']).next().unwrap_or(reference);
        let there = self.root.join(path);
        let here = self.loc(&absolute(&self.cwd.join(path)));
        // Whether the path names a file from the current directory too, in the working tree or
        // in `--at`'s commit, whichever the call reads.
        let elsewhere =
            here != self.loc(&absolute(&there)) && self.exists(&here).ok().flatten().is_some();
        match self.inside() && elsewhere {
            true => format!("{}{}", there.display(), &reference[path.len()..]),
            false => reference.to_owned(),
        }
    }

    /// Whether the current directory lies in the project, symlinks resolved.
    fn inside(&self) -> bool {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        real(&self.cwd).starts_with(real(&self.root))
    }

    /// `path`, an absolute path, from the project root when it lies inside.
    fn loc(&self, path: &Path) -> Loc {
        match path.strip_prefix(&self.root) {
            Ok(rel) => Loc::Rel(rel.to_string_lossy().into_owned()),
            Err(_) => Loc::Abs(path.to_owned()),
        }
    }

    /// Whether `loc` is a file or a folder, in the working tree or in `--at`'s commit.
    fn exists(&self, loc: &Loc) -> Result<Option<Place>> {
        let kind = match (&self.at, loc) {
            (Some((_, sha)), Loc::Rel(rel)) => {
                let spec = format!("{sha}:./{rel}");
                match self.git(&["cat-file", "-t", &spec]) {
                    Ok(kind) if kind.starts_with(b"tree") => Some(true),
                    Ok(kind) if kind.starts_with(b"blob") => Some(false),
                    _ => None,
                }
            }
            _ => fs::metadata(self.file(loc)).ok().map(|meta| meta.is_dir()),
        };
        Ok(kind.map(|folder| match folder {
            true => Place::Folder(loc.clone()),
            false => Place::File(loc.clone()),
        }))
    }

    /// The files a PATH names: a file whatever its name, a folder's Markdown files.
    fn named(&self, arg: &str) -> Result<Vec<Loc>> {
        match self.place(arg)? {
            Place::File(loc) => Ok(vec![loc]),
            Place::Folder(Loc::Rel(rel)) => {
                let files = self.markdown_under(if rel.is_empty() { "." } else { &rel })?;
                if files.is_empty() {
                    return Err(usage(format!("{arg}: no Markdown files outside [docs] exclude")));
                }
                Ok(files.into_iter().map(Loc::Rel).collect())
            }
            Place::Folder(Loc::Abs(dir)) => {
                let files = walk(&dir, &dir);
                let files: Vec<Loc> = files
                    .iter()
                    .filter(|file| is_markdown(file))
                    .map(|f| Loc::Abs(dir.join(f)))
                    .collect();
                if files.is_empty() {
                    return Err(usage(format!("{arg}: no Markdown files")));
                }
                Ok(files)
            }
        }
    }

    fn file(&self, loc: &Loc) -> PathBuf {
        match loc {
            Loc::Rel(rel) => self.root.join(rel),
            Loc::Abs(path) => path.clone(),
        }
    }

    /// How kit prints `loc`: from the project root, else from `~`, else absolute.
    fn shown(&self, loc: &Loc) -> String {
        match loc {
            Loc::Rel(rel) => rel.clone(),
            Loc::Abs(path) => from_home(path),
        }
    }

    /// The files at `locs`, read whole: from the working tree, or from `--at`'s commit in one
    /// `git cat-file --batch`.
    fn read(&self, locs: &[Loc]) -> Result<Vec<Doc>> {
        let texts: Vec<Vec<u8>> = match &self.at {
            None => locs
                .iter()
                .map(|loc| {
                    let path = self.file(loc);
                    fs::read(&path).map_err(|error| usage(format!("{}: {error}", self.shown(loc))))
                })
                .collect::<Result<_>>()?,
            Some((at, sha)) => {
                let mut specs = Vec::new();
                for loc in locs {
                    let Loc::Rel(rel) = loc else {
                        return Err(usage(format!(
                            "{}: outside the project, not in {at}",
                            self.shown(loc)
                        )));
                    };
                    specs.push(format!("{sha}:./{rel}"));
                }
                Docs::blobs(&self.root, &specs)?
                    .into_iter()
                    .zip(locs)
                    .map(|(blob, loc)| {
                        blob.ok_or_else(|| usage(format!("{}: not in {at}", self.shown(loc))))
                    })
                    .collect::<Result<_>>()?
            }
        };
        let mut docs = Vec::new();
        for (loc, text) in locs.iter().zip(texts) {
            let path = self.shown(loc);
            let text = String::from_utf8(text)
                .map_err(|_| usage(format!("{path}: not UTF-8 text, so no sections")))?;
            let headings = markdown::outline(&text);
            docs.push(Doc { path, text, headings });
        }
        Ok(docs)
    }

    /// The contents of the blobs `specs` name, None for a missing one, from one
    /// `git cat-file --batch` in `root`. `kit code` reads its revisions with it too.
    pub(crate) fn blobs(root: &Path, specs: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
        let mut blobs = Vec::new();
        Docs::each_blob(root, specs, |_, blob| blobs.push(blob))?;
        Ok(blobs)
    }

    /// Hands `each` the index and contents of every blob `specs` name, in order, None for a
    /// missing one, as `git cat-file --batch` in `root` gives them, so only what `each` keeps
    /// stays in memory; the names go in from a thread, so a large answer never blocks it.
    pub(crate) fn each_blob(
        root: &Path,
        specs: &[String],
        mut each: impl FnMut(usize, Option<Vec<u8>>),
    ) -> Result<()> {
        let mut child = Process::new("git")
            .arg("-C")
            .arg(root)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| missing("git is not on PATH"))?;
        let mut input = child.stdin.take().expect("piped stdin");
        let names: String = specs.iter().map(|spec| format!("{spec}\n")).collect();
        let writer = std::thread::spawn(move || input.write_all(names.as_bytes()));
        let mut out = BufReader::new(child.stdout.take().expect("piped stdout"));
        for at in 0..specs.len() {
            let mut header = String::new();
            out.read_line(&mut header)?;
            let size = match header.trim_end().rsplit_once(' ') {
                Some((kind, size)) if kind.ends_with(" blob") => size.parse::<usize>().ok(),
                _ => None,
            };
            let Some(size) = size else {
                each(at, None);
                continue;
            };
            let mut blob = vec![0; size + 1];
            out.read_exact(&mut blob)?;
            blob.pop();
            each(at, Some(blob));
        }
        let _ = writer.join();
        let _ = child.wait();
        Ok(())
    }

    /// The output of a git command in the project root; an error when it fails.
    fn git(&self, args: &[&str]) -> Result<Vec<u8>> {
        git_output(&self.root, args)
    }
}

/// The output of `git ARGS` in `dir`; an error when it fails.
fn git_output(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Process::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(crate::output::foreign(format!("git {}", args.join(" ")), stderr.trim()));
    }
    Ok(output.stdout)
}

/// The files at or under the pathspec `spec` in `dir`, a folder of a repository, from it: at
/// the commit `sha` the blobs `git ls-tree -r` lists, else the tracked and untracked ones git
/// does not ignore; symlinks and submodules only when `all`. Sorted, each once, beside its
/// object at the commit (empty in the working tree).
pub(crate) fn git_files(
    dir: &Path,
    sha: Option<&str>,
    spec: &str,
    all: bool,
) -> Result<Vec<(String, String)>> {
    let mut files: Vec<(String, String)> = match sha {
        Some(sha) => {
            let out = git_output(dir, &["ls-tree", "-r", "-z", sha, "--", spec])?;
            let entries = out.split(|&byte| byte == 0).filter(|entry| !entry.is_empty());
            // "MODE TYPE SHA\tPATH"; symlinks (120000) and submodules are left out.
            entries
                .filter_map(|entry| {
                    let (meta, name) = entry.split_at(entry.iter().position(|&b| b == b'\t')?);
                    let id = String::from_utf8_lossy(meta.rsplit(|&b| b == b' ').next()?);
                    (all || meta.starts_with(b"100")).then(|| (lossy(&name[1..]), id.into_owned()))
                })
                .collect()
        }
        None => {
            let args = ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--"];
            let out = git_output(dir, &[&args[..], &[spec]].concat())?;
            let names = out.split(|&byte| byte == 0).filter(|name| !name.is_empty());
            names
                .map(lossy)
                .filter(|name| {
                    let meta = fs::symlink_metadata(dir.join(name));
                    all || meta.is_ok_and(|meta| meta.is_file())
                })
                .map(|name| (name, String::new()))
                .collect()
        }
    };
    files.sort();
    files.dedup();
    Ok(files)
}

/// An absolute `path` as kit prints it: from `~` when it lies there, else whole.
pub(crate) fn from_home(path: &Path) -> String {
    match home().ok().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn lossy(name: &[u8]) -> String {
    Path::new(OsStr::from_bytes(name)).to_string_lossy().into_owned()
}

fn is_markdown(path: &str) -> bool {
    path.ends_with(".md") || path.ends_with(".markdown")
}

/// The files under `path` outside git, from `base`, skipping hidden folders, `node_modules`
/// and `target`; `path` itself when it is a file.
fn walk(base: &Path, path: &Path) -> Vec<String> {
    let mut files = Vec::new();
    let mut stack = vec![path.to_owned()];
    while let Some(next) = stack.pop() {
        let Ok(meta) = fs::metadata(&next) else { continue };
        if meta.is_file() {
            if let Ok(rel) = next.strip_prefix(base) {
                files.push(rel.to_string_lossy().into_owned());
            }
            continue;
        }
        let Ok(entries) = fs::read_dir(&next) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // A symlinked folder may lead back up, so only symlinked files count.
            let link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if !link || fs::metadata(entry.path()).is_ok_and(|meta| meta.is_file()) {
                stack.push(entry.path());
            }
        }
    }
    files.sort();
    files
}

/// The `n` of `candidates` closest to `query` by edit distance, in lower case.
pub fn closest<'a>(
    query: &str,
    candidates: impl Iterator<Item = &'a str>,
    n: usize,
) -> Vec<&'a str> {
    let query = query.to_lowercase();
    let mut scored: Vec<(usize, &str)> = candidates
        .map(|candidate| {
            let lower = candidate.to_lowercase();
            let tail = lower.rsplit('/').next().unwrap_or(&lower);
            let score = distance(&query, &lower).min(distance(&query, tail));
            (score, candidate)
        })
        .collect();
    scored.sort();
    scored.dedup_by(|a, b| a.1 == b.1);
    scored.into_iter().take(n).map(|(_, candidate)| candidate).collect()
}

/// "; closest: A, B" for an error message, or nothing.
pub fn among(near: &[impl AsRef<str>]) -> String {
    match near.is_empty() {
        true => String::new(),
        false => {
            let near: Vec<&str> = near.iter().map(AsRef::as_ref).collect();
            format!("; closest: {}", near.join(", "))
        }
    }
}

/// The Levenshtein distance between `a` and `b`, by characters.
pub fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1).min(row[j] + 1).min(diagonal + usize::from(ca != cb));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// A size for the one-line output: bytes below 1 KB, else KB with one decimal.
pub fn size(bytes: usize) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        _ => format!("{:.1} KB", bytes as f64 / 1024.0),
    }
}

impl Doc {
    /// The ref of a heading: the file and its anchor, or its line when it has none.
    pub fn reference(&self, heading: &Heading) -> String {
        match heading.slug.is_empty() {
            true => format!("{}:{}", self.path, heading.line),
            false => format!("{}#{}", self.path, heading.slug),
        }
    }

    pub fn lines(&self) -> usize {
        self.text.lines().count()
    }

    /// The anchor that names a heading in its file, or `:LINE` when it has none.
    pub fn name(heading: &Heading) -> String {
        match heading.slug.is_empty() {
            true => format!(":{}", heading.line),
            false => format!("#{}", heading.slug),
        }
    }

    /// The file's map as `toc` prints it: a line for the file, then one per heading to `depth`,
    /// indented by level, with its anchor, lines and size, marked when over `limit`. An anchor
    /// longer than `LONG` is left out: `PATH:LINE` names the section as well.
    pub fn map(&self, depth: usize, limit: usize) -> Vec<String> {
        let lines = self.lines();
        let plural = if lines == 1 { "" } else { "s" };
        let mut map =
            vec![format!("{}  {}, {lines} line{plural}", self.path, size(self.text.len()))];
        for heading in self.headings.iter().filter(|heading| heading.level <= depth) {
            let bytes = heading.end - heading.start;
            let over = if bytes > limit { ", over the limit" } else { "" };
            let name = match Doc::name(heading) {
                _ if heading.slug.chars().count() > LONG => String::new(),
                name => format!("{name}  "),
            };
            map.push(format!(
                "{}{}  {name}{}-{}  {}{over}",
                "  ".repeat(heading.level),
                heading.title,
                heading.line,
                heading.last,
                size(bytes)
            ));
        }
        map
    }
}

#[derive(Serialize)]
struct TocFile<'a> {
    path: &'a str,
    bytes: usize,
    lines: usize,
    headings: Vec<TocHeading<'a>>,
}

#[derive(Serialize)]
struct TocHeading<'a> {
    #[serde(rename = "ref")]
    reference: String,
    level: usize,
    title: &'a str,
    from: usize,
    to: usize,
    bytes: usize,
    over_limit: bool,
}

fn toc(ctx: &Ctx, args: TocArgs) -> Result<()> {
    let docs = Docs::new(ctx, &args.common)?;
    let (locs, depth) = match args.paths.is_empty() {
        true => (docs.listed()?.into_iter().map(Loc::Rel).collect(), args.depth.unwrap_or(2)),
        false => {
            let mut locs = Vec::new();
            let mut file = args.paths.len() == 1;
            for path in &args.paths {
                let named = docs.named(path)?;
                file &= matches!(docs.place(path)?, Place::File(_));
                locs.extend(
                    named.into_iter().filter(|loc| !locs.contains(loc)).collect::<Vec<_>>(),
                );
            }
            (locs, args.depth.unwrap_or(if file { 6 } else { 2 }))
        }
    };
    if locs.is_empty() {
        return Err(usage("no docs: name a PATH, or set [docs] paths in kit.toml"));
    }
    let read = docs.read(&locs)?;
    let limit = docs.limit as usize;
    let files: Vec<TocFile> = read
        .iter()
        .map(|doc| TocFile {
            path: &doc.path,
            bytes: doc.text.len(),
            lines: doc.lines(),
            headings: doc
                .headings
                .iter()
                .filter(|heading| heading.level <= depth as usize)
                .map(|heading| TocHeading {
                    reference: doc.reference(heading),
                    level: heading.level,
                    title: &heading.title,
                    from: heading.line,
                    to: heading.last,
                    bytes: heading.end - heading.start,
                    over_limit: heading.end - heading.start > limit,
                })
                .collect(),
        })
        .collect();
    if ctx.json {
        return print_json(&files);
    }
    for doc in &read {
        for line in doc.map(depth as usize, limit) {
            println!("{line}");
        }
    }
    Ok(())
}
