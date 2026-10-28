//! The project around the starting directory (its root, name, Gitea slug and `kit.toml`) and
//! the directories kit writes to.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::output::usage;

/// Settings from `kit.toml`; every key is optional, and a misspelled one is an error.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The project name; by default the directory of the main worktree.
    pub name: Option<String>,
}

pub struct Project {
    /// The worktree root, or outside git the directory that holds `kit.toml`.
    pub root: PathBuf,
    pub name: String,
    /// `OWNER/REPO` from `git remote get-url origin`.
    pub slug: Option<String>,
    pub config: Config,
    pub config_path: Option<PathBuf>,
    git: bool,
}

impl Project {
    pub fn find(start: &Path) -> Result<Option<Project>> {
        // The worktree root and the .git directory it shares with the main worktree.
        let paths = git(
            start,
            &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-common-dir"],
        );
        let (git_root, common) = match paths.as_deref().and_then(|paths| paths.split_once('\n')) {
            Some((root, common)) => (Some(PathBuf::from(root)), Some(PathBuf::from(common))),
            None => (None, None),
        };
        let is_git = git_root.is_some();
        let Some(root) = git_root.or_else(|| {
            start.ancestors().find(|dir| dir.join("kit.toml").is_file()).map(Path::to_path_buf)
        }) else {
            return Ok(None);
        };
        let path = root.join("kit.toml");
        let (config, config_path) =
            if path.is_file() { (load(&path)?, Some(path)) } else { (Config::default(), None) };
        let slug = is_git
            .then(|| git(&root, &["remote", "get-url", "origin"]))
            .flatten()
            .and_then(|url| slug(&url));
        let name = config
            .name
            .clone()
            .or_else(|| common.as_deref().and_then(main_worktree_name))
            .or_else(|| dir_name(&root))
            .unwrap_or_else(|| "project".into());
        Ok(Some(Project { root, name, slug, config, config_path, git: is_git }))
    }

    /// Whether git ignores the project's `runtime/kit/`, so kit may write there.
    fn runtime_ignored(&self) -> bool {
        self.git
            && Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(["check-ignore", "-q", "runtime/kit/probe"])
                .status()
                .is_ok_and(|status| status.success())
    }
}

fn load(path: &Path) -> Result<Config> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&text).map_err(|error| usage(format!("{}: {error}", path.display())))
}

/// The trimmed output of a git command run in `dir`; None when git fails or prints nothing.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The directory name of the main worktree, from the .git directory every worktree shares.
fn main_worktree_name(common: &Path) -> Option<String> {
    if common.file_name()? == ".git" {
        dir_name(common.parent()?)
    } else {
        Some(common.file_stem()?.to_string_lossy().into_owned())
    }
}

fn dir_name(dir: &Path) -> Option<String> {
    Some(dir.file_name()?.to_string_lossy().into_owned())
}

/// `OWNER/REPO` from `ssh://git@host:2222/OWNER/REPO.git`, `git@host:OWNER/REPO.git` or
/// `https://host/OWNER/REPO`.
fn slug(url: &str) -> Option<String> {
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.split_once('/')?.1,
        None => url.split_once(':')?.1,
    };
    let path = path.trim_end_matches('/');
    let mut parts = path.strip_suffix(".git").unwrap_or(path).rsplit('/');
    let repo = parts.next().filter(|part| !part.is_empty())?;
    let owner = parts.next().filter(|part| !part.is_empty())?;
    Some(format!("{owner}/{repo}"))
}

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set")
}

/// Where kit keeps pidfiles, locks and logs: `$XDG_STATE_HOME/kit` or `~/.local/state/kit`.
pub fn state_dir() -> Result<PathBuf> {
    // The XDG spec says to ignore a relative XDG_STATE_HOME.
    match env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => Ok(dir.join("kit")),
        None => Ok(home()?.join(".local/state/kit")),
    }
}

/// Where results go without `--out`, and why: the job's scratch directory, the project's
/// ignored `runtime/kit/`, or the system temporary directory. Never a path under git.
pub fn out_base(project: Option<&Project>) -> (PathBuf, &'static str) {
    if let Some(job) = env::var_os("CLAUDE_JOB_DIR").filter(|dir| !dir.is_empty()) {
        return (PathBuf::from(job).join("tmp/kit"), "CLAUDE_JOB_DIR");
    }
    if let Some(project) = project.filter(|project| project.runtime_ignored()) {
        return (project.root.join("runtime/kit"), "runtime/ is ignored");
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    (env::temp_dir().join(format!("kit-{uid}")), "temporary directory")
}
