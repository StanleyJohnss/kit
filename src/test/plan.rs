//! `kit test --plan`: what a run would do and what it would cost, without running a stage; and
//! the usual duration and branch history a run prints as a stage starts.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::{Args, PORT, Stage, StageResult, default_branch, git, touches, when};
use crate::checks;
use crate::output::{cut, print_json};
use crate::process::{self, End};

/// A stage that usually takes this many seconds or more prints a line as it starts.
pub const LONG: f64 = 30.0;

/// The recent full passes the usual duration is the median of.
const RECENT: usize = 10;

/// The matching files the plan names per stage, and the folders it names for the change.
const NAMED: usize = 3;
const FOLDERS: usize = 6;

/// The lines of a stage's `plan` command the plan shows, each cut to `LINE_CHARS`.
const PLAN_LINES: usize = 10;
const LINE_CHARS: usize = 200;

/// How long a `plan` command may take without `--timeout`.
const PLAN_TIMEOUT: u64 = 60;

/// What `kit test` read before it would start the stages.
pub struct Plan<'a, 'c> {
    pub json: bool,
    pub root: &'a Path,
    pub all: &'a [Stage],
    /// The stages the selection picked, before the stages they need.
    pub chosen: &'a [&'a Stage],
    /// Those with the stages they need, in run order, and the passes that stand for them.
    pub stages: &'a [&'a Stage],
    pub earlier: &'a [Option<StageResult>],
    pub runs: &'a [checks::Run],
    pub code: Option<&'a checks::Code<'c>>,
    pub machine: &'a str,
    pub folder: &'a str,
    /// The base's name, the merge base and the files changed since, relative to the project.
    pub changes: Option<&'a (String, String, Vec<String>)>,
    pub vars: &'a [(&'a str, Option<OsString>)],
    pub args: &'a Args,
}

#[derive(Serialize)]
struct Report<'a> {
    base: Option<&'a str>,
    merge_base: Option<&'a str>,
    files: Option<usize>,
    folders: Vec<Folder>,
    stages: Vec<Line>,
}

/// A top folder of the change, `src/`, or a file at the top.
#[derive(Serialize)]
struct Folder {
    folder: String,
    files: usize,
}

#[derive(Serialize)]
struct Line {
    name: String,
    /// `runs`, `reused`, `carried` or `skipped`.
    action: &'static str,
    /// Why the stage runs or is skipped, where its matches do not say it.
    why: Option<String>,
    /// The first changed files its paths match, and how many they match.
    matched: Vec<String>,
    matches: usize,
    /// The median of its recent full passes on this machine.
    usual_seconds: Option<f64>,
    /// `passed`, `carried`, `failed`, `never` or `unknown` (git cannot tell the code).
    state: &'static str,
    /// Whether that result is on this code; else on older code it carries to.
    on_this_code: bool,
    /// The run of the result the state names: its UTC time, commit and log.
    time: Option<String>,
    head: Option<String>,
    log: Option<PathBuf>,
    targets: Option<String>,
    /// The first lines of its `plan` command.
    plan: Vec<String>,
}

impl Plan<'_, '_> {
    pub fn show(&self) -> Result<()> {
        let files = self.changes.map(|(_, _, files)| &files[..]);
        if self.stages.iter().any(|stage| stage.plan.is_some()) {
            process::catch_signals();
        }
        let mut lines = Vec::new();
        for stage in self.all {
            lines.push(self.line(stage, files)?);
        }
        let report = Report {
            base: self.changes.map(|(base, _, _)| base.as_str()),
            merge_base: self.changes.map(|(_, merge_base, _)| merge_base.as_str()),
            files: files.map(<[String]>::len),
            folders: files.map_or_else(Vec::new, folders),
            stages: lines,
        };
        if self.json {
            return print_json(&report);
        }
        if let Some((base, merge_base, files)) = self.changes {
            match files.len() {
                0 => println!("no changes against {base}"),
                count => {
                    let mut named: Vec<String> = report
                        .folders
                        .iter()
                        .take(FOLDERS)
                        .map(|f| match f.files {
                            1 if !f.folder.ends_with('/') => f.folder.clone(),
                            n => format!("{} {n}", f.folder),
                        })
                        .collect();
                    if report.folders.len() > FOLDERS {
                        named.push(format!("{} more", report.folders.len() - FOLDERS));
                    }
                    let s = if count == 1 { "" } else { "s" };
                    let at = merge_base.get(..12).unwrap_or(merge_base);
                    println!(
                        "{count} file{s} changed since {base} (merge base {at}): {}",
                        named.join(", ")
                    );
                }
            }
        }
        for line in &report.stages {
            println!("{}", text(line));
            for plan in &line.plan {
                println!("  {plan}");
            }
        }
        Ok(())
    }

