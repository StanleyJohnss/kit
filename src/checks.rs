//! The record of `kit test` runs, one file per repository shared by its worktrees, and the
//! Checks section `kit pr` builds from it for a commit.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use globset::GlobSet;
use serde::{Deserialize, Serialize};

use crate::gitea::git;
use crate::markdown::{self, line_ending};
use crate::project::{root_hash, state_dir};

/// One `kit test` run: when and where, the commit and tree it ran on, what it picked and how
/// each stage it ran ended.
#[derive(Serialize, Deserialize)]
pub struct Run {
    /// UTC, `YYYYMMDDTHHMMSSZ`.
    pub time: String,
    pub machine: String,
    /// The project's folder below the worktree root (`Project::dir`): empty at the top, `sub`
    /// in a sub-project, whose stages are its own even where their names repeat.
    #[serde(default)]
    pub project: String,
    /// The worktree the run ran in (the hash of its canonical root), for `reuse = "worktree"`
    /// stages; None in records from before it and for `--on` runs, whose remote directory is
    /// temporary and removed after the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The commit the stages started on, or the one HEAD moved to while they ran, when its
    /// commit left the code as it was.
    pub head: String,
    /// `clean`, or `dirty` and the start of `code`.
    pub tree: String,
    /// The git tree of the worktree's content as git would commit it, the code the stages ran
    /// on; None in records from before it and for a tree that changed during the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub selection: Selection,
    /// The stages `kit test --all` runs by the kit.toml of the run: those a merge needs passed.
    #[serde(default)]
    pub required: Vec<String>,
    /// What picks each required stage, so a merge asks only for the stages its diff picks;
    /// empty in records from before it, where every required stage is needed.
    #[serde(default)]
    pub rules: BTreeMap<String, Rule>,
    pub stages: Vec<StageRun>,
}

/// A required stage's `paths` and `needs` from the kit.toml of the run.
#[derive(Serialize, Deserialize)]
pub struct Rule {
    /// The globs, relative to the project's folder; None when any change picks the stage.
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub needs: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Selection {
    /// `changed`, `all` or `rerun-failed`.
    pub pick: String,
    pub profile: Option<String>,
    pub base: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct StageRun {
    pub name: String,
    /// ok, failed or skipped; `interrupted` when a signal cut it short, `error` when an error
    /// in kit did, `not run` when its slots stayed busy or the run ended before it started;
    /// `targeted` for a run on targets that passed, and `unaffected` for the agent's decision
    /// that the stage needs no run on this code, both of which only `kit pr merge` weighs.
    pub status: String,
    pub seconds: f64,
    /// A hash of the stage's definition in kit.toml (`test::Stage::def`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub def: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<PathBuf>,
    /// Where an `ok` that did not run comes from: a pass kit reused or carried.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    /// The targets a run on targets gave the stage; empty for a full run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// The agent's reason: why a `targeted` pass is enough (`--enough`), or why the stage is
    /// `unaffected`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The pass a stage that did not run stands on.
#[derive(Serialize, Deserialize, Clone)]
pub struct Via {
    /// `reused`: it passed on the same code; `carried`: on older code, with nothing under its
    /// paths changed since.
    pub kind: String,
    /// The pass's run: its time, UTC as `Run::time`, and its commit.
    pub time: String,
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log: Option<PathBuf>,
    /// The pass's targets; empty for a full pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
}

pub const CLEAN: &str = "clean";

/// The worktree at `root`: its full HEAD SHA, `clean` or `dirty …`, and its code.
pub struct State {
    pub head: String,
    pub tree: String,
    /// The git tree of its content as git would commit it (see `code`); None when git cannot
    /// write it, as with an untracked file it cannot read.
    pub code: Option<String>,
}

impl State {
    /// HEAD with `code`, its tree, as on a host that runs on HEAD's tree exactly.
    pub fn clean(head: String, code: Option<String>) -> State {
        State { head, tree: CLEAN.to_owned(), code }
    }
}

/// The state of the worktree at `root`. A code git cannot write leaves the state dirty with no
/// code, so the run is still recorded, and with `warn` prints why on stderr. The code is
/// compared with the tree of the HEAD read first, so a commit that lands meanwhile does not
/// make the old HEAD look clean with the new code.
pub fn state(root: &Path, warn: bool) -> Result<State> {
    let head = git(root, &["rev-parse", "HEAD"])?;
    let code = match code(root) {
        Ok(code) => code,
        Err(error) => {
            if warn {
                let what = "the run counts as one on a dirty tree and no stage is reused";
                let _ = writeln!(std::io::stderr(), "kit: warning: {error:#}; {what}");
            }
            let tree = "dirty, code unknown".to_owned();
            return Ok(State { head, tree, code: None });
        }
    };
    let tree = match git(root, &["rev-parse", &format!("{head}^{{tree}}")])? == code {
        true => CLEAN.to_owned(),
        false => format!("dirty {}", &code[..12.min(code.len())]),
    };
    Ok(State { head, tree, code: Some(code) })
}

/// A temporary copy of the index, removed when dropped.
struct Index(PathBuf);

impl Drop for Index {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The git tree of the worktree at `root` as git would commit it: HEAD with every staged,
/// unstaged and untracked file git does not ignore, written by `git add -A` into a copy of the
/// index that lives only for this call, so the real index stays as it is and unchanged files
/// are not hashed again. The blobs and tree it writes stay in the repository as loose objects,
/// since later runs diff their code against this one to carry passes; `git gc` prunes them
/// once they expire.
fn code(root: &Path) -> Result<String> {
    let index = git(root, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let nanos = stamp.unwrap_or_default().subsec_nanos();
    let temp =
        Index(std::env::temp_dir().join(format!("kit-index-{}-{nanos}", std::process::id())));
    let with_index = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_INDEX_FILE", &temp.0)
            .stdin(Stdio::null())
            .output()
            .context("running git")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            // git warns before it fails, as with CRLF in a file: the error is the line to show.
            let lines = || stderr.lines().map(str::trim).filter(|line| !line.is_empty());
            let error = |line: &&str| line.starts_with("error:") || line.starts_with("fatal:");
            let why = lines().find(error).or_else(|| lines().next());
            let why = why.map_or(String::new(), |why| format!(": {why}"));
            bail!("git {}: {}{why}", args.join(" "), output.status);
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    match fs::copy(&index, &temp.0) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            with_index(&["read-tree", "HEAD"])?;
        }
        Err(error) => return Err(error).with_context(|| format!("copying {index}")),
    }
    with_index(&["add", "-A"])?;
    with_index(&["write-tree"])
}

/// The code a check looks at, and what changed in it since another code, for reused and
/// carried passes.
pub struct Code<'a> {
    /// A git tree: a commit's, or a worktree's as `state` reads it. None when git cannot tell.
    pub tree: Option<String>,
    /// The files, relative to the repository root, that differ between a tree and `tree`.
    changed: Changed<'a>,
    seen: RefCell<BTreeMap<String, Option<Vec<String>>>>,
}

/// What `Code` calls for the files changed since a tree.
type Changed<'a> = Box<dyn Fn(&str) -> Option<Vec<String>> + 'a>;

/// The older codes a check compares with at most, newest runs first: each costs a git diff.
const COMPARED: usize = 40;

impl<'a> Code<'a> {
    pub fn new(
        tree: Option<String>,
        changed: impl Fn(&str) -> Option<Vec<String>> + 'a,
    ) -> Code<'a> {
        Code { tree, changed: Box::new(changed), seen: RefCell::default() }
    }

    /// `rev`'s tree in the repository at `root`, a commit or a tree.
    pub fn of(root: &'a Path, rev: &str) -> Code<'a> {
        let tree = git(root, &["rev-parse", "--verify", "--quiet", &format!("{rev}^{{tree}}")]);
        let tree = tree.ok().filter(|tree| !tree.is_empty());
        let to = tree.clone();
        Code::new(tree, move |from| {
            let to = to.as_deref()?;
            let args = ["diff", "--name-only", "-z", "--no-renames", from, to];
            let list = crate::gitea::git_raw(root, &args).ok()?;
            Some(list.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect())
        })
    }

    /// The files that differ between `from` and this code, relative to the project's folder
    /// `project` and only its own; None when git cannot tell, or past `COMPARED` other codes.
    fn changed(&self, from: &str, project: &str) -> Option<Vec<String>> {
        let mut seen = self.seen.borrow_mut();
        if !seen.contains_key(from) {
            if seen.len() >= COMPARED {
                return None;
            }
            seen.insert(from.to_owned(), (self.changed)(from));
        }
        let files = seen[from].as_ref()?;
        let folder = if project.is_empty() { String::new() } else { format!("{project}/") };
        Some(
            files.iter().filter_map(|file| file.strip_prefix(&folder)).map(str::to_owned).collect(),
        )
    }

    /// Whether `run` ran on this code.
    fn holds(&self, run: &Run) -> bool {
        self.tree.is_some() && run.code == self.tree
    }

    /// Whether a pass in the project `project` on the code `from` carries to this code: the
    /// stage's globs `set` (`carrying`) match no file that changed since. Unlike
    /// `test::touches`, a change to kit.toml alone does not stop it: the stage's definition
    /// hash tells whether the stage changed, and `records` reads only runs with the same
    /// kit.toml.
    fn carries(&self, from: &str, project: &str, set: Option<&GlobSet>) -> bool {
        // A stage without globs never carries: no diff to read.
        let Some(set) = set else { return false };
        let Some(files) = self.changed(from, project) else { return false };
        !files.iter().any(|file| set.is_match(file))
    }
}

/// The globs a stage with `paths` carries passes by: None without paths, with `paths = []` or
/// with globs that do not build, so the stage never carries.
fn carrying(paths: Option<&[String]>) -> Option<GlobSet> {
    let paths = paths.filter(|paths| !paths.is_empty())?;
    crate::test::glob_set(paths).ok()
}

/// Which worktrees' runs `earlier`, `last` and `plan_last` consider for a stage.
#[derive(Clone, Copy)]
pub enum Scope<'a> {
    /// Any worktree of the repository.
    Any,
    /// Only runs from this worktree; None for a throwaway checkout such as `--on`, which never
    /// reuses an earlier run of a worktree-local stage.
    Worktree(Option<&'a str>),
}

impl Scope<'_> {
    fn holds(self, run: &Run) -> bool {
        match self {
            Scope::Any => true,
            Scope::Worktree(Some(worktree)) => run.worktree.as_deref() == Some(worktree),
            Scope::Worktree(None) => false,
        }
    }
}

/// The pass `kit test` stands on instead of running the stage `name` with the definition `def`
/// and `paths` of the project `project` on `machine`, on `targets` (none for a full run): the
/// newest result there with that definition, on this code or on older code it carries to, when
/// it passed. A failure, or no such result, runs the stage.
pub fn earlier(
    runs: &[Run],
    code: &Code,
    machine: &str,
    stage: (&str, &str),
    def: (&str, Option<&[String]>),
    targets: &[String],
    scope: Scope,
) -> Option<Via> {
    let last = last(runs, code, machine, stage, def, targets, scope)?;
    ["ok", "targeted"].contains(&last.stage.status.as_str()).then(|| last.via())
}

/// The newest result of the stage `name` with the definition `def` and `paths` of the project
/// `project` on `machine`, on this code or on older code it carries to, that says something of
/// a run on `targets`: a full run's `ok`, `failed` or `error`, a failure on any targets, and,
/// for a run on targets, a pass on the same ones. What `earlier` stands on when it passed, and
/// what `kit test --plan` shows alongside newer `--enough` passes.
pub struct Last<'a> {
    /// On this code; else on older code it carries to.
    pub same: bool,
    pub run: &'a Run,
    pub stage: &'a StageRun,
}

