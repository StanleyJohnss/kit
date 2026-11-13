//! Machine-wide slots on flock for heavy work, so parallel agents on one machine take turns
//! instead of all starting a browser or a test suite at once.

use std::fmt;
use std::fs::{self, File, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Socket, Type};

use crate::output::{deadline, short, usage};
use crate::process;
use crate::project::state_dir;

/// Held slots. Dropping them, or the process ending, frees them.
pub struct Slot {
    locks: Vec<File>,
    /// Whether another process holds the slot now, so dropping it keeps the holder record.
    claimed: bool,
}

/// Who holds a slot: the one JSON line in its lock file while it is held, for `kit slots`.
#[derive(Serialize, Deserialize)]
pub struct Holder {
    pub pid: i32,
    /// The process's start time from `process::start_time`, to tell a reused pid apart; 0 when
    /// kit could not read it.
    pub started: u64,
    /// When the slot was taken, in seconds since the epoch.
    pub since: u64,
    pub cwd: PathBuf,
    pub command: String,
    /// When the lease of a port from `kit port` ends, in seconds since the epoch: until then
    /// kit hands the port to nobody else, though no process holds the lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
}

impl Holder {
    fn new(pid: i32, command: &str, cwd: PathBuf) -> Holder {
        let started = process::start_time(pid).unwrap_or(0);
        Holder { pid, started, since: now(), cwd, command: short(command), until: None }
    }
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |now| now.as_secs())
}

/// Records `pid` as the holder of the lock on `port`, for a server that inherited the lock from
/// a start that was cut off: nobody else can take the lock while it runs, so the record goes in
/// without it.
pub fn claim_port(port: u16, pid: i32, command: &str, cwd: &Path) {
    let path = state_dir().map(|dir| dir.join("slots").join(format!("port-{port}.lock")));
    if let Ok(file) = path.and_then(|path| Ok(File::options().append(true).open(path)?)) {
        let _ = write_record(&file, &Holder::new(pid, command, cwd.to_owned()));
    }
}

/// The holder record of this kit, with its subcommand and arguments.
fn this_kit() -> Holder {
    // `kit` for the path it ran from, so the record shows the subcommand and its arguments.
    // A lossy copy, since an argument need not be UTF-8.
    let arguments = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned());
    let command: Vec<String> = ["kit".to_owned()].into_iter().chain(arguments).collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    Holder::new(std::process::id() as i32, &command.join(" "), cwd)
}

/// Replaces the record in the lock file. The record only informs, except for a lease, so the
/// other callers leave the slot held all the same when the write fails.
fn write_record(mut file: &File, holder: &Holder) -> std::io::Result<()> {
    let mut line = serde_json::to_string(holder)?;
    line.push('\n');
    // The files are opened to append, so once emptied the write lands at the start.
    file.set_len(0)?;
    file.write_all(line.as_bytes())
}

impl Slot {
    /// Slots kit took, with a holder record of this kit in each lock file.
    fn taken(locks: Vec<File>) -> Slot {
        let slot = Slot { locks, claimed: false };
        slot.record(&this_kit());
        slot
    }

    /// How many slots this holds.
    pub fn count(&self) -> usize {
        self.locks.len()
    }

    /// Lets go of the slots past the first `count`, keeping one at least.
    pub fn keep(&mut self, count: usize) {
        if count.max(1) >= self.locks.len() {
            return;
        }
        for lock in self.locks.split_off(count.max(1)) {
            if !self.claimed {
                let _ = lock.set_len(0);
            }
        }
    }

    /// The first locked file, for a process that should hold the slot after kit ends.
    pub fn file(&self) -> &File {
        &self.locks[0]
    }

    /// Records `pid`, which inherited the locks and holds them after kit ends, as the holder.
    pub fn claim(&mut self, pid: i32, command: &str, cwd: &Path) {
        self.record(&Holder::new(pid, command, cwd.to_owned()));
        self.claimed = true;
    }

