//! `kit slots`: the machine's load and memory, and who holds kit's slot locks and the locks of
//! the project's own scripts. It only reads: on Linux it tells a held lock from `/proc/locks`,
//! on the Mac it takes a lock nobody holds for a moment and lets go of it at once.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use globset::GlobMatcher;
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::dev::age;
use crate::output::{print_json, usage};
use crate::slot::{self, now};

/// `[slots]` in kit.toml: the settings of `kit slots`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotsConfig {
    /// Lock files the project's own scripts take, relative to its root; globs match files.
    #[serde(default)]
    locks: Vec<String>,
}

#[derive(Serialize)]
struct Report {
    /// The load averages over 1, 5 and 15 minutes.
    load: [f64; 3],
    cores: usize,
    memory: Memory,
    kinds: Vec<Kind>,
    locks: Vec<Lock>,
    /// The runs of `kit test --detach` and `kit run --detach` that go on.
    detached: Vec<crate::detach::Listed>,
}

/// Bytes; None where the system did not tell.
#[derive(Default, Serialize)]
struct Memory {
    total: Option<u64>,
    available: Option<u64>,
    swap_total: Option<u64>,
    swap_free: Option<u64>,
}

#[derive(Serialize)]
struct Kind {
    kind: &'static str,
    held: usize,
    capacity: usize,
}

#[derive(Default, Serialize)]
struct Lock {
    /// The slot's file name without `.lock`, or the path from kit.toml.
    #[serde(skip)]
    name: String,
    path: PathBuf,
    /// The slot kind, such as `browser` or `port`, or `project` for a lock from kit.toml.
    kind: String,
    held: bool,
    pid: Option<i32>,
    /// Whether the holder still runs: false for a holder record whose process is gone.
    running: Option<bool>,
    command: Option<String>,
    cwd: Option<PathBuf>,
    /// When the holder took the slot, or for a holder kit found in the system when it started,
    /// in seconds since the epoch.
    since: Option<u64>,
    /// The live process that holds the lock when `pid` is gone, such as a child that inherited
    /// it; Linux only.
    held_by: Option<Process>,
    /// When the lease of a port from `kit port` ends, in seconds since the epoch.
    until: Option<u64>,
}

/// A process that holds a lock, found in the system.
#[derive(Clone, Default, Serialize)]
pub struct Process {
    pub pid: i32,
    pub command: Option<String>,
    pub cwd: Option<PathBuf>,
    /// When it started, in seconds since the epoch.
    pub since: Option<u64>,
}

/// A lock file: missing, free, or held by a process the system names, if it does.
enum State {
    Missing,
    Free,
    Held(Option<i32>),
}

#[derive(clap::Args)]
pub struct PortArgs {
    /// Seconds the lease lasts, 1 to 86400.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    hold: u64,
    /// End the lease of PORT now instead of taking a port.
    #[arg(long, value_name = "PORT", conflicts_with = "hold")]
    release: Option<u16>,
}

#[derive(Serialize)]
struct Lease {
    port: u16,
    /// When the lease ends, in seconds since the epoch.
    until: u64,
}

/// `kit port`: leases a free loopback port and prints it alone, for a script to use.
pub fn port(ctx: &Ctx, args: PortArgs) -> Result<()> {
    if let Some(port) = args.release {
        slot::release(port)?;
        if ctx.json {
            return print_json(&serde_json::json!({ "released": port }));
        }
        println!("released {port}");
        return Ok(());
    }
    let (port, until) = slot::lease(args.hold)?;
    if ctx.json {
        return print_json(&Lease { port, until });
    }
    println!("{port}");
    Ok(())
}

