//! `kit test`: runs the test stages from `kit.toml`, picked by the files a change touches, each
//! in its own process group under the machine's test slots, with a log per stage.

mod plan;
mod remote;

use std::collections::BTreeMap;
use std::ffi::{CString, OsString};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use globset::{Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::capture::{self, Found};
use crate::journal::local_time;
use crate::output::{bug, print_json, usage, usage_project};
use crate::process::End;
use crate::project::{OutBase, Project, default_out, out_base, root_hash, stamp, state_dir, words};
use crate::shell::word;
use crate::task::TaskConfig;
use crate::{checks, process, slot};

#[derive(Default, clap::Args)]
#[command(group = clap::ArgGroup::new("pick")
    .args(["changed", "all", "rerun_failed", "stage", "unaffected", "list"]))]
// One of the picks, or `--profile` alone, which means `--all --profile`.
#[command(group = clap::ArgGroup::new("select").required(true).multiple(true)
    .args(["changed", "all", "rerun_failed", "profile", "plan", "stage", "unaffected", "list"]))]
pub struct Args {
    /// Run nothing and write nothing: list the `[test.NAME]` stages configured in kit.toml.
    #[arg(long, conflicts_with_all = ["plan", "force", "keep_going", "jobs", "out", "timeout", "detach", "on", "base"])]
    list: bool,
    /// Run no stage, only the stages' `plan` commands: print the files changed and, per stage,
    /// what a run would do, its usual duration and its state on this code. Alone it means
    /// --changed.
    #[arg(long)]
    plan: bool,
    /// Run the stages whose paths match the files changed since the merge base with origin's
    /// default branch, uncommitted and untracked files included; with --on, only the committed
    /// changes, as the host gets HEAD's commit.
    #[arg(long)]
    changed: bool,
    /// Run every stage.
    #[arg(long)]
    all: bool,
    /// Run the stages that failed in this worktree's last run.
    #[arg(long)]
    rerun_failed: bool,
    /// Only the stages of this profile; alone, every stage of it.
    #[arg(long, conflicts_with_all = ["stage", "unaffected"])]
    profile: Option<String>,
    /// Run this stage, manual or not, with the stages it needs; repeat for more.
    #[arg(long = "stage", value_name = "NAME")]
    stage: Vec<String>,
    /// Run the named stages on this target only, through their `targets` command: a test file,
    /// a test's id; repeat for more.
    #[arg(long = "target", value_name = "T", requires = "stage")]
    target: Vec<String>,
    /// Once the targets pass, the stage counts as checked on this code for `kit pr merge`, for
    /// this reason.
    #[arg(long, value_name = "REASON", requires = "target")]
    enough: Option<String>,
    /// Run nothing, and record that this stage needs no run on this code, which `kit pr merge`
    /// takes as checked; repeat for more.
    #[arg(long, value_name = "NAME", requires = "reason",
        conflicts_with_all = ["plan", "force", "keep_going", "jobs", "out", "timeout", "on", "base"])]
    unaffected: Vec<String>,
    /// Why the stages of `--unaffected` need no run.
    #[arg(long, value_name = "REASON", requires = "unaffected")]
    reason: Option<String>,
    /// Compare with REF instead of origin's default branch.
    #[arg(long, value_name = "REF")]
    base: Option<String>,
    /// Run the remaining stages after a failure.
    #[arg(long)]
    keep_going: bool,
    /// Run the stages even where they passed on this code, or a pass carries to it.
    #[arg(long)]
    force: bool,
    /// Run up to N stages at once, each under its slots and after the stages it needs
    /// [default: 1; with --plan, up to 4 plan commands at once].
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    jobs: Option<u64>,
    /// The directory for the runs' logs [default: test/ in kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Seconds a stage may wait for its slots, and then seconds it may run, also over a stage's
    /// own `timeout` [default: 600].
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
    /// Run in the background and print the run's id, log and usual duration at once;
    /// `kit wait --run` waits for it.
    #[arg(long, conflicts_with_all = ["plan", "unaffected"])]
    detach: bool,
    /// Run the stages on this host (an ~/.ssh/config alias or USER@HOST), in a temporary
    /// shallow git repository at HEAD with its base, removed after the run.
    #[arg(long, value_name = "ALIAS")]
    on: Option<String>,
}

/// What a stage runs without `--timeout` and its own `timeout`.
const TIMEOUT: u64 = 600;

/// Seconds past which a run outlasts an agent's wait, which stays under 4 minutes.
const LONG_WAIT: f64 = 240.0;

/// How long stages of these usual durations take when `jobs` run at once: the longest first,
/// each into the lane that frees first. It ignores needs and locks, which only add to it.
fn lanes(mut seconds: Vec<f64>, jobs: u64) -> f64 {
    seconds.sort_by(|a, b| b.total_cmp(a));
    // More lanes than stages stay empty, and a huge `--jobs` must not size the vector.
    let mut lanes = vec![0.0_f64; jobs.clamp(1, seconds.len().max(1) as u64) as usize];
    for secs in seconds {
        let first = lanes.iter_mut().min_by(|a, b| a.total_cmp(b)).expect("one lane at least");
        *first += secs;
    }
    lanes.into_iter().fold(0.0, f64::max)
}

impl Args {
    /// How the run picks its stages: `--profile` alone runs every stage of the profile.
    fn pick(&self) -> &'static str {
        match (self.changed, self.rerun_failed) {
            (true, _) => "changed",
            (_, true) => "rerun-failed",
            _ if !self.unaffected.is_empty() => "unaffected",
            _ if !self.stage.is_empty() => "stage",
            _ => "all",
        }
    }

    /// An explicit `--timeout` wins over the stage's `timeout`.
    fn timeout(&self, stage: &Stage) -> u64 {
        self.timeout.or(stage.timeout).unwrap_or(TIMEOUT)
    }
}

/// `[test.NAME]` in kit.toml: the stages in the order of the file.
#[derive(Debug, Default)]
pub struct TestConfig {
    stages: Vec<Stage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    #[serde(skip)]
    name: String,
    /// A shell command line, run with `sh -c` at the project root.
    command: String,
    /// Without `paths` any change picks the stage; `paths = []` leaves it to `--all`.
    #[serde(default)]
    paths: Globs,
    #[serde(default)]
    profiles: Vec<String>,
    /// How many of the machine's test slots the stage takes.
    #[serde(default = "one")]
    weight: usize,
    /// Seconds the stage may wait for its slots and then run, unless `--timeout` is given.
    timeout: Option<u64>,
    /// Added to the stage's environment; `{port}` in a value is the stage's port.
    #[serde(default)]
    env: BTreeMap<String, String>,
    home: Option<Home>,
    lock: Option<Lock>,
    reuse: Option<Reuse>,
    /// Stages that run first in the same run and must pass.
    #[serde(default)]
    needs: Vec<String>,
    /// Left out unless a `--profile` lists it or a picked stage needs it.
    #[serde(default)]
    manual: bool,
    /// How the stage runs part of itself: a command with one `{targets}`, which takes the
    /// targets as a list, or `{targets FLAG}` for a runner that takes a flag before each.
    targets: Option<String>,
    /// A command that says what the stage would run without writing anything, as a runner's
    /// own dry run, which `kit test --plan` runs locally and shows the first lines of.
    plan: Option<String>,
    /// The targets this run gives the stage, through `targets`, sorted and each once, as the
    /// run, the record and the reuse all take them; empty for a full run.
    #[serde(skip)]
    picked: Vec<String>,
}

/// `home = "temp"`: HOME is a new directory, removed after the stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Home {
    Temp,
}

/// `lock = "project"`: one such stage at a time across the repository's worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Lock {
    Project,
}

/// `reuse = "worktree"`: passes and parallel-run waits stay in the worktree that ran the stage,
/// for stages whose result is state inside the worktree such as dependency installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Reuse {
    Worktree,
}

impl Stage {
    /// Which worktrees' runs stand for this stage (`Any` by default, this worktree alone for
    /// `reuse = "worktree"`).
    fn scope<'a>(&self, worktree: Option<&'a str>) -> checks::Scope<'a> {
        match self.reuse {
            None => checks::Scope::Any,
            Some(Reuse::Worktree) => checks::Scope::Worktree(worktree),
        }
    }

    /// A hash of what the stage runs: its command, paths, env, HOME, lock, needs and targets
    /// command; its weight, timeout, profiles, reuse and plan change when or where it runs,
    /// for how long or what kit shows, not what. Without `targets` the hash is the one kit gave
    /// before the key.
    fn def(&self) -> String {
        let paths = self.paths.0.as_ref().map(|(patterns, _)| patterns);
        let (home, lock) = (format!("{:?}", self.home), format!("{:?}", self.lock));
        let mut what = serde_json::json!([self.command, paths, self.env, home, lock, self.needs]);
        if let (Some(targets), Some(what)) = (&self.targets, what.as_array_mut()) {
            what.push(targets.as_str().into());
        }
        format!("{:016x}", crate::dev::fnv1a(what.to_string().as_bytes()))
    }

    /// The command this run runs: the stage's, or with targets its `targets` command with them
    /// in place of `{targets}`, each a shell word, or each after FLAG for `{targets FLAG}`.
    fn command(&self) -> String {
        self.command_with(str::to_owned)
    }

    /// `command` with `fill` applied to the stage's own text only: the targets go in after it,
    /// as given, so a `{port}` in a target stays as it is.
    fn command_with(&self, fill: impl Fn(&str) -> String) -> String {
        let Some((before, after, flag)) = self.around() else {
            return fill(&self.command);
        };
        let words: Vec<String> = self
            .picked
            .iter()
            .map(|target| match flag {
                Some(flag) => format!("{flag} {}", word(target)),
                None => word(target),
            })
            .collect();
        format!("{}{}{}", fill(before), words.join(" "), fill(after))
    }

    /// Whether the stage takes a port: `{port}` in the stage's text of the command it runs,
    /// its targets left out, or in an env value.
    fn uses_port(&self) -> bool {
        let own = match self.around() {
            Some((before, after, _)) => before.contains(PORT) || after.contains(PORT),
            None => self.command.contains(PORT),
        };
        own || self.env.values().any(|value| value.contains(PORT))
    }

    /// When this run puts targets in the `targets` command: its text before and after them,
    /// and the FLAG of `{targets FLAG}`.
    fn around(&self) -> Option<(&str, &str, Option<&str>)> {
        let targets = self.targets.as_deref().filter(|_| !self.picked.is_empty())?;
        let (at, flag) = targets_slot(targets)?;
        Some((&targets[..at.start], &targets[at.end..], flag))
    }

    /// A reason the stage's own settings are wrong.
    fn check(&self) -> Option<String> {
        if self.weight == 0 {
            return Some("weight is 0".to_owned());
        }
        if self.timeout == Some(0) {
            return Some("timeout is 0".to_owned());
        }
        if let Some((key, _)) = self.env.iter().find(|(key, value)| {
            key.is_empty() || key.contains(['=', '\0']) || value.contains('\0')
        }) {
            return Some(format!("env {key:?}: a name without = or NUL, a value without NUL"));
        }
        if self.home.is_some() && self.env.contains_key("HOME") {
            return Some("home = \"temp\" and env HOME both set HOME".to_owned());
        }
        if let Some(targets) = &self.targets
            && targets_slot(targets).is_none()
        {
            let form = "{targets} or {targets FLAG}";
            return Some(format!("targets {targets:?}: put {form} in it once"));
        }
        None
    }
}

const PORT: &str = "{port}";

/// Targets as kit shows them: shell words, space-separated.
pub(crate) fn shown(targets: &[String]) -> String {
    targets.iter().map(|target| word(target)).collect::<Vec<_>>().join(" ")
}

const TARGETS: &str = "{targets";

/// Where the one `{targets}` or `{targets FLAG}` sits in a `targets` command: its byte range
/// and FLAG. None when there is none, more than one, or a `{targets…}` of another form.
fn targets_slot(command: &str) -> Option<(std::ops::Range<usize>, Option<&str>)> {
    let mut slot = None;
    for (at, _) in command.match_indices(TARGETS) {
        let rest = &command[at + TARGETS.len()..];
        let close = rest.find('}')?;
        let inner = &rest[..close];
        let flag = match inner.strip_prefix(' ') {
            _ if inner.is_empty() => None,
            Some(flag) if !flag.trim().is_empty() && !flag.contains('{') => Some(flag.trim()),
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        slot = Some((at..at + TARGETS.len() + close + 1, flag));
    }
    slot
}

/// The stages in the order they run: the order of the file, with a stage moved after the
/// stages it needs. An unknown need or a cycle is an error.
fn order(mut left: Vec<Stage>) -> Result<Vec<Stage>, String> {
    for stage in &left {
        if let Some(need) = stage.needs.iter().find(|&need| !left.iter().any(|s| s.name == *need)) {
            return Err(format!("stage {}: needs {need}, which is not a stage", stage.name));
        }
    }
    let mut ordered: Vec<Stage> = Vec::new();
    while !left.is_empty() {
        let ready = left.iter().position(|stage| {
            stage.needs.iter().all(|need| ordered.iter().any(|done| done.name == *need))
        });
        let Some(index) = ready else {
            let names: Vec<&str> = left.iter().map(|stage| stage.name.as_str()).collect();
            return Err(format!("stages {}: their needs form a cycle", names.join(", ")));
        };
        ordered.push(left.remove(index));
    }
    Ok(ordered)
}

fn one() -> usize {
    1
}

impl<'de> Deserialize<'de> for TestConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<TestConfig, D::Error> {
        struct Stages;
        impl<'de> Visitor<'de> for Stages {
            type Value = TestConfig;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a table of stages")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TestConfig, A::Error> {
                let mut stages = Vec::new();
                while let Some((name, stage)) = map.next_entry::<String, Stage>()? {
                    // The name is also the log's file name.
                    if name.is_empty()
                        || !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
                    {
                        let reason = "use ASCII letters, digits, - and _";
                        return Err(de::Error::custom(format!("stage {name:?}: {reason}")));
                    }
                    // The Mac's filesystem ignores case, so the logs of `Unit` and `unit` would
                    // be one file.
                    if let Some(other) =
                        stages.iter().find(|other: &&Stage| other.name.eq_ignore_ascii_case(&name))
                    {
                        let other = &other.name;
                        let reason = "names that differ only in case share a log file";
                        return Err(de::Error::custom(format!(
                            "stages {other} and {name}: {reason}"
                        )));
                    }
                    if let Some(reason) = stage.check() {
                        return Err(de::Error::custom(format!("stage {name}: {reason}")));
                    }
                    stages.push(Stage { name, ..stage });
                }
                let stages = order(stages).map_err(de::Error::custom)?;
                Ok(TestConfig { stages })
            }
        }
        deserializer.deserialize_map(Stages)
    }
}

