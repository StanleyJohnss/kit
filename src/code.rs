//! `kit code`: reads source files by line ranges, from the working tree or a commit, in this
//! checkout or in another one by absolute path. It only reads.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::Result;

use crate::Ctx;
use crate::docs::Docs;
use crate::output::{missing, usage};
use crate::project::{absolute, home};

mod show;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print numbered line ranges of files, several per call, from the working tree or a
    /// commit, in this checkout or another.
    Show(show::Args),
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Show(args) => show::run(ctx, args),
    }
}

/// A file a REF names, read whole.
pub struct Source {
    /// How kit prints its path: from the current directory when it lies inside, else from `~`,
    /// else absolute, so the ref names the same file when run again.
    pub path: String,
    /// The revision as given and its commit, for a file read at one.
    pub rev: Option<(String, String)>,
    /// What tells two reads apart: the commit (empty for the working tree) and the file.
    pub key: (String, PathBuf),
    pub text: String,
}

impl Source {
    /// The ref of the whole file: `[REV:]PATH`.
    pub fn name(&self) -> String {
        match &self.rev {
            Some((rev, _)) => format!("{rev}:{}", self.path),
            None => self.path.clone(),
        }
    }

    /// The ref of its lines `from` to `to`: `[REV:]PATH:FROM-TO`.
    pub fn reference(&self, from: usize, to: usize) -> String {
        format!("{}:{from}-{to}", self.name())
    }
}

/// Where relative paths start: the current directory, then the project root and the
/// repository's toplevel.
pub struct Places {
    cwd: PathBuf,
    roots: Vec<PathBuf>,
}

impl Places {
    pub fn new(ctx: &Ctx) -> Result<Places> {
        let cwd = std::env::current_dir()?;
        let roots = ctx.project.iter();
        let roots = roots.flat_map(|project| [project.root.clone(), project.repo_root().into()]);
        Ok(Places { cwd, roots: roots.collect() })
    }

    /// The file `head` names, `[REV:]PATH`, at its own revision, else at `at`, else in the
    /// working tree; `raw`, the whole REF, names it in errors.
    pub fn source(&self, head: &str, at: Option<&str>, raw: &str) -> Result<Source> {
        // A path that holds a colon itself names a file of the working tree.
        let own = head
            .split_once(':')
            .filter(|(rev, path)| !rev.is_empty() && !path.is_empty() && self.file(head).is_none());
        let (rev, path) = match own {
            Some((rev, path)) => (Some(rev), path),
            None => (at, head),
        };
        match rev {
            Some(rev) => self.at(rev, path, raw),
            None => {
                let Some(file) = self.file(path) else {
                    let folder = self.candidates(path).iter().any(|path| path.is_dir());
                    let what = if folder { "a folder, not a file" } else { "no such file" };
                    return Err(usage(format!("{raw}: {what}")));
                };
                let text = fs::read(&file).map_err(|error| usage(format!("{raw}: {error}")))?;
                let text = text_of(text, raw)?;
                let key = (String::new(), file.canonicalize().unwrap_or_else(|_| file.clone()));
                Ok(Source { path: self.shown(&file), rev: None, key, text })
            }
        }
    }

    /// The absolute paths `path` may name: itself when absolute (`~/` expanded), else from the
    /// current directory, the project root and the toplevel, in that order.
    fn candidates(&self, path: &str) -> Vec<PathBuf> {
        let expanded = match (path.strip_prefix("~/"), home()) {
            (Some(rest), Ok(home)) => home.join(rest),
            _ => PathBuf::from(path),
        };
        if expanded.is_absolute() {
            return vec![absolute(&expanded)];
        }
        let mut all: Vec<PathBuf> = Vec::new();
        for base in std::iter::once(&self.cwd).chain(&self.roots) {
            let path = absolute(&base.join(&expanded));
            if !all.contains(&path) {
                all.push(path);
            }
        }
        all
    }

    /// The first candidate of `path` that is a file of the working tree.
    fn file(&self, path: &str) -> Option<PathBuf> {
        self.candidates(path).into_iter().find(|path| path.is_file())
    }

    /// The file `path` names at `rev`, in the repository that holds the path, which may be
    /// another checkout.
    fn at(&self, rev: &str, path: &str, raw: &str) -> Result<Source> {
        // The repository the revision is missing in, and whether one has it.
        let (mut no_rev, mut has_rev) = (None, false);
        for candidate in self.candidates(path) {
            // The folder nearest the file that exists now: the file may be only in the commit.
            let Some(dir) = candidate.ancestors().find(|dir| dir.is_dir()) else { continue };
            let Ok(top) = git(dir, &["rev-parse", "--show-toplevel"]) else { continue };
            let top = PathBuf::from(top.trim_end());
            let real = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
            let (Ok(inside), Ok(below)) = (real.strip_prefix(&top), candidate.strip_prefix(dir))
            else {
                continue;
            };
            let rel = inside.join(below);
            let spec = format!("{rev}^{{commit}}");
            let verify = ["rev-parse", "--verify", "--quiet", "--end-of-options", spec.as_str()];
            let Ok(sha) = git(&top, &verify) else {
                no_rev.get_or_insert(top);
                continue;
            };
            has_rev = true;
            let sha = sha.trim().to_owned();
            let spec = format!("{sha}:{}", rel.to_string_lossy());
            let [blob] = <[Option<Vec<u8>>; 1]>::try_from(Docs::blobs(&top, &[spec])?)
                .unwrap_or_else(|_| unreachable!("one blob read"));
            if let Some(blob) = blob {
                let (path, key) = (self.shown(&candidate), (sha.clone(), top.join(&rel)));
                let text = text_of(blob, raw)?;
                return Ok(Source { path, rev: Some((rev.to_owned(), sha)), key, text });
            }
        }
        Err(usage(match no_rev {
            _ if has_rev => format!("{raw}: {path} is not a file at {rev}"),
            Some(top) => format!("{raw}: no revision {rev} in {}", self.shown(&top)),
            None => format!("{raw}: {path} is in no git repository, so not at {rev}"),
        }))
    }

    /// `path` from the current directory when it lies inside, else from `~`, else absolute.
    fn shown(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.cwd)
            && !rel.as_os_str().is_empty()
        {
            return rel.to_string_lossy().into_owned();
        }
        match home().ok().and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
            Some(rest) => format!("~/{}", rest.display()),
            None => path.display().to_string(),
        }
    }
}

/// A file's bytes as text; a binary file, one with a NUL byte, is refused.
fn text_of(bytes: Vec<u8>, raw: &str) -> Result<String> {
    if bytes.contains(&0) {
        return Err(usage(format!("{raw}: a binary file")));
    }
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

/// The output of a git command in `dir`; an error when it fails.
fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Process::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        anyhow::bail!("git {} failed", args.join(" "));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