    fn line(&self, stage: &Stage, files: Option<&[String]>) -> Result<Line> {
        let at = self.stages.iter().position(|picked| picked.name == stage.name);
        let found = at.and_then(|at| self.earlier[at].as_ref());
        let action = match (at, found) {
            (None, _) => "skipped",
            (Some(_), None) => "runs",
            (Some(_), Some(result)) => result.status,
        };
        let set = stage.paths.0.as_ref().map(|(_, set)| set);
        let matched: Vec<&String> = match (files, set) {
            (Some(files), Some(set)) => {
                files.iter().filter(|file| touches(Some(set), std::slice::from_ref(file))).collect()
            }
            _ => Vec::new(),
        };
        let mut line = Line {
            name: stage.name.clone(),
            action,
            why: self.why(stage, at.is_some()),
            matched: matched.iter().take(NAMED).map(|file| (*file).clone()).collect(),
            matches: matched.len(),
            usual_seconds: usual(self.runs, self.machine, self.folder, &stage.name),
            state: "unknown",
            on_this_code: false,
            time: None,
            head: None,
            log: None,
            targets: stage.targets.clone(),
            plan: Vec::new(),
        };
        if let Some(code) = self.code {
            let paths = stage.paths.0.as_ref().map(|(patterns, _)| &patterns[..]);
            let name = (self.folder, stage.name.as_str());
            let last = checks::last(self.runs, code, self.machine, name, (&stage.def(), paths));
            line.state = "never";
            if let Some(last) = last {
                let (state, via) = match last.stage.status.as_str() {
                    // A pass this code stood on keeps the kind of the pass it came from.
                    "ok" => match last.via() {
                        via if via.kind == "reused" => ("passed", via),
                        via => ("carried", via),
                    },
                    _ => (
                        "failed",
                        checks::Via {
                            kind: String::new(),
                            time: last.run.time.clone(),
                            head: last.run.head.clone(),
                            log: last.stage.log.clone(),
                        },
                    ),
                };
                line.state = state;
                line.on_this_code = last.same;
                line.time = Some(via.time);
                line.head = Some(via.head);
                line.log = via.log;
            }
        }
        // A pass stands for it, but the run runs it anyway.
        if action == "runs" && matches!(line.state, "passed" | "carried") {
            let why = match self.args.force {
                true => "--force",
                false => "tied by needs to a stage that runs",
            };
            line.why = Some(line.why.map_or(why.to_owned(), |first| format!("{first}, {why}")));
        }
        if action == "runs"
            && let Some(command) = &stage.plan
        {
            line.plan = self.dry_run(stage, command)?;
        }
        Ok(line)
    }

