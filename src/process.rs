//! Processes kit starts and stops later: each runs detached in its own process group, with a
//! pidfile in kit's state directory. kit stops a process by signalling its group, never by
//! matching names, which killed the agent's own shell.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::thread;
#[cfg(target_os = "macos")]
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::project::state_dir;

/// What a pidfile records about a process kit started.
#[derive(Serialize, Deserialize)]
pub struct Record {
    pub pid: i32,
    /// The process group: the same number as `pid`, since the process leads its group.
    pub pgid: i32,
    /// When the process started, in the system's units, to tell a reused pid apart; 0 when kit
    /// could not read it, and then the pid alone counts.
    pub started: u64,
    pub command: Vec<String>,
    pub cwd: PathBuf,
    pub log: PathBuf,
    /// Where the process answers, for a server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Whether the server has answered at its URL, so kit knows it works.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ready: bool,
    /// For a warm dev server, the seconds it stays up after the last kit command used it; none
    /// for one that runs until `kit dev stop`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<u64>,
    /// For a dev server, the `[dev]` command it started from, empty for a guessed one, so a
    /// changed command starts it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
}

/// Starts `command` in `cwd` as the leader of a new process group, with stdin from /dev/null
/// and stdout and stderr appended to `log`, and writes its pidfile under `name` with the `url`
/// it will answer at. The process outlives kit, and inherits `keep`, so a flock on it lasts as
/// long as the process or what it starts.
pub fn spawn(
    name: &str,
    command: &[String],
    cwd: &Path,
    log: &Path,
    url: Option<&str>,
    keep: Option<&File>,
) -> Result<Record> {
    let (program, args) = command.split_first().context("an empty command")?;
    let out = File::options()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("opening {}", log.display()))?;
    let err = out.try_clone()?;
    // A duplicate of `keep` has no close-on-exec flag, so the child inherits it.
    let kept = match keep {
        // SAFETY: dup only creates a new descriptor for an open file.
        Some(file) => match unsafe { libc::dup(file.as_raw_fd()) } {
            -1 => return Err(io::Error::last_os_error()).context("duplicating a lock"),
            fd => Some(fd),
        },
        None => None,
    };
    let child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn();
    if let Some(fd) = kept {
        // SAFETY: kit owns the duplicate and uses it nowhere else.
        unsafe { libc::close(fd) };
    }
    let child = child.with_context(|| format!("starting {program}"))?;
    register(name, i32::try_from(child.id())?, command, cwd, log, url)
}

/// Writes the pidfile under `name` for process `pid`, which kit started as the leader of its
/// own group. When that fails, kit kills the group: without a pidfile no later call could stop
/// it.
pub fn register(
    name: &str,
    pid: i32,
    command: &[String],
    cwd: &Path,
    log: &Path,
    url: Option<&str>,
) -> Result<Record> {
    register_at(pidfile(name), pid, command, cwd, log, url)
}

/// As `register`, with the pidfile at `path`, or kit's error finding one.
pub fn register_at(
    path: Result<PathBuf>,
    pid: i32,
    command: &[String],
    cwd: &Path,
    log: &Path,
    url: Option<&str>,
) -> Result<Record> {
    let record = Record {
        pid,
        pgid: pid,
        started: info(pid).map_or(0, |info| info.started),
        command: command.to_vec(),
        cwd: cwd.to_owned(),
        log: log.to_owned(),
        url: url.map(str::to_owned),
        ready: false,
        idle: None,
        spec: None,
    };
    if let Err(error) = path.and_then(|path| save_at(&path, &record)) {
        signal_group(pid, libc::SIGKILL);
        return Err(error);
    }
    Ok(record)
}

/// The pidfile written under `name`, whether or not its process still runs.
pub fn read(name: &str) -> Result<Option<Record>> {
    read_at(&pidfile(name)?)
}

/// The pidfile at `path`, whether or not its process still runs.
pub fn read_at(path: &Path) -> Result<Option<Record>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let record =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(record))
}

/// Stops the process group of the pidfile under `name`: SIGTERM, then SIGKILL after `grace`.
/// Removes the pidfile and returns what it recorded, or None when there was none.
pub fn stop(name: &str, grace: Duration) -> Result<Option<Record>> {
    let Some(record) = read(name)? else { return Ok(None) };
    if record.running() {
        signal_group(record.pgid, libc::SIGTERM);
        if !record.gone_within(grace) {
            signal_group(record.pgid, libc::SIGKILL);
            if !record.gone_within(Duration::from_secs(2)) {
                bail!("process group {} survived SIGKILL", record.pgid);
            }
        }
    }
    forget_record(name, &record)?;
    Ok(Some(record))
}

/// Removes the pidfile under `name` if it still records process `pid`: a process cleaning up
/// after itself leaves the pidfile of a successor alone.
pub fn forget(name: &str, pid: i32) -> Result<()> {
    if read(name)?.is_some_and(|record| record.pid == pid) {
        remove_pidfile(name)?;
    }
    Ok(())
}

