//! `kit task`: start a task in a worktree of its own, and clean up after its PR merges.

use std::fs;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::gitea::{Done, NoAnswer, Repo, fetch, git};
use crate::merge;
use crate::output::{print_json, usage, usage_project};
use crate::pr::{self, Landing};
use crate::process;
use crate::project::{self, root_hash, state_dir};

mod ls;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Create the task's worktree, .claude/worktrees/NAME unless [task] worktrees says another,
    /// on a new branch from the base branch or REF: origin's default branch, or without an
    /// origin [task] base, else main, else master.
    Start {
        name: String,
        /// Base the branch on REF, a branch (origin/X is fetched first), a tag or a SHA.
        #[arg(long, value_name = "REF")]
        from: Option<String>,
        /// A sparse-checkout pattern added to [task] sparse for this worktree; repeatable.
        #[arg(long, value_name = "PATTERN")]
        sparse: Vec<String>,
    },
    /// After the task's PR merged, with no PR once origin's default branch holds its tip, or
    /// without an origin once the base branch holds its commits, delete its branches, its
    /// worktree and runtime/NAME/; from inside the worktree it works from the main checkout.
    Land {
        name: String,
        /// Throw the task's work away unmerged: close its open PR, delete its branches, its
        /// worktree and runtime/NAME/. Only after the owner chose to drop that work.
        #[arg(long)]
        drop: bool,
    },
    /// Merge the base branch (origin's default branch, or without an origin the local base)
    /// into the task's branch; with --check, only predict it.
    Sync {
        /// The task whose worktree to sync, the current worktree by default; with --check, the
        /// branches or task names to check, the current branch by default.
        #[arg(value_name = "NAME|BRANCH")]
        targets: Vec<String>,
        /// Change nothing: say whether each branch merges cleanly.
        #[arg(long)]
        check: bool,
        /// With --check, the ref to merge into instead of the base branch.
        #[arg(long, value_name = "REF", requires = "check")]
        onto: Option<String>,
    },
    /// List the task worktrees: branch, commits ahead and behind the base branch, uncommitted
    /// files, last commit and PR.
    #[command(alias = "list")]
    Ls {
        /// Also list the repository's other worktrees, the main checkout included.
        #[arg(long)]
        all: bool,
        /// Seconds to read the branch PRs from Gitea; the PRs not read by then are left out.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Merge the base branch (origin's default branch, or without an origin the local base), or
    /// REF, into HEAD in a detached worktree at <state>/candidate/HASH/NAME, without changing a
    /// branch.
    Candidate {
        /// The folder's name; by default the current branch without its branch_prefix, / as -.
        name: Option<String>,
        /// Merge REF instead of the base branch.
        #[arg(long, value_name = "REF")]
        onto: Option<String>,
    },
}

/// `[task]` in kit.toml.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskConfig {
    /// Goes before NAME in the branch name.
    #[serde(default)]
    branch_prefix: String,
    /// Patterns for `git sparse-checkout set --no-cone`; none checks out everything.
    #[serde(default)]
    sparse: Vec<String>,
    /// Shell commands run in the new worktree, in order.
    #[serde(default)]
    bootstrap: Vec<String>,
    /// Where task worktrees live: relative to the main checkout, absolute or `~/`; `{name}`
    /// stands for NAME, else the worktree is DIR/NAME. Default `.claude/worktrees`.
    worktrees: Option<String>,
    /// The base branch in a repository without an origin; default `main`, else `master`.
    base: Option<String>,
}

impl TaskConfig {
    /// The `[task] bootstrap` commands, run in each new worktree.
    pub fn bootstrap(&self) -> &[String] {
        &self.bootstrap
    }
}

/// The project's folder `dir` in a new worktree, where a sub-project's bootstrap runs and its
/// server serves; `of` names the commit in an error, and `hint` says what to do when the commit
/// lacks the folder.
struct Folder<'a> {
    dir: &'a Path,
    of: &'a str,
    hint: &'a str,
}

/// Exit 2 when the new worktree at `path` of `target` lacks the folder: git tells whether the
/// commit lacks it or the sparse patterns leave it out.
fn check_folder(path: &Path, target: &str, folder: &Folder) -> Result<()> {
    if project::folder(path, folder.dir).is_dir() {
        return Ok(());
    }
    let dir = folder.dir.display();
    Err(usage(match git(path, &["cat-file", "-e", &format!("{target}:{dir}")]) {
        Ok(_) => format!("the sparse patterns leave {dir} out"),
        Err(_) => format!("{dir} is not in {}: {}", folder.of, folder.hint),
    }))
}

/// `error` followed by `note`, as a new message with the error's exit code.
fn noted(error: anyhow::Error, note: &str) -> anyhow::Error {
    crate::output::reworded(&error, format!("{error:#}; {note}"))
}

/// A failed `prepare`: before the bootstrap, when nothing of the task is in the worktree yet,
/// or in it.
enum Unprepared {
    Checkout(anyhow::Error),
    Bootstrap(anyhow::Error),
}

impl From<Unprepared> for anyhow::Error {
    fn from(failed: Unprepared) -> Self {
        match failed {
            Unprepared::Checkout(error) | Unprepared::Bootstrap(error) => error,
        }
    }
}

/// Readies the new worktree at `path`, added with `--no-checkout` when there are sparse
/// `patterns`: sets them and checks out `target`, checks that it holds the project's `folder`,
/// and runs the bootstrap `commands` there. `grouped`, for a temporary worktree, runs them in a
/// process group of their own and starts none after a signal.
fn prepare(
    path: &Path,
    target: &str,
    patterns: &[String],
    folder: &Folder,
    commands: &[String],
    grouped: bool,
) -> Result<(), Unprepared> {
    sparse_checkout(path, target, patterns)
        .and_then(|_| check_folder(path, target, folder))
        .map_err(Unprepared::Checkout)?;
    if grouped && process::interrupted() != 0 {
        return Err(Unprepared::Checkout(anyhow!("interrupted")));
    }
    let group = match grouped && !commands.is_empty() {
        true => Some(start_group(path).map_err(Unprepared::Bootstrap)?),
        false => None,
    };
    bootstrap(&project::folder(path, folder.dir), commands, group).map_err(Unprepared::Bootstrap)
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Start { name, from, sparse } => {
            let project =
                ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
            let base = Base::find(project.repo_root(), &project.config.task)?;
            start(ctx, &base, &name, from.as_deref(), &sparse)
        }
        Command::Ls { all, timeout } => {
            let project = ctx.project.as_ref().filter(|project| project.git);
            let project = project.ok_or_else(|| usage_project("not in a git repository"))?;
            ls::run(ctx, project, all, timeout)
        }
        Command::Candidate { name, onto } => {
            let project = ctx.project.as_ref().filter(|project| project.git);
            let project = project.ok_or_else(|| usage_project("not in a git repository"))?;
            let base = Base::find(project.repo_root(), &project.config.task)?;
            candidate(ctx, &base, name.as_deref(), onto.as_deref())
        }
        Command::Land { name, drop } => {
            let project =
                ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
            let (root, config) = (project.repo_root(), &project.config.task);
            let base = Base::find(root, config)?;
            let origin = matches!(base, Base::Origin);
            let listed = worktrees(root)?;
            let task = Task::from_worktrees(root, &project.dir, config, &name, &listed)?;
            let has_config = project.config_path.is_some();
            // A drop deletes unmerged work, so it takes only the branch start named.
            let task = match drop {
                true => task.started(has_config, origin)?,
                false => task.checked_out_in(has_config, origin, &listed)?,
            };
            let started_in = std::env::current_dir().context("reading the current directory")?;
            let mut cwd = started_in.clone();
            // From inside the task's worktree, which goes, kit works from the main checkout, the
            // first worktree git lists from the common dir.
            let inside = |path: &Path| resolved(&started_in).starts_with(resolved(path));
            let moved = inside(task.home())
                || own_in(&listed, task.home()).is_some_and(|own| inside(&own.path));
            if moved {
                std::env::set_current_dir(&task.root)
                    .with_context(|| format!("changing to {}", task.root.display()))?;
                cwd = task.root.clone();
            }
            // Gitea is reached only with an origin, and only once nothing refuses.
            let steps = if drop {
                discard_listed(&task, &cwd, &base, &listed, |branch| {
                    pr::close_open(&Repo::find(ctx)?, branch)
                })?
            } else {
                land_listed(&task, &cwd, &base, &listed, |branch| {
                    pr::landings(&Repo::find(ctx)?, branch)
                })?
            };
            // The calling shell still stands in the folder kit removed.
            let gone = moved && fs::symlink_metadata(&started_in).is_err();
            if ctx.json {
                let (cwd_removed, work_from) = match gone {
                    true => (Some(started_in.as_path()), Some(task.root.as_path())),
                    false => (None, None),
                };
                print_json(&Landed { steps: &steps, cwd_removed, work_from })?;
            } else {
                for step in &steps {
                    match &step.reason {
                        Some(reason) => println!("{} {}: {reason}", step.action, step.what),
                        None => println!("{} {}", step.action, step.what),
                    }
                }
                if gone {
                    let (gone, root) = (started_in.display(), task.root.display());
                    println!(
                        "removed the current directory {gone}: work from the main checkout {root}"
                    );
                }
            }
            match steps.iter().filter(|step| step.action == "kept").count() {
                0 => Ok(()),
                kept if drop => bail!("{kept} kept: the task is not fully dropped"),
                kept => bail!("{kept} kept: the task is not fully landed"),
            }
        }
        Command::Sync { targets, check: true, onto } => {
            let project =
                ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
            let (root, config) = (project.repo_root(), &project.config.task);
            let base = Base::find(root, config)?;
            let config = project.config_path.is_some().then_some(config);
            let checked = check(root, &base, config, &targets, onto.as_deref())?;
            if ctx.json {
                print_json(&checked)?;
            } else {
                checked.iter().for_each(Checked::print);
            }
            let failed = |each: &&Checked| each.error.is_some() || !each.conflicts.is_empty();
            match checked.iter().filter(failed).count() {
                0 => Ok(()),
                n => bail!("{n} of {} branches do not merge cleanly", checked.len()),
            }
        }
        Command::Sync { targets, check: false, .. } => {
            let project =
                ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
            let dir = match targets.as_slice() {
                [] => project.repo_root().to_owned(),
                [name] => {
                    let root = project.repo_root();
                    let task = Task::new(root, &project.dir, &project.config.task, name)?;
                    let home = task.home().to_owned();
                    let mut linked = worktrees(root)?.into_iter().skip(1);
                    if !home.is_dir() || !linked.any(|worktree| worktree.at(&home)) {
                        return Err(usage(format!("{}: no worktree of {name}", home.display())));
                    }
                    home
                }
                _ => return Err(usage("sync takes one NAME; give several branches to --check")),
            };
            let synced = sync(&dir, &Base::find(&dir, &project.config.task)?)?;
            let onto = format!("{} {}", synced.onto, short(&synced.sha));
            if ctx.json {
                print_json(&synced)?;
            } else if synced.commits == 0 {
                println!("{} up to date with {onto}", synced.branch);
            } else if synced.conflicts.is_empty() {
                let (commits, files) = (synced.commits, synced.files);
                println!("merged {onto} into {}: {commits} commits, {files} files", synced.branch);
            } else {
                for conflict in &synced.conflicts {
                    let ranges: Vec<String> = conflict
                        .lines
                        .iter()
                        .map(|(start, end)| format!("{start}-{end}"))
                        .collect();
                    match ranges.is_empty() {
                        true => println!("conflict {}: {}", conflict.path, conflict.kind),
                        false => println!("conflict {}: {}", conflict.path, ranges.join(", ")),
                    }
                }
            }
            match synced.conflicts.len() {
                0 => Ok(()),
                n => bail!(
                    "merging {onto} into {}: {n} files conflict; resolve them and commit, or \
                     git merge --abort",
                    synced.branch
                ),
            }
        }
    }
}

/// `path` of `[task] worktrees` as the main checkout `main` sees it: absolute, under `~/`, or
/// relative to `main`.
fn resolve_in(main: &Path, path: &Path) -> Result<PathBuf> {
    Ok(lexical(&match path.strip_prefix("~") {
        Ok(rest) => project::home()?.join(rest),
        Err(_) => main.join(path),
    }))
}

/// The folder all tasks share: the part of `[task] worktrees` `template` up to the first part
/// with `{name}`.
fn shared_dir(main: &Path, template: &str) -> Result<PathBuf> {
    let shared: PathBuf = Path::new(template)
        .components()
        .take_while(|part| !part.as_os_str().to_string_lossy().contains("{name}"))
        .collect();
    resolve_in(main, &shared)
}

/// The task name of the worktree at `path` when `[task] worktrees` `template` would put a task's
/// worktree there, else None: the part of `path` under the shared folder must have the shape of
/// the template after it, such as `NAME/app` for `wt/{name}/app`, or `NAME-wt` for `{name}-wt`.
fn task_name(main: &Path, template: &str, path: &Path) -> Option<String> {
    // Without {name} the template is the shared folder, and the name is the folder below it.
    let full = match template.contains("{name}") {
        true => template.to_owned(),
        false => format!("{}/{{name}}", template.trim_end_matches('/')),
    };
    let shared = resolved(&shared_dir(main, &full).ok()?);
    let real = resolved(path);
    let rest: Vec<String> = real
        .strip_prefix(&shared)
        .ok()?
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    let shape: Vec<String> = Path::new(&full)
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .skip_while(|part| !part.contains("{name}"))
        .collect();
    if shape.len() != rest.len() {
        return None;
    }
    // The first part's literal text fixes the name's length, also with `{name}` in it twice.
    let (part, found) = (&shape[0], &rest[0]);
    let times = part.matches("{name}").count();
    let literal = part.len() - times * "{name}".len();
    let length = found.len().checked_sub(literal).filter(|n| n % times == 0)? / times;
    let before = part.find("{name}")?;
    let name = found.get(before..before + length)?;
    let named = shape.iter().zip(&rest).all(|(part, found)| part.replace("{name}", name) == *found);
    (named && !name.is_empty()).then(|| name.to_owned())
}

/// A task: its name and branch, the main checkout, the project's folder in a checkout (empty at
/// the top, `sub` for a sub-project's kit.toml), the path of its worktree, and the folder of
/// `[task] worktrees` all tasks share.
struct Task {
    root: PathBuf,
    dir: PathBuf,
    name: String,
    branch: String,
    home: PathBuf,
    shared: PathBuf,
}

impl Task {
    /// The task NAME of the repository around `dir`, of the project in the folder `folder` of
    /// each checkout; exits 2 for a name that cannot be both a directory and a branch.
    fn new(dir: &Path, folder: &Path, config: &TaskConfig, name: &str) -> Result<Task> {
        let listed = worktrees(dir)?;
        Self::from_worktrees(dir, folder, config, name, &listed)
    }

    /// As `Task::new`, reusing a `worktrees` listing already read.
    fn from_worktrees(
        dir: &Path,
        folder: &Path,
        config: &TaskConfig,
        name: &str,
        listed: &[Worktree],
    ) -> Result<Task> {
        let branch = branch_name(dir, &config.branch_prefix, name)?;
        let main = listed.first().context("git lists no worktrees")?;
        let template = config.worktrees.as_deref().unwrap_or(".claude/worktrees");
        let resolve = |path: &Path| resolve_in(&main.path, path);
        let home = resolve(&match template.contains("{name}") {
            true => PathBuf::from(template.replace("{name}", name)),
            false => Path::new(template).join(name),
        })?;
        let shared = shared_dir(&main.path, template)?;
        if resolved(&main.path).starts_with(resolved(&home)) {
            let worktrees = format!("[task] worktrees = {template:?}");
            return Err(usage(format!("{worktrees} puts {name} at the main checkout or above")));
        }
        let (root, dir, name) = (main.path.clone(), folder.to_owned(), name.to_owned());
        Ok(Task { root, dir, name, branch, home, shared })
    }

    /// The path of the task's worktree, by `[task] worktrees` of the kit.toml around the current
    /// directory.
    fn home(&self) -> &Path {
        &self.home
    }

    /// Removes the folders between the task's removed worktree and the part of `[task]
    /// worktrees` all tasks share, such as `t1/` of `wt/{name}/app`, while they are empty and
    /// hold no `cwd`.
    fn remove_empty_parents(&self, cwd: &Path) {
        let cwd = resolved(cwd);
        let mut dir = self.home.parent();
        while let Some(path) = dir.filter(|path| path.starts_with(&self.shared)) {
            if path == self.shared
                || cwd.starts_with(resolved(path))
                || fs::remove_dir(path).is_err()
            {
                break;
            }
            dir = path.parent();
        }
    }

    /// The task as its worktree has it: the branch checked out there, or on a detached HEAD
    /// the `branch_prefix` of the project's kit.toml in the worktree. The main checkout may
    /// predate a kit.toml the task itself adds, so its settings count only without those, and a
    /// checkout without kit.toml (`has_config` false) takes origin's when there is an `origin`,
    /// else its own, as `start` did.
    #[cfg(test)]
    fn checked_out(self, has_config: bool, origin: bool) -> Result<Task> {
        let listed = worktrees(&self.root)?;
        self.checked_out_in(has_config, origin, &listed)
    }

