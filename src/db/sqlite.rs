//! `kit db query --sqlite`: reads a SQLite database as `kit db query` reads PostgreSQL, the
//! statements split at `;` in one read-only transaction, the output saved and its first and last
//! lines printed. Nothing can write, in three layers. Before anything runs, kit's lexer refuses
//! what could open or write another file, load code or lift the read-only setting (`guard`),
//! and for a host's sqlite3 shell its commands and its functions that touch files or run SQL
//! text (`shell_guard`). The file opens read-only, never immutable, with `query_only` on.
//! SQLite's own authorizer, which sees each statement as SQLite parsed it, refuses ATTACH,
//! DETACH (VACUUM INTO attaches its new file), a PRAGMA that sets a value and the functions that
//! touch files or run SQL text, and the limit of attached databases is 0. On this machine kit
//! reads with its built-in SQLite. On a host it feeds a Python program that does the same to
//! `python3`, else the SQL to `sqlite3 -safe -readonly`, on stdin through ssh, so no SQL reaches
//! a command line.

use std::fs;
use std::io::{BufWriter, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::Serialize;

use super::{CD, HOST_PREFIX, Psql, QueryArgs, REMOTE_GRACE, Ran, host_words, seconds_left, stem};
use crate::Ctx;
use crate::capture::{open_out, read_capped, settle, signalled};
use crate::output::{missing, print_json, usage};
use crate::process::{self, End, Stop};
use crate::project::stamp;
use crate::shell::quote;
use crate::{ssh, tools};

/// The pragmas that may take a value, which names what they read: a table, an index or a number
/// of errors.
const QUERY_PRAGMAS: &[&str] = &[
    "foreign_key_check",
    "foreign_key_list",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "quick_check",
    "table_info",
    "table_list",
    "table_xinfo",
];

/// The pragmas refused without a value too: they checkpoint, vacuum or analyze.
const DENIED_PRAGMAS: &[&str] = &["incremental_vacuum", "optimize", "wal_checkpoint"];

/// The functions refused on every path: they load code.
const DENIED_FUNCTIONS: &[&str] = &["fts3_tokenizer", "load_extension"];

/// The sqlite3 shell's functions that read or write files or run SQL text (`fsdir` is its table
/// of files): the text check refuses them only when the shell reads, since SQLite and Python
/// have none of them, and the authorizers deny them too.
const SHELL_FUNCTIONS: &[&str] =
    &["edit", "eval", "fsdir", "readfile", "sha3_query", "writefile", "zipfile", "zipfile_cds"];

/// The exit of a host's reader for a path that is missing, not a file or unreadable, after an
/// `Error: PATH: WHY` line: kit exits 2 with it, as on this machine.
const PATH_EXIT: i32 = 66;

/// The Python reader's exit when its SQLite is older than 3.8.0, which has no `query_only`.
const OLD_EXIT: i32 = 69;

/// POSIX sh that checks the path, its `$1`, as kit does on this machine, then runs the rest of
/// its words with the path last; else it prints `Error: PATH: WHY` and exits `PATH_EXIT`.
const SHELL_CHECK: &str = "p=$1; shift; if [ ! -e \"$p\" ]; then m='No such file or directory \
                           (os error 2)'; elif [ ! -f \"$p\" ]; then m='not a file'; elif [ ! \
                           -r \"$p\" ]; then m='Permission denied (os error 13)'; else exec \
                           \"$@\" \"$p\"; fi; printf 'Error: %s: %s\\n' \"$p\" \"$m\" >&2; \
                           exit 66";

/// More words refused outside strings and comments, and why: ATTACH and DETACH, VACUUM, whose
/// INTO writes a new file even from a read-only connection, and `pragma_optimize`, the table form
/// of PRAGMA optimize.
const DENIED_WORDS: &[(&str, &str)] = &[
    ("attach", "opens another database file"),
    ("detach", "changes the files the session reads"),
    ("pragma_optimize", "could write the database"),
    ("vacuum", "could write a new file (VACUUM INTO)"),
];

/// The Python program that reads on a host (see the module's comment).
const PYTHON: &str = include_str!("sqlite.py");

/// How long the busy handler sleeps between two tries for a lock.
const LOCK_STEP: Duration = Duration::from_millis(20);

/// The longest the check for python3 and sqlite3 may take on a host.
const PROBE_SECONDS: u64 = 5;

/// POSIX sh that prints `kit-reader` and what reads SQLite on the host: python3 with its sqlite3
/// module, else a sqlite3 shell that knows `-safe` (3.37 and newer), else `none`.
const PROBE: &str = "if python3 -c 'import sqlite3' >/dev/null 2>&1; then echo kit-reader \
                     python3; elif sqlite3 -safe -version >/dev/null 2>&1; then echo kit-reader \
                     sqlite3; else echo kit-reader none; fi";

/// The SQLite database `kit db query` reads, from `--sqlite` or `[db] sqlite`.
pub(super) struct Sqlite {
    /// As given; on a host an absolute path.
    path: String,
    /// Where a relative path starts: the current directory for `--sqlite`, the project's root
    /// for `[db] sqlite`.
    base: PathBuf,
    host: Option<String>,
    os_user: Option<String>,
}

#[derive(Serialize)]
struct Outcome {
    sqlite: String,
    host: Option<String>,
    os_user: Option<String>,
    /// What read the file: `kit`, or `python3` or `sqlite3` on the host.
    reader: &'static str,
    #[serde(flatten)]
    ran: Ran,
}

/// The SQLite database to read, or None for PostgreSQL: `--sqlite`, else `[db] sqlite` unless a
/// flag of PostgreSQL (`--container`, `--database`, `--user`, `--scratch`) is given. The host is
/// `--host`, else, for `[db] sqlite` only, `host` in `[db]`, with `os_user` as for psql.
/// `[db] sqlite` with `container`, `database` or `user` exits 2 unless `--scratch` is given, as
/// `--sqlite` with their flags does in clap.
pub(super) fn wanted(ctx: &Ctx, args: &QueryArgs) -> Result<Option<Sqlite>> {
    if args.scratch.is_some() {
        return Ok(None);
    }
    let project = ctx.project.as_ref();
    let db = project.map(|project| &project.config.db);
    if let Some(db) = db.filter(|db| db.sqlite.is_some())
        && (db.container.is_some() || db.database.is_some() || db.user.is_some())
    {
        return Err(usage(
            "kit.toml: [db] has sqlite with container, database or user: keep the SQLite file \
             or the PostgreSQL database",
        ));
    }
    let postgres = args.container.is_some() || args.database.is_some() || args.user.is_some();
    let key = db.and_then(|db| db.sqlite.as_ref()).filter(|_| !postgres);
    let (path, base) = match (&args.sqlite, key, project) {
        (Some(path), _, _) => (path.clone(), std::env::current_dir()?),
        (None, Some(path), Some(project)) => (path.clone(), project.root.clone()),
        _ => return Ok(None),
    };
    let source = if args.sqlite.is_some() { "--sqlite" } else { "kit.toml: [db] sqlite" };
    if path.is_empty() || path.contains('\0') {
        return Err(usage(format!("{source}: empty or with a NUL byte")));
    }
    if let Some(db) = db
        && db.os_user.is_some()
        && db.host.is_none()
    {
        return Err(usage("kit.toml: [db] os_user needs host in [db]"));
    }
    // `host` and `os_user` in [db] go with its `sqlite`: an explicit --sqlite is read on this
    // machine unless --host is given.
    let keys = db.filter(|_| args.sqlite.is_none());
    let (host, os_user) = super::host_and_os_user(
        args.host.clone(),
        args.os_user.clone(),
        keys,
        args.host.is_some(),
    )?;
    if host.is_some() && !path.starts_with('/') {
        return Err(usage(format!("{source}: {path}: on a host the path must be absolute")));
    }
    Ok(Some(Sqlite { path, base, host, os_user }))
}

/// Reads the database `sqlite` names with the SQL, on this machine or on its host, by
/// `--timeout`'s `end`.
pub(super) fn query(
    ctx: &Ctx,
    sqlite: Sqlite,
    sql: &str,
    args: &QueryArgs,
    end: Instant,
) -> Result<()> {
    let statements =
        guard(sql).map_err(|problem| usage(format!("kit runs only reads: {problem}")))?;
    if statements.is_empty() {
        return Err(usage("the SQL is empty"));
    }
    let name = Path::new(&sqlite.path).file_name().map(|name| name.to_string_lossy().into_owned());
    let label = name.unwrap_or_else(|| sqlite.path.clone());
    match &sqlite.host {
        Some(host) => on_host(ctx, &sqlite, host, &label, &statements, args, end),
        None => locally(ctx, &sqlite, &label, &statements, args, end),
    }
}

/// How a read on this machine ended: None when every statement ran, else the statement that
/// failed, 0 for the opening, and SQLite's error.
type Failure = Option<(usize, rusqlite::Error)>;

/// Reads with kit's own SQLite: the output goes to the log, a failure's `Error:` line last. The
/// progress handler stops a statement at `end` or on a signal; a lock waits out `end`.
fn locally(
    ctx: &Ctx,
    sqlite: &Sqlite,
    label: &str,
    statements: &[&str],
    args: &QueryArgs,
    end: Instant,
) -> Result<()> {
    let given = sqlite.base.join(&sqlite.path);
    // Absolute, so SQLite, built to read URIs, never reads the path as one (`file:...`).
    let path =
        fs::canonicalize(&given).map_err(|error| usage(format!("{}: {error}", given.display())))?;
    if !path.is_file() {
        return Err(usage(format!("{}: not a file", given.display())));
    }
    fs::File::open(&path).map_err(|error| usage(format!("{}: {error}", given.display())))?;
    let signals = process::Signals::catch();
    let stem = format!("{}-{}", stem(label, "sqlite"), stamp(false));
    let (log, file, unstarted) = open_out(ctx.project.as_ref(), args.out.as_deref(), "db", &stem)?;
    unstarted.keep();
    let begin = Instant::now();
    let mut out = BufWriter::new(file);
    let failure = read(&path, statements, end, &mut out)?;
    out.flush().with_context(|| format!("writing {}", log.display()))?;
    drop(out);
    let seconds = begin.elapsed().as_secs_f64();
    let timed_out = failure.as_ref().is_some_and(|(_, error)| {
        Instant::now() >= end && error.sqlite_error_code() == Some(ErrorCode::OperationInterrupted)
    });
    let code = i32::from(failure.is_some());
    let status = ExitStatus::from_raw(code << 8);
    let how = if timed_out { End::TimedOut } else { End::Exited };
    // A signal the progress handler stopped the read on exits here with 128 + the signal.
    let (status, seconds) = settle(&log, signals, Ok((how, status, seconds)))?;
    let capped = read_capped(&log, args.lines, None, false)?;
    let ran = Ran {
        status,
        exit: Some(code),
        timed_out,
        seconds,
        bytes: fs::metadata(&log).map_or(0, |meta| meta.len()),
        output: log,
        lines: capped.lines,
        shown: capped.shown(),
    };
    let outcome = Outcome {
        sqlite: path.display().to_string(),
        host: None,
        os_user: None,
        reader: "kit",
        ran,
    };
    report(ctx, &outcome, label, args.timeout)?;
    let Some((statement, error)) = failure else { return Ok(()) };
    let at = match statement {
        0 => "opening it".to_owned(),
        n => format!("statement {n}"),
    };
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => bail!(
            "{label}: the database stayed locked past --timeout ({}s), at {at}: another \
             connection holds its lock",
            args.timeout
        ),
        _ if timed_out => bail!("{label}: the read stopped after {}s, at {at}", args.timeout),
        _ => bail!("{label}: {at} failed: {error}"),
    }
}

