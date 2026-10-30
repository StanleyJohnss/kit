//! `kit db query`: runs SQL with psql, locally or in a docker container, saves its whole output
//! to a log and prints its first and last lines, as `kit run` does. The SQL runs between
//! `BEGIN READ ONLY` and `ROLLBACK` in a session whose transactions default to read-only, a
//! savepoint after it fails when it left that transaction, and a lexer first refuses the
//! statements that would end the transaction, make it read-write or act outside it. That guards
//! against mistakes; a role that may only read is the boundary.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, Stop};
use crate::project::{stamp, words};
use crate::run::Program;
use crate::tools;

/// The pidfiles of queries: `db-<kit pid>-<pid>`.
const PREFIX: &str = "db-";

/// The oldest psql kit runs: `\set VERBOSITY sqlstate`, which the savepoint check needs, came
/// with psql 12.
const OLDEST_PSQL: u32 = 12;

/// Seconds kit gives `timeout` in a container to stop psql before it stops docker itself.
const CONTAINER_GRACE: u64 = 10;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Run read-only SQL with psql, locally or in a docker container, and save its output.
    Query(QueryArgs),
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("input").required(true).args(["sql", "file"]))]
pub struct QueryArgs {
    /// The SQL: one statement or several, separated by `;`.
    #[arg(long, value_name = "SQL")]
    sql: Option<String>,
    /// Read the SQL from this file.
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,
    /// Run psql in this docker container [default: `container` in [db]].
    #[arg(long, value_name = "NAME")]
    container: Option<String>,
    /// The database [default: `database` in [db], else psql's].
    #[arg(long, value_name = "NAME")]
    database: Option<String>,
    /// The database role [default: `user` in [db], else psql's].
    #[arg(long, value_name = "ROLE")]
    user: Option<String>,
    /// Save the output to this file [default: db/CONTAINER-TIME.log or db/local-TIME.log in
    /// kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds psql may run, each statement and the whole run.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    timeout: u64,
    /// Lines of output to print: the first half and the last half.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(2..))]
    lines: u64,
}

/// `[db]` in kit.toml: the database `kit db query` reads. Each flag overrides its key.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbConfig {
    pub container: Option<String>,
    pub database: Option<String>,
    pub user: Option<String>,
}

/// Where psql runs. A host over ssh would be a third kind, its words quoted for the remote
/// shell.
enum Target {
    Local,
    Container(String),
}

#[derive(Serialize)]
struct Outcome {
    database: Option<String>,
    user: Option<String>,
    container: Option<String>,
    /// psql's exit code, or docker's.
    exit: Option<i32>,
    timed_out: bool,
    seconds: f64,
    output: PathBuf,
    lines: u64,
    bytes: u64,
    /// The lines printed: the first and last ones, with a line for those cut between them.
    shown: Vec<String>,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Query(args) => query(ctx, args),
    }
}