impl Last<'_> {
    /// The pass a stage stands on: `reused` on this code, `carried` from older code.
    pub fn via(&self) -> Via {
        via(if self.same { "reused" } else { "carried" }, self.stage, self.run)
    }
}

/// The stage's `Last` result, if it has one.
pub fn last<'a>(
    runs: &'a [Run],
    code: &Code,
    machine: &str,
    (project, name): (&str, &str),
    (def, paths): (&str, Option<&[String]>),
    targets: &[String],
    scope: Scope,
) -> Option<Last<'a>> {
    let tells = |stage: &StageRun| match stage.status.as_str() {
        "ok" => stage.targets.is_empty(),
        "failed" | "error" => true,
        "targeted" => !targets.is_empty() && stage.targets == targets,
        _ => false,
    };
    let set = carrying(paths);
    for run in runs
        .iter()
        .rev()
        .filter(|run| run.machine == machine && run.project == project && scope.holds(run))
    {
        let Some(from) = &run.code else { continue };
        let found =
            run.stages.iter().rev().find(|stage| {
                stage.name == name && stage.def.as_deref() == Some(def) && tells(stage)
            });
        let Some(stage) = found else { continue };
        let same = code.holds(run);
        if !same && !code.carries(from, project, set.as_ref()) {
            continue;
        }
        return Some(Last { same, run, stage });
    }
    None
}

/// The stage's `Last` result for `kit test --plan`: as `last`, except that when no full pass
/// (or pass on `targets`) stands, a newer `targeted` pass with `--enough` supersedes an earlier
/// failure from a different code, as `kit pr merge` and `--checks` weigh it.
pub fn plan_last<'a>(
    runs: &'a [Run],
    code: &Code,
    machine: &str,
    (project, name): (&str, &str),
    (def, paths): (&str, Option<&[String]>),
    targets: &[String],
    scope: Scope,
) -> Option<Last<'a>> {
    let mut enough: Option<Last<'a>> = None;
    let mut saw_failure = false;
    let set = carrying(paths);
    for run in runs
        .iter()
        .rev()
        .filter(|run| run.machine == machine && run.project == project && scope.holds(run))
    {
        let Some(from) = &run.code else { continue };
        let same = code.holds(run);
        if !same && !code.carries(from, project, set.as_ref()) {
            continue;
        }
        for stage in
            run.stages.iter().rev().filter(|s| s.name == name && s.def.as_deref() == Some(def))
        {
            match stage.status.as_str() {
                "ok" if stage.targets.is_empty() => {
                    if !saw_failure {
                        return Some(Last { same, run, stage });
                    }
                    // A full pass on `enough`'s own code clears any even older failure on it.
                    if let Some(found) = enough.as_ref()
                        && found.run.code == run.code
                    {
                        return enough;
                    }
                }
                "targeted" if !targets.is_empty() && stage.targets == targets && !saw_failure => {
                    return Some(Last { same, run, stage });
                }
                "targeted" if stage.reason.is_some() && !saw_failure => {
                    enough.get_or_insert(Last { same, run, stage });
                }
                "failed" => match enough.as_ref() {
                    Some(found) if found.run.code != run.code => {
                        saw_failure = true;
                    }
                    _ => return Some(Last { same, run, stage }),
                },
                "error" if enough.is_none() && !saw_failure => {
                    return Some(Last { same, run, stage });
                }
                _ => {}
            }
        }
    }
    enough
}

/// The repository's record file, keyed by the git directory its worktrees share.
fn store(root: &Path) -> Result<PathBuf> {
    Ok(state_dir()?.join("test").join(format!("runs-{}.jsonl", repository_hash(root)?)))
}

/// The hash of the git directory that the worktrees of `root`'s repository share.
pub fn repository_hash(root: &Path) -> Result<String> {
    let common = git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = fs::canonicalize(&common).unwrap_or_else(|_| common.into());
    Ok(root_hash(&common))
}

/// How large the record grows before `append` drops its older half.
const KEEP_BYTES: usize = 1 << 20;

/// Adds `run` to the repository's record, a JSON line under a lock, so parallel runs in its
/// worktrees each add theirs whole. Past `KEEP_BYTES` the oldest lines go, through a rename,
/// so a reader without the lock sees the old file or the new one.
pub fn append(root: &Path, run: &Run) -> Result<()> {
    let path = store(root)?;
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(path.parent().unwrap_or(&path))?;
        let lock = File::options().create(true).append(true).open(path.with_extension("lock"))?;
        lock.lock()?;
        let mut line = serde_json::to_string(run)?;
        line.push('\n');
        let mut file = File::options().create(true).append(true).open(&path)?;
        file.write_all(line.as_bytes())?;
        if file.metadata()?.len() as usize > KEEP_BYTES {
            let bytes = fs::read(&path)?;
            let start = trim_from(&bytes, KEEP_BYTES / 2);
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            let trimmed = fs::write(&temp, &bytes[start..]).and_then(|()| fs::rename(&temp, &path));
            if trimmed.is_err() {
                let _ = fs::remove_file(&temp);
            }
            trimmed?;
        }
        Ok(())
    };
    write().with_context(|| format!("writing {}", path.display()))
}

/// Where the record `bytes` starts once trimmed to about `keep` bytes of whole lines; never
/// past the start of the newest line, however long.
fn trim_from(bytes: &[u8], keep: usize) -> usize {
    let line_after =
        |at: usize| bytes[at..].iter().position(|&byte| byte == b'\n').map(|n| at + n + 1);
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let newest = body.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
    let cut = bytes.len().saturating_sub(keep);
    // A cut on the start of a line keeps that line.
    let start = if cut == 0 || bytes[cut - 1] == b'\n' { Some(cut) } else { line_after(cut) };
    start.map_or(newest, |start| start.min(newest))
}

/// The repository's runs, oldest first; none when kit test never ran here. A line that does
/// not parse is left out.
pub fn load(root: &Path) -> Result<Vec<Run>> {
    let path = store(root)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    Ok(text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
}

/// What the runs on `sha` with a clean tree say: the record `Tally::verdict` takes of each stage
/// (a decision does not stand over a failure; an error in kit says nothing), in the order
/// the stages first ran, and each stage they require and the PR's files need without one, with
/// the status it last had there (`not run` when they never list it). A stage is its project's:
/// the same name in two sub-projects is two stages, and the stages required are those of every
/// project that ran. `required` is false when they require no stage, as records from before
/// `required` do.
struct Newest<'a> {
    results: Vec<Found<'a>>,
    /// The project, the stage, its last status, and whether that status says nothing of the
    /// code, so an error note stands for it.
    missing: Vec<(&'a str, &'a str, String, bool)>,
    /// The newest `error` of each stage with no other record on the head's code, which the
    /// Checks section notes for a rerun.
    errors: Vec<(&'a StageRun, &'a Run)>,
    /// The required stages the PR's files do not need, as project and stage.
    not_needed: Vec<(&'a str, &'a str)>,
    /// The folders of the projects with stages that the PR's files touch and no run covers.
    unrun: Vec<&'a str>,
    required: bool,
}

/// What a PR changes: its files, relative to the repository root, and the projects at its head.
pub struct Diff {
    pub files: Vec<String>,
    pub projects: Vec<HeadProject>,
}

/// A project at a PR's head: the folder of a tracked kit.toml, empty at the root, and whether
/// that kit.toml has test stages.
pub struct HeadProject {
    pub folder: String,
    pub tested: bool,
}

/// The projects with stages that `diff`'s files fall in, each file in its deepest project, and
/// that have none of the runs `ran` marks, as folders in the order of the files.
fn unrun<'a>(runs: &[Run], ran: &[bool], diff: &'a Diff) -> Vec<&'a str> {
    let mut touched: Vec<&str> = Vec::new();
    for file in &diff.files {
        let holds = |project: &&HeadProject| {
            let rest = file.strip_prefix(project.folder.as_str());
            project.folder.is_empty() || rest.is_some_and(|rest| rest.starts_with('/'))
        };
        let deepest = diff.projects.iter().filter(holds).max_by_key(|project| project.folder.len());
        if let Some(project) = deepest.filter(|project| project.tested)
            && !touched.contains(&project.folder.as_str())
        {
            touched.push(&project.folder);
        }
    }
    let counts =
        |folder: &&str| runs.iter().zip(ran).any(|(run, &ran)| ran && run.project == *folder);
    touched.retain(|folder| !counts(folder));
    touched
}

/// A stage's newest result, the run it is in, and when it did not run on the head itself, the
/// pass it stands on.
type Found<'a> = (&'a StageRun, &'a Run, Option<Via>);

/// The pass `stage` of `run` is, as a `kind` (`reused`, `carried`) of pass: the one it stands
/// on itself, or itself.
fn via(kind: &str, stage: &StageRun, run: &Run) -> Via {
    match &stage.via {
        Some(via) if kind == "reused" => via.clone(),
        Some(via) => Via { kind: kind.to_owned(), ..via.clone() },
        None => Via {
            kind: kind.to_owned(),
            time: run.time.clone(),
            head: run.head.clone(),
            log: stage.log.clone(),
            targets: stage.targets.clone(),
        },
    }
}

/// How the Checks section and the merge warning name a project without a run.
fn no_run_in(folder: &str) -> String {
    match folder {
        "" => "no kit test run at the root".to_owned(),
        folder => format!("no kit test run in {folder}"),
    }
}