    /// As `checked_out`, reusing a `worktrees` listing already read.
    fn checked_out_in(self, has_config: bool, origin: bool, listed: &[Worktree]) -> Result<Task> {
        if let Some(worktree) = own_in(listed, self.home()) {
            if let Some(branch) = &worktree.branch {
                return Ok(Task { branch: branch.clone(), ..self });
            }
            let file = worktree.path.join(&self.dir).join("kit.toml");
            if file.is_file() {
                let branch = branch_name(&self.root, &branch_prefix(&file)?, &self.name)?;
                return Ok(Task { branch, ..self });
            }
        }
        self.started(has_config, origin)
    }

    /// The task as `start` named it, whatever its worktree has checked out: by the kit.toml
    /// around the current directory (`has_config`), else by origin's `branch_prefix` when there
    /// is an `origin`, else by the checkout's. The worktree's path stays the local one.
    fn started(self, has_config: bool, origin: bool) -> Result<Task> {
        if has_config || !origin {
            return Ok(self);
        }
        let remote = fetch(&self.root, &default_branch(&self.root)?)?;
        let prefix = remote_config(&self.root, &remote)?.branch_prefix;
        Ok(Task { branch: branch_name(&self.root, &prefix, &self.name)?, ..self })
    }
}

/// The linked worktree at `home` in `listed`, if git lists one.
fn own_in<'a>(listed: &'a [Worktree], home: &Path) -> Option<&'a Worktree> {
    listed.iter().skip(1).find(|worktree| worktree.at(home))
}

/// The branch PREFIX+NAME; exits 2 for a name that cannot be both a directory and a branch.
fn branch_name(dir: &Path, prefix: &str, name: &str) -> Result<String> {
    let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let branch = format!("{prefix}{name}");
    let valid = git(dir, &["check-ref-format", &format!("refs/heads/{branch}")]).is_ok();
    if name.is_empty() || name.starts_with(['.', '-']) || !plain || !valid {
        return Err(usage(format!("{name:?}: a task name is letters, digits, '.', '_', '-'")));
    }
    Ok(branch)
}

/// `[task] branch_prefix` of the kit.toml `file`, whatever else it holds; none is empty.
fn branch_prefix(file: &Path) -> Result<String> {
    let invalid = |error: String| usage(format!("{}: {error}", file.display()));
    let text = fs::read_to_string(file).map_err(|error| invalid(error.to_string()))?;
    let table: toml::Table = toml::from_str(&text).map_err(|error| invalid(error.to_string()))?;
    // A wrong type is no prefix to fall back from: land could then take another task's branch.
    let task = match table.get("task") {
        None => return Ok(String::new()),
        Some(task) => task.as_table().ok_or_else(|| invalid("task is not a table".into()))?,
    };
    match task.get("branch_prefix") {
        None => Ok(String::new()),
        Some(prefix) => prefix
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("task.branch_prefix is not a string".into())),
    }
}

/// `[task]` of the kit.toml on `remote`, origin's default branch: a checkout without kit.toml
/// may predate the one the project has now.
fn remote_config(root: &Path, remote: &str) -> Result<TaskConfig> {
    let spec = format!("{remote}:kit.toml");
    if git(root, &["cat-file", "-e", &spec]).is_err() {
        return Ok(TaskConfig::default());
    }
    let text = git(root, &["show", &spec])?;
    let config = project::parse(&text).map_err(|error| usage(format!("{spec}: {error}")))?;
    Ok(config.task)
}

#[derive(Serialize)]
struct Started {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<PathBuf>,
    branch: String,
    base: String,
    head: String,
}

fn start(ctx: &Ctx, base: &Base, name: &str, from: Option<&str>, sparse: &[String]) -> Result<()> {
    let project = ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
    let task = Task::new(project.repo_root(), &project.dir, &project.config.task, name)?;
    let root = &task.root.clone();
    // The worktree's path comes from the local kit.toml only, so it is checked before origin.
    let path = &task.home().to_owned();
    // A worktree inside the main checkout would show there as untracked files. The worktree
    // does not exist yet, so the trailing slash tells git it is a directory: a rule such as
    // `/.claude/worktrees/NAME/` matches directories only.
    if let Ok(relative) = resolved(path).strip_prefix(resolved(root)) {
        let mut dir = relative.as_os_str().to_owned();
        dir.push("/");
        let Some(ignored) = project::ignored(root, &[PathBuf::from(dir)]) else {
            let (root, relative) = (root.display(), relative.display());
            bail!("{root}: git check-ignore cannot tell whether git ignores {relative}");
        };
        if ignored.is_empty() {
            let first = relative.components().next().map(|part| part.as_os_str().to_string_lossy());
            let exclude = git(root, &["rev-parse", "--git-path", "info/exclude"]);
            return Err(usage(format!(
                "{}: git does not ignore {}; add {}/ to .gitignore or {} first",
                root.display(),
                relative.display(),
                first.unwrap_or_default(),
                exclude.as_deref().unwrap_or(".git/info/exclude")
            )));
        }
    }
    if path.exists() {
        return Err(usage(format!("{} exists", path.display())));
    }
    // origin's default branch and its fetched ref, fetched once and only when needed: for the
    // base, or for `[task]` in a checkout without kit.toml. Without an origin `[task]` comes
    // from the checkout.
    let mut default = None;
    let fetched;
    let (config, task) = match (&project.config_path, base) {
        (Some(_), _) | (None, Base::Local(_)) => (&project.config.task, task),
        (None, Base::Origin) => {
            // `[task]` comes from origin's default branch, whatever the base; `worktrees` stays
            // the local default.
            let (branch, remote) = base.fetch(root)?;
            fetched = remote_config(root, &remote)?;
            default = Some((branch, remote));
            let branch = branch_name(root, &fetched.branch_prefix, name)?;
            (&fetched, Task { branch, ..task })
        }
    };
    let branch = &task.branch;
    if git(root, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).is_ok() {
        return Err(usage(format!("the branch {branch} exists")));
    }
    if let Some(from) = from.filter(|from| from.starts_with("origin/")) {
        base.refuse_remote("--from", from)?;
    }
    let (named, commit) = match from.map(|from| (from, from.strip_prefix("origin/"))) {
        None | Some((_, Some("HEAD"))) => {
            let (branch, remote) = match default {
                Some(default) => default,
                None => base.fetch(root)?,
            };
            (from.map_or(branch, str::to_owned), remote)
        }
        Some((from, Some(name))) => match default {
            Some((branch, remote)) if branch == name => (from.to_owned(), remote),
            _ => (from.to_owned(), fetch_branch(root, name, &format!("--from {from}"))?),
        },
        Some((from, None)) => {
            let commit = format!("{from}^{{commit}}");
            let found = git(root, &["rev-parse", "--verify", "-q", "--end-of-options", &commit]);
            let found = found.map_err(|_| usage(format!("--from {from}: no such commit")))?;
            (from.to_owned(), found)
        }
    };
    let patterns: Vec<String> = config.sparse.iter().chain(sparse).cloned().collect();
    let path_text = path.to_string_lossy();
    let mut add = vec!["worktree", "add", "-q", "--no-track", "-b", branch];
    if !patterns.is_empty() {
        add.push("--no-checkout");
    }
    add.extend([path_text.as_ref(), commit.as_str()]);
    git(root, &add)?;
    let of = from.map_or_else(|| base.shown(&named), str::to_owned);
    let hint = match base {
        Base::Origin => {
            "commit it (and push it, for a branch of origin), or pass another --from REF"
        }
        Base::Local(_) => "commit it, or pass another --from REF",
    };
    let folder = Folder { dir: &task.dir, of: &of, hint };
    // land without an origin tells the task's own commits from the base by this; failing to
    // record it undoes the worktree as a failed checkout does.
    let recorded = git(root, &["rev-parse", &format!("refs/heads/{branch}")])
        .and_then(|begun| git(root, &["config", &format!("branch.{branch}.kitStart"), &begun]))
        .map_err(Unprepared::Checkout);
    let prepared =
        recorded.and_then(|_| prepare(path, branch, &patterns, &folder, &config.bootstrap, false));
    match prepared {
        Ok(()) => {}
        Err(Unprepared::Checkout(error)) => {
            // Nothing of the task is in the new worktree yet, so undoing it lets a rerun start
            // afresh.
            let removed = git(root, &["worktree", "remove", "--force", &path_text]);
            let note = match removed.and_then(|_| git(root, &["branch", "-q", "-D", branch])) {
                Ok(_) => format!("removed the new worktree and the branch {branch}"),
                Err(_) if path.exists() => {
                    format!("the worktree {path_text} and the branch {branch} stay")
                }
                Err(_) => format!("removed the new worktree, the branch {branch} stays"),
            };
            return Err(noted(error, &note));
        }
        Err(Unprepared::Bootstrap(error)) => {
            return Err(noted(error, &format!("the worktree stays at {path_text}")));
        }
    }
    let head = git(path, &["rev-parse", "HEAD"])?;
    let project = sub_folder(path, &task.dir);
    let started =
        Started { path: path.to_owned(), project, branch: branch.clone(), base: named, head };
    if ctx.json {
        return print_json(&started);
    }
    let (path, branch) = (started.path.display(), &started.branch);
    match from {
        Some(from) => println!("{path} {branch} from {from} {}", short(&started.head)),
        None => println!("{path} {branch}"),
    }
    print_project(started.project.as_deref());
    Ok(())
}

/// Fetches origin's `branch` into its remote-tracking ref; exit 2 naming `what` when origin
/// answers without the branch.
fn fetch_branch(dir: &Path, branch: &str, what: &str) -> Result<String> {
    fetch(dir, branch).map_err(|error| {
        // Only origin answering without the branch is a bad name; a network or access failure
        // is git's error, and an origin that gave no answer is not asked again (git_raw would
        // refuse it too).
        if error.is::<NoAnswer>() {
            return error;
        }
        let head = format!("refs/heads/{branch}");
        match git(dir, &["ls-remote", "--heads", "origin", &head]) {
            Ok(list) if list.is_empty() => usage(format!("{what}: not on origin")),
            _ => error,
        }
    })
}

/// With sparse `patterns`, sets them in the worktree at `path`, added with `--no-checkout`, and
/// checks out `target` there.
fn sparse_checkout(path: &Path, target: &str, patterns: &[String]) -> Result<()> {
    if patterns.is_empty() {
        return Ok(());
    }
    let mut set = vec!["sparse-checkout", "set", "--no-cone"];
    set.extend(patterns.iter().map(String::as_str));
    git(path, &set)?;
    git(path, &["checkout", "-q", target]).map(drop)
}

/// Runs the `[task] bootstrap` commands in the worktree at `path`, their output on stderr so
/// stdout keeps kit's lines. With `group`, the process group of a temporary worktree, each runs
/// in it, where what it leaves running stays until kit ends the group with the worktree, also
/// on a signal, as a Ctrl-C reaches only kit then; a signal between two commands starts no
/// further one.
fn bootstrap(path: &Path, commands: &[String], group: Option<i32>) -> Result<()> {
    let interrupted = || group.is_some() && process::interrupted() != 0;
    for command in commands {
        if interrupted() {
            bail!("bootstrap: interrupted");
        }
        eprintln!("kit: {command}");
        let mut shell = Process::new("sh");
        shell.args(["-c", command]).current_dir(path).stdin(Stdio::null());
        shell.stdout(std::io::stderr());
        if let Some(pgid) = group {
            shell.process_group(pgid);
        }
        let mut child = shell.spawn().with_context(|| format!("starting {command}"))?;
        let waiting = || format!("waiting for bootstrap `{command}`");
        if group.is_some() {
            let pid = i32::try_from(child.id()).map_err(anyhow::Error::from);
            let end = pid.and_then(|pid| process::wait(pid, None));
            // On a signal, or when kit cannot wait, the group ends before the error.
            if !matches!(end, Ok(process::End::Exited)) {
                end_group();
                let _ = child.wait();
                end.with_context(waiting)?;
                bail!("bootstrap `{command}`: interrupted");
            }
        }
        let status = child.wait().with_context(waiting)?;
        if interrupted() {
            bail!("bootstrap `{command}`: interrupted");
        }
        if !status.success() {
            bail!("bootstrap `{command}` failed ({status})");
        }
    }
    Ok(())
}

/// The leader of the process group the temporary worktree's bootstrap commands run in: a shell
/// reading a pipe kit holds, which kills its whole group once the pipe closes, so the group
/// ends with kit also when kit is killed with SIGKILL. Unreaped until kit ends the group, it
/// keeps the group's id from passing to another process. With it, the group's record.
static GROUP: Mutex<Option<(Child, PathBuf)>> = Mutex::new(None);

/// Where the bootstrap group of the temporary worktree at `path` is recorded: `HASH-PID.group`
/// beside it, so the sweep that removes a killed run's worktree stops that group first, for
/// when its leader is gone too.
fn group_record(path: &Path) -> PathBuf {
    path.with_extension("group")
}

/// Starts the bootstrap's process group for the temporary worktree at `path`, records it and
/// returns its id.
fn start_group(path: &Path) -> Result<i32> {
    let script = "cat >/dev/null; kill -9 0";
    let mut sentinel = Process::new("sh");
    sentinel.args(["-c", script]);
    sentinel.stdin(Stdio::piped()).stdout(Stdio::null()).process_group(0);
    let mut leader = sentinel.spawn().context("starting the bootstrap's process group")?;
    let pgid = i32::try_from(leader.id())?;
    let command = ["sh", "-c", script].map(str::to_owned);
    let record = group_record(path);
    // On an error the group is killed already; reaping its leader is left.
    let null = Path::new("/dev/null");
    if let Err(error) = process::register_at(Ok(record.clone()), pgid, &command, path, null, None) {
        let _ = leader.wait();
        return Err(error);
    }
    *GROUP.lock().unwrap_or_else(PoisonError::into_inner) = Some((leader, record));
    Ok(pgid)
}

/// Ends the bootstrap's process group, every command's leftovers with it: SIGINT, SIGTERM at 3 s,
/// then SIGKILL to what is left at 5 s. Its record goes once the group has ended.
fn end_group() {
    let group = GROUP.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some((mut leader, record)) = group else { return };
    match process::stop_group(&mut leader) {
        Ok(_) => drop(fs::remove_file(record)),
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "kit: warning: ending the bootstrap's processes: {error:#}"
            );
        }
    }
}

/// Stops the bootstrap group a killed run recorded at `record`, as `end_group` would have, and
/// removes the record; a record kit cannot read and a group kit may not signal are a warning.
/// A group that outlives SIGKILL keeps its record, and the sweep its folder (`Left::Stays`); a
/// signal kit caught stops the sweep (`Left::Interrupted`), the record kept for a later one.
fn stop_left_group(record: &Path) -> Left {
    let warn = |problem: String| {
        let _ = writeln!(std::io::stderr(), "kit: warning: {}: {problem}", record.display());
    };
    let left = match process::read_at(record) {
        Ok(None) => return Left::Gone,
        Ok(Some(group)) => match process::stop_record(&group) {
            Ok(process::Stopped::Ended) => Left::Gone,
            Ok(process::Stopped::Signalled) => {
                let (pgid, mut stderr) = (group.pgid, std::io::stderr());
                let _ =
                    writeln!(stderr, "kit: stopped bootstrap group {pgid}, left by a killed run");
                Left::Gone
            }
            Ok(process::Stopped::Forbidden) => {
                warn(format!("kit may not signal process group {}", group.pgid));
                Left::Gone
            }
            Err(_) if process::interrupted() != 0 => return Left::Interrupted,
            Err(error) => {
                warn(format!("{error:#}"));
                return Left::Stays;
            }
        },
        Err(error) => {
            warn(format!("{error:#}"));
            Left::Gone
        }
    };
    let _ = fs::remove_file(record);
    left
}

/// What `stop_left_group` left of a killed run's bootstrap group.
enum Left {
    /// The group has ended or kit cannot end it: the sweep goes on.
    Gone,
    /// The group still runs: its folder stays.
    Stays,
    /// kit caught a signal: the sweep stops.
    Interrupted,
}

/// The path of the temporary worktree kit has not removed yet, and the worktree it was added
/// from, for `remove_temporary`.
static TEMPORARY: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

/// A detached worktree of a commit for one run, under kit's state directory; dropping it
/// removes it.
pub struct Temporary {
    pub path: PathBuf,
    /// The lock on `HASH-PID.lock` that tells a sweep the run still uses the worktree.
    lock: Option<fs::File>,
}

/// Adds a detached worktree of `commit` from the worktree at `root`, with the `[task]` sparse
/// patterns and bootstrap commands, the latter run in its folder `folder`, as `kit task start`
/// adds one; `what` names the commit in an error. Exits 2 when kit's state directory lies
/// inside `root`. The run holds a lock on `HASH-PID.lock` beside the folder while the worktree
/// lives, so a sweep by another kit leaves it alone.
pub fn temporary(
    root: &Path,
    folder: &Path,
    commit: &str,
    what: &str,
    config: &TaskConfig,
) -> Result<Temporary> {
    // A run has one: a second would share the first's lock file and leave its group to nobody.
    if let Some((held, _)) = temporary_lock().as_ref() {
        bail!("this run has a temporary worktree already, {}", held.display());
    }
    let path = temporary_path(root)?;
    let dir = path.parent().context("a worktree without a folder")?.to_owned();
    let dir = dir.as_path();
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    sweep_temporary(dir, root, crate::dev::stop_in);
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let lock_path = path.with_extension("lock");
    // A sweep may remove the lock file between its opening and its lock: then it takes another.
    let lock = loop {
        let lock = crate::slot::try_lock(&lock_path)?;
        let lock = lock.with_context(|| format!("{} is locked by another run", path.display()))?;
        if crate::slot::still_at(&lock, &lock_path) {
            break lock;
        }
    };
    match add_temporary(root, path, folder, commit, what, config) {
        Ok(mut worktree) => {
            worktree.lock = Some(lock);
            Ok(worktree)
        }
        Err(error) => {
            let _ = fs::remove_file(&lock_path);
            let _ = fs::remove_dir(dir);
            Err(error)
        }
    }
}

