//! `kit dev`: starts the project's dev server on a free port and waits until it answers, and
//! stops and lists the servers of every worktree. Each server runs in its own process group,
//! with a pidfile and a log in kit's state directory. The group's leader is a `kit dev keep`
//! that runs the server's command and stops the group once no kit command has used a warm
//! server for its idle time, so no daemon is needed and a stop of the group leaves nothing.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::output::{deadline, missing, print_json, usage, usage_project};
use crate::process::{self, Record};
use crate::project::{Project, root_hash, state_dir};
use crate::{listen, page, serve, shell, slot, tools, wait};

mod port;

/// The name of the server `[dev]` describes, or kit guesses.
pub const DEFAULT: &str = "web";

/// Pidfiles of dev servers are `dev-<root hash>-<name>`, the hash of the project root.
pub const PREFIX: &str = "dev-";

/// Seconds `kit dev start` and `--serve` wait for a server to answer.
const START_TIMEOUT: u64 = 120;

/// How long a server may take to end after SIGTERM before it gets SIGKILL.
const GRACE: Duration = Duration::from_secs(5);

/// Seconds a server `--serve` started stays up after the last kit command used it, unless
/// `KIT_DEV_IDLE` says otherwise.
const IDLE: u64 = 600;

/// How often the keeper of a warm server reads its pidfile and its last use.
const KEEPER_CHECK: Duration = Duration::from_secs(1);

/// `[dev]` in kit.toml: the command, with `{port}` where the port goes, and the path that
/// answers 200 once the server is ready; `[dev.servers.NAME]` adds servers of the same shape.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevConfig {
    command: Option<String>,
    ready: Option<String>,
    #[serde(default)]
    servers: BTreeMap<String, ServerConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    command: String,
    ready: Option<String>,
    /// The pages `--pages --serve=NAME` and `kit site check --serve=NAME` take in place of
    /// `[page] pages`.
    pages: Option<page::Pages>,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// Start a dev server on a free port and wait until it answers; print its URL.
    Start(StartArgs),
    /// Stop a dev server of this worktree, or whatever listens on a loopback port.
    Stop {
        /// A server from [dev.servers] [default: web, the [dev] command]
        name: Option<String>,
        /// Stop what listens on this TCP port of loopback, found by its socket, by its process
        /// group; a group that holds this shell stops without it. One in another worktree is
        /// named and left unless --force.
        #[arg(long, value_name = "PORT", conflicts_with = "name", value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
        /// With --port: also stop a listener that runs in another worktree.
        #[arg(long, requires = "port")]
        force: bool,
    },
    /// List the dev servers of every worktree.
    #[command(alias = "list")]
    Ls {
        /// Also list every TCP listener reachable on loopback, with its pid, worktree and
        /// whether kit started it; changes nothing.
        #[arg(long)]
        all: bool,
    },
    /// Serve a folder as static hosting does, in the foreground; meant for [dev] command.
    Serve(serve::Args),
    /// Run a dev server's command and stop it once idle; `start` and `--serve` start it.
    #[command(hide = true)]
    Keep(KeepArgs),
}

#[derive(clap::Args)]
pub struct KeepArgs {
    /// The server's pidfile name.
    key: String,
    /// The server's command.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

#[derive(clap::Args)]
pub struct StartArgs {
    /// A server from [dev.servers] [default: web, the [dev] command]
    name: Option<String>,
    /// Seconds to wait for the server to answer.
    #[arg(long, default_value_t = START_TIMEOUT, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Open the server for the owner through box's `show --port`.
    #[arg(long)]
    open: bool,
}

#[derive(Serialize)]
struct Server {
    name: String,
    worktree: PathBuf,
    url: Option<String>,
    pid: i32,
    /// Seconds since the server started.
    uptime: Option<u64>,
    /// The seconds a warm server stays up after its last use; null for one kept until
    /// `kit dev stop`.
    idle_limit: Option<u64>,
    /// Seconds since a kit command last used it; null while one uses it.
    idle: Option<u64>,
    /// Seconds until it stops for being idle; null when it is kept or in use.
    stops_in: Option<u64>,
    /// No use file records its last use, so its keeper keeps it until the next use.
    idle_unknown: bool,
    log: PathBuf,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Start(args) => start(ctx, args),
        Command::Stop { port: Some(port), force, .. } => stop_port(ctx, port, force),
        Command::Stop { name, .. } => stop(ctx, name.as_deref()),
        Command::Ls { all } => ls(ctx, all),
        Command::Serve(args) => serve::run(args),
        Command::Keep(args) => keep(args),
    }
}

fn start(ctx: &Ctx, args: StartArgs) -> Result<()> {
    let project = project(ctx)?;
    let name = args.name.as_deref().unwrap_or(DEFAULT);
    let up = up(project, &project.root, name, args.timeout, Life::Kept)?;
    report(ctx, name, &up, args.open)
}

/// How long a server `up` starts stays up.
#[derive(Clone, Copy)]
enum Life {
    /// Until `kit dev stop`: `kit dev start`, which also keeps a warm server it finds.
    Kept,
    /// Until no kit command has used it for this many seconds: `--serve`.
    Warm(u64),
    /// Until the command that started it ends: `--compare`'s temporary worktree.
    Run,
}

impl Life {
    /// The idle time the pidfile records.
    fn idle(self) -> Option<u64> {
        match self {
            Life::Warm(idle) => Some(idle),
            Life::Kept | Life::Run => None,
        }
    }
}

/// A server `up` found running or started, with the lock on its starts and the lock that marks
/// it in use.
struct Up {
    key: String,
    record: Record,
    /// How long the server took to answer, when kit started it.
    started: Option<Duration>,
    lock: File,
    using: File,
}

impl Up {
    fn seen(&self) -> String {
        match self.started {
            Some(took) => format!("ready after {:.1}s", took.as_secs_f64()),
            None => "already running".into(),
        }
    }
}

