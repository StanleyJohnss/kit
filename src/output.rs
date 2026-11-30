//! Exit codes and printing shared by the commands.

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::process;

/// Errors with exit codes of their own; any other error exits with 1.
#[derive(Debug)]
pub enum Fail {
    /// Exit 2: bad arguments, or a file or setting they point to; `sheet` says where the
    /// pointer after the message leads. `journal`, when set, replaces `message` in the failure
    /// journal (used when `message` embeds foreign stderr).
    Usage { message: String, journal: Option<String>, sheet: Sheet },
    /// Exit 3: a program kit needs is missing.
    Missing(String),
    /// Exit with this code: a detached run's, which `kit wait --run` passes on, or its 124 for
    /// a run that still goes on. An empty message prints nothing.
    Exit(u8, String),
}

/// The sheet a usage error points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sheet {
    /// The sheet of the command typed.
    Command,
    /// `kit skill steps`: the error is about a steps file.
    Steps,
    /// None: the error is about the project or its kit.toml, which no sheet explains.
    Project,
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fail::Usage { message, .. } | Fail::Missing(message) | Fail::Exit(_, message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for Fail {}

pub fn usage(message: impl Into<String>) -> anyhow::Error {
    Fail::Usage { message: message.into(), journal: None, sheet: Sheet::Command }.into()
}

/// A usage error (exit 2) whose tail came from a foreign program (such as `git ls-files` or
/// `git show`): terminal stderr prints both, while the journal stores `prefix` verbatim and a
/// closed-vocabulary skeleton plus lengths for `foreign`.
pub fn foreign_usage(prefix: impl Into<String>, foreign: impl Into<String>) -> anyhow::Error {
    let prefix = prefix.into();
    let foreign = foreign.into();
    if foreign.is_empty() {
        return usage(prefix);
    }
    let message = format!("{prefix}: {foreign}");
    let journal = format!(
        "{}: {}",
        crate::journal::sanitize_kit_text(&prefix),
        crate::journal::skeleton_stderr(&foreign)
    );
    Fail::Usage { message, journal: Some(journal), sheet: Sheet::Command }.into()
}

/// A usage error about a steps file: the pointer after it names `kit skill steps`, not the
/// sheet of the command typed.
pub fn usage_steps(message: impl Into<String>) -> anyhow::Error {
    Fail::Usage { message: message.into(), journal: None, sheet: Sheet::Steps }.into()
}

/// A usage error about the project or its kit.toml, which ends with no pointer.
pub fn usage_project(message: impl Into<String>) -> anyhow::Error {
    Fail::Usage { message: message.into(), journal: None, sheet: Sheet::Project }.into()
}

pub fn missing(message: impl Into<String>) -> anyhow::Error {
    Fail::Missing(message.into()).into()
}

/// A failure that can only be kit's own, as a broken invariant: exit 1 like any other error,
/// then the command that files it, as after a panic. Any other error that exits 1 is likelier
/// the agent's or the environment's, and gets no such line.
#[derive(Debug)]
pub struct Bug(pub String);

impl fmt::Display for Bug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Bug {}

pub fn bug(message: impl Into<String>) -> anyhow::Error {
    Bug(message.into()).into()
}

/// An error carrying text relayed from a foreign program (stderr, logs, or a relayed command):
/// terminal stderr prints `shown` verbatim, while the failure journal keeps `journal` (kit's own
/// prefix verbatim plus a closed-vocabulary skeleton of the foreign part).
#[derive(Debug)]
pub struct Foreign {
    shown: String,
    journal: String,
}

impl fmt::Display for Foreign {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown)
    }
}

impl std::error::Error for Foreign {}

/// An error of kit's `prefix` followed by `foreign` output from another program: terminal stderr
/// prints both, while the journal stores `prefix` verbatim and a closed-vocabulary skeleton plus
/// lengths for `foreign`.
pub fn foreign(prefix: impl Into<String>, foreign: impl Into<String>) -> anyhow::Error {
    let prefix = prefix.into();
    let foreign = foreign.into();
    if foreign.is_empty() {
        return anyhow::anyhow!(prefix);
    }
    let shown = format!("{prefix}: {foreign}");
    let journal = format!(
        "{}: {}",
        crate::journal::sanitize_kit_text(&prefix),
        crate::journal::skeleton_stderr(&foreign)
    );
    Foreign { shown, journal }.into()
}