    /// Why the stage runs or is skipped, where the files it matches do not say it.
    fn why(&self, stage: &Stage, picked: bool) -> Option<String> {
        let args = self.args;
        let chosen = self.chosen.iter().any(|chosen| chosen.name == stage.name);
        let paths = stage.paths.0.as_ref().map(|(patterns, _)| patterns);
        if chosen {
            return match () {
                _ if args.changed && paths.is_none() => Some("any change picks it".to_owned()),
                _ if args.rerun_failed => Some("failed or skipped earlier".to_owned()),
                _ => None,
            };
        }
        if picked {
            let needer = self.stages.iter().find(|other| other.needs.contains(&stage.name));
            return needer.map(|other| format!("needed by {}", other.name));
        }
        let listed = |profile: &String| stage.profiles.contains(profile);
        Some(match &args.profile {
            Some(profile) if !listed(profile) => format!("not in profile {profile}"),
            None if stage.manual => "manual: only a --profile that lists it runs it".to_owned(),
            _ if args.changed && paths.is_some_and(Vec::is_empty) => {
                "paths = []: only --all runs it".to_owned()
            }
            _ if args.changed => "no file under its paths changed".to_owned(),
            _ => "did not fail in the last runs".to_owned(),
        })
    }

    /// The first lines the stage's `plan` command prints, at the project root with the
    /// variables the stage would get, and its env without `{port}`.
    fn dry_run(&self, stage: &Stage, command: &str) -> Result<Vec<String>> {
        let name = format!("kit-plan-{}-{}.log", std::process::id(), stage.name);
        let out = std::env::temp_dir().join(name);
        let file = File::create(&out).with_context(|| format!("creating {}", out.display()))?;
        let mut sh = Command::new("sh");
        for (name, value) in self.vars {
            match value {
                Some(value) => sh.env(name, value),
                None => sh.env_remove(name),
            };
        }
        for (name, value) in stage.env.iter().filter(|(_, value)| !value.contains(PORT)) {
            sh.env(name, value);
        }
        sh.args(["-c", command]).current_dir(self.root).stdin(Stdio::null());
        sh.stdout(file.try_clone()?).stderr(file);
        process::own_group(&mut sh);
        let timeout = Duration::from_secs(self.args.timeout.unwrap_or(PLAN_TIMEOUT));
        let started = Instant::now();
        let finished = match sh.spawn() {
            Ok(mut child) => {
                process::finish(&mut child, started, started + timeout, process::Stop::Grace)
            }
            Err(error) => Err(error).context("starting sh"),
        };
        let text = fs::read(&out).unwrap_or_default();
        let _ = fs::remove_file(&out);
        let (end, status, _) = finished?;
        let text = String::from_utf8_lossy(&text);
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(PLAN_LINES)
            .map(|line| cut(line, LINE_CHARS))
            .collect();
        match end {
            End::Interrupted => bail!("interrupted"),
            End::TimedOut => {
                lines.push(format!("kit: plan timed out after {}s", timeout.as_secs()))
            }
            End::Exited if !status.success() => {
                let how = match status.code() {
                    Some(code) => format!("exit {code}"),
                    None => format!("{status}"),
                };
                lines.push(format!("kit: plan ended with {how}"));
            }
            End::Exited => {}
        }
        Ok(lines)
    }
}

/// The plan's line for a stage.
fn text(line: &Line) -> String {
    let action = match line.action {
        "reused" => "reuses its pass",
        "carried" => "carries its pass",
        action => action,
    };
    let mut parts = vec![format!("{}: {action}", line.name)];
    parts.extend(line.why.clone());
    if line.matches > 0 {
        let mut named = line.matched.join(", ");
        if line.matches > line.matched.len() {
            named.push_str(&format!(" and {} more", line.matches - line.matched.len()));
        }
        parts.push(format!("matches {named}"));
    }
    parts.push(match line.usual_seconds {
        Some(secs) => format!("usually {}", duration(secs)),
        None => "no history".to_owned(),
    });
    let at = line.time.as_deref().map(when).unwrap_or_default();
    let head = line.head.as_deref().map(|head| head.get(..7).unwrap_or(head)).unwrap_or_default();
    let log = line.log.as_ref().map_or(String::new(), |log| format!(" (log {})", log.display()));
    parts.push(match line.state {
        "passed" => format!("passed at {at} on this code{log}"),
        "carried" => {
            format!("passed on {head} at {at}; nothing under its paths changed since{log}")
        }
        "failed" if line.on_this_code => format!("failed at {at} on this code{log}"),
        "failed" => format!("failed on {head} at {at}{log}"),
        "never" => "never ran on this code".to_owned(),
        _ => "code unknown".to_owned(),
    });
    if let Some(targets) = &line.targets {
        parts.push(format!("takes targets: {targets}"));
    }
    parts.join("; ")
}