/// A stage's path globs, relative to the project root, with the patterns they came from; None
/// when the stage sets none.
#[derive(Debug, Default, Clone)]
struct Globs(Option<(Vec<String>, GlobSet)>);

impl<'de> Deserialize<'de> for Globs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Globs, D::Error> {
        let patterns = Vec::<String>::deserialize(deserializer)?;
        let set = glob_set(&patterns).map_err(de::Error::custom)?;
        Ok(Globs(Some((patterns, set))))
    }
}

/// The set `--changed` matches files against: `*` stays within a directory and `**` crosses
/// them. Unlike .gitignore, a pattern without a slash is matched from the root: `*.md` takes
/// only top-level files. `kit pr merge` builds the same set from a run's record.
pub fn glob_set(patterns: &[String]) -> Result<GlobSet, globset::Error> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(glob(pattern)?);
    }
    set.build()
}

/// A glob of kit.toml, as every setting reads one: `*` within a directory, and an empty
/// alternate kept, so `vite{,.studio}.config.ts` takes `vite.config.ts` as a shell does.
pub fn glob(pattern: &str) -> Result<Glob, globset::Error> {
    GlobBuilder::new(pattern).literal_separator(true).empty_alternates(true).build()
}

/// Whether a change to `files`, relative to the project's folder, picks a stage with the globs
/// `paths` (None without them), for `--changed` and for `kit pr merge`: any file without paths,
/// a file the globs match, or the project's kit.toml, whose change may be the stage's command.
/// `paths = []` leaves the stage to `--all`.
pub fn touches(paths: Option<&GlobSet>, files: &[String]) -> bool {
    match paths {
        Some(set) if set.is_empty() => false,
        Some(set) => files.iter().any(|file| file == "kit.toml" || set.is_match(file)),
        None => !files.is_empty(),
    }
}

/// The items of `all` that `picked` takes, with what they need (`needs(item, other)`: whether
/// item needs other) and what that needs in turn, in the order of `all`. `--changed` and
/// `kit pr merge` add the needs of the stages they pick through it.
pub fn with_needs_by<T>(
    all: &[T],
    picked: impl Fn(&T) -> bool,
    needs: impl Fn(&T, &T) -> bool,
) -> Vec<&T> {
    let mut keep: Vec<bool> = all.iter().map(picked).collect();
    let mut todo: Vec<usize> = (0..all.len()).filter(|&at| keep[at]).collect();
    while let Some(at) = todo.pop() {
        for (other, item) in all.iter().enumerate() {
            if !keep[other] && needs(&all[at], item) {
                keep[other] = true;
                todo.push(other);
            }
        }
    }
    all.iter().zip(keep).filter_map(|(item, kept)| kept.then_some(item)).collect()
}

#[derive(Serialize)]
struct Report {
    run: Option<PathBuf>,
    stages: Vec<StageResult>,
}

#[derive(Serialize, Default)]
struct StageResult {
    name: String,
    /// ok, failed or skipped: not run after a failure without `--keep-going`.
    status: &'static str,
    seconds: f64,
    log: Option<PathBuf>,
    note: Option<String>,
    /// The status the record of runs gets instead, for a result that says nothing about the
    /// code: `interrupted` for a stage a signal cut short, `error` for one an error in kit cut
    /// short, `not run` for one whose slots stayed busy.
    #[serde(skip)]
    recorded: Option<&'static str>,
    /// A failed stage's first error lines in its log, how many more kit counted and where it
    /// stopped checking.
    #[serde(flatten)]
    errors: Found,
    /// The pass a `reused` or `carried` stage stands on.
    #[serde(skip)]
    via: Option<checks::Via>,
    /// The stage ran out of its timeout.
    #[serde(skip)]
    timed_out: bool,
    /// The targets it ran on, through its `targets` command; empty for a full run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    targets: Vec<String>,
}

/// Whether a stage's status counts as a pass: it ran and passed, or a pass on this code or
/// carried to it stands for it.
fn passed(status: &str) -> bool {
    matches!(status, "ok" | "reused" | "carried")
}

/// What `--rerun-failed` reads: a worktree's last run and the stages that failed or were
/// skipped in its runs and have not passed since, with the targets of those whose newest
/// failure was a run on targets, which it reruns on them.
#[derive(Serialize, Deserialize)]
struct LastRun {
    root: PathBuf,
    run: PathBuf,
    failed: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    targets: BTreeMap<String, Vec<String>>,
}

/// Records the stages this run failed or skipped, and keeps the earlier record of the stages
/// it did not run. A lock makes parallel runs in one worktree add up, and a rename keeps a
/// reader from seeing half a file.
fn record(
    state: &Path,
    root: &Path,
    run: &Path,
    all: &[Stage],
    results: &[StageResult],
) -> io::Result<()> {
    fs::create_dir_all(state.parent().unwrap_or(state))?;
    let lock = File::options().create(true).append(true).open(state.with_extension("lock"))?;
    lock.lock()?;
    let (earlier, mut earlier_targets) = fs::read_to_string(state)
        .ok()
        .and_then(|text| serde_json::from_str::<LastRun>(&text).ok())
        .filter(|last| last.root == root)
        .map_or_else(Default::default, |last| (last.failed, last.targets));
    let mut targets = BTreeMap::new();
    let mut failed = Vec::new();
    for name in all.iter().map(|stage| &stage.name) {
        let kept = earlier_targets.remove(name);
        let (listed, on) = match results.iter().find(|result| result.name == *name) {
            // A pass on targets says nothing of the rest of the stage; once it covers the
            // targets that failed, a rerun runs the whole stage.
            Some(result) if passed(result.status) && !result.targets.is_empty() => {
                let covered = |on: &Vec<String>| on.iter().all(|t| result.targets.contains(t));
                (earlier.contains(name), kept.filter(|on| !covered(on)))
            }
            Some(result) if passed(result.status) => (false, None),
            Some(result) => (true, Some(result.targets.clone()).filter(|on| !on.is_empty())),
            None => (earlier.contains(name), kept),
        };
        if listed {
            failed.push(name.clone());
            if let Some(on) = on {
                targets.insert(name.clone(), on);
            }
        }
    }
    let last = LastRun { root: root.to_owned(), run: run.to_owned(), failed, targets };
    let temp = state.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_string(&last)?)?;
    fs::rename(&temp, state)
}

/// A call of `kit test` clap refused in a form agents type: with no choice of stages at all,
/// the usage error that names the choices; with stage names and test files as plain words,
/// which clap found `unknown` (`kit test backend tests/a.py`), the words after `test` with
/// each plain word after --stage, or after --target when it looks like a path or test id,
/// which the caller suggests once it parses. `tail` is the words after `test`, `command` the
/// subcommand that tells a flag's value from a plain word; None for other mistakes, so clap's
/// error stands.
pub fn mistake(
    command: &clap::Command,
    tail: &[String],
    unknown: bool,
) -> Option<Result<Vec<String>>> {
    const SELECT: [&str; 8] = [
        "--changed",
        "--all",
        "--rerun-failed",
        "--profile",
        "--plan",
        "--stage",
        "--unaffected",
        "--list",
    ];
    if !unknown {
        let chosen = tail.iter().any(|arg| SELECT.contains(&arg.split('=').next().unwrap_or(arg)));
        return (!chosen).then(|| {
            Err(usage(
                "kit test needs the stages to run: `kit test --changed` for those the change \
                 touches (`kit test --plan` shows them, `kit test --list` lists stages), \
                 `kit test --all` or `kit test --stage NAME`",
            ))
        });
    }
    let plain = crate::plain_words(command, tail);
    let mut fixed = Vec::new();
    for (at, arg) in tail.iter().enumerate() {
        if plain.contains(&at) {
            let target = arg.contains(['/', '.', ':']);
            fixed.push(if target { "--target" } else { "--stage" }.to_owned());
        }
        fixed.push(arg.clone());
    }
    Some(Ok(fixed))
}

/// The kit command of `args`, the words after `kit`, without the `--stage` of each stage
/// `keep` refuses and, when `targets` is false, without `--target` and `--enough`, which
/// needs it.
fn call_without(
    args: impl Iterator<Item = OsString>,
    keep: impl Fn(&str) -> bool,
    targets: bool,
) -> String {
    let mut words = vec!["kit".to_owned()];
    let mut args = args.map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (arg.as_str(), None),
        };
        let dropped = match flag {
            "--target" | "--enough" if !targets => true,
            "--stage" => {
                let value = value.or_else(|| args.next()).unwrap_or_default();
                if keep(&value) {
                    words.extend(["--stage".to_owned(), crate::shell::word(&value)]);
                }
                continue;
            }
            _ => false,
        };
        match (dropped, value.is_none()) {
            (true, true) => {
                args.next();
            }
            (true, false) => {}
            (false, _) => words.push(crate::shell::word(&arg)),
        }
    }
    words.join(" ")
}

/// The suggested command(s) when `--target` names stages lacking a `targets` command:
/// `whole` are the root stages lacking `targets`, and `targeted` are the root stages that keep
/// `--target`. Stages needed by another named stage are omitted from both so they are pulled in
/// once via `needs` and never run twice.
fn split_suggestion(
    args: impl IntoIterator<Item = OsString>,
    whole: &[&str],
    targeted: &[&str],
) -> String {
    let args: Vec<OsString> = args.into_iter().collect();
    let whole_call = call_without(args.iter().cloned(), |name| whole.contains(&name), false);
    match !targeted.is_empty() {
        true => format!(
            "keep the targets for the other stages and run these whole:\n  {}\n  {whole_call}",
            call_without(args.iter().cloned(), |name| targeted.contains(&name), true)
        ),
        false if whole.len() > 1 => format!("run the whole stages: {whole_call}"),
        false => format!("run the whole stage: {whole_call}"),
    }
}

#[derive(Serialize)]
struct StageList {
    stages: Vec<StageInfo>,
}

#[derive(Serialize)]
struct StageInfo {
    name: String,
    command: String,
    paths: Option<Vec<String>>,
    profiles: Vec<String>,
    needs: Vec<String>,
    manual: bool,
    targets: Option<String>,
    plan: Option<String>,
    weight: usize,
    timeout: Option<u64>,
    home: Option<Home>,
    lock: Option<Lock>,
    reuse: Option<Reuse>,
}

impl StageInfo {
    fn from_stage(stage: &Stage) -> StageInfo {
        StageInfo {
            name: stage.name.clone(),
            command: stage.command.clone(),
            paths: stage.paths.0.as_ref().map(|(patterns, _)| patterns.clone()),
            profiles: stage.profiles.clone(),
            needs: stage.needs.clone(),
            manual: stage.manual,
            targets: stage.targets.clone(),
            plan: stage.plan.clone(),
            weight: stage.weight,
            timeout: stage.timeout,
            home: stage.home,
            lock: stage.lock,
            reuse: stage.reuse,
        }
    }
}

/// One line of `kit test --list` for `stage`.
fn list_line(stage: &Stage) -> String {
    let mut parts = vec![format!("{}: {}", stage.name, stage.command)];
    if stage.manual {
        parts.push("manual".to_owned());
    }
    if !stage.profiles.is_empty() {
        parts.push(format!("profiles: {}", stage.profiles.join(", ")));
    }
    if !stage.needs.is_empty() {
        parts.push(format!("needs: {}", stage.needs.join(", ")));
    }
    if let Some((patterns, _)) = &stage.paths.0 {
        let shown = if patterns.is_empty() { "[]".to_owned() } else { patterns.join(", ") };
        parts.push(format!("paths: {shown}"));
    }
    if let Some(targets) = &stage.targets {
        parts.push(format!("targets: {targets}"));
    }
    if stage.reuse.is_some() {
        parts.push("reuse: worktree".to_owned());
    }
    if stage.lock.is_some() {
        parts.push("lock: project".to_owned());
    }
    if stage.home.is_some() {
        parts.push("home: temp".to_owned());
    }
    if stage.weight > 1 {
        parts.push(format!("weight: {}", stage.weight));
    }
    if let Some(timeout) = stage.timeout {
        parts.push(format!("timeout: {timeout}s"));
    }
    parts.join("; ")
}