/// Removes the pidfile under `name` if it still records the process `record` names, by pid and
/// start time: a stop leaves alone the pidfile of a process started meanwhile.
pub fn forget_record(name: &str, record: &Record) -> Result<()> {
    let same = |now: &Record| now.pid == record.pid && now.started == record.started;
    // One kit cannot parse, written meanwhile, is not this process's either.
    if read(name).ok().flatten().is_some_and(|now| same(&now)) {
        remove_pidfile(name)?;
    }
    Ok(())
}

fn remove_pidfile(name: &str) -> Result<()> {
    let path = pidfile(name)?;
    match fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The names of the pidfiles that start with `prefix`, by name.
pub fn list(prefix: &str) -> Result<Vec<String>> {
    let dir = state_dir()?.join("pids");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            Some(file.strip_suffix(".json")?.to_owned()).filter(|name| name.starts_with(prefix))
        })
        .collect();
    names.sort();
    Ok(names)
}

impl Record {
    /// How long ago the process started, when kit could read its start time.
    pub fn uptime(&self) -> Option<Duration> {
        (self.started > 0).then(|| since_start(self.started)).flatten()
    }

    /// Whether the process, or what it started in its group, still runs. A pid that now
    /// belongs to a process started at another time is not ours.
    pub fn running(&self) -> bool {
        match info(self.pid) {
            Some(info) if self.started != 0 && info.started != self.started => false,
            _ => group_exists(self.pgid),
        }
    }

    /// Whether the process itself still runs, rather than only what it started.
    pub fn leader_running(&self) -> bool {
        info(self.pid)
            .is_some_and(|info| !info.zombie && (self.started == 0 || info.started == self.started))
    }

    /// Waits up to `limit` for the group to end, reaping the leader if kit is its parent.
    pub fn gone_within(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            // SAFETY: WNOHANG returns at once, with ECHILD when the process is not kit's child.
            unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), libc::WNOHANG) };
            if !group_exists(self.pgid) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Whether process `pid` runs: it exists and is not a zombie.
pub fn alive(pid: i32) -> bool {
    pid > 0 && exists(pid) && !info(pid).is_some_and(|info| info.zombie)
}

/// Whether some process has the group `pgid`. Groups 0 and 1 are never ours: a signal to them
/// reaches kit's own group or every process.
fn group_exists(pgid: i32) -> bool {
    pgid > 1 && exists(-pgid)
}

/// Whether kit can still signal a process in the group `pgid`: unlike `group_exists`, a group
/// left only with processes kit may not signal, such as sudo's, counts as gone, since kit
/// cannot end them anyway.
fn group_signalled(pgid: i32) -> bool {
    // SAFETY: signal 0 only checks that the group exists and may be signalled.
    pgid > 1 && unsafe { libc::kill(-pgid, 0) } == 0
}

