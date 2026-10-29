//! `kit test`: runs the test stages from `kit.toml`, picked by the files a change touches, each
//! in its own process group under the machine's test slots, with a log per stage.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::output::{print_json, usage};
use crate::project::{default_out, state_dir, words};
use crate::slot;

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("pick").required(true).args(["changed", "all", "rerun_failed"]))]
pub struct Args {
    /// Run the stages whose paths match the files changed since the merge base with origin's
    /// default branch, uncommitted and untracked files included.
    #[arg(long)]
    changed: bool,
    /// Run every stage.
    #[arg(long)]
    all: bool,
    /// Run the stages that failed in this worktree's last run.
    #[arg(long)]
    rerun_failed: bool,
    /// Only the stages of this profile.
    #[arg(long)]
    profile: Option<String>,
    /// Compare with REF instead of origin's default branch.
    #[arg(long, value_name = "REF")]
    base: Option<String>,
    /// Run the remaining stages after a failure.
    #[arg(long)]
    keep_going: bool,
    /// The directory for the runs' logs [default: test/ in kit's output directory].
    #[arg(long)]
    out: Option<PathBuf>,
    /// Seconds a stage may wait for its slots, and then seconds it may run.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// `[test.NAME]` in kit.toml: the stages in the order of the file.
#[derive(Debug, Default)]
pub struct TestConfig {
    stages: Vec<Stage>,
}

#[derive(Debug, Deserialize)]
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
                    if stage.weight == 0 {
                        return Err(de::Error::custom(format!("stage {name}: weight is 0")));
                    }
                    stages.push(Stage { name, ..stage });
                }
                Ok(TestConfig { stages })
            }
        }
        deserializer.deserialize_map(Stages)
    }
}

/// A stage's path globs, relative to the project root; None when the stage sets none.
#[derive(Debug, Default)]
struct Globs(Option<GlobSet>);

impl<'de> Deserialize<'de> for Globs {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Globs, D::Error> {
        let mut set = GlobSetBuilder::new();
        for pattern in Vec::<String>::deserialize(deserializer)? {
            // `*` stays within a directory, as in .gitignore; `**` crosses them.
            let glob = GlobBuilder::new(&pattern).literal_separator(true).build();
            set.add(glob.map_err(de::Error::custom)?);
        }
        set.build().map(|set| Globs(Some(set))).map_err(de::Error::custom)
    }
}

impl Globs {
    fn matches(&self, files: &[String]) -> bool {
        match &self.0 {
            Some(set) => files.iter().any(|file| set.is_match(file)),
            None => !files.is_empty(),
        }
    }
}

#[derive(Serialize)]
struct Report {
    run: Option<PathBuf>,
    stages: Vec<StageResult>,
}

#[derive(Serialize)]
struct StageResult {
    name: String,
    /// ok, failed or skipped: not run after a failure without `--keep-going`.
    status: &'static str,
    seconds: f64,
    log: Option<PathBuf>,
    note: Option<String>,
}