pub fn run(ctx: &Ctx) -> Result<()> {
    let mut kinds: Vec<Kind> = slot::kinds()?
        .into_iter()
        .map(|(kind, capacity)| Kind { kind, held: 0, capacity })
        .collect();
    let table = Table::read();
    let mut locks = Vec::new();
    let now = now();
    for (name, path) in slot_files(&slot::dir()?)? {
        let (kind, index) = parse(&name);
        let locker = match table.state(&path)? {
            State::Held(locker) => locker,
            // A lease nobody holds the lock of, since its kit has ended.
            State::Free if kind == "port" => {
                let lease = slot::holder(&path)
                    .filter(|holder| holder.until.is_some_and(|until| until > now));
                if let Some(holder) = lease {
                    let kind = kind.to_owned();
                    locks.push(Lock { name, path, kind, ..recorded(holder) });
                }
                continue;
            }
            State::Free | State::Missing => continue,
        };
        if index.is_some()
            && let Some(counted) = kinds.iter_mut().find(|counted| counted.kind == kind)
        {
            counted.held += 1;
        }
        let lock = match slot::holder(&path) {
            Some(holder) => {
                let running = Some(holds(holder.pid, holder.started, &path));
                Lock { running, ..recorded(holder) }
            }
            None => holding(locker, &path),
        };
        let kind = kind.to_owned();
        locks.push(Lock { name, kind, ..found(path, lock) });
    }
    if let Some(project) = &ctx.project {
        for relative in project_locks(&project.root, &project.config.slots.locks)? {
            let path = project.root.join(&relative);
            let lock = match table.state(&path)? {
                State::Held(locker) => {
                    let lock = holding(locker, &path);
                    found(path, lock)
                }
                State::Free | State::Missing => Lock { path, ..Lock::default() },
            };
            let name = relative.display().to_string();
            locks.push(Lock { name, kind: "project".into(), ..lock });
        }
    }
    let mut runs = crate::detach::runs();
    runs.retain(|(_, state)| matches!(state, crate::detach::State::Running(_)));
    let detached = runs.iter().map(|(run, state)| crate::detach::Listed::of(run, state)).collect();
    let (load, cores, memory) = (load(), slot::cores(), memory());
    let report = Report { load, cores, memory, kinds, locks, detached };
    if ctx.json {
        return print_json(&report);
    }
    println!("{}", machine(&report));
    let kinds: Vec<String> = report
        .kinds
        .iter()
        .map(|kind| format!("{} {}/{} held", kind.kind, kind.held, kind.capacity))
        .collect();
    println!("{}", kinds.join(", "));
    for lock in &report.locks {
        println!("{}", line(lock, now));
    }
    for (run, state) in &runs {
        println!("detached {}", crate::detach::line(run, state));
    }
    Ok(())
}

/// The first line: `load 3.2 2.9 2.1 on 8 cores, memory 5.1 GB available of 16.0 GB, swap …`.
fn machine(report: &Report) -> String {
    let [one, five, fifteen] = report.load;
    let mut line = format!("load {one:.1} {five:.1} {fifteen:.1} on {} cores", report.cores);
    let memory = &report.memory;
    match (memory.available, memory.total) {
        (Some(available), Some(total)) => {
            line.push_str(&format!(", memory {} available of {}", gb(available), gb(total)));
        }
        _ => line.push_str(", memory unknown"),
    }
    match (memory.swap_free, memory.swap_total) {
        (_, Some(0)) => line.push_str(", no swap"),
        (Some(free), Some(total)) => {
            line.push_str(&format!(", swap {} free of {}", gb(free), gb(total)));
        }
        _ => {}
    }
    line
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
}

/// A lock with what its holder record says.
fn recorded(holder: slot::Holder) -> Lock {
    Lock {
        pid: Some(holder.pid),
        since: Some(holder.since),
        command: Some(holder.command),
        cwd: Some(holder.cwd),
        until: holder.until,
        ..Lock::default()
    }
}

/// A held lock at `path` with its holder, and the process that holds it on when that holder is
/// gone.
fn found(path: PathBuf, lock: Lock) -> Lock {
    let held_by = if lock.running == Some(false) { inheritor(&path) } else { None };
    Lock { path, held: true, held_by, ..lock }
}

/// The holder of the lock on `path` the system names, if it does.
fn holding(locker: Option<i32>, path: &Path) -> Lock {
    let Some(pid) = locker else { return Lock::default() };
    let process = process(pid);
    Lock {
        pid: Some(pid),
        running: Some(holds(pid, 0, path)),
        command: process.command,
        cwd: process.cwd,
        since: process.since,
        ..Lock::default()
    }
}