fn query(ctx: &Ctx, args: QueryArgs) -> Result<()> {
    let config = ctx.project.as_ref().map(|project| &project.config.db);
    let container =
        setting(args.container, config.and_then(|db| db.container.as_ref()), "container")?;
    let database = setting(args.database, config.and_then(|db| db.database.as_ref()), "database")?;
    let user = setting(args.user, config.and_then(|db| db.user.as_ref()), "user")?;
    if container.is_none() && database.is_none() && user.is_none() {
        return Err(usage(
            "no database: give --database, --user or --container, or a [db] section in kit.toml",
        ));
    }
    let sql = match (args.sql, &args.file) {
        (Some(sql), _) => sql,
        (None, Some(file)) => fs::read_to_string(file)
            .map_err(|error| usage(format!("{}: {error}", file.display())))?,
        (None, None) => unreachable!("clap requires --sql or --file"),
    };
    if sql.trim().is_empty() {
        return Err(usage("the SQL is empty"));
    }
    guard(&sql).map_err(|problem| usage(format!("kit runs only reads: {problem}")))?;
    let target = container.clone().map_or(Target::Local, Target::Container);
    // In a container `timeout` stops psql, which cancels its query on SIGINT; kit stops docker
    // only when that fails.
    let limit = match target {
        Target::Local => args.timeout,
        Target::Container(_) => args.timeout + CONTAINER_GRACE,
    };
    deadline(Duration::from_secs(limit))?;
    let psql = psql(database.as_deref(), user.as_deref(), args.timeout);
    let (all, stem) = match &target {
        Target::Local => (psql, "local".to_owned()),
        Target::Container(name) => {
            let seconds = args.timeout.to_string();
            let docker = ["docker", "exec", "-i", name, "timeout", "-s", "INT", "-k", "5"];
            let docker = docker.into_iter().chain([seconds.as_str()]).map(str::to_owned);
            let stem = Some(words(name)).filter(|stem| !stem.is_empty());
            (docker.chain(psql).collect(), stem.unwrap_or("container".into()))
        }
    };
    let file =
        tools::on_path(&all[0]).ok_or_else(|| missing(format!("{} is not on PATH", all[0])))?;
    check_psql(&target, &file)?;
    let cwd = std::env::current_dir().context("reading the current directory")?;
    // As kit run does: signals caught from before open_out, so one until psql starts leaves no
    // empty --out.
    let signals = process::Signals::catch();
    let stem = format!("{stem}-{}", stamp(false));
    let (path, log, unstarted) = open_out(ctx.project.as_ref(), args.out.as_deref(), "db", &stem)?;
    process::stop_orphans(PREFIX)?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    // The SQL goes through stdin, `-f -`, which has no size limit, unlike an argument.
    let mut command = Process::new(&file);
    command.args(&all[1..]).stdin(Stdio::piped()).stdout(log.try_clone()?).stderr(log);
    let deadline = deadline(Duration::from_secs(limit))?;
    let runner = Program { file: &file, words: &all, cwd: &cwd, log: &path, prefix: PREFIX };
    let mut child = runner.start(&mut command)?;
    unstarted.keep();
    let mut stdin = child.stdin.take().context("psql without stdin")?;
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(sql.as_bytes());
    });
    // On kit's timeout or a signal SIGINT first, on which local psql cancels its query.
    let (finished, forgotten) = runner.watch(&mut child, deadline, Stop::Grace)?;
    let (status, seconds) = settle(&path, signals, finished)?;
    forgotten?;
    let _ = writer.join();
    let capped = read_capped(&path, args.lines, None)?;
    let label = database.clone().or_else(|| container.clone()).unwrap_or("psql".into());
    let exit = status.and_then(|status| status.code());
    // psql that `timeout` or kit stopped, or that the server's statement_timeout cancelled.
    let timed_out = status.is_none() || (exit != Some(0) && seconds >= args.timeout as f64);
    let outcome = Outcome {
        database,
        user,
        container,
        exit,
        timed_out,
        seconds,
        bytes: fs::metadata(&path).map_or(0, |meta| meta.len()),
        output: path,
        lines: capped.lines,
        shown: capped.shown(),
    };
    if ctx.json {
        print_json(&outcome)?;
    } else {
        for line in &outcome.shown {
            println!("{line}");
        }
        let ended = if timed_out {
            format!("stopped after {}s", args.timeout)
        } else {
            ended(status, seconds, args.timeout)
        };
        println!(
            "{label} read {ended}: {} lines, {} in {}",
            outcome.lines,
            size(outcome.bytes),
            outcome.output.display()
        );
    }
    // The savepoint's error, which `\set VERBOSITY sqlstate` prints as its code alone:
    // no_active_sql_transaction.
    let left = outcome.shown.last().is_some_and(|line| line.trim_end().ends_with(" 25P01"));
    match (status, exit) {
        _ if timed_out => bail!("{label}: psql stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
        _ if left => bail!(
            "{label}: the SQL left kit's read-only transaction, so what it ran after that ran \
             outside it"
        ),
        (_, Some(code)) => bail!("{label}: {} exited with {code}", all[0]),
        (Some(status), None) => bail!("{label}: {} {}", all[0], signalled(status)),
        (None, None) => unreachable!("a run without a status timed out"),
    }
}