/// Opens `path` read-only and runs `statements` in one transaction, writing their rows to
/// `out`, and `Error: ...` there when one fails. Returns how it ended; Err only when `out`
/// cannot be written.
fn read(path: &Path, statements: &[&str], end: Instant, out: &mut impl Write) -> Result<Failure> {
    let db = match open(path, end) {
        Ok(db) => db,
        Err(error) => {
            writeln!(out, "Error: {error}")?;
            return Ok(Some((0, error)));
        }
    };
    for (at, statement) in statements.iter().enumerate() {
        let Err(error) = rows(&db, statement, out) else { continue };
        match error {
            Stopped::Io(error) => return Err(error.into()),
            Stopped::Sqlite(error) => {
                writeln!(out, "Error: statement {}: {error}", at + 1)?;
                return Ok(Some((at + 1, error)));
            }
        }
    }
    // The read transaction ends with the connection.
    Ok(None)
}

/// Why `rows` stopped: SQLite's error, or one writing the output.
enum Stopped {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
}

impl From<rusqlite::Error> for Stopped {
    fn from(error: rusqlite::Error) -> Self {
        Stopped::Sqlite(error)
    }
}

impl From<std::io::Error> for Stopped {
    fn from(error: std::io::Error) -> Self {
        Stopped::Io(error)
    }
}