/// An error whose terminal text `shown` and already-sanitized `journal` text differ (such as
/// `kit wait --until`, where both the command label and the last output line are foreign).
pub fn foreign_line(shown: impl Into<String>, journal: impl Into<String>) -> anyhow::Error {
    Foreign { shown: shown.into(), journal: journal.into() }.into()
}

/// Why a failed call may be kit's own gap or bug, which `report` points at `kit issue file`.
#[derive(Clone, Copy)]
pub enum Report {
    /// Clap refused a subcommand or argument kit does not have.
    Lacking,
    /// kit panicked, or failed with a `bug`.
    Bug,
}

/// The start of `report`'s command before `<repo> --last <id>`, which `kit ssh run` looks for
/// in a host's output.
pub const FILE_POINTER: &str = "issue file --repo ";

/// The line after a failed call's last line that gives the command to file it, `written`, the
/// call's entry in the journal: its ID and, when the current directory is in another project
/// or none, the `--project` that finds it. It goes straight to stderr, so the journal entry and
/// its ID do not hold it, and a stderr that is gone costs nothing.
pub fn report(why: Report, written: &crate::journal::Written) {
    // Without the machine settings' `[reports] repo` there is nowhere to file it.
    let Some(repo) = crate::machine::reports_repo() else { return };
    let lead = match why {
        Report::Lacking => "if kit lacks what you needed, file it",
        Report::Bug => "this is a bug in kit; file it",
    };
    let project = match written.elsewhere() {
        Some(root) => format!("--project {} ", crate::shell::word(&root.to_string_lossy())),
        None => String::new(),
    };
    let id = &written.id;
    let command =
        format!(r#"kit {project}{FILE_POINTER}{repo} --last {id} --title "…" --body "…""#);
    let _ = writeln!(std::io::stderr(), "kit: {lead}: {command}");
}

/// Whether `error` exits with 2: a mistake in the arguments or what they name, rather than a
/// failure of the work.
pub fn is_usage(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref(), Some(Fail::Usage { .. }))
}