/// One lock: `browser-0 pid 1234 2m kit shot … in /path`; `pid 1234 gone, held by pid 5678 …`
/// when the holder no longer runs but a process it started holds the lock on, `pid 1234 gone`
/// when kit finds none; `held` when kit cannot tell who holds it, `free` for a project lock
/// nobody holds; `port-41234 leased for 9m more, kit port in /path` for a lease whose kit has
/// ended.
fn line(lock: &Lock, now: u64) -> String {
    let mut line = lock.name.clone();
    if let Some(until) = lock.until.filter(|_| !lock.held) {
        let details = details(None, &lock.command, &lock.cwd, now);
        line.push_str(&format!(" leased for {} more,{details}", age(until.saturating_sub(now))));
        return line;
    }
    let Some(pid) = lock.pid.filter(|_| lock.held) else {
        line.push_str(if lock.held { " held" } else { " free" });
        return line;
    };
    match (&lock.held_by, lock.running) {
        (Some(by), _) => {
            let gone = details(None, &lock.command, &lock.cwd, now);
            let details = details(by.since, &by.command, &by.cwd, now);
            line.push_str(&format!(" pid {pid} gone{gone}, held by pid {}{details}", by.pid));
        }
        (None, Some(false)) => {
            line.push_str(&format!(
                " pid {pid} gone{}",
                details(None, &lock.command, &lock.cwd, now)
            ));
        }
        (None, _) => {
            line.push_str(&format!(
                " pid {pid}{}",
                details(lock.since, &lock.command, &lock.cwd, now)
            ));
        }
    }
    line
}

/// ` 2m kit shot … in /path`: how long ago, the command and the directory, as far as kit knows.
fn details(
    since: Option<u64>,
    command: &Option<String>,
    cwd: &Option<PathBuf>,
    now: u64,
) -> String {
    let mut text = String::new();
    if let Some(since) = since {
        text.push_str(&format!(" {}", age(now.saturating_sub(since))));
    }
    if let Some(command) = command {
        text.push_str(&format!(" {command}"));
    }
    if let Some(cwd) = cwd {
        text.push_str(&format!(" in {}", cwd.display()));
    }
    text
}

/// The lock files in the slot directory, as names without `.lock` and paths, by kind and then
/// by number.
fn slot_files(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name.strip_suffix(".lock")?.to_owned(), entry.path()))
        })
        .collect();
    files.sort_by_cached_key(|(name, _)| {
        let (kind, index) = parse(name);
        (kind.to_owned(), index.unwrap_or(u64::MAX), name.clone())
    });
    Ok(files)
}

/// A slot file's kind and number: `browser-2` is browser 2, `port-41234` port 41234, and
/// `browser-turn`, which a command holds while it takes its slots, browser without a number.
fn parse(name: &str) -> (&str, Option<u64>) {
    if let Some(port) = name.strip_prefix("port-") {
        return ("port", port.parse().ok());
    }
    match name.rsplit_once('-') {
        Some((kind, index)) => (kind, index.parse().ok()),
        None => (name, None),
    }
}

/// The locks of `/proc/locks`, read once per run: the device, the inode and the pid that took
/// each flock, POSIX or open file description lock, which has the pid -1. A waiter's line, with
/// `->` after its number, holds nothing.
/// None when kit cannot read it, and on the Mac, which lists no locks.
pub struct Table(Option<Vec<(u32, u32, u64, i32)>>);

impl Table {
    #[cfg(target_os = "linux")]
    pub fn read() -> Table {
        let Ok(text) = fs::read_to_string("/proc/locks") else { return Table(None) };
        // `1: FLOCK  ADVISORY  WRITE 1234 fd:01:5678 0 EOF`, the device numbers in hex.
        let locks = text
            .lines()
            .filter_map(|line| {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if !matches!(fields.get(1), Some(&("FLOCK" | "POSIX" | "OFDLCK"))) {
                    return None;
                }
                let mut id = fields.get(5)?.split(':');
                let major = u32::from_str_radix(id.next()?, 16).ok()?;
                let minor = u32::from_str_radix(id.next()?, 16).ok()?;
                Some((major, minor, id.next()?.parse().ok()?, fields.get(4)?.parse().ok()?))
            })
            .collect();
        Table(Some(locks))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn read() -> Table {
        Table(None)
    }

    /// Whether a lock on `path` is held. An entry of the table with the file's device and inode
    /// means held, and kit never touches the lock. Without the table, or when an entry has the
    /// inode on another device, as on btrfs and overlayfs, where the table names the file
    /// system's device rather than the file's, kit probes the lock itself.
    fn state(&self, path: &Path) -> Result<State> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(State::Missing),
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        match self.lockers(&meta) {
            None => probe(path),
            Some(pids) if pids.is_empty() => Ok(State::Free),
            Some(pids) => Ok(State::Held(pids.into_iter().find(|&pid| pid > 0))),
        }
    }