/// Whether `run` is on `sha` with a clean tree, or on `code`, `sha`'s code.
fn on_head(run: &Run, sha: &str, code: &Code) -> bool {
    (run.head == sha && run.tree == CLEAN) || code.holds(run)
}

/// A record of a stage, with its place in time among the stage's records.
type Rec<'a> = (&'a StageRun, &'a Run, usize);

/// A stage's records on one side, this code or older code that carries to it, weighed in time
/// order: a failure undoes the passes and decisions before it, a full pass counts and clears
/// the failure, a `targeted` pass with `--enough` on a different code clears an earlier carried
/// failure, and any other decision counts while no failure stands since the last full pass. An
/// `error`, kit's own, says nothing of the code and is never added.
#[derive(Default, Clone, Copy)]
struct Side<'a> {
    pass: Option<Rec<'a>>,
    /// A decision after `pass`.
    decision: Option<Rec<'a>>,
    failed: Option<Rec<'a>>,
}

impl<'a> Side<'a> {
    fn add(&mut self, rec: Rec<'a>, same_code: bool) {
        match rec.0.status.as_str() {
            "failed" => *self = Side { failed: Some(rec), ..Side::default() },
            "targeted" if !same_code => {
                let cleared = self
                    .failed
                    .is_some_and(|failed| rec.1.code.is_some() && failed.1.code != rec.1.code);
                if cleared {
                    *self = Side { decision: Some(rec), ..Side::default() };
                } else if self.failed.is_none() {
                    self.decision = Some(rec);
                }
            }
            _ if decision(rec.0) => {
                if self.failed.is_none() {
                    self.decision = Some(rec);
                }
            }
            _ => *self = Side { pass: Some(rec), ..Side::default() },
        }
    }

    fn any(&self) -> bool {
        self.pass.is_some() || self.decision.is_some() || self.failed.is_some()
    }
}

/// A stage's records on this code and on older code they carry to.
#[derive(Default)]
struct Tally<'a> {
    head: Side<'a>,
    carried: Side<'a>,
}

impl<'a> Tally<'a> {
    /// The record that decides the stage. The head's code decides first: its failure stands,
    /// and a carried record never overrides its full pass. A carried failure with no full pass
    /// on the head's code after it stands over `--unaffected` (and over a decision that ran
    /// before it), while a newer `targeted` pass with `--enough` on the head's code supersedes
    /// the earlier carried failure. Without a record on the head's code, the carried ones
    /// decide.
    fn verdict(&self) -> Option<Rec<'a>> {
        let (head, carried) = (&self.head, &self.carried);
        if head.failed.is_some() {
            return head.failed;
        }
        if let Some(decision) = head.decision {
            let cleared = |failed: &Rec| {
                head.pass.is_some_and(|pass| pass.2 > failed.2)
                    || (decision.0.status == "targeted" && decision.2 > failed.2)
            };
            return match carried.failed.filter(|failed| !cleared(failed)) {
                Some(failed) => head.pass.or(Some(failed)),
                None => Some(decision),
            };
        }
        head.pass.or(carried.decision).or(carried.pass).or(carried.failed)
    }
}

/// What the runs say of `sha`'s code `code`: which runs count, those on this code and those on
/// older code with the same kit.toml, the stages the runs require, what picks each, each
/// stage's `Tally`, in the order of its first record, with records on older code only for a
/// required stage, the record each stage last had on this code, and the newest `error` of each
/// stage on this code, in the order of the stages' first errors, which the tally leaves out.
struct Records<'a> {
    /// Whether each of the runs counts.
    ran: Vec<bool>,
    required: Vec<(&'a str, &'a str)>,
    rules: BTreeMap<(&'a str, &'a str), &'a Rule>,
    tally: Vec<((&'a str, &'a str), Tally<'a>)>,
    last: BTreeMap<(&'a str, &'a str), &'a StageRun>,
    errors: Vec<(&'a StageRun, &'a Run)>,
}

fn records<'a>(runs: &'a [Run], sha: &str, code: &Code) -> Records<'a> {
    let head: Vec<bool> = runs.iter().map(|run| on_head(run, sha, code)).collect();
    // The runs on older code with the same kit.toml, newest first, as `Code` compares only so
    // many.
    let mut source = vec![false; runs.len()];
    for (at, run) in runs.iter().enumerate().rev().filter(|&(at, _)| !head[at]) {
        let same_toml = |files: Vec<String>| !files.iter().any(|file| file == "kit.toml");
        let from = run.code.as_deref();
        source[at] = from.and_then(|from| code.changed(from, &run.project)).is_some_and(same_toml);
    }
    let mut last: BTreeMap<(&str, &str), &StageRun> = BTreeMap::new();
    let mut required: Vec<(&str, &str)> = Vec::new();
    let mut rules: BTreeMap<(&str, &str), &Rule> = BTreeMap::new();
    let on_head = runs.iter().zip(&head).filter_map(|(run, &head)| head.then_some(run));
    let sources = runs.iter().zip(&source).rev().filter_map(|(run, &source)| source.then_some(run));
    for run in on_head.chain(sources) {
        for name in &run.required {
            if !required.contains(&key(run, name)) {
                required.push(key(run, name));
            }
        }
        for (name, rule) in &run.rules {
            rules.entry(key(run, name)).or_insert(rule);
        }
    }
    let mut tally: Vec<((&str, &str), Tally)> = Vec::new();
    let mut errors: Vec<(&StageRun, &Run)> = Vec::new();
    // Each stage's globs, built once.
    let mut sets: BTreeMap<(&str, &str), Option<GlobSet>> = BTreeMap::new();
    let mut at_time = 0;
    for (at, run) in runs.iter().enumerate() {
        let head = head[at];
        if !head && !source[at] {
            continue;
        }
        for stage in &run.stages {
            let want = key(run, &stage.name);
            if head {
                last.insert(want, stage);
                if stage.status == "error" {
                    let seen =
                        |(stage, run): &&mut (&StageRun, &Run)| key(run, &stage.name) == want;
                    match errors.iter_mut().find(seen) {
                        Some(newest) => *newest = (stage, run),
                        None => errors.push((stage, run)),
                    }
                }
            }
            if !weighs(stage) {
                continue;
            }
            if !head {
                let set = sets.entry(want).or_insert_with(|| {
                    carrying(rules.get(&want).and_then(|rule| rule.paths.as_deref()))
                });
                let carries = |from: &str| code.carries(from, want.0, set.as_ref());
                if !run.code.as_deref().is_some_and(carries) {
                    continue;
                }
            }
            let at = match tally.iter().position(|(seen, _)| *seen == want) {
                Some(at) => at,
                None => {
                    tally.push((want, Tally::default()));
                    tally.len() - 1
                }
            };
            let entry = &mut tally[at].1;
            let side = if head { &mut entry.head } else { &mut entry.carried };
            side.add((stage, run, at_time), head);
            at_time += 1;
        }
    }
    // Older code speaks only for the stages a merge needs: another stage keeps what its
    // records on the head's code give it.
    tally.retain_mut(|(want, entry)| {
        if !required.contains(want) {
            entry.carried = Side::default();
        }
        entry.head.any() || entry.carried.any()
    });
    let ran = head.iter().zip(&source).map(|(&head, &source)| head || source).collect();
    Records { ran, required, rules, tally, last, errors }
}

/// The failure that `kit pr merge` counts over a new decision on each of the stages `names` of
/// the project `project` on `sha`'s code `code`, from any machine: the newest failure on this
/// code with no full pass after it, or, with no full pass on this code and for a stage a merge
/// requires, one on older code that carries to it; and whether it ran on this code.
pub fn standing_failures<'a>(
    runs: &'a [Run],
    sha: &str,
    code: &Code,
    project: &str,
    names: &[&str],
) -> Vec<Option<(&'a StageRun, &'a Run, bool)>> {
    let Records { tally, .. } = records(runs, sha, code);
    let failure = |name: &str| {
        let (_, entry) = tally.iter().find(|(seen, _)| *seen == (project, name))?;
        if let Some((stage, run, _)) = entry.head.failed {
            return Some((stage, run, true));
        }
        if entry.head.pass.is_some() {
            return None;
        }
        entry.carried.failed.map(|(stage, run, _)| (stage, run, false))
    };
    names.iter().map(|name| failure(name)).collect()
}

/// `code` is `sha`'s: runs on the same code count as runs on it, and the passes of runs on
/// older code with the same kit.toml carry to it where nothing under the stage's paths
/// changed. `diff` is what the PR changes; None needs every required stage of the projects
/// that ran.
fn newest<'a>(runs: &'a [Run], sha: &str, code: &Code, diff: Option<&'a Diff>) -> Newest<'a> {
    let files = diff.map(|diff| &diff.files[..]);
    let Records { ran, required, rules, tally, last, errors } = records(runs, sha, code);
    let on_head = |run: &Run| on_head(run, sha, code);
    let failed_on = |stage: &StageRun, run: &Run| {
        let head = run.head.get(..7).unwrap_or(&run.head);
        format!("{} on {head}, {}", status(stage), time(&run.time))
    };
    let decided_on_head =
        |want: &(&str, &str)| tally.iter().any(|(seen, entry)| seen == want && entry.head.any());
    let errors = errors
        .into_iter()
        .filter(|(stage, run)| !decided_on_head(&key(run, &stage.name)))
        .collect();
    let mut results: Vec<Found> = Vec::new();
    // The line of each stage still failing on older code.
    let mut failing: BTreeMap<(&str, &str), String> = BTreeMap::new();
    for (want, entry) in tally {
        match entry.verdict() {
            Some((stage, run, _)) if on_head(run) => {
                let other = run.head != sha || run.tree != CLEAN;
                let via = stage.via.clone().or_else(|| other.then(|| via("reused", stage, run)));
                results.push((stage, run, via));
            }
            Some((stage, run, _)) if !failure(stage) => {
                results.push((stage, run, Some(via("carried", stage, run))));
            }
            // Still failing as far as its paths tell: the merge names the failure and where it
            // came from. A status the head's code has here says nothing of the code (skipped,
            // not run, interrupted, an error), as its results are above, so it does not hide
            // the failure.
            Some((stage, run, _)) => {
                failing.insert(want, failed_on(stage, run));
            }
            None => {}
        }
    }
    let any = !required.is_empty();
    let needed = match files {
        Some(files) => needed(&required, &rules, files),
        None => required.clone(),
    };
    let not_needed = required.iter().copied().filter(|want| !needed.contains(want)).collect();
    let missing = needed
        .into_iter()
        .filter(|&want| !results.iter().any(|(stage, run, _)| key(run, &stage.name) == want))
        .map(|want| {
            let (failed, last) = (failing.remove(&want), last.get(&want));
            // A last record that neither weighs nor is the agent's decision says nothing of
            // the code; a failure it does not hide does.
            let silent = failed.is_none() && last.is_some_and(|&s| !weighs(s) && !decision(s));
            let status = match (failed, last) {
                (Some(failed), _) => failed,
                (None, Some(stage)) if stage.status == "targeted" => {
                    "passed only its targets, with no --enough".to_owned()
                }
                (None, Some(stage)) => stage.status.clone(),
                (None, None) => "not run".to_owned(),
            };
            (want.0, want.1, status, silent)
        })
        .collect();
    let unrun = diff.map_or_else(Vec::new, |diff| unrun(runs, &ran, diff));
    Newest { results, missing, errors, not_needed, unrun, required: any }
}