/// The value of `--NAME`, else of `NAME` in `[db]`: not empty, without a NUL byte, and for a
/// container not starting with `-`, where docker would read an option.
fn setting(flag: Option<String>, key: Option<&String>, name: &str) -> Result<Option<String>> {
    let (value, source) = match (flag, key) {
        (Some(value), _) => (value, format!("--{name}")),
        (None, Some(value)) => (value.clone(), format!("kit.toml: [db] {name}")),
        (None, None) => return Ok(None),
    };
    if value.is_empty() || value.contains('\0') {
        return Err(usage(format!("{source}: empty or with a NUL byte")));
    }
    if name == "container" && value.starts_with('-') {
        return Err(usage(format!("{source}: a container name cannot start with -")));
    }
    Ok(Some(value))
}

/// Exits 3 unless psql, and `timeout` in a container, are there and psql is 12 or newer.
fn check_psql(target: &Target, file: &Path) -> Result<()> {
    let (version, what) = match target {
        Target::Local => (tools::version(file, &["--version"]), "psql".to_owned()),
        Target::Container(name) => {
            let probe = ["exec", name, "timeout", "30", "psql", "--version"];
            let what = format!("psql in container {name} (docker exec {name} timeout 30 psql)");
            (tools::version(file, &probe), what)
        }
    };
    let major: Option<u32> =
        version.as_deref().and_then(|version| version.split('.').next()?.parse().ok());
    match (major, version) {
        (Some(major), _) if major >= OLDEST_PSQL => Ok(()),
        (_, Some(version)) => {
            Err(missing(format!("{what} is {version}; kit needs psql {OLDEST_PSQL} or newer")))
        }
        (_, None) => Err(missing(format!("{what}: not found or printed no version"))),
    }
}

/// psql's words: no psqlrc, no password prompt, tab-separated rows without a footer and a stop
/// at the first error. The connection's options make every transaction read-only by default,
/// bound each statement and keep `\` in plain strings literal, so the server and psql read the
/// strings where `guard` does. The SQL, from stdin, runs between `BEGIN READ ONLY` and
/// `ROLLBACK`; the savepoint before the `ROLLBACK` fails when the SQL left the transaction.
fn psql(database: Option<&str>, user: Option<&str>, timeout: u64) -> Vec<String> {
    let mut conninfo = String::from("--dbname=");
    for (key, value) in [("dbname", database), ("user", user)] {
        if let Some(value) = value {
            // libpq's quoting: single quotes, with `\` before a `\` or `'` inside.
            let value = value.replace('\\', "\\\\").replace('\'', "\\'");
            conninfo.push_str(&format!("{key}='{value}' "));
        }
    }
    // Last, so no key before it sets options.
    conninfo.push_str(&format!(
        "options='-c default_transaction_read_only=on -c statement_timeout={timeout}s \
         -c standard_conforming_strings=on'"
    ));
    let words = ["psql", "-X", "-q", "-w", "-A", "-F", "\t", "-P", "footer=off"];
    let words = words.into_iter().chain(["-v", "ON_ERROR_STOP=1", &conninfo]);
    let words = words.chain(["-c", "BEGIN READ ONLY", "-f", "-"]);
    let words = words.chain(["-c", "\\set VERBOSITY sqlstate", "-c", "SAVEPOINT kit_guard"]);
    words.chain(["-c", "ROLLBACK"]).map(str::to_owned).collect()
}

/// Statements that end kit's transaction, act outside it or run SQL kit cannot read, refused as
/// the first word of a statement: a `ROLLBACK` or `COMMIT` would let the statements after it
/// run in transactions of their own.
const FIRST: &[&str] = &[
    "abort",
    "analyse",
    "analyze",
    "begin",
    "call",
    "checkpoint",
    "cluster",
    "commit",
    "do",
    "end",
    "load",
    "lock",
    "reindex",
    "rollback",
    "start",
    "vacuum",
];