    /// The pids the table lists as holding a lock on the file `meta` describes, -1 for an
    /// open file description lock; none when it is free. None when the table cannot tell:
    /// kit could not read it, or an entry has the inode on another device.
    pub fn lockers(&self, meta: &fs::Metadata) -> Option<Vec<i32>> {
        use std::os::unix::fs::MetadataExt;

        let locks = self.0.as_ref()?;
        let id = device(meta.dev());
        let pids: Vec<i32> = locks
            .iter()
            .filter(|lock| (lock.0, lock.1, lock.2) == (id.0, id.1, meta.ino()))
            .map(|lock| lock.3)
            .collect();
        let elsewhere = pids.is_empty() && locks.iter().any(|lock| lock.2 == meta.ino());
        (!elsewhere).then_some(pids)
    }
}

/// A device number's major and minor parts.
#[cfg(target_os = "linux")]
fn device(dev: u64) -> (u32, u32) {
    (libc::major(dev), libc::minor(dev))
}

#[cfg(not(target_os = "linux"))]
fn device(_dev: u64) -> (u32, u32) {
    (0, 0)
}

/// Whether a lock on `path` is held, by trying to take it without waiting; kit lets go at once
/// when it gets it.
fn probe(path: &Path) -> Result<State> {
    use std::fs::{File, TryLockError};

    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(State::Missing),
        Err(error) => return Err(error).with_context(|| format!("opening {}", path.display())),
    };
    match file.try_lock() {
        Ok(()) => Ok(State::Free),
        Err(TryLockError::WouldBlock) => Ok(State::Held(None)),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("checking the lock on {}", path.display()))
        }
    }
}

/// Whether process `pid` still holds the lock on `path`: it runs, it started at `started` when
/// that is known (not 0), and on Linux, where kit may read its descriptors, one of them lists a
/// lock on the file. A pid that another process reuses does not count.
fn holds(pid: i32, started: u64, path: &Path) -> bool {
    crate::process::alive(pid)
        && (started == 0 || crate::process::start_time(pid) == Some(started))
        && fs::metadata(path).map_or(true, |meta| locks_file(pid, &meta) != Some(false))
}

/// Whether a descriptor of process `pid` holds a lock on the file `meta` describes: its fdinfo
/// lists the locks it holds, so one that only has the file open, as a command waiting for its
/// slot, does not count. None when kit may not read the process's descriptors.
#[cfg(target_os = "linux")]
fn locks_file(pid: i32, meta: &fs::Metadata) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;

    let fds = fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(fds.flatten().any(|fd| {
        let same = fs::metadata(fd.path())
            .is_ok_and(|open| open.dev() == meta.dev() && open.ino() == meta.ino());
        let info = Path::new("/proc").join(pid.to_string()).join("fdinfo").join(fd.file_name());
        same && fs::read_to_string(info).is_ok_and(|info| info.contains("\nlock:"))
    }))
}

#[cfg(not(target_os = "linux"))]
fn locks_file(_pid: i32, _meta: &fs::Metadata) -> Option<bool> {
    None
}

/// Process `pid` with its command line, directory and start.
#[cfg(target_os = "linux")]
pub fn process(pid: i32) -> Process {
    let command = crate::process::cmdline(pid)
        .map(|command| crate::output::short(&String::from_utf8_lossy(&command)));
    let ran = crate::process::running_for(pid);
    let since = ran.map(|ran| now().saturating_sub(ran.as_secs()));
    Process { pid, command, cwd: fs::read_link(format!("/proc/{pid}/cwd")).ok(), since }
}

#[cfg(not(target_os = "linux"))]
pub fn process(pid: i32) -> Process {
    Process { pid, ..Process::default() }
}

/// A live process that holds a lock on `path` through a descriptor it inherited: `/proc/locks`
/// and the holder record name the process that took the lock, which may be gone while a child
/// it started holds the lock on. Other users' processes, whose descriptors kit may not read,
/// are skipped.
#[cfg(target_os = "linux")]
fn inheritor(path: &Path) -> Option<Process> {
    let meta = fs::metadata(path).ok()?;
    let pids = fs::read_dir("/proc").ok()?.flatten();
    let mut pids = pids.filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok());
    pids.find(|&pid| locks_file(pid, &meta) == Some(true) && crate::process::alive(pid))
        .map(process)
}

#[cfg(not(target_os = "linux"))]
fn inheritor(_path: &Path) -> Option<Process> {
    None
}

/// The parts of a pattern with a wildcard in them.
const WILD: [char; 4] = ['*', '?', '[', '{'];