/// Starts server `name` of the project at `root`, the project root of a worktree, and waits
/// until it answers, or waits for the one already running under that root's hash. A running
/// server that no longer accepts connections, or whose command changed in kit.toml, starts
/// again.
fn up(project: &Project, root: &Path, name: &str, timeout: u64, mut life: Life) -> Result<Up> {
    let key = key(root, name)?;
    let (command, ready) = spec(project, name)?;
    // What the pidfile records of the command, to see it change: empty for a guessed one.
    let wanted = command.clone().unwrap_or_default();
    // One start at a time per server, so two calls never start it twice; the keeper takes it to
    // stop an idle server. The wait for the lock has a --timeout of its own, and the start's
    // --timeout counts from the moment kit gets it.
    let lock = lock(&key, name, deadline(Duration::from_secs(timeout))?, timeout)?;
    // The lock file names the project root, so `stop_under` finds a start that has no pidfile yet.
    if lock.set_len(0).and_then(|()| (&lock).write_all(root.as_os_str().as_bytes())).is_err() {
        note(&format!("kit: warning: cannot record {} in the lock of {name}", root.display()));
    }
    let deadline = deadline(Duration::from_secs(timeout))?;
    if let Some(mut record) = process::read(&key)? {
        let running = record.running();
        let mut again = if running { restart(&record, &wanted) } else { None };
        // A server another kit command uses stays as it is: stopping it would fail that command.
        if let Some(why) = again
            && in_use(&key)
        {
            let url = record.url.as_deref().unwrap_or("-");
            note(&format!(
                "kit: {name} {url} {why}, but another kit command uses it: kit uses it as it is"
            ));
            again = None;
        }
        match (running, &record.url) {
            (true, Some(url)) if again.is_none() => {
                let url = format!("{}{ready}", url.trim_end_matches('/'));
                if record.ready {
                    // A server that answered once stays up when it fails now: an agent may be
                    // using it, and a compile error can fail its page for a while.
                    if let Err(error) = until_ready(&key, &record, &url, deadline, timeout, false) {
                        if process::interrupted() == 0 {
                            note(&tail(&record.log));
                        }
                        return Err(error);
                    }
                    if matches!(life, Life::Kept) && record.idle.is_some() {
                        record.idle = None;
                        process::save(&key, &record)?;
                    }
                } else {
                    // A start cut off before the server answered leaves it running unchecked.
                    ready_or_stop(&key, &record, &url, deadline, timeout)?;
                    // The server holds the port lock that start took, under the start's record.
                    if let Some(port) = url::Url::parse(&url).ok().and_then(|url| url.port()) {
                        slot::claim_port(port, record.pid, &format!("{name} dev server"), root);
                    }
                    record.idle = life.idle();
                    mark_ready(&key, &mut record)?;
                }
                let using = using(&key)?;
                return Ok(Up { key, record, started: None, lock, using });
            }
            (true, None) if again.is_none() => {
                let using = using(&key)?;
                return Ok(Up { key, record, started: None, lock, using });
            }
            _ => {}
        }
        if let Some(why) = again {
            let url = record.url.as_deref().unwrap_or("-");
            note(&format!("kit: {name} {url} {why}, kit starts it again"));
            // A server `kit dev start` kept stays kept.
            if record.ready && record.idle.is_none() && matches!(life, Life::Warm(_)) {
                life = Life::Kept;
            }
        }
        stop_server(&key)?;
    }
    // Guessed only now, so a running server is found even when the guess would fail.
    let command = match command {
        Some(command) => command,
        None => guess(root)?,
    };
    let (port, mut port_slot) = slot::port()?;
    let url = format!("http://localhost:{port}/");
    let log = state_dir()?.join("logs").join(format!("{key}.log"));
    let dir = log.parent().context("a log without a directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    File::create(&log).with_context(|| format!("creating {}", log.display()))?;
    let command = command.replace("{port}", &port.to_string());
    let keeper = [kit_exe()?, "dev".into(), "keep".into(), key.clone(), "--".into()];
    let shell = keeper.into_iter().chain(["sh".to_owned(), "-c".to_owned(), command]);
    let shell: Vec<String> = shell.collect();
    // The server holds the port's lock as long as it runs, so a start that is cut off before
    // the server binds its port does not free the port for another worktree.
    // What the previous server's keeper wrote is not this server's.
    let _ = fs::remove_file(exited_path(&key)?);
    let spawned = process::spawn(&key, &shell, root, &log, Some(&url), Some(port_slot.file()));
    let mut record = spawned?;
    let begun = Instant::now();
    // The command goes into the pidfile now, so a later call that finds this start cut off
    // still sees it change.
    record.spec = Some(wanted);
    let using = process::save(&key, &record).and_then(|()| using(&key));
    let using = match using {
        Ok(using) => using,
        Err(error) => {
            if let Err(stop) = stop_server(&key) {
                return Err(error.context(format!("stopping it: {stop:#}")));
            }
            return Err(error);
        }
    };
    let ready = format!("http://localhost:{port}{ready}");
    ready_or_stop(&key, &record, &ready, deadline, timeout)?;
    // Only a server that answered keeps the record: on an error the slot drops unclaimed and
    // empties it.
    port_slot.claim(record.pid, &format!("{name} dev server"), root);
    record.idle = life.idle();
    mark_ready(&key, &mut record)?;
    Ok(Up { key, record, started: Some(begun.elapsed()), lock, using })
}

/// Why the running server of `record` has to start again: its `[dev]` command is no longer
/// `wanted`, or it answered once and no longer accepts connections. None when it can stay.
fn restart(record: &Record, wanted: &str) -> Option<&'static str> {
    if record.spec.as_deref().is_some_and(|spec| spec != wanted) {
        return Some("runs a [dev] command kit.toml no longer has");
    }
    let port = record.url.as_deref().and_then(|url| url::Url::parse(url).ok()?.port())?;
    let refused = record.ready && wait::Target::Port(port).check(Duration::from_secs(2)).is_err();
    refused.then_some("no longer accepts connections")
}

/// The lock that marks server `key` in use: shared, so commands use a server at once, while
/// its keeper stops it only when it gets the lock alone. Taking it counts as a use.
fn using(key: &str) -> Result<File> {
    let path = used_path(key)?;
    let file = File::options()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.lock_shared().with_context(|| format!("locking {}", path.display()))?;
    used(&file);
    Ok(file)
}

/// Whether a kit command uses server `key` now: it holds the use lock.
fn in_use(key: &str) -> bool {
    idle_for(key).is_some_and(|(_, in_use)| in_use)
}

/// Records a use of the server whose use lock is `file`, in the file's modification time.
fn used(file: &File) {
    let _ = file.set_modified(std::time::SystemTime::now());
}

/// `<state>/pids/KEY.exited`: the code the command of server `key` exited with, not 0, while
/// processes it started still run; its keeper writes it.
fn exited_path(key: &str) -> Result<PathBuf> {
    Ok(state_dir()?.join("pids").join(format!("{key}.exited")))
}

/// `<state>/pids/KEY.used`: its lock marks the server in use, its modification time the last
/// use.
fn used_path(key: &str) -> Result<PathBuf> {
    let dir = state_dir()?.join("pids");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir.join(format!("{key}.used")))
}

/// How long ago a kit command last used server `key`, and whether one uses it now.
fn idle_for(key: &str) -> Option<(Duration, bool)> {
    let path = used_path(key).ok()?;
    let file = File::options().append(true).open(&path).ok()?;
    let since = file.metadata().ok()?.modified().ok()?.elapsed().unwrap_or_default();
    let in_use = matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock));
    Some((since, in_use))
}

/// The path of the running kit, for the keeper and `kit dev serve`. Linux names the binary
/// `kit (deleted)` once `cargo install` has replaced it, and the new one is at the old path.
fn kit_exe() -> Result<String> {
    let exe = std::env::current_exe().context("finding kit's own binary")?;
    let exe = exe.to_string_lossy();
    Ok(exe.strip_suffix(" (deleted)").unwrap_or(&exe).to_owned())
}

