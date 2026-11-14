//! `kit code`: reads source files by line ranges and finds the definitions around a
//! pattern's matches, from the working tree or a commit, in this checkout or in another one by
//! absolute path. It only reads.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::Ctx;
use crate::docs::{Docs, from_home};
use crate::output::usage;
use crate::project::{absolute, git, home};

mod defs;
mod find;
mod show;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print numbered line ranges of files, several per call, from the working tree or a
    /// commit, in this checkout or another.
    Show(show::Args),
    /// Print the lines that match a pattern, each with the definition that holds it, from the
    /// working tree or a commit, in this checkout or another.
    Find(find::Args),
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Show(args) => show::run(ctx, args),
        Command::Find(args) => find::run(ctx, args),
    }
}

/// A file a REF names, read whole.
pub struct Source {
    /// How kit prints its path, so the ref names the same file when run again: in the working
    /// tree from the current directory when it lies inside; at a REV from the toplevel when the
    /// file is in the current directory's repository and that is the project's; else from `~`,
    /// else absolute.
    pub path: String,
    /// The revision as given and its commit, for a file read at one.
    pub rev: Option<(String, String)>,
    pub lines: Vec<String>,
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

/// Where the file of a REF is.
pub enum Spot {
    /// A file of the working tree.
    Tree(PathBuf),
    /// `rel` from the toplevel `top`, at the commit `sha` of `rev`, printed as `path`.
    Rev { top: PathBuf, rel: String, rev: String, sha: String, path: String },
}

/// Where relative paths start: in the working tree the current directory, then the project
/// root and the repository's toplevel; at a REV the project's toplevel, as in
/// `git show REV:PATH`.
pub struct Places {
    cwd: PathBuf,
    roots: Vec<PathBuf>,
    /// The toplevel of the project kit found (by default the current directory's).
    top: Option<PathBuf>,
    /// Whether `top` is the toplevel of the current directory's repository, so a ref from it
    /// runs again from here with no `--project`.
    top_here: bool,
    /// The commits of the revisions resolved so far, by toplevel and revision.
    shas: HashMap<(PathBuf, String), String>,
}

impl Places {
    pub fn new(ctx: &Ctx) -> Result<Places> {
        let cwd = std::env::current_dir()?;
        let roots = ctx.project.iter();
        let roots = roots.flat_map(|project| [project.root.clone(), project.repo_root().into()]);
        let here = git(&cwd, &["rev-parse", "--show-toplevel"]).map(PathBuf::from);
        let top = ctx.project.as_ref().map(|project| PathBuf::from(project.repo_root()));
        let top = top.or_else(|| here.clone());
        let top_here = here.is_some() && here == top;
        Ok(Places { cwd, roots: roots.collect(), top, top_here, shas: HashMap::new() })
    }

    /// The file `head` names, `[REV:]PATH`, at its own revision, else at `at`, else in the
    /// working tree; `raw`, the whole REF, names it in errors.
    pub fn locate(&mut self, head: &str, at: Option<&str>, raw: &str) -> Result<Spot> {
        // A path that holds a colon itself names a file of the working tree.
        let own = head
            .split_once(':')
            .filter(|(rev, path)| !rev.is_empty() && !path.is_empty() && self.file(head).is_none());
        let (rev, path) = match own {
            Some((rev, path)) => (Some(rev), path),
            None => (at, head),
        };
        if let Some(rev) = rev {
            return self.at(rev, path, raw);
        }
        let Some(file) = self.file(path) else {
            let folder = self.candidates(path).iter().any(|path| path.is_dir());
            let what = if folder { "a folder, not a file" } else { "no such file" };
            return Err(usage(format!("{raw}: {what}")));
        };
        Ok(Spot::Tree(file))
    }

    /// The files at `spots`, each REF beside its spot: every file read once, the ones at a
    /// commit in one `git cat-file --batch` per repository. Returns the files and the index
    /// of each spot's.
    pub fn read(&self, spots: &[(Spot, &str)]) -> Result<(Vec<Source>, Vec<usize>)> {
        // Each file once, by its commit (empty for the working tree) and path, with the spot
        // that named it first.
        let mut keys: Vec<(&str, PathBuf)> = Vec::new();
        let mut firsts: Vec<usize> = Vec::new();
        let mut index = Vec::new();
        for (at, (spot, _)) in spots.iter().enumerate() {
            let key = match spot {
                Spot::Tree(file) => ("", file.canonicalize().unwrap_or_else(|_| file.clone())),
                Spot::Rev { top, rel, sha, .. } => (sha.as_str(), top.join(rel)),
            };
            index.push(keys.iter().position(|known| *known == key).unwrap_or_else(|| {
                keys.push(key);
                firsts.push(at);
                keys.len() - 1
            }));
        }
        let mut blobs: Vec<Option<Vec<u8>>> = vec![None; keys.len()];
        let specs = firsts.iter().enumerate().filter_map(|(file, &at)| match &spots[at].0 {
            Spot::Rev { top, rel, sha, .. } => Some((file, top.as_path(), format!("{sha}:{rel}"))),
            Spot::Tree(_) => None,
        });
        Places::blobs(specs, |file, blob| blobs[file] = blob)?;
        let mut sources = Vec::new();
        for (file, &at) in firsts.iter().enumerate() {
            let (spot, raw) = &spots[at];
            sources.push(match spot {
                Spot::Tree(path) => {
                    let bytes = fs::read(path).map_err(|error| usage(format!("{raw}: {error}")))?;
                    Source { path: self.shown(path), rev: None, lines: lines_of(bytes, raw)? }
                }
                Spot::Rev { rev, sha, path, .. } => {
                    let Some(blob) = blobs[file].take() else {
                        return Err(usage(format!("{raw}: {path} is not a file at {rev}")));
                    };
                    let rev = Some((rev.clone(), sha.clone()));
                    Source { path: path.clone(), rev, lines: lines_of(blob, raw)? }
                }
            });
        }
        Ok((sources, index))
    }

