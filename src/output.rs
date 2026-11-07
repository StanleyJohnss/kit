//! Exit codes and printing shared by the commands.

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::process;

/// Errors with exit codes of their own; any other error exits with 1.
#[derive(Debug)]
pub enum Fail {
    /// Exit 2: bad arguments, or a file or setting they point to.
    Usage(String),
    /// Exit 3: a program kit needs is missing.
    Missing(String),
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Usage(message) | Fail::Missing(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Fail {}

pub fn usage(message: impl Into<String>) -> anyhow::Error {
    Fail::Usage(message.into()).into()
}

/// Set when the error is about a steps file, whose usage pointer leads to the steps sheet.
static STEPS_ERROR: AtomicBool = AtomicBool::new(false);

/// A usage error about a steps file: the pointer after it names `kit skill steps`, not the
/// sheet of the command typed.
pub fn usage_steps(message: impl Into<String>) -> anyhow::Error {
    STEPS_ERROR.store(true, Ordering::Relaxed);
    usage(message)
}

pub fn missing(message: impl Into<String>) -> anyhow::Error {
    Fail::Missing(message.into()).into()
}

/// The sheet of the call's top-level command, which its usage errors point to; unset until kit
/// has found the project, so a broken `kit.toml` or `--project` gets no pointer.
static SHEET: OnceLock<Option<&'static str>> = OnceLock::new();

/// Sets the sheet usage errors point to: the command's, or None for a call that names no
/// command kit knows, whose errors point to the core.
pub fn point_to(sheet: Option<&'static str>) {
    let _ = SHEET.set(sheet);
}

/// The line that ends a usage error about the arguments of a call naming `sheet`; kit skill's
/// lists the sheets.
fn pointer(sheet: Option<&str>) -> String {
    match sheet {
        Some("skill") => {
            format!("kit: see kit skill NAME, one of: {}", crate::skill::names().join(", "))
        }
        Some(sheet) => format!("kit: see kit skill {sheet}"),
        None => "kit: see kit skill".to_owned(),
    }
}

/// Writes the pointer straight to stderr, so it stays out of the journal and of
/// `kit issue file --last`.
fn print_pointer(sheet: Option<&str>) {
    let _ = writeln!(std::io::stderr(), "{}", pointer(sheet));
}

/// Ends a call whose arguments clap refused: help and version print as clap prints them, and
/// an error is followed by the pointer to `sheet`, the sheet of the command typed.
pub fn clap_exit(error: clap::Error, sheet: Option<&str>) -> ExitCode {
    if !error.use_stderr() {
        error.exit();
    }
    let _ = error.print();
    print_pointer(sheet);
    ExitCode::from(u8::try_from(error.exit_code()).unwrap_or(2))
}

/// The moment `timeout` from now; exits with 2 when the clock cannot hold it, as for a huge
/// `--timeout`.
pub fn deadline(timeout: Duration) -> anyhow::Result<Instant> {
    let deadline = Instant::now().checked_add(timeout);
    deadline.ok_or_else(|| usage(format!("--timeout {}: too long", timeout.as_secs())))
}

/// Exit 0 on success. A check that found problems returns an error after printing its
/// results, so it exits with 1 like a failed operation. An error after a signal that
/// `process::catch_signals` caught exits with 128 + the signal.
pub fn exit(result: anyhow::Result<()>) -> ExitCode {
    let code = match result {
        Ok(()) => 0,
        Err(_) if process::interrupted() != 0 => {
            // After SIGHUP the terminal may be gone, and eprintln! would panic.
            let _ = writeln!(std::io::stderr(), "kit: interrupted");
            128 + process::interrupted() as u8
        }
        Err(error) => {
            eprintln!("kit: {error:#}");
            match error.downcast_ref::<Fail>() {
                Some(Fail::Usage(_)) => {
                    if STEPS_ERROR.load(Ordering::Relaxed) {
                        print_pointer(Some("steps"));
                    } else if let Some(sheet) = SHEET.get() {
                        print_pointer(*sheet);
                    }
                    2
                }
                Some(Fail::Missing(_)) => 3,
                None => 1,
            }
        }
    };
    crate::journal::finish(code.into());
    ExitCode::from(code)
}

pub fn print_json(value: &impl Serialize) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// A file a command wrote.
#[derive(Serialize)]
pub struct FileResult {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub warnings: Vec<String>,
    /// How long the parts of a browser capture took, with `--json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timings: Option<crate::views::Timings>,
}

/// One line per file: path, width×height, size and warnings; or a JSON array with `--json`.
pub fn print_files(json: bool, files: &[FileResult]) -> anyhow::Result<()> {
    if json {
        return print_json(&files);
    }
    for file in files {
        println!("{}", file_line(file));
    }
    Ok(())
}

/// A file's line: path, width×height, size and warnings.
pub fn file_line(file: &FileResult) -> String {
    let mut line =
        format!("{} {}x{} {}", file.path.display(), file.width, file.height, size(file.bytes));
    if !file.warnings.is_empty() {
        let warnings: Vec<String> = file.warnings.iter().map(|warning| short(warning)).collect();
        line.push_str("  ");
        line.push_str(&warnings.join("; "));
    }
    line
}

pub fn size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.0} KB", bytes as f64 / KB),
        _ => format!("{:.1} MB", bytes as f64 / KB / KB),
    }
}

/// A warning cut to its first line and 200 characters, for the one-line output.
pub fn short(warning: &str) -> String {
    cut(warning.lines().next().unwrap_or_default(), 200)
}

/// A line cut to `chars` characters, with `…` when it was longer.
pub fn cut(line: &str, chars: usize) -> String {
    match line.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// The one line saying why a regular expression does not parse: regex draws a diagram above
/// its error, and the last line says what is wrong.
pub fn regex_error(error: regex::Error) -> String {
    let error = error.to_string();
    let what = error.lines().rfind(|line| !line.trim().is_empty()).unwrap_or_default().trim();
    what.strip_prefix("error: ").unwrap_or(what).to_owned()
}