/// The change's top folders, `src/` for `src/a.rs`, and its files at the top, most files first.
fn folders(files: &[String]) -> Vec<Folder> {
    let mut counts: Vec<Folder> = Vec::new();
    for file in files {
        let folder = match file.split_once('/') {
            Some((top, _)) => format!("{top}/"),
            None => file.clone(),
        };
        match counts.iter_mut().find(|known| known.folder == folder) {
            Some(known) => known.files += 1,
            None => counts.push(Folder { folder, files: 1 }),
        }
    }
    counts.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.folder.cmp(&b.folder)));
    counts
}

/// The median seconds of the stage's last `RECENT` passes that ran on `machine`, in the
/// project's folder `folder`; None without one.
pub fn usual(runs: &[checks::Run], machine: &str, folder: &str, name: &str) -> Option<f64> {
    let mut seconds: Vec<f64> = runs
        .iter()
        .rev()
        .filter(|run| run.machine == machine && run.project == folder)
        .flat_map(|run| run.stages.iter().rev())
        .filter(|stage| {
            stage.name == name && stage.status == "ok" && stage.via.is_none() && stage.seconds > 0.0
        })
        .map(|stage| stage.seconds)
        .take(RECENT)
        .collect();
    seconds.sort_by(f64::total_cmp);
    let mid = seconds.len() / 2;
    match seconds.len() {
        0 => None,
        len if len % 2 == 1 => Some(seconds[mid]),
        _ => Some((seconds[mid - 1] + seconds[mid]) / 2.0),
    }
}

/// `under 1 s`, `41 s`, `11 min`, `1 h 5 min`.
pub fn duration(secs: f64) -> String {
    let secs = secs.round() as u64;
    let mins = (secs + 30) / 60;
    match secs {
        0 => "under 1 s".to_owned(),
        1..60 => format!("{secs} s"),
        60..3600 => format!("{mins} min"),
        _ => format!("{} h {} min", mins / 60, mins % 60),
    }
}

/// The commits of this branch: those since `base`, the merge base `--changed` diffed against,
/// or else the merge base with origin's default branch; None on that branch itself or when git
/// cannot tell.
pub fn branch(root: &Path, base: Option<&str>) -> Option<HashSet<String>> {
    let base = match base {
        Some(base) => base.to_owned(),
        None => {
            let name = default_branch(root).ok()?;
            git(root, &["merge-base", "HEAD", &name]).ok()?.trim().to_owned()
        }
    };
    let list = git(root, &["rev-list", "--max-count=1000", &format!("{base}..HEAD")]).ok()?;
    let heads: HashSet<String> = list.lines().map(str::to_owned).collect();
    (!heads.is_empty()).then_some(heads)
}

/// For a stage that takes targets and ran fully on the commits `heads` of this branch, in the
/// project's folder `folder`: how often since when, and the targets command to check a fix.
pub fn ran_fully(
    runs: &[checks::Run],
    folder: &str,
    stage: &Stage,
    heads: &HashSet<String>,
) -> Option<String> {
    let targets = stage.targets.as_deref()?;
    let full = |run: &&checks::Run| {
        run.project == folder
            && heads.contains(&run.head)
            && run.stages.iter().any(|ran| {
                ran.name == stage.name
                    && ran.via.is_none()
                    && ["ok", "failed", "error"].contains(&ran.status.as_str())
            })
    };
    let ran: Vec<&checks::Run> = runs.iter().filter(full).collect();
    let first = when(&ran.first()?.time);
    let times = match ran.len() {
        1 => format!("once on this branch, at {first}"),
        count => format!("{count} times on this branch since {first}"),
    };
    let name = &stage.name;
    Some(format!(
        "{name} ran fully {times}; to check a fix, run only its failed targets: {targets}"
    ))
}