/// `kit dev keep KEY -- COMMAND`: leads the server's process group, runs COMMAND in it and
/// exits with COMMAND's code once the server's processes have all ended, those COMMAND left
/// running included. While its pidfile records an idle time, it stops the server once no kit
/// command has used it for that long and none uses it. A SIGTERM, as `kit dev stop` sends the
/// group, stops the server the same way.
fn keep(args: KeepArgs) -> Result<()> {
    // On Linux the server's orphaned descendants come to the keeper, which reaps them and so
    // sees when all of them have ended.
    #[cfg(target_os = "linux")]
    // SAFETY: prctl with these arguments only marks this process.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
    }
    // Before the start, so no signal ends the keeper without its server; exec resets the
    // handlers in COMMAND.
    process::catch_signals();
    let (program, rest) = args.command.split_first().context("an empty command")?;
    let child = Process::new(program).args(rest).spawn();
    let child = i32::try_from(child.with_context(|| format!("starting {program}"))?.id())?;
    let me = i32::try_from(std::process::id())?;
    let (begun, mut seen, mut checked) = (Instant::now(), false, Instant::now());
    let (mut code, mut told) = (None, false);
    loop {
        let running = reap(child, &mut code);
        if let Some(code) = code.filter(|_| !left(me, running)) {
            std::process::exit(code);
        }
        // A command that failed and left processes running: a start waiting for the server
        // reads it in KEY.exited.
        if let Some(failed) = code.filter(|&code| code != 0 && !told) {
            told = true;
            if let Ok(path) =
                state_dir().map(|state| state.join("pids").join(format!("{}.exited", args.key)))
            {
                let _ = fs::write(path, failed.to_string());
            }
        }
        if process::interrupted() != 0 {
            retire(&args.key, me, Vec::new());
        }
        if checked.elapsed() >= KEEPER_CHECK {
            checked = Instant::now();
            match process::read(&args.key) {
                Ok(Some(record)) if record.pid == me => {
                    seen = true;
                    if let Some(idle) = record.idle.filter(|_| record.ready)
                        && let Some(locks) = idle_locks(&args.key, Duration::from_secs(idle))
                    {
                        println!("kit: unused for {}, stopping", age(idle));
                        retire(&args.key, me, locks);
                    }
                }
                // A pidfile that is gone or names another server, once it named this one, or
                // that never came: nothing could stop the server any more.
                Ok(_) if seen || begun.elapsed() > Duration::from_secs(60) => {
                    println!("kit: the pidfile {} no longer names this server, stopping", args.key);
                    retire(&args.key, me, Vec::new());
                }
                _ => {}
            }
        }
        thread::sleep(wait::POLL);
    }
}

/// Reaps the keeper's ended children and puts `child`'s exit code in `code` once it has ended;
/// whether a child of the keeper still runs.
fn reap(child: i32, code: &mut Option<i32>) -> bool {
    loop {
        let mut status = 0;
        // SAFETY: WNOHANG returns at once and writes only into `status`.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if pid == 0 {
            return true;
        }
        if pid < 0 {
            // ECHILD: no child left; EINTR: a signal came, so look again later.
            return std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR);
        }
        if pid == child {
            *code = Some(match libc::WIFEXITED(status) {
                true => libc::WEXITSTATUS(status),
                false => 128 + libc::WTERMSIG(status),
            });
        }
    }
}

/// Whether a process of the server the keeper `me` leads is left, given whether a child of the
/// keeper still `running`. On Linux every descendant whose parent ended is the keeper's child;
/// elsewhere one may be left in the group without being its child.
fn left(me: i32, running: bool) -> bool {
    running || (cfg!(not(target_os = "linux")) && group_others(me))
}

/// Whether the process group `me` leads has a process other than `me`.
#[cfg(target_os = "macos")]
fn group_others(me: i32) -> bool {
    let mut pids = [0 as libc::pid_t; 256];
    let size = libc::c_int::try_from(std::mem::size_of_val(&pids)).unwrap_or(0);
    // SAFETY: the buffer holds `size` bytes of pids, which the call fills in.
    let bytes = unsafe { libc::proc_listpgrppids(me, pids.as_mut_ptr().cast(), size) };
    let count = usize::try_from(bytes).unwrap_or(0) / std::mem::size_of::<libc::pid_t>();
    pids.iter().take(count).any(|&pid| pid > 0 && pid != me)
}

#[cfg(not(target_os = "macos"))]
fn group_others(_me: i32) -> bool {
    false
}

/// The keeper's children that left its group `me`, the subreaper's orphans among them, each
/// with the group it leads, or None when it joined a group it does not lead.
#[cfg(target_os = "linux")]
fn strays(me: i32) -> Vec<(i32, Option<i32>)> {
    let stats = process::stats().into_iter();
    let found = stats.filter(|(_, stat)| stat.parent == me && stat.group != me);
    found.map(|(pid, stat)| (pid, (stat.group == pid).then_some(stat.group))).collect()
}

#[cfg(not(target_os = "linux"))]
fn strays(_me: i32) -> Vec<(i32, Option<i32>)> {
    Vec::new()
}

/// Sends `signal` to the keeper's children outside its group `me` that `done` does not list
/// yet, the whole group of one that leads its own, else the child alone, and lists them there.
fn signal_strays(me: i32, signal: i32, done: &mut Vec<i32>) {
    for (pid, group) in strays(me) {
        if done.contains(&pid) {
            continue;
        }
        done.push(pid);
        match group {
            Some(group) => process::signal_group(group, signal),
            // SAFETY: kill has no memory effects; a process that is gone gives ESRCH.
            None => unsafe {
                libc::kill(pid, signal);
            },
        }
    }
}

/// The start lock and the use lock of server `key`, alone, when no kit command has used it for
/// `idle`; None while one uses or starts it.
fn idle_locks(key: &str, idle: Duration) -> Option<Vec<File>> {
    let (since, in_use) = idle_for(key)?;
    if in_use || since < idle {
        return None;
    }
    let start = try_lock(key).ok()??;
    let use_lock = File::options().append(true).open(used_path(key).ok()?).ok()?;
    use_lock.try_lock().ok()?;
    // A use between the check and the locks.
    let since = use_lock.metadata().ok()?.modified().ok()?.elapsed().unwrap_or_default();
    (since >= idle).then(|| vec![start, use_lock])
}

/// Ends the server the keeper `me` leads: SIGTERM to its group and to its children outside it
/// (the groups they lead), SIGKILL once its processes have ended or after `GRACE`, and the pidfile
/// removed in between. The keeper holds `locks` until it dies with the group, so no start
/// begins before the server has gone.
fn retire(key: &str, me: i32, locks: Vec<File>) -> ! {
    // SAFETY: ignoring SIGTERM only keeps the keeper alive through its own signal.
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    let mut termed = Vec::new();
    signal_strays(me, libc::SIGTERM, &mut termed);
    process::signal_group(me, libc::SIGTERM);
    let deadline = Instant::now() + GRACE;
    let (mut code, mut rounds) = (None, 0u32);
    while left(me, reap(0, &mut code)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
        // A process of the server in a group of its own becomes the keeper's child once its
        // parent has ended.
        rounds += 1;
        if rounds.is_multiple_of(5) {
            signal_strays(me, libc::SIGTERM, &mut termed);
        }
    }
    let _ = process::forget(key, me);
    let _ = std::io::stdout().flush();
    // The group last: the keeper dies with it.
    signal_strays(me, libc::SIGKILL, &mut Vec::new());
    process::signal_group(me, libc::SIGKILL);
    drop(locks);
    std::process::exit(0)
}