/// Signal 0 to a pid, or to a group as a negative number: whether it exists.
fn exists(target: i32) -> bool {
    // SAFETY: signal 0 only checks that the target exists and may be signalled.
    let sent = unsafe { libc::kill(target, 0) } == 0;
    sent || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The last of SIGINT, SIGTERM and SIGHUP kit caught, or 0.
static CAUGHT: AtomicI32 = AtomicI32::new(0);
/// How many of them kit caught. A SIGTERM or SIGHUP right after a SIGTERM or SIGHUP does not
/// count: one stop often delivers several, as GNU `timeout` signals kit's pid and then its
/// group, a closing terminal sends two hangups and systemd sends SIGTERM, then SIGHUP. A SIGINT,
/// and any signal after one, counts, as a supervisor escalates from SIGINT to SIGTERM.
static COUNT: AtomicU32 = AtomicU32::new(0);

extern "C" fn caught(signal: libc::c_int) {
    let last = CAUGHT.swap(signal, Ordering::SeqCst);
    if last == 0 || last == libc::SIGINT || signal == libc::SIGINT {
        COUNT.fetch_add(1, Ordering::SeqCst);
    }
}

/// Catches SIGINT, SIGTERM and SIGHUP for the rest of the run, for a command that has to stop
/// a process it started before it exits: its waits end early once `interrupted` is set, and
/// `output::exit` then exits with 128 + the signal.
pub fn catch_signals() {
    std::mem::forget(Signals::catch());
}

/// SIGINT, SIGTERM and SIGHUP caught into `interrupted` while kit waits for a process it started
/// in a group of its own, which a Ctrl-C or a kill of kit's group does not reach. A signal kit
/// ignored at start (under nohup or `trap '' HUP`, in a background job) stays ignored. Dropping
/// it restores the previous actions. The browser's handling of the signals chains to this
/// handler, so a guard taken before `browser::run` still catches signals after it returns.
pub struct Signals(Vec<(libc::c_int, libc::sigaction)>);

impl Signals {
    pub fn catch() -> Signals {
        let mut saved = Vec::new();
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: the handler only stores into an atomic, which is async-signal-safe.
            unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, std::ptr::null(), &mut old);
                if old.sa_sigaction == libc::SIG_IGN {
                    continue;
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = caught as extern "C" fn(libc::c_int) as usize;
                libc::sigaction(signal, &action, &mut old);
                saved.push((signal, old));
            }
        }
        Signals(saved)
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

/// The signal `catch_signals` or `Signals` caught, or 0.
pub fn interrupted() -> i32 {
    CAUGHT.load(Ordering::SeqCst)
}

/// How many signals `catch_signals` or `Signals` caught.
pub fn caught_count() -> u32 {
    COUNT.load(Ordering::SeqCst)
}

/// Starts `command` as the leader of a process group of its own, which a Ctrl-C or a kill of
/// kit's group does not reach, so kit decides when it stops. Out of kit's group it would
/// outlive a kit killed by a signal kit cannot catch, or a panic, so it gets `dies_with_kit`,
/// whose guard works on Linux only and needs the child spawned on the thread that waits for it.
pub fn own_group(command: &mut Command) -> &mut Command {
    command.process_group(0);
    dies_with_kit(command)
}

/// On Linux only, `command`'s process gets SIGKILL when kit dies. PR_SET_PDEATHSIG follows the
/// thread that spawned the child, not the process, so spawn it on the thread that waits for
/// it: a thread that ends first kills it. A kit killed before prctl runs leaves the child
/// reparented, so the child checks its parent and exits. What the process starts in turn lives
/// on. On the Mac the child outlives a kit killed by SIGKILL.
pub fn dies_with_kit(command: &mut Command) -> &mut Command {
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // SAFETY: prctl, getppid and _exit are async-signal-safe and touch no memory.
        unsafe {
            command.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                if u32::try_from(libc::getppid()).ok() != Some(parent) {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    command
}

/// Sends `signal` to the process group `pgid`; groups 0 and 1 are refused.
pub fn signal_group(pgid: i32, signal: i32) {
    if pgid > 1 {
        // SAFETY: kill has no memory effects; a group that is gone gives ESRCH.
        unsafe { libc::kill(-pgid, signal) };
    }
}

/// How long a group `stop_orphans` ends gets between SIGTERM and SIGKILL.
const GRACE: Duration = Duration::from_secs(5);

/// Stops the groups that a run kit was killed in left behind without a chance to end them:
/// their pidfiles, `<prefix><kit pid>-<name>`, name a kit that is gone, or a process that
/// started after the pidfile was written and only got the gone kit's pid. A group kit cannot
/// stop, such as one left with a sudo child, and a pidfile kit cannot read are reported once and
/// their pidfiles removed, so this run and later ones go on without waiting for them.
pub fn stop_orphans(prefix: &str) -> Result<()> {
    for name in orphans(prefix)? {
        let problem = match read(&name) {
            // It would only hold the run for the whole grace.
            Ok(Some(record)) if record.running() && !group_signalled(record.pgid) => {
                Some("kit may not signal its group".to_owned())
            }
            Ok(_) => match stop(&name, GRACE) {
                Ok(Some(record)) => {
                    let _ = writeln!(io::stderr(), "kit: stopped {name}, pid {}", record.pid);
                    None
                }
                Ok(None) => None,
                Err(error) => Some(format!("{error:#}")),
            },
            Err(error) => Some(format!("{error:#}")),
        };
        if let Some(problem) = problem {
            let _ = writeln!(io::stderr(), "kit: warning: {name}: {problem}; pidfile removed");
            if let Ok(path) = pidfile(&name) {
                let _ = fs::remove_file(path);
            }
        }
    }
    Ok(())
}

/// Like `stop_orphans`, but signals only the process a pidfile names, never its group, which
/// may hold what outlives it on purpose, such as ssh's ControlMaster: SIGTERM, then SIGKILL
/// after the grace. A process that no longer runs, a pid that now belongs to a process started
/// later, and a record without a start time, whose pid may have been reused, only lose their
/// pidfile.
pub fn stop_orphan_leaders(prefix: &str) -> Result<()> {
    for name in orphans(prefix)? {
        let problem = match read(&name) {
            // Without a start time the pid may belong to another process by now.
            Ok(Some(record)) if record.started != 0 && record.leader_running() => {
                match stop_leader(&record) {
                    Ok(()) => {
                        let _ = writeln!(io::stderr(), "kit: stopped {name}, pid {}", record.pid);
                        None
                    }
                    Err(error) => Some(format!("{error:#}")),
                }
            }
            Ok(_) => None,
            Err(error) => Some(format!("{error:#}")),
        };
        if let Some(problem) = &problem {
            let _ = writeln!(io::stderr(), "kit: warning: {name}: {problem}; pidfile removed");
        }
        let path = pidfile(&name)?;
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("removing {}", path.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Ends the process `record` names, which runs: SIGTERM, then SIGKILL after `GRACE`.
fn stop_leader(record: &Record) -> Result<()> {
    for (signal, wait) in [(libc::SIGTERM, GRACE), (libc::SIGKILL, Duration::from_secs(2))] {
        // SAFETY: kill has no memory effects; a process that is gone gives ESRCH.
        unsafe { libc::kill(record.pid, signal) };
        let deadline = Instant::now() + wait;
        while record.leader_running() {
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        if !record.leader_running() {
            return Ok(());
        }
    }
    bail!("pid {} survived SIGKILL", record.pid)
}

/// The pidfiles `<prefix><kit pid>-<name>` whose kit is gone: no process has the pid, or one
/// that started after the pidfile was written only got the gone kit's pid.
fn orphans(prefix: &str) -> Result<Vec<String>> {
    let mut names = list(prefix)?;
    names.retain(|name| {
        let kit = name[prefix.len()..].split('-').next().and_then(|pid| pid.parse().ok());
        kit.is_some_and(|pid| !writer_alive(pid, name))
    });
    Ok(names)
}

/// Whether the kit `pid` that wrote the pidfile `name` still runs: a process with that pid that
/// started after the pidfile was written only reuses the pid of a kit that is gone.
fn writer_alive(pid: i32, name: &str) -> bool {
    let written = pidfile(name).ok().and_then(|path| fs::metadata(path).ok()?.modified().ok());
    writer_alive_since(pid, written)
}

/// Whether process `pid`, which wrote `file`, still runs: a process with that pid that started
/// after the file was last written only reuses the pid of a writer that is gone.
pub fn wrote(pid: i32, file: &Path) -> bool {
    let written = fs::metadata(file).ok().and_then(|meta| meta.modified().ok());
    writer_alive_since(pid, written)
}

/// Whether the kit `pid` that wrote a file at `written` still runs, as `writer_alive` tells;
/// without a time, whether the pid runs.
pub fn writer_alive_since(pid: i32, written: Option<SystemTime>) -> bool {
    if !alive(pid) {
        return false;
    }
    let age = written.and_then(|time| time.elapsed().ok());
    let uptime = info(pid).and_then(|info| since_start(info.started));
    match (age, uptime) {
        // A second of slack for the clock ticks a start time counts in.
        (Some(age), Some(uptime)) => uptime + Duration::from_secs(1) >= age,
        _ => true,
    }
}

/// How `finish` stopped waiting for a group's leader.
pub enum End {
    /// The leader exited.
    Exited,
    /// The deadline passed.
    TimedOut,
    /// kit caught a signal.
    Interrupted,
}

/// How `finish` ends a process group.
#[derive(Clone, Copy)]
pub enum Stop {
    /// SIGKILL to the group at once on a timeout, a signal or an error. A leader that exits by
    /// itself is only reaped: what it left in its group goes on, as the ProxyCommand that ssh's
    /// ControlMaster still uses.
    Kill,
    /// After the leader exits, SIGKILL to what it left behind; on a timeout, a signal or an
    /// error, `stop_group`.
    Grace,
    /// As `Grace`, with a second SIGINT 0.5 s after the first and SIGTERM 0.5 s later, for a
    /// program that lets a SIGINT pass between its steps, as psql does between its `-c`
    /// commands, and cancels its work on the next one.
    Prompt,
    /// A leader that exits by itself is only reaped: what it left in its group goes on, as an
    /// sccache server a build started. On a timeout, a signal or an error, `stop_group`.
    Leave,
    /// SIGKILL to the group at once on a timeout, a signal or an error, and to what the leader
    /// left behind after it exits, so a check that runs again and again leaves nothing running.
    Sweep,
    /// SIGKILL to the leader alone on a timeout, a signal or an error, and nothing else in its
    /// group, as the ControlMaster an ssh forked and its ProxyCommand, which later ssh calls use.
    Leader,
}

/// Waits for the group's leader, `child`, until `deadline` or a signal, then ends its process
/// group as `stop` says. Returns how the wait ended, the leader's status and the seconds until
/// then; when the wait failed, its error.
pub fn finish(
    child: &mut Child,
    started: Instant,
    deadline: Instant,
    stop: Stop,
) -> Result<(End, ExitStatus, f64)> {
    let pid = child.id() as libc::pid_t;
    let end = wait(pid, Some(deadline));
    let seconds = started.elapsed().as_secs_f64();
    let exited = matches!(end, Ok(End::Exited));
    let status = match (stop, exited) {
        (Stop::Grace | Stop::Leave, false) => stop_group(child),
        (Stop::Prompt, false) => stop_group_with(child, &PROMPT),
        (Stop::Kill | Stop::Leave | Stop::Leader, true) => {
            child.wait().with_context(|| format!("waiting for pid {pid}"))
        }
        // Not reaped yet, the pid is still the leader's.
        (Stop::Leader, false) => {
            // SAFETY: kill has no memory effects.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            child.wait().with_context(|| format!("waiting for pid {pid}"))
        }
        // Not reaped yet, the leader still names its group: end the group, what the leader
        // left behind with it.
        (Stop::Grace | Stop::Prompt | Stop::Sweep, true) | (Stop::Kill | Stop::Sweep, false) => {
            signal_group(pid, libc::SIGKILL);
            child.wait().with_context(|| format!("waiting for pid {pid}"))
        }
    };
    let end = end?;
    Ok((end, status?, seconds))
}

/// How long a group `stop_group` ends gets after SIGINT before SIGTERM.
const INT_GRACE: Duration = Duration::from_secs(3);

/// How long a group `stop_group` ends gets after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// `stop_group`'s signals, each with the time the group gets after it.
const STEPS: [(libc::c_int, Duration); 2] =
    [(libc::SIGINT, INT_GRACE), (libc::SIGTERM, TERM_GRACE)];

/// `Stop::Prompt`'s signals, each with the time the group gets after it.
const PROMPT: [(libc::c_int, Duration); 3] = [
    (libc::SIGINT, Duration::from_millis(500)),
    (libc::SIGINT, Duration::from_millis(500)),
    (libc::SIGTERM, TERM_GRACE),
];

/// Ends the process group `child` leads: SIGINT, as a Ctrl-C would send, SIGTERM at 3 s and
/// SIGKILL to what is left at 5 s. SIGTERM still follows because a non-interactive sh
/// ignores SIGINT in its `&` jobs. Returns the leader's status.
pub fn stop_group(child: &mut Child) -> Result<ExitStatus> {
    stop_group_with(child, &STEPS)
}

/// As `stop_group`, with the signals of `steps`.
fn stop_group_with(child: &mut Child, steps: &[(libc::c_int, Duration)]) -> Result<ExitStatus> {
    let pid = child.id() as libc::pid_t;
    let mut status = None;
    // An error leaves the ladder with the leader unreaped, so the group gets SIGKILL below.
    let _ = ladder(pid, steps, || {
        // Reaped, the leader leaves its group, and no new process takes the group's id while
        // the group has members, so -pid still names only this group.
        if status.is_none() && exited(pid)? {
            status = Some(child.wait()?);
        }
        Ok(status.is_some() && !group_signalled(pid))
    });
    // Unless it is reaped above, the leader still names its group.
    if status.is_none() || group_signalled(pid) {
        signal_group(pid, libc::SIGKILL);
    }
    match status {
        Some(status) => Ok(status),
        None => child.wait().context("waiting for a process group's leader"),
    }
}

/// Ends the recorded process group of a kit that is gone with `stop_group`'s steps: SIGINT,
/// SIGTERM at 3 s and SIGKILL to what is left at 5 s. A group that no longer runs, or whose
/// leader's pid now names a process started later, is left alone, and so is one kit may not
/// signal, as with a sudo child. A signal kit caught before or meanwhile, and a group that
/// outlives SIGKILL by 2 s, are errors.
pub fn stop_record(record: &Record) -> Result<Stopped> {
    let pgid = record.pgid;
    if !record.running() {
        return Ok(Stopped::Ended);
    }
    if interrupted() != 0 {
        bail!("interrupted");
    }
    // SAFETY: signal 0 only checks that the group exists and may be signalled.
    if unsafe { libc::kill(-pgid, 0) } != 0 {
        return match io::Error::last_os_error().raw_os_error() {
            Some(libc::EPERM) => Ok(Stopped::Forbidden),
            _ => Ok(Stopped::Ended),
        };
    }
    let ended = ladder(pgid, &STEPS, || {
        if interrupted() != 0 {
            bail!("interrupted");
        }
        Ok(!group_signalled(pgid))
    })?;
    if !ended {
        signal_group(pgid, libc::SIGKILL);
        if !record.gone_within(Duration::from_secs(2)) {
            bail!("process group {pgid} survived SIGKILL");
        }
    }
    Ok(Stopped::Signalled)
}

/// What `stop_record` found.
pub enum Stopped {
    /// The group had ended.
    Ended,
    /// kit's signals ended the group.
    Signalled,
    /// kit may not signal the group, as with a sudo child.
    Forbidden,
}

/// Sends the group `pgid` each signal of `steps` in turn, checking `ended` every 50 ms until it
/// says the group ended (true) or the signal's time passes, and after the last one (false). An
/// error from `ended` ends the ladder.
fn ladder(
    pgid: i32,
    steps: &[(libc::c_int, Duration)],
    mut ended: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    for &(signal, grace) in steps {
        signal_group(pgid, signal);
        let grace = Instant::now() + grace;
        loop {
            if ended()? {
                return Ok(true);
            }
            // Checked last, so the next signal follows a check that the group is still there.
            if Instant::now() >= grace {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(false)
}

/// Waits until the process, kit's child, exits, `deadline` passes or kit gets a signal, without
/// reaping it. Without a deadline only an exit or a signal ends the wait.
pub(crate) fn wait(pid: libc::pid_t, deadline: Option<Instant>) -> Result<End> {
    wait_with(pid, deadline, true)
}

/// As `wait`; unless `interruptible`, a signal kit caught does not end the wait, as for a
/// process that cleans up after one.
pub(crate) fn wait_with(
    pid: libc::pid_t,
    deadline: Option<Instant>,
    interruptible: bool,
) -> Result<End> {
    loop {
        if exited(pid)? {
            return Ok(End::Exited);
        }
        if interruptible && interrupted() != 0 {
            return Ok(End::Interrupted);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(End::TimedOut);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the process has exited, without reaping it: until it is reaped its pid, the id of
/// its process group, cannot pass to another process.
pub(crate) fn exited(pid: libc::pid_t) -> Result<bool> {
    // SAFETY: waitid writes only into `info`; a zeroed siginfo_t is valid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(anyhow!(error).context(format!("waiting for pid {pid}")));
    }
    // SAFETY: waitid filled in the pid of an exited child, or left it zero.
    Ok(unsafe { info.si_pid() } != 0)
}

/// The pidfile of `name`, which must stay a plain file name inside the pids directory.
fn pidfile(name: &str) -> Result<PathBuf> {
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\0']) {
        bail!("{name:?}: not a pidfile name");
    }
    Ok(state_dir()?.join("pids").join(format!("{name}.json")))
}

/// Writes the pidfile through a temporary file of this process, so a reader never sees half of
/// it and two saves never write into the same temporary file.
pub fn save(name: &str, record: &Record) -> Result<()> {
    save_at(&pidfile(name)?, record)
}

/// As `save`, at `path`.
fn save_at(path: &Path, record: &Record) -> Result<()> {
    let dir = path.parent().context("a pidfile without a directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&temp, serde_json::to_string_pretty(record)?)
        .with_context(|| format!("writing {}", temp.display()))?;
    fs::rename(&temp, path).with_context(|| format!("writing {}", path.display()))
}

/// A process of the user: its pid and its command line with the arguments joined by spaces,
/// empty for a zombie on Linux.
pub struct Listed {
    pub pid: i32,
    pub command: Vec<u8>,
}

/// The parent and the real user of process `pid`, from `/proc/PID/status`: `/proc/PID` itself
/// belongs to root for a process that is not dumpable, such as ssh-agent.
#[cfg(target_os = "linux")]
fn status(pid: i32) -> Option<(i32, u32)> {
    let text = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let value = |key: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(key))?;
        line.split_whitespace().next()?.parse::<i64>().ok()
    };
    Some((i32::try_from(value("PPid:")?).ok()?, u32::try_from(value("Uid:")?).ok()?))
}

/// The processes of `user` from `/proc`; one that exits meanwhile is left out. Only theirs have
/// their command line read.
#[cfg(target_os = "linux")]
pub fn listing(user: u32) -> Result<Vec<Listed>> {
    let mut all = Vec::new();
    for entry in fs::read_dir("/proc").context("reading /proc")?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        if status(pid).is_none_or(|(_, uid)| uid != user) {
            continue;
        }
        let Some(command) = cmdline(pid) else { continue };
        all.push(Listed { pid, command });
    }
    Ok(all)
}

/// The command line of process `pid` from `/proc/PID/cmdline`, its arguments joined by spaces.
#[cfg(target_os = "linux")]
pub fn cmdline(pid: i32) -> Option<Vec<u8>> {
    let mut command = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    while command.last() == Some(&0) {
        command.pop();
    }
    command.iter_mut().filter(|byte| **byte == 0).for_each(|byte| *byte = b' ');
    Some(command)
}

/// kit's own pid and its ancestors, so a check of the processes leaves out the shell that runs
/// kit.
#[cfg(target_os = "linux")]
pub fn lineage() -> Vec<i32> {
    let mut chain = vec![std::process::id() as i32];
    while chain.len() < 256 {
        match status(chain[chain.len() - 1]) {
            Some((parent, _)) if parent > 0 && !chain.contains(&parent) => chain.push(parent),
            _ => break,
        }
    }
    chain
}

/// A process from `ps`: pid, parent, user and command line.
#[cfg(target_os = "macos")]
type PsRow = (i32, i32, u32, Vec<u8>);

/// Every process of the machine from `ps`, which every Mac has; ps itself is left out. `ww`
/// keeps the command line whole without a terminal.
#[cfg(target_os = "macos")]
fn ps() -> Result<Vec<PsRow>> {
    let child = Command::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,uid=,command="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("starting ps")?;
    let ps = child.id() as i32;
    let output = child.wait_with_output().context("running ps")?;
    if !output.status.success() {
        bail!("ps: {}", output.status);
    }
    // The next field of `line` and the rest after it.
    fn field(line: &[u8]) -> Option<(&[u8], &[u8])> {
        let line = line.trim_ascii_start();
        let end = line.iter().position(u8::is_ascii_whitespace).unwrap_or(line.len());
        (end > 0).then(|| (&line[..end], &line[end..]))
    }
    fn number<T: std::str::FromStr>(field: &[u8]) -> Option<T> {
        std::str::from_utf8(field).ok()?.parse().ok()
    }
    let parse = |line: &[u8]| {
        let (pid, rest) = field(line)?;
        let (ppid, rest) = field(rest)?;
        let (uid, rest) = field(rest)?;
        Some((number(pid)?, number(ppid)?, number(uid)?, rest.trim_ascii().to_vec()))
    };
    let lines = output.stdout.split(|&byte| byte == b'\n');
    Ok(lines.filter_map(parse).filter(|(pid, ..)| *pid != ps).collect())
}

/// Every process from `ps`, other users' too.
#[cfg(target_os = "macos")]
pub fn commands() -> Result<Vec<Listed>> {
    Ok(ps()?.into_iter().map(|(pid, _, _, command)| Listed { pid, command }).collect())
}

/// The processes of `user` from `ps`.
#[cfg(target_os = "macos")]
pub fn listing(user: u32) -> Result<Vec<Listed>> {
    let all = ps()?.into_iter().filter(|(_, _, uid, _)| *uid == user);
    Ok(all.map(|(pid, _, _, command)| Listed { pid, command }).collect())
}

/// kit's own pid and its ancestors, so a check of the processes leaves out the shell that runs
/// kit; only kit itself when ps fails.
#[cfg(target_os = "macos")]
pub fn lineage() -> Vec<i32> {
    let all = ps().unwrap_or_default();
    let mut chain = vec![std::process::id() as i32];
    while chain.len() < 256 {
        let last = chain[chain.len() - 1];
        let parent = all.iter().find(|(pid, ..)| *pid == last).map(|(_, ppid, ..)| *ppid);
        match parent {
            Some(parent) if parent > 0 && !chain.contains(&parent) => chain.push(parent),
            _ => break,
        }
    }
    chain
}

/// The real user id kit runs as.
pub fn user() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

/// The time since a start recorded in clock ticks since boot.
#[cfg(target_os = "linux")]
fn since_start(started: u64) -> Option<Duration> {
    let text = fs::read_to_string("/proc/uptime").ok()?;
    let booted: f64 = text.split_whitespace().next()?.parse().ok()?;
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (ticks > 0).then(|| Duration::from_secs_f64((booted - started as f64 / ticks as f64).max(0.0)))
}

/// The time since a start recorded in microseconds since the epoch.
#[cfg(target_os = "macos")]
fn since_start(started: u64) -> Option<Duration> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(now.saturating_sub(Duration::from_micros(started)))
}

/// When process `pid` started, in the system's units as in `Record::started`.
pub fn start_time(pid: i32) -> Option<u64> {
    info(pid).map(|info| info.started)
}

/// How long process `pid` has run; only `kit slots` on Linux asks.
#[cfg(target_os = "linux")]
pub fn running_for(pid: i32) -> Option<Duration> {
    since_start(start_time(pid)?)
}

struct Info {
    zombie: bool,
    started: u64,
}

/// The state and start time of process `pid`: the start in clock ticks since boot from
/// `/proc/PID/stat`.
#[cfg(target_os = "linux")]
fn info(pid: i32) -> Option<Info> {
    let stat = stat(pid)?;
    Some(Info { zombie: stat.zombie, started: stat.started })
}

/// The fields of `/proc/PID/stat` kit reads.
#[cfg(target_os = "linux")]
pub struct Stat {
    pub zombie: bool,
    pub parent: i32,
    pub group: i32,
    /// In clock ticks since boot.
    pub started: u64,
}

/// Process `pid`'s `/proc/PID/stat`, None when it is gone.
#[cfg(target_os = "linux")]
pub fn stat(pid: i32) -> Option<Stat> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name in parentheses may hold spaces and parentheses; the fields after it
    // start at the state, then the parent and the group; the start time is the 22nd field.
    let mut fields = text.rsplit_once(')')?.1.split_whitespace();
    let zombie = fields.next()? == "Z";
    let parent = fields.next()?.parse().ok()?;
    let group = fields.next()?.parse().ok()?;
    let started = fields.nth(16)?.parse().ok()?;
    Some(Stat { zombie, parent, group, started })
}

/// Every process of the machine with its `/proc/PID/stat`; one that exits meanwhile is left out.
#[cfg(target_os = "linux")]
pub fn stats() -> Vec<(i32, Stat)> {
    let Ok(dir) = fs::read_dir("/proc") else { return Vec::new() };
    let pids = dir.flatten().filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok());
    pids.filter_map(|pid| Some((pid, stat(pid)?))).collect()
}

/// The process group of `pid`, or -1 when it is gone.
pub fn group(pid: i32) -> i32 {
    // SAFETY: getpgid has no preconditions.
    unsafe { libc::getpgid(pid) }
}

/// The state and start time of process `pid`: the start in microseconds since the epoch from
/// `proc_pidinfo`, which also answers for zombies.
#[cfg(target_os = "macos")]
fn info(pid: i32) -> Option<Info> {
    // SAFETY: proc_bsdinfo is plain data, so all zeros is a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the buffer is a proc_bsdinfo of the size passed.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then(|| Info {
        zombie: info.pbi_status == libc::SZOMB,
        started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
    })
}

/// What `run_bounded` saw: the leader's status, None when the limit passed, a signal came or
/// `run_streamed`'s `take` had what it needed while the leader ran, and its group was killed;
/// and what it wrote.
pub struct Bounded {
    pub status: Option<ExitStatus>,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

impl Bounded {
    /// The first line it wrote to stderr, which names the cause, such as ssh's refused
    /// connection.
    pub fn said(&self) -> Option<String> {
        let err = String::from_utf8_lossy(&self.err);
        err.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned)
    }
}

/// How long kit reads what a program wrote after it exited, as output an ssh master holds open.
const OUTPUT_GRACE: Duration = Duration::from_millis(200);

/// Runs `command`, with stdin from /dev/null and its output read without blocking, as the
/// leader of a process group of its own, until it exits, `limit` passes or a `Signals` guard
/// catches a signal (`interrupted` is set); then SIGKILL ends the group. Output still open
/// `OUTPUT_GRACE` after the leader exited, as an ssh master's, is dropped, and what the leader
/// left running goes on. Spawn on the thread that waits, as `own_group` asks.
pub fn run_bounded(command: &mut Command, limit: Duration) -> io::Result<Bounded> {
    let mut out = Vec::new();
    let mut bounded = run_streamed(command, limit, |chunk| {
        out.extend_from_slice(chunk);
        false
    })?;
    bounded.out = out;
    Ok(bounded)
}

/// `run_bounded`, with each chunk of stdout handed to `take` instead of kept in `out`. Once
/// `take` returns true, kit has what it needs: SIGKILL ends the group at once if the leader
/// still runs, and the status is None then.
pub fn run_streamed(
    command: &mut Command,
    limit: Duration,
    mut take: impl FnMut(&[u8]) -> bool,
) -> io::Result<Bounded> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = own_group(command).spawn()?;
    // The pipes are read without blocking on this thread, so dropping them ends the reads.
    let (mut out_pipe, mut err_pipe) = (child.stdout.take(), child.stderr.take());
    let fds =
        [out_pipe.as_ref().map(AsRawFd::as_raw_fd), err_pipe.as_ref().map(AsRawFd::as_raw_fd)];
    fds.into_iter().flatten().for_each(nonblocking);
    let mut err = Vec::new();
    let mut keep = |chunk: &[u8]| {
        err.extend_from_slice(chunk);
        false
    };
    let until = Instant::now() + limit;
    let mut exited = None;
    let status = loop {
        let stop = exited.map_or(until, |(_, at)| at + OUTPUT_GRACE);
        let enough = gather(&mut out_pipe, &mut take, stop);
        gather(&mut err_pipe, &mut keep, stop);
        match exited {
            Some((status, _)) if enough => break Some(status),
            Some((status, at)) => {
                let closed = out_pipe.is_none() && err_pipe.is_none();
                if closed || Instant::now() >= at + OUTPUT_GRACE {
                    break Some(status);
                }
            }
            None => match child.try_wait()? {
                Some(status) if enough => break Some(status),
                Some(status) => {
                    exited = Some((status, Instant::now()));
                    continue;
                }
                None if !enough && Instant::now() < until && interrupted() == 0 => {}
                // Only a leader not yet reaped holds its group id, so only then is it signalled.
                None => {
                    signal_group(child.id() as i32, libc::SIGKILL);
                    let _ = child.wait();
                    gather(&mut err_pipe, &mut keep, Instant::now());
                    break None;
                }
            },
        }
        thread::sleep(Duration::from_millis(20));
    };
    Ok(Bounded { status, out: Vec::new(), err })
}

/// Sets O_NONBLOCK on `fd`.
fn nonblocking(fd: std::os::fd::RawFd) {
    // SAFETY: fcntl on a pipe kit owns changes only its flags.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// Hands what a non-blocking `pipe` holds now to `take`, a chunk at least and no more once
/// `stop` has passed, so a writer that floods it cannot hold kit; drops the pipe at its end.
/// Returns true, and reads no further, once `take` returns true.
fn gather(
    pipe: &mut Option<impl io::Read>,
    take: &mut impl FnMut(&[u8]) -> bool,
    stop: Instant,
) -> bool {
    let mut chunk = [0; 4096];
    while let Some(reader) = pipe {
        match reader.read(&mut chunk) {
            Ok(read @ 1..) => {
                if take(&chunk[..read]) {
                    return true;
                }
                if Instant::now() >= stop {
                    return false;
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => return false,
            _ => *pipe = None,
        }
    }
    false
}