/// The project's lock files from `[slots] locks`, relative to `root`: a path as it is, a glob
/// as the files it matches now.
fn project_locks(root: &Path, patterns: &[String]) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for pattern in patterns {
        if !pattern.contains(WILD) {
            paths.push(PathBuf::from(pattern));
            continue;
        }
        let glob = crate::test::glob(pattern);
        let glob = glob.map_err(|error| usage(format!("[slots] locks: {error}")))?;
        // Every match lies under the parts before the first wildcard, and no deeper than the
        // pattern unless it has `**`.
        let parts: Vec<&str> = pattern.split('/').collect();
        let fixed = parts.iter().take_while(|part| !part.contains(WILD)).count();
        let base: PathBuf = parts[..fixed].iter().collect();
        let depth = if pattern.contains("**") { usize::MAX } else { parts.len() - fixed };
        walk(root, &base, depth, &glob.compile_matcher(), &mut paths);
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Directories the glob walk does not enter: they hold no project locks, and can be huge.
const SKIPPED: [&str; 3] = [".git", "node_modules", "target"];

/// The files under `root/dir`, down to `depth` levels, whose path from `root` matches `glob`.
/// A directory of `SKIPPED` is entered only when the pattern names it before its first
/// wildcard.
fn walk(root: &Path, dir: &Path, depth: usize, glob: &GlobMatcher, found: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root.join(dir)) else { return };
    for entry in entries.flatten() {
        let path = dir.join(entry.file_name());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            if SKIPPED.iter().any(|skipped| entry.file_name() == *skipped) {
                continue;
            }
            walk(root, &path, depth - 1, glob, found);
        } else if glob.is_match(&path) {
            found.push(path);
        }
    }
}

/// The load averages over 1, 5 and 15 minutes, zeros when the system does not tell.
fn load() -> [f64; 3] {
    let mut load = [0.0; 3];
    // SAFETY: the buffer holds the 3 values asked for.
    if unsafe { libc::getloadavg(load.as_mut_ptr(), 3) } != 3 {
        return [0.0; 3];
    }
    load
}

#[cfg(target_os = "linux")]
fn memory() -> Memory {
    let text = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let field = |name: &str| {
        text.lines().find_map(|line| {
            let value = line.strip_prefix(name)?.strip_prefix(':')?.trim();
            Some(value.strip_suffix("kB")?.trim().parse::<u64>().ok()? * 1024)
        })
    };
    Memory {
        total: field("MemTotal"),
        available: field("MemAvailable"),
        swap_total: field("SwapTotal"),
        swap_free: field("SwapFree"),
    }
}

/// Memory on the Mac: the free (with the speculative) and inactive pages count as available,
/// since the system hands them out without swapping.
#[cfg(target_os = "macos")]
fn memory() -> Memory {
    // SAFETY: vm_statistics64 is plain data, so all zeros is a valid value.
    let mut stats: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: the buffer is a vm_statistics64 of `count` integers, the count the call expects.
    #[allow(deprecated, reason = "libc points to the mach2 crate, which kit does not use")]
    let done = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            (&raw mut stats).cast(),
            &mut count,
        )
    } == 0;
    // The host's free count already holds the speculative pages, which `vm_stat` prints apart
    // as "Pages free" = free - speculative, and the purgeable pages sit in the page queues.
    let pages = u64::from(stats.free_count) + u64::from(stats.inactive_count);
    // SAFETY: xsw_usage is plain data, so all zeros is a valid value.
    let mut swap: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let swapped = sysctl_into("vm.swapusage", &mut swap);
    Memory {
        total: sysctl("hw.memsize"),
        available: sysctl("hw.pagesize").filter(|_| done).map(|page| pages * page),
        swap_total: swapped.then_some(swap.xsu_total),
        swap_free: swapped.then_some(swap.xsu_avail),
    }
}

/// A number from sysctl; a 4-byte one fills the low half of the zeroed value on the Mac's
/// little-endian processors.
#[cfg(target_os = "macos")]
pub fn sysctl(name: &str) -> Option<u64> {
    let mut value = 0u64;
    sysctl_into(name, &mut value).then_some(value)
}

#[cfg(target_os = "macos")]
fn sysctl_into<T>(name: &str, value: &mut T) -> bool {
    let Ok(name) = std::ffi::CString::new(name) else { return false };
    let mut size = std::mem::size_of::<T>();
    // SAFETY: the buffer is a T of the size passed, and sysctl writes at most that many bytes.
    let done = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (value as *mut T).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    done == 0
}