/// Stops the server the pidfile `key` names and removes the pidfile if it still names it. The
/// keeper alone gets SIGTERM and stops the server as an idle stop does; the group gets SIGKILL
/// only when the keeper is still there 3 seconds after its own deadline. A group whose keeper is
/// gone, and a server a kit older than this started without one, get SIGTERM and SIGKILL after
/// `GRACE`.
fn stop_server(key: &str) -> Result<Option<Record>> {
    let Some(record) = process::read(key)? else { return Ok(None) };
    let keeper = record.command.get(1..3).is_some_and(|words| words == ["dev", "keep"]);
    if !keeper {
        return process::stop(key, GRACE);
    }
    if record.running() {
        let grace = if record.leader_running() {
            // SAFETY: kill has no memory effects; a process that is gone gives ESRCH.
            unsafe { libc::kill(record.pid, libc::SIGTERM) };
            let deadline = Instant::now() + GRACE + Duration::from_secs(3);
            while record.leader_running() && Instant::now() < deadline {
                // SAFETY: WNOHANG returns at once, with ECHILD when the keeper is not kit's child.
                unsafe { libc::waitpid(record.pid, std::ptr::null_mut(), libc::WNOHANG) };
                thread::sleep(Duration::from_millis(50));
            }
            Duration::from_millis(500)
        } else {
            // The keeper is gone and nothing else will stop its group.
            process::signal_group(record.pgid, libc::SIGTERM);
            GRACE
        };
        if !record.gone_within(grace) {
            process::signal_group(record.pgid, libc::SIGKILL);
            if !record.gone_within(Duration::from_secs(2)) {
                bail!("process group {} survived SIGKILL", record.pgid);
            }
        }
    }
    process::forget_record(key, &record)?;
    Ok(Some(record))
}

/// `KIT_DEV_IDLE`: the seconds a server `--serve` starts stays up after its last use.
fn idle_limit() -> Result<u64> {
    match std::env::var("KIT_DEV_IDLE") {
        Err(_) => Ok(IDLE),
        Ok(text) => text.trim().parse().map_err(|_| {
            usage(format!("KIT_DEV_IDLE={text:?}: not a number of seconds, such as 600"))
        }),
    }
}

/// The dev server of `--serve` and the URL of a path on it. Dropping it records the use, and
/// stops the server when kit started it in a temporary worktree.
pub struct Served {
    pub url: String,
    /// The pidfile name of a server kit started in a temporary worktree.
    key: Option<String>,
    /// The lock that marks the server in use.
    using: Option<File>,
}

/// A server `--serve` started and has not stopped yet.
struct Started {
    key: String,
    name: String,
    /// In a temporary worktree: its log and lock go with it.
    temporary: bool,
    /// The start lock, which keeps other starts waiting while kit uses the server.
    lock: File,
}

/// The servers `--serve` started, for `stop_served`.
static SERVED: Mutex<Vec<Started>> = Mutex::new(Vec::new());

/// `path` on a stand-in server, or exit 2 for a target that is not a path there, so a command
/// checks its target before a server starts.
pub fn stand_in(path: &str) -> Result<String> {
    Ok(on_server(&url::Url::parse("http://localhost/")?, path)?.into())
}

/// The project of `--serve=NAME`, or exit 2 outside a project or for a NAME kit.toml does not
/// define, so a command checks them before it makes anything.
pub fn served_project<'a>(ctx: &'a Ctx, name: &str) -> Result<&'a Project> {
    let project = ctx.project.as_ref();
    let project = project.ok_or_else(|| {
        usage_project("--serve runs in a git worktree or a directory with kit.toml")
    })?;
    spec(project, name)?;
    Ok(project)
}

/// The pages of server `name`: its `pages` in `[dev.servers.NAME]`, else `[page] pages`; and
/// the key they come from, for messages.
pub fn pages<'a>(project: &'a Project, name: &str) -> (&'a page::Pages, String) {
    // `web` is `[dev]`, so a `[dev.servers.web]`, which `--serve` refuses, gives no pages.
    let server = project.config.dev.servers.get(name).filter(|_| name != DEFAULT);
    match server.and_then(|server| server.pages.as_ref()) {
        Some(pages) => (pages, format!("[dev.servers.{name}] pages")),
        None => (&project.config.page.pages, "[page] pages".into()),
    }
}

/// Starts the project's server `name`, or takes the one the worktree runs, for a command that
/// opens `path` on it.
pub fn serve(ctx: &Ctx, name: &str, path: &str) -> Result<Served> {
    // Checked on a stand-in base first, so a target that leaves the server starts nothing.
    stand_in(path)?;
    let project = served_project(ctx, name)?;
    serve_in(project, &project.root, name, path, None)
}

/// As `serve`, in the worktree at `root`; `at` names the commit of a temporary worktree, whose
/// server kit always starts and whose log goes when it stops.
pub fn serve_in(
    project: &Project,
    root: &Path,
    name: &str,
    path: &str,
    at: Option<&str>,
) -> Result<Served> {
    let life = if at.is_some() { Life::Run } else { Life::Warm(idle_limit()?) };
    // A signal then ends the waits early, and kit stops a server it started before it exits.
    process::catch_signals();
    let up = match up(project, root, name, START_TIMEOUT, life) {
        Ok(up) => up,
        Err(error) => {
            // The temporary worktree's key is new each run, so nothing else would stop a server
            // left running there or remove its files; they stay only with a server kit could
            // not stop.
            if at.is_some()
                && let Ok(key) = key(root, name)
            {
                let stopped = match try_lock(&key) {
                    Ok(Some(lock)) => stop_server(&key).map(|_| remove_files(&key, &lock)),
                    Ok(None) => Err(anyhow!("another kit command holds its start lock")),
                    Err(error) => Err(error),
                };
                if let Err(stop) = stopped {
                    note(&format!(
                        "kit: warning: stopping {name}: {stop:#}; its log and lock stay"
                    ));
                }
            }
            return Err(error);
        }
    };
    let (seen, base) = (up.seen(), up.record.url.clone().unwrap_or_default());
    // Built before anything else can fail, so a server kit started is stopped on any error.
    let mut served = Served { url: String::new(), key: None, using: Some(up.using) };
    let line = match (up.started, life) {
        (Some(_), Life::Run) => {
            let (key, name, temporary) = (up.key.clone(), name.to_owned(), at.is_some());
            served_keys().push(Started { key, name, temporary, lock: up.lock });
            served.key = Some(up.key);
            format!("{seen}, kit stops it after the run")
        }
        (Some(_), _) => match up.record.idle {
            Some(idle) => {
                format!("{seen}, stays up {} after its last use (kit dev stop)", age(idle))
            }
            None => format!("{seen}, stays up until kit dev stop"),
        },
        (None, _) => "already up".into(),
    };
    let at = at.map(|at| format!(" at {at}")).unwrap_or_default();
    note(&format!("kit: {name}{at} {base} {line}"));
    let base =
        url::Url::parse(&base).map_err(|_| anyhow!("{name} {base:?}: cannot open {path} on it"))?;
    served.url = on_server(&base, path)?.into();
    Ok(served)
}

