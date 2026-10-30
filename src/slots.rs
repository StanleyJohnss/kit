//! `kit slots`: the machine's load and memory, and who holds kit's slot locks and the locks of
//! the project's own scripts. It only reads: it takes a lock nobody holds for a moment to tell,
//! and lets go of it at once.

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::dev::age;
use crate::output::{print_json, usage};
use crate::slot;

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
}

pub fn run(ctx: &Ctx) -> Result<()> {
    let mut kinds: Vec<Kind> = slot::kinds()?
        .into_iter()
        .map(|(kind, capacity)| Kind { kind, held: 0, capacity })
        .collect();
    let mut locks = Vec::new();
    for (name, path) in slot_files(&slot::dir()?)? {
        if held(&path)? != Some(true) {
            continue;
        }
        let (kind, index) = parse(&name);
        if index.is_some()
            && let Some(counted) = kinds.iter_mut().find(|counted| counted.kind == kind)
        {
            counted.held += 1;
        }
        let mut lock = match slot::holder(&path) {
            Some(holder) => Lock {
                pid: Some(holder.pid),
                running: Some(holder.running()),
                since: Some(holder.since),
                command: Some(holder.command),
                cwd: Some(holder.cwd),
                ..Lock::default()
            },
            None => system_holder(&path),
        };
        lock.kind = kind.to_owned();
        locks.push(Lock { name, path, held: true, ..lock });
    }
    if let Some(project) = &ctx.project {
        for relative in project_locks(&project.root, &project.config.slots.locks)? {
            let path = project.root.join(&relative);
            let held = held(&path)? == Some(true);
            let lock = if held { system_holder(&path) } else { Lock::default() };
            let name = relative.display().to_string();
            locks.push(Lock { name, path, kind: "project".into(), held, ..lock });
        }
    }
    let report = Report { load: load(), cores: slot::cores(), memory: memory(), kinds, locks };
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
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs());
    for lock in &report.locks {
        println!("{}", line(lock, now));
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

/// One lock: `browser-0 pid 1234 2m kit shot … in /path`, `pid 1234 gone` for a holder that no
/// longer runs, `held` when kit cannot tell who holds it, `free` for a project lock nobody holds.
fn line(lock: &Lock, now: u64) -> String {
    let mut line = lock.name.clone();
    let Some(pid) = lock.pid.filter(|_| lock.held) else {
        line.push_str(if lock.held { " held" } else { " free" });
        return line;
    };
    line.push_str(&format!(" pid {pid}"));
    match (lock.running, lock.since) {
        (Some(false), _) => line.push_str(" gone"),
        (_, Some(since)) => line.push_str(&format!(" {}", age(now.saturating_sub(since)))),
        _ => {}
    }
    if let Some(command) = &lock.command {
        line.push_str(&format!(" {command}"));
    }
    if let Some(cwd) = &lock.cwd {
        line.push_str(&format!(" in {}", cwd.display()));
    }
    line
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

/// Whether another process holds the flock on `path`; None when there is no such file. A lock
/// nobody holds is taken for a moment and let go at once.
fn held(path: &Path) -> Result<Option<bool>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("opening {}", path.display())),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(false)),
        Err(TryLockError::WouldBlock) => Ok(Some(true)),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("checking the lock on {}", path.display()))
        }
    }
}

/// The holder of the flock on `path` from `/proc/locks`, with its command line, directory and
/// start.
#[cfg(target_os = "linux")]
fn system_holder(path: &Path) -> Lock {
    use std::os::unix::fs::MetadataExt;

    let Ok(meta) = fs::metadata(path) else { return Lock::default() };
    let device = format!("{:02x}:{:02x}:", libc::major(meta.dev()), libc::minor(meta.dev()));
    let inode = format!(":{}", meta.ino());
    let locks = fs::read_to_string("/proc/locks").unwrap_or_default();
    // `1: FLOCK  ADVISORY  WRITE 1234 fd:01:5678 0 EOF`; a waiter has `->` after its number.
    // The device is the file system's, which some file systems number apart from the file's,
    // so a match on the inode alone counts when none matches both.
    let lockers: Vec<(bool, i32)> = locks
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let id = fields.get(5).filter(|_| fields.get(1) != Some(&"->"))?;
            let pid = fields[4].parse().ok().filter(|&pid| pid > 0)?;
            id.ends_with(&inode).then(|| (id.starts_with(&device), pid))
        })
        .collect();
    let found = lockers.iter().find(|(exact, _)| *exact).or(lockers.first());
    let Some(&(_, pid)) = found else { return Lock::default() };
    let command = fs::read(format!("/proc/{pid}/cmdline")).ok().map(|mut command| {
        while command.last() == Some(&0) {
            command.pop();
        }
        command.iter_mut().filter(|byte| **byte == 0).for_each(|byte| *byte = b' ');
        crate::output::short(&String::from_utf8_lossy(&command))
    });
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok();
    let since = now.zip(crate::process::running_for(pid)).map(|(now, ran)| (now - ran).as_secs());
    Lock {
        pid: Some(pid),
        running: Some(crate::process::alive(pid)),
        command,
        cwd: fs::read_link(format!("/proc/{pid}/cwd")).ok(),
        since,
        ..Lock::default()
    }
}

/// The Mac tells no flock holder, so the lock only shows as held.
#[cfg(not(target_os = "linux"))]
fn system_holder(_path: &Path) -> Lock {
    Lock::default()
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
        let glob = GlobBuilder::new(pattern).literal_separator(true).build();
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

/// The files under `root/dir`, down to `depth` levels, whose path from `root` matches `glob`.
fn walk(root: &Path, dir: &Path, depth: usize, glob: &GlobMatcher, found: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(root.join(dir)) else { return };
    for entry in entries.flatten() {
        let path = dir.join(entry.file_name());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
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

/// Memory on the Mac: the free and speculative pages count as available, as `vm_stat` shows.
#[cfg(target_os = "macos")]
fn memory() -> Memory {
    let page = sysctl("hw.pagesize");
    let free = sysctl("vm.page_free_count");
    let speculative = sysctl("vm.page_speculative_count").unwrap_or(0);
    // SAFETY: xsw_usage is plain data, so all zeros is a valid value.
    let mut swap: libc::xsw_usage = unsafe { std::mem::zeroed() };
    let swapped = sysctl_into("vm.swapusage", &mut swap);
    Memory {
        total: sysctl("hw.memsize"),
        available: page.zip(free).map(|(page, free)| (free + speculative) * page),
        swap_total: swapped.then_some(swap.xsu_total),
        swap_free: swapped.then_some(swap.xsu_avail),
    }
}

/// A number from sysctl; a 4-byte one fills the low half of the zeroed value on the Mac's
/// little-endian processors.
#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> Option<u64> {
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
