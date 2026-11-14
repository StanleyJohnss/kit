//! Background runs: `kit test --detach` and `kit run --detach -- PROGRAM` start kit again with
//! the same arguments, in a process group of its own with a pidfile and its stdout and stderr in
//! a log, and return at once. The run is the call itself, so its slots, stage lines and the
//! record of its results are those of a foreground call. `kit wait --run` waits for it and
//! prints what the call would have printed in the foreground, so an agent waits in one command
//! under its 4 minutes instead of a `sleep` loop.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::output::{Fail, cut, deadline, print_json, usage};
use crate::project::{default_out, stamp, state_dir};
use crate::{Ctx, capture, process, shell, slot, wait};

/// Tells the kit a detached run starts which run it is; kit removes it at once, so what the run
/// starts does not see it.
const VAR: &str = "KIT_DETACHED";

/// The pidfiles of detached runs: `detached-ID`.
const PREFIX: &str = "detached-";

/// How long a run's record and log stay after it started; a later `--detach` removes older ones.
const KEEP: u64 = 7 * 86_400;

/// The exit code of `kit wait --run` when the run still goes on at `--timeout`, as GNU
/// `timeout`'s; a run's own 124 is told from it by the last line, `ID exited 124 after Ss`.
pub const STILL_RUNS: u8 = 124;

/// How long a run `kit task land` stops gets between SIGTERM and SIGKILL: kit test stops its
/// stages on SIGTERM.
const GRACE: Duration = Duration::from_secs(10);

/// This kit's run id and start, when it runs detached.
static SELF: OnceLock<(String, Instant)> = OnceLock::new();

/// What kit keeps of a detached run, in `<state>/detached/ID.json`.
#[derive(Serialize, Deserialize, Clone)]
pub struct Run {
    pub id: String,
    /// The worktree the run belongs to, or the folder it started in outside git.
    pub root: PathBuf,
    /// kit's arguments, without `--detach`.
    pub command: Vec<String>,
    pub log: PathBuf,
    /// When it started, in seconds since the epoch.
    pub since: u64,
    /// How long the stages usually take, for `kit test`.
    pub usual: Option<String>,
}

/// What a run wrote as it ended, in `ID.exit`.
#[derive(Serialize, Deserialize)]
struct Ended {
    exit: u8,
    seconds: f64,
}

/// Where a run stands.
pub enum State {
    Running(process::Record),
    Ended(u8, f64),
    /// It ended without writing its exit code: killed by SIGKILL, or kit crashed.
    Lost,
}

/// Reads and removes the run id kit's start gave, before any thread starts.
pub fn adopt() {
    if let Some(id) = std::env::var_os(VAR) {
        // SAFETY: called first in main, while kit has one thread.
        unsafe { std::env::remove_var(VAR) };
        let _ = SELF.set((id.to_string_lossy().into_owned(), Instant::now()));
    }
}

/// Whether this kit is a detached run.
pub fn detached() -> bool {
    SELF.get().is_some()
}

/// Records the exit code of this kit when it runs detached, and removes its pidfile; every way
/// kit ends calls it through `journal::finish`.
pub fn finish(code: i32) {
    let Some((id, started)) = SELF.get() else { return };
    let ended =
        Ended { exit: u8::try_from(code).unwrap_or(1), seconds: started.elapsed().as_secs_f64() };
    if let Ok(dir) = dir() {
        let path = dir.join(format!("{id}.exit"));
        let temp = path.with_extension(format!("exit.{}", std::process::id()));
        let text = serde_json::to_string(&ended).unwrap_or_default();
        if fs::write(&temp, text).is_ok() {
            let _ = fs::rename(&temp, &path);
        }
    }
    let _ = process::forget(&format!("{PREFIX}{id}"), std::process::id() as i32);
}

fn dir() -> Result<PathBuf> {
    Ok(state_dir()?.join("detached"))
}

/// The worktree `ctx` names: where runs are listed by.
fn root(ctx: &Ctx) -> PathBuf {
    ctx.project.as_ref().map_or_else(|| ctx.start.clone(), |project| project.repo_root().into())
}