/// Words refused anywhere: the settings that make a transaction read-write or lift the
/// timeouts, `EXECUTE` and the functions that run SQL text, and the functions that act outside
/// the transaction, which a read-only one still runs (PostgreSQL 18 runs them in one).
const NAMES: &[&str] = &[
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "default_transaction_read_only",
    "execute",
    "idle_in_transaction_session_timeout",
    "lo_export",
    "lo_import",
    "pg_backup_start",
    "pg_backup_stop",
    "pg_cancel_backend",
    "pg_copy_logical_replication_slot",
    "pg_copy_physical_replication_slot",
    "pg_create_logical_replication_slot",
    "pg_create_physical_replication_slot",
    "pg_create_restore_point",
    "pg_drop_replication_slot",
    "pg_file_rename",
    "pg_file_sync",
    "pg_file_unlink",
    "pg_file_write",
    "pg_logfile_rotate",
    "pg_logical_emit_message",
    "pg_logical_slot_get_binary_changes",
    "pg_logical_slot_get_changes",
    "pg_promote",
    "pg_reload_conf",
    "pg_replication_origin_advance",
    "pg_replication_origin_create",
    "pg_replication_origin_drop",
    "pg_replication_origin_session_reset",
    "pg_replication_origin_session_setup",
    "pg_replication_origin_xact_reset",
    "pg_replication_origin_xact_setup",
    "pg_replication_slot_advance",
    "pg_rotate_logfile",
    "pg_start_backup",
    "pg_stat_reset",
    "pg_stat_reset_backend_stats",
    "pg_stat_reset_replication_slot",
    "pg_stat_reset_shared",
    "pg_stat_reset_single_function_counters",
    "pg_stat_reset_single_table_counters",
    "pg_stat_reset_slru",
    "pg_stat_reset_subscription_stats",
    "pg_stat_statements_reset",
    "pg_stop_backup",
    "pg_switch_wal",
    "pg_switch_xlog",
    "pg_sync_replication_slots",
    "pg_terminate_backend",
    "pg_wal_replay_pause",
    "pg_wal_replay_resume",
    "pg_xlog_replay_pause",
    "pg_xlog_replay_resume",
    "query_to_xml",
    "query_to_xml_and_xmlschema",
    "query_to_xmlschema",
    "set_config",
    "statement_timeout",
    "transaction_read_only",
    "transaction_timeout",
    "ts_stat",
];

/// What the guard sees of SQL: words and quoted identifiers in lower case, the `;` that ends a
/// statement, parentheses, and any other character outside strings and comments.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    End,
    Open,
    Close,
    Other,
}

/// Why kit refuses the SQL, if it does.
fn guard(sql: &str) -> Result<(), String> {
    if sql.contains('\0') {
        return Err("the SQL has a NUL byte".into());
    }
    for statement in tokens(sql)?.split(|token| *token == Token::End) {
        // The first two words, also after a parenthesis or another character.
        let mut words = statement.iter().filter_map(|token| match token {
            Token::Word(word) => Some(word.as_str()),
            _ => None,
        });
        let (first, second) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        if FIRST.contains(&first) || (first == "prepare" && second == "transaction") {
            let first = first.to_ascii_uppercase();
            return Err(format!(
                "{first} could end the read-only transaction, act outside it or run SQL kit \
                 cannot read"
            ));
        }
        if first == "copy" && !to_stdout(statement) {
            return Err("COPY may only write TO STDOUT".into());
        }
        // SHOW only reads a setting, the read-only ones too.
        if first == "show" {
            continue;
        }
        for (at, token) in statement.iter().enumerate() {
            let Token::Word(word) = token else { continue };
            let next = |text: &str| statement.get(at + 1) == Some(&Token::Word(text.into()));
            if word == "read" && next("write") {
                return Err("READ WRITE would make the transaction writable".into());
            }
            if word == "session" && next("characteristics") {
                return Err("SESSION CHARACTERISTICS would change the next transactions".into());
            }
            if NAMES.contains(&word.as_str()) || word.starts_with("dblink") {
                return Err(format!(
                    "{word} could change the read-only setting or a timeout, run SQL kit cannot \
                     read, or act outside the transaction"
                ));
            }
        }
    }
    Ok(())
}

/// Whether a COPY statement writes to STDOUT: `TO STDOUT` outside its parentheses.
fn to_stdout(statement: &[Token]) -> bool {
    let mut depth = 0i32;
    for (at, token) in statement.iter().enumerate() {
        match token {
            Token::Open => depth += 1,
            Token::Close => depth -= 1,
            Token::Word(word) if depth == 0 && word == "to" => {
                return statement.get(at + 1) == Some(&Token::Word("stdout".into()));
            }
            _ => {}
        }
    }
    false
}