/// `path` on the server at `base`, or exit 2 for a target that is not a path there.
fn on_server(base: &url::Url, path: &str) -> Result<url::Url> {
    let url = Some(path).filter(|path| path.starts_with('/'));
    url.and_then(|path| page::on_site(base, path))
        .ok_or_else(|| usage(format!("{path}: with --serve the target is a path such as /pricing")))
}

fn served_keys() -> MutexGuard<'static, Vec<Started>> {
    SERVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops the servers `--serve` started in a temporary worktree that have not been stopped yet:
/// when a signal interrupts the browser, which exits without dropping `Served`.
pub fn stop_served() {
    let started = std::mem::take(&mut *served_keys());
    started.into_iter().for_each(stop_started);
}

fn stop_started(started: Started) {
    match stop_server(&started.key) {
        Err(error) => note(&format!(
            "kit: warning: stopping {}: {error:#}; its log and lock stay",
            started.name
        )),
        Ok(_) if started.temporary => remove_files(&started.key, &started.lock),
        Ok(_) => {}
    }
}

/// Stops the servers that run in the folder at `path`, a temporary worktree a killed kit left,
/// and removes their files: their key is that worktree's, which no later call names. False,
/// after a warning each, when one may still run there.
pub fn stop_in(path: &Path) -> bool {
    let stopping = stop_under(path, Path::new(""));
    let mut stopped = true;
    for (key, result) in &stopping.servers {
        if let Err(error) = result {
            note(&format!("kit: warning: stopping {key}: {error}"));
            stopped = false;
        }
    }
    stopping.finish();
    stopped
}

/// The servers `stop_under` stopped, or could not, in a worktree about to go.
pub struct Stopping {
    /// Each server's `NAME pid PID`, or its pidfile name when kit cannot read the pidfile, and
    /// the pid kit stopped, or why the server may still run and how to stop it; a server that
    /// had ended already is left out.
    pub servers: Vec<(String, Result<i32, String>)>,
    /// The start locks kit took, held so no server starts there before the worktree has gone.
    held: BTreeMap<String, File>,
    /// The servers whose start lock kit could not take, reported once.
    failed: Vec<String>,
}

impl Stopping {
    /// Removes the logs, use files and start locks of the servers that are gone, and lets the
    /// starts that waited for them go on; call it once the worktree has gone, or stays.
    pub fn finish(self) {
        // A pidfile that is still there, or that kit cannot read, is a server that may run.
        let gone = |key: &str| matches!(process::read(key), Ok(None));
        for (key, lock) in self.held.into_iter().filter(|(key, _)| gone(key)) {
            remove_files(&key, &lock);
        }
    }

    /// Takes the start lock of server `key`, waiting for a start that holds it; false, with the
    /// reason among the servers, when it cannot.
    fn take(&mut self, key: &str, name: &str) -> bool {
        if self.held.contains_key(key) {
            return true;
        }
        if self.failed.iter().any(|failed| failed == key) {
            return false;
        }
        let wait = Instant::now() + Duration::from_secs(START_TIMEOUT);
        match lock(key, name, wait, START_TIMEOUT) {
            Ok(lock) => {
                self.held.insert(key.to_owned(), lock);
                true
            }
            Err(error) => {
                self.servers.push((name.to_owned(), Err(format!("{error:#}"))));
                self.failed.push(key.to_owned());
                false
            }
        }
    }
}

/// Stops the servers that run in the folder at `path` or below, a worktree about to go whose
/// project is in its folder `dir`, each under its start lock, which it keeps. First it takes the
/// start locks whose files name a project root there, so a start that has no pidfile yet
/// finishes first; then it reads the pidfiles. A pidfile kit cannot read, and a lock file a
/// kit older than this left empty, count when the name holds the hash of that project's root.
pub fn stop_under(path: &Path, dir: &Path) -> Stopping {
    let mut stopping = Stopping { servers: Vec::new(), held: BTreeMap::new(), failed: Vec::new() };
    let real = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    // A join with an empty folder would add a slash the project root lacks.
    let root = |top: &Path| match dir.as_os_str().is_empty() {
        true => root_hash(top),
        false => root_hash(&top.join(dir)),
    };
    let hashes = [root(path), root(&real)];
    let ours = |key: &str| {
        let hash = key.get(PREFIX.len()..PREFIX.len() + 16);
        hash.is_some_and(|hash| hashes.iter().any(|ours| ours == hash))
    };
    let name_of = |key: &str| key.get(PREFIX.len() + 17..).unwrap_or(key).to_owned();
    let inside = |dir: &Path| {
        let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
        dir.starts_with(path) || canonical.starts_with(&real)
    };
    // A lock file names the project root of the start that took it; one a kit older than this
    // wrote is empty and counts by its hash.
    for (key, root) in lock_keys() {
        let ours = match root {
            Some(root) => inside(&root),
            None => ours(&key),
        };
        if ours {
            stopping.take(&key, &name_of(&key));
        }
    }
    let under = |record: &Record| inside(&record.cwd);
    let unreadable = |key: &str, error: anyhow::Error| {
        let pidfile = state_dir().map(|state| state.join("pids").join(format!("{key}.json")));
        let pidfile = pidfile.map(|path| path.display().to_string()).unwrap_or_default();
        format!(
            "kit cannot read its pidfile: {error:#}; remove {pidfile} once its server has ended"
        )
    };
    let Ok(keys) = process::list(PREFIX) else { return stopping };
    for key in keys {
        let name = name_of(&key);
        match process::read(&key) {
            Ok(Some(record)) if under(&record) => {}
            Ok(_) => continue,
            Err(error) => {
                if ours(&key) {
                    stopping.servers.push((key.clone(), Err(unreadable(&key, error))));
                }
                continue;
            }
        }
        if !stopping.take(&key, &name) {
            continue;
        }
        // Read again under the lock: a start or a stop may have replaced it meanwhile.
        let record = match process::read(&key) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            Err(error) => {
                stopping.servers.push((key.clone(), Err(unreadable(&key, error))));
                continue;
            }
        };
        let running = record.running();
        let what = format!("{name} pid {}", record.pid);
        match stop_server(&key) {
            Ok(_) if running => stopping.servers.push((what, Ok(record.pid))),
            Ok(_) => {}
            Err(error) => {
                // Its files stay with it.
                stopping.held.remove(&key);
                let cwd = record.cwd.display();
                let how = format!("stop it with kit dev stop {name} in {cwd}");
                let how = format!("{how}, or end its process group {}", record.pgid);
                stopping.servers.push((what, Err(format!("{error:#}; {how}"))));
            }
        }
    }
    stopping
}