/// Starts this call again in the background, `--detach` left out, and prints its id and log.
/// `kind` names the command, `usual` how long it usually takes.
pub fn start(ctx: &Ctx, kind: &str, usual: Option<String>) -> Result<()> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    // The flag of kit's own, before a `--` that starts the program's words.
    let end = args.iter().position(|arg| arg == "--").unwrap_or(args.len());
    if let Some(at) = args[..end].iter().position(|arg| arg == "--detach") {
        args.remove(at);
    }
    let dir = dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    prune(&dir);
    let time = stamp(false);
    let time = time.split_once('-').map_or(time.as_str(), |(_, time)| time);
    // An id of its own: the record file is created only when its name is free.
    let (id, record) = (1..)
        .map(|n| match n {
            1 => format!("{kind}-{time}"),
            n => format!("{kind}-{time}-{n}"),
        })
        .find_map(|id| match File::create_new(dir.join(format!("{id}.json"))) {
            Ok(file) => Some(Ok((id, file))),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        })
        .expect("the ids do not end")
        .with_context(|| format!("writing in {}", dir.display()))?;
    let mut log = None;
    // Any failure from here removes the record and the log: no run without a process stays.
    let started = (|| -> Result<_> {
        let path = default_out(ctx.project.as_ref(), "detached")?.join(format!("{id}.log"));
        let out = File::create(&path).with_context(|| format!("writing {}", path.display()))?;
        let path = &*log.insert(path);
        let words: Vec<String> =
            args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let run = Run {
            id: id.clone(),
            root: root(ctx),
            command: words.clone(),
            log: path.to_owned(),
            since: slot::now(),
            usual: usual.clone(),
        };
        serde_json::to_writer(record, &run)?;
        let cwd = std::env::current_dir().context("reading the current directory")?;
        let exe = std::env::current_exe().context("finding kit's own binary")?;
        let mut child = Command::new(&exe)
            .args(&args)
            .env(VAR, &id)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .process_group(0)
            .spawn()
            .context("starting kit in the background")?;
        let mut command = vec!["kit".to_owned()];
        command.extend(words);
        let pid = child.id() as i32;
        if let Err(error) =
            process::register(&format!("{PREFIX}{id}"), pid, &command, &cwd, path, None)
        {
            // A run without a pidfile could not be stopped or waited for.
            process::signal_group(pid, libc::SIGKILL);
            let _ = child.wait();
            return Err(error);
        }
        Ok((child, run))
    })();
    let (child, run) = started.inspect_err(|_| {
        let _ = fs::remove_file(dir.join(format!("{id}.json")));
        if let Some(log) = &log {
            let _ = fs::remove_file(log);
        }
    })?;
    let log = run.log.clone();
    if ctx.json {
        return print_json(&serde_json::json!({ "id": id, "log": log, "pid": child.id(),
            "usual": run.usual }));
    }
    let usual = run.usual.map(|usual| format!(", usually {usual}")).unwrap_or_default();
    println!("{id} started{usual}, log {}; wait with: kit wait --run {id}", log.display());
    Ok(())
}

/// Removes the records and logs of runs that started more than `KEEP` ago and no longer run.
fn prune(dir: &Path) {
    let now = slot::now();
    for (run, state) in read(dir) {
        if run.since + KEEP < now && !matches!(state, State::Running(_)) {
            let _ = fs::remove_file(&run.log);
            // A run that ended before kit wrote its pidfile left the pidfile behind.
            if let Ok(Some(record)) = process::read(&format!("{PREFIX}{}", run.id)) {
                let _ = process::forget(&format!("{PREFIX}{}", run.id), record.pid);
            }
            let _ = fs::remove_file(dir.join(format!("{}.exit", run.id)));
            let _ = fs::remove_file(dir.join(format!("{}.json", run.id)));
        }
    }
}

/// Every run kit keeps, oldest first, with where it stands.
pub fn runs() -> Vec<(Run, State)> {
    dir().map(|dir| read(&dir)).unwrap_or_default()
}