/// `kit test --list`: read-only listing of the configured stages, optionally filtered by
/// `--profile`; runs nothing and writes nothing.
fn list(ctx: &Ctx, all: &[Stage], profile: Option<&str>) -> Result<()> {
    let stages: Vec<&Stage> = match profile {
        Some(profile) => {
            let picked: Vec<&Stage> =
                all.iter().filter(|stage| stage.profiles.iter().any(|p| p == profile)).collect();
            if picked.is_empty() {
                return Err(usage(format!("no stage has the profile {profile}")));
            }
            picked
        }
        None => all.iter().collect(),
    };
    if ctx.json {
        let stages = stages.into_iter().map(StageInfo::from_stage).collect();
        return print_json(&StageList { stages });
    }
    for stage in stages {
        println!("{}", list_line(stage));
    }
    Ok(())
}

/// The hash of the worktree's canonical root, so runs of a `reuse = "worktree"` stage stay
/// inside the worktree that ran them.
fn worktree_hash(root: &Path) -> String {
    let real = fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    root_hash(&real)
}

pub fn run(ctx: &Ctx, mut args: Args) -> Result<()> {
    let project = ctx.project.as_ref().ok_or_else(|| {
        usage_project("kit test needs a project: a git checkout or a directory with kit.toml")
    })?;
    // The targets in one order, each once, for the run, its keys, the record and the plan:
    // their order and repeats mean nothing to kit.
    args.target.sort();
    args.target.dedup();
    // `--plan` alone plans a `--changed` run.
    args.changed |= args.plan
        && !args.all
        && !args.rerun_failed
        && args.profile.is_none()
        && args.stage.is_empty();
    if args.base.is_some() && !args.changed {
        return Err(usage("--base goes with --changed"));
    }
    if args.changed && !project.git {
        return Err(usage("--changed needs a git checkout"));
    }
    let host = args.on.as_deref().map(|alias| remote::host(alias, project.git)).transpose()?;
    let root = &project.root;
    let task = &project.config.task;
    let all = &project.config.test.stages;
    if all.is_empty() {
        let kit_toml = root.join("kit.toml");
        return Err(usage(format!("{}: no [test.NAME] stages", kit_toml.display())));
    }
    if args.list {
        return list(ctx, all, args.profile.as_deref());
    }
    // A manual stage runs only through a profile that lists it.
    let mut stages: Vec<&Stage> = match &args.profile {
        Some(profile) => all.iter().filter(|stage| stage.profiles.contains(profile)).collect(),
        None => all.iter().filter(|stage| !stage.manual).collect(),
    };
    if let Some(profile) = &args.profile
        && stages.is_empty()
    {
        return Err(usage(format!("no stage has the profile {profile}")));
    }
    // The stages --stage names, manual ones too, each with the targets of --target.
    for name in args.stage.iter().chain(&args.unaffected) {
        if !all.iter().any(|stage| stage.name == *name) {
            let names: Vec<&str> = all.iter().map(|stage| stage.name.as_str()).collect();
            return Err(usage(format!("no stage {name}; the stages: {}", names.join(", "))));
        }
    }
    let listed = all.iter().filter(|stage| args.stage.contains(&stage.name));
    let mut named: Vec<Stage> =
        listed.map(|stage| Stage { picked: args.target.clone(), ..stage.clone() }).collect();
    let blank = |text: &String| text.trim().is_empty();
    for (flag, text) in [("--enough", &args.enough), ("--reason", &args.reason)] {
        if text.as_ref().is_some_and(blank) {
            return Err(usage(format!("{flag} needs a reason")));
        }
    }
    if args.target.iter().any(blank) {
        return Err(usage("--target needs a target"));
    }
    if !args.unaffected.is_empty() {
        return unaffected(ctx, project, &args, all);
    }
    if !args.stage.is_empty() {
        stages = all.iter().filter(|stage| args.stage.contains(&stage.name)).collect();
    }
    let too_long = |secs| Instant::now().checked_add(Duration::from_secs(secs)).is_none();
    if let Some(secs) = args.timeout.filter(|&secs| too_long(secs)) {
        return Err(usage(format!("--timeout {secs}: too long")));
    }
    if let Some(stage) = all.iter().find(|stage| too_long(args.timeout(stage))) {
        return Err(usage(format!("stage {}: timeout too long", stage.name)));
    }
    let keep = keep()?;
    let hash = root_hash(root);
    let state = state_dir()?.join("test").join(format!("{hash}.json"));
    // Before the stage selection, so a run that has nothing to do also cleans up.
    let pids = format!("test-{hash}-");
    if !args.plan {
        process::stop_orphans(&pids)?;
    }
    let nothing = |message: String| {
        if ctx.json {
            print_json(&Report { run: None, stages: Vec::new() })
        } else {
            println!("{message}");
            Ok(())
        }
    };
    // Only manual stages and no profile: a summary of 0 ok would read as a pass.
    if stages.is_empty() {
        return nothing("every stage is manual: pick them with --profile".to_owned());
    }
    // The commit, tree and code the stages start on, for the repository's record of runs. On
    // another host the stages run on HEAD's tree exactly, so the record says clean and the
    // local changes need no hashing; kit uploads the commit it reads here, so its code, the
    // passes it reuses and the record all name the commit the stages run on.
    let mut before = None;
    // The commit `--on` uploads, which `--changed` and the plan diff too.
    let mut uploads = None;
    if project.git && host.is_none() {
        before = checks::state(project.repo_root(), true).ok();
    } else if project.git {
        let head = remote::head(root)?;
        let tree = git(root, &["rev-parse", &format!("{}^{{tree}}", head.sha)]);
        let code = tree.ok().map(|tree| tree.trim().to_owned());
        before = Some(checks::State::clean(head.sha.clone(), code));
        let status = git(root, &["status", "--porcelain", "--untracked-files=normal"]);
        // Said first, as they pick no stage either: a plan or an empty diff hides them too.
        if status.is_ok_and(|status| !status.trim().is_empty()) {
            let alias = args.on.as_deref().unwrap_or_default();
            let stay = "uncommitted changes stay here: commit them to test them on";
            let _ = writeln!(io::stderr(), "kit: warning: {stay} {alias}");
        }
        uploads = Some(head);
    }
    let commit = uploads.as_ref().map(|head| head.sha.as_str());
    // `--changed`'s base and the commit it diffs against.
    let mut diffed = None;
    // What the plan shows of the change: with --changed the files it picks by, else those
    // since origin's default branch where git tells them.
    let mut changes = None;
    if args.changed {
        let (base, merge_base, files) = changed(root, task, args.base.as_deref(), commit)?;
        diffed = Some(remote::Base { name: base.clone(), merge_base: merge_base.clone() });
        stages.retain(|stage| touches(stage.paths.0.as_ref().map(|(_, set)| set), &files));
        if args.plan {
            changes = Some((base, merge_base, files));
        } else if files.is_empty() {
            return nothing(format!("no changes against {base}"));
        } else if stages.is_empty() {
            // Recorded with no stages, so `kit pr merge` sees that the diff needs none; with
            // --on as the host would have run them, on HEAD's tree exactly.
            if let Some(before) = before {
                let folder = project.dir.to_string_lossy();
                let (root, on) = (project.repo_root(), args.on.as_deref());
                remember(root, &folder, on, before, &args, all, &[], &[]);
            }
            return nothing(format!("no stage matches the {} files changed", files.len()));
        }
    } else if args.rerun_failed {
        let text = fs::read_to_string(&state)
            .map_err(|_| usage("no earlier run of kit test in this worktree"))?;
        let last: LastRun =
            serde_json::from_str(&text).with_context(|| format!("reading {}", state.display()))?;
        // A file from another worktree, should two roots ever share a hash.
        if last.root != *root {
            return Err(usage("no earlier run of kit test in this worktree"));
        }
        stages.retain(|stage| last.failed.contains(&stage.name));
        if stages.is_empty() && !args.plan {
            return nothing(format!("nothing to rerun after {}", last.run.display()));
        }
        // A stage whose newest failure was on targets reruns on them, while its `targets`
        // command still takes them.
        for &stage in &stages {
            let takes = stage.targets.as_deref().and_then(targets_slot).is_some();
            if let Some(on) = last.targets.get(&stage.name).filter(|_| takes) {
                named.push(Stage { picked: on.clone(), ..stage.clone() });
            }
        }
    }
    // What every stage gets before its own `env`: how the run picked it, its profile and the
    // commit `--changed` diffed against. None removes a value kit's own caller set.
    let vars: Vec<(&str, Option<OsString>)> = vec![
        ("KIT_TEST_MODE", Some(args.pick().into())),
        ("KIT_TEST_PROFILE", args.profile.clone().map(Into::into)),
        ("KIT_TEST_BASE", diffed.as_ref().map(|base| (&base.merge_base).into())),
    ];
    if args.plan && changes.is_none() && project.git {
        changes = changed(root, task, None, commit).ok();
    }
    let chosen = stages.clone();
    // The stages --stage or --rerun-failed name run on their targets, except a stage another
    // chosen stage needs: it makes what that one uses, so it runs fully, as every stage pulled
    // in by needs does, and the targets of --target need no `targets` command in it.
    let mut run_stages: Vec<&Stage> = Vec::new();
    let mut whole: Vec<&str> = Vec::new();
    let mut targeted: Vec<&str> = Vec::new();
    for stage in with_needs(all, &chosen) {
        let on = named.iter().find(|named| named.name == stage.name && !named.picked.is_empty());
        match on.filter(|_| !needed_by_another(all, &chosen, stage)) {
            Some(named) if named.targets.is_none() => whole.push(&stage.name),
            Some(named) => {
                targeted.push(&stage.name);
                run_stages.push(named);
            }
            None => run_stages.push(stage),
        }
    }
    if !whole.is_empty() {
        // The stages with a `targets` command keep the targets; the others run whole apart.
        // Stages needed by another named stage are pulled in by its `needs`, so neither call
        // names them and a stage needed by a whole one does not run twice.
        let what = "no `targets` command in kit.toml to put --target in";
        let fix = split_suggestion(std::env::args_os().skip(1), &whole, &targeted);
        return Err(usage(format!("stage {}: {what}; {fix}", whole.join(", "))));
    }
    let stages = run_stages;
    // The plan names each stage the host refuses instead.
    if let Some(host) = host.as_ref().filter(|_| !args.plan) {
        host.check(&stages)?;
    }
    // The project lock's key: the git directory all worktrees share, or the root without git.
    let lock_key = match stages.iter().any(|stage| stage.lock.is_some()) {
        true if project.git => Some(checks::repository_hash(root)?),
        true => Some(hash.clone()),
        false => None,
    };
    let machine = args.on.clone().unwrap_or_else(checks::machine);
    let folder = project.dir.to_string_lossy().into_owned();
    let code = before.as_ref().and_then(|state| state.code.clone());
    let repo = project.repo_root();
    let worktree = host.is_none().then(|| worktree_hash(repo));
    let runs = match project.git {
        true => checks::load(repo).unwrap_or_else(|error| {
            let lost = match args.plan {
                true => "the plan shows no earlier results, usual durations or branch history",
                false => "no earlier pass is reused, and no usual durations or branch history show",
            };
            let _ = writeln!(io::stderr(), "kit: warning: {error:#}; {lost}");
            Vec::new()
        }),
        false => Vec::new(),
    };
    let code_of = code.as_deref().map(|tree| checks::Code::of(repo, tree));
    // The passes that stand for stages on this code, unless --force.
    let mut earlier: Vec<Option<StageResult>> = stages.iter().map(|_| None).collect();
    if let Some(code) = code_of.as_ref().filter(|_| !args.force) {
        for (index, stage) in stages.iter().enumerate() {
            // A stage after a need that runs runs too (`tie_to_needs`): no pass to look up.
            let need_runs = |(other, found): (&&Stage, &Option<StageResult>)| {
                found.is_none() && stage.needs.contains(&other.name)
            };
            if stages[..index].iter().zip(&earlier).any(need_runs) {
                continue;
            }
            let paths = stage.paths.0.as_ref().map(|(patterns, _)| &patterns[..]);
            let (name, def) = ((folder.as_str(), stage.name.as_str()), (&*stage.def(), paths));
            let scope = stage.scope(worktree.as_deref());
            let found = checks::earlier(&runs, code, &machine, name, def, &stage.picked, scope);
            earlier[index] = found.map(|via| stood_on(stage, via));
        }
        tie_to_needs(&stages, &mut earlier);
    }
    if args.plan {
        let plan = plan::Plan {
            json: ctx.json,
            root,
            all,
            chosen: &chosen,
            stages: &stages,
            earlier: &earlier,
            runs: &runs,
            code: code_of.as_ref(),
            machine: &machine,
            folder: &folder,
            worktree: worktree.as_deref(),
            changes: changes.as_ref(),
            vars: &vars,
            host: host.as_ref(),
            args: &args,
        };
        return plan.show();
    }
    // How long the stages that will run usually take in all: `--detach` prints it, and a
    // foreground run that usually outlasts an agent's 4-minute wait names the `--detach` form.
    let usual: Vec<f64> = (stages.iter().zip(&earlier))
        .filter(|(_, found)| found.is_none())
        .filter_map(|(stage, _)| plan::usual(&runs, &machine, &folder, &stage.name))
        .collect();
    let usual = (!usual.is_empty()).then(|| lanes(usual, args.jobs.unwrap_or(1)));
    if args.detach {
        return crate::detach::start(ctx, "test", usual.map(plan::duration));
    }
    let shown = usual.filter(|&secs| secs > LONG_WAIT && !ctx.json && !crate::detach::detached());
    if let Some(secs) = shown {
        let call: Vec<String> =
            std::env::args_os().skip(1).map(|arg| word(&arg.to_string_lossy())).collect();
        let (secs, call) = (plan::duration(secs), call.join(" "));
        println!("usually {secs}: kit {call} --detach, then kit wait --run");
    }
    // What a stage prints once it starts, without --json: how long it usually takes, when that
    // is worth waiting for (a line per short stage is noise), and a note when it takes targets
    // and already ran fully on this branch.
    let mut starts: Vec<Vec<String>> = stages.iter().map(|_| Vec::new()).collect();
    if !ctx.json {
        let targeted = |(stage, found): (&&Stage, &Option<StageResult>)| {
            stage.targets.is_some() && stage.picked.is_empty() && found.is_none()
        };
        let merge_base = diffed.as_ref().map(|base| base.merge_base.as_str());
        let branch = stages.iter().zip(&earlier).any(targeted);
        let branch = branch.then(|| plan::branch(root, task, merge_base, commit)).flatten();
        for ((stage, found), lines) in stages.iter().zip(&earlier).zip(&mut starts) {
            if found.is_some() {
                continue;
            }
            let usual = plan::usual(&runs, &machine, &folder, &stage.name);
            if let Some(secs) = usual.filter(|&secs| secs >= plan::LONG) {
                lines.push(format!("{} starts, usually {}", stage.name, plan::duration(secs)));
            }
            let heads = branch.as_ref();
            lines.extend(heads.and_then(|heads| plan::ran_fully(&runs, &folder, stage, heads)));
        }
    }
    // Nothing runs: no upload and no run folder, which would push older logs out.
    let idle = earlier.iter().all(Option::is_some);
    // Where runs of a stage on the same code meet, in every worktree of the repository,
    // unless --force, which always runs the stage itself without waiting for another run.
    let turns = match &code {
        Some(tree) if !idle && !args.force => {
            let key = format!("{}\0{machine}\0{folder}\0{tree}", checks::repository_hash(root)?);
            Some((turns_dir()?, key))
        }
        _ => None,
    };

    let base = match &args.out {
        Some(dir) => dir.clone(),
        None => {
            let shared = out_base(Some(project)).1 != OutBase::Runtime;
            own_dir(default_out(Some(project), "test")?, shared, root, &project.name)
        }
    };
    // Caught for the whole run, so a signal between stages also ends it with 128 + the signal.
    process::catch_signals();
    let upload = match (&host, &uploads) {
        (Some(host), Some(head)) if !idle => {
            let timeout = Duration::from_secs(args.timeout.unwrap_or(TIMEOUT));
            // The copy holds `--base` and origin's default branch, whichever resolve, also
            // without `--changed`: a stage may diff against either itself. `--changed` found
            // its base's merge base already, origin's default branch's without `--base`.
            let mut bases: Vec<remote::Base> = diffed.iter().cloned().collect();
            if args.base.is_some() || diffed.is_none() {
                let name =
                    default_branch(root, task).ok().filter(|name| Some(name) != args.base.as_ref());
                if let Some(name) = name
                    && let Ok(merge_base) = git(root, &["merge-base", &head.sha, &name])
                {
                    bases.push(remote::Base { name, merge_base: merge_base.trim().to_owned() });
                }
            }
            let (repo, folder) = (project.repo_root(), &project.dir);
            let upload = host.upload(repo, folder, head, &bases, timeout)?;
            if !ctx.json {
                println!(
                    "uploaded HEAD {} to {}:{}",
                    &upload.head[..12],
                    upload.alias(),
                    upload.dir()
                );
            }
            Some(upload)
        }
        _ => None,
    };
    let (dir, _held) = match idle {
        true => (None, None),
        false => {
            let _dirs = dirs_lock(&base)?;
            let (dir, held, dirs) = run_dir(&base)?;
            prune(&base, &dirs, &dir, keep);
            (Some(dir), Some(held))
        }
    };
    let head = before.as_ref().map(|state| state.head.clone()).unwrap_or_default();
    let started = Instant::now();
    // After SIGHUP the terminal may be gone, and println! would panic.
    let show = |result: &StageResult| {
        if !ctx.json && process::interrupted() == 0 {
            print_stage(result, args.enough.as_deref());
        }
    };
    // Each stage's result, in run order; None for a stage not started yet.
    let mut done: Vec<Option<StageResult>> = stages.iter().map(|_| None).collect();
    let mut started_at = vec![false; stages.len()];
    for (index, result) in earlier.into_iter().enumerate() {
        if let Some(result) = result {
            show(&result);
            (started_at[index], done[index]) = (true, Some(result));
        }
    }
    let mut running: u64 = 0;
    // Whether a `lock = "project"` stage of this run is running: another one would only wait for
    // the lock while taking a job and its own timeout.
    let mut locked = false;
    let mut error = None;
    let mut stop = false;
    let (send, receive) = mpsc::channel();
    thread::scope(|scope| {
        loop {
            if process::interrupted() != 0 && error.is_none() {
                error = Some(anyhow!("interrupted"));
            }
            // Starts the first stages in run order whose needs passed, up to --jobs at once.
            for (index, &stage) in stages.iter().enumerate() {
                if stop || error.is_some() {
                    break;
                }
                if started_at[index] {
                    continue;
                }
                if need_ended(stage, &stages, &done, |status| !passed(status)).is_some() {
                    let result = skipped(stage, needs_note(stage, &stages, &done));
                    started_at[index] = true;
                    show(&result);
                    done[index] = Some(result);
                    continue;
                }
                // The stages it needs come earlier in run order, so they are in `done` or running.
                let waiting =
                    stage.needs.iter().any(|need| result_of(need, &stages, &done).is_none());
                let jobs = args.jobs.unwrap_or(1);
                if waiting || running >= jobs || (locked && stage.lock.is_some()) {
                    continue;
                }
                started_at[index] = true;
                running += 1;
                locked |= stage.lock.is_some();
                let dir = dir.as_ref().expect("a run that starts a stage has a folder");
                let log = dir.join(format!("{}.log", stage.name));
                let key = format!("{pids}{}-{}", std::process::id(), stage.name);
                let timeout = Duration::from_secs(args.timeout(stage));
                let send = send.clone();
                let (lock_key, vars, upload) = (lock_key.as_deref(), &vars, upload.as_ref());
                let turn = turns
                    .as_ref()
                    .and_then(|(dir, key)| turn_path(dir, key, stage, worktree.as_deref()));
                let (head, starts) = (head.as_str(), &starts[index]);
                scope.spawn(move || {
                    // A panic still reports, or the loop would wait for this stage forever.
                    let stage_run = || {
                        // Another kit running the stage on this code goes first, and its result
                        // stands. A run that takes the turn over gets the time its wait left.
                        let (mine, waited) = match &turn {
                            Some(turn) => match take_turn(turn, stage, &log, timeout)? {
                                Taken::Mine(lock, waited) => (Some(lock), waited),
                                Taken::Done(result) => return Ok(*result),
                            },
                            None => (None, Duration::ZERO),
                        };
                        let left = timeout.saturating_sub(waited);
                        let short = |what: &str| {
                            let (left, waited) = (left.as_secs(), waited.as_secs());
                            format!(
                                "{what} {left}s left after waiting {waited}s for another kit test"
                            )
                        };
                        // Too little time after a wait to try the code: the stage did not run.
                        let floor = (timeout / 20).max(Duration::from_secs(1));
                        if !waited.is_zero() && left < floor {
                            return Ok(not_run(stage, &log, waited.as_secs_f64(), short("only")));
                        }
                        // Only now does the stage start: one that took another kit's result,
                        // or had no time left, says no more than that. Under one lock, as
                        // print_stage takes it, so no result splits them.
                        if process::interrupted() == 0 && !starts.is_empty() {
                            let mut out = io::stdout().lock();
                            for line in starts {
                                let _ = writeln!(out, "{line}");
                            }
                            let _ = out.flush();
                        }
                        let mut result = match upload {
                            Some(upload) => {
                                upload.run_stage(stage, &log, &key, lock_key, vars, left)
                            }
                            None => run_stage(stage, root, &log, &key, lock_key, vars, left),
                        }?;
                        // A timeout after a wait that cost at least 5% of the stage's timeout
                        // says nothing of the code: the stage did not run, and waiters take the
                        // turn. A shorter wait leaves it a failure, as in any run, so a stage
                        // that hangs does not escape as not run.
                        if !waited.is_zero() && waited >= timeout / 20 && result.timed_out {
                            result.note = Some(short("ran out of the"));
                            result.recorded = Some("not run");
                            result.errors = Found::default();
                        }
                        if let (Some(turn), Some(_lock)) = (&turn, mine) {
                            leave(turn, &result, head);
                        }
                        Ok(result)
                    };
                    let outcome = panic::catch_unwind(AssertUnwindSafe(stage_run))
                        .unwrap_or_else(|_| Err(bug("the stage's thread panicked")));
                    let _ = send.send((index, log, outcome));
                });
            }
            if running == 0 {
                break;
            }
            let Ok((index, log, outcome)) = receive.recv() else { break };
            running -= 1;
            locked &= stages[index].lock.is_none();
            let result = match outcome {
                Ok(result) => result,
                Err(stage_error) => {
                    // A stage cut short has not passed, so --rerun-failed runs it again. The record
                    // says `interrupted` after a signal, no result of the code, and `error` after
                    // an error in kit, which leaves the stage unproven.
                    let note = Some(format!("{stage_error:#}"));
                    error.get_or_insert(stage_error);
                    let name = stages[index].name.clone();
                    // Not printed: the run ends with the error.
                    let errors = Found::default();
                    let log = Some(log);
                    let cut = if process::interrupted() != 0 { "interrupted" } else { "error" };
                    let recorded = Some(cut);
                    let (status, seconds) = ("failed", 0.0);
                    let via = None;
                    let failed = StageResult {
                        name,
                        status,
                        seconds,
                        log,
                        note,
                        recorded,
                        errors,
                        via,
                        targets: stages[index].picked.clone(),
                        ..Default::default()
                    };
                    done[index] = Some(failed);
                    continue;
                }
            };
            stop |= result.status == "failed" && !args.keep_going;
            show(&result);
            done[index] = Some(result);
        }
    });
    // After a failure the stages not started print skipped, with a need that failed; after an
    // error the run just ends.
    if stop && error.is_none() {
        for (index, &stage) in stages.iter().enumerate() {
            if done[index].is_none() {
                let result = skipped(stage, needs_note(stage, &stages, &done));
                show(&result);
                done[index] = Some(result);
            }
        }
    }
    let results: Vec<StageResult> = done.into_iter().flatten().collect();

    let failed: Vec<String> = results
        .iter()
        .filter(|result| result.status == "failed")
        .map(|result| result.name.clone())
        .collect();
    // The stages that ran before an error or a signal still count for --rerun-failed.
    let recorded = record(&state, root, dir.as_deref().unwrap_or(&base), all, &results);
    if let Some(before) = before
        && !results.is_empty()
    {
        let on = args.on.as_deref();
        remember(project.repo_root(), &folder, on, before, &args, all, &stages, &results);
    }
    if let Some(error) = error {
        return Err(error);
    }
    recorded.with_context(|| format!("writing {}", state.display()))?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let count = |status| results.iter().filter(|result| result.status == status).count();
    let ok = results.iter().filter(|result| passed(result.status)).count();
    let skipped = count("skipped");
    let seconds = started.elapsed().as_secs_f64();
    if ctx.json {
        print_json(&Report { run: dir, stages: results })?;
    } else {
        let stood: Vec<String> = ["reused", "carried"]
            .into_iter()
            .map(|status| (count(status), status))
            .filter(|&(n, _)| n > 0)
            .map(|(n, status)| format!("{n} {status}"))
            .collect();
        let stood =
            if stood.is_empty() { String::new() } else { format!(" ({})", stood.join(", ")) };
        let skipped = if skipped > 0 { format!(", {skipped} skipped") } else { String::new() };
        let summary = format!("{ok} ok{stood}, {} failed{skipped} in {seconds:.1}s", failed.len());
        match dir {
            Some(dir) => println!("{summary}, logs in {}", dir.display()),
            None => println!("{summary}"),
        }
    }
    if !failed.is_empty() {
        bail!("failed: {}", failed.join(", "));
    }
    Ok(())
}

