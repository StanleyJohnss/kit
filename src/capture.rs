//! The output of a program kit runs and waits for: the file that holds all of it, and the first
//! and last lines kit prints from it.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use regex::{Regex, RegexSet};
use serde::Serialize;

use crate::output::{short, usage};
use crate::process::{self, End};
use crate::project::{Project, default_out, new_log, next_free};

/// The output file: `--out`, which must not exist yet, or a new log `STEM.log` in the directory
/// of `command` in kit's output directory. An `--out` that exists, also as a symbolic link or a
/// directory, exits 2: kit replaces no file, so it cannot empty a script, a program or the file
/// a link points to; so does one that ends in `/` or has a file where a directory of its path
/// would be. The third value removes the file again unless the caller keeps it.
pub fn open_out(
    project: Option<&Project>,
    out: Option<&Path>,
    command: &str,
    stem: &str,
) -> Result<(PathBuf, File, Unstarted)> {
    let (path, file) = match out {
        Some(path) => {
            let bad = |problem: &str| usage(format!("--out {}: {problem}", path.display()));
            const FILE_IN_PATH: &str = "a directory of its path is a file";
            if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                fs::create_dir_all(dir).map_err(|error| match error.raw_os_error() {
                    Some(libc::EEXIST | libc::ENOTDIR) => bad(FILE_IN_PATH),
                    _ => anyhow::Error::new(error).context(format!("creating {}", dir.display())),
                })?;
            }
            // create_new is O_CREAT | O_EXCL, which fails on a symbolic link too, dangling or
            // not.
            let file = File::options().write(true).create_new(true).open(path).map_err(
                |error| match error.raw_os_error() {
                    Some(libc::EEXIST) => bad(&format!(
                        "exists; kit writes only a new file, try {}",
                        next_free(path).display()
                    )),
                    Some(libc::ENOTDIR) => bad(FILE_IN_PATH),
                    Some(libc::EISDIR) => bad("ends in /; kit writes a file"),
                    _ => anyhow::Error::new(error).context(format!("writing {}", path.display())),
                },
            )?;
            (path.to_path_buf(), file)
        }
        None => new_log(&default_out(project, command)?, stem)?,
    };
    Ok((path.clone(), file, Unstarted(Some(path))))
}

/// The file `open_out` created, which goes again when this is dropped before `keep`: a run
/// that fails before its program starts leaves no empty `--out`, so the same `--out` works on
/// a retry.
pub struct Unstarted(Option<PathBuf>);

impl Unstarted {
    /// Keeps the file: the program started and writes to it.
    pub fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for Unstarted {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Finds the lines that report an error in the output of cargo and rustc, Python tracebacks and
/// pytest, Jest and Playwright, tsc, eslint, gcc, go and the test runners that print FAIL.
pub struct Matcher {
    errors: RegexSet,
    /// rustc's `  --> src/main.rs:3:5`, an error line only right after one: every warning has
    /// one too.
    location: Regex,
    /// ruff's full output, `F401 [*] message`: an error line only when a location follows.
    finding: Regex,
    /// pylint's convention and refactor messages, `file:1:0: C0114 …`: listed only when the
    /// other error lines leave room.
    minor: Regex,
}

/// Colour and other terminal escape sequences: CSI, OSC and DCS-like strings, also without
/// their end on the line, then any other escape, such as the charset switch `ESC ( B`.
static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\x1b\[[0-?]*[ -/]*(?:[@-~]|$)",
        r"|\x1b[\]P^_X][^\x07\x1b]*(?:\x07|\x1b\\|$)",
        r"|\x1b[ -/]*[0-~]",
    ))
    .expect("the escape pattern compiles")
});

/// A line to print: without escape sequences and cut to 200 characters.
pub fn plain(line: &str) -> String {
    short(&ESCAPES.replace_all(line, ""))
}