/// The `required` stages the PR's `files` need, in their order: those `picks` takes and the
/// stages these need, as `kit test --changed` adds them.
fn needed<'a>(
    required: &[(&'a str, &'a str)],
    rules: &BTreeMap<(&str, &str), &'a Rule>,
    files: &[String],
) -> Vec<(&'a str, &'a str)> {
    let picked = |want: &(&str, &str)| picks(rules.get(want).copied(), want.0, files);
    let needs = |want: &(&str, &str), other: &(&str, &str)| {
        let rule = rules.get(want);
        want.0 == other.0 && rule.is_some_and(|rule| rule.needs.iter().any(|need| need == other.1))
    };
    crate::test::with_needs_by(required, picked, needs).into_iter().copied().collect()
}

/// Whether the runs on `sha`'s code (or carried to it) record any required stage.
pub fn has_required(runs: &[Run], sha: &str, code: &Code) -> bool {
    !records(runs, sha, code).required.is_empty()
}

/// The checked stages of `sha` that incoming commits from `base` touching `incoming` files
/// would make stale during `kit pr merge --update`: each stage the PR needs (`needed`, or all
/// `required` without `diff`) whose paths match an incoming file (or whose project's `kit.toml`
/// changed, or that has no `paths`, `paths = []`, no rule, or bad globs when any incoming file
/// falls in its project), plus any checked stage that transitively needs a stale one. Also
/// flags a project's required stages when `incoming` edits that project's `kit.toml` and the PR
/// touches files in that project (even if no stage was needed under the old `kit.toml`).
pub fn stale_on_update(
    runs: &[Run],
    sha: &str,
    code: &Code,
    diff: Option<&Diff>,
    incoming: &[String],
) -> Vec<String> {
    if incoming.is_empty() {
        return Vec::new();
    }
    let Records { required, rules, .. } = records(runs, sha, code);
    if required.is_empty() {
        return Vec::new();
    }
    let checked = match diff {
        Some(diff) => needed(&required, &rules, &diff.files),
        None => required.clone(),
    };
    let mut stale: Vec<bool> = checked
        .iter()
        .map(|want| touches_project(rules.get(want).copied(), want.0, incoming))
        .collect();
    // A checked stage that needs a stale stage in the same project is stale too.
    loop {
        let mut changed = false;
        for (at, &(project, name)) in checked.iter().enumerate() {
            if stale[at] {
                continue;
            }
            let Some(rule) = rules.get(&(project, name)) else { continue };
            let stale_need = checked.iter().zip(&stale).any(|(&(other_proj, other_name), &bad)| {
                bad && other_proj == project && rule.needs.iter().any(|need| need == other_name)
            });
            if stale_need {
                stale[at] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut names: Vec<String> = checked
        .iter()
        .zip(&stale)
        .filter(|&(_, &bad)| bad)
        .map(|(&(project, name), _)| stage_name(project, name))
        .collect();
    // If `base` edited a project's `kit.toml` while the PR also touched files in that project
    // (even if no stage matched under the old `kit.toml`), the base's `kit.toml` may have added
    // or widened stages covering the PR's files.
    if let Some(diff) = diff {
        for &(project, name) in &required {
            let folder = if project.is_empty() { String::new() } else { format!("{project}/") };
            let toml = format!("{folder}kit.toml");
            let pr_in_project = diff.files.iter().any(|file| file.starts_with(&folder));
            if pr_in_project && incoming.iter().any(|file| file == &toml) {
                let shown = stage_name(project, name);
                if !names.contains(&shown) {
                    names.push(shown);
                }
            }
        }
    }
    names
}

/// Whether `incoming` files (relative to the repository root) touch a stage of `project` with
/// `rule`: false when no incoming file lies in `project`; otherwise true for `kit.toml`, any
/// file matching its `paths`, or any incoming file in `project` when the stage has no `paths`,
/// `paths = []`, no rule, or globs that do not build.
fn touches_project(rule: Option<&Rule>, project: &str, files: &[String]) -> bool {
    let folder = if project.is_empty() { String::new() } else { format!("{project}/") };
    let local: Vec<String> =
        files.iter().filter_map(|file| file.strip_prefix(&folder)).map(str::to_owned).collect();
    if local.is_empty() {
        return false;
    }
    let Some(paths) = rule.and_then(|rule| rule.paths.as_ref()).filter(|paths| !paths.is_empty())
    else {
        return true;
    };
    let Ok(set) = crate::test::glob_set(paths) else {
        return true;
    };
    crate::test::touches(Some(&set), &local)
}

/// Whether `rule` picks its stage of the project in the folder `project` for the PR's `files`:
/// as `kit test --changed` picks it in that project, a change to its kit.toml included, except
/// that a stage with `paths = []`, which `--changed` leaves to `--all`, is always picked, as is
/// one without paths, without a rule or whose globs do not build.
fn picks(rule: Option<&Rule>, project: &str, files: &[String]) -> bool {
    let Some(paths) = rule.and_then(|rule| rule.paths.as_ref()).filter(|paths| !paths.is_empty())
    else {
        return true;
    };
    let Ok(set) = crate::test::glob_set(paths) else {
        return true;
    };
    let folder = if project.is_empty() { String::new() } else { format!("{project}/") };
    let files: Vec<String> =
        files.iter().filter_map(|file| file.strip_prefix(&folder)).map(str::to_owned).collect();
    crate::test::touches(Some(&set), &files)
}

/// A stage's identity across runs: its project's folder and its name.
fn key<'a>(run: &'a Run, name: &'a str) -> (&'a str, &'a str) {
    (&run.project, name)
}

/// A stage as the Checks section names it: `sub/x: name` in a sub-project.
fn stage_name(project: &str, name: &str) -> String {
    match project {
        "" => name.to_owned(),
        project => format!("{project}: {name}"),
    }
}

/// Whether `kit pr merge` weighs a stage's record: a pass or failure of a full run, a failure
/// on targets, and the decisions, a `targeted` pass with `--enough` and `unaffected`. An
/// `error`, kit's own, says nothing of the code.
fn weighs(stage: &StageRun) -> bool {
    match stage.status.as_str() {
        "ok" | "failed" | "unaffected" => true,
        "targeted" => stage.reason.is_some(),
        _ => false,
    }
}

/// Whether the record is the agent's decision rather than a run of the whole stage.
fn decision(stage: &StageRun) -> bool {
    matches!(stage.status.as_str(), "targeted" | "unaffected")
}

/// Whether the record is a failure, which no decision stands over; an `error` is kit's own and
/// says nothing of the code.
fn failure(stage: &StageRun) -> bool {
    stage.status == "failed"
}

/// What `kit pr merge` still needs: a stage without a pass or a decision, as its project, name
/// and status, or a project with stages without a run (`stage` None).
#[derive(Debug)]
pub struct Lack {
    pub project: String,
    pub stage: Option<String>,
    pub status: String,
}

impl std::fmt::Display for Lack {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.stage {
            Some(name) => write!(f, "{} {}", stage_name(&self.project, name), self.status),
            None => f.write_str(&no_run_in(&self.project)),
        }
    }
}

#[cfg(test)]
impl PartialEq<&str> for Lack {
    fn eq(&self, text: &&str) -> bool {
        format!("{self}") == *text
    }
}

impl Lack {
    /// The command, run at the repository root, that would settle it.
    pub fn settle(&self) -> String {
        let at = match self.project.as_str() {
            "" => String::new(),
            project => format!(" --project {project}"),
        };
        match &self.stage {
            None => format!("kit test{at} --changed"),
            Some(name) if self.status.starts_with("FAILED") => {
                format!("fix it, then kit test{at} --stage {name}")
            }
            Some(name) => format!("kit test{at} --stage {name}"),
        }
    }
}

/// What keeps the runs on `sha` with a clean tree from being the proof `kit pr merge` takes:
/// each stage the PR's `diff` needs (all required ones when None) without a pass or a decision
/// as its newest result, and any other stage whose newest result on the head's code is a
/// failure, then each project the diff touches without such a run; empty for a pass. When no run
/// requires a stage and the diff touches no project with stages that lacks a run, why: there is
/// none, or an older kit wrote them. The stages may pass in several runs, and passes and
/// decisions on the same code or carried to it from older code count (`newest`).
pub fn lacking(
    runs: &[Run],
    sha: &str,
    code: &Code,
    diff: Option<&Diff>,
) -> Result<Vec<Lack>, String> {
    let newest = newest(runs, sha, code, diff);
    let unrun = newest.unrun.iter().map(|&folder| Lack {
        project: folder.to_owned(),
        stage: None,
        status: String::new(),
    });
    if !newest.required {
        if !newest.unrun.is_empty() {
            return Ok(unrun.collect());
        }
        if runs.iter().any(|run| on_head(run, sha, code)) {
            return Err(format!(
                "the kit test runs on {sha}'s code are from a kit that did not record the \
                 stages a merge needs: run kit test again"
            ));
        }
        return Err(format!("no kit test run on {sha}'s code"));
    }
    let failed = newest.results.iter().filter(|(stage, ..)| failure(stage));
    let failed = failed
        .map(|(stage, run, _)| (run.project.as_str(), stage.name.as_str(), status(stage).into()));
    let missing =
        newest.missing.into_iter().map(|(project, name, status, _)| (project, name, status));
    let stages = failed.chain(missing).map(|(project, name, status)| Lack {
        project: project.to_owned(),
        stage: Some(name.to_owned()),
        status,
    });
    Ok(stages.chain(unrun).collect())
}

/// How the Checks section and the merge name a stage's result.
fn status(stage: &StageRun) -> &'static str {
    match stage.status.as_str() {
        "ok" | "targeted" => "ok",
        "unaffected" => "unaffected",
        "error" => "error",
        _ => "FAILED",
    }
}