/// The connection: read-only, never immutable, a busy handler, `query_only` on, no checkpoint
/// when it closes, no attached database, then BEGIN, the authorizer and the progress handler.
/// The busy handler waits for a lock in steps of `LOCK_STEP` and gives up at `end` or on a
/// signal, which SQLite's own busy timeout would sleep through.
fn open(path: &Path, end: Instant) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut db = Connection::open_with_flags(path, flags)?;
    db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.busy_handler(Some(move |_| {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || process::interrupted() != 0 {
            return false;
        }
        std::thread::sleep(left.min(LOCK_STEP));
        true
    }))?;
    db.execute_batch("PRAGMA query_only=1")?;
    let on: i64 = db.query_row("PRAGMA query_only", [], |row| row.get(0))?;
    if on != 1 {
        let message = "could not make the session read-only (query_only did not take)";
        let code = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR);
        return Err(rusqlite::Error::SqliteFailure(code, Some(message.into())));
    }
    db.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    db.execute_batch("BEGIN")?;
    db.authorizer(Some(authorize))?;
    let stop = move || Instant::now() >= end || process::interrupted() != 0;
    db.progress_handler(1000, Some(stop))?;
    Ok(db)
}

/// SQLite's authorizer: refuses ATTACH and DETACH, a PRAGMA with a value other than a reading
/// one's, the pragmas of `DENIED_PRAGMAS`, the functions of `DENIED_FUNCTIONS` and
/// `SHELL_FUNCTIONS`, and any action rusqlite cannot name.
fn authorize(context: AuthContext<'_>) -> Authorization {
    let denied = match context.action {
        AuthAction::Attach { .. } | AuthAction::Detach { .. } | AuthAction::Unknown { .. } => true,
        AuthAction::Pragma { pragma_name, pragma_value } => {
            let name = pragma_name.to_ascii_lowercase();
            DENIED_PRAGMAS.contains(&name.as_str())
                || (pragma_value.is_some() && !QUERY_PRAGMAS.contains(&name.as_str()))
        }
        AuthAction::Function { function_name } => {
            let name = function_name.to_ascii_lowercase();
            DENIED_FUNCTIONS.contains(&name.as_str()) || SHELL_FUNCTIONS.contains(&name.as_str())
        }
        _ => false,
    };
    if denied { Authorization::Deny } else { Authorization::Allow }
}