    /// Replaces the record in each lock file.
    fn record(&self, holder: &Holder) {
        for lock in &self.locks {
            let _ = write_record(lock, holder);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.claimed {
            for lock in &self.locks {
                let _ = lock.set_len(0);
            }
        }
    }
}

/// The holder record in the lock file at `path`, when it has one.
pub fn holder(path: &Path) -> Option<Holder> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.lines().next()?).ok()
}

/// The directory of the slot lock files.
pub fn dir() -> Result<PathBuf> {
    Ok(state_dir()?.join("slots"))
}

/// The kinds of slots with a capacity of their own, and those capacities.
pub fn kinds() -> Result<[(&'static str, usize); 3]> {
    let browser = capacity("KIT_BROWSER_SLOTS")?;
    Ok([("browser", browser), ("test", capacity("KIT_TEST_SLOTS")?), ("video", video_capacity()?)])
}

/// The slots stayed busy until the timeout: the one error a test stage reports as its failure.
#[derive(Debug)]
pub struct Busy {
    /// What stayed busy, such as `1 of 4 test slots`.
    pub what: String,
    seconds: u64,
}

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} stayed busy for {}s", self.what, self.seconds)
    }
}

impl std::error::Error for Busy {}

/// One of the machine's browser slots: `KIT_BROWSER_SLOTS`, by default half the cores.
pub fn browser(timeout: Duration) -> Result<Slot> {
    Ok(browsers(1, timeout)?.1)
}

/// `count` of the machine's browser slots, one per tab a command draws in at once, and at most
/// all of them. Gives how many it took.
pub fn browsers(count: usize, timeout: Duration) -> Result<(usize, Slot)> {
    let capacity = capacity("KIT_BROWSER_SLOTS")?;
    let count = count.min(capacity);
    Ok((count, acquire("browser", capacity, count, timeout)?))
}

/// One more of the machine's browser slots, added to `held`, when one is free now and no other
/// kit call waits for its turn, so a call that runs views at once never keeps a waiter from
/// the slots it needs. Gives whether it took one.
pub fn more_browsers(held: &mut Slot) -> Result<bool> {
    let capacity = capacity("KIT_BROWSER_SLOTS")?;
    let dir = dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    // Only the holder of the turn takes slots, as in `acquire`.
    let Some(_turn) = try_lock(&dir.join("browser-turn.lock"))? else { return Ok(false) };
    // A lock file this call holds already refuses a second lock from it, as from anyone.
    for index in 0..capacity {
        if let Some(lock) = try_lock(&dir.join(format!("browser-{index}.lock")))? {
            let _ = write_record(&lock, &this_kit());
            held.locks.push(lock);
            return Ok(true);
        }
    }
    Ok(false)
}

/// A free loopback port, locked against other kit calls on this machine while the slot is
/// held: a server binds its port only once it runs, so a probe alone would let two calls in
/// different worktrees pick the same port.
pub fn port() -> Result<(u16, Slot)> {
    take_port(None, None)
}

/// A free loopback port leased for `hold` seconds to a server kit does not start: its lock file
/// keeps a record with the lease's end, so `port` hands it to nobody else until then, though
/// kit lets go of the lock when it ends. The port lies below the ephemeral range when that
/// starts at 21000 or above, since the system hands ports of the range to any program that
/// binds port 0 or connects; otherwise it is one the system gives to port 0, as `port` takes.
/// Gives the port and the end in seconds since the epoch.
pub fn lease(hold: u64) -> Result<(u16, u64)> {
    let until = now() + hold;
    take_port(Some(until), None).map(|(port, _)| (port, until))
}

/// A port leased as `lease` leases one, until `until`, with `owner` in place of kit's command in
/// its record, so only `owner` moves its end (`extend`) or ends it (`release_as`).
pub fn lease_as(owner: &str, until: u64) -> Result<u16> {
    take_port(Some(until), Some(owner)).map(|(port, _)| port)
}