/// `chosen` and the stages they need, in run order, the order of `all`.
fn with_needs<'a>(all: &'a [Stage], chosen: &[&'a Stage]) -> Vec<&'a Stage> {
    let picked = |stage: &Stage| chosen.iter().any(|chosen| chosen.name == stage.name);
    with_needs_by(all, picked, |stage, other| stage.needs.contains(&other.name))
}

/// Whether another of `stages` needs `stage`, so it runs fully, as every stage pulled in by
/// needs does, and not on targets.
fn needed_by_another(all: &[Stage], stages: &[&Stage], stage: &Stage) -> bool {
    let others: Vec<&Stage> =
        stages.iter().copied().filter(|other| other.name != stage.name).collect();
    with_needs(all, &others).iter().any(|other| other.name == stage.name)
}

/// Drops the earlier passes, `earlier[i]` for `stages[i]`, of the stages tied to one that runs:
/// a stage it needs runs too, as it may make what that one uses, and a stage that needs it runs
/// after it, as what it uses may change, and is skipped when it fails. So a stage stands on an
/// earlier pass only when every stage it needs and every stage that needs it does too.
fn tie_to_needs<T>(stages: &[&Stage], earlier: &mut [Option<T>]) {
    loop {
        let runs = |name: &str, earlier: &[Option<T>]| {
            stages.iter().zip(earlier).any(|(stage, found)| stage.name == name && found.is_none())
        };
        let tied = (0..stages.len()).find(|&index| {
            let stage = stages[index];
            let needer = |(other, found): (&&Stage, &Option<T>)| {
                found.is_none() && other.needs.contains(&stage.name)
            };
            earlier[index].is_some()
                && (stage.needs.iter().any(|need| runs(need, earlier))
                    || stages.iter().zip(&*earlier).any(needer))
        });
        match tied {
            Some(index) => earlier[index] = None,
            None => return,
        }
    }
}

/// The result of the stage `name` of the run, once it has ended.
fn result_of<'a>(
    name: &str,
    stages: &[&Stage],
    done: &'a [Option<StageResult>],
) -> Option<&'a StageResult> {
    stages.iter().position(|stage| stage.name == name).and_then(|index| done[index].as_ref())
}