/// Where `temporary` adds this run's worktree of `root`, `HASH-PID` under kit's state
/// directory; exits 2 when that lies inside `root`, so a command can check it before it starts
/// anything.
pub fn temporary_path(root: &Path) -> Result<PathBuf> {
    let hash = root_hash(root);
    let name = format!("{}-{}", &hash[..8], std::process::id());
    let path = state_dir()?.join("worktrees").join(name);
    if path.starts_with(root) {
        return Err(usage(format!("{}: kit's state directory is in the worktree", path.display())));
    }
    Ok(path)
}

/// The kit pid in the name of a temporary worktree's folder, `HASH-PID`.
fn temporary_pid(name: &str) -> Option<i32> {
    let (hash, pid) = name.split_once('-')?;
    let hash = hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    pid.parse::<i32>().ok().filter(|&pid| hash && pid > 0)
}

/// Removes the temporary worktrees in `dir` that a killed kit left: a folder whose pid does not
/// run and whose lock kit takes at once, so a run in another PID namespace keeps its own. First
/// the bootstrap group the run recorded stops and `stop_in` stops the dev servers that run
/// there (a server that may still run keeps the folder), then the worktree goes from the repository
/// its `.git` file names; a folder without one goes, with `root`'s entry for it.
fn sweep_temporary(dir: &Path, root: &Path, stop_in: impl Fn(&Path) -> bool) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let files: Vec<String> =
        entries.flatten().filter_map(|entry| entry.file_name().into_string().ok()).collect();
    // A folder, its lock file, its group's record and the record's temporary file count once; a
    // run killed before git added the folder leaves the lock file alone, one whose folder kit
    // removed may leave the record.
    let names: std::collections::BTreeSet<&str> =
        files.iter().filter_map(|file| file.split('.').next()).collect();
    for name in names {
        if process::interrupted() != 0 {
            return;
        }
        let Some(pid) = temporary_pid(name) else { continue };
        let path = dir.join(name);
        let lock_path = path.with_extension("lock");
        // A process that started after the run wrote its first file only reuses the killed
        // run's pid; a lock file a sweep made later does not count.
        let files_of_run = [&lock_path, &path, &group_record(&path)];
        let written = files_of_run
            .into_iter()
            .filter_map(|file| fs::symlink_metadata(file).ok()?.modified().ok())
            .min();
        if process::writer_alive_since(pid, written) {
            continue;
        }
        let Ok(Some(lock)) = crate::slot::try_lock(&lock_path) else { continue };
        // A lock file another sweep removed meanwhile is not this folder's lock.
        if !crate::slot::still_at(&lock, &lock_path) {
            continue;
        }
        // What the run's bootstrap left running stops before its folder goes.
        match stop_left_group(&group_record(&path)) {
            Left::Gone => {}
            Left::Stays => continue,
            Left::Interrupted => return,
        }
        // A record's temporary file that a kill left behind.
        for file in files.iter().filter(|file| file.starts_with(&format!("{name}."))) {
            if file.ends_with(".tmp") {
                let _ = fs::remove_file(dir.join(file));
            }
        }
        if fs::symlink_metadata(&path).is_ok() {
            // A server that may still run there keeps the folder, after stop_in's warning.
            if !stop_in(&path) {
                continue;
            }
            // `gitdir: REPO/.git/worktrees/NAME`, relative to the folder or absolute: git runs
            // in REPO/.git, which works for a bare repository too.
            let gitdir = fs::read_to_string(path.join(".git")).ok();
            let gitdir = gitdir.as_deref().and_then(|text| text.trim().strip_prefix("gitdir: "));
            let gitdir = gitdir.map(|gitdir| path.join(gitdir));
            let common = gitdir.as_deref().and_then(|gitdir| gitdir.parent()?.parent());
            let repo = common.filter(|common| common.is_dir()).unwrap_or(root);
            if !remove_temporary_folder(repo, &path) {
                continue;
            }
            let path = path.display();
            let _ = writeln!(std::io::stderr(), "kit: removed {path}, left by a killed run");
        }
        let _ = fs::remove_file(&lock_path);
    }
}

/// Removes the worktree at `path` from the repository `repo` with `git worktree remove --force
/// --force`, which also takes the lock an interrupted add leaves; when git cannot remove the
/// folder, kit does and has git drop the entry. Returns whether the folder is gone, after a
/// warning when it is not.
fn remove_temporary_folder(repo: &Path, path: &Path) -> bool {
    let path_text = path.to_string_lossy();
    let remove = ["worktree", "remove", "--force", "--force", &path_text];
    let removed = git(repo, &remove);
    if !path.exists() {
        return true;
    }
    match fs::remove_dir_all(path) {
        Ok(()) => {
            drop(git(repo, &remove));
            true
        }
        Err(error) => {
            let error = removed.err().map_or(error.to_string(), |error| format!("{error:#}"));
            let _ = writeln!(std::io::stderr(), "kit: warning: removing {path_text}: {error}");
            false
        }
    }
}

/// Adds the temporary worktree at `path`.
fn add_temporary(
    root: &Path,
    path: PathBuf,
    folder: &Path,
    commit: &str,
    what: &str,
    config: &TaskConfig,
) -> Result<Temporary> {
    if path.exists() {
        bail!("{} exists: remove it with git worktree remove --force", path.display());
    }
    // Registered before git makes anything, so an interrupted add is removed too.
    *temporary_lock() = Some((path.clone(), root.to_owned()));
    let worktree = Temporary { path, lock: None };
    let path_text = worktree.path.to_string_lossy();
    let mut add = vec!["worktree", "add", "-q", "--detach"];
    if !config.sparse.is_empty() {
        add.push("--no-checkout");
    }
    add.extend([path_text.as_ref(), commit]);
    git(root, &add)?;
    let path = &worktree.path;
    let hint = "commit it (and push it, for a branch of origin), or compare another REF";
    let folder = Folder { dir: folder, of: what, hint };
    prepare(path, commit, &config.sparse, &folder, &config.bootstrap, true)?;
    Ok(worktree)
}

fn temporary_lock() -> MutexGuard<'static, Option<(PathBuf, PathBuf)>> {
    TEMPORARY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes the temporary worktree if kit has not yet: when it is dropped, and when a signal
/// interrupts the browser, which exits without dropping it, after the bootstrap's process
/// group. Twice `--force` also removes the
/// lock an interrupted add leaves; when git cannot remove the folder, kit does, and then git
/// drops its entry for the missing folder. Other worktrees' entries stay.
pub fn remove_temporary() {
    // What the bootstrap left running goes first, so nothing writes into the folder.
    end_group();
    let Some((path, root)) = temporary_lock().take() else { return };
    if remove_temporary_folder(&root, &path) {
        let _ = fs::remove_file(path.with_extension("lock"));
    }
    // The folder of temporary worktrees goes once it is empty.
    if let Some(dir) = path.parent() {
        forget_stale(&root, dir);
        let _ = fs::remove_dir(dir);
    }
}

/// Drops git's entries of kit's temporary worktrees in `dir`, named `HASH-PID`, whose folders
/// are gone and whose kit no longer runs, as an interrupted add or a killed run leaves them.
/// Other worktrees' entries stay.
fn forget_stale(root: &Path, dir: &Path) {
    let real = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    let Ok(list) = worktrees(root) else { return };
    for worktree in list.into_iter().skip(1) {
        let path = &worktree.path;
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
        let pid = temporary_pid(name);
        let in_dir = path.parent().is_some_and(|parent| parent == dir || parent == real);
        if in_dir
            && pid.is_some_and(|pid| !process::alive(pid))
            && fs::symlink_metadata(path).is_err()
        {
            let _ =
                git(root, &["worktree", "remove", "--force", "--force", &path.to_string_lossy()]);
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        remove_temporary();
    }
}

/// origin's default branch, from the HEAD it points to.
fn default_branch(root: &Path) -> Result<String> {
    let heads = git(root, &["ls-remote", "--symref", "origin", "HEAD"])?;
    let line = heads.lines().find_map(|line| line.strip_prefix("ref: refs/heads/"));
    let branch = line.and_then(|line| line.split('\t').next());
    branch.map(str::to_owned).ok_or_else(|| anyhow!("origin names no default branch"))
}

/// Whether the repository around `dir` has an origin remote.
fn has_origin(dir: &Path) -> bool {
    git(dir, &["remote", "get-url", "origin"]).is_ok()
}

/// The branch the task commands start from and merge: origin's default branch, which is read
/// only when a command needs it, or without an origin a local branch, None when none resolves.
enum Base {
    Origin,
    Local(Option<String>),
}

impl Base {
    /// The base of the repository around `dir`: origin when it has one, else the local branch
    /// that `config`'s `[task] base` names (exit 2 when it does not exist), else `main`, else
    /// `master`, else none.
    fn find(dir: &Path, config: &TaskConfig) -> Result<Base> {
        if has_origin(dir) {
            return Ok(Base::Origin);
        }
        local_base(dir, config).map(Base::Local)
    }

    /// The local base branch, for a command that needs it; exit 2 when none resolves.
    fn local(branch: &Option<String>) -> Result<String> {
        branch.clone().ok_or_else(|| {
            usage("no origin and no main or master branch: set [task] base in kit.toml")
        })
    }

    /// The base branch and the ref that holds it, origin's fetched first.
    fn fetch(&self, dir: &Path) -> Result<(String, String)> {
        match self {
            Base::Origin => {
                let branch = default_branch(dir)?;
                let remote = fetch(dir, &branch)?;
                Ok((branch, remote))
            }
            Base::Local(branch) => {
                let branch = Base::local(branch)?;
                let reference = format!("refs/heads/{branch}");
                Ok((branch, reference))
            }
        }
    }

    /// The base `branch` as messages name it: `origin/main`, or `main` without an origin.
    fn shown(&self, branch: &str) -> String {
        match self {
            Base::Origin => format!("origin/{branch}"),
            Base::Local(_) => branch.to_owned(),
        }
    }

    /// Exit 2 for an `origin/X` REF of `option` without an origin; None with one.
    fn refuse_remote(&self, option: &str, reference: &str) -> Result<()> {
        match self {
            Base::Origin => Ok(()),
            Base::Local(_) => {
                Err(usage(format!("{option} {reference}: the repository has no origin")))
            }
        }
    }
}

/// The base branch without an origin: `[task] base` of `config` (exit 2 when it does not exist
/// here), else `main`, else `master`, else none. It never follows what the main checkout has
/// checked out.
pub(crate) fn local_base(dir: &Path, config: &TaskConfig) -> Result<Option<String>> {
    git(dir, &["rev-parse", "--git-dir"]).map_err(|_| usage("not in a git repository"))?;
    let exists = |branch: &str| {
        git(dir, &["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")]).is_ok()
    };
    if let Some(base) = &config.base {
        return match exists(base) {
            true => Ok(Some(base.clone())),
            false => Err(usage(format!("[task] base = {base:?}: no such branch"))),
        };
    }
    Ok(["main", "master"].into_iter().find(|branch| exists(branch)).map(str::to_owned))
}

struct Worktree {
    path: PathBuf,
    head: Option<String>,
    branch: Option<String>,
    /// The reason `git worktree lock` gave, empty when it gave none, when it locked the worktree,
    /// which `git worktree remove` without `--force` then refuses.
    lock: Option<String>,
}

impl Worktree {
    /// Whether this is the worktree at `home`; git keeps listing one whose folder was deleted,
    /// at the path it had, which may reach `home` through a symbolic link.
    fn at(&self, home: &Path) -> bool {
        same(&self.path, home)
            || (fs::symlink_metadata(home).is_err() && resolved(&self.path) == resolved(home))
    }
}

/// The repository's worktrees, the main one first.
fn worktrees(dir: &Path) -> Result<Vec<Worktree>> {
    let list = git(dir, &["worktree", "list", "--porcelain"])
        .map_err(|_| usage("not in a git repository"))?;
    let mut found: Vec<Worktree> = Vec::new();
    for line in list.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = PathBuf::from(path);
            found.push(Worktree { path, head: None, branch: None, lock: None });
        } else if let (Some(head), Some(last)) = (line.strip_prefix("HEAD "), found.last_mut()) {
            last.head = Some(head.to_owned());
        } else if let (Some(branch), Some(last)) =
            (line.strip_prefix("branch refs/heads/"), found.last_mut())
        {
            last.branch = Some(branch.to_owned());
        } else if let (Some(reason), Some(last)) = (line.strip_prefix("locked"), found.last_mut())
            && (reason.is_empty() || reason.starts_with(' '))
        {
            last.lock = Some(reason.trim_start().to_owned());
        }
    }
    Ok(found)
}

/// What `task land` did to one thing: `deleted`, `stopped` for a dev server or a scratch db,
/// `skipped` when there was nothing to delete, `kept` when it stays for a reason, or `stays` for
/// a scratch db land could not remove, which its `--keep` ends later.
#[derive(Serialize)]
struct Step {
    action: &'static str,
    what: String,
    reason: Option<String>,
    /// The container of a scratch db that stays, when docker listed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

/// What `kit task land --json` prints: its steps and, when it removed the current directory it
/// started in, that directory and the main checkout to work from.
#[derive(Serialize)]
struct Landed<'a> {
    steps: &'a [Step],
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd_removed: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    work_from: Option<&'a Path>,
}