/// Runs one statement and writes its rows as psql prints them unaligned: a header line of the
/// column names, then each row, tabs between the fields; nothing for a statement without columns.
fn rows(db: &Connection, statement: &str, out: &mut impl Write) -> Result<(), Stopped> {
    let mut prepared = db.prepare(statement)?;
    let columns = prepared.column_count();
    if columns > 0 {
        writeln!(out, "{}", prepared.column_names().collect::<Vec<_>>().join("\t"))?;
    }
    let mut rows = prepared.query([])?;
    while let Some(row) = rows.next()? {
        let mut fields = Vec::with_capacity(columns);
        for column in 0..columns {
            fields.push(field(row.get_ref(column)?));
        }
        writeln!(out, "{}", fields.join("\t"))?;
    }
    Ok(())
}

/// A value as the Python reader prints it: NULL empty, numbers in decimal, reals as Python's
/// `repr`, text as it is, a blob as `\x` and its hex digits, as psql prints bytea.
fn field(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(real) => python_repr(real),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
        ValueRef::Blob(blob) => {
            use std::fmt::Write as _;
            let mut hex = String::with_capacity(2 + 2 * blob.len());
            hex.push_str("\\x");
            for byte in blob {
                let _ = write!(hex, "{byte:02x}");
            }
            hex
        }
    }
}

/// `real` as Python's `repr` writes it: the shortest digits that read back the same, positional
/// from 1e-4 to below 1e16 with at least one digit after the point, else `1.5e+16`, `1e-05`.
fn python_repr(real: f64) -> String {
    if real.is_nan() {
        return "nan".into();
    }
    if real.is_infinite() {
        return if real > 0.0 { "inf" } else { "-inf" }.into();
    }
    // Rust's `{:e}` gives the shortest digits too: `-1.5e-7`.
    let scientific = format!("{real:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits = mantissa.replace('.', "");
    if (-4..16).contains(&exponent) {
        let whole = exponent + 1;
        let text = if whole <= 0 {
            format!("0.{}{digits}", "0".repeat(whole.unsigned_abs() as usize))
        } else if digits.len() <= whole as usize {
            format!("{digits}{}.0", "0".repeat(whole as usize - digits.len()))
        } else {
            let (int, frac) = digits.split_at(whole as usize);
            format!("{int}.{frac}")
        };
        return format!("{sign}{text}");
    }
    let (first, rest) = digits.split_at(1);
    let rest = if rest.is_empty() { String::new() } else { format!(".{rest}") };
    let direction = if exponent < 0 { '-' } else { '+' };
    format!("{sign}{first}{rest}e{direction}{:02}", exponent.unsigned_abs())
}

/// What reads on a host.
#[derive(Clone, Copy)]
enum Reader {
    Python,
    Shell,
}

impl Reader {
    fn name(self) -> &'static str {
        match self {
            Reader::Python => "python3",
            Reader::Shell => "sqlite3",
        }
    }
}