pub static ERRORS: LazyLock<Matcher> = LazyLock::new(|| Matcher {
    errors: RegexSet::new([
        r"^error(\[E\d+\])?:",
        r"panicked at",
        r"^Traceback \(most recent",
        r"^\s*\w*(Error|Exception):",
        r"^E\s{3}",
        r"^(FAILED|FAIL|ERROR)\b",
        r"^\s*--- FAIL: ",
        r"^\S+\.go:\d+:\d+: ",
        r"\berror TS\d+:",
        r"^\S+:\d+:\d+: error",
        // ruff, flake8 and pylint: `file:line:col: CODE message`.
        r"^\S+:\d+:\d+: [A-Z]+\d+\b",
        r"^\s+\S+:\d+:\d+ - error:",
        r"^\s*\d+:\d+\s+error\s",
        r": error:",
    ])
    .expect("the error patterns compile"),
    location: Regex::new(r"^\s+--> \S+:\d+").expect("the location pattern compiles"),
    finding: Regex::new(r"^[A-Z]+\d+ \S").expect("the finding pattern compiles"),
    minor: Regex::new(r"^(?:\S+:\d+:\d+: )?(?:[CR]\d{4}|PL[CR]\d{4}|E[1-7]\d{2}|W\d{3})\b")
        .expect("the minor pattern compiles"),
});

/// An error line of a log and its number there, from 1.
#[derive(Clone, Serialize)]
pub struct ErrorLine {
    pub line: u64,
    pub text: String,
    /// Whether the line is the `-->` location of the error before it.
    #[serde(skip)]
    location: bool,
}

/// The first `max` errors the matcher finds, each with its location, and how many more it
/// found; minor ones fill what room the others leave.
struct Errors<'a> {
    matcher: &'a Matcher,
    max: usize,
    found: Vec<ErrorLine>,
    minor: Vec<ErrorLine>,
    /// The errors in `found` and in `minor`, without their locations.
    listed: (usize, usize),
    more: u64,
    /// Style findings past their list, without their locations.
    minor_past: u64,
    /// Whether the line checked last matched an error pattern.
    after_error: bool,
    /// Whether that error is in the list or was printed before the cut.
    error_listed: bool,
    /// Whether the error added last is a minor one, whose location goes with it.
    last_minor: bool,
    /// A line `finding` matched, an error if a location follows it.
    pending: Option<(u64, String)>,
    /// The last line checked, when `error_lines` stopped before the end of the log.
    scanned_to: Option<u64>,
    /// Whether `scan` stopped on a full list of errors other than style findings, which needs
    /// no note unless it left error lines out.
    stopped_full: bool,
}