/// What `--rerun-failed` reads: a worktree's last run and the stages that failed or were
/// skipped in its runs and have not passed since.
#[derive(Serialize, Deserialize)]
struct LastRun {
    root: PathBuf,
    run: PathBuf,
    failed: Vec<String>,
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
    let earlier = fs::read_to_string(state)
        .ok()
        .and_then(|text| serde_json::from_str::<LastRun>(&text).ok())
        .filter(|last| last.root == root)
        .map_or_else(Vec::new, |last| last.failed);
    let failed = all
        .iter()
        .map(|stage| &stage.name)
        .filter(|&name| match results.iter().find(|result| result.name == *name) {
            Some(result) => result.status != "ok",
            None => earlier.contains(name),
        })
        .cloned()
        .collect();
    let last = LastRun { root: root.to_owned(), run: run.to_owned(), failed };
    let temp = state.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_string(&last)?)?;
    fs::rename(&temp, state)
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let project = ctx.project.as_ref().ok_or_else(|| {
        usage("kit test needs a project: a git checkout or a directory with kit.toml")
    })?;
    if args.base.is_some() && !args.changed {
        return Err(usage("--base goes with --changed"));
    }
    if args.changed && !project.git {
        return Err(usage("--changed needs a git checkout"));
    }
    let root = &project.root;
    let all = &project.config.test.stages;
    if all.is_empty() {
        return Err(usage(format!("{}: no [test.NAME] stages", root.join("kit.toml").display())));
    }
    let mut stages: Vec<&Stage> = match &args.profile {
        Some(profile) => all.iter().filter(|stage| stage.profiles.contains(profile)).collect(),
        None => all.iter().collect(),
    };
    if let Some(profile) = &args.profile
        && stages.is_empty()
    {
        return Err(usage(format!("no stage has the profile {profile}")));
    }
    let state = state_dir()?.join("test").join(format!("{}.json", words(&root.to_string_lossy())));
    let nothing = |message: String| {
        if ctx.json {
            print_json(&Report { run: None, stages: Vec::new() })
        } else {
            println!("{message}");
            Ok(())
        }
    };
    if args.changed {
        let (base, files) = changed(root, args.base.as_deref())?;
        if files.is_empty() {
            return nothing(format!("no changes against {base}"));
        }
        stages.retain(|stage| stage.paths.matches(&files));
        if stages.is_empty() {
            return nothing(format!("no stage matches the {} files changed", files.len()));
        }
    } else if args.rerun_failed {
        let text = fs::read_to_string(&state)
            .map_err(|_| usage("no earlier run of kit test in this worktree"))?;
        let last: LastRun =
            serde_json::from_str(&text).with_context(|| format!("reading {}", state.display()))?;
        // Another worktree whose path gives the same file name.
        if last.root != *root {
            return Err(usage("no earlier run of kit test in this worktree"));
        }
        stages.retain(|stage| last.failed.contains(&stage.name));
        if stages.is_empty() {
            return nothing(format!("nothing to rerun after {}", last.run.display()));
        }
    }

    let base = match &args.out {
        Some(dir) => dir.clone(),
        None => default_out(Some(project), "test")?,
    };
    let dir = run_dir(&base)?;
    let timeout = Duration::from_secs(args.timeout);
    let started = Instant::now();
    let mut results = Vec::new();
    let mut stop = false;
    for stage in stages {
        let result = if stop {
            StageResult {
                name: stage.name.clone(),
                status: "skipped",
                seconds: 0.0,
                log: None,
                note: None,
            }
        } else {
            run_stage(stage, root, &dir.join(format!("{}.log", stage.name)), timeout)?
        };
        stop |= result.status == "failed" && !args.keep_going;
        if !ctx.json {
            print_stage(&result);
        }
        results.push(result);
    }

    let failed: Vec<String> = results
        .iter()
        .filter(|result| result.status == "failed")
        .map(|result| result.name.clone())
        .collect();
    record(&state, root, &dir, all, &results)
        .with_context(|| format!("writing {}", state.display()))?;
    let count = |status| results.iter().filter(|result| result.status == status).count();
    let (ok, skipped) = (count("ok"), count("skipped"));
    let seconds = started.elapsed().as_secs_f64();
    if ctx.json {
        print_json(&Report { run: Some(dir), stages: results })?;
    } else {
        let skipped = if skipped > 0 { format!(", {skipped} skipped") } else { String::new() };
        let summary = format!("{ok} ok, {} failed{skipped} in {seconds:.1}s", failed.len());
        println!("{summary}, logs in {}", dir.display());
    }
    if !failed.is_empty() {
        bail!("failed: {}", failed.join(", "));
    }
    Ok(())
}

fn print_stage(result: &StageResult) {
    let mut line = match &result.log {
        Some(log) => {
            let status = if result.status == "ok" { "ok" } else { "FAILED" };
            format!("{} {status} {:.1}s {}", result.name, result.seconds, log.display())
        }
        None => format!("{} skipped", result.name),
    };
    if let Some(note) = &result.note {
        line.push_str("  ");
        line.push_str(note);
    }
    println!("{line}");
    let _ = io::stdout().flush();
}

/// A new directory for this run's logs, named by the local time.
fn run_dir(base: &Path) -> Result<PathBuf> {
    fs::create_dir_all(base).with_context(|| format!("creating {}", base.display()))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    // SAFETY: localtime_r reads `now` and writes only into `tm`.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(now as libc::time_t), &mut tm);
        tm
    };
    let stamp = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    for n in 1.. {
        let dir = match n {
            1 => base.join(&stamp),
            n => base.join(format!("{stamp}-{n}")),
        };
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
        }
    }
    unreachable!()
}

/// The base and the files changed against its merge base with HEAD: commits, staged and
/// unstaged changes (both names of a rename) and untracked files, relative to the root.
fn changed(root: &Path, base: Option<&str>) -> Result<(String, Vec<String>)> {
    let base = match base {
        Some(base) => base.to_owned(),
        None => default_branch(root)?,
    };
    let merge_base = git(root, &["merge-base", "HEAD", &base])
        .map_err(|error| usage(format!("no merge base with {base}: {error:#}")))?;
    let diff = git(root, &["diff", "--name-only", "--no-renames", "-z", merge_base.trim()])?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut files: Vec<String> = [diff, untracked]
        .iter()
        .flat_map(|list| list.split('\0'))
        .filter(|file| !file.is_empty())
        .map(str::to_owned)
        .collect();
    files.sort();
    files.dedup();
    Ok((base, files))
}

