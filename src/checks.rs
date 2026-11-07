//! The record of `kit test` runs, one file per repository shared by its worktrees, and the
//! Checks section `kit pr` builds from it for a commit.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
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
    /// in kit did, `not run` when its slots stayed busy or the run ended before it started.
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

/// The state of the worktree at `root`. A code git cannot write leaves the state dirty with no
/// code, so the run is still recorded, and with `warn` prints why on stderr.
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
    let tree = match git(root, &["rev-parse", "HEAD^{tree}"])? == code {
        true => CLEAN.to_owned(),
        false => format!("dirty {}", &code[..12.min(code.len())]),
    };
    Ok(State { head, tree, code: Some(code) })
}

/// The git tree of the worktree at `root` as git would commit it: HEAD with every staged,
/// unstaged and untracked file git does not ignore, written by `git add -A` into a copy of the
/// index, so the real index stays as it is and unchanged files are not hashed again.
fn code(root: &Path) -> Result<String> {
    let index = git(root, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let nanos = stamp.unwrap_or_default().subsec_nanos();
    let temp = std::env::temp_dir().join(format!("kit-index-{}-{nanos}", std::process::id()));
    let with_index = |args: &[&str]| -> Result<String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_INDEX_FILE", &temp)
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
    let tree = (|| {
        match fs::copy(&index, &temp) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {
                with_index(&["read-tree", "HEAD"])?;
            }
            Err(error) => return Err(error).with_context(|| format!("copying {index}")),
        }
        with_index(&["add", "-A"])?;
        with_index(&["write-tree"])
    })();
    let _ = fs::remove_file(&temp);
    tree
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

    /// Whether a pass with `paths` in the project `project` on the code `from` carries to this
    /// code: the stage has paths, none of them matches a file that changed since, and, with
    /// `toml`, the project's kit.toml is the same. A stage without paths, or `paths = []`,
    /// never carries.
    fn carries(&self, from: &str, project: &str, paths: Option<&[String]>, toml: bool) -> bool {
        let Some(paths) = paths.filter(|paths| !paths.is_empty()) else { return false };
        let (Ok(set), Some(files)) = (crate::test::glob_set(paths), self.changed(from, project))
        else {
            return false;
        };
        !files.iter().any(|file| set.is_match(file) || (toml && file == "kit.toml"))
    }
}

/// The pass `kit test` stands on instead of running the stage `name` with the definition `def`
/// and `paths` of the project `project` on `machine`: the newest result there with that
/// definition, on this code or on older code it carries to, when it passed. A failure, or no
/// such result, runs the stage.
pub fn earlier(
    runs: &[Run],
    code: &Code,
    machine: &str,
    stage: (&str, &str),
    def: (&str, Option<&[String]>),
) -> Option<Via> {
    let last = last(runs, code, machine, stage, def)?;
    (last.stage.status == "ok").then(|| last.via())
}

/// The newest result, `ok`, `failed` or `error`, of the stage `name` with the definition `def`
/// and `paths` of the project `project` on `machine`, on this code or on older code it carries
/// to: what `earlier` stands on when it passed, and what `kit test --plan` shows.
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
) -> Option<Last<'a>> {
    for run in runs.iter().rev().filter(|run| run.machine == machine && run.project == project) {
        let Some(from) = &run.code else { continue };
        let found = run.stages.iter().rev().find(|stage| {
            stage.name == name
                && stage.def.as_deref() == Some(def)
                && ["ok", "failed", "error"].contains(&stage.status.as_str())
        });
        let Some(stage) = found else { continue };
        let same = code.holds(run);
        if !same && !code.carries(from, project, paths, false) {
            continue;
        }
        return Some(Last { same, run, stage });
    }
    None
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

/// What the runs on `sha` with a clean tree say: the newest ok, failed or error result of each
/// stage (an error in kit leaves the stage unproven, so it undoes an earlier ok), in the order
/// the stages first ran, and each stage they require and the PR's files need without one, with
/// the status it last had there (`not run` when they never list it). A stage is its project's:
/// the same name in two sub-projects is two stages, and the stages required are those of every
/// project that ran. `required` is false when they require no stage, as records from before
/// `required` do.
struct Newest<'a> {
    results: Vec<Found<'a>>,
    /// The project, the stage and its last status.
    missing: Vec<(&'a str, &'a str, String)>,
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
/// that have no run that `ran` takes, as folders in the order of the files.
fn unrun<'a>(runs: &[Run], ran: impl Fn(&Run) -> bool, diff: &'a Diff) -> Vec<&'a str> {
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
    touched.retain(|folder| !runs.iter().any(|run| run.project == *folder && ran(run)));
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