/// Whether `a` and `b` are one directory, which their spellings do not show where the file
/// system ignores case.
fn same(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

fn step(action: &'static str, what: impl Into<String>, reason: Option<String>) -> Step {
    Step { action, what: what.into(), reason, id: None }
}

/// Removes the task's worktree only when its HEAD is in the merged work — any of its merged PRs'
/// heads, origin's base branch(es), or the local base branch — so the worktree of a later task
/// with the same name stays; otherwise the reason it stays. A worktree whose folder was deleted
/// loses only git's entry. The dev servers of the project in its folder `dir` stop first, each
/// with a step, and only once nothing else keeps the worktree.
fn remove_worktree(
    root: &Path,
    worktree: &Worktree,
    dir: &Path,
    evidence: &Evidence,
    base_refs: &[String],
    steps: &mut Vec<Step>,
) -> Result<(), String> {
    let head = worktree.head.as_deref().ok_or("git lists no HEAD for it")?;
    let in_any_base =
        || base_refs.iter().any(|r| git(root, &["merge-base", "--is-ancestor", head, r]).is_ok());
    match evidence {
        Evidence::Prs { prs, .. } => {
            if !in_any_base() {
                let mut included = false;
                let mut fetch_error: Option<String> = None;
                for pr in prs {
                    // Gitea's merge commit from `kit pr merge --update` can be the PR's head and
                    // exist only on origin; Gitea keeps it at refs/pull/N/head after deleting the
                    // branch.
                    let commit = format!("{}^{{commit}}", pr.head_sha);
                    if git(root, &["cat-file", "-e", &commit]).is_err() {
                        let pull = format!("refs/pull/{}/head", pr.number);
                        if let Err(error) = git(root, &["fetch", "-q", "origin", &pull]) {
                            fetch_error.get_or_insert_with(|| {
                                format!(
                                    "the PR's head {} is not in this repository: {error}",
                                    pr.head_sha
                                )
                            });
                            continue;
                        }
                    }
                    if git(root, &["merge-base", "--is-ancestor", head, &pr.head_sha]).is_ok() {
                        included = true;
                        break;
                    }
                }
                if !included {
                    if let Some(error) = fetch_error {
                        return Err(error);
                    }
                    let what = prs
                        .iter()
                        .map(|pr| format!("#{}", pr.number))
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(format!("HEAD {head} is not in {what}"));
                }
            }
        }
        Evidence::Local(base) => {
            let merged = format!("refs/heads/{base}");
            if git(root, &["merge-base", "--is-ancestor", head, &merged]).is_err() {
                return Err(format!("HEAD {head} is not in {base}"));
            }
        }
        Evidence::InBase(base) => {
            let merged = format!("refs/remotes/origin/{base}");
            if git(root, &["merge-base", "--is-ancestor", head, &merged]).is_err() {
                return Err(format!("HEAD {head} is not in origin/{base}"));
            }
        }
    }
    remove_stopped(root, worktree, dir, false, steps)
}

/// Stops the dev servers that run in `worktree`, of the project in its folder `dir`, then
/// removes it, by force with `force`: a `stopped` step for each server. Without `force`, a
/// worktree with changes or untracked files, which `git worktree remove` refuses, stays with its
/// servers running. A server that may still run, or whose pidfile kit cannot read, gets a
/// `kept` step and keeps the worktree, and the error says so. No server starts
/// there until the worktree has gone. Once the servers stopped, the detached runs there stop, and
/// one that does not gets a `kept` step and keeps the worktree too; then the scratch dbs go
/// (`kit db scratch`), a step each; one land cannot remove gets a `stays` step and does not keep
/// the worktree.
fn remove_stopped(
    root: &Path,
    worktree: &Worktree,
    dir: &Path,
    force: bool,
    steps: &mut Vec<Step>,
) -> Result<(), String> {
    let path = &worktree.path;
    if !force && fs::symlink_metadata(path).is_ok() {
        let status = git(path, &["status", "--porcelain", "--untracked-files=all"]);
        if !status.map_err(|error| error.to_string())?.is_empty() {
            return Err("it has changes or untracked files".into());
        }
    }
    let stopping = crate::dev::stop_under(path, dir);
    let mut running = Vec::new();
    for (server, stopped) in &stopping.servers {
        let what = format!("dev server {server}");
        steps.push(match stopped {
            Ok(_) => step("stopped", what, None),
            Err(error) => {
                running.push(what.clone());
                step("kept", what, Some(error.clone()))
            }
        });
    }
    // A detached kit test or kit run there would go on writing into a removed folder.
    let stops = if running.is_empty() { crate::detach::stop_under(path) } else { Vec::new() };
    for (id, stopped) in stops {
        let what = format!("detached run {id}");
        steps.push(match stopped {
            Ok(()) => step("stopped", what, None),
            Err(error) => {
                running.push(what.clone());
                step("kept", what, Some(format!("{error:#}")))
            }
        });
    }
    // A scratch db that docker could not remove leaves the worktree; its time ends it later.
    if running.is_empty() {
        for removal in crate::db::scratch::remove_under(path) {
            let what = format!("scratch db {}", removal.name);
            steps.push(match removal.error {
                None => step("stopped", what, None),
                Some(error) => Step { id: removal.id, ..step("stays", what, Some(error)) },
            });
        }
    }
    let removed = if running.is_empty() {
        let path = path.to_string_lossy();
        let mut remove = vec!["worktree", "remove"];
        if force {
            remove.extend(["--force", "--force"]);
        }
        remove.push(&path);
        git(root, &remove).map(drop).map_err(|error| error.to_string())
    } else {
        let running = running.join(", ");
        Err(format!("its {running} did not stop: stop it as its line says, then run this again"))
    };
    stopping.finish();
    removed
}

/// The agent's name, the pid and, when it names one that parses, the start time in Claude Code's
/// lock reason `claude agent NAME (pid N start S)`; None for any other reason.
fn claude_lock(reason: &str) -> Option<(&str, i32, Option<u64>)> {
    let rest = reason.strip_prefix("claude agent ")?.strip_suffix(')')?;
    let (name, inner) = rest.rsplit_once(" (pid ")?;
    let (pid, start) = match inner.split_once(" start ") {
        Some((pid, start)) => (pid, start.parse().ok()),
        None => (inner, None),
    };
    Some((name, pid.parse().ok()?, start))
}

/// Exit 1 when the task's worktree `own` is locked, saying why it stays; kit never unlocks or
/// forces it. Claude Code locks the worktree an agent works in with `claude agent NAME (pid N
/// start S)`, where N is the session's Claude Code process, shared by all its agents, which
/// keeps a worktree with commits locked for the session's life, and, on Linux, S its start in
/// clock ticks since boot, as in `/proc/PID/stat`, so a pid reused by another process is not
/// taken for the session. A start kit cannot read (hidepid, another user) counts as the
/// session's, and so does any on macOS, whose unit for S is unverified.
fn refuse_locked(own: Option<&Worktree>, drop: bool) -> Result<()> {
    let Some(Worktree { path, lock: Some(reason), .. }) = own else { return Ok(()) };
    let shown = path.display();
    let quoted = crate::shell::word(&path.to_string_lossy());
    let verb = if drop { "drop" } else { "land" };
    let Some((name, pid, start)) = claude_lock(reason) else {
        let reason = match reason.is_empty() {
            true => "no reason given".to_owned(),
            false => format!("reason: {reason}"),
        };
        bail!("{shown} is locked ({reason}): nothing deleted; kit leaves locked worktrees alone");
    };
    let recycled = |start: u64| {
        cfg!(target_os = "linux") && process::start_time(pid).is_some_and(|now| now != start)
    };
    if !process::alive(pid) || start.is_some_and(recycled) {
        bail!(
            "{shown} is locked, but the Claude Code session that locked it (pid {pid}) has ended: \
             nothing deleted; git worktree unlock {quoted}, then {verb} again"
        );
    }
    if process::lineage().contains(&pid) {
        bail!(
            "{shown} is locked by this Claude Code session for agent {name} (pid {pid}): nothing \
             deleted; kit cannot tell whether that agent still works there: if it has finished, \
             run git worktree unlock {quoted} and {verb} again"
        );
    }
    bail!(
        "{shown} is locked by a running Claude Code session for agent {name} (pid {pid}): nothing \
         deleted; {verb} it from that session, or once it ends"
    )
}

/// `path` without `.` and with each `..` dropping the part before it, by spelling alone.
fn lexical(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    clean
}

/// `path` with symbolic links resolved in the part of it that exists, as git and the file system
/// see it.
fn resolved(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = fs::canonicalize(existing) {
            return missing.iter().rev().fold(real, |path, part| path.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(part)) => {
                missing.push(part);
                existing = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// What `guard` found: the task's own worktree and the paths of the other worktrees with its
/// branch checked out.
struct Guarded<'a> {
    own: Option<&'a Worktree>,
    others: Vec<PathBuf>,
}

/// The check `land` and `--drop` make before anything else: exit 2 when the branch is the main
/// checkout's or `default`, the `base` branch, origin's default branch or the local one (a
/// checkout without an origin and without main/master may know none). Their other usage checks
/// follow, then `refuse_locked`.
fn guard<'a>(
    task: &Task,
    base: &Base,
    default: Option<&str>,
    listed: &'a [Worktree],
) -> Result<Guarded<'a>> {
    let branch = task.branch.as_str();
    let home = task.home();
    // Only the linked worktree at the task's path is removed, even on a detached HEAD; another
    // one with the task's branch checked out stays, and keeps the branch.
    let mut own = None;
    let mut others = Vec::new();
    for worktree in listed.iter().skip(1) {
        if worktree.at(home) && own.is_none() {
            own = Some(worktree);
        } else if worktree.branch.as_deref() == Some(branch) {
            others.push(worktree.path.clone());
        }
    }
    // Landing the base branch or the main checkout's would delete it. Other long-lived branches
    // are not detected.
    let checked_out = listed.first().and_then(|main| main.branch.as_deref());
    if checked_out == Some(branch) || default == Some(branch) {
        let why = match (default, base) {
            (None, _) => "the main checkout's branch",
            (Some(_), Base::Origin) => "origin's default branch or the main checkout's branch",
            (Some(_), Base::Local(_)) => "the base branch or the main checkout's branch",
        };
        return Err(usage(format!("{branch} is {why}, not a task")));
    }
    Ok(Guarded { own, others })
}

/// The SHA of `branch` on origin, by `git ls-remote`; none when origin has no such branch.
fn remote_sha(root: &Path, branch: &str) -> Result<Option<String>> {
    let reference = format!("refs/heads/{branch}");
    let heads = git(root, &["ls-remote", "--heads", "origin", &reference])?;
    Ok(heads.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == reference).then(|| sha.to_owned())
    }))
}

/// Deletes `branch` on origin at `sha` only: the lease refuses a push that landed on the branch
/// after ls-remote. `what` names it in the step.
fn delete_remote(root: &Path, branch: &str, sha: &str, what: String) -> Step {
    let lease = format!("--force-with-lease=refs/heads/{branch}:{sha}");
    match git(root, &["push", "-q", "origin", &lease, "--delete", branch]) {
        Ok(_) => step("deleted", what, None),
        Err(error) if error.is::<NoAnswer>() => {
            let reason = format!("{error}; the delete may have gone through: check git ls-remote");
            step("kept", what, Some(reason))
        }
        Err(error) => step("kept", what, Some(error.to_string())),
    }
}

/// A `kept` step for each other worktree with `branch` checked out.
fn kept_elsewhere(steps: &mut Vec<Step>, branch: &str, others: &[PathBuf]) {
    for path in others {
        let reason = format!("{branch} is checked out there");
        steps.push(step("kept", path.display().to_string(), Some(reason)));
    }
}

/// What shows that the task merged: its merged PRs, or without an origin the local base branch,
/// which holds the task's own commits, or for a task with no PR origin's default branch as
/// fetched, which holds its tip, so it has no commits of its own there.
enum Evidence {
    Prs { prs: Vec<Landing>, default_base: String },
    Local(String),
    InBase(String),
}

/// Exit 1 unless the task `branch` merged into the local branch `base`: its `tip`, the branch's
/// or without one its worktree's HEAD, is in `base` and, when `start` recorded the commit it
/// began at in `branch.B.kitStart` (a branch kit did not start has none), differs from it, so a
/// task with no commits of its own never counts as merged.
fn merged_locally(root: &Path, branch: &str, tip: &str, base: &str) -> Result<()> {
    let base_ref = format!("refs/heads/{base}");
    if git(root, &["merge-base", "--is-ancestor", tip, &base_ref]).is_err() {
        bail!("{branch} at {tip} is not in {base}, not merged: nothing deleted");
    }
    if git(root, &["config", "--get", &format!("branch.{branch}.kitStart")]).is_ok_and(|s| s == tip)
    {
        bail!("{branch} has no commits of its own; use --drop to remove it");
    }
    Ok(())
}

/// Deletes what the merged task left: the remote branch, the worktree, the local branch and
/// `runtime/NAME/`, each only when nothing in it is lost. With an origin `lookup` returns the
/// branch's PRs (its open PR, else every merged PR, else its newest closed PR); a branch with
/// no PR lands only when its tip, else its worktree's HEAD, is in origin's default branch as
/// fetched, and otherwise gets one `kept` step. Without an origin the task must have merged into
/// the local `base` (`merged_locally`).
#[cfg(test)]
fn land(
    task: &Task,
    cwd: &Path,
    base: &Base,
    lookup: impl FnOnce(&str) -> Result<Vec<Landing>>,
) -> Result<Vec<Step>> {
    let listed = worktrees(&task.root)?;
    land_listed(task, cwd, base, &listed, lookup)
}

/// As `land`, reusing a `worktrees` listing already read.
fn land_listed(
    task: &Task,
    cwd: &Path,
    base: &Base,
    listed: &[Worktree],
    lookup: impl FnOnce(&str) -> Result<Vec<Landing>>,
) -> Result<Vec<Step>> {
    let (root, branch) = (&task.root, task.branch.as_str());
    let home = task.home();
    // Guard the main checkout's branch before requiring a local base branch (so without origin
    // and main/master, landing the main checkout's branch names it instead of the missing base).
    let default = match base {
        Base::Origin => Some(default_branch(root)?),
        Base::Local(local) => local.clone(),
    };
    let Guarded { own, others } = guard(task, base, default.as_deref(), listed)?;
    let base_branch = match base {
        Base::Origin => default.expect("origin default resolved above"),
        Base::Local(local) => Base::local(local)?,
    };
    refuse_locked(own, false)?;
    let reference = format!("refs/heads/{branch}");
    // The branch's tip, or without a local branch its worktree's HEAD.
    let tip = git(root, &["rev-parse", "--verify", "-q", &reference]).ok();
    let tip = tip.or_else(|| own.and_then(|own| own.head.clone()));
    let evidence = match base {
        Base::Origin => {
            let prs = lookup(branch)?;
            if let Some(unmerged) = prs.iter().find(|pr| !pr.merged) {
                let (number, state) = (unmerged.number, &unmerged.state);
                bail!("#{number} from {branch} is {state}, not merged: nothing deleted");
            }
            if !prs.is_empty() {
                git(root, &["fetch", "-q", "--prune", "origin"])?;
                Evidence::Prs { prs, default_base: base_branch }
            } else {
                // A checkout made only to deploy or check a commit has no PR and nothing to lose.
                let tip = tip.ok_or_else(|| anyhow!("{branch} has no PR"))?;
                let remote = fetch(root, &base_branch)?;
                if git(root, &["merge-base", "--is-ancestor", &tip, &remote]).is_err() {
                    let reason = format!("no PR, and {tip} is not in origin/{base_branch}");
                    let reason = Some(format!("{reason}: nothing deleted"));
                    return Ok(vec![step("kept", format!("branch {branch}"), reason)]);
                }
                Evidence::InBase(base_branch)
            }
        }
        Base::Local(_) => {
            match tip {
                Some(tip) => merged_locally(root, branch, &tip, &base_branch)?,
                // Nothing to lose; runtime/NAME/ and the candidate may still be left.
                None if fs::symlink_metadata(root.join("runtime").join(&task.name)).is_ok() => {}
                None => bail!("{branch} has no branch or worktree to land"),
            }
            Evidence::Local(base_branch)
        }
    };
    let (base_refs, base_name) = match &evidence {
        Evidence::Prs { prs, default_base } => {
            let mut refs = Vec::new();
            for pr in prs {
                let r = format!("refs/remotes/origin/{}", pr.base);
                if !refs.contains(&r) {
                    refs.push(r);
                }
            }
            let def = format!("refs/remotes/origin/{default_base}");
            if !refs.contains(&def) {
                refs.push(def);
            }
            (refs, base.shown(&prs[0].base))
        }
        Evidence::Local(local) => (vec![format!("refs/heads/{local}")], local.clone()),
        Evidence::InBase(default) => {
            (vec![format!("refs/remotes/origin/{default}")], base.shown(default))
        }
    };
    let in_base = |commit: &str| {
        base_refs.iter().any(|r| git(root, &["merge-base", "--is-ancestor", commit, r]).is_ok())
    };
    let mut steps = Vec::new();

    let remote = format!("origin/{branch}");
    // Any merged PR's head, or a commit in the base: deleting the remote branch there loses
    // nothing.
    let matches_merged_head = |sha: &str| matches!(&evidence, Evidence::Prs { prs, .. } if prs.iter().any(|pr| pr.head_sha == sha));
    steps.push(match &evidence {
        Evidence::Local(_) => step("skipped", remote, Some("no origin".into())),
        Evidence::Prs { .. } | Evidence::InBase(_) => match remote_sha(root, branch)? {
            None => step("skipped", remote, Some("not on origin".into())),
            Some(sha) if matches_merged_head(&sha) || in_base(&sha) => {
                delete_remote(root, branch, &sha, remote)
            }
            Some(sha) => {
                let reason = match &evidence {
                    Evidence::Prs { .. } => format!("at {sha}, past the merged head"),
                    _ => format!("at {sha}, not in {base_name}"),
                };
                step("kept", remote, Some(reason))
            }
        },
    });

    // A worktree that stays may hold a later task with the same name, which owns runtime/NAME/.
    let mut kept_in = None;
    let worktree_stays = match own {
        None => {
            steps.push(step("skipped", home.display().to_string(), Some("none".into())));
            false
        }
        Some(worktree) => {
            let what = worktree.path.display().to_string();
            if worktree.branch.as_deref() == Some(branch) {
                kept_in = Some(what.clone());
            }
            let removed =
                remove_worktree(root, worktree, &task.dir, &evidence, &base_refs, &mut steps);
            let (removed, stays) = match removed {
                Ok(()) => {
                    task.remove_empty_parents(cwd);
                    (step("deleted", what, None), false)
                }
                Err(reason) => (step("kept", what, Some(reason)), true),
            };
            steps.push(removed);
            stays
        }
    };
    kept_elsewhere(&mut steps, branch, &others);
    steps.extend(remove_candidate_in(task, cwd, worktree_stays, listed));

    let local = format!("branch {branch}");
    steps.push(if git(root, &["rev-parse", "--verify", "-q", &reference]).is_err() {
        step("skipped", local, Some("none".into()))
    } else if let Some(path) = others.first() {
        step("kept", local, Some(format!("checked out in {}", path.display())))
    } else if let (true, Some(path)) = (worktree_stays, &kept_in) {
        step("kept", local, Some(format!("checked out in {path}, which stays")))
    } else if !in_base(&reference) {
        step("kept", local, Some(format!("not in {base_name}")))
    } else {
        match git(root, &["branch", "-q", "-D", branch]) {
            Ok(_) => step("deleted", local, None),
            Err(error) => step("kept", local, Some(error.to_string())),
        }
    });
    steps.push(remove_runtime(task, cwd, worktree_stays, &others));
    Ok(steps)
}

/// Deletes a task whose work was dropped, unmerged: closes its open PR through `close`, then
/// deletes the remote branch, the worktree, the local branch and `runtime/NAME/`, naming the
/// branches' tips so they can be restored. `base` guards the base branch, as `guard` does; only
/// `Base::Origin` has a PR to close and a remote branch. Without an origin or a base it drops
/// only a branch kit started. A worktree with changes or untracked files refuses it before
/// anything goes.
#[cfg(test)]
fn discard(
    task: &Task,
    cwd: &Path,
    base: &Base,
    close: impl FnOnce(&str) -> Result<Option<Done>>,
) -> Result<Vec<Step>> {
    let listed = worktrees(&task.root)?;
    discard_listed(task, cwd, base, &listed, close)
}

