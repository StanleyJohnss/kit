//! The project around the starting directory (its root, name, Gitea slug and `kit.toml`) and
//! the directories kit writes to.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::db::DbConfig;
use crate::deploy::DeployConfig;
use crate::dev::DevConfig;
use crate::docs::DocsConfig;
use crate::output::usage_project;
use crate::page::PageConfig;
use crate::shot::ShotConfig;
use crate::site::SiteConfig;
use crate::slots::SlotsConfig;
use crate::task::TaskConfig;
use crate::test::TestConfig;

/// Settings from `kit.toml`; every key is optional, and a misspelled one is an error.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The project name; by default the directory of the main worktree, or of a sub-project.
    pub name: Option<String>,
    #[serde(default)]
    pub db: DbConfig,
    #[serde(default)]
    pub deploy: DeployConfig,
    #[serde(default)]
    pub page: PageConfig,
    #[serde(default)]
    pub shot: ShotConfig,
    #[serde(default)]
    pub dev: DevConfig,
    #[serde(default)]
    pub docs: DocsConfig,
    #[serde(default)]
    pub task: TaskConfig,
    #[serde(default)]
    pub site: SiteConfig,
    #[serde(default)]
    pub test: TestConfig,
    #[serde(default)]
    pub slots: SlotsConfig,
    /// The table of the dropped `kit hook`, accepted and ignored so a kit.toml that still has
    /// one keeps working; remove with the stub after 2026-12-01 (#384).
    #[serde(rename = "hook", default)]
    _hook: Option<serde::de::IgnoredAny>,
}

pub struct Project {
    /// The directory of the nearest `kit.toml` from the starting directory up to the worktree
    /// root, else the worktree root; outside git the nearest directory that holds `kit.toml`.
    pub root: PathBuf,
    /// The worktree root (git's toplevel); None outside git.
    pub worktree: Option<PathBuf>,
    /// `root` relative to `worktree`: empty at the top and outside git, `sub` in a sub-project.
    pub dir: PathBuf,
    pub name: String,
    /// `OWNER/REPO` from `git remote get-url origin`.
    pub slug: Option<String>,
    pub config: Config,
    pub config_path: Option<PathBuf>,
    /// Why `kit.toml` could not be used: `kit doctor` reports it, the commands that never read
    /// the file warn, and the others stop on it.
    pub config_error: Option<String>,
    pub git: bool,
}

impl Project {
    /// The project around `start`, an absolute path.
    pub fn find(start: &Path) -> Option<Project> {
        // The worktree root, the .git directory it shares with the main worktree, which git
        // prints relative to `start` unless it is elsewhere, and `start` relative to the root,
        // an empty line at the root that `git` trims away.
        let args = ["rev-parse", "--show-toplevel", "--git-common-dir", "--show-prefix"];
        let paths = git(start, &args);
        let mut lines = paths.as_deref().map(str::lines).into_iter().flatten();
        let (worktree, common) = match (lines.next(), lines.next()) {
            (Some(root), Some(common)) => {
                (Some(PathBuf::from(root)), Some(absolute(&start.join(common))))
            }
            _ => (None, None),
        };
        let is_git = worktree.is_some();
        let dir = match &worktree {
            Some(top) => sub_project(top, Path::new(lines.next().unwrap_or_default())),
            None => PathBuf::new(),
        };
        let root = match &worktree {
            Some(top) => folder(top, &dir),
            None => start
                .ancestors()
                .find(|dir| dir.join("kit.toml").is_file())
                .map(Path::to_path_buf)?,
        };
        let path = root.join("kit.toml");
        let (config, config_path, config_error) = match path.is_file().then(|| load(&path)) {
            Some(Ok(config)) => (config, Some(path), None),
            Some(Err(error)) => (Config::default(), Some(path), Some(error)),
            None => (Config::default(), None, None),
        };
        let slug = is_git
            .then(|| git(&root, &["remote", "get-url", "origin"]))
            .flatten()
            .and_then(|url| slug(&url));
        // A sub-project is named by its own directory; a worktree by the main worktree's.
        let main = common.as_deref().filter(|_| dir.as_os_str().is_empty());
        let name = config
            .name
            .clone()
            .or_else(|| main.and_then(main_worktree_name))
            .or_else(|| dir_name(&root))
            .unwrap_or_else(|| "project".into());
        Some(Project {
            root,
            worktree,
            dir,
            name,
            slug,
            config,
            config_path,
            config_error,
            git: is_git,
        })
    }