/// Reads on `host` in two ssh logins: the first finds the reader (`PROBE`), as the read will
/// run, the second runs it with the SQL on stdin.
fn on_host(
    ctx: &Ctx,
    sqlite: &Sqlite,
    host: &str,
    label: &str,
    statements: &[&str],
    args: &QueryArgs,
    end: Instant,
) -> Result<()> {
    let os_user = sqlite.os_user.as_deref();
    let file = tools::on_path("ssh")
        .ok_or_else(|| missing(format!("ssh is not on PATH: {}", super::install_hint("ssh"))))?;
    let (reader, took) = probe(&file, host, os_user, label, args.timeout, end)?;
    if let Reader::Shell = reader {
        shell_guard(statements)
            .map_err(|problem| usage(format!("kit runs only reads: {problem}")))?;
    }
    let seconds = seconds_left(end);
    let (words, body) = match reader {
        Reader::Python => {
            (vec!["python3".into(), "-I".into(), "-".into()], python(sqlite, statements, seconds)?)
        }
        Reader::Shell => (shell_words(&sqlite.path, seconds), shell_input(statements)),
    };
    let words: Vec<String> =
        host_words(os_user, seconds, words).iter().map(|word| quote(word)).collect();
    // Quoted, so sh reads the lines up to it as they are; the SQL cannot hold the line, which
    // ends in a word it cannot know.
    let delimiter = format!("KIT_SQLITE_END_{}", super::marker());
    if body.lines().any(|line| line == delimiter) {
        return Err(usage("the SQL holds kit's end line"));
    }
    let script = format!("{CD}exec {} <<'{delimiter}'\n{body}\n{delimiter}\n", words.join(" "));
    let all: Vec<String> =
        std::iter::once("ssh".to_owned()).chain(ssh::ssh_args(&[], host, "sh -s")).collect();
    let signals = process::Signals::catch();
    let stem = format!("{}-{}-{}", stem(host, "host"), stem(label, "sqlite"), stamp(false));
    let until = end + Duration::from_secs(REMOTE_GRACE);
    let psql = Psql {
        file: &file,
        all: &all,
        input: ssh::sh_input(&script)?,
        out: args.out.as_deref(),
        stem,
        prefix: HOST_PREFIX,
        stop: Stop::Kill,
        until: until.checked_add(took).unwrap_or(until),
        end,
        remote: true,
        lines: args.lines,
    };
    let ran = psql.run(ctx, signals)?;
    let (status, exit, timed_out) = (ran.status, ran.exit, ran.timed_out);
    let last = ran.shown.last().map_or(String::new(), |line| line.trim().to_owned());
    let outcome = Outcome {
        sqlite: sqlite.path.clone(),
        host: Some(host.to_owned()),
        os_user: sqlite.os_user.clone(),
        reader: reader.name(),
        ran,
    };
    report(ctx, &outcome, label, args.timeout)?;
    let name = reader.name();
    // The reader's own error line, which a row cannot stand in for: it ends a run that exited
    // with the reader's code.
    let own = last.strip_prefix("Error: ");
    // SQLite's message in that line, after the statement or line it names, so a message that
    // quotes the SQL (`no such table: database is locked`) is no lock.
    let message = match reader {
        Reader::Python => last.strip_prefix("Error: statement "),
        Reader::Shell => ["Runtime error near line ", "Parse error near line "]
            .iter()
            .find_map(|start| last.strip_prefix(start)),
    };
    let message = message.and_then(|rest| rest.split_once(": ")).map(|(_, message)| message);
    let message = message.or(match reader {
        Reader::Python => None,
        Reader::Shell => own,
    });
    // The shell adds the code: `database is locked (5)`.
    let locked = message.is_some_and(|message| {
        message == "database is locked" || message.starts_with("database is locked (")
    });
    match (status, exit) {
        (_, Some(0)) => Ok(()),
        (_, Some(1)) if locked => bail!(
            "{label}: the database stayed locked past --timeout ({}s): another connection holds \
             its lock",
            args.timeout
        ),
        (_, Some(PATH_EXIT)) if own.is_some() => Err(usage(own.unwrap_or_default().to_owned())),
        (_, Some(OLD_EXIT)) if own.is_some() => {
            Err(missing(format!("{host}: {}", own.unwrap_or_default())))
        }
        _ if timed_out => bail!("{label}: {name} on {host} stopped after {}s", args.timeout),
        (_, Some(255)) => bail!("{label}: ssh exited with 255: no connection or login to {host}"),
        (_, Some(code)) => match super::not_found(code, &last, host, &HOST_NAMES) {
            Some(error) => Err(error),
            None => bail!("{label}: {name} on {host} exited with {code}"),
        },
        (Some(status), None) => bail!("{label}: ssh {}", signalled(status)),
        (None, None) => unreachable!("a run without a status timed out"),
    }
}