/// The keys of the servers that have a start lock file, with the project root it names.
fn lock_keys() -> Vec<(String, Option<PathBuf>)> {
    let Ok(state) = state_dir() else { return Vec::new() };
    let pids = state.join("pids");
    let Ok(entries) = fs::read_dir(&pids) else { return Vec::new() };
    let names = entries.flatten().filter_map(|entry| entry.file_name().into_string().ok());
    let keys = names.filter_map(|name| Some(name.strip_suffix(".lock")?.to_owned()));
    let keys = keys.filter(|key| key.starts_with(PREFIX));
    let root = |key: &str| {
        let bytes = fs::read(pids.join(format!("{key}.lock"))).ok()?;
        let root = PathBuf::from(std::ffi::OsStr::from_bytes(&bytes));
        root.is_absolute().then_some(root)
    };
    keys.map(|key| {
        let root = root(&key);
        (key, root)
    })
    .collect()
}

/// Removes the log, the use and exit files and the start lock of the server `key` names, which has gone,
/// while kit holds its start lock `lock`: no command uses a server it cannot start, and a start
/// waiting for the lock takes the next lock file (see `try_lock`).
fn remove_files(key: &str, lock: &File) {
    if let Ok(state) = state_dir() {
        let _ = fs::remove_file(state.join("logs").join(format!("{key}.log")));
        let pids = state.join("pids");
        let _ = fs::remove_file(pids.join(format!("{key}.used")));
        let _ = fs::remove_file(pids.join(format!("{key}.exited")));
        let path = pids.join(format!("{key}.lock"));
        if slot::still_at(lock, &path) {
            let _ = fs::remove_file(path);
        }
    }
}

/// A line on stderr, lost where eprintln! would panic: after SIGHUP the terminal may be gone.
fn note(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(using) = self.using.take() {
            used(&using);
        }
        let Some(key) = &self.key else { return };
        let mut keys = served_keys();
        let at = keys.iter().position(|started| &started.key == key);
        let started = at.map(|at| keys.remove(at));
        drop(keys);
        if let Some(started) = started {
            stop_started(started);
        }
    }
}

/// Records in the pidfile that the server has answered, so a later start never stops it.
fn mark_ready(key: &str, record: &mut Record) -> Result<()> {
    record.ready = true;
    process::save(key, record)
}

/// Waits until `url` answers 200; prints the end of the log and stops the server when it exits
/// first or `deadline` passes.
fn ready_or_stop(
    key: &str,
    record: &Record,
    url: &str,
    deadline: Instant,
    timeout: u64,
) -> Result<()> {
    if let Err(error) = until_ready(key, record, url, deadline, timeout, true) {
        if process::interrupted() == 0 {
            note(&tail(&record.log));
        }
        if let Err(stop) = stop_server(key) {
            return Err(error.context(format!("stopping it: {stop:#}")));
        }
        return Err(error);
    }
    Ok(())
}