/// The first stage `stage` needs that has ended with a status `matches` takes.
fn need_ended<'a>(
    stage: &'a Stage,
    stages: &[&Stage],
    done: &[Option<StageResult>],
    matches: fn(&str) -> bool,
) -> Option<&'a str> {
    let ended = |need: &&String| result_of(need, stages, done).is_some_and(|r| matches(r.status));
    stage.needs.iter().find(ended).map(String::as_str)
}

/// A skip's note: `needs X` for a need X that failed, none when the needs were only skipped.
fn needs_note(stage: &Stage, stages: &[&Stage], done: &[Option<StageResult>]) -> Option<String> {
    let failed = need_ended(stage, stages, done, |status| status == "failed");
    failed.map(|need| format!("needs {need}"))
}

/// `base` itself, or with `shared`, when other worktrees put their runs there too, a folder of
/// the worktree's own in it, since `prune` keeps the newest runs of a folder.
fn own_dir(base: PathBuf, shared: bool, root: &Path, name: &str) -> PathBuf {
    if !shared {
        return base;
    }
    base.join(format!("{}-{}", words(name), &root_hash(root)[..8]))
}

/// `--unaffected`: runs nothing, and records for `kit pr merge` that the stages it names need
/// no run on this code, for the reason of `--reason`. A failure of one of them on this code, or
/// for a stage a merge requires one that carries to it, still stands over the decision there,
/// as kit warns.
fn unaffected(ctx: &Ctx, project: &Project, args: &Args, all: &[Stage]) -> Result<()> {
    if !project.git {
        return Err(usage("--unaffected needs a git checkout: the decision is kept per code"));
    }
    let repo = project.repo_root();
    let before = checks::state(repo, false)?;
    let Some(code) = before.code.clone() else {
        bail!(
            "git cannot write this worktree's files as a tree (git add -A fails), so no decision can name its code"
        );
    };
    let picked: Vec<&Stage> =
        all.iter().filter(|stage| args.unaffected.contains(&stage.name)).collect();
    let reason = args.reason.as_deref().unwrap_or_default();
    let folder = project.dir.to_string_lossy();
    let runs = checks::load(repo).unwrap_or_default();
    let code_of = checks::Code::of(repo, &code);
    // What `kit pr merge` weighs: every machine's records, `--on` hosts included.
    let names: Vec<&str> = picked.iter().map(|stage| stage.name.as_str()).collect();
    let failures = checks::standing_failures(&runs, &before.head, &code_of, &folder, &names);
    let mut results = Vec::new();
    for (stage, failure) in picked.iter().zip(failures) {
        if let Some((failed, run, same)) = failure {
            let (status, at) = (&failed.status, when(&run.time));
            let head = run.head.get(..7).unwrap_or(&run.head);
            let place = match same {
                true => format!("at {at} on this code"),
                false => format!("on {head} at {at}, and nothing under its paths changed since"),
            };
            let _ = writeln!(
                io::stderr(),
                "kit: warning: {}: {status} {place} ({}); kit pr merge counts that over this decision until a full run passes",
                stage.name,
                run.machine
            );
        }
        results.push(StageResult {
            name: stage.name.clone(),
            status: "unaffected",
            seconds: 0.0,
            log: None,
            note: Some(reason.to_owned()),
            recorded: None,
            errors: Found::default(),
            via: None,
            targets: Vec::new(),
            ..Default::default()
        });
    }
    remember(repo, &folder, None, before, args, all, &picked, &results);
    if ctx.json {
        return print_json(&Report { run: None, stages: results });
    }
    for result in &results {
        println!("{} unaffected on this code: {reason}", result.name);
    }
    Ok(())
}

/// Adds the run to the repository's record that `kit pr` reads, under the project's folder
/// `project`; a failure is a warning. A code that changed while the stages ran is not the one
/// they saw, so the run counts as dirty (`ran_on`). The picked stages that did not start are `not run`,
/// `required` names what `--all` runs and `rules` what picks each of those. A run `on` another
/// host names that host as the machine and keeps the tree it uploaded. A `--changed` run that
/// picked no stage is added with none.
#[allow(clippy::too_many_arguments)]
fn remember(
    root: &Path,
    project: &str,
    on: Option<&str>,
    before: checks::State,
    args: &Args,
    all: &[Stage],
    picked: &[&Stage],
    results: &[StageResult],
) {
    // Without stages nothing ran, so the tree is the one `before` read.
    let (head, tree, code) = match on.is_none() && !results.is_empty() {
        true => ran_on(before, checks::state(root, false).ok()),
        false => (before.head, before.tree, before.code),
    };
    let selection = checks::Selection {
        pick: args.pick().to_owned(),
        profile: args.profile.clone(),
        base: args.base.clone(),
    };
    let reason = args.enough.as_deref().or(args.reason.as_deref());
    let (stages, required) =
        (stage_runs(picked, results, reason), required(all, args.profile.as_deref()));
    let rules = all
        .iter()
        .filter(|stage| required.contains(&stage.name))
        .map(|stage| {
            let paths = stage.paths.0.as_ref().map(|(patterns, _)| patterns.clone());
            (stage.name.clone(), checks::Rule { paths, needs: stage.needs.clone() })
        })
        .collect();
    let (time, machine) = (stamp(true), on.map_or_else(checks::machine, str::to_owned));
    let worktree = on.is_none().then(|| worktree_hash(root));
    let project = project.to_owned();
    let run = checks::Run {
        time,
        machine,
        project,
        worktree,
        head,
        tree,
        code,
        selection,
        required,
        rules,
        stages,
    };
    if let Err(error) = checks::append(root, &run) {
        let _ = writeln!(io::stderr(), "kit: {error:#}");
    }
}

/// The commit, tree and code a run's record names, from the worktree's state `before` the stages
/// ran and `after` (None when git could not read it): `before`'s, or `after`'s when a commit
/// moved HEAD while they ran and left the code as it was, as when the tested files are
/// committed. A code that changed, or that git could not tell after a commit, is not the one
/// the stages saw: the run counts as dirty, with no code.
fn ran_on(before: checks::State, after: Option<checks::State>) -> (String, String, Option<String>) {
    // Without a code, only an unmoved HEAD tells that nothing changed.
    let kept = |after: &checks::State| {
        after.code == before.code && (after.code.is_some() || after.head == before.head)
    };
    match after {
        Some(after) if kept(&after) => (after.head, after.tree, after.code),
        _ => (before.head, "dirty, changed during the run".to_owned(), None),
    }
}

/// The record of the picked stages: how each ended, or `not run` when it did not start, with
/// its definition, log and targets; a reused or carried pass is an `ok` with the pass it
/// stands on, and a pass on targets is `targeted`, with `reason`, the reason of `--enough`. A
/// stage `--unaffected` names is `unaffected`, with its reason.
fn stage_runs(
    picked: &[&Stage],
    results: &[StageResult],
    reason: Option<&str>,
) -> Vec<checks::StageRun> {
    let run = |stage: &&Stage| {
        let result = results.iter().find(|result| result.name == stage.name);
        let status = |result: &StageResult| match passed(result.status) {
            true if !result.targets.is_empty() => "targeted",
            true => "ok",
            false => result.status,
        };
        let status = result.map_or("not run", |result| result.recorded.unwrap_or(status(result)));
        let decided = matches!(status, "targeted" | "unaffected");
        checks::StageRun {
            name: stage.name.clone(),
            status: status.to_owned(),
            seconds: result.map_or(0.0, |result| result.seconds),
            def: Some(stage.def()),
            log: result.and_then(|result| result.log.clone()),
            via: result.and_then(|result| result.via.clone()),
            targets: result.map_or_else(Vec::new, |result| result.targets.clone()),
            reason: reason.filter(|_| decided).map(str::to_owned),
        }
    };
    picked.iter().map(run).collect()
}

/// The stages a merge needs passed, with the stages they need: those `--all` runs, or when
/// every stage is manual, those of `profile`. `--changed` and `--rerun-failed` narrow what a run
/// runs, never this.
fn required(all: &[Stage], profile: Option<&str>) -> Vec<String> {
    let mut every: Vec<&Stage> = all.iter().filter(|stage| !stage.manual).collect();
    if every.is_empty() {
        let listed =
            |stage: &&Stage| profile.is_some_and(|name| stage.profiles.iter().any(|p| p == name));
        every = all.iter().filter(listed).collect();
    }
    with_needs(all, &every).iter().map(|stage| stage.name.clone()).collect()
}

/// A stage's line as it ends, with its targets, its note and, for a pass on targets, the reason
/// of `--enough`.
fn print_stage(result: &StageResult, enough: Option<&str>) {
    // One lock for all its lines, so a stage's start lines from another thread cannot split them.
    let mut out = io::stdout().lock();
    let mut line = match (&result.log, &result.via) {
        // A pass that stands for the stage: its note says which, then its log.
        (log, Some(_)) => {
            let note = result.note.as_deref().unwrap_or(result.status);
            let log = log.as_ref().map_or(String::new(), |log| format!(" (log {})", log.display()));
            let _ = writeln!(out, "{} {note}{log}", result.name);
            let _ = out.flush();
            return;
        }
        (Some(log), None) => {
            let status = if result.status == "ok" { "ok" } else { "FAILED" };
            format!("{} {status} {:.1}s {}", result.name, result.seconds, log.display())
        }
        (None, None) => format!("{} skipped", result.name),
    };
    let targets = (!result.targets.is_empty()).then(|| format!("on {}", shown(&result.targets)));
    let enough = enough.filter(|_| result.status == "ok" && targets.is_some());
    let enough = enough.map(|reason| format!("enough: {reason}"));
    let notes: Vec<&str> =
        [&targets, &result.note, &enough].into_iter().flatten().map(String::as_str).collect();
    if !notes.is_empty() {
        line.push_str("  ");
        line.push_str(&notes.join("; "));
    }
    let _ = writeln!(out, "{line}");
    for error in &result.errors.errors {
        let _ = writeln!(out, "  {}: {}", error.line, error.text);
    }
    if let Some(note) = result.log.as_deref().and_then(|log| result.errors.note(log)) {
        let _ = writeln!(out, "  {note}");
    }
    let _ = out.flush();
}

/// The result of a stage that a pass on this code, or one carried to it, stands for: a full
/// pass, or one on the same targets.
fn stood_on(stage: &Stage, via: checks::Via) -> StageResult {
    let status = if via.kind == "reused" { "reused" } else { "carried" };
    let targets = via.targets.clone();
    StageResult {
        name: stage.name.clone(),
        status,
        seconds: 0.0,
        log: via.log.clone(),
        note: Some(stood_note(&via)),
        recorded: None,
        errors: Found::default(),
        via: Some(via),
        targets,
        ..Default::default()
    }
}

/// What a pass a stage stands on says, in a run and in the plan: `passed at 14:02 on this
/// code`, or `passed on a1b2c3d at 14:02; nothing under its paths changed since`.
fn stood_note(via: &checks::Via) -> String {
    let passed = match via.targets.is_empty() {
        true => "passed".to_owned(),
        false => format!("{} passed", shown(&via.targets)),
    };
    match via.kind.as_str() {
        "reused" => format!("{passed} at {} on this code", when(&via.time)),
        _ => {
            let head = via.head.get(..7).unwrap_or(&via.head);
            let since = "nothing under its paths changed since";
            format!("{passed} on {head} at {}; {since}", when(&via.time))
        }
    }
}

