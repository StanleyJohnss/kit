//! `kit test --plan`: what a run would do and what it would cost, without running a stage; and
//! the usual duration and branch history a run prints as a stage starts.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{self, ErrorKind, PipeReader, Read};
use std::os::fd::AsRawFd;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use super::remote::Host;
use super::{
    Args, PORT, Stage, StageResult, default_branch, git, shown, stood_note, touches, when,
};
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

/// The bytes of a line kit keeps until its end; the rest of a longer line is dropped.
const LINE_BYTES: usize = 4 * LINE_CHARS;

/// How long a `plan` command may take without `--timeout`.
const PLAN_TIMEOUT: u64 = 60;

/// How many `plan` commands run at once without `--jobs`.
const PLAN_JOBS: u64 = 4;

/// The reads of a pipe kit still makes after a plan's leader exited and its group was swept:
/// what a helper outside the group keeps writing is not waited for.
const DRAIN_READS: usize = 64;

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
    /// The host of `--on`, which may refuse a stage.
    pub host: Option<&'a Host>,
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
    /// `runs`, `reused`, `carried`, `skipped`, or `blocked` when the host of `--on` refuses it.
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
    /// The targets of that result when it was a pass on targets; empty for a full run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    passed_targets: Vec<String>,
    /// What a run says of that pass when it stands on it.
    #[serde(skip)]
    note: Option<String>,
    targets: Option<String>,
    /// The first lines of its `plan` command.
    plan: Vec<String>,
}

