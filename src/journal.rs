//! The journal of kit's own calls, for `kit issue file --last`: each call's command line, exit
//! code, time, project and last lines of its stderr, in `<state>/journal.jsonl`.
//!
//! kit's `eprintln!` (main.rs) keeps the last lines kit itself wrote to stderr; programs kit
//! runs write to their own stderr, which kit never redirects, so no process kit leaves behind
//! holds a pipe of kit's. Writing the journal never changes kit's output or exit code: a
//! failure leaves the entry out.

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::project::{Project, state_dir};
use crate::slot;

/// The stderr lines an entry keeps, and the characters it keeps of each.
const LINES: usize = 20;
const LINE_CHARS: usize = 400;
/// The newest entries the journal keeps, within this many bytes.
const ENTRIES: usize = 200;
const BYTES: usize = 256 * 1024;

/// The last lines kit wrote to stderr.
static TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The call being journaled, from `start` until `finish` writes it.
static CALL: Mutex<Option<Entry>> = Mutex::new(None);

/// One call of kit.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since the epoch at the start.
    pub time: u64,
    /// The arguments after the program's name.
    pub args: Vec<String>,
    pub exit: i32,
    pub project: Option<Place>,
    pub stderr: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub root: PathBuf,
}

/// Writes a line to stderr, as std's `eprintln!` does but without panicking when stderr is
/// gone, and keeps it for the journal.
pub fn eprint(args: fmt::Arguments) {
    let text = args.to_string();
    let _ = writeln!(io::stderr().lock(), "{text}");
    let Ok(mut tail) = TAIL.lock() else { return };
    for line in text.lines() {
        if tail.len() == LINES {
            tail.pop_front();
        }
        tail.push_back(line.chars().take(LINE_CHARS).collect());
    }
}

/// Starts journaling this call in `project`.
pub fn start(project: Option<&Project>) {
    let entry = Entry {
        time: slot::now(),
        args: std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect(),
        exit: 0,
        project: project
            .map(|project| Place { name: project.name.clone(), root: project.root.clone() }),
        stderr: Vec::new(),
    };
    if let Ok(mut call) = CALL.lock() {
        *call = Some(entry);
    }
}

/// Writes the call `start` began with its exit code, once; without `start` it does nothing.
pub fn finish(code: i32) {
    let Some(mut entry) = CALL.lock().ok().and_then(|mut call| call.take()) else { return };
    entry.exit = code;
    entry.stderr = TAIL.lock().map(|tail| tail.iter().cloned().collect()).unwrap_or_default();
    let _ = write(&entry);
}

fn path() -> io::Result<PathBuf> {
    Ok(state_dir().map_err(io::Error::other)?.join("journal.jsonl"))
}

/// Appends `entry` under the journal's lock, and drops the oldest entries past the bounds.
fn write(entry: &Entry) -> io::Result<()> {
    let path = path()?;
    let dir = path.parent().expect("a file in the state directory");
    fs::create_dir_all(dir)?;
    let private = || {
        let mut options = File::options();
        options.mode(0o600);
        options
    };
    let lock = private().create(true).append(true).open(dir.join("journal.lock"))?;
    // Another kit holds the lock only while it writes; one that stalls costs this entry, not
    // the call's time.
    let deadline = Instant::now() + Duration::from_secs(2);
    while lock.try_lock().is_err() {
        if Instant::now() >= deadline {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let mut line = serde_json::to_string(entry)? + "\n";
    let old = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        // A journal that is not text starts over.
        Err(error) if error.kind() == io::ErrorKind::InvalidData => String::new(),
        Err(error) => return Err(error),
    };
    let mut lines: VecDeque<&str> = old.lines().collect();
    let mut bytes = old.len() + line.len();
    if lines.len() < ENTRIES && bytes <= BYTES {
        // The end of a write a killed kit cut short stays a line of its own.
        if !old.is_empty() && !old.ends_with('\n') {
            line.insert(0, '\n');
        }
        return private().create(true).append(true).open(&path)?.write_all(line.as_bytes());
    }
    // Past a bound the journal shrinks to three quarters of it, so it is rewritten once in many
    // calls.
    while !lines.is_empty() && (lines.len() >= ENTRIES * 3 / 4 || bytes > BYTES * 3 / 4) {
        bytes -= lines.pop_front().map_or(0, |dropped| dropped.len() + 1);
    }
    let temp = dir.join("journal.jsonl.tmp");
    let mut file = private().create(true).write(true).truncate(true).open(&temp)?;
    for kept in lines {
        file.write_all(kept.as_bytes())?;
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    fs::rename(&temp, &path)
}

/// The newest call in the project named `name` that exited with a code other than 0.
pub fn last_failure(name: &str) -> io::Result<Option<Entry>> {
    let text = match fs::read_to_string(path()?) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    // A line cut short by a write in progress fails to parse and is skipped.
    Ok(text.lines().rev().filter_map(|line| serde_json::from_str::<Entry>(line).ok()).find(
        |entry| entry.exit != 0 && entry.project.as_ref().is_some_and(|place| place.name == name),
    ))
}

/// `secs` since the epoch as local `YYYY-MM-DD HH:MM:SS +HHMM`.
pub fn local_time(secs: u64) -> String {
    let time = secs as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and localtime_r writes only into
    // the tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    };
    let offset = tm.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        offset.abs() / 60,
        offset.abs() % 60
    )
}