/// `code` is `sha`'s: runs on the same code count as runs on it, and the passes of runs on
/// older code with the same kit.toml carry to it where nothing under the stage's paths
/// changed. `diff` is what the PR changes; None needs every required stage of the projects
/// that ran.
fn newest<'a>(runs: &'a [Run], sha: &str, code: &Code, diff: Option<&'a Diff>) -> Newest<'a> {
    let files = diff.map(|diff| &diff.files[..]);
    let on_head = |run: &Run| (run.head == sha && run.tree == CLEAN) || code.holds(run);
    // Newest first, as `Code` compares only so many.
    let sources: Vec<&Run> = runs
        .iter()
        .rev()
        .filter(|run| !on_head(run))
        .filter(|run| {
            let same_toml = |files: Vec<String>| !files.iter().any(|file| file == "kit.toml");
            let from = run.code.as_deref();
            from.and_then(|from| code.changed(from, &run.project)).is_some_and(same_toml)
        })
        .collect();
    let mut results: Vec<Found> = Vec::new();
    let mut last: BTreeMap<(&str, &str), String> = BTreeMap::new();
    let mut required: Vec<(&str, &str)> = Vec::new();
    let mut rules: BTreeMap<(&str, &str), &Rule> = BTreeMap::new();
    let head_runs = runs.iter().filter(|run| on_head(run));
    for (run, head) in
        head_runs.map(|run| (run, true)).chain(sources.iter().map(|&run| (run, false)))
    {
        for name in &run.required {
            if !required.contains(&key(run, name)) {
                required.push(key(run, name));
            }
        }
        for (name, rule) in &run.rules {
            rules.entry(key(run, name)).or_insert(rule);
        }
        if !head {
            continue;
        }
        for stage in &run.stages {
            last.insert(key(run, &stage.name), stage.status.clone());
            if !["ok", "failed", "error"].contains(&&*stage.status) {
                continue;
            }
            let other = run.head != sha || run.tree != CLEAN;
            let found = (
                stage,
                run,
                stage.via.clone().or_else(|| other.then(|| via("reused", stage, run))),
            );
            let same = |seen: &&mut Found| key(seen.1, &seen.0.name) == key(run, &stage.name);
            match results.iter_mut().find(same) {
                Some(entry) => *entry = found,
                None => results.push(found),
            }
        }
    }
    // A stage without a result on this code takes the newest result on older code that carries
    // to it, when that passed.
    for &want in &required {
        if results.iter().any(|(stage, run, _)| key(run, &stage.name) == want) {
            continue;
        }
        let paths = rules.get(&want).and_then(|rule| rule.paths.as_deref());
        let carried = sources.iter().filter(|run| run.project == want.0).find_map(|&run| {
            let stage = run.stages.iter().rev().find(|stage| {
                stage.name == want.1 && ["ok", "failed", "error"].contains(&&*stage.status)
            })?;
            let from = run.code.as_deref()?;
            code.carries(from, want.0, paths, true).then_some((stage, run))
        });
        match carried {
            Some((stage, run)) if stage.status == "ok" => {
                results.push((stage, run, Some(via("carried", stage, run))));
            }
            // Still failing as far as its paths tell: the merge names the failure and where it
            // came from. A status the head's code has here says nothing of the code (skipped,
            // not run, interrupted), as its results are above, so it does not hide the failure.
            Some((stage, run)) => {
                let head = run.head.get(..7).unwrap_or(&run.head);
                let failed = format!("{} on {head}, {}", status(stage), time(&run.time));
                last.insert(want, failed);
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
        .map(|want| (want.0, want.1, last.remove(&want).unwrap_or_else(|| "not run".to_owned())))
        .collect();
    let ran = |run: &Run| on_head(run) || sources.iter().any(|source| std::ptr::eq(*source, run));
    let unrun = diff.map_or_else(Vec::new, |diff| unrun(runs, ran, diff));
    Newest { results, missing, not_needed, unrun, required: any }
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

/// What keeps the runs on `sha` with a clean tree from being the proof `kit pr merge` takes:
/// each stage the PR's `diff` needs (all required ones when None) without an `ok` as its
/// newest result, and any other stage whose newest result is a failure or an `error`, as
/// `name status`, then each project the diff touches without such a run; empty for a pass.
/// When no such run requires a stage, why: there is none, or an older kit wrote them. The
/// stages may pass in several runs, and passes on the same code or carried to it from older
/// code count (`newest`).
pub fn lacking(
    runs: &[Run],
    sha: &str,
    code: &Code,
    diff: Option<&Diff>,
) -> Result<Vec<String>, String> {
    let newest = newest(runs, sha, code, diff);
    if !newest.required {
        if runs.iter().any(|run| run.head == sha && run.tree == CLEAN) {
            return Err(format!(
                "the kit test runs on {sha} are from a kit that did not record the stages a \
                 merge needs: run kit test again"
            ));
        }
        return Err(format!("no kit test run on {sha}'s code"));
    }
    let failed = newest.results.iter().filter(|(stage, ..)| stage.status != "ok");
    let failed = failed
        .map(|(stage, run, _)| (run.project.as_str(), stage.name.as_str(), status(stage).into()));
    let missing = newest.missing.into_iter();
    let stages = failed
        .chain(missing)
        .map(|(project, name, status)| format!("{} {status}", stage_name(project, name)));
    Ok(stages.chain(newest.unrun.into_iter().map(no_run_in)).collect())
}

/// How the Checks section and the merge warning name a stage's result.
fn status(stage: &StageRun) -> &'static str {
    match stage.status.as_str() {
        "ok" => "ok",
        "error" => "error",
        _ => "FAILED",
    }
}

/// The `## Checks` section for `sha`: the newest result of each stage that passed, failed or
/// ended in an `error` of kit in runs on it with a clean tree, the stages `--all` runs that the
/// PR's `diff` needs and that have none, with the status they last had, the projects it touches
/// that have no such run, a line naming the stages it does not need, and how many runs on it
/// had a dirty tree. A pass on the same code in another run, or carried from older code, says
/// so and names the commit it ran on.
pub fn section(runs: &[Run], sha: &str, code: &Code, diff: Option<&Diff>) -> String {
    let on_sha: Vec<&Run> = runs.iter().filter(|run| run.head == sha).collect();
    let dirty = on_sha.iter().filter(|run| run.tree != CLEAN && !code.holds(run)).count();
    let Newest { results, missing, not_needed, unrun, .. } = newest(runs, sha, code, diff);
    let mut text = String::from("## Checks\n\n");
    if on_sha.is_empty() && results.is_empty() && missing.is_empty() {
        text.push_str(&format!("No `kit test` run on {sha} on {}.\n", machine()));
    } else if results.is_empty() && missing.is_empty() && not_needed.is_empty() {
        text.push_str(&format!("No `kit test` run on {sha}'s code.\n"));
    } else if results.is_empty() && missing.is_empty() && unrun.is_empty() {
        // A `--changed` run that matched no stage, on a diff that needs none.
        text.push_str(&format!("`kit test` on {sha}'s code: the diff needs no stage.\n"));
    } else {
        text.push_str(&format!("`kit test` on {sha}'s code:\n\n"));
        for (stage, run, via) in &results {
            let (name, seconds) = (stage_name(&run.project, &stage.name), stage.seconds);
            let line = match via {
                None => format!("{} {seconds:.1}s, {}", status(stage), time(&run.time)),
                Some(via) => {
                    let head = via.head.get(..7).unwrap_or(&via.head);
                    let (kind, at) = (&via.kind, time(&via.time));
                    match stage.status.as_str() {
                        "ok" => format!("ok, {kind} from {head}, passed {at}"),
                        _ => format!("{} {seconds:.1}s on {head}, {at}", status(stage)),
                    }
                }
            };
            text.push_str(&format!("- {name} {line} on {}\n", run.machine));
        }
        for (project, name, status) in missing {
            text.push_str(&format!("- {} {status}\n", stage_name(project, name)));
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
    match (stamp.get(..4), stamp.get(4..6), stamp.get(6..8), stamp.get(9..11), stamp.get(11..13)) {
        (Some(y), Some(m), Some(d), Some(h), Some(min)) => format!("{y}-{m}-{d} {h}:{min} UTC"),
        _ => stamp.to_owned(),
    }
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
    let section = section.replace("\r\n", "\n").replace('\n', eol);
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
        // A later error in kit leaves the stage unproven.
        assert!(!passed(&[run(A, CLEAN, &ok), run(A, CLEAN, &[("test", "error")])], A));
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