    /// Hands `each` the contents of the blobs `specs` name, each `(INDEX, TOPLEVEL, REV:PATH)`,
    /// with its index, None for a missing one: one `git cat-file --batch` per repository.
    fn blobs<'a>(
        specs: impl IntoIterator<Item = (usize, &'a Path, String)>,
        mut each: impl FnMut(usize, Option<Vec<u8>>),
    ) -> Result<()> {
        let mut batches: Vec<(&Path, Vec<usize>, Vec<String>)> = Vec::new();
        for (at, top, spec) in specs {
            match batches.iter_mut().find(|(known, ..)| *known == top) {
                Some((_, ats, names)) => {
                    ats.push(at);
                    names.push(spec);
                }
                None => batches.push((top, vec![at], vec![spec])),
            }
        }
        for (top, ats, names) in batches {
            Docs::each_blob(top, &names, |index, blob| each(ats[index], blob))?;
        }
        Ok(())
    }

    /// `path` with `~/` expanded.
    fn expanded(path: &str) -> PathBuf {
        match (path.strip_prefix("~/"), home()) {
            (Some(rest), Ok(home)) => home.join(rest),
            _ => PathBuf::from(path),
        }
    }

    /// The absolute paths `path` may name in the working tree: itself when absolute (`~/`
    /// expanded), else from the current directory, the project root and the toplevel, in that
    /// order.
    fn candidates(&self, path: &str) -> Vec<PathBuf> {
        let expanded = Places::expanded(path);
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

    /// Where `path` is at `rev`, read as git reads `REV:PATH`: an absolute path in the
    /// repository that holds it, which may be another checkout; `./PATH` and `../PATH` from the
    /// current directory; another relative path from the project's toplevel.
    fn at(&mut self, rev: &str, path: &str, raw: &str) -> Result<Spot> {
        let in_none = || usage(format!("{raw}: {path} is in no git repository, so not at {rev}"));
        let expanded = Places::expanded(path);
        let from_cwd =
            [".", ".."].contains(&path) || path.starts_with("./") || path.starts_with("../");
        let file = match &self.top {
            _ if expanded.is_absolute() => absolute(&expanded),
            _ if from_cwd => absolute(&self.cwd.join(&expanded)),
            Some(top) => absolute(&top.join(&expanded)),
            None => return Err(in_none()),
        };
        // The folder nearest the file that exists now: the file may be only in the commit.
        let dir = file.ancestors().find(|dir| dir.is_dir()).ok_or_else(in_none)?;
        let top = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).ok_or_else(in_none)?);
        let real = dir.canonicalize().unwrap_or_else(|_| dir.to_owned());
        let (Ok(inside), Ok(below)) = (real.strip_prefix(&top), file.strip_prefix(dir)) else {
            return Err(in_none());
        };
        let rel = inside.join(below).to_string_lossy().into_owned();
        let key = (top.clone(), rev.to_owned());
        let sha = match self.shas.get(&key) {
            Some(sha) => sha.clone(),
            None => {
                let spec = format!("{rev}^{{commit}}");
                let verify =
                    ["rev-parse", "--verify", "--quiet", "--end-of-options", spec.as_str()];
                let Some(sha) = git(&top, &verify) else {
                    return Err(usage(format!("{raw}: no revision {rev} in {}", self.shown(&top))));
                };
                self.shas.insert(key, sha.clone());
                sha
            }
        };
        let path = if self.top_here && self.top.as_ref() == Some(&top) {
            rel.clone()
        } else {
            from_home(&file)
        };
        Ok(Spot::Rev { top, rel, rev: rev.to_owned(), sha, path })
    }

    /// `path` from the current directory when it lies inside, else from `~`, else absolute.
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(&self.cwd) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
            _ => from_home(path),
        }
    }
}

/// A file's lines; a binary file, one with a NUL byte, is refused.
fn lines_of(bytes: Vec<u8>, raw: &str) -> Result<Vec<String>> {
    if bytes.contains(&0) {
        return Err(usage(format!("{raw}: a binary file")));
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    };
    Ok(text.lines().map(str::to_owned).collect())
}