/// As `discard`, reusing a `worktrees` listing already read.
fn discard_listed(
    task: &Task,
    cwd: &Path,
    base: &Base,
    listed: &[Worktree],
    close: impl FnOnce(&str) -> Result<Option<Done>>,
) -> Result<Vec<Step>> {
    let (root, branch) = (&task.root, task.branch.as_str());
    let default = match base {
        Base::Origin => Some(default_branch(root)?),
        Base::Local(local) => local.clone(),
    };
    let Guarded { own, others } = guard(task, base, default.as_deref(), listed)?;
    let started = git(root, &["config", "--get", &format!("branch.{branch}.kitStart")]).is_ok();
    if matches!(base, Base::Local(None)) && !started {
        return Err(usage(format!(
            "{branch}: kit did not start it and there is no base branch to guard; set [task] \
             base in kit.toml: nothing deleted"
        )));
    }
    // Another branch in the task's worktree is another task's work, whatever its PR.
    if let Some(Worktree { path, branch: Some(other), .. }) = own
        && other != branch
    {
        return Err(usage(format!(
            "{} has {other} checked out, not the task's branch {branch}: nothing deleted",
            path.display()
        )));
    }
    refuse_locked(own, true)?;
    // Everything that refuses or keeps is decided before the PR closes or a branch goes. A
    // worktree whose folder was deleted by hand holds nothing to lose.
    let present = own.filter(|own| fs::symlink_metadata(&own.path).is_ok());
    if let Some(worktree) = present {
        let status = git(&worktree.path, &["status", "--porcelain", "--untracked-files=all"])?;
        if !status.is_empty() {
            bail!(
                "{} has changes or untracked files: nothing deleted\n{status}",
                worktree.path.display()
            );
        }
    }
    let origin = matches!(base, Base::Origin);
    let remote_tip = if origin { remote_sha(root, branch)? } else { None };
    let worktree_kept = match present {
        Some(worktree) if worktree.branch.is_none() => {
            let head = worktree.head.as_deref();
            outside_tips(root, branch, head, origin, remote_tip.as_deref())?
        }
        _ => None,
    };

    let mut steps = Vec::new();
    let pr = format!("PR of {branch}");
    steps.push(match origin {
        false => step("skipped", pr, Some("no origin".into())),
        true => match close(branch)? {
            Some(done) => step("closed", format!("#{} {}", done.number, done.url), None),
            None => step("skipped", pr, Some("none open".into())),
        },
    });

    // From here on an error keeps the item, so the lines above still print.
    let remote = format!("origin/{branch}");
    steps.push(match &remote_tip {
        None if !origin => step("skipped", remote, Some("no origin".into())),
        None => step("skipped", remote, Some("not on origin".into())),
        Some(sha) => delete_remote(root, branch, sha, format!("{remote} at {sha}")),
    });

    let worktree_stays = match own {
        None => {
            steps.push(step("skipped", task.home().display().to_string(), Some("none".into())));
            false
        }
        Some(worktree) => {
            let path = worktree.path.to_string_lossy();
            let what = match &worktree.head {
                Some(head) if worktree.branch.is_none() => format!("{path} at {head}"),
                _ => path.to_string(),
            };
            let removed = match worktree_kept {
                Some(reason) => Err(reason),
                None => remove_stopped(root, worktree, &task.dir, false, &mut steps),
            };
            let (removed, stays) = match removed {
                Ok(_) => {
                    task.remove_empty_parents(cwd);
                    (step("deleted", what, None), false)
                }
                Err(reason) => (step("kept", what, Some(reason)), true),
            };
            steps.push(removed);
            stays
        }
    };
    kept_elsewhere(&mut steps, branch, &others);
    steps.extend(remove_candidate_in(task, cwd, worktree_stays, listed));

    let reference = format!("refs/heads/{branch}");
    steps.push(match git(root, &["rev-parse", "--verify", "-q", &reference]) {
        Err(_) => step("skipped", format!("branch {branch}"), Some("none".into())),
        Ok(sha) => {
            let local = format!("branch {branch} at {sha}");
            if let Some(path) = others.first() {
                step("kept", local, Some(format!("checked out in {}", path.display())))
            } else {
                match git(root, &["branch", "-q", "-D", branch]) {
                    Ok(_) => step("deleted", local, None),
                    Err(error) => step("kept", local, Some(error.to_string())),
                }
            }
        }
    });
    steps.push(remove_runtime(task, cwd, worktree_stays, &others));
    Ok(steps)
}

/// Why the task's worktree on a detached `head` stays in a drop: the HEAD is in neither the
/// local branch nor origin's tip, which the drop prints and which would restore it, so it may
/// hold a later task with the same name. None when it is in one of them. Without an `origin`
/// only the local branch counts.
fn outside_tips(
    root: &Path,
    branch: &str,
    head: Option<&str>,
    origin: bool,
    remote_tip: Option<&str>,
) -> Result<Option<String>> {
    let Some(head) = head else { return Ok(Some("git lists no HEAD for it".into())) };
    let mut tips = vec![format!("refs/heads/{branch}")];
    if let Some(sha) = remote_tip {
        // The tip ls-remote showed may not be here yet.
        if git(root, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_err() {
            git(root, &["fetch", "-q", "origin", &format!("refs/heads/{branch}")])?;
        }
        tips.push(sha.to_owned());
    }
    let inside =
        tips.iter().any(|tip| git(root, &["merge-base", "--is-ancestor", head, tip]).is_ok());
    let tips = if origin { format!("{branch} or origin/{branch}") } else { branch.to_owned() };
    Ok((!inside).then(|| format!("HEAD {head} is not in {tips}")))
}

/// Removes `runtime/NAME/` when it exists, git ignores it and nothing keeps it: the task's
/// worktree staying (`worktree_stays`; it may hold a later task with the same name, which owns
/// the folder), another worktree with the branch, the current directory inside it, a symbolic
/// link, or kit's own output directory.
fn remove_runtime(task: &Task, cwd: &Path, worktree_stays: bool, others: &[PathBuf]) -> Step {
    let (root, branch) = (&task.root, &task.branch);
    let relative = format!("runtime/{}/", task.name);
    let runtime = root.join(&relative);
    let link = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink());
    if fs::symlink_metadata(&runtime).is_err() {
        step("skipped", relative, Some("none".into()))
    } else if same(&runtime, &root.join("runtime/kit")) {
        // By file: on macOS, which ignores case, runtime/KIT/ is runtime/kit/.
        step("kept", relative, Some("kit's own output directory".into()))
    } else if worktree_stays {
        step("kept", relative, Some("its worktree stays".into()))
    } else if let Some(path) = others.first() {
        step("kept", relative, Some(format!("{branch} is checked out in {}", path.display())))
    } else if resolved(cwd).starts_with(resolved(&runtime)) {
        step("kept", relative, Some("the current directory is inside it".into()))
    } else if link(&root.join("runtime")) || link(&root.join("runtime").join(&task.name)) {
        // Without the trailing slash, which lstat would follow. git check-ignore refuses a
        // path beyond a symbolic link.
        step("kept", relative, Some("a symbolic link".into()))
    } else if git(root, &["check-ignore", "-q", &relative]).is_err() {
        step("kept", relative, Some("git does not ignore it".into()))
    } else if let Some(reason) = holds_checkout(root, &runtime) {
        step("kept", relative, Some(reason))
    } else {
        match fs::remove_dir_all(&runtime) {
            Ok(()) => step("deleted", relative, None),
            Err(error) => step("kept", relative, Some(error.to_string())),
        }
    }
}

/// Why `dir` must stay because it holds a git checkout with work of its own: a `.git` at it or
/// up to two levels below (another branch's worktree or a clone an agent made at runtime/NAME),
/// or a worktree of this repository git lists anywhere inside it. A listed worktree whose
/// folder is gone does not count.
fn holds_checkout(root: &Path, dir: &Path) -> Option<String> {
    let mut level = vec![dir.to_owned()];
    for depth in 0..3 {
        let mut next = Vec::new();
        for folder in level {
            if fs::symlink_metadata(folder.join(".git")).is_ok() {
                return Some(format!("it holds the git checkout {}", folder.display()));
            }
            if depth == 2 {
                continue;
            }
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    next.push(entry.path());
                }
            }
        }
        level = next;
    }
    let dir = resolved(dir);
    let Ok(list) = worktrees(root) else {
        return Some("git cannot list the worktrees".into());
    };
    let inside = list.into_iter().skip(1).find(|worktree| {
        fs::symlink_metadata(&worktree.path).is_ok() && resolved(&worktree.path).starts_with(&dir)
    })?;
    Some(format!("it holds the worktree {}", inside.path.display()))
}

/// What `task sync` did: `commits` of `onto` at `sha` merged into `branch`, changing `files`, or
/// the files left in conflict.
#[derive(Serialize)]
struct Synced {
    branch: String,
    onto: String,
    sha: String,
    commits: u64,
    files: usize,
    conflicts: Vec<Conflict>,
}