/// A record's UTC time, `YYYYMMDDTHHMMSSZ`, as local `HH:MM`, with the date when it is not
/// today's.
fn when(stamp: &str) -> String {
    let field = |at: usize, len: usize| stamp.get(at..at + len).and_then(|text| text.parse().ok());
    let fields = [(0, 4), (4, 2), (6, 2), (9, 2), (11, 2), (13, 2)].map(|(at, len)| field(at, len));
    let [Some(year), Some(month), Some(day), Some(hour), Some(min), Some(sec)] = fields else {
        return stamp.to_owned();
    };
    // SAFETY: tm is plain data, so all zeros is a valid value, and timegm only reads and
    // normalizes the tm it is given.
    let secs = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday) = (year - 1900, month - 1, day);
        (tm.tm_hour, tm.tm_min, tm.tm_sec) = (hour, min, sec);
        libc::timegm(&mut tm)
    };
    let (local, today) = (local_time(secs.max(0) as u64), local_time(slot::now()));
    match local[..10] == today[..10] {
        true => local[11..16].to_owned(),
        false => local[..16].to_owned(),
    }
}

/// Where runs of a stage on the same code meet: per stage and code, a lock its runner holds
/// and the result it leaves (`<key>.lock`, `<key>.json`). Files older than a week go, a lock
/// only when no run holds it: it goes while this kit holds it, and `held_lock` makes a run that
/// locked a lock file already gone try again.
fn turns_dir() -> Result<PathBuf> {
    let dir = state_dir()?.join("test").join("turns");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let week = Duration::from_secs(7 * 24 * 3600);
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry.metadata().and_then(|meta| meta.modified()).ok();
        if old.and_then(|old| old.elapsed().ok()).is_some_and(|age| age > week) {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "lock") {
                if let Ok(Some(_lock)) = slot::try_lock(&path) {
                    let _ = fs::remove_file(&path);
                }
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(dir)
}

/// The turn file stem for `stage` under `dir` and the run's `base_key`: shared across worktrees
/// by default, scoped to `worktree` for `reuse = "worktree"` stages, and None for a
/// `reuse = "worktree"` stage on a throwaway checkout (`--on`).
fn turn_path(dir: &Path, base_key: &str, stage: &Stage, worktree: Option<&str>) -> Option<PathBuf> {
    let scope = match stage.scope(worktree) {
        checks::Scope::Any => "",
        checks::Scope::Worktree(Some(wt)) => wt,
        checks::Scope::Worktree(None) => return None,
    };
    let mut key = format!("{base_key}\0{scope}\0{}\0{}", stage.name, stage.def());
    for target in &stage.picked {
        key.push_str(&format!("\0{target}"));
    }
    Some(dir.join(format!("{:016x}", crate::dev::fnv1a(key.as_bytes()))))
}

/// Whether this kit took the lock at a path: `Gone` when the file it locked is no longer the
/// one at the path, as `turns_dir` removed it meanwhile, so a third kit would not be kept out.
enum Held {
    Mine(File),
    Theirs,
    Gone,
}

fn held_lock(path: &Path) -> Result<Held> {
    use std::os::unix::fs::MetadataExt;
    let Some(lock) = slot::try_lock(path)? else { return Ok(Held::Theirs) };
    let (held, now) = (lock.metadata()?, fs::metadata(path));
    let same = now.is_ok_and(|now| (now.dev(), now.ino()) == (held.dev(), held.ino()));
    Ok(if same { Held::Mine(lock) } else { Held::Gone })
}

/// What another kit's run of the stage on this code left: its status (`ok` or `failed`), time
/// and commit.
#[derive(Serialize, Deserialize)]
struct Left {
    status: String,
    time: String,
    head: String,
    log: Option<PathBuf>,
}

enum Taken {
    /// This run runs the stage, under the lock, after waiting so long for another run.
    Mine(File, Duration),
    /// Another run's result, or the wait that ran out.
    Done(Box<StageResult>),
}

/// Takes the turn `turn` to run `stage`, waiting within `timeout` while another kit runs it on
/// the same code, and then reports that run's result. A run that left none, such as one cut
/// short or one that could not run the stage, hands the turn over.
fn take_turn(turn: &Path, stage: &Stage, log: &Path, timeout: Duration) -> Result<Taken> {
    let (asked, since) = (Instant::now(), SystemTime::now());
    let mut waiting = false;
    loop {
        match held_lock(&turn.with_extension("lock"))? {
            Held::Mine(lock) => {
                let left = || -> Option<Left> {
                    let file = turn.with_extension("json");
                    (fs::metadata(&file).ok()?.modified().ok()? >= since).then_some(())?;
                    serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
                };
                let waited = if waiting { asked.elapsed() } else { Duration::ZERO };
                return Ok(match left().filter(|left| waiting && told(left)) {
                    Some(left) => Taken::Done(Box::new(theirs(stage, left))),
                    None => Taken::Mine(lock, waited),
                });
            }
            // No other kit held it: the lock file at the path is a new one, tried next round.
            Held::Gone => {}
            Held::Theirs if !waiting => {
                let what = "another kit test runs it on this code; waiting for its result";
                let _ = writeln!(io::stderr(), "kit: {}: {what}", stage.name);
                waiting = true;
            }
            Held::Theirs => {}
        }
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let seconds = asked.elapsed().as_secs_f64();
        if asked.elapsed() >= timeout {
            let note = format!("another kit test ran it on this code for {seconds:.0}s");
            return Ok(Taken::Done(Box::new(not_run(stage, log, seconds, note))));
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// A stage this run could not run in its time, which says nothing of the code: `not run` in the
/// record, with `note` in its `log`.
fn not_run(stage: &Stage, log: &Path, seconds: f64, note: String) -> StageResult {
    let _ = fs::write(log, format!("kit: {note}\n"));
    StageResult {
        name: stage.name.clone(),
        status: "failed",
        seconds,
        log: Some(log.to_owned()),
        note: Some(note),
        recorded: Some("not run"),
        errors: Found::default(),
        via: None,
        targets: stage.picked.clone(),
        ..Default::default()
    }
}

/// Whether `left` tells the stage's result, which waiting runs take as theirs.
fn told(left: &Left) -> bool {
    ["ok", "failed"].contains(&left.status.as_str())
}

/// The result another kit's run of `stage` on this code left, as this run's.
fn theirs(stage: &Stage, left: Left) -> StageResult {
    if left.status == "ok" {
        let (time, head, log) = (left.time, left.head, left.log);
        let (kind, targets) = ("reused".to_owned(), stage.picked.clone());
        return stood_on(stage, checks::Via { kind, time, head, log, targets });
    }
    let errors = left.log.as_deref().and_then(|log| capture::error_lines(log, 10).ok());
    StageResult {
        name: stage.name.clone(),
        status: "failed",
        seconds: 0.0,
        log: left.log,
        note: Some("failed in another kit test on this code".to_owned()),
        recorded: None,
        errors: errors.unwrap_or_default(),
        via: None,
        targets: stage.picked.clone(),
        ..Default::default()
    }
}

/// Leaves this run's `result` of the stage for runs waiting on `turn` when it is one of the
/// code, passed or failed. Any other, cut short or not run, as with busy slots or too little
/// time left, is left out, so a waiting run takes the turn over and tries in its own time.
fn leave(turn: &Path, result: &StageResult, head: &str) {
    let status = match result.recorded {
        None if result.status == "ok" => "ok",
        None => "failed",
        Some(_) => return,
    };
    let (time, head, log) = (stamp(true), head.to_owned(), result.log.clone());
    let left = Left { status: status.to_owned(), time, head, log };
    if let Ok(text) = serde_json::to_string(&left) {
        let _ = fs::write(turn.with_extension("json"), text);
    }
}

fn skipped(stage: &Stage, note: Option<String>) -> StageResult {
    let (name, seconds, recorded) = (stage.name.clone(), 0.0, None);
    let (log, errors, via) = (None, Found::default(), None);
    let targets = stage.picked.clone();
    StageResult {
        name,
        status: "skipped",
        seconds,
        log,
        note,
        recorded,
        errors,
        via,
        targets,
        ..Default::default()
    }
}

/// How many run directories `prune` keeps: `KIT_TEST_KEEP`, by default 20.
fn keep() -> Result<usize> {
    match std::env::var("KIT_TEST_KEEP") {
        Ok(value) => value
            .parse()
            .ok()
            .filter(|&keep: &usize| keep > 0)
            .ok_or_else(|| usage(format!("KIT_TEST_KEEP={value} is not a positive number"))),
        Err(_) => Ok(20),
    }
}

/// Creates `base` and takes the exclusive flock `base/.kit-dirs.lock`, which a run holds while
/// it makes and locks its directory and prunes, so no prune finds a new run's directory before
/// its run holds it. Every writer of the folder shares the file, whatever its state directory.
/// Waits up to 60 s.
fn dirs_lock(base: &Path) -> Result<File> {
    fs::create_dir_all(base).with_context(|| format!("creating {}", base.display()))?;
    let path = base.join(".kit-dirs.lock");
    let asked = Instant::now();
    let mut waiting = false;
    loop {
        if let Some(lock) = slot::try_lock(&path)? {
            return Ok(lock);
        }
        if process::interrupted() != 0 {
            bail!("interrupted while waiting for {}", path.display());
        }
        if asked.elapsed() >= Duration::from_secs(60) {
            bail!("{} stayed locked for 60s", path.display());
        }
        // A parallel run's create and prune take milliseconds, and such a wait says nothing.
        if !waiting && asked.elapsed() >= Duration::from_secs(1) {
            let _ = writeln!(io::stderr(), "kit: waiting for another kit test's run folders");
            waiting = true;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// A run folder's modification time and name: prune's order, which a clock step or a folder
/// named in the future cannot upset as the names' order could.
type RunDir = (SystemTime, String);

/// A new directory for this run's logs in `base`, named by the local time with `-N` when that
/// name is taken, a shared lock on it that keeps `prune` in other runs from removing it while
/// this run holds the lock, and the directories in `base` with it.
fn run_dir(base: &Path) -> Result<(PathBuf, File, Vec<RunDir>)> {
    let mut dirs = dirs(base).with_context(|| format!("reading {}", base.display()))?;
    let stamp = stamp(false);
    for n in 1..=u32::MAX {
        let name = match n {
            1 => stamp.clone(),
            n => format!("{stamp}-{n}"),
        };
        let dir = base.join(&name);
        match fs::create_dir(&dir) {
            Ok(()) => {
                let held =
                    File::open(&dir).with_context(|| format!("opening {}", dir.display()))?;
                held.lock_shared().with_context(|| format!("locking {}", dir.display()))?;
                let made = held.metadata().and_then(|meta| meta.modified());
                dirs.push((made.unwrap_or_else(|_| SystemTime::now()), name));
                return Ok((dir, held, dirs));
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
        }
    }
    bail!("no free run name after {stamp} in {}", base.display())
}

/// Whether `name` is one `run_dir` makes: `YYYYMMDD-HHMMSS`, then `-N` for an N above 1.
fn is_run(name: &str) -> bool {
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    // ASCII, so the byte slices below fall on character boundaries.
    let Some(stamp) = name.get(..15).filter(|stamp| stamp.is_ascii()) else { return false };
    if !(digits(&stamp[..8]) && &stamp[8..9] == "-" && digits(&stamp[9..])) {
        return false;
    }
    match &name[15..] {
        "" => true,
        rest => rest
            .strip_prefix('-')
            .filter(|n| digits(n))
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n > 1),
    }
}

/// The run directories in `dirs` beyond the newest `keep` by modification time, then name,
/// oldest first, never `current`. Names that are not runs stay.
fn stale<'a>(dirs: &'a [RunDir], current: &str, keep: usize) -> Vec<&'a str> {
    let mut runs: Vec<(SystemTime, &str)> =
        dirs.iter().filter(|(_, name)| is_run(name)).map(|(made, name)| (*made, &**name)).collect();
    runs.sort_unstable();
    let extra = runs.len().saturating_sub(keep);
    runs.into_iter().take(extra).map(|(_, name)| name).filter(|&name| name != current).collect()
}

/// Removes the oldest run directories among `dirs`, the directories in `base`, beyond the
/// newest `keep`, except this run's and those another run still holds. A failure is a warning:
/// the stages run anyway.
fn prune(base: &Path, dirs: &[RunDir], current: &Path, keep: usize) {
    let warn = |path: &Path, error: &dyn fmt::Display| {
        let _ = writeln!(io::stderr(), "kit: removing {}: {error}", path.display());
    };
    let current = current.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    for name in stale(dirs, current, keep) {
        let dir = base.join(name);
        // Another run's directory stays while that run holds its lock.
        match File::open(&dir).map(|file| file.try_lock().map(|()| file)) {
            Ok(Ok(_lock)) => {
                // A directory with more than stage logs is not kit's: --out may name any folder.
                if !only_logs(&dir) {
                    continue;
                }
                if let Err(error) = fs::remove_dir_all(&dir) {
                    warn(&dir, &error);
                }
            }
            Ok(Err(TryLockError::WouldBlock)) => {}
            Ok(Err(TryLockError::Error(error))) | Err(error) => warn(&dir, &error),
        }
    }
}

/// Whether `dir` holds nothing but the files `<stage>.log` that kit writes.
fn only_logs(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.into_iter().all(|entry| {
            entry.is_ok_and(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_file())
                    && entry.file_name().as_bytes().ends_with(b".log")
            })
        })
    })
}

/// The modification times and names of the directories in `base`, symlinks left out.
fn dirs(base: &Path) -> io::Result<Vec<RunDir>> {
    Ok(fs::read_dir(base)?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let made = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            Some((made, entry.file_name().into_string().ok()?))
        })
        .collect())
}

