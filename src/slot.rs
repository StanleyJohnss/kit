//! Machine-wide slots on flock for heavy work, so parallel agents on one machine take turns
//! instead of all starting a browser or a test suite at once.

use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::output::usage;
use crate::process;
use crate::project::state_dir;

/// Held slots. Dropping them, or the process ending, frees them.
pub struct Slot {
    _locks: Vec<File>,
}

impl Slot {
    /// The first locked file, for a process that should hold the slot after kit ends.
    pub fn file(&self) -> &File {
        &self._locks[0]
    }
}

/// The slots stayed busy until the timeout: the one error a test stage reports as its failure.
#[derive(Debug)]
pub struct Busy(String);

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Busy {}

/// One of the machine's browser slots: `KIT_BROWSER_SLOTS`, by default half the cores.
pub fn browser(timeout: Duration) -> Result<Slot> {
    acquire("browser", capacity("KIT_BROWSER_SLOTS")?, 1, timeout)
}

/// A free loopback port, locked against other kit calls on this machine while the slot is
/// held: a server binds its port only once it runs, so a probe alone would let two calls in
/// different worktrees pick the same port.
pub fn port() -> Result<(u16, Slot)> {
    let dir = state_dir()?.join("slots");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for _ in 0..100 {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?.port();
        let path = dir.join(format!("port-{port}.lock"));
        let lock = File::options()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        match lock.try_lock() {
            Ok(()) if free(port) => return Ok((port, Slot { _locks: vec![lock] })),
            Ok(()) | Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
    }
    bail!("found no free port in 100 tries")
}

/// Whether nothing listens on `port` at 127.0.0.1 or ::1: a server on `localhost` may take
/// either. A machine without IPv6 leaves ::1 free.
fn free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
        && TcpListener::bind((Ipv6Addr::LOCALHOST, port))
            .map_or_else(|error| error.kind() != ErrorKind::AddrInUse, |_| true)
}

/// `count` of the machine's test slots: `KIT_TEST_SLOTS`, by default half the cores. A stage
/// that asks for more than there are takes them all.
pub fn test(count: usize, timeout: Duration) -> Result<Slot> {
    let capacity = capacity("KIT_TEST_SLOTS")?;
    acquire("test", capacity, count.min(capacity), timeout)
}

/// The one `kit replace` slot of this user, held from reading the files to renaming over them.
pub fn replace(timeout: Duration) -> Result<Slot> {
    acquire("replace", 1, 1, timeout)
}

/// The number of slots in `variable`, by default half the cores and at least 2.
fn capacity(variable: &str) -> Result<usize> {
    let cores = thread::available_parallelism().map_or(2, |cores| cores.get());
    match std::env::var(variable) {
        Ok(value) => value
            .parse()
            .ok()
            .filter(|&slots: &usize| slots > 0)
            .ok_or_else(|| usage(format!("{variable}={value} is not a positive number"))),
        Err(_) => Ok((cores / 2).max(2)),
    }
}

fn acquire(kind: &str, capacity: usize, count: usize, timeout: Duration) -> Result<Slot> {
    let dir = state_dir()?.join("slots");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let deadline = Instant::now() + timeout;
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
                return Ok(Slot { _locks: locks });
            }
        }
        if Instant::now() >= deadline {
            let busy = format!("{count} of {capacity} {kind} slots stayed busy");
            return Err(Busy(format!("{busy} for {}s", timeout.as_secs())).into());
        }
        if !waiting {
            eprintln!("kit: waiting for {count} of {capacity} {kind} slots in {}", dir.display());
            waiting = true;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// The lock on `path`, or None while another process holds it.
fn try_lock(path: &Path) -> Result<Option<File>> {
    let lock = File::options()
        .create(true)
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
