//! The output of a program kit runs and waits for: the file that holds all of it, and the first
//! and last lines kit prints from it.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::RegexSet;
use serde::Serialize;

use crate::img;
use crate::output::{short, usage};
use crate::process::{self, End};
use crate::project::{Project, default_out, new_log};

/// The output file: `--out`, replaced if it exists and is not a symbolic link, or a new log
/// `STEM.log` in the directory of `command` in kit's output directory. `guard` is a file and
/// what it is (`script`) that `--out` must not name.
pub fn open_out(
    project: Option<&Project>,
    out: Option<&Path>,
    command: &str,
    stem: &str,
    guard: Option<(&Path, &str)>,
) -> Result<(PathBuf, File)> {
    if let Some(path) = out {
        if path.is_dir() {
            return Err(usage(format!("--out {}: a directory, not a file", path.display())));
        }
        if let Some((file, what)) = guard
            && img::same_file(path, file)
        {
            return Err(usage(format!(
                "--out {}: the output would replace the {what}",
                path.display()
            )));
        }
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        // O_NOFOLLOW: through a link kit would empty the file it points to, wherever that is.
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => usage(format!("--out {}: a symbolic link", path.display())),
                _ => anyhow::Error::new(error).context(format!("writing {}", path.display())),
            })?;
        return Ok((path.to_path_buf(), file));
    }
    new_log(&default_out(project, command)?, stem)
}

/// Lines that report an error in the output of cargo and rustc, Python tracebacks and pytest,
/// tsc, eslint, gcc, go and the test runners that print FAIL.
pub static ERRORS: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        r"^error(\[E\d+\])?:",
        r"^\s+--> \S+:\d+",
        r"panicked at",
        r"^Traceback \(most recent",
        r"^\w*(Error|Exception):",
        r"^E\s{3}",
        r"^(FAILED|FAIL|ERROR)\b",
        r"\berror TS\d+:",
        r"^\S+:\d+:\d+: (error|[A-Z]+\d+)",
        r"^\s+\S+:\d+:\d+ - error:",
        r"^\s*\d+:\d+\s+error\s",
        r": error:",
    ])
    .expect("the error patterns compile")
});

/// An error line of a log and its number there, from 1.
#[derive(Serialize)]
pub struct ErrorLine {
    pub line: u64,
    pub text: String,
}

/// The first `max` lines the matcher finds and how many more it found.
struct Errors<'a> {
    matcher: &'a RegexSet,
    max: usize,
    found: Vec<ErrorLine>,
    more: u64,
}

impl Errors<'_> {
    fn check(&mut self, line: u64, text: &str) {
        if !self.matcher.is_match(text) {
            return;
        }
        match self.found.len() < self.max {
            true => self.found.push(ErrorLine { line, text: text.to_owned() }),
            false => self.more += 1,
        }
    }
}

/// The number of lines in the file and the ones to print: all of them when there are at most
/// `keep`, else the first half and the last half around a line that says how many were cut.
/// With a matcher, the cut lines it matches follow that line, at most max(10, keep / 4) of
/// them, as `  1234: text`, and come back as the third value.
pub fn read_capped(
    path: &Path,
    keep: u64,
    matcher: Option<&RegexSet>,
) -> Result<(u64, Vec<String>, Vec<ErrorLine>)> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("reading {}", path.display()))?);
    let half = keep / 2;
    let (mut head, mut tail) = (Vec::new(), VecDeque::new());
    let mut errors = matcher.map(|matcher| {
        let max = (keep / 4).max(10) as usize;
        Errors { matcher, max, found: Vec::new(), more: 0 }
    });
    let mut lines = 0;
    let mut bytes = Vec::new();
    while read_line(&mut reader, &mut bytes)? {
        let line = short(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r']));
        lines += 1;
        if lines <= half {
            head.push(line);
        } else {
            tail.push_back((lines, line));
            if tail.len() as u64 > keep - half {
                let (number, cut) = tail.pop_front().expect("the tail is not empty");
                if let Some(errors) = &mut errors {
                    errors.check(number, &cut);
                }
            }
        }
    }
    if lines > keep {
        head.push(format!("[{} lines cut, all of them in {}]", lines - keep, path.display()));
    }
    let mut found = Vec::new();
    if let Some(errors) = errors {
        head.extend(errors.found.iter().map(|error| format!("  {}: {}", error.line, error.text)));
        if errors.more > 0 {
            head.push(format!("[{} more error lines in {}]", errors.more, path.display()));
        }
        found = errors.found;
    }
    head.extend(tail.into_iter().map(|(_, line)| line));
    Ok((lines, head, found))
}

/// The first `max` lines of the file that `ERRORS` matches, cut to 200 characters.
pub fn error_lines(path: &Path, max: usize) -> Result<Vec<ErrorLine>> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("reading {}", path.display()))?);
    let mut errors = Errors { matcher: &ERRORS, max, found: Vec::new(), more: 0 };
    let (mut lines, mut bytes) = (0, Vec::new());
    while errors.found.len() < max && read_line(&mut reader, &mut bytes)? {
        lines += 1;
        errors.check(lines, &short(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r'])));
    }
    Ok(errors.found)
}

/// More bytes than 200 characters of up to 4 bytes each take: as much of a line as `short`
/// prints.
const LINE_BYTES: usize = 1024;

/// Reads the next line into `line`, keeping its first `LINE_BYTES`, so output without newlines
/// is never held whole; false at the end of the file.
fn read_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let mut read = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(read);
        }
        read = true;
        let newline = buffer.iter().position(|&byte| byte == b'\n');
        let end = newline.map_or(buffer.len(), |at| at + 1);
        let room = LINE_BYTES.saturating_sub(line.len());
        line.extend_from_slice(&buffer[..end.min(room)]);
        reader.consume(end);
        if newline.is_some() {
            return Ok(true);
        }
    }
}

/// What `process::finish` returned for a program writing to the log at `path`, once kit has
/// put back the signal handlers `signals` replaced, so a signal from here on, also while kit
/// reads a long log, stops kit at once. A signal caught before, also when finish failed, exits
/// with 128 + the signal. Returns the program's status, None after a timeout, and the seconds.
pub fn settle(
    path: &Path,
    signals: process::Signals,
    finished: Result<(End, ExitStatus, f64)>,
) -> Result<(Option<ExitStatus>, f64)> {
    drop(signals);
    let signal = process::interrupted();
    if signal != 0 {
        interrupted(path, signal);
    }
    let (end, status, seconds) = finished?;
    match end {
        End::Exited => Ok((Some(status), seconds)),
        End::TimedOut => Ok((None, seconds)),
        // The signal check above has exited already.
        End::Interrupted => interrupted(path, process::interrupted()),
    }
}

/// How a program `settle` returned ended, for the summary line: `exit 101 after 42.3s`,
/// `killed by signal 9 after 0.1s` or, after a timeout, `stopped after 540s`.
pub fn ended(status: Option<ExitStatus>, seconds: f64, timeout: u64) -> String {
    match status {
        None => format!("stopped after {timeout}s"),
        Some(status) => match status.code() {
            Some(code) => format!("exit {code} after {seconds:.1}s"),
            None => format!("{} after {seconds:.1}s", signalled(status)),
        },
    }
}

/// Prints that a signal stopped the run and exits with 128 + the signal.
pub fn interrupted(path: &Path, signal: i32) -> ! {
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted: {}", path.display());
    std::process::exit(128 + signal);
}

/// "killed by signal 9" for a program that exited without a code.
pub fn signalled(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status.signal() {
        Some(signal) => format!("killed by signal {signal}"),
        None => status.to_string(),
    }
}