/// How the Checks section says a stage was checked: its status, with the targets of a run on
/// targets (`ok on tests/a.py`).
fn how(stage: &StageRun) -> String {
    match stage.targets.is_empty() {
        true => status(stage).to_owned(),
        false => format!("{} on {}", status(stage), crate::test::shown(&stage.targets)),
    }
}

/// The `## Checks` section for `sha`: the result that decides each stage that passed, failed
/// or was decided in runs on it with a clean tree, the stages `--all` runs that the PR's
/// `diff` needs and that have none, with the status they last had, a note for each stage
/// whose only records on it are errors in kit, the projects it touches that have no such run,
/// a line naming the stages it does not need, and how many runs on it had a dirty tree. A pass
/// on the same code in another run, or carried from older code, says so and names the commit
/// it ran on.
pub fn section(runs: &[Run], sha: &str, code: &Code, diff: Option<&Diff>) -> String {
    let on_sha: Vec<&Run> = runs.iter().filter(|run| run.head == sha).collect();
    // A run on the SHA with a dirty tree never holds its code, which is the SHA's tree.
    let dirty = on_sha.iter().filter(|run| run.tree != CLEAN).count();
    let Newest { results, missing, errors, not_needed, unrun, .. } = newest(runs, sha, code, diff);
    let mut text = String::from("## Checks\n\n");
    let none = results.is_empty() && missing.is_empty() && errors.is_empty();
    if on_sha.is_empty() && none {
        text.push_str(&format!("No `kit test` run on {sha} on {}.\n", machine()));
    } else if none && not_needed.is_empty() {
        text.push_str(&format!("No `kit test` run on {sha}'s code.\n"));
    } else if none && unrun.is_empty() {
        // A `--changed` run that matched no stage, on a diff that needs none.
        text.push_str(&format!("`kit test` on {sha}'s code: the diff needs no stage.\n"));
    } else {
        text.push_str(&format!("`kit test` on {sha}'s code:\n\n"));
        for (stage, run, via) in &results {
            let (name, seconds, how) =
                (stage_name(&run.project, &stage.name), stage.seconds, how(stage));
            let unaffected = stage.status == "unaffected";
            let line = match via {
                None if unaffected => format!("{how}, {}", time(&run.time)),
                None => format!("{how} {seconds:.1}s, {}", time(&run.time)),
                Some(via) => {
                    let head = via.head.get(..7).unwrap_or(&via.head);
                    let (kind, at) = (&via.kind, time(&via.time));
                    match stage.status.as_str() {
                        "unaffected" => format!("{how}, {kind} from {head}, decided {at}"),
                        "ok" | "targeted" => format!("{how}, {kind} from {head}, passed {at}"),
                        _ => format!("{how} {seconds:.1}s on {head}, {at}"),
                    }
                }
            };
            let reason = match (stage.status.as_str(), &stage.reason) {
                ("targeted", Some(reason)) => format!("; enough: {reason}"),
                ("unaffected", Some(reason)) => format!(": {reason}"),
                _ => String::new(),
            };
            let log = via.as_ref().and_then(|via| via.log.as_ref()).or(stage.log.as_ref());
            let log = log.map_or(String::new(), |log| format!(" (log {})", log.display()));
            text.push_str(&format!("- {name} {line} on {}{reason}{log}\n", run.machine));
        }
        let noted =
            |want: (&str, &str)| errors.iter().any(|(stage, run)| key(run, &stage.name) == want);
        for (project, name, status, silent) in missing {
            // The note below says it, and a later status that says nothing of the code (cut
            // short, not run, skipped) asks for the same rerun.
            if silent && noted((project, name)) {
                continue;
            }
            text.push_str(&format!("- {} {status}\n", stage_name(project, name)));
        }
        // An error in kit says nothing of the code: a note to rerun, whatever decides the stage.
        for (stage, run) in &errors {
            let at = clock(&run.time);
            let log =
                stage.log.as_ref().map_or(String::new(), |log| format!("; log {}", log.display()));
            let name = stage_name(&run.project, &stage.name);
            text.push_str(&format!("- {name}: kit error at {at}, rerun{log}\n"));
        }
        for folder in unrun {
            text.push_str(&format!("- {}\n", no_run_in(folder)));
        }
    }
    let idle = not_needed.iter().filter(|&&(project, name)| {
        !results.iter().any(|(stage, run, _)| key(run, &stage.name) == (project, name))
    });
    let idle: Vec<String> = idle.map(|&(project, name)| stage_name(project, name)).collect();
    if !idle.is_empty() {
        text.push_str(&format!("\nNot needed by the diff: {}.\n", idle.join(", ")));
    }
    match dirty {
        0 => {}
        1 => text.push_str("\n1 run on it with uncommitted changes is not counted.\n"),
        n => {
            text.push_str(&format!("\n{n} runs on it with uncommitted changes are not counted.\n"))
        }
    }
    text
}

/// `20261029T201349Z` as `2026-10-29 20:13 UTC`.
fn time(stamp: &str) -> String {
    parts(stamp)
        .map_or_else(|| stamp.to_owned(), |[y, m, d, h, min]| format!("{y}-{m}-{d} {h}:{min} UTC"))
}

/// `20261029T201349Z` as `20:13 UTC`.
fn clock(stamp: &str) -> String {
    parts(stamp).map_or_else(|| stamp.to_owned(), |[.., h, min]| format!("{h}:{min} UTC"))
}

/// A `Run::time` stamp's year, month, day, hour and minute.
fn parts(stamp: &str) -> Option<[&str; 5]> {
    Some([
        stamp.get(..4)?,
        stamp.get(4..6)?,
        stamp.get(6..8)?,
        stamp.get(9..11)?,
        stamp.get(11..13)?,
    ])
}

/// `body` with its Checks section replaced by `section`, or with `section` added at the end
/// after a blank line. The section takes the line ending of the heading it replaces, or else
/// of the body's last line; the bytes around it stay as they are.
pub fn put_section(body: &str, section: &str) -> String {
    let found = markdown::section(body, "checks");
    let eol = match found {
        Some((from, _)) => line_ending(body[from..].split_inclusive('\n').next().unwrap_or("")),
        None => line_ending(&body[..body.rfind('\n').map_or(0, |at| at + 1)]),
    };
    let section = markdown::with_ending(section, eol);
    if let Some((from, to)) = found {
        let gap = if to < body.len() { eol } else { "" };
        return format!("{}{section}{gap}{}", &body[..from], &body[to..]);
    }
    let mut out = body.to_owned();
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(eol);
    }
    out.push_str(&section);
    out
}