/// Moves the end of `owner`'s lease of `port` to `until`.
pub fn extend(port: u16, owner: &str, until: u64) -> Result<()> {
    let (_, file, holder) = held_lease(port, Some(owner))?;
    write_record(&file, &Holder { until: Some(until), ..holder })
        .with_context(|| format!("writing the lease of port {port}"))
}

/// Ends `owner`'s lease of `port` early; a lease of another owner stays.
pub fn release_as(port: u16, owner: &str) -> Result<()> {
    let (path, _file, _) = held_lease(port, Some(owner))?;
    fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))
}

/// Ends the lease of `port` early. A port with no lease that has not ended, or whose lock a
/// process holds, is an error.
pub fn release(port: u16) -> Result<()> {
    let (path, _file, _) = held_lease(port, None)?;
    fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))
}

/// The lock file of `port`'s lease, locked, with its record. A port with no lease that has not
/// ended, one whose record does not name `owner` when it is given, or one whose lock a process
/// holds, is an error.
fn held_lease(port: u16, owner: Option<&str>) -> Result<(PathBuf, File, Holder)> {
    let path = dir()?.join(format!("port-{port}.lock"));
    // The file as it is, so a port without one gets none.
    let file = match File::options().append(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => bail!("port {port} has no lease"),
        Err(error) => return Err(error).with_context(|| format!("opening {}", path.display())),
    };
    // A sweep or a call taking a port holds the lock only for a moment.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(TryLockError::WouldBlock) => match holder(&path) {
                Some(holder) if process::alive(holder.pid) => {
                    bail!("port {port} is in use by pid {}", holder.pid)
                }
                _ => bail!("port {port} is in use: its lock is held"),
            },
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
    let record = holder(&path).filter(|holder| holder.until.is_some_and(|until| until > now()));
    let Some(record) = record.filter(|_| still_at(&file, &path)) else {
        bail!("port {port} has no lease");
    };
    if owner.is_some_and(|owner| record.command != short(owner)) {
        bail!("port {port}'s lease is not {}'s", owner.unwrap_or_default());
    }
    Ok((path, file, record))
}

/// A port taken as `port` does, leased until `until` when it is set: from below the ephemeral
/// range then where it can, with a record of the lease that outlives the slot.
fn take_port(until: Option<u64>, owner: Option<&str>) -> Result<(u16, Slot)> {
    let dir = state_dir()?.join("slots");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    sweep_ports(&dir)?;
    let below = until.and_then(|_| below_ephemeral());
    let random = RandomState::new();
    for attempt in 0..100u64 {
        let port = match below {
            Some((low, high)) => low + (random.hash_one(attempt) % u64::from(high - low)) as u16,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port(),
        };
        let path = dir.join(format!("port-{port}.lock"));
        match try_lock(&path)? {
            // A sweep may have removed the file between the open and the lock, and a leased port
            // stays out until its lease ends, though nobody holds its lock.
            Some(lock) if still_at(&lock, &path) && !leased(&path) && free(port) => {
                let mut holder = Holder { until, ..this_kit() };
                if let Some(owner) = owner {
                    holder.command = short(owner);
                }
                let written = write_record(&lock, &holder);
                // Without its record a lease would be free to the next call at once.
                if until.is_some() {
                    written.context("writing the lease of the port")?;
                }
                return Ok((port, Slot { locks: vec![lock], claimed: until.is_some() }));
            }
            _ => {}
        }
    }
    bail!("found no free port in 100 tries")
}

/// The ports a lease draws from: from 20000 up to the start of the system's ephemeral range,
/// when that starts at 21000 or above.
fn below_ephemeral() -> Option<(u16, u16)> {
    #[cfg(target_os = "linux")]
    let first: Option<u16> = fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|range| range.split_whitespace().next()?.parse().ok());
    #[cfg(target_os = "macos")]
    let first = crate::slots::sysctl("net.inet.ip.portrange.first")
        .and_then(|first| u16::try_from(first).ok());
    first.filter(|&first| first >= 21_000).map(|first| (20_000, first))
}