/// The base, its merge base with HEAD and the files changed against that: commits, staged and
/// unstaged changes (both names of a rename) and untracked files, relative to the root. With
/// `commit`, the commit `--on` uploads, only the files that commit changed since the merge base.
/// Without `base`, the default branch, `task`'s base without an origin.
pub fn changed(
    root: &Path,
    task: &TaskConfig,
    base: Option<&str>,
    commit: Option<&str>,
) -> Result<(String, String, Vec<String>)> {
    let base = match base {
        Some(base) => base.to_owned(),
        None => default_branch(root, task)?,
    };
    let merge_base = git(root, &["merge-base", commit.unwrap_or("HEAD"), &base])
        .map_err(|error| usage(format!("no merge base with {base}: {error:#}")))?
        .trim()
        .to_owned();
    // Both lists are relative to the root, a sub-project's folder, and hold only its files.
    let mut diff = vec!["diff", "--name-only", "--relative", "--no-renames", "-z", &merge_base];
    diff.extend(commit);
    let diff = git(root, &diff)?;
    let untracked = match commit {
        Some(_) => String::new(),
        None => git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?,
    };
    let mut files: Vec<String> = [diff, untracked]
        .iter()
        .flat_map(|list| list.split('\0'))
        .filter(|file| !file.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Ok((base, merge_base, files))
}

/// origin's default branch: `origin/HEAD`, which a clone sets, else origin/main or master;
/// in a repository without an origin, the local base branch as `kit task` finds it from
/// `task`, `[task] base` (exit 2 when it does not exist), else main, else master.
fn default_branch(root: &Path, task: &TaskConfig) -> Result<String> {
    if git(root, &["remote", "get-url", "origin"]).is_err() {
        return crate::task::local_base(root, task)?.ok_or_else(|| {
            usage(
                "no origin and no main or master branch: pass --base REF, use --all or set \
                 [task] base in kit.toml",
            )
        });
    }
    if let Ok(head) = git(root, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]) {
        return Ok(head.trim().to_owned());
    }
    for name in ["origin/main", "origin/master"] {
        if git(root, &["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]).is_ok() {
            return Ok(name.to_owned());
        }
    }
    Err(usage("no default branch of origin to compare with: pass --base REF or use --all"))
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output =
        Command::new("git").arg("-C").arg(root).args(args).output().context("running git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {}: {}", args.join(" "), stderr.trim());
    }
    String::from_utf8(output.stdout).context("git printed a path that is not UTF-8")
}