    /// The worktree root, for what belongs to the repository rather than the project: Gitea,
    /// task worktrees, the tree state, transcripts. Outside git the project root.
    pub fn repo_root(&self) -> &Path {
        self.worktree.as_deref().unwrap_or(&self.root)
    }

    /// Whether git ignores the project's `runtime/kit/`, so kit may write there. git refuses to
    /// look beyond a symlink, so a `runtime` that is one is checked itself. When git cannot
    /// tell, it does not, with a warning the first time.
    fn runtime_ignored(&self) -> bool {
        if !self.git {
            return false;
        }
        let link = self.root.join("runtime").symlink_metadata().is_ok_and(|meta| meta.is_symlink());
        let probe = [PathBuf::from(if link { "runtime" } else { "runtime/kit/probe" })];
        let Some(found) = ignored(&self.root, &probe) else {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                let root = self.root.display();
                eprintln!(
                    "kit: warning: git check-ignore failed in {root}: not using runtime/kit/"
                );
            });
            return false;
        };
        !found.is_empty()
    }
}

/// The parsed file, or a one-line reason with the line it is on.
pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    parse(&text)
}

/// `kit.toml`'s text parsed, or a one-line reason with the line it is on.
pub fn parse(text: &str) -> Result<Config, String> {
    parse_toml(text)
}

/// A TOML file's text parsed, or a one-line reason with the line it is on.
pub fn parse_toml<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
    toml::from_str(text).map_err(|error| match error.span() {
        Some(span) => {
            let line = text[..span.start].matches('\n').count() + 1;
            format!("line {line}: {}", error.message())
        }
        None => error.message().to_owned(),
    })
}

/// An absolute path with `.` and `..` folded away by name, so a walk up from it climbs the
/// directories the caller named.
pub fn absolute(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                folded.pop();
            }
            part => folded.push(part),
        }
    }
    folded
}

/// Whether the project around `cwd` is another than the one at `root`, found from `start`, so
/// that a command rerun from `cwd` needs `--project`. A project found from `cwd` itself is found
/// again with no git call.
pub fn elsewhere(root: &Path, start: &Path, cwd: &Path) -> bool {
    if start == cwd {
        return false;
    }
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    Project::find(cwd).map(|found| real(&found.root)) != Some(real(root))
}

/// The folders that hold projects besides the current directory's: `--project NAME` finds
/// `NAME` in each of them, under the home directory.
const PROJECT_HOMES: [&str; 2] = ["dev", "Documents/Codex"];

/// The folder of the project `--project NAME` names: `~/dev/NAME`, else `~/Documents/Codex/NAME`.
/// Exits 2 for a name that is no folder there, with the closest names.
pub fn named_dir(name: &str) -> Result<PathBuf> {
    let home = home()?;
    let not_found = |why: &str| usage_project(format!("--project {name}: {why}"));
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(not_found("not a directory"));
    }
    let roots = PROJECT_HOMES.map(|root| home.join(root));
    if let Some(dir) = roots.iter().map(|root| root.join(name)).find(|dir| dir.is_dir()) {
        return Ok(dir);
    }
    let mut names: Vec<String> = roots
        .iter()
        .filter_map(|root| fs::read_dir(root).ok())
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|found| !found.starts_with('.'))
        .collect();
    names.sort();
    names.dedup();
    let close = closest(name, &names);
    let shown = PROJECT_HOMES.map(|root| format!("~/{root}")).join(" or ");
    let why = format!("not a directory, and no project of that name in {shown}");
    Err(not_found(&match close.is_empty() {
        true => why,
        false => format!("{why}; closest: {}", close.join(", ")),
    }))
}

/// Up to five of `names` near `name`, nearest first: those within a third of its length in
/// edits (at least two), or that contain it or are part of it.
fn closest<'a>(name: &str, names: &'a [String]) -> Vec<&'a str> {
    let name = name.to_lowercase();
    let reach = (name.chars().count() / 3).max(2);
    let mut near: Vec<(usize, &str)> = names
        .iter()
        .filter_map(|found| {
            let lower = found.to_lowercase();
            let apart = edits(&name, &lower);
            let inside = lower.contains(&name) || name.contains(&lower);
            (apart <= reach || inside).then_some((if inside { 0 } else { apart }, found.as_str()))
        })
        .collect();
    near.sort();
    near.into_iter().take(5).map(|(_, found)| found).collect()
}