/// Waits until `url` answers 200, while the server runs. A request may take all the time left,
/// since a page compiled on its first request can take longer than kit wait's 5 seconds. A
/// server that is `starting` is checked as often as `wait::poll_after` says; one that answered
/// before and fails now is checked every `wait::POLL`.
fn until_ready(
    key: &str,
    record: &Record,
    url: &str,
    deadline: Instant,
    timeout: u64,
    starting: bool,
) -> Result<()> {
    let checker = Checker::new(wait::Target::url(url.to_owned(), Some(200), vec![])?);
    let begun = Instant::now();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let checked = checker.check(left).map_err(|panicked| anyhow!("{url}: {panicked}"))?;
        // Also after a request that succeeded: the signal came while it ran.
        if process::interrupted() != 0 {
            bail!("{url}: interrupted");
        }
        let seen = match checked {
            Ok(_) => return Ok(()),
            Err(seen) => seen,
        };
        // The keeper, the group's leader, runs as long as anything the command started.
        if !process::alive(record.pid) {
            bail!("{url}: the server exited before it answered");
        }
        // A command that failed but left processes running, as its keeper records; a server
        // that answered once is waited for as before.
        let exited = exited_path(key).ok().filter(|_| !record.ready);
        if let Some(code) = exited.and_then(|path| fs::read_to_string(path).ok()) {
            bail!("{url}: the server's command exited with {} before it answered", code.trim());
        }
        if Instant::now() >= deadline {
            bail!("{url}: gave up after {timeout}s: {seen}");
        }
        let poll = if starting { wait::poll_after(begun) } else { wait::POLL };
        thread::sleep(poll.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// The name of the thread that runs a wait's checks.
pub(crate) const CHECKER: &str = "kit-wait-check";

/// One thread that runs the checks of a wait, so a signal ends the wait within `wait::POLL`
/// instead of after a request that can take all the time left; that request runs on until kit
/// exits. The thread ends once its last check is done and the `Checker` is gone, or after a
/// check that panicked.
struct Checker {
    asks: mpsc::Sender<Duration>,
    /// A check's result, or the line that says the check panicked.
    answers: mpsc::Receiver<Result<Result<String, String>, String>>,
}

impl Checker {
    fn new(target: wait::Target) -> Checker {
        let (asks, asked) = mpsc::channel::<Duration>();
        let (answer, answers) = mpsc::channel();
        // The panic hook in main.rs prints nothing for this thread's panics: the wait's own
        // line says the check panicked.
        thread::Builder::new()
            .name(CHECKER.into())
            .spawn(move || {
                for limit in asked {
                    // A check that panics fails the wait: asking again would panic again.
                    let checked = panic::catch_unwind(AssertUnwindSafe(|| target.check(limit)));
                    let panicked = checked.is_err();
                    let checked = checked.map_err(|payload| {
                        let text = payload.downcast_ref::<&str>().map(|text| text.to_string());
                        let text = text.or_else(|| payload.downcast_ref::<String>().cloned());
                        let text = text.as_deref().and_then(|text| text.lines().next());
                        format!("the check panicked: {}", text.unwrap_or("-"))
                    });
                    if answer.send(checked).is_err() || panicked {
                        break;
                    }
                }
            })
            .expect("spawn the thread of a wait's checks");
        Checker { asks, answers }
    }

    /// `target.check(limit)` on the thread; Err with one line when the check panicked.
    fn check(&self, limit: Duration) -> Result<Result<String, String>, String> {
        if self.asks.send(limit).is_err() {
            return Ok(Err("the request failed".into()));
        }
        let interrupted = || (process::interrupted() != 0).then_some("interrupted".to_owned());
        match wait::answer(&self.answers, wait::POLL, interrupted) {
            Ok(Some(checked)) => checked,
            Ok(None) => Ok(Err("the request failed".into())),
            Err(reason) => Ok(Err(reason)),
        }
    }
}

fn report(ctx: &Ctx, name: &str, up: &Up, open: bool) -> Result<()> {
    let server = server(name, &up.record);
    if ctx.json {
        let mut json = serde_json::to_value(&server)?;
        json["started"] = up.started.is_some().into();
        json["ready_after"] = up.started.map(|took| took.as_secs_f64()).into();
        print_json(&json)?;
    } else {
        let url = server.url.as_deref().unwrap_or("-");
        let seen = up.seen();
        println!("{name} {url} {seen}, pid {}, log {}", server.pid, server.log.display());
    }
    if open {
        show(server.url.as_deref());
    }
    Ok(())
}

/// Puts the server in front of the owner through box's `show`, whose notice stays off kit's
/// output; a warning where it fails.
fn show(url: Option<&str>) {
    let port = url.and_then(|url| url::Url::parse(url).ok()?.port());
    let (Some(show), Some(port)) = (tools::on_path("show"), port) else {
        eprintln!("kit: warning: no `show` on PATH to open the server with");
        return;
    };
    let shown =
        Process::new(show).arg("--port").arg(port.to_string()).stdout(Stdio::null()).status();
    match shown {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("kit: warning: show --port {port} exited with {status}"),
        Err(error) => eprintln!("kit: warning: show --port {port}: {error}"),
    }
}

fn stop(ctx: &Ctx, name: Option<&str>) -> Result<()> {
    let project = project(ctx)?;
    let name = name.unwrap_or(DEFAULT);
    let key = key(&project.root, name)?;
    let running = process::read(&key)?.is_some_and(|record| record.running());
    let record = stop_server(&key)?.filter(|_| running);
    let left = record.as_ref().and_then(still_listening);
    if ctx.json {
        let pid = record.as_ref().map(|record| record.pid);
        let listening = left.as_ref().map(|(_, pid, _)| pid);
        let stopped = serde_json::json!({
            "name": name, "stopped": running, "pid": pid, "still_listening": listening,
        });
        print_json(&stopped)?;
    } else {
        match &record {
            Some(record) => println!("{name} stopped, pid {}", record.pid),
            None => println!("{name} is not running in {}", project.root.display()),
        }
    }
    if let Some((port, pid, listener)) = left {
        let command = listener.command.as_deref().unwrap_or("-");
        let folder = listener.worktree.map_or("-".into(), |folder| folder.display().to_string());
        bail!(
            "port {port} still listens after the stop: pid {pid} {command} in {folder}, outside \
             the server's process group; kit dev stop --port {port} stops it"
        );
    }
    Ok(())
}

/// What still listens on the port of the stopped server `record`, with the port and its pid, once
/// it has had a second to let go. The keeper held the port's lock until it ended, so no other
/// server took the port; a listener of another kit process (a dev server, a lease) is left out,
/// but not one that holds the port's lock. On the Mac, which has no subreaper, a process of the
/// server that left its group (`setsid`, a detached child) survives the stop and keeps the port.
fn still_listening(record: &Record) -> Option<(u16, i32, listen::Listener)> {
    let port = url::Url::parse(record.url.as_deref()?).ok()?.port_or_known_default()?;
    let mut servers = BTreeMap::new();
    for key in process::list(PREFIX).ok()? {
        if let Some(record) = process::read(&key).ok().flatten().filter(Record::running) {
            servers.insert(record.pgid, name_of(&key).to_owned());
        }
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let listeners = listen::listeners(&servers, Some(port)).ok()?;
        let stray = |listener: &listen::Listener| {
            listener.kit.as_deref().is_none_or(|kit| kit == "kit port lock")
        };
        let left = listeners.into_iter().filter(stray).find_map(|l| Some((l.pid?, l)));
        match left {
            Some((pid, listener)) if Instant::now() >= deadline => {
                return Some((port, pid, listener));
            }
            Some(_) => thread::sleep(Duration::from_millis(100)),
            None => return None,
        }
    }
}

/// `kit dev stop --port`: stops the listeners of loopback port `port`.
fn stop_port(ctx: &Ctx, port: u16, force: bool) -> Result<()> {
    // The groups of the running servers: their names for the listing, their pidfiles to stop.
    let (mut names, mut keys) = (BTreeMap::new(), BTreeMap::new());
    for key in process::list(PREFIX)? {
        let Some(record) = process::read(&key)?.filter(Record::running) else { continue };
        names.insert(record.pgid, name_of(&key).to_owned());
        keys.insert(record.pgid, key);
    }
    let here = ctx.project.as_ref().map(Project::repo_root);
    let request = port::Request { port, force, here, json: ctx.json };
    let listeners = listen::listeners(&names, Some(port))?;
    let relist = || listen::listeners(&names, Some(port));
    port::run(&request, listeners, &keys, |key| stop_server(key).map(drop), relist)
}

/// Lists the servers of every worktree and removes the pidfiles of those that ended; with
/// `all` it lists the loopback listeners too and removes nothing.
fn ls(ctx: &Ctx, all: bool) -> Result<()> {
    let mut servers = Vec::new();
    // The process groups of the running servers, to tell the listeners kit started.
    let mut groups = BTreeMap::new();
    for key in process::list(PREFIX)? {
        let Some(record) = process::read(&key)? else { continue };
        if !record.running() {
            if all {
                continue;
            }
            // Only under the lock that starts hold, and only the record seen to have ended, so
            // a start that replaces it meanwhile keeps its server and its pidfile.
            if let Some(_lock) = try_lock(&key)? {
                process::forget_record(&key, &record)?;
            }
            continue;
        }
        // The root hash is 16 hex digits and a dash.
        let name = key.get(PREFIX.len() + 17..).unwrap_or(&key);
        groups.insert(record.pgid, name.to_owned());
        let mut server = server(name, &record);
        if let Some(limit) = record.idle {
            // Without a use file the keeper keeps the server until a command uses it again.
            server.idle_unknown = true;
            if let Some((since, in_use)) = idle_for(&key) {
                server.idle_unknown = false;
                if !in_use {
                    server.idle = Some(since.as_secs());
                    server.stops_in = Some(limit.saturating_sub(since.as_secs()));
                }
            }
        }
        servers.push(server);
    }
    let listeners = if all { Some(listen::listeners(&groups, None)?) } else { None };
    if ctx.json {
        return match listeners {
            Some(listeners) => print_json(&serde_json::json!({
                "servers": servers,
                "listeners": listeners,
            })),
            None => print_json(&servers),
        };
    }
    if servers.is_empty() {
        println!("no dev servers");
    }
    for server in servers {
        let url = server.url.as_deref().unwrap_or("-");
        let uptime = server.uptime.map_or("-".into(), age);
        let life = match (server.idle_limit, server.idle, server.stops_in) {
            (None, _, _) => "until kit dev stop".into(),
            (Some(_), _, _) if server.idle_unknown => {
                "idle unknown, kept until its next use".into()
            }
            (Some(_), Some(idle), Some(left)) => {
                format!("idle {}, stops in {}", age(idle), age(left))
            }
            (Some(_), _, _) => "in use".into(),
        };
        println!(
            "{} {} {url} pid {} up {uptime}, {life}, log {}",
            server.name,
            server.worktree.display(),
            server.pid,
            server.log.display()
        );
    }
    match listeners {
        Some(listeners) if listeners.is_empty() => println!("no listeners on loopback"),
        Some(listeners) => {
            listeners.iter().for_each(|listener| println!("{}", listen::line(listener)))
        }
        None => {}
    }
    Ok(())
}

fn server(name: &str, record: &Record) -> Server {
    Server {
        name: name.to_owned(),
        worktree: record.cwd.clone(),
        url: record.url.clone(),
        pid: record.pid,
        uptime: record.uptime().map(|uptime| uptime.as_secs()),
        idle_limit: record.idle,
        idle: None,
        stops_in: None,
        idle_unknown: false,
        log: record.log.clone(),
    }
}

fn project(ctx: &Ctx) -> Result<&Project> {
    let project = ctx.project.as_ref();
    project
        .ok_or_else(|| usage_project("kit dev runs in a git worktree or a directory with kit.toml"))
}

/// The server name of a pidfile name `dev-<root hash>-NAME`, as `key` makes it; the hash is 16
/// hex digits.
fn name_of(key: &str) -> &str {
    key.get(PREFIX.len() + 17..).unwrap_or(key)
}

/// The pidfile name of server `name` of the project at `root`: `dev-<root hash>-NAME`.
fn key(root: &Path, name: &str) -> Result<String> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || !name.chars().all(valid) {
        return Err(usage(format!("{name:?}: a server name takes letters, digits, - and _")));
    }
    Ok(format!("{PREFIX}{}-{name}", root_hash(root)))
}

/// FNV-1a of `bytes`, stable across Rust releases, unlike DefaultHasher.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_from(0xcbf2_9ce4_8422_2325, bytes)
}