/// An unmerged file: how it conflicts and the lines of its conflict markers.
#[derive(Serialize)]
struct Conflict {
    path: String,
    kind: &'static str,
    lines: Vec<(usize, usize)>,
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn current_branch(dir: &Path) -> Option<String> {
    git(dir, &["symbolic-ref", "-q", "--short", "HEAD"]).ok()
}

/// Merges the `base` branch, origin's default branch fetched or the local one, into the branch of
/// the worktree at `dir`. It never stashes, rebases or pushes; a conflict leaves the merge in
/// progress.
fn sync(dir: &Path, base: &Base) -> Result<Synced> {
    let branch = current_branch(dir)
        .ok_or_else(|| usage(format!("{}: HEAD is detached, not on a branch", dir.display())))?;
    if git(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
        return Err(usage(format!(
            "{}: a merge is in progress; finish it with git commit or git merge --abort",
            dir.display()
        )));
    }
    let (name, what) = match base {
        Base::Origin => (default_branch(dir)?, "origin's default branch"),
        Base::Local(local) => (Base::local(local)?, "the base branch"),
    };
    if branch == name {
        return Err(usage(format!("{branch} is {what}, not a task")));
    }
    let changed = git(dir, &["diff", "--name-only", "HEAD", "--"])?;
    if !changed.is_empty() {
        bail!(
            "{branch} has uncommitted changes; commit them first, sync never stashes:\n{changed}"
        );
    }
    let (reference, kind) = match base {
        Base::Origin => (fetch(dir, &name)?, "remote-tracking branch"),
        Base::Local(_) => (format!("refs/heads/{name}"), "branch"),
    };
    let sha = git(dir, &["rev-parse", &reference])?;
    let commits = merge::behind(dir, "HEAD", &sha)?;
    let onto = base.shown(&name);
    let mut synced = Synced { branch, onto, sha, commits, files: 0, conflicts: Vec::new() };
    if commits == 0 {
        return Ok(synced);
    }
    let old = git(dir, &["rev-parse", "HEAD"])?;
    // The SHA counted above, with the message `git merge origin/main` or `git merge main` writes.
    let message = format!("Merge {kind} '{}' into {}", synced.onto, synced.branch);
    if let Err(error) = git(dir, &["merge", "-q", "--no-edit", "-m", &message, &synced.sha]) {
        // A merge git refused to start, or one that stopped on something other than a
        // conflict (a hook), is git's error.
        if git(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_err() {
            return Err(error);
        }
        synced.conflicts = conflicts(dir)?;
        if synced.conflicts.is_empty() {
            return Err(error.context("the merge is in progress"));
        }
        return Ok(synced);
    }
    // A task with no commits of its own still has none after the merge, so it moves its start.
    let start = format!("branch.{}.kitStart", synced.branch);
    if git(dir, &["config", "--get", &start]).is_ok_and(|begun| begun == old) {
        git(dir, &["config", &start, &git(dir, &["rev-parse", "HEAD"])?])?;
    }
    synced.files = git(dir, &["diff", "--name-only", &old, "HEAD", "--"])?.lines().count();
    Ok(synced)
}

/// The unmerged files of the merge in progress at `dir`, from the stages the index holds.
fn conflicts(dir: &Path) -> Result<Vec<Conflict>> {
    let mut stages: Vec<(String, [bool; 3])> = Vec::new();
    for entry in git(dir, &["ls-files", "-u", "-z"])?.split('\0') {
        // `MODE SHA STAGE\tPATH`
        let Some((meta, path)) = entry.split_once('\t') else { continue };
        let Some(stage) = meta.rsplit(' ').next().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if !(1..=3).contains(&stage) {
            continue;
        }
        match stages.last_mut() {
            Some((last, held)) if last == path => held[stage - 1] = true,
            _ => {
                let mut held = [false; 3];
                held[stage - 1] = true;
                stages.push((path.to_owned(), held));
            }
        }
    }
    Ok(stages
        .into_iter()
        .map(|(path, held)| {
            let kind = match held {
                [true, true, true] => "both modified",
                [false, true, true] => "both added",
                [true, true, false] => "deleted by them",
                [true, false, true] => "deleted by us",
                [false, true, false] => "added by us",
                [false, false, true] => "added by them",
                _ => "both deleted",
            };
            // Only a file both sides changed has markers; a binary one has none either.
            let lines = match held[1] && held[2] {
                true => merge::markers(dir, &path),
                false => Vec::new(),
            };
            Conflict { path, kind, lines }
        })
        .collect())
}

/// What `task sync --check` predicts for one branch, or why it could not.
#[derive(Serialize)]
struct Checked {
    branch: String,
    onto: String,
    behind: u64,
    conflicts: Vec<String>,
    error: Option<String>,
}

impl Checked {
    /// The branch's line: `clean` and how far behind, the conflicted files, or git's error.
    fn print(&self) {
        let (branch, onto) = (&self.branch, &self.onto);
        match (&self.error, self.conflicts.as_slice()) {
            (Some(error), _) => println!("{branch} error: {error}"),
            (None, []) => println!("{branch} clean, {} behind {onto}", self.behind),
            (None, files) => println!("{branch} conflicts with {onto}: {}", files.join(", ")),
        }
    }
}

/// The full SHA of the commit `name` gives in the repository at `dir`; exit 2 when it names none.
fn commit(dir: &Path, name: &str) -> Result<String> {
    let spec = format!("{name}^{{commit}}");
    git(dir, &["rev-parse", "--verify", "-q", "--end-of-options", &spec])
        .map_err(|_| usage(format!("{name}: no such branch or commit")))
}

/// The ref `--onto` names and its commit: the `base` branch, origin's default branch fetched or
/// the local one, without one or for `origin/HEAD`; `origin/X` fetched (exit 2 when origin has
/// no X, or there is no origin); else any commit (exit 2 when it names none).
fn onto_commit(dir: &Path, base: &Base, onto: Option<&str>) -> Result<(String, String)> {
    let commit = |name: &str| commit(dir, name);
    if let Some(name) = onto.filter(|name| name.starts_with("origin/")) {
        base.refuse_remote("--onto", name)?;
    }
    Ok(match onto.map(|name| (name, name.strip_prefix("origin/"))) {
        None | Some((_, Some("HEAD"))) => {
            let (name, reference) = base.fetch(dir)?;
            (base.shown(&name), commit(&reference)?)
        }
        Some((name, Some(branch))) => {
            let remote = fetch_branch(dir, branch, &format!("--onto {name}"))?;
            (name.to_owned(), commit(&remote)?)
        }
        Some((name, None)) => (name.to_owned(), commit(name)?),
    })
}

/// Predicts with `git merge-tree` whether each of `branches`, the current one by default, merges
/// cleanly into `onto`, the `base` branch by default; only remote-tracking refs and objects
/// change. A NAME that is no commit stands for the task's branch, with the `branch_prefix` of
/// `config`, or without one of origin's kit.toml when there is an origin, as `start` takes it.
fn check(
    dir: &Path,
    base: &Base,
    config: Option<&TaskConfig>,
    branches: &[String],
    onto: Option<&str>,
) -> Result<Vec<Checked>> {
    let commit = |name: &str| commit(dir, name);
    let (onto, target) = onto_commit(dir, base, onto)?;
    let mut prefix = None;
    let mut names = Vec::new();
    for name in branches {
        if commit(name).is_ok() {
            names.push(name.clone());
            continue;
        }
        if prefix.is_none() {
            prefix = Some(match (config, base) {
                (Some(config), _) => config.branch_prefix.clone(),
                // Without an origin `[task]` comes from the checkout, which has no kit.toml.
                (None, Base::Local(_)) => String::new(),
                (None, Base::Origin) => remote_config(dir, &base.fetch(dir)?.1)?.branch_prefix,
            });
        }
        let task = format!("refs/heads/{}{name}", prefix.as_deref().unwrap_or_default());
        names.push(match commit(&task) {
            Ok(_) => task.trim_start_matches("refs/heads/").to_owned(),
            Err(_) => name.clone(),
        });
    }
    if names.is_empty() {
        names.push(current_branch(dir).unwrap_or_else(|| "HEAD".into()));
    }
    let commits = names.iter().map(|branch| commit(branch)).collect::<Result<Vec<_>>>()?;
    let mut checked = Vec::new();
    for (branch, sha) in names.into_iter().zip(commits) {
        let onto = onto.clone();
        // A merge git refuses, such as of unrelated histories, fails this branch only.
        checked.push(match merge::predict(dir, &sha, &target)? {
            Ok(prediction) => {
                let behind = merge::behind(dir, &sha, &target)?;
                Checked { branch, onto, behind, conflicts: prediction.conflicts, error: None }
            }
            Err(error) => {
                Checked { branch, onto, behind: 0, conflicts: Vec::new(), error: Some(error) }
            }
        });
    }
    Ok(checked)
}

/// What `task candidate` built: the detached worktree at `path` of `commit`, the merge of
/// `branch` at `head` and `onto` at `onto_sha`, with the tree `tree`.
#[derive(Serialize)]
struct Candidate {
    path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<PathBuf>,
    branch: String,
    head: String,
    onto: String,
    onto_sha: String,
    tree: String,
    commit: String,
}

/// Merges `onto`, the `base` branch by default, into HEAD with `git merge-tree`, commits
/// the tree with no ref pointing at it and checks it out, detached, at `candidate_path`,
/// replacing kit's previous candidate there. Conflicts print as `sync --check` prints them and
/// exit 1.
fn candidate(ctx: &Ctx, base: &Base, name: Option<&str>, onto: Option<&str>) -> Result<()> {
    let project = ctx.project.as_ref().filter(|project| project.git);
    let project = project.ok_or_else(|| usage_project("not in a git repository"))?;
    let (root, config) = (project.repo_root(), &project.config.task);
    let branch = current_branch(root);
    let name = match (name, &branch) {
        (Some(name), _) => name.to_owned(),
        (None, Some(branch)) => {
            let rest = branch.strip_prefix(config.branch_prefix.as_str()).unwrap_or(branch);
            rest.replace('/', "-")
        }
        (None, None) => return Err(usage("HEAD is detached: give the candidate a NAME")),
    };
    branch_name(root, "", &name)?;
    let path = &candidate_path(root, &name)?;
    let branch = branch.unwrap_or_else(|| "HEAD".into());
    let head = commit(root, "HEAD")?;
    if !git(root, &["status", "--porcelain"])?.is_empty() {
        eprintln!("kit: warning: the candidate has HEAD only, without uncommitted changes");
    }
    let (onto, onto_sha) = onto_commit(root, base, onto)?;
    let checked = |behind, conflicts, error| Checked {
        branch: branch.clone(),
        onto: onto.clone(),
        behind,
        conflicts,
        error,
    };
    let failed = match merge::predict(root, &head, &onto_sha)? {
        Ok(prediction) if prediction.conflicts.is_empty() => Ok(prediction.tree),
        Ok(prediction) => {
            let behind = merge::behind(root, &head, &onto_sha)?;
            Err(checked(behind, prediction.conflicts, None))
        }
        Err(error) => Err(checked(0, Vec::new(), Some(error))),
    };
    let tree = match failed {
        Ok(tree) => tree,
        Err(failed) => {
            match ctx.json {
                true => print_json(&failed)?,
                false => failed.print(),
            }
            bail!("{branch} does not merge cleanly with {onto}: no candidate");
        }
    };
    let message = format!("Candidate: merge {onto} into {branch}");
    let identity = ["-c", "user.name=kit", "-c", "user.email=kit@localhost"];
    let mut commit_tree = identity.to_vec();
    commit_tree.extend(["commit-tree", "--no-gpg-sign", &tree, "-p", &head, "-p", &onto_sha]);
    commit_tree.extend(["-m", &message]);
    let commit = git(root, &commit_tree)?;

    let cwd = std::env::current_dir().context("reading the current directory")?;
    let dir = &project.dir;
    replace_candidate(root, path, dir, &cwd)?;
    let path_text = path.to_string_lossy();
    let mut add = vec!["worktree", "add", "-q", "--detach"];
    if !config.sparse.is_empty() {
        add.push("--no-checkout");
    }
    add.extend([path_text.as_ref(), commit.as_str()]);
    git(root, &add)?;
    let of = format!("the candidate {}", short(&commit));
    let folder = Folder { dir, of: &of, hint: "commit it" };
    let prepared = prepare(path, &commit, &config.sparse, &folder, &config.bootstrap, false);
    if let Err(error) = prepared {
        return Err(noted(error.into(), &format!("the candidate stays at {path_text}")));
    }
    let project = sub_folder(path, dir);
    let path = path.clone();
    let built = Candidate { path, project, branch, head, onto, onto_sha, tree, commit };
    if ctx.json {
        return print_json(&built);
    }
    let (head, onto_sha, tree) = (short(&built.head), short(&built.onto_sha), short(&built.tree));
    let (branch, onto) = (&built.branch, &built.onto);
    println!("{path_text} candidate of {branch} {head} + {onto} {onto_sha}: tree {tree}");
    print_project(built.project.as_deref());
    Ok(())
}

/// A sub-project's folder `dir` in the new worktree at `path`, where its task commands run;
/// None at the top.
fn sub_folder(path: &Path, dir: &Path) -> Option<PathBuf> {
    (!dir.as_os_str().is_empty()).then(|| project::folder(path, dir))
}

/// The `project: FOLDER` line of `start` and `candidate` in a sub-project.
fn print_project(folder: Option<&Path>) {
    if let Some(folder) = folder {
        println!("project: {}", folder.display());
    }
}

/// Where `kit task candidate` puts the candidate NAME of the repository at `root`:
/// `<state>/candidate/HASH/NAME`, HASH that of the git directory its worktrees share, so the
/// path is outside every worktree and the same from each of them.
fn candidate_path(root: &Path, name: &str) -> Result<PathBuf> {
    let hash = crate::checks::repository_hash(root)?;
    Ok(state_dir()?.join("candidate").join(hash).join(name))
}

/// Removes kit's previous candidate at `path`, a detached worktree of the repository at `root`,
/// by force: it is kit's scratch. Its dev servers, of the project in its folder `dir`, stop
/// first. Exits 2, removing nothing, when the folder there is no worktree of the repository,
/// has a branch checked out, or holds `cwd`.
fn replace_candidate(root: &Path, path: &Path, dir: &Path, cwd: &Path) -> Result<()> {
    let text = path.display();
    let Some(old) = worktrees(root)?.into_iter().skip(1).find(|worktree| worktree.at(path)) else {
        if fs::symlink_metadata(path).is_ok() {
            return Err(usage(format!("{text} exists and is no worktree of this repository")));
        }
        return Ok(());
    };
    if let Some(branch) = &old.branch {
        return Err(usage(format!("{text} has {branch} checked out, not a candidate")));
    }
    if resolved(cwd).starts_with(resolved(&old.path)) {
        return Err(usage(format!("the current directory is inside the candidate {text}")));
    }
    let mut steps = Vec::new();
    let removed = remove_stopped(root, &old, dir, true, &mut steps);
    for step in steps {
        let reason = step.reason.map(|reason| format!(": {reason}")).unwrap_or_default();
        eprintln!("kit: {} {} of the previous candidate{reason}", step.action, step.what);
    }
    removed.map_err(|error| anyhow!("the previous candidate {text} stays: {error}"))
}

/// Removes the task's candidate, by force, along with the task's worktree, after its dev
/// servers; it stays when that worktree stays (`worktree_stays`) or when it holds `cwd`.
/// Reuses `listed` so `land` and `--drop` do not list worktrees again.
fn remove_candidate_in(
    task: &Task,
    cwd: &Path,
    worktree_stays: bool,
    listed: &[Worktree],
) -> Vec<Step> {
    // Without a state directory kit made no candidate.
    let Ok(path) = candidate_path(&task.root, &task.name) else { return Vec::new() };
    remove_candidate_from(&task.root, &path, &task.dir, cwd, worktree_stays, listed)
}

/// `remove_candidate` for the candidate at `path`, of the project in its folder `dir`: no
/// steps when git lists no detached worktree there.
#[cfg(test)]
fn remove_candidate_at(root: &Path, path: &Path, dir: &Path, cwd: &Path, stays: bool) -> Vec<Step> {
    let list = match worktrees(root) {
        Ok(list) => list,
        Err(error) => {
            let what = format!("candidate {}", path.display());
            return vec![step("kept", what, Some(format!("{error:#}")))];
        }
    };
    remove_candidate_from(root, path, dir, cwd, stays, &list)
}

fn remove_candidate_from(
    root: &Path,
    path: &Path,
    dir: &Path,
    cwd: &Path,
    stays: bool,
    list: &[Worktree],
) -> Vec<Step> {
    let found = list.iter().skip(1).find(|worktree| worktree.at(path));
    let Some(candidate) = found.filter(|worktree| worktree.branch.is_none()) else {
        return Vec::new();
    };
    let what = format!("candidate {}", candidate.path.display());
    let mut steps = Vec::new();
    let reason = if stays {
        "the task's worktree stays".to_owned()
    } else if resolved(cwd).starts_with(resolved(&candidate.path)) {
        "the current directory is inside it".to_owned()
    } else {
        match remove_stopped(root, candidate, dir, true, &mut steps) {
            Ok(()) => {
                steps.push(step("deleted", what, None));
                return steps;
            }
            Err(error) => error,
        }
    };
    steps.push(step("kept", what, Some(reason)));
    steps
}
#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A bare origin and a clone with the task `t1` in its worktree, pushed, with a file in
    /// `runtime/t1/`; `merge` merges it into main and pushes main.
    struct Fixture {
        dir: PathBuf,
        task: Task,
        worktree: PathBuf,
        head: String,
    }

    /// git in `dir` with kit's identity, shielded from the user's and the system's config and
    /// hooks and from GIT_* variables a caller set, such as GIT_DIR or GIT_INDEX_FILE in a hook.
    pub(crate) fn run(dir: &Path, args: &[&str]) -> String {
        let identity = ["-c", "user.name=kit", "-c", "user.email=kit@localhost"];
        let mut git = Process::new("git");
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                git.env_remove(name);
            }
        }
        let output = git
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(identity)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn fixture(label: &str, merge: bool) -> Fixture {
        let dir = std::env::temp_dir().join(format!("kit-task-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        run(&dir, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        run(&dir, &["init", "-q", "-b", "main", "clone"]);
        let root = dir.join("clone");
        fs::write(root.join(".gitignore"), ".claude/\nruntime/\n").unwrap();
        run(&root, &["add", ".gitignore"]);
        run(&root, &["commit", "-q", "-m", "init"]);
        // Absolute, since git resolves a relative URL from the worktree it runs in.
        let origin = dir.join("origin.git");
        run(&root, &["remote", "add", "origin", origin.to_str().unwrap()]);
        run(&root, &["push", "-q", "-u", "origin", "main"]);
        run(&root, &["worktree", "add", "-q", "-b", "t1", ".claude/worktrees/t1", "main"]);
        let worktree = root.join(".claude/worktrees/t1");
        fs::write(worktree.join("work"), "done\n").unwrap();
        run(&worktree, &["add", "work"]);
        run(&worktree, &["commit", "-q", "-m", "work"]);
        run(&worktree, &["push", "-q", "origin", "t1"]);
        let head = run(&worktree, &["rev-parse", "HEAD"]);
        if merge {
            run(&root, &["merge", "-q", "--no-ff", "-m", "merge", "t1"]);
            run(&root, &["push", "-q", "origin", "main"]);
        }
        fs::create_dir_all(root.join("runtime/t1")).unwrap();
        fs::write(root.join("runtime/t1/log"), "x").unwrap();
        let task = Task::new(&worktree, Path::new(""), &TaskConfig::default(), "t1").unwrap();
        assert_eq!(task.root, fs::canonicalize(&root).unwrap());
        Fixture { dir, task, worktree, head }
    }

    impl Fixture {
        fn land(&self, merged: bool) -> Result<Vec<Step>> {
            self.land_as(&self.task, merged)
        }

        fn land_as(&self, task: &Task, merged: bool) -> Result<Vec<Step>> {
            self.land_in(task, merged, &self.dir)
        }

        fn land_in(&self, task: &Task, merged: bool, cwd: &Path) -> Result<Vec<Step>> {
            let pr = Landing {
                number: 1,
                merged,
                state: if merged { "closed" } else { "open" }.into(),
                base: "main".into(),
                head_sha: self.head.clone(),
            };
            land(task, cwd, &Base::Origin, |_| Ok(vec![pr]))
        }

        fn actions(steps: &[Step]) -> Vec<&str> {
            steps.iter().map(|step| step.action).collect()
        }

        fn branches(&self) -> (String, String) {
            let root = &self.task.root;
            (run(root, &["branch", "--list", "t1"]), run(root, &["ls-remote", "--heads", "origin"]))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn merged_task_is_deleted() {
        let fixture = fixture("merged", true);
        let steps = fixture.land(true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        let (local, remote) = fixture.branches();
        assert!(local.is_empty() && !remote.contains("t1"));
        assert!(!fixture.worktree.exists() && !fixture.task.root.join("runtime/t1").exists());
    }

    #[test]
    fn land_stops_the_worktrees_dev_server_before_removing_it() {
        let fixture = fixture("server", true);
        let key =
            format!("{}{}-web", crate::dev::PREFIX, crate::project::root_hash(&fixture.worktree));
        let log = fixture.dir.join("server.log");
        let command = ["sleep".to_owned(), "30".to_owned()];
        let server = process::spawn(&key, &command, &fixture.worktree, &log, None, None).unwrap();
        let steps = fixture.land(true).unwrap();
        let at = |action: &str, what: &str| {
            steps.iter().position(|step| step.action == action && step.what.contains(what))
        };
        let stopped = at("stopped", "dev server web").expect("a stopped step");
        let removed = at("deleted", &fixture.worktree.display().to_string()).unwrap();
        assert!(stopped < removed);
        assert!(!server.running() && process::read(&key).unwrap().is_none());
    }

    /// land removes the scratch dbs kit marked as the worktree's and leaves a container named as
    /// kit names one that kit did not mark.
    #[test]
    fn land_removes_the_worktrees_scratch_dbs_only() {
        let fixture = fixture("scratch", true);
        let root = fs::canonicalize(&fixture.worktree).unwrap();
        let Some(docker) = crate::db::scratch::tests::Docker::new(&root) else { return };
        let id = docker.marked("db", crate::slot::now() + 3_600);
        let name = format!("kit-scratch-{}-other", &crate::project::root_hash(&root)[..8]);
        let foreign = docker.created(&name, &[]);
        let steps = fixture.land(true).unwrap();
        assert!(steps.iter().any(|step| step.action == "stopped" && step.what == "scratch db db"));
        assert!(!docker.exists(&id) && docker.exists(&foreign) && !fixture.worktree.exists());
    }

    #[test]
    fn land_keeps_a_worktree_whose_dev_server_it_cannot_stop() {
        let fixture = fixture("unread", true);
        let root = fs::canonicalize(&fixture.worktree).unwrap();
        let key = format!("{}{}-web", crate::dev::PREFIX, crate::project::root_hash(&root));
        let pids = crate::project::state_dir().unwrap().join("pids");
        let pidfile = pids.join(format!("{key}.json"));
        fs::create_dir_all(&pids).unwrap();
        fs::write(&pidfile, "not a record").unwrap();
        let steps = fixture.land(true);
        fs::remove_file(&pidfile).unwrap();
        let steps = steps.unwrap();
        let kept = |what: &str| {
            steps.iter().any(|step| step.action == "kept" && step.what.ends_with(what))
        };
        assert!(kept(&format!("dev server {key}")) && kept("t1"));
        assert!(fixture.worktree.exists());
    }

    #[test]
    fn candidate_is_replaced_and_removed_only_at_its_path() {
        let fixture = fixture("cand", true);
        let (root, dir) = (&fixture.task.root, &fixture.dir);
        let path = dir.join("state/candidate/t1");
        let (text, plain) = (path.to_str().unwrap(), dir.join("plain"));
        let usage = |error: anyhow::Error| crate::output::is_usage(&error);
        // A folder that is no worktree, or a worktree with a branch, is not kit's candidate.
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("keep"), "x").unwrap();
        let top = Path::new("");
        assert!(usage(replace_candidate(root, &path, top, dir).unwrap_err()));
        assert!(path.join("keep").exists());
        fs::remove_dir_all(&path).unwrap();
        run(root, &["worktree", "add", "-q", "-b", "other", text, "main"]);
        assert!(usage(replace_candidate(root, &path, top, dir).unwrap_err()));
        assert!(remove_candidate_at(root, &path, top, dir, false).is_empty());
        run(root, &["worktree", "remove", text]);
        // The previous candidate goes with its changes, unless it holds the current directory;
        // another detached worktree stays.
        for each in [text, plain.to_str().unwrap()] {
            run(root, &["worktree", "add", "-q", "--detach", each, "main"]);
        }
        fs::write(path.join("work"), "changed\n").unwrap();
        fs::write(path.join("new"), "x").unwrap();
        assert!(usage(replace_candidate(root, &path, top, &path).unwrap_err()));
        replace_candidate(root, &path, top, dir).unwrap();
        assert!(!path.exists() && plain.join("work").exists());
        // land's removal: kept while the task's worktree stays, else removed with its changes.
        run(root, &["worktree", "add", "-q", "--detach", text, "main"]);
        fs::write(path.join("new"), "x").unwrap();
        let what = format!("candidate {}", fs::canonicalize(&path).unwrap().display());
        let kept = remove_candidate_at(root, &path, top, dir, true).pop().unwrap();
        assert_eq!((kept.action, &kept.what), ("kept", &what));
        let removed = remove_candidate_at(root, &path, top, dir, false).pop().unwrap();
        assert_eq!((removed.action, removed.what), ("deleted", what));
        assert!(!path.exists() && plain.join("work").exists());
        assert!(run(root, &["worktree", "list"]).contains("plain"));
    }

    #[test]
    fn unmerged_pr_deletes_nothing() {
        let fixture = fixture("unmerged", true);
        assert!(fixture.land(false).is_err());
        let (local, remote) = fixture.branches();
        assert!(!local.is_empty() && remote.contains("refs/heads/t1"));
        assert!(fixture.worktree.exists() && fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn task_without_a_pr_lands_only_without_commits_of_its_own() {
        // t2 is a checkout of origin's main, as for a deploy; t1 has a commit main lacks.
        let fixture = fixture("no-pr", false);
        let root = &fixture.task.root;
        let home = root.join(".claude/worktrees/t2");
        run(root, &["worktree", "add", "-q", "-b", "t2", home.to_str().unwrap(), "origin/main"]);
        fs::create_dir_all(root.join("runtime/t2")).unwrap();
        let task = Task::new(root, Path::new(""), &TaskConfig::default(), "t2").unwrap();
        let steps = land(&task, &fixture.dir, &Base::Origin, |_| Ok(vec![])).unwrap();
        assert_eq!(Fixture::actions(&steps), ["skipped", "deleted", "deleted", "deleted"]);
        assert!(!home.exists() && run(root, &["branch", "--list", "t2"]).is_empty());
        assert!(!root.join("runtime/t2").exists());
        let steps = land(&fixture.task, &fixture.dir, &Base::Origin, |_| Ok(vec![])).unwrap();
        assert_eq!(Fixture::actions(&steps), ["kept"]);
        let (local, remote) = fixture.branches();
        assert!(!local.is_empty() && remote.contains("refs/heads/t1"));
        assert!(fixture.worktree.exists() && root.join("runtime/t1/log").exists());
    }

    /// The fixture's repository without its origin, and its local base, main.
    fn without_origin(fixture: &Fixture) -> Base {
        let root = &fixture.task.root;
        run(root, &["remote", "remove", "origin"]);
        Base::Local(local_base(root, &TaskConfig::default()).unwrap())
    }

    /// Lands `task` of the fixture's repository against its local base.
    fn land_locally(fixture: &Fixture, task: &Task) -> Result<Vec<Step>> {
        land(task, &fixture.dir, &without_origin(fixture), |_| panic!("looked up a PR"))
    }

    #[test]
    fn local_merged_task_is_deleted() {
        let fixture = fixture("local", true);
        let root = &fixture.task.root;
        // As start records it: t1 began at main's first commit.
        let begun = run(root, &["rev-list", "--max-parents=0", "main"]);
        run(root, &["config", "branch.t1.kitStart", &begun]);
        let steps = land_locally(&fixture, &fixture.task).unwrap();
        assert_eq!(Fixture::actions(&steps), ["skipped", "deleted", "deleted", "deleted"]);
        assert_eq!(steps[0].reason.as_deref(), Some("no origin"));
        assert!(run(root, &["branch", "--list", "t1"]).is_empty());
        assert!(!fixture.worktree.exists() && !root.join("runtime/t1").exists());
    }

    #[test]
    fn local_unmerged_task_deletes_nothing() {
        let fixture = fixture("local-unmerged", false);
        assert!(land_locally(&fixture, &fixture.task).is_err());
        assert!(!run(&fixture.task.root, &["branch", "--list", "t1"]).is_empty());
        assert!(fixture.worktree.exists() && fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn local_task_without_commits_of_its_own_stays() {
        // t2, started at main's tip, is in main but holds no work, also once a sync has
        // fast-forwarded it to a later main.
        let fixture = fixture("local-empty", true);
        let root = &fixture.task.root;
        let home = root.join(".claude/worktrees/t2");
        run(root, &["worktree", "add", "-q", "-b", "t2", home.to_str().unwrap(), "main"]);
        let tip = run(root, &["rev-parse", "main"]);
        run(root, &["config", "branch.t2.kitStart", &tip]);
        run(root, &["commit", "-q", "--allow-empty", "-m", "later"]);
        let base = without_origin(&fixture);
        assert_eq!(sync(&home, &base).unwrap().commits, 1);
        let task = Task::new(root, Path::new(""), &TaskConfig::default(), "t2").unwrap();
        let Err(error) = land(&task, &fixture.dir, &base, |_| panic!()) else { panic!("landed") };
        assert_eq!(error.to_string(), "t2 has no commits of its own; use --drop to remove it");
        assert!(home.exists() && !run(root, &["branch", "--list", "t2"]).is_empty());
    }

    #[test]
    fn local_drop_deletes_the_task_and_keeps_other_work() {
        let first = fixture("local-drop", false);
        let root = &first.task.root;
        let base = without_origin(&first);
        let steps = discard(&first.task, &first.dir, &base, |_| panic!()).unwrap();
        let actions = ["skipped", "skipped", "deleted", "deleted", "deleted"];
        assert_eq!(Fixture::actions(&steps), actions);
        assert!(run(root, &["branch", "--list", "t1"]).is_empty());
        assert!(!first.worktree.exists() && !root.join("runtime/t1").exists());
        // A detached HEAD outside the branch may be a later task's: its worktree stays. A drop
        // without an origin may know no base.
        let second = fixture("local-drop-detached", false);
        run(&second.worktree, &["checkout", "-q", "--detach"]);
        run(&second.worktree, &["commit", "-q", "--allow-empty", "-m", "later"]);
        without_origin(&second);
        // Without a base, only a branch kit started may be dropped.
        let (unknown, root) = (&Base::Local(None), &second.task.root);
        assert!(discard(&second.task, &second.dir, unknown, |_| panic!()).is_err());
        let begun = run(root, &["rev-list", "--max-parents=0", "main"]);
        run(root, &["config", "branch.t1.kitStart", &begun]);
        let steps = discard(&second.task, &second.dir, unknown, |_| panic!()).unwrap();
        assert_eq!(Fixture::actions(&steps), ["skipped", "skipped", "kept", "deleted", "kept"]);
        assert!(steps[2].reason.as_deref().unwrap().ends_with("is not in t1"));
        assert!(second.worktree.exists() && second.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn branch_outside_the_base_stays() {
        // A merged PR whose commits are not in main, as after a squash merge.
        let fixture = fixture("squashed", false);
        let steps = fixture.land(true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted", "deleted", "kept", "deleted"]);
        assert!(!fixture.branches().0.is_empty());
    }

    #[test]
    fn dirty_worktree_stays() {
        let fixture = fixture("dirty", true);
        fs::write(fixture.worktree.join("draft"), "unsaved").unwrap();
        let steps = fixture.land(true).unwrap();
        // The worktree stays, and with it runtime/t1/.
        assert_eq!(Fixture::actions(&steps), ["deleted", "kept", "kept", "kept"]);
        assert!(fixture.worktree.join("draft").exists() && !fixture.branches().0.is_empty());
        assert!(fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn worktree_elsewhere_with_the_branch_stays() {
        let fixture = fixture("elsewhere", true);
        let elsewhere = fixture.dir.join("elsewhere");
        let (from, to) = (fixture.worktree.to_str().unwrap(), elsewhere.to_str().unwrap());
        run(&fixture.task.root, &["worktree", "move", from, to]);
        let steps = fixture.land(true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted", "skipped", "kept", "kept", "kept"]);
        assert!(elsewhere.join("work").exists() && !fixture.branches().0.is_empty());
        assert!(fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn land_takes_the_task_from_its_worktree() {
        // The main checkout has no kit.toml with the task's branch_prefix.
        let fixture = fixture("checked-out", true);
        let (root, worktree) = (&fixture.task.root, &fixture.worktree);
        let task = |has_config| {
            Task::new(root, Path::new(""), &TaskConfig::default(), "t1")
                .unwrap()
                .checked_out(has_config, true)
        };
        run(worktree, &["branch", "-m", "feat/t1"]);
        assert_eq!(task(true).unwrap().branch, "feat/t1");
        run(worktree, &["checkout", "-q", "--detach"]);
        // Only branch_prefix counts; other keys and sections are not checked.
        let toml = "[task]\nbranch_prefix = \"ag/\"\nworktrees = 5\n[other]\nx = 1\n";
        fs::write(worktree.join("kit.toml"), toml).unwrap();
        assert_eq!(task(true).unwrap().branch, "ag/t1");
        // A prefix of the wrong type refuses rather than falling back to t1.
        fs::write(worktree.join("kit.toml"), "[task]\nbranch_prefix = 5\n").unwrap();
        assert!(task(true).is_err());
        // Without the worktree, a checkout without kit.toml takes origin's prefix, as start did,
        // and not its worktrees directory.
        run(root, &["worktree", "remove", "--force", worktree.to_str().unwrap()]);
        let toml = "[task]\nbranch_prefix = \"op/\"\nworktrees = \"../wt\"\n";
        fs::write(root.join("kit.toml"), toml).unwrap();
        run(root, &["add", "kit.toml"]);
        run(root, &["commit", "-q", "-m", "kit.toml"]);
        run(root, &["push", "-q", "origin", "main"]);
        let from_origin = task(false).unwrap();
        assert_eq!(from_origin.branch, "op/t1");
        assert_eq!(from_origin.home(), root.join(".claude/worktrees/t1"));
        assert_eq!(task(true).unwrap().branch, "t1");
    }

    #[test]
    fn detached_worktree_with_new_work_stays() {
        let fixture = fixture("detached", true);
        run(&fixture.worktree, &["checkout", "-q", "--detach"]);
        run(&fixture.worktree, &["commit", "-q", "--allow-empty", "-m", "later"]);
        let steps = fixture.land(true).unwrap();
        // The worktree may now hold a later task with the same name, so its runtime/t1/ stays.
        assert_eq!(Fixture::actions(&steps), ["deleted", "kept", "deleted", "kept"]);
        assert!(fixture.worktree.exists() && fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn base_branch_is_no_task() {
        let fixture = fixture("base", true);
        let task =
            Task::new(&fixture.task.root, Path::new(""), &TaskConfig::default(), "main").unwrap();
        let result = land(&task, &fixture.dir, &Base::Origin, |_| panic!("looked up the PR"));
        assert!(result.is_err());
        assert!(fixture.branches().1.contains("refs/heads/main"));
    }

    #[test]
    fn kit_output_directory_stays() {
        let fixture = fixture("kit-output", true);
        let root = &fixture.task.root;
        fs::create_dir_all(root.join("runtime/kit")).unwrap();
        fs::write(root.join("runtime/kit/shot.png"), "x").unwrap();
        // "Kit": macOS ignores case, so runtime/Kit/ is runtime/kit/ there.
        let name = if cfg!(target_os = "macos") { "Kit" } else { "kit" };
        let task = Task {
            branch: "t1".into(),
            ..Task::new(root, Path::new(""), &TaskConfig::default(), name).unwrap()
        };
        let home = task.home();
        run(
            root,
            &["worktree", "move", fixture.worktree.to_str().unwrap(), home.to_str().unwrap()],
        );
        let steps = fixture.land_as(&task, true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted", "deleted", "deleted", "kept"]);
        assert!(root.join("runtime/kit/shot.png").exists());
    }

    #[test]
    fn sub_project_lands_its_task() {
        let fixture = fixture("sub", true);
        let root = &fixture.task.root;
        fs::create_dir_all(root.join("sub/x")).unwrap();
        // The sub-project's own [task], relative to the main checkout as at the top.
        fs::write(root.join("sub/kit.toml"), "[task]\nworktrees = \".claude/tasks\"\n").unwrap();
        // git ignores runtime/, so a kit.toml there defines no project.
        fs::create_dir_all(root.join("runtime/box")).unwrap();
        fs::write(root.join("runtime/box/kit.toml"), "").unwrap();
        let ignored = project::Project::find(&root.join("runtime/box")).unwrap();
        assert_eq!((&ignored.root, &ignored.dir), (root, &PathBuf::new()));
        let project = project::Project::find(&root.join("sub/x")).unwrap();
        assert_eq!((&project.root, &project.dir), (&root.join("sub"), &PathBuf::from("sub")));
        assert_eq!((project.repo_root(), project.name.as_str()), (root.as_path(), "sub"));
        let config = &project.config.task;
        let task = Task::new(project.repo_root(), &project.dir, config, "t1").unwrap();
        let home = root.join(".claude/tasks/t1");
        assert_eq!(task.home(), home);
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        let (from, to) = (fixture.worktree.to_str().unwrap(), home.to_str().unwrap());
        run(root, &["worktree", "move", from, to]);
        let steps = fixture.land_in(&task, true, &root.join("sub/x")).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        assert!(!home.exists() && !root.join("runtime/t1").exists());
        assert_eq!(run(root, &["worktree", "list"]).lines().count(), 1);
    }

    #[test]
    fn worktree_in_a_configured_directory_outside_is_removed() {
        let fixture = fixture("worktrees", true);
        let root = &fixture.task.root;
        let template = format!("{}/../wt/{{name}}/app", root.display());
        let config = TaskConfig { worktrees: Some(template), ..TaskConfig::default() };
        let task = Task::new(root, Path::new(""), &config, "t1").unwrap();
        let home = root.parent().unwrap().join("wt/t1/app");
        assert_eq!(task.home(), home);
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        let (from, to) = (fixture.worktree.to_str().unwrap(), home.to_str().unwrap());
        run(root, &["worktree", "move", from, to]);
        // From the current directory wt/t1/, which therefore stays.
        let steps = fixture.land_in(&task, true, home.parent().unwrap()).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted", "deleted", "deleted", "deleted"]);
        assert!(!home.exists() && run(root, &["worktree", "list"]).lines().count() == 1);
        assert!(home.parent().unwrap().is_dir());
        // From elsewhere the emptied t1/ goes; wt/, shared by all tasks, stays.
        task.remove_empty_parents(&fixture.dir);
        assert!(!home.parent().unwrap().exists() && root.parent().unwrap().join("wt").is_dir());
    }

    #[test]
    fn pr_head_only_on_origin_is_fetched() {
        // `kit pr merge --update`: Gitea's merge commit on top of the worktree's HEAD is the
        // PR's head, kept in refs/pull/1/head after the branch is deleted.
        let mut fixture = fixture("pull-head", true);
        let origin = fixture.dir.join("origin.git");
        run(&fixture.dir, &["clone", "-q", "-b", "t1", origin.to_str().unwrap(), "server"]);
        let server = fixture.dir.join("server");
        run(&server, &["commit", "-q", "--allow-empty", "-m", "update"]);
        run(&server, &["push", "-q", "origin", "HEAD:refs/pull/1/head"]);
        fixture.head = run(&server, &["rev-parse", "HEAD"]);
        let steps = fixture.land(true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        assert!(!fixture.worktree.exists());
    }

    #[test]
    fn temporary_worktree_is_removed() {
        let fixture = fixture("temporary", false);
        let path = fixture.dir.join("detached-run");
        let config = TaskConfig { bootstrap: vec!["touch made".into()], ..TaskConfig::default() };
        let root = &fixture.task.root;
        let (head, folder) = (&fixture.head, Path::new(""));
        let worktree = add_temporary(root, path.clone(), folder, head, "HEAD", &config).unwrap();
        assert!(path.join("work").exists() && path.join("made").exists());
        assert!(group_record(&path).exists());
        // Another worktree whose folder is gone, as on an unmounted volume, stays registered;
        // a lock, as an interrupted add leaves, does not keep kit's own.
        // kit's own entry of a run that is gone, its folder removed, goes.
        let (gone, stale) = (fixture.dir.join("gone"), fixture.dir.join("0badf00d-2147483646"));
        for path in [&gone, &stale] {
            run(root, &["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
            fs::remove_dir_all(path).unwrap();
        }
        run(root, &["worktree", "lock", path.to_str().unwrap()]);
        drop(worktree);
        assert!(!path.exists() && !group_record(&path).exists());
        let list = run(root, &["worktree", "list"]);
        assert!(!list.contains("detached-run") && list.contains("gone"));
        assert!(!list.contains("0badf00d"));
        assert!(fixture.worktree.exists());
    }

    #[test]
    fn killed_runs_temporary_worktree_is_swept() {
        let fixture = fixture("sweep", false);
        let (root, dir) = (&fixture.task.root, fixture.dir.join("worktrees"));
        let dead = dir.join("0badf00d-2147483646");
        let live = dir.join(format!("0badf00d-{}", std::process::id()));
        // A pid this namespace does not run, whose run elsewhere holds its lock.
        let locked = dir.join("0badf00d-2147483645");
        for path in [&dead, &live, &locked] {
            run(root, &["worktree", "add", "-q", "--detach", path.to_str().unwrap()]);
        }
        let lock = crate::slot::try_lock(&locked.with_extension("lock")).unwrap();
        // The dead run's bootstrap group, with its leader still running, and the temporary file
        // of a record write it was killed in.
        let mut sleep = Process::new("sleep");
        let sleep = sleep.arg("30").process_group(0).spawn().unwrap();
        let pid = i32::try_from(sleep.id()).unwrap();
        let (record, null) = (group_record(&dead), Path::new("/dev/null"));
        process::register_at(Ok(record.clone()), pid, &[], &dead, null, None).unwrap();
        let temp = dir.join("0badf00d-2147483646.json.2147483646.tmp");
        fs::write(&temp, "{").unwrap();
        let reaper = std::thread::spawn(move || ({ sleep }).wait());
        sweep_temporary(&dir, root, |_| true);
        let status = reaper.join().unwrap().unwrap();
        assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGINT));
        assert!(!record.exists() && !temp.exists());
        assert!(!dead.exists() && live.exists() && locked.exists());
        assert!(!dead.with_extension("lock").exists());
        let list = run(root, &["worktree", "list"]);
        assert!(!list.contains("2147483646") && list.contains(&std::process::id().to_string()));
        drop(lock);
    }

    #[test]
    fn worktree_deleted_by_hand_is_the_tasks() {
        let fixture = fixture("deleted", true);
        fs::remove_dir_all(&fixture.worktree).unwrap();
        let steps = fixture.land(true).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        assert!(fixture.branches().0.is_empty());
        assert!(!run(&fixture.task.root, &["worktree", "list"]).contains("t1"));
    }

    /// A closed PR, as `pr::close_open` reports it.
    fn closed(_: &str) -> Result<Option<Done>> {
        Ok(Some(Done { number: 7, action: "closed", url: "pulls/7".into(), detail: None }))
    }

    #[test]
    fn drop_deletes_the_unmerged_task() {
        let fixture = fixture("drop", false);
        let steps = discard(&fixture.task, &fixture.dir, &Base::Origin, closed).unwrap();
        assert_eq!(
            Fixture::actions(&steps),
            ["closed", "deleted", "deleted", "deleted", "deleted"]
        );
        assert_eq!(steps[0].what, "#7 pulls/7");
        let head = &fixture.head;
        assert_eq!(steps[1].what, format!("origin/t1 at {head}"));
        assert_eq!(steps[3].what, format!("branch t1 at {head}"));
        let (local, remote) = fixture.branches();
        assert!(local.is_empty() && !remote.contains("t1"));
        assert!(!fixture.worktree.exists() && !fixture.task.root.join("runtime/t1").exists());
    }

    #[test]
    fn runtime_holding_another_worktree_stays() {
        let fixture = fixture("drop-runtime-worktree", false);
        let root = &fixture.task.root;
        fs::remove_dir_all(root.join("runtime/t1")).unwrap();
        run(root, &["worktree", "add", "-q", "-b", "other", "runtime/t1", "main"]);
        fs::write(root.join("runtime/t1/draft"), "unsaved").unwrap();
        let steps = discard(&fixture.task, &fixture.dir, &Base::Origin, closed).unwrap();
        let last = steps.last().unwrap();
        assert_eq!((last.action, last.what.as_str()), ("kept", "runtime/t1/"));
        assert!(root.join("runtime/t1/draft").exists());
    }

    #[test]
    fn drop_refuses_untracked_file() {
        let fixture = fixture("drop-untracked", false);
        fs::create_dir_all(fixture.worktree.join("new")).unwrap();
        fs::write(fixture.worktree.join("new/draft"), "unsaved").unwrap();
        let result =
            discard(&fixture.task, &fixture.dir, &Base::Origin, |_| panic!("closed the PR"));
        assert!(format!("{:#}", result.err().unwrap()).contains("new/draft"));
        let (local, remote) = fixture.branches();
        assert!(!local.is_empty() && remote.contains("refs/heads/t1"));
        assert!(fixture.worktree.join("new/draft").exists());
        assert!(fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn drop_refuses_what_is_not_the_task() {
        let fixture = fixture("drop-base", false);
        let root = &fixture.task.root;
        let task = Task::new(root, Path::new(""), &TaskConfig::default(), "main").unwrap();
        assert!(discard(&task, &fixture.dir, &Base::Origin, |_| panic!("closed the PR")).is_err());
        assert!(fixture.branches().1.contains("refs/heads/main"));
        // Another task's branch in the task's worktree.
        run(&fixture.worktree, &["checkout", "-q", "-b", "other"]);
        let task = Task::new(root, Path::new(""), &TaskConfig::default(), "t1")
            .unwrap()
            .started(true, true);
        let result =
            discard(&task.unwrap(), &fixture.dir, &Base::Origin, |_| panic!("closed the PR"));
        assert!(format!("{:#}", result.err().unwrap()).contains("other"));
        assert!(fixture.worktree.exists() && !run(root, &["branch", "--list", "other"]).is_empty());
        assert!(fixture.branches().1.contains("refs/heads/t1"));
        // The task's kit.toml, even a broken one, does not rename what start named.
        fs::write(fixture.worktree.join("kit.toml"), "[task]\nbranch_prefix = 1\n").unwrap();
        let task = Task::new(root, Path::new(""), &TaskConfig::default(), "t1")
            .unwrap()
            .started(true, true);
        assert_eq!(task.unwrap().branch, "t1");
    }

    #[test]
    fn drop_keeps_a_detached_worktree_with_other_work() {
        let fixture = fixture("drop-detached", false);
        run(&fixture.worktree, &["checkout", "-q", "--detach"]);
        run(&fixture.worktree, &["commit", "-q", "--allow-empty", "-m", "later"]);
        let steps = discard(&fixture.task, &fixture.dir, &Base::Origin, closed).unwrap();
        assert_eq!(Fixture::actions(&steps), ["closed", "deleted", "kept", "deleted", "kept"]);
        assert!(fixture.worktree.exists() && fixture.task.root.join("runtime/t1/log").exists());
    }

    #[test]
    fn locked_worktree_refuses_before_anything_changes() {
        // A Claude Code lock whose pid runs, but whose start is not that process's.
        let fixture = fixture("locked", false);
        let reason = format!("claude agent t1 (pid {} start 1)", std::process::id());
        let path = fixture.worktree.to_str().unwrap();
        run(&fixture.task.root, &["worktree", "lock", "--reason", &reason, path]);
        let result = discard(&fixture.task, &fixture.dir, &Base::Origin, |_| panic!("closed"));
        let error = result.err().expect("a refusal").to_string();
        assert!(error.contains("nothing deleted"), "{error}");
        if cfg!(target_os = "linux") {
            assert!(error.contains("has ended"), "{error}");
        }
        // The calling session's own lock, which never ends while it lands.
        let own = format!("claude agent t1 (pid {})", std::process::id());
        run(&fixture.task.root, &["worktree", "unlock", path]);
        run(&fixture.task.root, &["worktree", "lock", "--reason", &own, path]);
        let result = land(&fixture.task, &fixture.dir, &Base::Origin, |_| panic!("looked up"));
        let error = result.err().expect("a refusal").to_string();
        assert!(error.contains("this Claude Code session for agent t1"), "{error}");
        let (local, remote) = fixture.branches();
        assert!(!local.is_empty() && remote.contains("refs/heads/t1"));
        assert!(fixture.worktree.exists() && fixture.task.root.join("runtime/t1/log").exists());
    }

    /// The task `t1` one commit behind origin's main, which wrote `file`; the clone's config
    /// has the identity sync's merge commit needs.
    fn behind(label: &str, file: &str, text: &str) -> Fixture {
        let fixture = fixture(label, false);
        let root = &fixture.task.root;
        run(root, &["config", "user.name", "kit"]);
        run(root, &["config", "user.email", "kit@localhost"]);
        run(root, &["config", "commit.gpgsign", "false"]);
        fs::write(root.join(file), text).unwrap();
        run(root, &["add", file]);
        run(root, &["commit", "-q", "-m", "main"]);
        run(root, &["push", "-q", "origin", "main"]);
        fixture
    }

    #[test]
    fn sync_merges_origin_without_pushing() {
        let fixture = behind("sync", "other", "main\n");
        let synced = sync(&fixture.worktree, &Base::Origin).unwrap();
        assert_eq!((synced.commits, synced.files, synced.conflicts.len()), (1, 1, 0));
        assert_eq!(run(&fixture.worktree, &["rev-parse", "HEAD^2"]), synced.sha);
        let remote = run(&fixture.task.root, &["ls-remote", "--heads", "origin", "t1"]);
        assert!(remote.starts_with(&fixture.head));
        assert_eq!(sync(&fixture.worktree, &Base::Origin).unwrap().commits, 0);
    }

    #[test]
    fn sync_refuses_uncommitted_changes() {
        let fixture = behind("dirty-sync", "other", "main\n");
        fs::write(fixture.worktree.join("work"), "draft\n").unwrap();
        let Err(error) = sync(&fixture.worktree, &Base::Origin) else {
            panic!("synced with changes")
        };
        assert!(error.to_string().ends_with("\nwork"));
        assert_eq!(run(&fixture.worktree, &["rev-parse", "HEAD"]), fixture.head);
        assert_eq!(fs::read_to_string(fixture.worktree.join("work")).unwrap(), "draft\n");
    }

    #[test]
    fn conflict_is_predicted_then_left_to_resolve() {
        let fixture = behind("conflict", "work", "a\nmain\n");
        let dir = &fixture.worktree;
        let state = || {
            let args: [&[&str]; 3] = [&["rev-parse", "HEAD"], &["status", "-s"], &["for-each-ref"]];
            args.map(|args| run(dir, args))
        };
        let before = state();
        let checked = check(dir, &Base::Origin, Some(&TaskConfig::default()), &[], None).unwrap();
        assert_eq!((checked[0].branch.as_str(), checked[0].behind), ("t1", 1));
        assert_eq!(checked[0].conflicts, ["work"]);
        assert_eq!(state(), before);
        let synced = sync(dir, &Base::Origin).unwrap();
        let conflict = &synced.conflicts[0];
        assert_eq!((conflict.path.as_str(), conflict.kind), ("work", "both added"));
        assert_eq!((conflict.lines.len(), conflict.lines[0].0), (1, 1));
        assert!(run(dir, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).len() == 40);
        assert!(sync(dir, &Base::Origin).is_err());
    }

    #[test]
    fn second_merged_pr_on_same_branch_lands_worktree_and_branches() {
        // 1. PR #1 merged commit 1, then commit 2 on the same branch merged as PR #2.
        let merged = fixture("second-pr", true);
        let root = &merged.task.root;
        let head1 = merged.head.clone();
        fs::write(merged.worktree.join("more"), "v2\n").unwrap();
        run(&merged.worktree, &["add", "more"]);
        run(&merged.worktree, &["commit", "-q", "-m", "second"]);
        let head2 = run(&merged.worktree, &["rev-parse", "HEAD"]);
        run(&merged.worktree, &["push", "-q", "origin", "t1"]);
        // Merge commit 2 into main on origin (PR #2).
        run(root, &["merge", "-q", "--no-ff", "-m", "merge #2", "t1"]);
        run(root, &["push", "-q", "origin", "main"]);
        let pr = |number: u64, head_sha: String| Landing {
            number,
            merged: true,
            state: "closed".into(),
            base: "main".into(),
            head_sha,
        };
        // Even with PR #1 returned before PR #2 (e.g. #1 updated more recently), land deletes all 4.
        let steps = land(&merged.task, &merged.dir, &Base::Origin, |_| {
            Ok(vec![pr(1, head1.clone()), pr(2, head2.clone())])
        })
        .unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        let (local, remote) = merged.branches();
        assert!(local.is_empty() && !remote.contains("refs/heads/t1"));
        assert!(!merged.worktree.exists() && !root.join("runtime/t1").exists());

        // 2. Squash-merged PR #2 (commit 2 not in origin/main, only matching PR #2's head_sha)
        //    with PR #1 listed first: remote branch and worktree go, local branch stays.
        let squash = fixture("second-pr-squash", true);
        let head1 = squash.head.clone();
        fs::write(squash.worktree.join("more"), "v2\n").unwrap();
        run(&squash.worktree, &["add", "more"]);
        run(&squash.worktree, &["commit", "-q", "-m", "second"]);
        let head2 = run(&squash.worktree, &["rev-parse", "HEAD"]);
        run(&squash.worktree, &["push", "-q", "origin", "t1"]);
        let steps = land(&squash.task, &squash.dir, &Base::Origin, |_| {
            Ok(vec![pr(1, head1.clone()), pr(2, head2.clone())])
        })
        .unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted", "deleted", "kept", "deleted"]);
        assert!(!squash.worktree.exists());
        assert!(!squash.branches().1.contains("refs/heads/t1"));

        // 3. Unmerged commit 3 after two merged PRs: nothing unmerged is deleted.
        let extra = fixture("second-pr-unmerged", true);
        let root = &extra.task.root;
        let head1 = extra.head.clone();
        fs::write(extra.worktree.join("more"), "v2\n").unwrap();
        run(&extra.worktree, &["add", "more"]);
        run(&extra.worktree, &["commit", "-q", "-m", "second"]);
        let head2 = run(&extra.worktree, &["rev-parse", "HEAD"]);
        run(root, &["merge", "-q", "--no-ff", "-m", "merge #2", "t1"]);
        run(root, &["push", "-q", "origin", "main"]);
        fs::write(extra.worktree.join("extra"), "v3\n").unwrap();
        run(&extra.worktree, &["add", "extra"]);
        run(&extra.worktree, &["commit", "-q", "-m", "unmerged"]);
        run(&extra.worktree, &["push", "-q", "origin", "t1"]);
        let steps = land(&extra.task, &extra.dir, &Base::Origin, |_| {
            Ok(vec![pr(1, head1.clone()), pr(2, head2.clone())])
        })
        .unwrap();
        assert_eq!(Fixture::actions(&steps), ["kept"; 4]);
        assert!(steps[1].reason.as_deref().unwrap().contains("is not in #1, #2"));
        assert!(extra.worktree.exists() && extra.branches().1.contains("refs/heads/t1"));
    }

    #[test]
    fn locked_worktree_quotes_path_uses_drop_wording_and_lands_after_unlock() {
        let fixture = fixture("locked-quote", true);
        let root = &fixture.task.root;
        // Put the worktree under a folder with a space in its name to verify shell quoting.
        let spaced_dir = root.join("my worktrees");
        fs::create_dir_all(&spaced_dir).unwrap();
        let wt = spaced_dir.join("t2");
        run(root, &["worktree", "add", "-q", "-b", "t2", wt.to_str().unwrap(), "origin/main"]);
        run(&wt, &["push", "-q", "origin", "t2"]);
        let head = run(&wt, &["rev-parse", "HEAD"]);
        fs::create_dir_all(root.join("runtime/t2")).unwrap();
        let config = TaskConfig { worktrees: Some("my worktrees".into()), ..TaskConfig::default() };
        let task = Task::new(root, Path::new(""), &config, "t2").unwrap();
        let own_lock = format!("claude agent t2 (pid {})", std::process::id());
        run(root, &["worktree", "lock", "--reason", &own_lock, wt.to_str().unwrap()]);
        let quoted = crate::shell::word(&fs::canonicalize(&wt).unwrap().to_string_lossy());
        assert!(quoted.starts_with('\''), "expected quoted path: {quoted}");

        // `--drop` refusal quotes the path and says "drop again" (not "land again").
        let drop_err =
            discard(&task, &fixture.dir, &Base::Origin, |_| panic!("closed")).err().unwrap();
        let drop_msg = drop_err.to_string();
        assert!(
            drop_msg.contains(&format!("git worktree unlock {quoted} and drop again")),
            "{drop_msg}"
        );
        assert!(!drop_msg.contains("land again"), "{drop_msg}");

        // `land` refusal quotes the path, says "land again", and leaves remote branch untouched.
        let land_err =
            land(&task, &fixture.dir, &Base::Origin, |_| panic!("looked up")).err().unwrap();
        let land_msg = land_err.to_string();
        assert!(
            land_msg.contains(&format!("git worktree unlock {quoted} and land again")),
            "{land_msg}"
        );
        assert!(run(root, &["ls-remote", "--heads", "origin"]).contains("refs/heads/t2"));

        // After unlocking, landing again deletes the remote branch, worktree, branch, and runtime.
        run(root, &["worktree", "unlock", wt.to_str().unwrap()]);
        let pr = Landing {
            number: 9,
            merged: true,
            state: "closed".into(),
            base: "main".into(),
            head_sha: head,
        };
        let steps = land(&task, &fixture.dir, &Base::Origin, |_| Ok(vec![pr])).unwrap();
        assert_eq!(Fixture::actions(&steps), ["deleted"; 4]);
        assert!(!run(root, &["ls-remote", "--heads", "origin"]).contains("refs/heads/t2"));
        assert!(!wt.exists() && !root.join("runtime/t2").exists());
    }

    #[test]
    fn local_land_names_main_checkout_branch_before_missing_base() {
        let fixture = fixture("no-base", false);
        let root = &fixture.task.root;
        run(root, &["remote", "remove", "origin"]);
        run(root, &["branch", "-m", "main", "develop"]);
        let base = Base::Local(local_base(root, &TaskConfig::default()).unwrap());
        assert!(matches!(base, Base::Local(None)));

        // Landing or dropping the main checkout's branch names it (without mentioning a missing base).
        let dev = Task::new(root, Path::new(""), &TaskConfig::default(), "develop").unwrap();
        let land_err =
            land(&dev, &fixture.dir, &base, |_| panic!("looked up")).err().unwrap().to_string();
        assert_eq!(land_err, "develop is the main checkout's branch, not a task");
        let drop_err =
            discard(&dev, &fixture.dir, &base, |_| panic!("closed")).err().unwrap().to_string();
        assert_eq!(drop_err, "develop is the main checkout's branch, not a task");

        // Landing another branch still reports the missing local base branch.
        let other_err = land(&fixture.task, &fixture.dir, &base, |_| panic!("looked up"))
            .err()
            .unwrap()
            .to_string();
        assert!(other_err.contains("no origin and no main or master branch"), "{other_err}");
    }
}