fn read(dir: &Path) -> Vec<(Run, State)> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut runs: Vec<(Run, State)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| serde_json::from_slice(&fs::read(entry.path()).ok()?).ok())
        .map(|run: Run| {
            let state = state(dir, &run);
            (run, state)
        })
        .collect();
    runs.sort_by(|a, b| (a.0.since, &a.0.id).cmp(&(b.0.since, &b.0.id)));
    runs
}

fn state(dir: &Path, run: &Run) -> State {
    let ended = fs::read(dir.join(format!("{}.exit", run.id))).ok();
    if let Some(ended) = ended.and_then(|text| serde_json::from_slice::<Ended>(&text).ok()) {
        return State::Ended(ended.exit, ended.seconds);
    }
    // The pidfile is written once the run started, before `--detach` prints its id.
    match process::read(&format!("{PREFIX}{}", run.id)) {
        Ok(Some(record)) if record.running() => State::Running(record),
        _ => State::Lost,
    }
}

/// The line of a run for a list: id, how long it runs, the call and its worktree.
pub fn line(run: &Run, state: &State) -> String {
    let at = match state {
        State::Running(_) => format!("running {}s", slot::now().saturating_sub(run.since)),
        State::Ended(exit, seconds) => format!("exited {exit} after {seconds:.0}s"),
        State::Lost => "ended without an exit code".to_owned(),
    };
    format!("{} {at}: kit {} in {}", run.id, shown(&run.command), run.root.display())
}

/// A run as `kit slots --json` lists it.
#[derive(Serialize)]
pub struct Listed {
    pub id: String,
    /// running, exited or lost.
    pub state: &'static str,
    pub command: Vec<String>,
    pub root: PathBuf,
    /// When it started, in seconds since the epoch.
    pub started: u64,
    /// Its kit's pid while it runs.
    pub pid: Option<i32>,
}

impl Listed {
    pub fn of(run: &Run, state: &State) -> Listed {
        let (state, pid) = match state {
            State::Running(record) => ("running", Some(record.pid)),
            State::Ended(..) => ("exited", None),
            State::Lost => ("lost", None),
        };
        let (id, command, root) = (run.id.clone(), run.command.clone(), run.root.clone());
        Listed { id, state, command, root, started: run.since, pid }
    }
}

/// The words of a command as a shell reads them back.
fn shown(words: &[String]) -> String {
    words.iter().map(|word| shell::word(word)).collect::<Vec<_>>().join(" ")
}

/// Stops the runs that go on in `path`, a worktree `kit task land` removes, by their process
/// groups: each run's id and whether it stopped.
pub fn stop_under(path: &Path) -> Vec<(String, Result<()>)> {
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let running = runs().into_iter().filter(|(run, state)| {
        matches!(state, State::Running(_)) && crate::dev::within(&run.root, path, &real)
    });
    let stop = |id: &str| process::stop(&format!("{PREFIX}{id}"), GRACE).map(drop);
    running.map(|(run, _)| (run.id.clone(), stop(&run.id))).collect()
}

/// The `--json` shape of `kit wait --run`.
#[derive(Serialize)]
struct Waited<'a> {
    id: &'a str,
    command: &'a [String],
    log: &'a Path,
    /// running, exited or lost.
    state: &'static str,
    exit: Option<u8>,
    seconds: Option<f64>,
    shown: Vec<String>,
    /// What runs inside a run that still goes on: a stage or the program, and its log's last line.
    inside: Vec<Inside>,
}

#[derive(Serialize)]
struct Inside {
    name: String,
    seconds: Option<u64>,
    last: Option<String>,
}