/// The first login: `PROBE` as the read will run it, under sudo and the `timeout`s. Returns the
/// reader and how long the login took.
fn probe(
    file: &Path,
    host: &str,
    os_user: Option<&str>,
    label: &str,
    timeout: u64,
    end: Instant,
) -> Result<(Reader, Duration)> {
    let begin = Instant::now();
    // A connection that failed before sh started: once more, its timeout from the time left then.
    let (answer, refusal) = ssh::retry_refused(true, end, |_| {
        let seconds = PROBE_SECONDS.min(seconds_left(end));
        let words = host_words(os_user, seconds, ["sh", "-c", PROBE].map(str::to_owned).to_vec());
        let script = format!("{CD}exec {}", super::line(&words));
        let limit = end.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
        let (pidfile, once) = (ssh::Pidfile::Skip, ssh::OnRefusal::Ignore);
        let answer = ssh::sh(file, host, &[], script.as_bytes(), pidfile, once, limit)?;
        let refused =
            matches!(&answer, Some(Ok((code, text))) if ssh::refused(*code, text.as_bytes()));
        Ok((answer, refused))
    })?;
    let took = begin.elapsed();
    let Some(answer) = answer else {
        bail!("{label}: {host} did not answer within {timeout}s, before the SQL ran");
    };
    let (code, text) = answer.map_err(|error| anyhow::anyhow!("{host}: {error}"))?;
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let last = lines.last().copied().unwrap_or("no output");
    if code == 255 {
        return Err(super::unreached(host, last, refusal));
    }
    if let Some(user) = os_user.filter(|_| ssh::sudo_refused(code, Some(last))) {
        bail!(
            "{host}: sudo needs a password to run timeout and the reader as {user} (sudo -n): \
             let the login user run any command as {user} without one, as timeout needs, or \
             leave out os_user"
        );
    }
    if code != 0 {
        if let Some(error) = super::not_found(code, last, host, &HOST_NAMES) {
            return Err(error);
        }
        bail!("{host}: the check for python3 and sqlite3 exited with {code}: {last}");
    }
    let found = lines.iter().rev().find_map(|line| line.strip_prefix("kit-reader "));
    match found {
        Some("python3") => Ok((Reader::Python, took)),
        Some("sqlite3") => Ok((Reader::Shell, took)),
        _ => Err(missing(format!(
            "{host}: kit reads SQLite there with python3 and its sqlite3 module, or with sqlite3 \
             3.37 or newer (for -safe), and found neither"
        ))),
    }
}

/// What a SQLite read needs on a host, as `not_found` names them.
const HOST_NAMES: [&str; 4] = ["python3", "sqlite3", "timeout", "sudo"];

/// The Python reader's stdin: its arguments as base64 JSON in `ARGS`, then the program.
fn python(sqlite: &Sqlite, statements: &[&str], seconds: u64) -> Result<String> {
    let args = serde_json::json!({
        "path": sqlite.path,
        "statements": statements,
        "seconds": seconds,
        "query_pragmas": QUERY_PRAGMAS,
        "denied_pragmas": DENIED_PRAGMAS,
        "denied_functions": ([DENIED_FUNCTIONS, SHELL_FUNCTIONS].concat()),
    });
    let encoded = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&args)?);
    Ok(format!("ARGS = \"{encoded}\"\n{PYTHON}"))
}

/// The sqlite3 shell's words, after `SHELL_CHECK` of the path: safe mode, read-only, the first
/// error ends the run, a header and tabs between the fields, NULL empty; `.timeout` waits for a
/// lock, `query_only` and BEGIN before the SQL, which it reads from stdin.
fn shell_words(path: &str, seconds: u64) -> Vec<String> {
    // A second before the `timeout`s send SIGINT, so a lock ends with SQLite's error.
    let wait = format!(".timeout {}", (seconds * 1000).saturating_sub(1000).max(500));
    let words = ["sh", "-c", SHELL_CHECK, "sh", path, "sqlite3", "-safe", "-readonly", "-batch"];
    let words = words.into_iter().chain(["-bail", "-header", "-separator", "\t", "-nullvalue", ""]);
    let words = words.chain(["-cmd", &wait, "-cmd", "PRAGMA query_only=1", "-cmd", "BEGIN"]);
    words.map(str::to_owned).collect()
}

/// The statements for the sqlite3 shell, each ended by `;` on a line of its own, so a `--`
/// comment at a statement's end cannot hide it.
fn shell_input(statements: &[&str]) -> String {
    statements.iter().map(|statement| format!("{statement}\n;\n")).collect()
}