impl Plan<'_, '_> {
    pub fn show(&self) -> Result<()> {
        let files = self.changes.map(|(_, _, files)| &files[..]);
        let mut lines: Vec<Line> = self.all.iter().map(|stage| self.line(stage, files)).collect();
        // A stage the host refuses makes a run exit 2 before any stage starts, so none runs.
        if let Some(refused) = lines.iter().find(|line| line.action == "blocked") {
            let why =
                format!("{} is blocked, so a run exits 2 before any stage starts", refused.name);
            for line in &mut lines {
                if matches!(line.action, "runs" | "reused" | "carried") {
                    (line.action, line.why) = ("blocked", Some(why.clone()));
                }
            }
        }
        // The stages a run would run, with their plan commands.
        let planned: Vec<usize> = (self.all.iter().zip(&lines).enumerate())
            .filter(|(_, (stage, line))| stage.plan.is_some() && line.action == "runs")
            .map(|(index, _)| index)
            .collect();
        if !planned.is_empty() {
            process::catch_signals();
        }
        for (index, plan) in self.dry_runs(&planned) {
            lines[index].plan = match plan {
                Ok(plan) => plan,
                Err(error) => vec![format!("kit: plan failed: {error:#}")],
            };
        }
        if process::interrupted() != 0 {
            bail!("interrupted");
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

    /// The output of the `plan` commands of the stages `all[index]` for each index, up to
    /// `--jobs` at once, 4 by default, and those of the stages with a `lock` one at a time. Each
    /// is spawned on the worker thread that waits for it, so that it dies with kit.
    fn dry_runs(&self, planned: &[usize]) -> Vec<(usize, Result<Vec<String>>)> {
        let timeout = Duration::from_secs(self.args.timeout.unwrap_or(PLAN_TIMEOUT));
        let (root, vars) = (self.root, self.vars);
        // What a worker takes at once: a stage, or every stage with a lock, in turn.
        let (locked, free): (Vec<usize>, Vec<usize>) =
            planned.iter().partition(|&&index| self.all[index].lock.is_some());
        let mut units: Vec<Vec<usize>> = free.into_iter().map(|index| vec![index]).collect();
        if !locked.is_empty() {
            units.insert(0, locked);
        }
        let jobs = (self.args.jobs.unwrap_or(PLAN_JOBS) as usize).min(units.len());
        let queue = Mutex::new(units.into_iter());
        let done = Mutex::new(Vec::new());
        thread::scope(|scope| {
            for _ in 0..jobs {
                scope.spawn(|| {
                    loop {
                        let Some(unit) = queue.lock().ok().and_then(|mut queue| queue.next())
                        else {
                            return;
                        };
                        for index in unit {
                            if process::interrupted() != 0 {
                                return;
                            }
                            let stage = &self.all[index];
                            let command = stage.plan.as_deref().unwrap_or_default();
                            let run = || dry_run(root, vars, timeout, stage, command);
                            let plan = panic::catch_unwind(AssertUnwindSafe(run))
                                .unwrap_or_else(|_| Err(anyhow!("its thread panicked")));
                            if let Ok(mut done) = done.lock() {
                                done.push((index, plan));
                            }
                        }
                    }
                });
            }
        });
        done.into_inner().unwrap_or_default()
    }

    fn line(&self, stage: &Stage, files: Option<&[String]>) -> Line {
        let at = self.stages.iter().position(|picked| picked.name == stage.name);
        // As the run would run it, with its targets.
        let stage = at.map_or(stage, |at| self.stages[at]);
        let found = at.and_then(|at| self.earlier[at].as_ref());
        // A stage the host refuses makes a run exit 2 before any stage starts.
        let refused = self
            .host
            .filter(|_| at.is_some())
            .and_then(|host| host.check(std::slice::from_ref(&stage)).err());
        let action = match (at, found) {
            _ if refused.is_some() => "blocked",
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
        let why = match refused {
            Some(error) => {
                let error = error.to_string();
                let prefix = format!("stage {}: ", stage.name);
                let error = error.strip_prefix(&prefix).unwrap_or(&error);
                Some(format!("{error}, so a run exits 2"))
            }
            None => self.why(stage, at.is_some()),
        };
        let mut line = Line {
            name: stage.name.clone(),
            action,
            why,
            matched: matched.iter().take(NAMED).map(|file| (*file).clone()).collect(),
            matches: matched.len(),
            usual_seconds: usual(self.runs, self.machine, self.folder, &stage.name),
            state: "unknown",
            on_this_code: false,
            time: None,
            head: None,
            log: None,
            passed_targets: Vec::new(),
            note: None,
            targets: stage.targets.clone(),
            plan: Vec::new(),
        };
        if let Some(code) = self.code {
            line.state = "never";
            // The pass a run stands on, which `earlier` found already; else the newest result.
            // A pass this code stood on keeps the kind of the pass it came from; a pass on
            // targets is one on the same targets.
            let stood = found.and_then(|result| result.via.clone());
            let last = match stood {
                Some(via) => Some(Ok(via)),
                None => {
                    let paths = stage.paths.0.as_ref().map(|(patterns, _)| &patterns[..]);
                    let name = (self.folder, stage.name.as_str());
                    let def = (&*stage.def(), paths);
                    let last =
                        checks::last(self.runs, code, self.machine, name, def, &stage.picked);
                    last.map(|last| match last.stage.status.as_str() {
                        "ok" | "targeted" => Ok(last.via()),
                        _ => Err(last),
                    })
                }
            };
            match last {
                Some(Ok(via)) => {
                    line.on_this_code = via.kind == "reused";
                    line.state = if line.on_this_code { "passed" } else { "carried" };
                    line.note = Some(stood_note(&via));
                    (line.time, line.head, line.log) = (Some(via.time), Some(via.head), via.log);
                    line.passed_targets = via.targets;
                }
                Some(Err(failed)) => {
                    line.state = "failed";
                    line.on_this_code = failed.same;
                    line.time = Some(failed.run.time.clone());
                    line.head = Some(failed.run.head.clone());
                    line.log = failed.stage.log.clone();
                }
                None => {}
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
        line
    }

    /// Why the stage runs or is skipped, where the files it matches do not say it.
    fn why(&self, stage: &Stage, picked: bool) -> Option<String> {
        let args = self.args;
        let chosen = self.chosen.iter().any(|chosen| chosen.name == stage.name);
        let paths = stage.paths.0.as_ref().map(|(patterns, _)| patterns);
        if chosen {
            return match () {
                _ if !stage.picked.is_empty() => Some(format!("on {}", shown(&stage.picked))),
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
            _ if !args.stage.is_empty() => "not named by --stage".to_owned(),
            None if stage.manual => "manual: only a --profile that lists it runs it".to_owned(),
            _ if args.changed && paths.is_some_and(Vec::is_empty) => {
                "paths = []: only --all runs it".to_owned()
            }
            _ if args.changed && paths.is_none() => "no file changed".to_owned(),
            _ if args.changed => "no file under its paths changed".to_owned(),
            _ => "did not fail in the last runs".to_owned(),
        })
    }
}

/// The first lines the stage's `plan` command prints, at the project root with the variables
/// the stage would get and its env without `{port}`, read from a pipe: kit keeps the first
/// `PLAN_LINES` and drops the rest, but reads to the end, so the command's exit shows. The read
/// ends when the pipe does, or when the command's shell exits: what it left in its group then
/// goes, and only what is in the pipe already is read, so a helper of its own that keeps the
/// pipe open does not hold the plan. On a timeout or a signal the group gets SIGINT, SIGTERM
/// and SIGKILL, as a stage does.
fn dry_run(
    root: &Path,
    vars: &[(&str, Option<OsString>)],
    timeout: Duration,
    stage: &Stage,
    command: &str,
) -> Result<Vec<String>> {
    let mut sh = Command::new("sh");
    for (name, value) in vars {
        match value {
            Some(value) => sh.env(name, value),
            None => sh.env_remove(name),
        };
    }
    for (name, value) in stage.env.iter().filter(|(_, value)| !value.contains(PORT)) {
        sh.env(name, value);
    }
    let (mut reader, writer) = io::pipe().context("making a pipe")?;
    sh.args(["-c", command]).current_dir(root).stdin(Stdio::null());
    sh.stdout(writer.try_clone()?).stderr(writer);
    process::own_group(&mut sh);
    let started = Instant::now();
    let deadline = started + timeout;
    let spawned = sh.spawn();
    // Its copies of the pipe's writing end, so the read sees the output end.
    drop(sh);
    let mut child = spawned.context("starting sh")?;
    let pid = child.id() as libc::pid_t;
    let mut lines = Lines::default();
    let read = lines.read(&mut reader, deadline, || process::exited(pid).unwrap_or(true));
    // At the end of the output the command gets until the deadline to exit; once its shell
    // exited, it is done; else it ends now.
    let until = match read {
        Ok(ReadEnd::End | ReadEnd::Exited) => deadline,
        _ => Instant::now(),
    };
    let (end, status, _) = process::finish(&mut child, started, until, process::Stop::Grace)?;
    if let Ok(ReadEnd::Exited) = read {
        lines.drain(&mut reader);
    }
    read?;
    let mut lines = lines.lines;
    match end {
        End::Interrupted => bail!("interrupted"),
        End::TimedOut => lines.push(format!("kit: plan timed out after {}s", timeout.as_secs())),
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

/// The first `PLAN_LINES` lines that are not blank, each cut to `LINE_CHARS`.
#[derive(Default)]
struct Lines {
    lines: Vec<String>,
    /// The line read so far, up to `LINE_BYTES`.
    partial: Vec<u8>,
}

/// How `Lines::read` stopped.
enum ReadEnd {
    /// The pipe ended.
    End,
    /// The command's shell exited with the pipe still open.
    Exited,
    /// The deadline passed or kit got a signal.
    Cut,
}

impl Lines {
    /// Reads `reader` until its end, until `exited` says the command's shell exited, or until
    /// `deadline` passes or kit gets a signal.
    fn read(
        &mut self,
        reader: &mut PipeReader,
        deadline: Instant,
        exited: impl Fn() -> bool,
    ) -> Result<ReadEnd> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || process::interrupted() != 0 {
                return Ok(ReadEnd::Cut);
            }
            let wait = left.min(Duration::from_millis(100));
            match self.read_some(reader, wait)? {
                Some(false) => {
                    self.end_line();
                    return Ok(ReadEnd::End);
                }
                _ if exited() => return Ok(ReadEnd::Exited),
                _ => {}
            }
        }
    }

    /// Reads what `reader` holds within `wait`: Some(true) when it read bytes, Some(false) at
    /// the pipe's end, None when nothing came.
    fn read_some(&mut self, reader: &mut PipeReader, wait: Duration) -> Result<Option<bool>> {
        let mut buffer = [0; 8192];
        let mut poll = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let wait = wait.as_millis() as libc::c_int;
        // SAFETY: poll writes only into `poll`, which outlives the call.
        if unsafe { libc::poll(&mut poll, 1, wait) } <= 0 {
            return Ok(None);
        }
        match reader.read(&mut buffer) {
            Ok(0) => Ok(Some(false)),
            Ok(read) => {
                self.add(&buffer[..read]);
                Ok(Some(true))
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => Ok(None),
            Err(error) => Err(error).context("reading the plan's output"),
        }
    }

    /// Reads what the pipe holds now, after the command's group has gone, up to `DRAIN_READS`
    /// reads.
    fn drain(&mut self, reader: &mut PipeReader) {
        for _ in 0..DRAIN_READS {
            if !matches!(self.read_some(reader, Duration::ZERO), Ok(Some(true))) {
                break;
            }
        }
        self.end_line();
    }

    fn add(&mut self, mut bytes: &[u8]) {
        while self.lines.len() < PLAN_LINES && !bytes.is_empty() {
            let (part, rest, ended) = match bytes.iter().position(|&byte| byte == b'\n') {
                Some(at) => (&bytes[..at], &bytes[at + 1..], true),
                None => (bytes, &[][..], false),
            };
            let room = LINE_BYTES.saturating_sub(self.partial.len());
            self.partial.extend_from_slice(&part[..part.len().min(room)]);
            if ended {
                self.end_line();
            }
            bytes = rest;
        }
    }

    fn end_line(&mut self) {
        let text = String::from_utf8_lossy(&self.partial);
        let text = text.trim_end_matches('\r');
        if self.lines.len() < PLAN_LINES && !text.trim().is_empty() {
            self.lines.push(cut(text, LINE_CHARS));
        }
        self.partial.clear();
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
        "passed" | "carried" => format!("{}{log}", line.note.as_deref().unwrap_or_default()),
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

/// The median seconds of the stage's last `RECENT` full passes that ran on `machine`, in the
/// project's folder `folder`; None without one. A pass on targets is `targeted`, not `ok`.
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
    match (secs, mins) {
        (0, _) => "under 1 s".to_owned(),
        (1..60, _) => format!("{secs} s"),
        // On the rounded minutes, so 59 min 40 s is `1 h 0 min`.
        (_, ..60) => format!("{mins} min"),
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

/// For a stage that takes targets and ran fully, with its current definition, on the commits
/// `heads` of this branch, in the project's folder `folder`: how often since when, and the
/// command that checks a fix on its targets. Runs on targets do not count.
pub fn ran_fully(
    runs: &[checks::Run],
    folder: &str,
    stage: &Stage,
    heads: &HashSet<String>,
) -> Option<String> {
    // A run on targets needs no hint to pass them.
    stage.targets.as_ref().filter(|_| stage.picked.is_empty())?;
    let def = stage.def();
    let full = |run: &&checks::Run| {
        run.project == folder
            && heads.contains(&run.head)
            && run.stages.iter().any(|ran| {
                ran.name == stage.name
                    && ran.via.is_none()
                    && ran.targets.is_empty()
                    && ran.def.as_deref() == Some(def.as_str())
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
        "{name} ran fully {times}; to check a fix, pass its targets: kit test --stage {name} --target T"
    ))
}
