//! Machine-wide slots on flock for heavy work, so parallel agents on one machine take turns
//! instead of all starting a browser at once.

use std::fs::{self, File, TryLockError};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::output::usage;
use crate::project::state_dir;

/// A held slot. Dropping it, or the process ending, frees it.
pub struct Slot {
    _lock: File,
}

impl Slot {
    /// The locked file, for a process that should hold the slot after kit ends.
    pub fn file(&self) -> &File {
        &self._lock
    }
}

/// One of the machine's browser slots: `KIT_BROWSER_SLOTS`, by default half the cores.
pub fn browser(timeout: Duration) -> Result<Slot> {
    let cores = thread::available_parallelism().map_or(2, |cores| cores.get());
    let capacity = match std::env::var("KIT_BROWSER_SLOTS") {
        Ok(value) => {
            value.parse().ok().filter(|&slots: &usize| slots > 0).ok_or_else(|| {
                usage(format!("KIT_BROWSER_SLOTS={value} is not a positive number"))
            })?
        }
        Err(_) => (cores / 2).max(2),
    };
    acquire("browser", capacity, timeout)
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
            Ok(()) if free(port) => return Ok((port, Slot { _lock: lock })),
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

fn acquire(kind: &str, capacity: usize, timeout: Duration) -> Result<Slot> {
    let dir = state_dir()?.join("slots");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let deadline = Instant::now() + timeout;
    let mut waiting = false;
    loop {
        for index in 0..capacity {
            let path = dir.join(format!("{kind}-{index}.lock"));
            let lock = File::options()
                .create(true)
                .append(true)
                .open(&path)
                .with_context(|| format!("opening {}", path.display()))?;
            match lock.try_lock() {
                Ok(()) => return Ok(Slot { _lock: lock }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => {
                    return Err(error).with_context(|| format!("locking {}", path.display()));
                }
            }
        }
        if Instant::now() >= deadline {
            bail!("all {capacity} {kind} slots stayed busy for {}s", timeout.as_secs());
        }
        if !waiting {
            eprintln!("kit: waiting for one of {capacity} {kind} slots in {}", dir.display());
            waiting = true;
        }
        thread::sleep(Duration::from_millis(200));
    }
}