/// The tokens of SQL as PostgreSQL's lexer, and psql's, split it: comments (`--`, nested
/// `/* */`), strings (`'...'`, `E'...'` with backslash escapes, each with the strings it
/// continues into, `$tag$...$tag$`) and the quotes of `"..."` drop out. Something left open runs
/// to the end, where the server fails to parse it and runs none of the SQL. Refused: a `\`,
/// which psql reads as one of its commands, a psql variable such as `:name`, which psql replaces
/// with its value, and a `U&"..."` identifier, whose escapes could spell any word.
fn tokens(sql: &str) -> Result<Vec<Token>, String> {
    let s = sql.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < s.len() {
        let rest = &s[at..];
        if rest.starts_with(b"--") {
            at += rest.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            at += comment(rest);
        } else if rest[0] == b'\'' {
            at = string(s, at, false);
        } else if rest[0] == b'"' {
            let len = quoted(rest, b'"', false);
            let inner = &rest[1..len];
            let inner = inner.strip_suffix(b"\"").unwrap_or(inner);
            tokens.push(Token::Word(String::from_utf8_lossy(inner).to_lowercase()));
            at += len;
        } else if rest[0] == b'$' {
            // A dollar quote, else a parameter such as $1.
            at += dollar(rest).unwrap_or(1);
        } else if rest[0] == b'\\' {
            return Err("\\ outside a string is a psql command".into());
        } else if rest.starts_with(b"::") {
            // A cast, which psql leaves alone.
            tokens.push(Token::Other);
            at += 2;
        } else if rest[0] == b':'
            && rest
                .get(1)
                .is_some_and(|&b| b.is_ascii_alphabetic() || b"_'\"".contains(&b) || b >= 0x80)
        {
            return Err("psql would put a variable's value in for a :name".into());
        } else if rest[0].is_ascii_whitespace() || rest[0] == b'\x0b' {
            at += 1;
        } else if word_byte(rest[0]) {
            // Identifiers may hold `$` after their first character.
            let len = rest.iter().position(|&b| !word_byte(b) && b != b'$').unwrap_or(rest.len());
            let word = String::from_utf8_lossy(&rest[..len]).to_ascii_lowercase();
            at += len;
            match s.get(at) {
                Some(b'\'') if word == "e" => at = string(s, at, true),
                Some(b'&') if word == "u" && s.get(at + 1) == Some(&b'"') => {
                    return Err("a U&\"...\" identifier hides its name from kit".into());
                }
                _ => tokens.push(Token::Word(word)),
            }
        } else {
            tokens.push(match rest[0] {
                b';' => Token::End,
                b'(' => Token::Open,
                b')' => Token::Close,
                _ => Token::Other,
            });
            at += 1;
        }
    }
    Ok(tokens)
}

/// Where the string at `at` ends, with the strings it continues into, read with backslash
/// escapes when `escapes`, as the `E` before the first one says.
fn string(s: &[u8], mut at: usize, escapes: bool) -> usize {
    loop {
        at += quoted(&s[at..], b'\'', escapes);
        match continued(s, at) {
            Some(next) => at = next,
            None => return at,
        }
    }
}

/// Where the string that ended at `at` continues: PostgreSQL joins a string to the next one
/// when only whitespace with a newline stands between them, `--` comments included, the last
/// of them ended by a newline.
fn continued(s: &[u8], mut at: usize) -> Option<usize> {
    let newline = |at: usize| matches!(s.get(at), Some(b'\n' | b'\r'));
    let comment_end = |at: usize| {
        let rest = s.get(at..).filter(|rest| rest.starts_with(b"--"))?;
        Some(at + rest.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(rest.len()))
    };
    // Spaces, tabs, form feeds and comments up to the first newline.
    loop {
        match s.get(at) {
            Some(b' ' | b'\t' | b'\x0c') => at += 1,
            Some(b'-') => at = comment_end(at)?,
            _ => break,
        }
    }
    if !newline(at) {
        return None;
    }
    loop {
        match s.get(at) {
            Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'\x0b') => at += 1,
            Some(b'-') => {
                at = comment_end(at)?;
                if !newline(at) {
                    return None;
                }
            }
            Some(b'\'') => return Some(at),
            _ => return None,
        }
    }
}