/// origin's default branch: `origin/HEAD`, which a clone sets, else origin/main or master.
fn default_branch(root: &Path) -> Result<String> {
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

/// Runs one stage under its slots with its output in `log`, and ends its whole process group.
fn run_stage(stage: &Stage, root: &Path, log: &Path, timeout: Duration) -> Result<StageResult> {
    let result = |status, seconds, note| StageResult {
        name: stage.name.clone(),
        status,
        seconds,
        log: Some(log.to_owned()),
        note,
    };
    let file = File::create(log).with_context(|| format!("creating {}", log.display()))?;
    let _slots = match slot::test(stage.weight, timeout) {
        Ok(slots) => slots,
        Err(error) if error.is::<slot::Busy>() => {
            let _ = writeln!(&file, "kit: {error:#}");
            return Ok(result("failed", 0.0, Some(format!("{error:#}"))));
        }
        Err(error) => return Err(error),
    };
    let started = Instant::now();
    let signals = Signals::catch();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(&stage.command)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .process_group(0)
        .spawn()
        .context("starting sh")?;
    let pid = child.id() as libc::pid_t;
    let end = wait(pid, started + timeout)?;
    let mut status = None;
    if !matches!(end, End::Exited) {
        // The whole group gets SIGTERM and 5 s for its cleanup, not just the shell.
        // SAFETY: kill takes plain integers and touches no memory of ours.
        unsafe { libc::kill(-pid, libc::SIGTERM) };
        let grace = Instant::now() + Duration::from_secs(5);
        while Instant::now() < grace {
            if status.is_none() && exited(pid)? {
                // Reaped, the shell leaves its group, and no new process takes the group's id
                // while the group has members, so -pid still names only the stage's processes.
                status = Some(child.wait().context("waiting for the stage")?);
            }
            if status.is_some() && !group_alive(pid) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    // Unless it is reaped above, the shell still names its group: end what it left behind.
    if status.is_none() || group_alive(pid) {
        // SAFETY: as above.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let status = match status {
        Some(status) => status,
        None => child.wait().context("waiting for the stage")?,
    };
    let seconds = started.elapsed().as_secs_f64();
    let note = match (&end, status.code(), status.signal()) {
        (End::Signal(_), ..) => "interrupted".to_owned(),
        (End::TimedOut, ..) => format!("timed out after {}s", timeout.as_secs()),
        (End::Exited, Some(code), _) => format!("exit {code}"),
        (End::Exited, None, signal) => format!("signal {}", signal.unwrap_or_default()),
    };
    let _ = writeln!(&file, "\nkit: {note} after {seconds:.1}s");
    if let End::Signal(signal) = end {
        drop(signals);
        let _ = writeln!(io::stderr(), "kit: interrupted");
        std::process::exit(128 + signal);
    }
    Ok(match note.as_str() {
        "exit 0" => result("ok", seconds, None),
        _ => result("failed", seconds, Some(note)),
    })
}

enum End {
    Exited,
    TimedOut,
    Signal(i32),
}

/// Waits until the stage's shell exits, `deadline` passes or kit gets a signal.
fn wait(pid: libc::pid_t, deadline: Instant) -> Result<End> {
    loop {
        if exited(pid)? {
            return Ok(End::Exited);
        }
        match SIGNAL.load(Ordering::Relaxed) {
            0 if Instant::now() >= deadline => return Ok(End::TimedOut),
            0 => thread::sleep(Duration::from_millis(50)),
            signal => return Ok(End::Signal(signal)),
        }
    }
}

/// Whether the process has exited, without reaping it: until it is reaped its pid, the id of
/// its process group, cannot pass to another process.
fn exited(pid: libc::pid_t) -> Result<bool> {
    // SAFETY: waitid writes only into `info`; a zeroed siginfo_t is valid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(anyhow!(error).context("waiting for the stage"));
    }
    // SAFETY: waitid filled in the pid of an exited child, or left it zero.
    Ok(unsafe { info.si_pid() } != 0)
}

/// Whether a process is left in the group `pgid`.
fn group_alive(pgid: libc::pid_t) -> bool {
    // SAFETY: kill with signal 0 only checks that the group exists.
    unsafe { libc::kill(-pgid, 0) == 0 }
}

/// The signal kit got while a stage ran, or 0.
static SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn caught(signal: libc::c_int) {
    SIGNAL.store(signal, Ordering::Relaxed);
}

/// Ctrl-C, SIGTERM and SIGHUP caught while a stage runs, so that kit ends the stage's process
/// group, which the terminal's Ctrl-C does not reach, before it exits. Dropping it restores
/// the previous handlers.
struct Signals(Vec<(libc::c_int, libc::sigaction)>);

impl Signals {
    fn catch() -> Signals {
        let signals = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
        Signals(
            signals
                .into_iter()
                .map(|signal| {
                    // SAFETY: the handler only stores into an atomic, which is signal-safe.
                    unsafe {
                        let mut action: libc::sigaction = std::mem::zeroed();
                        action.sa_sigaction = caught as extern "C" fn(libc::c_int) as usize;
                        let mut old: libc::sigaction = std::mem::zeroed();
                        libc::sigaction(signal, &action, &mut old);
                        (signal, old)
                    }
                })
                .collect(),
        )
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            // SAFETY: restores the action sigaction gave back.
            unsafe { libc::sigaction(*signal, old, std::ptr::null_mut()) };
        }
    }
}