/// Runs one stage under its slots, and with `lock = "project"` under the project lock named by
/// `lock_key`, with `vars` and then its own `env` added to its environment, its output in `log`
/// and its pidfile under `key`, and ends its whole process group.
fn run_stage(
    stage: &Stage,
    root: &Path,
    log: &Path,
    key: &str,
    lock_key: Option<&str>,
    vars: &[(&str, Option<OsString>)],
    timeout: Duration,
) -> Result<StageResult> {
    let result = |status, seconds, note| StageResult {
        name: stage.name.clone(),
        status,
        seconds,
        log: Some(log.to_owned()),
        note,
        recorded: None,
        errors: Found::default(),
        via: None,
        targets: stage.picked.clone(),
        ..Default::default()
    };
    let file = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    let waited = Instant::now();
    // The project lock first, then the machine's slots in the time left: one wait, one deadline.
    let slots = || -> Result<_> {
        let project = match (&stage.lock, lock_key) {
            (Some(Lock::Project), Some(lock_key)) => Some(slot::project(lock_key, timeout)?),
            _ => None,
        };
        let slots = slot::test(stage.weight, timeout.saturating_sub(waited.elapsed()))?;
        Ok((project, slots))
    };
    let (project_slot, _slots) = match slots() {
        Ok(slots) => slots,
        Err(error) => {
            let Some(busy) = error.downcast_ref::<slot::Busy>() else {
                let _ = writeln!(&file, "kit: {error:#}");
                return Err(error);
            };
            // The whole wait, the project lock's and the slots', not the slots' share of it.
            let seconds = waited.elapsed().as_secs_f64();
            let note = format!("{} stayed busy for {seconds:.0}s", busy.what);
            let _ = writeln!(&file, "kit: {note}");
            let busy = result("failed", seconds, Some(note));
            return Ok(StageResult { recorded: Some("not run"), ..busy });
        }
    };
    // The stage's processes inherit the project lock, so it outlives a kit killed with SIGKILL
    // for as long as they run, until the next run in the worktree stops them.
    let keep = project_slot.as_ref().map(|slot| slot.file().as_raw_fd());
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    // Held until the stage's group has ended, as the slots are.
    let (port, _port_slot) = match stage.uses_port() {
        true => slot::port().map(|(port, slot)| (Some(port.to_string()), Some(slot)))?,
        false => (None, None),
    };
    let fill = |text: &str| match &port {
        Some(port) => text.replace(PORT, port),
        None => text.to_owned(),
    };
    let home = match stage.home {
        Some(Home::Temp) => Some(TempHome::new(&stage.name)?),
        None => None,
    };
    // Applied in order, so the stage's own env wins over `vars`; None removes the variable.
    let mut env: Vec<(&str, Option<OsString>)> = vars.to_vec();
    env.extend(stage.env.iter().map(|(key, value)| (key.as_str(), Some(fill(value).into()))));
    if let Some(port) = &port {
        let _ = writeln!(&file, "kit: KIT_TEST_PORT={port}");
        env.push(("KIT_TEST_PORT", Some(port.into())));
    }
    if let Some(home) = &home {
        env.push(("HOME", Some(home.0.clone().into())));
        let (fresh, kept) = xdg(&home.0, &stage.env);
        let mut line = format!("kit: HOME={}", home.0.display());
        for (names, place) in [(&fresh, "under it"), (&kept, "in the real HOME")] {
            if !names.is_empty() {
                let names: Vec<&str> = names.iter().map(|(name, _)| *name).collect();
                line.push_str(&format!(", {} {place}", names.join(" and ")));
            }
        }
        let _ = writeln!(&file, "{line}");
        env.extend(fresh.into_iter().chain(kept).map(|(name, path)| (name, Some(path.into()))));
    }
    let started = Instant::now();
    let command = ["sh".to_owned(), "-c".to_owned(), stage.command_with(fill)];
    let mut sh = Command::new(&command[0]);
    for (name, value) in env {
        match value {
            Some(value) => sh.env(name, value),
            None => sh.env_remove(name),
        };
    }
    sh.args(&command[1..]).current_dir(root).stdin(Stdio::null());
    sh.stdout(file.try_clone()?).stderr(file.try_clone()?);
    process::own_group(&mut sh);
    if let Some(fd) = keep {
        // Cleared in the child only, so the stages that other threads start at the same time
        // do not inherit the lock.
        // SAFETY: fcntl is async-signal-safe, and `fd` stays open in kit until the stage ends.
        unsafe {
            sh.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    let mut child = sh.spawn().context("starting sh")?;
    let pid = child.id() as libc::pid_t;
    if let Err(error) = process::register(key, pid, &command, root, log, None) {
        // register killed the group.
        let _ = child.wait();
        return Err(error);
    }
    let finished = process::finish(&mut child, started, started + timeout, process::Stop::Grace);
    // The stage has ended, so a pidfile left behind is a warning and its result stands.
    if let Err(error) = process::forget(key, pid) {
        let _ = writeln!(
            io::stderr(),
            "kit: warning: {error:#}; the pidfile stays, and a later run takes it for one a \
             killed kit left"
        );
    }
    let (end, status, seconds) = finished?;
    outcome(stage, log, &file, end, status, seconds, timeout)
}

/// The result of `stage` from how its run ended, with a closing line in its `log`, open as
/// `file`.
fn outcome(
    stage: &Stage,
    log: &Path,
    file: &File,
    end: End,
    status: std::process::ExitStatus,
    seconds: f64,
    timeout: Duration,
) -> Result<StageResult> {
    let result = |status, seconds, note| StageResult {
        name: stage.name.clone(),
        status,
        seconds,
        log: Some(log.to_owned()),
        note,
        recorded: None,
        errors: Found::default(),
        via: None,
        targets: stage.picked.clone(),
        ..Default::default()
    };
    let what = match (&end, status.code(), status.signal()) {
        (End::Interrupted, ..) => "interrupted".to_owned(),
        (End::TimedOut, ..) => "timed out".to_owned(),
        (End::Exited, Some(code), _) => format!("exit {code}"),
        (End::Exited, None, signal) => format!("signal {}", signal.unwrap_or_default()),
    };
    let _ = writeln!(&*file, "\nkit: {what} after {seconds:.1}s");
    // The first error lines of the log, none when it can't be read.
    let errors = || capture::error_lines(log, 10).unwrap_or_default();
    let failed = |note| StageResult { errors: errors(), ..result("failed", seconds, note) };
    Ok(match end {
        End::Interrupted => bail!("interrupted"),
        End::TimedOut => StageResult {
            timed_out: true,
            ..failed(Some(format!("timed out after {}s", timeout.as_secs())))
        },
        End::Exited if what == "exit 0" => result("ok", seconds, None),
        End::Exited => failed(Some(what)),
    })
}

type Dirs = Vec<(&'static str, PathBuf)>;

/// The XDG directories of a stage with the temporary HOME `home`, leaving out those its `env`
/// sets: config and data start empty in it, while caches and state, such as Playwright's
/// browsers and kit's own slots, stay the machine's. Kit's environment keeps those it sets, and
/// the others are pinned to their places in the real HOME.
fn xdg(home: &Path, env: &BTreeMap<String, String>) -> (Dirs, Dirs) {
    let real = std::env::var_os("HOME").filter(|home| !home.is_empty()).map(PathBuf::from);
    let (mut fresh, mut kept) = (Vec::new(), Vec::new());
    for (name, dir) in [("XDG_CONFIG_HOME", ".config"), ("XDG_DATA_HOME", ".local/share")] {
        if !env.contains_key(name) {
            fresh.push((name, home.join(dir)));
        }
    }
    for (name, dir) in [("XDG_CACHE_HOME", ".cache"), ("XDG_STATE_HOME", ".local/state")] {
        if let Some(real) = &real
            && !env.contains_key(name)
            && std::env::var_os(name).is_none()
        {
            kept.push((name, real.join(dir)));
        }
    }
    (fresh, kept)
}

/// A stage's temporary HOME, removed when dropped.
struct TempHome(PathBuf);

impl TempHome {
    fn new(stage: &str) -> Result<TempHome> {
        let template = std::env::temp_dir().join(format!("kit-test-home-{stage}-XXXXXX"));
        let mut path = CString::new(template.as_os_str().as_bytes())
            .context("a NUL in the temporary directory")?
            .into_bytes_with_nul();
        // SAFETY: mkdtemp replaces the X's in the NUL-terminated buffer, which it does not keep.
        if unsafe { libc::mkdtemp(path.as_mut_ptr().cast()) }.is_null() {
            let error = io::Error::last_os_error();
            return Err(error).with_context(|| format!("creating {}", template.display()));
        }
        path.pop();
        Ok(TempHome(OsString::from_vec(path).into()))
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        // A tree a stage made read-only, as Go's module cache is, takes write permission first.
        let removed = fs::remove_dir_all(&self.0).or_else(|_| {
            writable(&self.0);
            fs::remove_dir_all(&self.0)
        });
        if let Err(error) = removed {
            let _ = writeln!(io::stderr(), "kit: removing {}: {error}", self.0.display());
        }
    }
}

/// Gives the owner write and search permission on `dir` and the directories under it, without
/// following symbolic links.
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = fs::symlink_metadata(dir) else { return };
    if meta.is_dir() {
        let _ =
            fs::set_permissions(dir, fs::Permissions::from_mode(meta.permissions().mode() | 0o700));
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            writable(&entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_alternate_takes_the_name_without_it() {
        // #300: `{,.studio}` is "nothing or .studio", else the stage misses vite.config.ts and
        // `kit pr merge` lets the change through unchecked.
        let set = glob_set(&["frontend/vite{,.studio}.config.ts".to_owned()]).unwrap();
        for file in ["frontend/vite.config.ts", "frontend/vite.studio.config.ts"] {
            assert!(touches(Some(&set), &[file.to_owned()]), "{file}");
        }
    }

    #[test]
    fn stale_runs_are_the_oldest_beyond_keep_and_never_the_current_or_other_names() {
        // Made in this order, a second apart: the folder named in 2099 first, so it is the oldest.
        let dirs: Vec<RunDir> = [
            "20991231-000000",
            "20261029-120000",
            "20261029-120000-2",
            "notes",
            "20261029-1200",
            "20261029-120000-1",
            "20261029-120000-x",
            "1234567\u{e9}-123456",
            "20261029-130000",
            "20261029-120000-10",
        ]
        .iter()
        .zip(1..)
        .map(|(name, secs)| (SystemTime::UNIX_EPOCH + Duration::from_secs(secs), name.to_string()))
        .collect();
        // Five runs, and keep 2 leaves the two made last.
        let removed = stale(&dirs, "20261029-120000-10", 2);
        assert_eq!(removed, ["20991231-000000", "20261029-120000", "20261029-120000-2"]);
        // The current run stays wherever it falls.
        let removed = stale(&dirs, "20261029-120000", 2);
        assert_eq!(removed, ["20991231-000000", "20261029-120000-2"]);
        assert!(stale(&dirs, "20261029-120000-10", 5).is_empty());
    }

    #[test]
    fn prune_leaves_runs_another_run_holds() {
        let base = std::env::temp_dir().join(format!("kit-test-prune-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for name in ["20261029-090000", "20261029-100000", "20261029-110000", "20261029-120000"] {
            fs::create_dir_all(base.join(name)).unwrap();
        }
        fs::create_dir_all(base.join("notes")).unwrap();
        fs::write(base.join("20261029-100000/unit.log"), "x").unwrap();
        // Not kit's run: it holds more than stage logs.
        fs::write(base.join("20261029-090000/backup.tar"), "x").unwrap();
        let held = File::open(base.join("20261029-110000")).unwrap();
        held.lock_shared().unwrap();
        // A folder named in 2099 by a clock that was wrong, made before the others.
        fs::create_dir_all(base.join("20991231-000000")).unwrap();
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        let order = ["20991231-000000", "20261029-090000", "20261029-100000", "20261029-110000"];
        for (name, minutes) in order.iter().chain(&["20261029-120000"]).zip(0..) {
            let when = hour_ago + Duration::from_secs(60 * minutes);
            File::open(base.join(name)).unwrap().set_modified(when).unwrap();
        }
        let lock = dirs_lock(&base).unwrap();
        let (made, _made_held, dirs) = run_dir(&base).unwrap();
        // The two made last stay: this run and 20261029-120000, not the one named in 2099.
        prune(&base, &dirs, &made, 2);
        drop(lock);
        let made = made.file_name().unwrap().to_str().unwrap().to_owned();
        let mut left: Vec<String> = fs::read_dir(&base)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| *name != made)
            .collect();
        left.sort();
        let made_left = base.join(&made).is_dir();
        fs::remove_dir_all(&base).unwrap();
        assert!(made_left);
        let rest = [".kit-dirs.lock", "20261029-090000", "20261029-110000", "20261029-120000"];
        assert_eq!(left, [&rest[..], &["notes"]].concat());
    }

    fn stages(toml: &str) -> TestConfig {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn a_stage_cut_short_or_kept_from_its_slots_is_recorded_as_such() {
        let config = stages(
            "[unit]\ncommand = \"true\"\n[lint]\ncommand = \"true\"\n[e2e]\ncommand = \"true\"\n",
        );
        let picked: Vec<&Stage> = config.stages.iter().collect();
        let cut = |name: &str, recorded| StageResult {
            name: name.into(),
            status: "failed",
            seconds: 0.0,
            log: None,
            note: None,
            recorded: Some(recorded),
            errors: Found::default(),
            via: None,
            targets: Vec::new(),
            ..Default::default()
        };
        let runs = stage_runs(&picked, &[cut("unit", "interrupted"), cut("lint", "error")], None);
        let statuses: Vec<&str> = runs.iter().map(|run| run.status.as_str()).collect();
        assert_eq!(statuses, ["interrupted", "error", "not run"]);
    }

    #[test]
    fn a_commit_during_a_run_keeps_its_pass_only_when_it_keeps_the_code() {
        // Removed when dropped, also after a failed assert.
        let temp = TempHome::new("commit").unwrap();
        let dir = temp.0.clone();
        let git = |args: &[&str]| crate::task::tests::run(&dir, args);
        git(&["init", "-q", "-b", "main"]);
        fs::write(dir.join("a.rs"), "1\n").unwrap();
        git(&["add", "a.rs"]);
        git(&["commit", "-q", "-m", "a"]);
        // A run starts with a new untracked test; while it runs, the files are committed, and
        // with `edit` a.rs changes first. Whether `kit pr merge` takes the pass on the new head.
        let merges = |test: &str, edit: bool| {
            fs::write(dir.join(test), "test\n").unwrap();
            let before = checks::state(&dir, false).unwrap();
            if edit {
                fs::write(dir.join("a.rs"), "2\n").unwrap();
            }
            git(&["add", "-A"]);
            git(&["commit", "-q", "-m", test]);
            let (head, tree, code) = ran_on(before, checks::state(&dir, false).ok());
            let run = checks::Run {
                time: "20261112T120000Z".into(),
                machine: "box".into(),
                project: String::new(),
                worktree: None,
                head,
                tree,
                code,
                selection: checks::Selection { pick: "all".into(), profile: None, base: None },
                required: vec!["unit".into()],
                rules: BTreeMap::new(),
                stages: vec![checks::StageRun {
                    name: "unit".into(),
                    status: "ok".into(),
                    ..checks::StageRun::default()
                }],
            };
            let sha = git(&["rev-parse", "HEAD"]);
            let code = checks::Code::of(&dir, &sha);
            checks::lacking(&[run], &sha, &code, None).is_ok_and(|lacking| lacking.is_empty())
        };
        assert!(merges("a_test.rs", false));
        assert!(!merges("b_test.rs", true));
    }

    #[test]
    fn a_stage_stands_on_a_pass_only_with_the_stages_it_is_tied_to() {
        let stage = |name: &str, needs: &str| format!("[{name}]\ncommand = \"true\"\n{needs}");
        let config = stages(
            &[
                stage("build", ""),
                stage("unit", "needs = [\"build\"]\n"),
                stage("seed", ""),
                stage("e2e", "needs = [\"seed\"]\n"),
                stage("report", "needs = [\"e2e\"]\n"),
                stage("docs", ""),
            ]
            .concat(),
        );
        let picked: Vec<&Stage> = config.stages.iter().collect();
        let names: Vec<&str> = picked.iter().map(|stage| stage.name.as_str()).collect();
        assert_eq!(names, ["build", "unit", "seed", "e2e", "report", "docs"]);
        // The stages that run when `runs` does, the others standing on their passes.
        let tied = |runs: &str| {
            let mut found: Vec<Option<()>> =
                names.iter().map(|name| (*name != runs).then_some(())).collect();
            tie_to_needs(&picked, &mut found);
            let ran = names.iter().zip(&found).filter(|(_, found)| found.is_none());
            ran.map(|(name, _)| *name).collect::<Vec<_>>()
        };
        // unit runs: build, which it needs, runs; the rest stand.
        assert_eq!(tied("unit"), ["build", "unit"]);
        // seed runs: e2e, which needs it, runs, and so does report, which needs e2e.
        assert_eq!(tied("seed"), ["seed", "e2e", "report"]);
        // report runs: e2e, which it needs, runs, and so does seed, which e2e needs.
        assert_eq!(tied("report"), ["seed", "e2e", "report"]);
        // e2e runs: seed and report with it, build, unit and docs stand.
        assert_eq!(tied("e2e"), ["seed", "e2e", "report"]);
        assert_eq!(tied("docs"), ["docs"]);
    }

    #[test]
    fn with_every_stage_manual_a_run_requires_its_whole_profile() {
        let stage = |name, profile| {
            format!("[{name}]\ncommand = \"true\"\nmanual = true\nprofiles = [\"{profile}\"]\n")
        };
        let config = stages(&(stage("unit", "ci") + &stage("e2e", "ci") + &stage("load", "full")));
        assert_eq!(required(&config.stages, Some("ci")), ["unit", "e2e"]);
    }

    #[test]
    fn prune_in_a_shared_folder_leaves_other_worktrees_runs() {
        let shared = std::env::temp_dir().join(format!("kit-test-shared-{}", std::process::id()));
        let _ = fs::remove_dir_all(&shared);
        let dir = |root: &str| own_dir(shared.clone(), true, Path::new(root), "app");
        let (mine, other) = (dir("/dev/app"), dir("/dev/app/.claude/worktrees/t1"));
        for run in ["20261029-090000", "20261029-100000"] {
            fs::create_dir_all(other.join(run)).unwrap();
        }
        fs::create_dir_all(mine.join("20261029-110000")).unwrap();
        prune(&mine, &dirs(&mine).unwrap(), &mine.join("20261029-110000"), 1);
        let left = other.join("20261029-090000").exists() && other.join("20261029-100000").exists();
        fs::remove_dir_all(&shared).unwrap();
        assert!(left);
    }

    #[test]
    fn reuse_worktree_parses_and_isolates_turn_paths() {
        let config = stages(
            r#"
[install]
command = "pnpm install --frozen-lockfile"
reuse = "worktree"

[unit]
command = "pytest"
"#,
        );
        assert_eq!(config.stages[0].reuse, Some(Reuse::Worktree));
        assert_eq!(config.stages[1].reuse, None);
        assert!(
            toml::from_str::<TestConfig>("[bad]\ncommand = \"true\"\nreuse = \"other\"\n").is_err()
        );

        let dir = Path::new("/tmp/turns");
        let base = "repo\0host\0\0tree";
        let install = &config.stages[0];
        let unit = &config.stages[1];
        // Shared stage uses the same turn path across worktrees.
        assert_eq!(
            turn_path(dir, base, unit, Some("wt1")),
            turn_path(dir, base, unit, Some("wt2"))
        );
        // Worktree-local stage isolates turn paths per worktree and skips turns on throwaway (`--on`).
        assert_ne!(
            turn_path(dir, base, install, Some("wt1")),
            turn_path(dir, base, install, Some("wt2"))
        );
        assert_eq!(
            turn_path(dir, base, install, Some("wt1")),
            turn_path(dir, base, install, Some("wt1"))
        );
        assert_eq!(turn_path(dir, base, install, None), None);
    }

    #[test]
    fn split_suggestion_does_not_duplicate_a_needed_stage() {
        let config = stages(
            r#"
[build]
command = "make build"
targets = "make build TARGET={targets}"

[dep]
command = "make dep"

[lint]
command = "make lint"
needs = ["build"]

[unit]
command = "pytest"
targets = "pytest {targets}"

[e2e]
command = "playwright test"
targets = "playwright test {targets}"
needs = ["dep"]

[docs]
command = "make docs"
"#,
        );
        let all = &config.stages;
        let suggest = |argv: &[&str], stage_names: &[&str]| {
            let chosen: Vec<&Stage> =
                all.iter().filter(|stage| stage_names.contains(&stage.name.as_str())).collect();
            let mut whole = Vec::new();
            let mut targeted = Vec::new();
            for stage in with_needs(all, &chosen) {
                if chosen.iter().any(|c| c.name == stage.name)
                    && !needed_by_another(all, &chosen, stage)
                {
                    if stage.targets.is_none() {
                        whole.push(stage.name.as_str());
                    } else {
                        targeted.push(stage.name.as_str());
                    }
                }
            }
            split_suggestion(argv.iter().map(OsString::from), &whole, &targeted)
        };

        // `build` has `targets`, but `lint` needs `build`: only the whole `lint` call is suggested
        // (no separate targeted `build` call that would run `build` twice).
        let msg = suggest(
            &["test", "--stage", "build", "--stage", "lint", "--target", "x.py"],
            &["build", "lint"],
        );
        assert_eq!(msg, "run the whole stage: kit test --stage lint");

        // `build` is needed by `lint`, while `unit` is an independent targeted stage: `build` is
        // omitted from the targeted line so it runs only once as `lint`'s need.
        let msg = suggest(
            &[
                "test", "--stage", "build", "--stage", "lint", "--stage", "unit", "--target",
                "x.py", "--enough", "only x",
            ],
            &["build", "lint", "unit"],
        );
        assert_eq!(
            msg,
            "keep the targets for the other stages and run these whole:\n  \
             kit test --stage unit --target x.py --enough 'only x'\n  \
             kit test --stage lint"
        );

        // `dep` (no `targets`) is needed by `e2e` (has `targets`), and `docs` has no `targets`:
        // `dep` is omitted from both calls and pulled in once by `e2e`.
        let msg = suggest(
            &[
                "test",
                "--stage",
                "dep",
                "--stage",
                "e2e",
                "--stage",
                "docs",
                "--target",
                "a.spec.ts",
            ],
            &["dep", "e2e", "docs"],
        );
        assert_eq!(
            msg,
            "keep the targets for the other stages and run these whole:\n  \
             kit test --stage e2e --target a.spec.ts\n  \
             kit test --stage docs"
        );
    }

    #[test]
    fn list_line_renders_stage_metadata() {
        let config = stages(
            r#"
[install]
command = "pnpm install --frozen-lockfile"
paths = ["package.json"]
reuse = "worktree"

[e2e]
command = "playwright test"
paths = []
needs = ["install"]
profiles = ["full"]
manual = true
targets = "playwright test {targets}"
weight = 2
timeout = 900
home = "temp"
lock = "project"
"#,
        );
        assert_eq!(
            list_line(&config.stages[0]),
            "install: pnpm install --frozen-lockfile; paths: package.json; reuse: worktree"
        );
        assert_eq!(
            list_line(&config.stages[1]),
            "e2e: playwright test; manual; profiles: full; needs: install; paths: []; \
             targets: playwright test {targets}; lock: project; home: temp; weight: 2; timeout: 900s"
        );
    }
}