/// The length of a block comment at the start of `rest`; PostgreSQL's nest.
fn comment(rest: &[u8]) -> usize {
    let (mut depth, mut at) = (0, 0);
    while at < rest.len() {
        if rest[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if rest[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return at;
            }
        } else {
            at += 1;
        }
    }
    rest.len()
}

/// The length of the string or identifier `rest` starts with, quotes included: a doubled quote
/// stays inside, and so does one after `\` when `escapes`.
fn quoted(rest: &[u8], quote: u8, escapes: bool) -> usize {
    let mut at = 1;
    while at < rest.len() {
        let escaped = escapes && rest[at] == b'\\';
        if escaped || (rest[at] == quote && rest.get(at + 1) == Some(&quote)) {
            at += 2;
        } else if rest[at] == quote {
            return at + 1;
        } else {
            at += 1;
        }
    }
    rest.len()
}

/// The length of the dollar-quoted string `rest` starts with, if it starts with one: `$$` or
/// `$tag$`, whose tag is an identifier without `$`, up to the same tag again.
fn dollar(rest: &[u8]) -> Option<usize> {
    let tag_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let len = rest[1..].iter().position(|&b| !tag_byte(b)).map_or(rest.len(), |len| len + 1);
    if rest.get(len) != Some(&b'$') || rest.get(1).is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let tag = &rest[..=len];
    let body = &rest[tag.len()..];
    let end = body.windows(tag.len()).position(|window| window == tag);
    Some(end.map_or(rest.len(), |end| tag.len() + end + tag.len()))
}

#[cfg(test)]
mod tests {
    use super::guard;

    /// One case for each rule: the statements and words it refuses, and reads that hold the
    /// same words where the server does not run them.
    #[test]
    fn guard_refuses_writes_and_passes_reads() {
        let refused = [
            "SELECT 1; COMMIT; DELETE FROM t",
            "select 1;\nend",
            "PREPARE TRANSACTION 'x'",
            "SET TRANSACTION READ /* */ WRITE; DELETE FROM t",
            "SET \"Default_Transaction_Read_Only\" = off",
            "SELECT pg_catalog.set_config('transaction_read_only', 'off', false)",
            "SELECT pg_terminate_backend(1)",
            "SELECT pg_drop_replication_slot('s')",
            "SELECT pg_stat_statements_reset()",
            "COPY (SELECT 1) TO PROGRAM 'rm x'",
            "COPY t TO '/tmp/x'",
            "LOCK TABLE t",
            "SELECT 1;\n\\! rm x",
            "SELECT :DBNAME",
            "SELECT '\\'; COMMIT; --'",
            "SELECT E'a' -- c\n'\\''; COMMIT; SET transaction_read_only = off; --'",
            "SELECT U&\"d\\0065fault_transaction_read_only\"",
            "DO $$BEGIN PERFORM dblink_exec('x', 'DELETE FROM t'); END$$",
            "CALL p()",
            "EXECUTE p",
            "SELECT query_to_xml('DELETE FROM t', true, false, '')",
            "SELECT dblink('x', 'SELECT 1')",
            "SET statement_timeout = 0",
            "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        ];
        for sql in refused {
            assert!(guard(sql).is_err(), "passed: {sql}");
        }
        let passed = [
            "SELECT 'COMMIT; END' -- ; COMMIT\n, \"end\" FROM t",
            "SELECT /* /* */ ; COMMIT */ 1",
            "SELECT $$; COMMIT$$, $a$ ; END $a$, $1",
            "SELECT E'\\'; COMMIT; --'",
            "SELECT 'a'\n'\\'; SELECT 1",
            "SELECT CASE WHEN read THEN 1 END FROM t; EXPLAIN ANALYZE SELECT 1",
            "COPY (SELECT 1) TO STDOUT WITH (FORMAT csv)",
            "SELECT characteristics, id::text, a[1:2] FROM pg_replication_slots, pg_file_settings",
            "SELECT pg_wal_replay_pause_state(), pg_logical_slot_peek_changes('s', NULL, NULL)",
            "SELECT * FROM pg_replication_origin_status; SHOW statement_timeout",
        ];
        for sql in passed {
            assert_eq!(guard(sql), Ok(()), "{sql}");
        }
    }
}