/// This machine's host name.
pub fn machine() -> String {
    let mut name = [0u8; 256];
    // SAFETY: gethostname writes at most name.len() bytes into name.
    let found = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
    let end = name.iter().position(|&byte| byte == 0).unwrap_or(name.len());
    if found { String::from_utf8_lossy(&name[..end]).into_owned() } else { "?".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef01234567";
    const B: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn run(head: &str, tree: &str, stages: &[(&str, &str)]) -> Run {
        Run {
            time: "20261029T201349Z".into(),
            machine: "box".into(),
            project: String::new(),
            worktree: None,
            head: head.into(),
            tree: tree.into(),
            code: None,
            selection: Selection { pick: "all".into(), profile: None, base: None },
            required: stages.iter().map(|(name, _)| (*name).into()).collect(),
            rules: BTreeMap::new(),
            stages: stages
                .iter()
                .map(|(name, status)| StageRun {
                    name: (*name).into(),
                    status: (*status).into(),
                    seconds: 1.0,
                    ..StageRun::default()
                })
                .collect(),
        }
    }

    fn passed(runs: &[Run], sha: &str) -> bool {
        lacking(runs, sha, &none_code(), None).is_ok_and(|lacking| lacking.is_empty())
    }

    /// No code: only runs on the SHA with a clean tree count.
    fn none_code() -> Code<'static> {
        Code::new(None, |_| None)
    }

    #[test]
    fn a_merge_needs_only_the_stages_the_diff_picks_and_what_they_need() {
        let rule = |paths: Option<&[&str]>, needs: &[&str]| Rule {
            paths: paths.map(|paths| paths.iter().map(|path| (*path).into()).collect()),
            needs: needs.iter().map(|need| (*need).into()).collect(),
        };
        let mut top = run(A, CLEAN, &[("docs", "ok"), ("any", "ok"), ("all", "ok")]);
        top.required = ["build", "test", "docs", "any", "all"].map(String::from).to_vec();
        top.rules = BTreeMap::from([
            ("build".into(), rule(Some(&["Cargo.*"]), &[])),
            ("test".into(), rule(Some(&["src/**"]), &["build"])),
            ("docs".into(), rule(Some(&["docs/**", "*.md"]), &[])),
            ("any".into(), rule(None, &[])),
            ("all".into(), rule(Some(&[]), &[])),
        ]);
        let mut web = run(A, CLEAN, &[]);
        web.project = "web".into();
        web.required = vec!["e2e".into()];
        web.rules = BTreeMap::from([("e2e".into(), rule(Some(&["src/**"]), &[]))]);
        let runs = [top, web];
        let diff = |files: &[&str], projects: &[(&str, bool)]| Diff {
            files: files.iter().map(|file| (*file).into()).collect(),
            projects: projects
                .iter()
                .map(|&(folder, tested)| HeadProject { folder: folder.into(), tested })
                .collect(),
        };
        let lacking =
            |files: &[&str]| lacking(&runs, A, &none_code(), Some(&diff(files, &[]))).unwrap();
        // Docs alone: paths that match, no paths, and `paths = []` are needed, and passed.
        assert!(lacking(&["docs/pr.md", "AGENTS.md", "docs/a/b.md"]).is_empty());
        // A stage's needs come along; `*.md` stays at the top, and `src/` is the top's own.
        assert_eq!(lacking(&["src/main.rs", "web/README.md"]), ["build not run", "test not run"]);
        assert_eq!(lacking(&["web/src/app.ts"]), ["web: e2e not run"]);
        // A change to a project's kit.toml needs all of its stages.
        assert_eq!(lacking(&["kit.toml"]), ["build not run", "test not run"]);
        assert_eq!(lacking(&["web/kit.toml"]), ["web: e2e not run"]);
        // Without the PR's files, or in a record without rules, every required stage counts.
        assert_eq!(super::lacking(&runs, A, &none_code(), None).unwrap().len(), 3);
        let old = run(A, CLEAN, &[("docs", "ok")]);
        let old = Run { required: vec!["docs".into(), "test".into()], ..old };
        let docs = diff(&["docs/pr.md"], &[]);
        assert_eq!(super::lacking(&[old], A, &none_code(), Some(&docs)).unwrap(), ["test not run"]);
        let text = section(&runs, A, &none_code(), Some(&docs));
        assert!(text.contains("- docs ok") && !text.contains("- test"));
        assert!(text.contains("Not needed by the diff: build, test, web: e2e."));
        // A `--changed` run that matched no stage is the proof for a diff that needs none.
        let mut none = run(A, CLEAN, &[]);
        none.project = "web".into();
        none.required = vec!["e2e".into()];
        none.rules = BTreeMap::from([("e2e".into(), rule(Some(&["src/**"]), &[]))]);
        let none = [none];
        let projects = [("", true), ("web", true), ("web/site", false)];
        let ignored = diff(&["web/.gitignore"], &projects);
        assert!(super::lacking(&none, A, &none_code(), Some(&ignored)).unwrap().is_empty());
        let text = section(&none, A, &none_code(), Some(&ignored));
        let want = "code: the diff needs no stage.\n\nNot needed by the diff: web: e2e.";
        assert!(text.contains(want));
        // Each project the diff touches, the deepest for each file, needs a run of its own; a
        // file outside every project, or in one without stages, needs none.
        let root = diff(&["src/main.rs", "web/site/a.html"], &projects);
        assert_eq!(
            super::lacking(&none, A, &none_code(), Some(&root)).unwrap(),
            ["no kit test run at the root"]
        );
        assert!(
            section(&none, A, &none_code(), Some(&root))
                .contains("- no kit test run at the root\n")
        );
        let outside = diff(&["src/main.rs"], &projects[1..]);
        assert!(super::lacking(&none, A, &none_code(), Some(&outside)).unwrap().is_empty());
    }

    #[test]
    fn merge_proof_is_a_clean_run_on_the_sha_that_failed_nothing() {
        let ok = [("fmt", "ok"), ("test", "ok")];
        assert!(passed(&[run(A, CLEAN, &ok)], A));
        assert!(!passed(&[run(A, CLEAN, &ok)], B));
        assert!(!passed(&[run(A, "dirty 0123456789ab", &ok)], A));
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "ok"), ("test", "failed")])], A));
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "failed"), ("test", "skipped")])], A));
        assert!(!passed(&[run(A, CLEAN, &[])], A));
        // Clean runs from a kit that did not record the required stages say so.
        let old = Run { required: Vec::new(), ..run(A, CLEAN, &ok) };
        assert!(lacking(&[old], A, &none_code(), None).unwrap_err().contains("did not record"));
        assert!(lacking(&[], A, &none_code(), None).unwrap_err().starts_with("no kit test run"));
        // An earlier failure does not undo a later run that passed.
        assert!(passed(&[run(A, CLEAN, &[("test", "failed")]), run(A, CLEAN, &ok)], A));
        // An error in kit says nothing of the code: a later one leaves the pass standing, and
        // one alone leaves the stage unchecked, to rerun.
        assert!(passed(&[run(A, CLEAN, &ok), run(A, CLEAN, &[("test", "error")])], A));
        let errored = [run(A, CLEAN, &[("fmt", "ok"), ("test", "error")])];
        let lacks = lacking(&errored, A, &none_code(), None).unwrap();
        assert_eq!(lacks, ["test error"]);
        assert_eq!(lacks[0].settle(), "kit test --stage test");
    }

    #[test]
    fn an_error_in_kit_never_decides_a_stage() {
        let rule = || Rule { paths: Some(vec!["src/**".into()]), needs: vec![] };
        let at = |head: &str, code: &str, status: &str| {
            let mut run = run(head, CLEAN, &[("unit", status)]);
            run.code = Some(code.into());
            run.rules = BTreeMap::from([("unit".into(), rule())]);
            run.stages[0].log = Some(format!("/logs/{status}.log").into());
            run
        };
        let head = Code::new(Some("head-tree".into()), |from: &str| {
            (from == "old-tree").then(|| vec!["README.md".to_owned()])
        });
        // A carried failure, then a full pass on the head's code, then an error there: the pass
        // stands, and the section has no note.
        let runs =
            [at(B, "old-tree", "failed"), at(A, "head-tree", "ok"), at(A, "head-tree", "error")];
        assert!(lacking(&runs, A, &head, None).unwrap().is_empty());
        let text = section(&runs, A, &head, None);
        assert!(
            text.contains("- unit ok 1.0s, 2026-10-29 20:13 UTC on box")
                && !text.contains("kit error")
        );
        // A carried pass and only an error on the head's code: the pass decides, and the section
        // notes the error.
        let runs = [at(B, "old-tree", "ok"), at(A, "head-tree", "error")];
        assert!(lacking(&runs, A, &head, None).unwrap().is_empty());
        let text = section(&runs, A, &head, None);
        assert!(text.contains("- unit ok, carried from 89abcde"));
        assert!(text.contains("- unit: kit error at 20:13 UTC, rerun; log /logs/error.log\n"));
        // Only an error: the stage is unchecked, and the note stands for its line.
        let runs = [at(A, "head-tree", "error")];
        assert_eq!(lacking(&runs, A, &head, None).unwrap(), ["unit error"]);
        let text = section(&runs, A, &head, None);
        assert!(text.contains("- unit: kit error at 20:13 UTC") && !text.contains("- unit error"));
        // A stage no run requires keeps its line: its error, or its decision over a carried
        // failure, which speaks only for required stages.
        let optional = |run: Run| Run { required: Vec::new(), ..run };
        let mut lint = optional(run(A, CLEAN, &[("lint", "error")]));
        lint.code = Some("head-tree".into());
        let runs = [at(A, "head-tree", "ok"), lint];
        assert!(lacking(&runs, A, &head, None).unwrap().is_empty());
        assert!(section(&runs, A, &head, None).contains("- lint: kit error at 20:13 UTC"));
        let mut broke = optional(at(B, "old-tree", "failed"));
        broke.stages[0].name = "lint".into();
        broke.rules = BTreeMap::from([("lint".into(), rule())]);
        let mut decided = optional(at(A, "head-tree", "unaffected"));
        decided.stages[0].name = "lint".into();
        decided.stages[0].reason = Some("comments".into());
        let runs = [at(A, "head-tree", "ok"), broke, decided];
        assert!(lacking(&runs, A, &head, None).unwrap().is_empty());
        assert!(section(&runs, A, &head, None).contains("- lint unaffected, 2026-10-29 20:13 UTC"));
    }

    #[test]
    fn a_stage_of_one_sub_project_does_not_stand_for_the_same_name_in_another() {
        let lint = |project: &str, status| Run {
            project: project.into(),
            ..run(A, CLEAN, &[("lint", status)])
        };
        assert!(!passed(&[lint("web", "failed"), lint("api", "ok")], A));
        assert!(passed(&[lint("web", "ok"), lint("api", "ok")], A));
        let text = section(&[lint("web", "failed"), lint("api", "ok")], A, &none_code(), None);
        assert!(text.contains("- web: lint FAILED") && text.contains("- api: lint ok"));
    }

    #[test]
    fn a_run_cut_short_proves_nothing_about_the_stages_it_did_not_start() {
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "ok"), ("test", "not run")])], A));
    }

    #[test]
    fn merge_proof_needs_the_newest_result_of_every_required_stage_ok() {
        let required = vec!["fmt".to_owned(), "test".to_owned()];
        let subset = |stages| Run { required: required.clone(), ..run(A, CLEAN, stages) };
        // A --changed or --profile run that left a required stage out.
        assert!(!passed(&[subset(&[("fmt", "ok")])], A));
        // Results add up across runs, and the newest of each stage counts.
        let full = run(A, CLEAN, &[("fmt", "ok"), ("test", "failed")]);
        assert!(passed(&[full, subset(&[("test", "ok")])], A));
        let full = run(A, CLEAN, &[("fmt", "ok"), ("test", "ok")]);
        assert!(!passed(&[full, subset(&[("test", "failed")])], A));
        // The section shows what the rule sees.
        let text = section(&[subset(&[("fmt", "ok")])], A, &none_code(), None);
        assert!(text.contains("- fmt ok") && text.contains("- test not run"));
        let text = section(
            &[run(A, CLEAN, &[("fmt", "failed"), ("test", "skipped")])],
            A,
            &none_code(),
            None,
        );
        assert!(text.contains("- fmt FAILED") && text.contains("- test skipped"));
    }

    #[test]
    fn a_pass_carries_to_the_head_only_while_nothing_under_its_paths_changed() {
        let mut older = run(B, "dirty 0123456789ab", &[("unit", "ok"), ("docs", "ok")]);
        older.code = Some("old-tree".into());
        let rule =
            |paths: Option<&str>| Rule { paths: paths.map(|p| vec![p.into()]), needs: vec![] };
        older.rules =
            BTreeMap::from([("unit".into(), rule(Some("src/**"))), ("docs".into(), rule(None))]);
        let runs = [older];
        // The head's code, and the files changed since the run's.
        let head = |files: &'static [&'static str]| {
            let changed = move |from: &str| {
                (from == "old-tree").then(|| files.iter().map(|file| (*file).into()).collect())
            };
            Code::new(Some("head-tree".into()), changed)
        };
        // Only a file outside unit's paths changed: its pass carries; docs has no paths, so it
        // never carries.
        let readme = head(&["README.md"]);
        assert_eq!(lacking(&runs, A, &readme, None).unwrap(), ["docs not run"]);
        assert!(section(&runs, A, &readme, None).contains("- unit ok, carried from 89abcde"));
        // A file under them changed: nothing carries; a changed kit.toml leaves no run to stand on.
        let both = ["unit not run", "docs not run"];
        assert_eq!(lacking(&runs, A, &head(&["src/main.rs"]), None).unwrap(), both);
        assert!(lacking(&runs, A, &head(&["kit.toml"]), None).is_err());
        // A run on the same code, here a dirty tree on another commit, is the head's own.
        let same = Code::new(Some("old-tree".into()), |_| Some(Vec::new()));
        assert!(lacking(&runs, A, &same, None).unwrap().is_empty());
        assert!(section(&runs, A, &same, None).contains("- docs ok, reused from 89abcde"));
        // A failure that would carry is named as one.
        let mut failed = run(B, "dirty 0123456789ab", &[("unit", "failed")]);
        failed.code = Some("old-tree".into());
        failed.rules = BTreeMap::from([("unit".into(), rule(Some("src/**")))]);
        let failure = "unit FAILED on 89abcde, 2026-10-29 20:13 UTC";
        // A head status that says nothing of the code does not hide it.
        let skipped = run(A, CLEAN, &[("unit", "skipped")]);
        assert_eq!(lacking(&[failed, skipped], A, &readme, None).unwrap(), [failure]);
    }

    #[test]
    fn a_decision_counts_on_the_heads_code_until_a_file_under_its_paths_changes() {
        let rule = |path: &str| Rule { paths: Some(vec![path.into()]), needs: vec![] };
        let decided = |head: &str, status: &str, reason: Option<&str>| {
            let mut run = run(head, CLEAN, &[("docs", status)]);
            run.required = vec!["unit".into(), "docs".into()];
            run.rules =
                BTreeMap::from([("unit".into(), rule("src/**")), ("docs".into(), rule("docs/**"))]);
            run.stages[0].reason = reason.map(str::to_owned);
            run
        };
        let unit = Run {
            required: vec!["unit".into(), "docs".into()],
            ..run(A, CLEAN, &[("unit", "ok")])
        };
        // A stage the PR touches with neither a pass nor a decision stops the merge.
        assert_eq!(lacking(&[unit], A, &none_code(), None).unwrap(), ["docs not run"]);
        let unit = || Run {
            required: vec!["unit".into(), "docs".into()],
            ..run(A, CLEAN, &[("unit", "ok")])
        };
        // `--unaffected` on the head's code settles it, and the section says why.
        let unaffected = decided(A, "unaffected", Some("Rust comments only"));
        let runs = [unit(), unaffected];
        assert!(lacking(&runs, A, &none_code(), None).unwrap().is_empty());
        let want = "- docs unaffected, 2026-10-29 20:13 UTC on box: Rust comments only\n";
        assert!(section(&runs, A, &none_code(), None).contains(want));
        // A pass on targets settles it only with --enough.
        let mut targeted = decided(A, "targeted", Some("only the export changed"));
        targeted.stages[0].targets = vec!["docs/export.md".into()];
        let runs = [unit(), targeted];
        assert!(lacking(&runs, A, &none_code(), None).unwrap().is_empty());
        let want = "- docs ok on docs/export.md 1.0s, 2026-10-29 20:13 UTC on box; enough: only";
        assert!(section(&runs, A, &none_code(), None).contains(want));
        let [unit_run, mut bare] = runs;
        bare.stages[0].reason = None;
        let lacks = lacking(&[unit_run, bare], A, &none_code(), None).unwrap();
        assert_eq!(lacks, ["docs passed only its targets, with no --enough"]);
        // A decision does not stand over a failure on the same code.
        let failed = decided(A, "failed", None);
        let runs = [unit(), failed, decided(A, "unaffected", Some("comments"))];
        assert_eq!(lacking(&runs, A, &none_code(), None).unwrap(), ["docs FAILED"]);
        // On older code, a decision carries while nothing under its stage's paths changes.
        let mut older = decided(B, "unaffected", Some("comments"));
        older.stages.insert(
            0,
            StageRun { name: "unit".into(), status: "ok".into(), ..StageRun::default() },
        );
        older.code = Some("old-tree".into());
        let runs = [older];
        let head = |files: &'static [&'static str]| {
            let changed = move |from: &str| {
                (from == "old-tree").then(|| files.iter().map(|file| (*file).into()).collect())
            };
            Code::new(Some("head-tree".into()), changed)
        };
        assert!(lacking(&runs, A, &head(&["README.md"]), None).unwrap().is_empty());
        let want = "- docs unaffected, carried from 89abcde, decided 2026-10-29 20:13 UTC";
        assert!(section(&runs, A, &head(&["README.md"]), None).contains(want));
        assert_eq!(lacking(&runs, A, &head(&["docs/a.md"]), None).unwrap(), ["docs not run"]);
        // A failure that carries to the head stands over a decision on the head's code.
        let mut broke = decided(B, "failed", None);
        broke.code = Some("old-tree".into());
        let runs = [broke, decided(A, "unaffected", Some("comments"))];
        let lacks = lacking(&runs, A, &head(&["README.md"]), None).unwrap();
        assert_eq!(
            lacks.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["unit not run", "docs FAILED on 89abcde, 2026-10-29 20:13 UTC"]
        );
        assert_eq!(lacks[0].settle(), "kit test --stage unit");
        // A full pass on the head's code clears that failure, and a decision after it counts.
        let mut broke = decided(B, "failed", None);
        broke.code = Some("old-tree".into());
        let runs = [broke, unit(), decided(A, "ok", None), decided(A, "unaffected", Some("c"))];
        assert!(lacking(&runs, A, &head(&["README.md"]), None).unwrap().is_empty());
        // A failure after the decision stands, whichever code it ran on.
        let mut broke = decided(B, "failed", None);
        broke.code = Some("old-tree".into());
        let runs = [unit(), decided(A, "unaffected", Some("c")), broke];
        let lacks = lacking(&runs, A, &head(&["README.md"]), None).unwrap();
        assert_eq!(lacks, ["docs FAILED on 89abcde, 2026-10-29 20:13 UTC"]);
        // The head's own code decides first: a later carried pass does not clear its failure,
        let older =
            |status: &str| Run { code: Some("old-tree".into()), ..decided(B, status, None) };
        let runs = [unit(), decided(A, "failed", None), older("ok")];
        assert_eq!(lacking(&runs, A, &head(&["README.md"]), None).unwrap(), ["docs FAILED"]);
        // and a later carried failure or error does not undo its full pass.
        for status in ["failed", "error"] {
            let runs = [unit(), decided(A, "ok", None), older(status)];
            assert!(lacking(&runs, A, &head(&["README.md"]), None).unwrap().is_empty());
            let pass = decided(A, "ok", None);
            let runs = [unit(), pass, decided(A, "unaffected", Some("c")), older(status)];
            assert!(lacking(&runs, A, &head(&["README.md"]), None).unwrap().is_empty());
        }
        // A carried error says nothing of the code, so a decision stands over it.
        let runs = [unit(), decided(A, "unaffected", Some("c")), older("error")];
        assert!(lacking(&runs, A, &head(&["README.md"]), None).unwrap().is_empty());
    }

    #[test]
    fn a_targeted_pass_with_enough_on_newer_code_supersedes_an_earlier_failure() {
        const C: &str = "fedcba9876543210fedcba9876543210fedcba98";
        let rule = || Rule { paths: Some(vec!["src/**".into()]), needs: vec![] };
        let make =
            |head: &str, code: &str, status: &str, targets: &[&str], reason: Option<&str>| {
                let mut r = run(head, CLEAN, &[("db", status)]);
                r.code = Some(code.into());
                r.rules = BTreeMap::from([("db".into(), rule())]);
                r.stages[0].def = Some("def1".into());
                r.stages[0].log = Some(format!("/logs/{head}-{status}.log").into());
                r.stages[0].targets = targets.iter().map(|t| (*t).into()).collect();
                r.stages[0].reason = reason.map(str::to_owned);
                r
            };
        let code_b = Code::new(Some("tree-b".into()), |from: &str| {
            (from == "tree-a").then(|| vec!["README.md".to_owned()])
        });
        let code_c = Code::new(Some("tree-c".into()), |from: &str| {
            ["tree-a", "tree-b"].contains(&from).then(|| vec!["docs/note.md".to_owned()])
        });
        let failed_a = make(A, "tree-a", "failed", &["tests/test_x.py"], None);
        let pass_b =
            make(B, "tree-b", "targeted", &["tests/test_x.py"], Some("fixed regression in test_x"));
        let runs = [failed_a, pass_b];

        // On commit B: targeted pass with --enough supersedes commit A's carried failure.
        assert!(lacking(&runs, B, &code_b, None).unwrap().is_empty());
        let text = section(&runs, B, &code_b, None);
        assert!(
            text.contains("- db ok on tests/test_x.py 1.0s")
                && text.contains("; enough: fixed regression in test_x")
                && !text.contains("FAILED"),
            "unexpected section on B:\n{text}"
        );
        let paths = [String::from("src/**")];
        let planned =
            plan_last(&runs, &code_b, "box", ("", "db"), ("def1", Some(&paths)), &[], Scope::Any)
                .unwrap();
        assert!(planned.same);
        assert_eq!(planned.run.head, B);
        assert_eq!(planned.stage.status, "targeted");
        assert_eq!(planned.stage.reason.as_deref(), Some("fixed regression in test_x"));
        // A full `kit test` still runs the stage (does not reuse a targeted pass for a full run).
        assert!(
            earlier(&runs, &code_b, "box", ("", "db"), ("def1", Some(&paths)), &[], Scope::Any)
                .is_none()
        );
        // Re-running the same target reuses commit B's targeted pass.
        assert!(
            earlier(
                &runs,
                &code_b,
                "box",
                ("", "db"),
                ("def1", Some(&paths)),
                &[String::from("tests/test_x.py")],
                Scope::Any,
            )
            .is_some()
        );

        // On commit C (docs-only after B): B's targeted pass carries cleanly over A's failure.
        assert!(lacking(&runs, C, &code_c, None).unwrap().is_empty());
        let text_c = section(&runs, C, &code_c, None);
        assert!(
            text_c.contains("- db ok on tests/test_x.py, carried from 89abcde")
                && text_c.contains("; enough: fixed regression in test_x")
                && !text_c.contains("FAILED"),
            "unexpected section on C:\n{text_c}"
        );
        let planned_c =
            plan_last(&runs, &code_c, "box", ("", "db"), ("def1", Some(&paths)), &[], Scope::Any)
                .unwrap();
        assert!(!planned_c.same);
        assert_eq!(planned_c.run.head, B);
        assert_eq!(planned_c.stage.reason.as_deref(), Some("fixed regression in test_x"));

        // Without --enough, commit A's failure still stands in both checks and --plan.
        let bare_b = make(B, "tree-b", "targeted", &["tests/test_x.py"], None);
        let runs_bare = [make(A, "tree-a", "failed", &["tests/test_x.py"], None), bare_b];
        assert_eq!(
            lacking(&runs_bare, B, &code_b, None).unwrap(),
            ["db FAILED on 0123456, 2026-10-29 20:13 UTC"]
        );
        let planned_bare = plan_last(
            &runs_bare,
            &code_b,
            "box",
            ("", "db"),
            ("def1", Some(&paths)),
            &[],
            Scope::Any,
        )
        .unwrap();
        assert_eq!(planned_bare.stage.status, "failed");

        // On the SAME code, a targeted pass with --enough does NOT clear a failure.
        let runs_same = [
            make(B, "tree-b", "failed", &["tests/test_x.py"], None),
            make(B, "tree-b", "targeted", &["tests/test_x.py"], Some("flaky")),
        ];
        assert_eq!(lacking(&runs_same, B, &code_b, None).unwrap(), ["db FAILED"]);
        let planned_same = plan_last(
            &runs_same,
            &code_b,
            "box",
            ("", "db"),
            ("def1", Some(&paths)),
            &[],
            Scope::Any,
        )
        .unwrap();
        assert_eq!(planned_same.stage.status, "failed");

        // A carried failure that ran AFTER commit B's targeted pass still stands.
        let runs_later_fail = [
            make(B, "tree-b", "targeted", &["tests/test_x.py"], Some("fixed")),
            make(A, "tree-a", "failed", &["tests/test_x.py"], None),
        ];
        assert_eq!(
            lacking(&runs_later_fail, B, &code_b, None).unwrap(),
            ["db FAILED on 0123456, 2026-10-29 20:13 UTC"]
        );
        let planned_later = plan_last(
            &runs_later_fail,
            &code_b,
            "box",
            ("", "db"),
            ("def1", Some(&paths)),
            &[],
            Scope::Any,
        )
        .unwrap();
        assert_eq!(planned_later.stage.status, "failed");
    }

    #[test]
    fn worktree_scope_isolates_reuse_and_plan_across_worktrees() {
        let mut w1 = run(A, CLEAN, &[("install", "ok")]);
        w1.code = Some("tree-a".into());
        w1.worktree = Some("wt1".into());
        w1.stages[0].def = Some("def1".into());
        let mut legacy = run(A, CLEAN, &[("install", "ok")]);
        legacy.code = Some("tree-a".into());
        legacy.stages[0].def = Some("def1".into());
        let same = Code::new(Some("tree-a".into()), |_| Some(Vec::new()));
        let carried = Code::new(Some("tree-b".into()), |from| {
            (from == "tree-a").then(|| vec!["README.md".to_owned()])
        });
        let paths = [String::from("package.json")];
        let name = ("", "install");
        let def = ("def1", Some(&paths[..]));

        // Same worktree reuses and carries its own pass.
        assert!(
            earlier(&[w1], &same, "box", name, def, &[], Scope::Worktree(Some("wt1"))).is_some()
        );
        let mut w1_again = run(A, CLEAN, &[("install", "ok")]);
        w1_again.code = Some("tree-a".into());
        w1_again.worktree = Some("wt1".into());
        w1_again.stages[0].def = Some("def1".into());
        let runs = [w1_again];
        assert!(
            earlier(&runs, &carried, "box", name, def, &[], Scope::Worktree(Some("wt1"))).is_some()
        );
        // Another worktree or a throwaway checkout (`--on`) never reuses or carries it.
        assert!(
            earlier(&runs, &same, "box", name, def, &[], Scope::Worktree(Some("wt2"))).is_none()
        );
        assert!(
            earlier(&runs, &carried, "box", name, def, &[], Scope::Worktree(Some("wt2"))).is_none()
        );
        assert!(
            plan_last(&runs, &same, "box", name, def, &[], Scope::Worktree(Some("wt2"))).is_none()
        );
        assert!(earlier(&runs, &same, "box", name, def, &[], Scope::Worktree(None)).is_none());
        // Legacy records without a worktree tag are not reused for worktree-scoped stages.
        assert!(
            earlier(&[legacy], &same, "box", name, def, &[], Scope::Worktree(Some("wt1")))
                .is_none()
        );
        // Default Scope::Any still shares across worktrees.
        assert!(earlier(&runs, &same, "box", name, def, &[], Scope::Any).is_some());
    }

    #[test]
    fn stale_on_update_flags_only_checked_stages_touched_by_incoming_base_files() {
        let rule = |paths: Option<&[&str]>, needs: &[&str]| Rule {
            paths: paths.map(|paths| paths.iter().map(|path| (*path).into()).collect()),
            needs: needs.iter().map(|need| (*need).into()).collect(),
        };
        let mut top = run(A, CLEAN, &[("build", "ok"), ("backend", "ok"), ("docs", "ok")]);
        top.required = vec!["build".into(), "backend".into(), "docs".into()];
        top.rules = BTreeMap::from([
            ("build".into(), rule(Some(&["Cargo.*"]), &[])),
            ("backend".into(), rule(Some(&["backend/**"]), &["build"])),
            ("docs".into(), rule(Some(&["docs/**"]), &[])),
        ]);
        let mut web = run(A, CLEAN, &[("e2e", "ok")]);
        web.project = "web".into();
        web.required = vec!["e2e".into()];
        web.rules = BTreeMap::from([("e2e".into(), rule(None, &[]))]);
        let runs = [top, web];
        let diff = |files: &[&str]| Diff {
            files: files.iter().map(|file| (*file).into()).collect(),
            projects: vec![
                HeadProject { folder: String::new(), tested: true },
                HeadProject { folder: "web".into(), tested: true },
            ],
        };
        let incoming = |files: &[&str]| files.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>();

        // PR touches backend/caller.py (checked: build, backend, web: e2e because e2e has no paths).
        // Base touches only docs/guide.md -> none of build/backend/web:e2e are touched!
        let pr_backend = diff(&["backend/caller.py"]);
        assert!(
            stale_on_update(
                &runs,
                A,
                &none_code(),
                Some(&pr_backend),
                &incoming(&["docs/guide.md"])
            )
            .is_empty()
        );
        // Base touches backend/api.py -> backend is stale!
        assert_eq!(
            stale_on_update(
                &runs,
                A,
                &none_code(),
                Some(&pr_backend),
                &incoming(&["backend/api.py"])
            ),
            ["backend"]
        );
        // Base touches Cargo.toml -> build is stale, AND backend (which needs build) is stale too!
        assert_eq!(
            stale_on_update(&runs, A, &none_code(), Some(&pr_backend), &incoming(&["Cargo.toml"])),
            ["build", "backend"]
        );
        // Base touches kit.toml -> all checked root stages are stale!
        assert_eq!(
            stale_on_update(&runs, A, &none_code(), Some(&pr_backend), &incoming(&["kit.toml"])),
            ["build", "backend", "docs"]
        );
        // Base touches web/anything.ts -> web: e2e (paths = None) is stale!
        assert_eq!(
            stale_on_update(&runs, A, &none_code(), Some(&pr_backend), &incoming(&["web/a.ts"])),
            ["web: e2e"]
        );
        // Empty incoming -> never stale.
        assert!(stale_on_update(&runs, A, &none_code(), Some(&pr_backend), &[]).is_empty());

        // PR touches only .gitignore (no root stage needed under old kit.toml), base edits kit.toml:
        // root stages are flagged because base's kit.toml may now cover .gitignore.
        let pr_misc = diff(&[".gitignore"]);
        assert_eq!(
            stale_on_update(&runs, A, &none_code(), Some(&pr_misc), &incoming(&["kit.toml"])),
            ["build", "backend", "docs"]
        );

        // Stage with paths = [] is stale whenever base touches a file in its project.
        let mut all_only = run(A, CLEAN, &[("smoke", "ok")]);
        all_only.required = vec!["smoke".into()];
        all_only.rules = BTreeMap::from([("smoke".into(), rule(Some(&[]), &[]))]);
        assert_eq!(
            stale_on_update(
                &[all_only],
                A,
                &none_code(),
                Some(&pr_backend),
                &incoming(&["docs/x.md"])
            ),
            ["smoke"]
        );
    }

    #[test]
    fn trim_keeps_the_newest_line_whole() {
        let bytes = b"old\nolder\nnewest line\n";
        assert_eq!(&bytes[trim_from(bytes, 14)..], b"newest line\n");
        // A cut that falls on the start of a line keeps that line.
        assert_eq!(&bytes[trim_from(bytes, 18)..], b"older\nnewest line\n");
        // A newest line longer than `keep` stays whole.
        assert_eq!(&bytes[trim_from(bytes, 5)..], b"newest line\n");
    }

    #[test]
    fn checks_section_replaces_its_own_lines_only() {
        let new = "## Checks\n\nnew\n";
        let body =
            "# What\n\ntext\n\n## Checks\n\nold\n```\n## not a heading\n```\n\n## Next\n\nend";
        let want = "# What\n\ntext\n\n## Checks\n\nnew\n\n## Next\n\nend";
        assert_eq!(put_section(body, new), want);
        // At the end it runs to the end; without one it goes after a blank line.
        assert_eq!(put_section("a\n\n## Checks  \nold\n", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("a", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("a\n", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("", new), new);
        // A heading in a code fence is not the section.
        let fenced = "```\n## Checks\n```\n";
        assert_eq!(put_section(fenced, new), format!("{fenced}\n{new}"));
        // A fence closes only with its own marker, at least as long; ```x``` opens none.
        let nested = "~~~~\n```\n## Checks\n~~~\n~~~~\n```x```\n## Checks\nold\n## Next\n";
        let want = "~~~~\n```\n## Checks\n~~~\n~~~~\n```x```\n## Checks\n\nnew\n\n## Next\n";
        assert_eq!(put_section(nested, new), want);
        // A CRLF body gets CRLF lines, the blank line kit adds included.
        assert_eq!(put_section("a\r\n", new), "a\r\n\r\n## Checks\r\n\r\nnew\r\n");
        let crlf = "## Checks\r\nold\r\n## Next\r\n";
        assert_eq!(put_section(crlf, new), "## Checks\r\n\r\nnew\r\n\r\n## Next\r\n");
        // Any case, spaces or tabs after the marks, and closing marks.
        for heading in ["## checks", "##  Checks ##", "##\tCHECKS\t#"] {
            let body = format!("{heading}\nold\n# Next\n");
            assert_eq!(put_section(&body, new), "## Checks\n\nnew\n\n# Next\n");
        }
        assert_eq!(put_section("##Checks\n", new), "##Checks\n\n## Checks\n\nnew\n");
        // The ending is the replaced heading's, or the last line's when added.
        assert_eq!(put_section("a\r\n## Checks\nold\n", new), "a\r\n## Checks\n\nnew\n");
        assert_eq!(put_section("a\r\nb\n", new), "a\r\nb\n\n## Checks\n\nnew\n");
    }
}