/// An error saying `message` in place of `error`, with its exit code and pointer, and still a
/// `bug` when `error` was one.
pub fn reworded(error: &anyhow::Error, message: String) -> anyhow::Error {
    match error.downcast_ref() {
        Some(Fail::Usage { sheet, .. }) => {
            Fail::Usage { message, journal: None, sheet: *sheet }.into()
        }
        Some(Fail::Missing(_)) => missing(message),
        Some(Fail::Exit(code, _)) => Fail::Exit(*code, message).into(),
        None if error.is::<Bug>() => bug(message),
        None => anyhow::anyhow!(message),
    }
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
/// `process::catch_signals` caught exits with 128 + the signal. A usage error ends with the
/// pointer to `sheet`, the sheet of the command typed, when it is about the arguments, or to the
/// core when the call names no sheet. A `bug` ends with the command that files it (`report`).
pub fn exit(result: anyhow::Result<()>, sheet: Option<&str>) -> ExitCode {
    let mut reported = false;
    let code = match result {
        Ok(()) => 0,
        Err(_) if process::interrupted() != 0 => {
            // After SIGHUP the terminal may be gone, and eprintln! would panic.
            let _ = writeln!(std::io::stderr(), "kit: interrupted");
            128 + process::interrupted() as u8
        }
        Err(error) => {
            reported = error.is::<Bug>();
            let quiet =
                matches!(error.downcast_ref(), Some(Fail::Exit(_, message)) if message.is_empty());
            if !quiet {
                let _ = writeln!(std::io::stderr(), "kit: {error:#}");
                crate::journal::keep_raw(&journal_error(&error));
            }
            // A --field that reached nothing, after the command's own error.
            if let Some(failure) = take_field_failure() {
                eprintln!("kit: {failure}");
            }
            match error.downcast_ref::<Fail>() {
                Some(Fail::Usage { sheet: own, .. }) => {
                    match own {
                        Sheet::Steps => print_pointer(Some("steps")),
                        Sheet::Command => print_pointer(sheet),
                        Sheet::Project => {}
                    }
                    2
                }
                Some(Fail::Missing(_)) => 3,
                Some(Fail::Exit(code, _)) => *code,
                None => 1,
            }
        }
    };
    // A call the journal leaves out has no ID, and so no pointer.
    if let Some(written) = crate::journal::finish(code.into())
        && reported
    {
        report(Report::Bug, &written);
    }
    ExitCode::from(code)
}

/// The paths of `--field`, set once before the command runs.
static FIELDS: OnceLock<Vec<crate::field::Path>> = OnceLock::new();

/// Parses the `--field` paths; a bad one exits 2.
pub fn set_fields(paths: &[String]) -> anyhow::Result<()> {
    let paths = paths.iter().map(|path| crate::field::Path::parse(path).map_err(usage));
    let _ = FIELDS.set(paths.collect::<anyhow::Result<_>>()?);
    Ok(())
}

/// Whether `--field` narrows the JSON output.
pub fn has_fields() -> bool {
    FIELDS.get().is_some()
}

/// Whether the command printed any JSON, so `--field` had something to pick from.
static PRINTED: AtomicBool = AtomicBool::new(false);

/// The first `--field` path that reached nothing in the printed JSON. The command goes on and
/// finishes its work; `check_fields` and `exit` report it at the end.
static FIELD_FAILURE: Mutex<Option<String>> = Mutex::new(None);

fn take_field_failure() -> Option<String> {
    FIELD_FAILURE.lock().ok()?.take()
}

/// A command that succeeded with `--field` but printed no JSON exits 2: the command has no
/// JSON output, and what it printed is its text. One whose `--field` reached nothing in its
/// JSON exits 1 with the keys there, since that depends on the data; a failed command keeps
/// its own error and exit code, and `exit` adds the field's message after it.
pub fn check_fields(result: anyhow::Result<()>) -> anyhow::Result<()> {
    if result.is_ok() && has_fields() && !PRINTED.load(Ordering::Relaxed) {
        return Err(usage("--field: this command prints no JSON to pick from"));
    }
    if result.is_ok()
        && let Some(failure) = take_field_failure()
    {
        return Err(anyhow::anyhow!(failure));
    }
    result
}

/// Whether a `--field` path starts with `key`, so a command that leaves it out of its JSON
/// unless a flag asks, as `kit pr show` does `body` without `--body`, puts it in.
pub fn field_wanted(key: &str) -> bool {
    let starts = |path: &crate::field::Path| matches!(path.steps.first(), Some(crate::field::Step::Key(first)) if first == key);
    FIELDS.get().is_some_and(|paths| paths.iter().any(starts))
}

/// What `--json` prints for `value`: the pretty JSON, or with `--field` the fields it picks,
/// one value per line. A field the value lacks prints nothing and is recorded for the exit, so
/// the command still finishes what it does after printing.
pub fn json_text(value: &impl Serialize) -> anyhow::Result<String> {
    PRINTED.store(true, Ordering::Relaxed);
    let Some(paths) = FIELDS.get() else {
        return Ok(serde_json::to_string_pretty(value)? + "\n");
    };
    match crate::field::render(&serde_json::to_value(value)?, paths) {
        Ok(text) => Ok(text),
        Err(failure) => {
            if let Ok(mut first) = FIELD_FAILURE.lock() {
                first.get_or_insert(failure);
            }
            Ok(String::new())
        }
    }
}

pub fn print_json(value: &impl Serialize) -> anyhow::Result<()> {
    print!("{}", json_text(value)?);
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

/// Formats `error`'s chain cause-by-cause for the failure journal: `Foreign`, `Fail::Usage`
/// with a journal string, and `film::video::Failed` use their pre-sanitized journal text; every
/// other cause runs `journal::sanitize_error_cause` across the whole cause string before any
/// line splitting, so multi-line foreign stderr and `.context(...)` wrappers never leak.
fn journal_error(error: &anyhow::Error) -> String {
    let parts: Vec<String> = error
        .chain()
        .map(|cause| {
            if let Some(foreign) = cause.downcast_ref::<Foreign>() {
                foreign.journal.clone()
            } else if let Some(Fail::Usage { journal: Some(journal), .. }) =
                cause.downcast_ref::<Fail>()
            {
                journal.clone()
            } else if let Some(failed) = cause.downcast_ref::<crate::film::video::Failed>() {
                failed.journal_message()
            } else {
                crate::journal::sanitize_error_cause(&cause.to_string())
            }
        })
        .collect();
    format!("kit: {}", parts.join(": "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reworded_keeps_bug_mark_and_exit_variants() {
        let plain_bug = bug("original bug");
        let reworded_bug = reworded(&plain_bug, "new bug text".into());
        assert!(reworded_bug.is::<Bug>());
        assert_eq!(reworded_bug.to_string(), "new bug text");

        let wrapped_bug = bug("inner bug").context("outer context");
        let reworded_wrapped = reworded(&wrapped_bug, "rewritten".into());
        assert!(reworded_wrapped.is::<Bug>());
        assert_eq!(reworded_wrapped.to_string(), "rewritten");

        let plain = anyhow::anyhow!("plain error");
        let reworded_plain = reworded(&plain, "other".into());
        assert!(!reworded_plain.is::<Bug>());
        assert_eq!(reworded_plain.to_string(), "other");

        let usage_steps_err = usage_steps("bad step");
        let reworded_steps = reworded(&usage_steps_err, "rewritten step".into());
        assert!(matches!(
            reworded_steps.downcast_ref::<Fail>(),
            Some(Fail::Usage { message, sheet: Sheet::Steps, .. }) if message == "rewritten step"
        ));

        let usage_proj_err = usage_project("bad project");
        let reworded_proj = reworded(&usage_proj_err, "rewritten project".into());
        assert!(matches!(
            reworded_proj.downcast_ref::<Fail>(),
            Some(Fail::Usage { message, sheet: Sheet::Project, .. }) if message == "rewritten project"
        ));

        let miss = missing("no prog");
        let reworded_miss = reworded(&miss, "missing prog".into());
        assert!(matches!(
            reworded_miss.downcast_ref::<Fail>(),
            Some(Fail::Missing(message)) if message == "missing prog"
        ));

        let exit_err: anyhow::Error = Fail::Exit(4, "stopped".into()).into();
        let reworded_exit = reworded(&exit_err, "still stopped".into());
        assert!(matches!(
            reworded_exit.downcast_ref::<Fail>(),
            Some(Fail::Exit(4, message)) if message == "still stopped"
        ));
    }

    #[test]
    fn foreign_error_keeps_terminal_text_and_skeletonizes_journal_text() {
        let err = foreign(
            "docker start exited with 1",
            "FATAL: password authentication failed for secretuser\nTOKEN=hunter2",
        )
        .context("starting scratch db");
        assert_eq!(
            format!("{err:#}"),
            "starting scratch db: docker start exited with 1: FATAL: password authentication failed for secretuser\nTOKEN=hunter2"
        );
        let journal = journal_error(&err);
        assert!(journal.starts_with("kit: starting scratch db: docker start exited with 1: "));
        assert!(!journal.contains("secretuser") && !journal.contains("hunter2"), "{journal}");
        assert!(journal.contains("fatal") && journal.contains("+1 line"), "{journal}");

        // `.context(...)` wrapping a multi-line `git` stderr error sanitizes all lines of the
        // cause structurally.
        let wrapped_git = anyhow::anyhow!(
            "git fetch origin: fatal: could not read Username\nTOKEN=s3cret on line 2"
        )
        .context("updating remote");
        let journal_git = journal_error(&wrapped_git);
        assert!(journal_git.starts_with("kit: updating remote: git fetch origin: fatal "));
        assert!(
            !journal_git.contains("s3cret") && !journal_git.contains("line 2"),
            "{journal_git}"
        );
        assert!(journal_git.contains("+1 line"), "{journal_git}");

        // `foreign_usage` keeps exit 2 (`is_usage`) while skeletonizing the foreign tail.
        let fu = foreign_usage("src: git ls-files", "fatal: secret_path\nTOKEN=hunter2");
        assert!(is_usage(&fu));
        assert_eq!(format!("{fu:#}"), "src: git ls-files: fatal: secret_path\nTOKEN=hunter2");
        let journal_fu = journal_error(&fu);
        assert!(journal_fu.starts_with("kit: src: git ls-files: fatal "));
        assert!(!journal_fu.contains("secret_path") && !journal_fu.contains("hunter2"));
    }
}