impl<'a> Errors<'a> {
    fn new(matcher: &'a Matcher, max: usize) -> Errors<'a> {
        Errors {
            matcher,
            max,
            found: Vec::new(),
            minor: Vec::new(),
            listed: (0, 0),
            more: 0,
            minor_past: 0,
            after_error: false,
            error_listed: false,
            last_minor: false,
            pending: None,
            scanned_to: None,
            stopped_full: false,
        }
    }

    /// Checks the line unless the list is full of errors other than style findings, or
    /// `MINOR_PAST` style findings went past it, and no location of a listed error can follow.
    /// A pending finding other than a style one is checked on until the line after it decides
    /// it. False once it stopped, with `scanned_to` the line before.
    fn scan(&mut self, line: u64, raw: &str) -> bool {
        let full = self.listed.0 >= self.max;
        let past = self.minor_past >= MINOR_PAST;
        let open =
            (self.pending.as_ref()).is_some_and(|(_, text)| !self.matcher.minor.is_match(text));
        if (full || past) && !(self.after_error && self.error_listed) && !open {
            self.scanned_to = Some(line - 1);
            self.stopped_full = full;
            return false;
        }
        self.check(line, raw);
        true
    }

    /// At the line past the last one `error_lines` reads, `raw`: checks it when it is a
    /// location, which goes with the error or finding just before it. True when it checked it.
    fn close(&mut self, line: u64, raw: &str) -> bool {
        let location = self.matcher.location.is_match(&plain(raw));
        if location {
            self.check(line, raw);
        }
        location
    }

    /// Notes the last line printed before the cut: an error there keeps the location after it.
    fn last_head_line(&mut self, raw: &str) {
        let text = plain(raw);
        self.after_error =
            self.matcher.errors.is_match(&text) || self.matcher.finding.is_match(&text);
        self.error_listed = true;
        self.last_minor = self.matcher.minor.is_match(&text);
    }

    fn check(&mut self, line: u64, raw: &str) {
        let text = plain(raw);
        let error = self.matcher.errors.is_match(&text);
        let pending = self.pending.take();
        let location = !error
            && (self.after_error || pending.is_some())
            && self.matcher.location.is_match(&text);
        if let Some((at, finding)) = pending.filter(|_| location) {
            self.add(at, finding, false);
        }
        self.after_error = error;
        if !error && !location {
            if self.matcher.finding.is_match(&text) {
                self.pending = Some((line, text));
            }
            return;
        }
        self.add(line, text, location);
    }

    /// At the end of the cut: a pending finding whose location opens the tail, `next`, is an
    /// error.
    fn finish(&mut self, next: Option<&str>) {
        let located = next.is_some_and(|next| self.matcher.location.is_match(&plain(next)));
        if let Some((at, finding)) = self.pending.take().filter(|_| located) {
            self.add(at, finding, false);
        }
    }

    /// Lists an error line, or counts it past the limit; a location goes with its error, listed
    /// when the error was, and is never counted.
    fn add(&mut self, line: u64, text: String, location: bool) {
        if location {
            if self.error_listed {
                let list = if self.last_minor { &mut self.minor } else { &mut self.found };
                list.push(ErrorLine { line, text, location });
            }
            return;
        }
        let minor = self.matcher.minor.is_match(&text);
        let (list, count) = if minor {
            (&mut self.minor, &mut self.listed.1)
        } else {
            (&mut self.found, &mut self.listed.0)
        };
        let listed = *count < self.max;
        if listed {
            list.push(ErrorLine { line, text, location });
            *count += 1;
        } else {
            self.more += 1;
            self.minor_past += u64::from(minor);
        }
        (self.error_listed, self.last_minor) = (listed, minor);
    }

    /// The error lines in file order, minor ones with their locations in the room the others
    /// left, how many more there were up to the last line checked, and that line when the
    /// checks stopped early. A stop on a full list gives the line only when it left errors out.
    fn listed(mut self) -> Found {
        let room = self.max.saturating_sub(self.listed.0);
        let (mut taken, mut more) = (0, self.more);
        for error in self.minor {
            taken += usize::from(!error.location);
            if taken <= room {
                self.found.push(error);
            } else if !error.location {
                more += 1;
            }
        }
        self.found.sort_by_key(|error| error.line);
        let scanned_to = self.scanned_to.filter(|_| !self.stopped_full || more > 0);
        Found { errors: self.found, more, scanned_to }
    }
}

/// The error lines kit lists from a log, how many more it counted past them, and the last line
/// it checked when it stopped before the end.
#[derive(Default, Serialize)]
pub struct Found {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ErrorLine>,
    #[serde(rename = "more_errors", skip_serializing_if = "is_zero")]
    pub more: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanned_to: Option<u64>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl Found {
    /// The line under the listed error lines of the log at `path`: `[N more error lines in
    /// LOG]`, and where kit stopped checking when it stopped early.
    pub fn note(&self, path: &Path) -> Option<String> {
        let file = path.display();
        match (self.more, self.scanned_to) {
            (0, None) => None,
            (more, None) => Some(format!("[{more} more error lines in {file}]")),
            (0, Some(line)) => Some(format!("[not checked for errors past line {line} of {file}]")),
            (more, Some(line)) => Some(format!(
                "[{more} more error lines up to line {line} of {file}, not checked past it]"
            )),
        }
    }
}

/// What `read_capped` read: the number of lines, the first and last ones, and the error lines
/// of the cut middle.
pub struct Capped {
    pub lines: u64,
    head: Vec<String>,
    tail: Vec<String>,
    pub found: Found,
}

impl Capped {
    /// The first and last lines around the line that says how many were cut.
    pub fn shown(&self) -> Vec<String> {
        self.head.iter().chain(&self.tail).cloned().collect()
    }