/// The Levenshtein distance between two names.
fn edits(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(x != y)).min(above + 1).min(row[j] + 1);
            diagonal = above;
        }
    }
    row[b.len()]
}

/// The first of `path`, `STEM-2.EXT`, `STEM-3.EXT`, ... that names nothing, links included.
pub fn next_free(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().map(|e| format!(".{}", e.to_string_lossy()));
    (2..)
        .map(|n| path.with_file_name(format!("{stem}-{n}{}", extension.as_deref().unwrap_or(""))))
        .find(|free| fs::symlink_metadata(free).is_err())
        .expect("a free number exists")
}

/// The project's folder `dir` in the checkout at `path`: `path` itself when `dir` is empty,
/// since joining an empty folder adds a slash, and with it changes the root's hash.
pub fn folder(path: &Path, dir: &Path) -> PathBuf {
    match dir.as_os_str().is_empty() {
        true => path.to_owned(),
        false => path.join(dir),
    }
}

/// A hash of a project's root (the worktree root, or a sub-project's folder) for the names of
/// its files in kit's state directory.
pub fn root_hash(root: &Path) -> String {
    format!("{:016x}", crate::dev::fnv1a(root.as_os_str().as_bytes()))
}

/// The nearest folder at or above `dir` with `.git`: the top of its repository or worktree.
pub fn repo_top(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|dir| dir.join(".git").symlink_metadata().is_ok())
}

/// The letters, digits and underscores of `text`, with a dash between the runs: a file name.
pub fn words(text: &str) -> String {
    let words = text.split(|c: char| !c.is_alphanumeric() && c != '_');
    words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join("-")
}

/// The trimmed output of a git command run in `dir`; None when git fails or prints nothing.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// The deepest directory from `prefix`, the starting directory relative to the worktree root
/// `top`, up to below `top` that holds a `kit.toml` git does not ignore, relative to `top`;
/// empty when none does. The walk follows git's prefix, so a symlinked start climbs the
/// worktree's own directories.
fn sub_project(top: &Path, prefix: &Path) -> PathBuf {
    let files: Vec<PathBuf> = prefix
        .ancestors()
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join("kit.toml"))
        .filter(|file| top.join(file).is_file())
        .collect();
    // When git cannot tell, none counts, so no folder turns into a project by surprise.
    let Some(ignored) = ignored(top, &files) else {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            let files: Vec<String> = files.iter().map(|file| file.display().to_string()).collect();
            eprintln!(
                "kit: warning: git check-ignore failed in {}: skipped {}, using the top project",
                top.display(),
                files.join(", ")
            );
        });
        return PathBuf::new();
    };
    let found = files.iter().find(|file| !ignored.contains(file)).and_then(|file| file.parent());
    found.map(Path::to_path_buf).unwrap_or_default()
}

/// The variables that point git at one repository or its parts, which `git rev-parse
/// --local-env-vars` lists (git 2.43), GIT_NAMESPACE, and GIT_CEILING_DIRECTORIES, which stops
/// the search for one. The GIT_CONFIG, GIT_CONFIG_PARAMETERS, GIT_CONFIG_COUNT and
/// GIT_CONFIG_KEY_n/VALUE_n it also lists stay, so `--auth`'s "ignored by git" check sees the
/// configuration the agent's own git sees (`git -c core.excludesFile=...` included).
const REPOSITORY_VARS: [&str; 14] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
];

/// git run in `dir`, in English, about the repository `dir` is in: without the variables of
/// kit's environment that point git at a repository (`REPOSITORY_VARS`), and across
/// filesystems, so a folder outside every repository on another mount says so plainly.
pub(crate) fn git_here(dir: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(dir).env("LC_ALL", "C").env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1");
    for name in REPOSITORY_VARS {
        git.env_remove(name);
    }
    // The tests' repositories see no global or system ignore files.
    #[cfg(test)]
    git.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    git
}