/// Prints the outcome: JSON, or the lines shown and the summary line.
fn report(ctx: &Ctx, outcome: &Outcome, label: &str, timeout: u64) -> Result<()> {
    if ctx.json {
        return print_json(outcome);
    }
    let with = match outcome.host {
        Some(ref host) => format!(" on {host} with {}", outcome.reader),
        None => String::new(),
    };
    outcome.ran.print(&format!("{label} read{with}"), timeout);
    Ok(())
}

/// What the lexer sees of SQLite's SQL: words and quoted identifiers in lower case, the `;` that
/// ends a statement, at its byte, `(`, `.`, `=` and any other character outside strings and
/// comments.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    End(usize),
    Open,
    Dot,
    Equals,
    Other,
}

/// The statements of the SQL, without their `;` and those of only whitespace and comments, or
/// why kit refuses the SQL: a NUL byte and, outside strings and comments, the words of
/// `DENIED_WORDS` and `DENIED_FUNCTIONS` and a PRAGMA that sets a value or is denied.
pub(super) fn guard(sql: &str) -> Result<Vec<&str>, String> {
    if sql.contains('\0') {
        return Err("the SQL has a NUL byte".into());
    }
    let tokens = tokens(sql)?;
    for (at, token) in tokens.iter().enumerate() {
        let Token::Word(word) = token else { continue };
        if let Some((_, why)) = DENIED_WORDS.iter().find(|(denied, _)| denied == word) {
            return Err(format!("{word} {why}; kit refuses the word outside strings"));
        }
        if DENIED_FUNCTIONS.contains(&word.as_str()) {
            return Err(format!("{word} could load code"));
        }
        if word == "pragma" {
            pragma(&tokens[at + 1..])?;
        }
    }
    let ends = tokens.iter().filter_map(|token| match token {
        Token::End(at) => Some(*at),
        _ => None,
    });
    let mut from = 0;
    let mut statements = Vec::new();
    for end in ends.chain([sql.len()]) {
        let statement = &sql[from..end];
        if blank(statement.as_bytes()) < statement.len() {
            statements.push(statement);
        }
        from = end + 1;
    }
    Ok(statements)
}

/// What only the sqlite3 shell would run in `statements`, which `guard` passed: a line, each
/// statement's first among them (`shell_input`), that starts with `.`, one of its commands, and,
/// outside strings and comments, the words of `SHELL_FUNCTIONS`.
fn shell_guard(statements: &[&str]) -> Result<(), String> {
    for statement in statements {
        if let Some(line) = statement.lines().find(|line| line.trim_start().starts_with('.')) {
            return Err(format!(
                "{:?} starts with ., a sqlite3 shell command; kit refuses such a line anywhere \
                 when the shell reads, strings and comments too",
                line.trim()
            ));
        }
        for token in tokens(statement)? {
            if let Token::Word(word) = token
                && SHELL_FUNCTIONS.contains(&word.as_str())
            {
                return Err(format!("{word} could read or write files or run SQL kit cannot read"));
            }
        }
    }
    Ok(())
}

/// Refuses the PRAGMA whose tokens after the word `pragma` are `rest`: `[SCHEMA.]NAME`, then `=`
/// or `(` when it takes a value, which only the reading ones of `QUERY_PRAGMAS` may; those of
/// `DENIED_PRAGMAS` are refused either way.
fn pragma(rest: &[Token]) -> Result<(), String> {
    let mut at = 0;
    if let (Some(Token::Word(_)), Some(Token::Dot)) = (rest.first(), rest.get(1)) {
        at = 2;
    }
    let Some(Token::Word(name)) = rest.get(at) else { return Ok(()) };
    let valued = matches!(rest.get(at + 1), Some(Token::Equals | Token::Open));
    if DENIED_PRAGMAS.contains(&name.as_str()) {
        return Err(format!("PRAGMA {name} could write the database"));
    }
    if valued && !QUERY_PRAGMAS.contains(&name.as_str()) {
        return Err(format!(
            "PRAGMA {name} with a value sets it; only the pragmas that read a table, an index or \
             the integrity take one"
        ));
    }
    Ok(())
}

/// SQLite's whitespace (`sqlite3Isspace`), the vertical tab among it.
fn space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// The length of the whitespace and comments at the start of `rest`.
fn blank(rest: &[u8]) -> usize {
    let mut at = 0;
    while at < rest.len() {
        if space(rest[at]) {
            at += 1;
        } else if rest[at..].starts_with(b"--") {
            at += rest[at..].iter().position(|&b| b == b'\n').unwrap_or(rest.len() - at);
        } else if rest[at..].starts_with(b"/*") {
            at += comment(&rest[at..]).unwrap_or(rest.len() - at);
        } else {
            break;
        }
    }
    at
}