/// FNV-1a continued from `hash` over `bytes`.
pub fn fnv1a_from(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

/// The lock on the starts of server `name`, `key` on disk. kit waits for it until `deadline`, and
/// says so when another start, a `--compare` run or the keeper stopping it holds it.
fn lock(key: &str, name: &str, deadline: Instant, timeout: u64) -> Result<File> {
    let mut waiting = false;
    loop {
        if let Some(file) = try_lock(key)? {
            return Ok(file);
        }
        if process::interrupted() != 0 {
            bail!("{name}: interrupted");
        }
        if Instant::now() >= deadline {
            bail!("{name}: another kit command kept starting or stopping it for {timeout}s");
        }
        if !waiting {
            note(&format!("kit: waiting for another kit command that starts or stops {name}"));
            waiting = true;
        }
        thread::sleep(wait::POLL);
    }
}

/// The lock on the starts of the server `key` names, or None while another command holds it.
fn try_lock(key: &str) -> Result<Option<File>> {
    let path = state_dir()?.join("pids").join(format!("{key}.lock"));
    let dir = path.parent().context("a lock without a directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    loop {
        let Some(lock) = slot::try_lock(&path)? else { return Ok(None) };
        // A stop that removed the lock file while kit took it leaves the next one at the path.
        if slot::still_at(&lock, &path) {
            return Ok(Some(lock));
        }
    }
}

/// The command template of server `name`, None when kit has to guess it, and its ready path.
fn spec(project: &Project, name: &str) -> Result<(Option<String>, String)> {
    let dev = &project.config.dev;
    if dev.servers.contains_key(DEFAULT) {
        return Err(usage(format!("[dev.servers.{DEFAULT}]: {DEFAULT} is the [dev] command")));
    }
    let (command, ready) = if name == DEFAULT {
        (dev.command.clone(), dev.ready.clone())
    } else {
        let server = dev.servers.get(name);
        let server = server.ok_or_else(|| usage(format!("no [dev.servers.{name}] in kit.toml")))?;
        // An empty list would quietly take the sitemap in site check.
        if let Some(page::Pages::List(paths)) = &server.pages
            && paths.is_empty()
        {
            return Err(usage(format!(
                "[dev.servers.{name}] pages is empty: list paths, or leave it out for [page] pages"
            )));
        }
        (Some(server.command.clone()), server.ready.clone())
    };
    if let Some(command) = command.as_ref().filter(|command| !command.contains("{port}")) {
        return Err(usage(format!("dev command {command:?} has no {{port}} for the port")));
    }
    let ready = ready.unwrap_or_else(|| "/".into());
    if !ready.starts_with('/') {
        return Err(usage(format!("dev ready path {ready:?} does not start with /")));
    }
    Ok((command, ready))
}

/// The dev command of a project without `[dev] command`: its package.json `dev` script when
/// that runs astro, next or vite, else `kit dev serve` for a folder with index.html.
fn guess(root: &Path) -> Result<String> {
    let package = root.join("package.json");
    if let Ok(text) = fs::read_to_string(&package) {
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| usage(format!("{}: {error}", package.display())))?;
        if let Some(script) = json["scripts"]["dev"].as_str() {
            let words: Vec<&str> = script.split_whitespace().collect();
            let flags = if words.contains(&"vite") {
                "--port {port} --strictPort"
            } else if words.contains(&"astro") {
                // Astro 7 moves itself to the background when it detects an agent, unless
                // --ignore-lock keeps it in kit's process group.
                "--port {port} --ignore-lock"
            } else if words.contains(&"next") {
                // next dev listens on every interface unless told otherwise.
                "--port {port} --hostname 127.0.0.1"
            } else {
                return Err(usage(format!(
                    "the dev script {script:?} runs none of astro, next or vite: set [dev] command \
                     in kit.toml"
                )));
            };
            let locks = [
                ("pnpm-lock.yaml", "pnpm"),
                ("yarn.lock", "yarn"),
                ("bun.lock", "bun"),
                ("bun.lockb", "bun"),
            ];
            let manager = locks
                .iter()
                .find(|(lock, _)| root.join(lock).is_file())
                .map_or("npm", |(_, manager)| manager);
            need(manager)?;
            // npm alone passes flags to the script only after `--`.
            let pass = if manager == "npm" { "-- " } else { "" };
            return Ok(format!("{manager} run dev {pass}{flags}"));
        }
    }
    if root.join("index.html").is_file() {
        return Ok(format!("{} dev serve . --port {{port}}", shell::quote(&kit_exe()?)));
    }
    Err(usage(
        "no [dev] command in kit.toml, no package.json dev script and no index.html to guess from",
    ))
}

pub fn need(program: &str) -> Result<()> {
    match tools::on_path(program) {
        Some(_) => Ok(()),
        None => Err(missing(format!("{program} is not on PATH"))),
    }
}

/// The last 20 lines of the log, to show why a server did not come up.
fn tail(log: &Path) -> String {
    let text = fs::read(log).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let text = text.unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return format!("kit: {} is empty", log.display());
    }
    let shown = lines[lines.len().saturating_sub(20)..].join("\n");
    format!("kit: the last lines of {}:\n{shown}", log.display())
}

/// A duration in its largest whole unit: 45s, 12m, 3h, 2d.
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}
