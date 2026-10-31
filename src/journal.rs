//! The journal of kit's failed calls, for `kit issue file --last`: each one's command line, exit
//! code, time, project and last lines of its stderr, in `<state>/journal.jsonl`.
//!
//! kit's `eprintln!` (main.rs) keeps the last lines kit itself wrote to stderr; programs kit
//! runs write to their own stderr, which kit never redirects, so no process kit leaves behind
//! holds a pipe of kit's. Writing the journal never changes kit's output or exit code: a
//! failure leaves the entry out. A call that exits 0 writes nothing and reads nothing.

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
/// The characters an entry keeps of each argument, so a long `--body` or `--sql` stays small.
const ARG_CHARS: usize = 300;
/// The newest entries the journal keeps, within this many bytes.
const ENTRIES: usize = 100;
const BYTES: usize = 256 * 1024;

/// The last lines kit wrote to stderr.
static TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The call being journaled, from `start` until `finish` writes it.
static CALL: Mutex<Option<Entry>> = Mutex::new(None);

/// One call of kit.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since the epoch when the call ended.
    pub time: u64,
    /// The arguments after the program's name, each cut to `ARG_CHARS`.
    pub args: Vec<String>,
    pub exit: i32,
    pub project: Option<Place>,
    pub stderr: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub root: PathBuf,
    /// origin's `OWNER/REPO`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

impl Place {
    /// Whether this is `project`: the same name and, when both have one, the same slug, so two
    /// repositories' sub-projects named alike stay apart and a repository's worktrees, named
    /// after its main worktree, share their failures.
    fn is(&self, project: &Project) -> bool {
        let slug = match (&self.slug, &project.slug) {
            (Some(ours), Some(theirs)) => ours.eq_ignore_ascii_case(theirs),
            _ => true,
        };
        slug && self.name == project.name
    }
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
        tail.push_back(cut(line, LINE_CHARS));
    }
}

/// `text`'s first `chars` characters, and `…` when it had more.
fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Starts journaling this call in `project`.
pub fn start(project: Option<&Project>) {
    let args = std::env::args_os().skip(1);
    let entry = Entry {
        time: 0,
        args: args.map(|arg| cut(&arg.to_string_lossy(), ARG_CHARS)).collect(),
        exit: 0,
        project: project.map(|project| Place {
            name: project.name.clone(),
            root: project.root.clone(),
            slug: project.slug.clone(),
        }),
        stderr: Vec::new(),
    };
    if let Ok(mut call) = CALL.lock() {
        *call = Some(entry);
    }
}

/// Writes the call `start` began when it failed, once; without `start` or with exit 0 it does
/// nothing.
pub fn finish(code: i32) {
    let Some(mut entry) = CALL.lock().ok().and_then(|mut call| call.take()) else { return };
    if code == 0 {
        return;
    }
    entry.time = slot::now();
    entry.exit = code;
    entry.stderr = TAIL.lock().map(|tail| tail.iter().cloned().collect()).unwrap_or_default();
    let _ = write(&entry);
}

fn path() -> io::Result<PathBuf> {
    Ok(state_dir().map_err(io::Error::other)?.join("journal.jsonl"))
}

/// The journal's text, empty when there is none. Bytes that are not UTF-8, such as a write a
/// killed kit cut inside a character, read as U+FFFD, so such a journal stays readable and
/// bounded.
fn read() -> io::Result<String> {
    match fs::read(path()?) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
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
    let old = read()?;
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

/// The newest call in `project` that exited with a code other than 0.
pub fn last_failure(project: &Project) -> io::Result<Option<Entry>> {
    let text = read()?;
    // A line cut short by a write in progress fails to parse and is skipped.
    Ok(text.lines().rev().filter_map(|line| serde_json::from_str::<Entry>(line).ok()).find(
        |entry| entry.exit != 0 && entry.project.as_ref().is_some_and(|place| place.is(project)),
    ))
}

impl Entry {
    /// The entry with the secrets it may hold masked, for an issue: the user info of URLs in
    /// the arguments and stderr lines, and the value of each `--header`.
    pub fn redacted(mut self) -> Entry {
        let mut header = false;
        for arg in &mut self.args {
            let masked = if header {
                Some(mask_header(arg))
            } else {
                arg.strip_prefix("--header=")
                    .map(|value| format!("--header={}", mask_header(value)))
            };
            header = arg == "--header";
            *arg = masked.unwrap_or_else(|| mask_urls(arg));
        }
        for line in &mut self.stderr {
            *line = mask_urls(line);
        }
        self
    }
}

/// A header's value as `***`, its name kept.
fn mask_header(header: &str) -> String {
    match header.split_once(':') {
        Some((name, _)) => format!("{name}: ***"),
        None => "***".into(),
    }
}

/// `text` with the user info of each URL as `***`: `https://user:pass@host` becomes
/// `https://***@host`.
fn mask_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end =
            tail.find(|c: char| c.is_whitespace() || "/?#\"'<>`".contains(c)).unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(user) => {
                out.push_str("***");
                out.push_str(&authority[user..]);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_masks_url_user_info_and_header_values() {
        let entry = Entry {
            time: 0,
            args: ["site", "check", "https://u:p@h.example/x", "--header", "Authorization: t"]
                .into_iter()
                .chain(["--header=X-Key: k", "--title", "a@b"])
                .map(String::from)
                .collect(),
            exit: 1,
            project: None,
            stderr: vec!["kit: GET http://u@h:80/ and https://plain.example/a@b failed".into()],
        }
        .redacted();
        assert_eq!(
            entry.args,
            [
                "site",
                "check",
                "https://***@h.example/x",
                "--header",
                "Authorization: ***",
                "--header=X-Key: ***",
                "--title",
                "a@b"
            ]
        );
        assert_eq!(
            entry.stderr,
            ["kit: GET http://***@h:80/ and https://plain.example/a@b failed"]
        );
    }
}