/// Whether the lock file at `path` holds a lease that has not ended.
fn leased(path: &Path) -> bool {
    holder(path).and_then(|holder| holder.until).is_some_and(|until| until > now())
}

/// Removes the port lock files nobody holds and no lease keeps, so the directory keeps one file
/// per running server or lease instead of one per port ever handed out. A file is removed only
/// under its lock, and `port` checks that the file it locked is still the one at its path.
fn sweep_ports(dir: &Path) -> Result<()> {
    let entries = fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("port-") && name.ends_with(".lock")) {
            continue;
        }
        let path = entry.path();
        if let Some(lock) = try_lock(&path)?
            && still_at(&lock, &path)
            && !leased(&path)
        {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}

/// Whether `file` is still the file at `path`.
pub fn still_at(file: &File, path: &Path) -> bool {
    match (file.metadata(), fs::metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

/// Whether nothing listens on `port` at 127.0.0.1, ::1, 0.0.0.0 or ::: a server on `localhost`
/// may take either loopback address, and a wildcard listener takes them all. The binds go
/// without SO_REUSEADDR, which std sets and which on the Mac lets a loopback bind share the
/// port of a wildcard listener. A machine without IPv6 leaves its addresses free.
fn free(port: u16) -> bool {
    let bind = |address: SocketAddr| {
        let socket = Socket::new(Domain::for_address(address), Type::STREAM, None)?;
        if address.is_ipv6() {
            socket.set_only_v6(true)?;
        }
        socket.bind(&address.into())
    };
    [Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED]
        .into_iter()
        .all(|ip| bind(SocketAddr::from((ip, port))).is_ok())
        && [Ipv6Addr::LOCALHOST, Ipv6Addr::UNSPECIFIED].into_iter().all(|ip| {
            bind(SocketAddr::from((ip, port)))
                .map_or_else(|error| error.kind() != ErrorKind::AddrInUse, |()| true)
        })
}

/// `count` of the machine's test slots: `KIT_TEST_SLOTS`, by default half the cores. A stage
/// that asks for more than there are takes them all.
pub fn test(count: usize, timeout: Duration) -> Result<Slot> {
    let capacity = capacity("KIT_TEST_SLOTS")?;
    acquire("test", capacity, count.min(capacity), timeout)
}

/// The one slot of a test stage with `lock = "project"` in the repository that `key` names, so
/// such stages in its worktrees run one at a time.
pub fn project(key: &str, timeout: Duration) -> Result<Slot> {
    acquire(&format!("test-project-{key}"), 1, 1, timeout).map_err(|error| {
        match error.downcast::<Busy>() {
            Ok(busy) => {
                let what = "the project's test lock (lock = \"project\"), held by another run in \
                            one of its worktrees,"
                    .to_owned();
                Busy { what, ..busy }.into()
            }
            Err(error) => error,
        }
    })
}

/// One of the machine's video slots, for an x264 encode or a full decoding pass:
/// `KIT_VIDEO_SLOTS`, by default an eighth of the cores and at least 1. A command that also
/// draws in the browser takes it before its browser slots, so no two commands each hold a slot
/// the other waits for. Gives the threads the ffmpeg in the slot may use: the cores shared among
/// the video slots and at least 1, so the slots together do not take more than the machine.
pub fn video(timeout: Duration) -> Result<(usize, Slot)> {
    let capacity = video_capacity()?;
    let threads = (cores() / capacity).max(1);
    Ok((threads, acquire("video", capacity, 1, timeout)?))
}

/// The number of video slots: `KIT_VIDEO_SLOTS`, by default an eighth of the cores and at least 1.
fn video_capacity() -> Result<usize> {
    capacity_or("KIT_VIDEO_SLOTS", (cores() / 8).max(1))
}

/// The one `kit replace` slot of this user, held from reading the files to renaming over them.
pub fn replace(timeout: Duration) -> Result<Slot> {
    acquire("replace", 1, 1, timeout)
}

/// The `kit issue file` slot of this user for the repository `slug`, held from listing the open
/// issues to creating the new one, so two runs cannot both find none similar and both create.
pub fn issue_file(slug: &str, timeout: Duration) -> Result<Slot> {
    acquire(&format!("issue-file-{}", lock_name(slug)), 1, 1, timeout)
}

/// `slug` as a file name: lower case, as Gitea compares names; `/` as `--`, which a Gitea owner
/// can neither contain nor end before; any other byte outside `[a-z0-9._-]` as `%XX`. Two slugs
/// of one repository give one name, and two repositories never share one.
fn lock_name(slug: &str) -> String {
    let mut name = String::new();
    for byte in slug.to_lowercase().bytes() {
        match byte {
            b'/' => name.push_str("--"),
            b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' => name.push(byte as char),
            _ => name.push_str(&format!("%{byte:02X}")),
        }
    }
    name
}

/// The number of slots in `variable`, by default half the cores and at least 2.
fn capacity(variable: &str) -> Result<usize> {
    capacity_or(variable, (cores() / 2).max(2))
}

/// The number of slots in `variable`, else `default`.
fn capacity_or(variable: &str, default: usize) -> Result<usize> {
    match std::env::var(variable) {
        Ok(value) => value
            .parse()
            .ok()
            .filter(|&slots: &usize| slots > 0)
            .ok_or_else(|| usage(format!("{variable}={value} is not a positive number"))),
        Err(_) => Ok(default),
    }
}

pub fn cores() -> usize {
    thread::available_parallelism().map_or(2, |cores| cores.get())
}

fn acquire(kind: &str, capacity: usize, count: usize, timeout: Duration) -> Result<Slot> {
    let dir = state_dir()?.join("slots");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let deadline = deadline(timeout)?;
    let asked = Instant::now();
    let mut waiting = false;
    // Only the holder of the turn takes slots, all it needs or none, so a waiter that needs
    // several is not overtaken by others that need one.
    let mut turn = None;
    loop {
        if process::interrupted() != 0 {
            bail!("interrupted while waiting for {kind} slots");
        }
        if turn.is_none() {
            turn = try_lock(&dir.join(format!("{kind}-turn.lock")))?;
        }
        if turn.is_some() {
            let mut locks = Vec::new();
            for index in 0..capacity {
                if locks.len() == count {
                    break;
                }
                locks.extend(try_lock(&dir.join(format!("{kind}-{index}.lock")))?);
            }
            if locks.len() == count {
                return Ok(Slot::taken(locks));
            }
        }
        if Instant::now() >= deadline {
            let what = format!("{count} of {capacity} {kind} slots");
            return Err(Busy { what, seconds: timeout.as_secs() }.into());
        }
        // A wait under a second, such as for the turn between a run's own parallel stages, says
        // nothing.
        if !waiting && asked.elapsed() >= Duration::from_secs(1) {
            eprintln!("kit: waiting for {count} of {capacity} {kind} slots in {}", dir.display());
            waiting = true;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// The lock on `path`, or None while another process holds it.
pub fn try_lock(path: &Path) -> Result<Option<File>> {
    open_lock(path, true)
}

/// The lock on the file at `path`, which it does not create, as `try_lock` takes it: a missing
/// file is an error.
pub fn try_lock_existing(path: &Path) -> Result<Option<File>> {
    open_lock(path, false)
}

/// The lock on `path`, opened with `create` as `File::options` takes it.
fn open_lock(path: &Path, create: bool) -> Result<Option<File>> {
    let lock = File::options()
        .create(create)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", path.display()))
        }
    }
}