/// The length of the block comment `rest` starts with, which SQLite does not nest; None when it
/// does not end.
fn comment(rest: &[u8]) -> Option<usize> {
    rest[2..].windows(2).position(|window| window == b"*/").map(|at| at + 4)
}

/// The tokens of SQL as SQLite's tokenizer splits it: `--` comments up to a newline, `/* */`
/// ones, `'...'` strings, `"..."`, `` `...` `` and `[...]` identifiers as the words they spell.
/// A string, identifier or comment left open is refused.
fn tokens(sql: &str) -> Result<Vec<Token>, String> {
    let s = sql.as_bytes();
    // SQLite's identifier characters, `$` among them after the first.
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < s.len() {
        let rest = &s[at..];
        if rest.starts_with(b"--") {
            at += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            at += comment(rest).ok_or("a /* comment does not end")?;
        } else if matches!(rest[0], b'\'' | b'"' | b'`' | b'[') {
            let close = if rest[0] == b'[' { b']' } else { rest[0] };
            let len = quoted(rest, close).ok_or("a string or a quoted name does not end")?;
            if rest[0] != b'\'' {
                let inner = String::from_utf8_lossy(&rest[1..len - 1]);
                let doubled = (close as char).to_string().repeat(2);
                let name = inner.replace(&doubled, &(close as char).to_string());
                tokens.push(Token::Word(name.to_lowercase()));
            }
            at += len;
        } else if space(rest[0]) {
            at += 1;
        } else if word_byte(rest[0]) {
            let len = rest.iter().position(|&b| !word_byte(b) && b != b'$').unwrap_or(rest.len());
            tokens.push(Token::Word(String::from_utf8_lossy(&rest[..len]).to_ascii_lowercase()));
            at += len;
        } else {
            tokens.push(match rest[0] {
                b';' => Token::End(at),
                b'(' => Token::Open,
                b'.' => Token::Dot,
                b'=' => Token::Equals,
                _ => Token::Other,
            });
            at += 1;
        }
    }
    Ok(tokens)
}

/// The length of the string or quoted name `rest` starts with, up to `close`, quotes included;
/// a doubled closing quote stays inside, except in `[...]`, which has no escape.
fn quoted(rest: &[u8], close: u8) -> Option<usize> {
    let mut at = 1;
    while at < rest.len() {
        if rest[at] == close {
            if close != b']' && rest.get(at + 1) == Some(&close) {
                at += 2;
                continue;
            }
            return Some(at + 1);
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{guard, read};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// A directory of its own for the test `name`, holding `t.db` with one row.
    fn database(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("kit-sqlite-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1);").unwrap();
        (dir, path)
    }

    /// A write fails with SQLite's error past kit's text check, and the file stays byte for
    /// byte as it was.
    #[test]
    fn a_write_fails_and_the_file_stays() {
        let (dir, path) = database("write");
        let before = std::fs::read(&path).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let mut out = Vec::new();
        let statements = ["SELECT a FROM t", "INSERT INTO t VALUES (2)", "SELECT 3"];
        let (statement, error) = read(&path, &statements, end, &mut out).unwrap().unwrap();
        assert_eq!(statement, 2);
        assert!(error.to_string().contains("readonly"), "{error}");
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("a\n1\nError: statement 2: "), "{out}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// VACUUM INTO, which writes a new file even from a read-only connection, is refused before
    /// anything runs, however it is spelled, and SQLite's authorizer refuses it past the check;
    /// so is a PRAGMA that sets a value after a vertical tab, which SQLite reads as whitespace.
    #[test]
    fn vacuum_into_is_refused() {
        let refused = [
            "VACUUM INTO '/tmp/x.db'",
            "select 1;/* x */ VaCuUm\n\"main\" INTO 'x'",
            "PRAGMA query_only \x0b= 0",
        ];
        for sql in refused {
            assert!(guard(sql).is_err(), "passed: {sql}");
        }
        let (dir, path) = database("vacuum");
        let copy = dir.join("copy.db");
        // After a COMMIT, since SQLite runs no VACUUM in kit's transaction.
        let statement = format!("VACUUM INTO '{}'", copy.display());
        let end = Instant::now() + Duration::from_secs(10);
        let failure = read(&path, &["COMMIT", &statement], end, &mut Vec::new()).unwrap();
        let (statement, error) = failure.unwrap();
        let denied = Some(rusqlite::ErrorCode::AuthorizationForStatementDenied);
        assert_eq!((statement, error.sqlite_error_code()), (2, denied));
        assert!(!copy.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