    /// `shown` with the error lines under the cut line, as `  1234: text`, and `Found::note`.
    pub fn printed(&self, path: &Path) -> Vec<String> {
        let mut lines = self.head.clone();
        let errors = &self.found.errors;
        lines.extend(errors.iter().map(|error| format!("  {}: {}", error.line, error.text)));
        lines.extend(self.found.note(path));
        lines.extend(self.tail.iter().cloned());
        lines
    }
}

/// Calls `each` with the number and the text of every line of the file, without its newline,
/// until `each` returns false.
fn each_line(path: &Path, mut each: impl FnMut(u64, &str) -> bool) -> Result<u64> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("reading {}", path.display()))?);
    let (mut lines, mut bytes) = (0, Vec::new());
    while read_line(&mut reader, &mut bytes)? {
        lines += 1;
        if !each(lines, String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r'])) {
            break;
        }
    }
    Ok(lines)
}

/// The number of lines in the file and the ones to print: all of them when there are at most
/// `keep`, else the first half and the last half around a line that says how many were cut.
/// With a matcher, the cut lines it matches, at most max(10, keep / 4) of them. `strip` leaves
/// escape sequences out of the lines; data, such as a query's, keeps them.
pub fn read_capped(
    path: &Path,
    keep: u64,
    matcher: Option<&Matcher>,
    strip: bool,
) -> Result<Capped> {
    let shown = |line: &str| if strip { plain(line) } else { short(line) };
    let half = keep / 2;
    let (mut head, mut tail) = (Vec::new(), VecDeque::new());
    let mut errors = matcher.map(|matcher| Errors::new(matcher, (keep / 4).max(10) as usize));
    let lines = each_line(path, |number, line| {
        if number <= half {
            if let Some(errors) = errors.as_mut().filter(|_| number == half) {
                errors.last_head_line(line);
            }
            head.push(shown(line));
            return true;
        }
        tail.push_back((number, line.to_owned()));
        if tail.len() as u64 > keep - half {
            let (number, cut) = tail.pop_front().expect("the tail is not empty");
            if let Some(errors) = &mut errors {
                errors.check(number, &cut);
            }
        }
        true
    })?;
    if lines > keep {
        head.push(format!("[{} lines cut, all of them in {}]", lines - keep, path.display()));
    }
    if let Some(errors) = &mut errors {
        errors.finish(tail.front().map(|(_, line)| line.as_str()));
    }
    let tail = tail.into_iter().map(|(_, line)| shown(&line)).collect();
    let found = errors.map_or_else(Found::default, Errors::listed);
    Ok(Capped { lines, head, tail, found })
}

/// Style findings past the `max` that `error_lines` lists and still reads on through, looking
/// for other error lines: a log full of them is not read whole.
const MINOR_PAST: u64 = 10_000;

/// The lines of a log `error_lines` checks at most, so a long log with few errors is not read
/// whole either.
const SCAN_LINES: u64 = 200_000;

/// The first `max` errors of the file that `ERRORS` finds, each with its location, cut to 200
/// characters, from its first `SCAN_LINES` lines and the location after them. Style findings
/// take the room the others leave, from those found up to `MINOR_PAST` style findings past the
/// list.
pub fn error_lines(path: &Path, max: usize) -> Result<Found> {
    let mut errors = Errors::new(&ERRORS, max);
    // The location after `SCAN_LINES` that `close` checked, the end of the log if no line follows.
    let mut closed = None;
    each_line(path, |number, line| {
        if let Some(last) = closed {
            errors.scanned_to = Some(last);
            return false;
        }
        if number > SCAN_LINES {
            if errors.close(number, line) {
                closed = Some(number);
                return true;
            }
            errors.scanned_to = Some(SCAN_LINES);
            return false;
        }
        errors.scan(number, line)
    })?;
    Ok(errors.listed())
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
    crate::journal::finish(128 + signal);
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