/// The ones of `paths`, relative to `dir`, that git ignores there, from one
/// `git check-ignore --stdin` call; None when git fails.
pub(crate) fn ignored(dir: &Path, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    if paths.is_empty() {
        return Some(Vec::new());
    }
    let mut git = git_here(dir);
    git.args(["check-ignore", "--stdin", "-z"]);
    git.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = git.spawn().ok()?;
    // A few short paths fit in the pipes, so they are written in full before the answer is read.
    if let Some(mut input) = child.stdin.take() {
        for path in paths {
            let _ =
                input.write_all(path.as_os_str().as_bytes()).and_then(|_| input.write_all(b"\0"));
        }
    }
    // git exits with 1 when it ignores none of them, and prints nothing then.
    let output = child.wait_with_output().ok()?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        return None;
    }
    let found = output.stdout.split(|&byte| byte == 0).filter(|path| !path.is_empty());
    Some(found.map(|path| PathBuf::from(OsStr::from_bytes(path))).collect())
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
pub(crate) fn slug(url: &str) -> Option<String> {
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

/// Where kit keeps the downloads it reuses: `$XDG_CACHE_HOME/kit` or `~/.cache/kit`.
pub fn cache_dir() -> Result<PathBuf> {
    match env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute()) {
        Some(dir) => Ok(dir.join("kit")),
        None => Ok(home()?.join(".cache/kit")),
    }
}

/// Why results go where they go without `--out`.
#[derive(Clone, Copy, PartialEq)]
pub enum OutBase {
    Job,
    Runtime,
    Temp,
}

impl OutBase {
    pub fn reason(self) -> &'static str {
        match self {
            OutBase::Job => "CLAUDE_JOB_DIR",
            OutBase::Runtime => "runtime/ is ignored",
            OutBase::Temp => "temporary directory",
        }
    }
}

/// Where results go without `--out`: the job's scratch directory, the project's ignored
/// `runtime/kit/`, or the system temporary directory. Never a path under git.
pub fn out_base(project: Option<&Project>) -> (PathBuf, OutBase) {
    if let Some(job) = env::var_os("CLAUDE_JOB_DIR").filter(|dir| !dir.is_empty()) {
        return (PathBuf::from(job).join("tmp/kit"), OutBase::Job);
    }
    if let Some(project) = project.filter(|project| project.runtime_ignored()) {
        return (project.root.join("runtime/kit"), OutBase::Runtime);
    }
    (temp_base(), OutBase::Temp)
}

fn temp_base() -> PathBuf {
    env::temp_dir().join(format!("kit-{}", uid()))
}

/// The directory for `command`'s results without `--out`, not created: a command that still
/// has checks to run names its files first and calls `default_out` once they pass.
pub fn out_dir(project: Option<&Project>, command: &str) -> PathBuf {
    out_base(project).0.join(command)
}

/// The directory for `command`'s results without `--out`, created if missing.
pub fn default_out(project: Option<&Project>, command: &str) -> Result<PathBuf> {
    let (base, kind) = out_base(project);
    if kind == OutBase::Temp {
        private_dir(&base)?;
    }
    let dir = base.join(command);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// A new file `STEM.log` in `dir`, or `STEM-N.log` with the first free N, so two runs in the
/// same second write logs of their own.
pub fn new_log(dir: &Path, stem: &str) -> Result<(PathBuf, fs::File)> {
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.log") } else { format!("{stem}-{n}.log") };
        let path = dir.join(name);
        match fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("writing {}", path.display())),
        }
    }
    unreachable!("the loop returns")
}

/// The time now for file names: YYYYMMDD-HHMMSS in local time, or YYYYMMDDTHHMMSSZ in UTC.
pub fn stamp(utc: bool) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap_or_default().as_secs() as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and gmtime_r and localtime_r
    // write only into the tm they are given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if utc {
            libc::gmtime_r(&now, &mut tm);
        } else {
            libc::localtime_r(&now, &mut tm);
        }
        tm
    };
    let (between, zone) = if utc { ("T", "Z") } else { ("-", "") };
    format!(
        "{:04}{:02}{:02}{between}{:02}{:02}{:02}{zone}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Creates `dir` for this user alone, or accepts an existing one only when it is a real
/// directory of this user that nobody else can write: in a shared temporary directory anyone
/// can create the name first.
fn private_dir(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
    }
    let meta = fs::symlink_metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o022 != 0 {
        bail!("{} is not a private directory of this user: remove it or pass --out", dir.display());
    }
    Ok(())
}

/// `/tmp/kit-<uid>-ssh`, private to this user, for ssh's control sockets: a socket's path must
/// stay under 104 bytes, which the Mac's temporary directory leaves too little room for.
pub fn socket_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(format!("/tmp/kit-{}-ssh", uid()));
    private_dir(&dir)?;
    Ok(dir)
}

pub fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