/// `kit wait --run [ID]`: waits until the run ends or `timeout` passes, then prints its log as
/// the call prints it in the foreground and a last line with its exit, and exits with the run's
/// code; at the timeout, what it is doing and the command to wait again, with exit 124.
pub fn wait(ctx: &Ctx, id: Option<String>, timeout: Duration) -> Result<()> {
    let deadline = deadline(timeout)?;
    let dir = dir()?;
    let run = match id {
        Some(id) => {
            // An id is a file name: one with a slash names no run.
            let text = (!id.contains('/')).then(|| fs::read(dir.join(format!("{id}.json"))));
            text.and_then(|text| serde_json::from_slice::<Run>(&text.ok()?).ok()).ok_or_else(
                || usage(format!("no detached run {id}; kit slots lists the running ones")),
            )?
        }
        None => mine(ctx, &dir)?,
    };
    let mut state = state(&dir, &run);
    while matches!(state, State::Running(_)) && Instant::now() < deadline {
        thread::sleep(wait::POLL);
        state = self::state(&dir, &run);
    }
    let capped = capture::read_capped(&run.log, 80, None, true)?;
    let inside = match &state {
        State::Running(record) => inside(record.pid),
        _ => Vec::new(),
    };
    let (name, exit, seconds) = match state {
        State::Running(_) => ("running", None, None),
        State::Ended(exit, seconds) => ("exited", Some(exit), Some(seconds)),
        State::Lost => ("lost", None, None),
    };
    if ctx.json {
        let shown = capped.shown();
        let (id, command, log) = (&*run.id, &run.command[..], &*run.log);
        print_json(&Waited { id, command, log, state: name, exit, seconds, shown, inside })?;
    } else {
        for line in capped.printed(&run.log) {
            println!("{line}");
        }
        for inside in &inside {
            let ran = inside.seconds.map(|secs| format!(" for {secs}s")).unwrap_or_default();
            let last = inside.last.as_deref().map(|last| format!(", last line: {last}"));
            println!("running: {}{ran}{}", inside.name, last.unwrap_or_default());
        }
        // The last line tells a run's own 124 or 2 from a run that goes on or a bad call.
        if let (Some(exit), Some(seconds)) = (exit, seconds) {
            println!("{} exited {exit} after {seconds:.0}s", run.id);
        }
    }
    match (name, exit) {
        ("running", _) => Err(Fail::Exit(
            STILL_RUNS,
            format!(
                "{} still runs after {}s; wait again: kit wait --run {}",
                run.id,
                timeout.as_secs(),
                run.id
            ),
        )
        .into()),
        (_, Some(0)) => Ok(()),
        // The run printed its own error into the log.
        (_, Some(code)) => Err(Fail::Exit(code, String::new()).into()),
        _ => anyhow::bail!("{} ended without an exit code: killed, or kit crashed", run.id),
    }
}

/// The one run that goes on in this worktree, else the last one that ran there; several that go
/// on are listed.
fn mine(ctx: &Ctx, dir: &Path) -> Result<Run> {
    let root = root(ctx);
    let mut here: Vec<(Run, State)> =
        read(dir).into_iter().filter(|(run, _)| run.root == root).collect();
    let last = here.last().map(|(run, _)| run.clone());
    here.retain(|(_, state)| matches!(state, State::Running(_)));
    match here.len() {
        1 => Ok(here.remove(0).0),
        0 => last.ok_or_else(|| usage("no detached run in this worktree")),
        _ => {
            for (run, state) in &here {
                println!("{}", line(run, state));
            }
            Err(usage(format!("{} detached runs go on in this worktree: name one", here.len())))
        }
    }
}

/// The stages a detached `kit test` runs, by their pidfiles `test-HASH-KIT-STAGE`, or the
/// program of a `kit run`, `run-KIT-PID`, with how long they run and their log's last line.
fn inside(kit: i32) -> Vec<Inside> {
    let kit = kit.to_string();
    let mut found = Vec::new();
    for prefix in ["test-", "run-"] {
        for name in process::list(prefix).unwrap_or_default() {
            let rest = &name[prefix.len()..];
            let rest = match prefix {
                "test-" => rest.split_once('-').map_or("", |(_, rest)| rest),
                _ => rest,
            };
            let Some((owner, stage)) = rest.split_once('-') else { continue };
            let Ok(Some(record)) = process::read(&name) else { continue };
            if owner != kit || !record.running() {
                continue;
            }
            let name = match prefix {
                "test-" => stage.to_owned(),
                _ => cut(&shown(&record.command), 80),
            };
            let last = wait::last_lines(&record.log, 1).pop().map(|line| cut(&line, 200));
            let seconds = record.uptime().map(|ran| ran.as_secs());
            found.push(Inside { name, seconds, last });
        }
    }
    found
}
