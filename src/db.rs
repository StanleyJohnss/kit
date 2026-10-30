//! `kit db query`: runs SQL with psql, locally or in a docker container, saves its whole output
//! to a log and prints its first and last lines, as `kit run` does. The SQL runs between
//! `BEGIN READ ONLY` and `ROLLBACK` in a session whose transactions default to read-only, and a
//! lexer first refuses the statements that would end that transaction, make it read-write or
//! act outside it. That guards against mistakes; a role that may only read is the boundary.

use std::fs;
use std::path::PathBuf;
use std::process::{Command as Process, Stdio};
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
    /// Seconds each statement may run (the server's statement_timeout) and before kit stops
    /// psql.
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
    let key = |pick: fn(&DbConfig) -> &Option<String>| config.and_then(|db| pick(db).clone());
    let container = args.container.or_else(|| key(|db| &db.container));
    let database = args.database.or_else(|| key(|db| &db.database));
    let user = args.user.or_else(|| key(|db| &db.user));
    if container.is_none() && database.is_none() && user.is_none() {
        return Err(usage(
            "no database: give --database, --user or --container, or a [db] section in kit.toml",
        ));
    }
    for (name, value) in [("container", &container), ("database", &database), ("user", &user)] {
        if value.as_deref().is_some_and(|value| value.is_empty() || value.contains('\0')) {
            return Err(usage(format!("--{name}: empty or with a NUL byte")));
        }
    }
    if container.as_deref().is_some_and(|name| name.starts_with('-')) {
        return Err(usage("--container: a name cannot start with -"));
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
    let timeout = Duration::from_secs(args.timeout);
    deadline(timeout)?;
    let target = container.clone().map_or(Target::Local, Target::Container);
    let psql = psql(database.as_deref(), user.as_deref(), args.timeout, &sql);
    let (all, stem) = match &target {
        Target::Local => (psql, "local".to_owned()),
        Target::Container(name) => {
            let docker = ["docker", "exec", "-i", name.as_str()].map(str::to_owned);
            let stem = Some(words(name)).filter(|stem| !stem.is_empty());
            (docker.into_iter().chain(psql).collect(), stem.unwrap_or("container".into()))
        }
    };
    let file =
        tools::on_path(&all[0]).ok_or_else(|| missing(format!("{} is not on PATH", all[0])))?;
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
    let mut command = Process::new(&file);
    command.args(&all[1..]).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    let deadline = deadline(timeout)?;
    let runner = Program { file: &file, words: &all, cwd: &cwd, log: &path, prefix: PREFIX };
    let mut child = runner.start(&mut command)?;
    unstarted.keep();
    // On a timeout or signal SIGINT first, on which psql cancels its query on the server. A
    // docker client stopped so leaves psql in the container to the server's statement_timeout.
    let (finished, forgotten) = runner.watch(&mut child, deadline, Stop::Grace)?;
    let (status, seconds) = settle(&path, signals, finished)?;
    forgotten?;
    let capped = read_capped(&path, args.lines, None)?;
    let label = database.clone().or_else(|| container.clone()).unwrap_or("psql".into());
    let outcome = Outcome {
        database,
        user,
        container,
        exit: status.and_then(|status| status.code()),
        timed_out: status.is_none(),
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
        println!(
            "{label} read {}: {} lines, {} in {}",
            ended(status, seconds, args.timeout),
            outcome.lines,
            size(outcome.bytes),
            outcome.output.display()
        );
    }
    match (status, outcome.exit, &target) {
        (_, Some(0), _) => Ok(()),
        (None, _, _) => bail!("{label}: psql stopped after {}s", args.timeout),
        // docker exec's codes for a program it cannot start in the container.
        (_, Some(126 | 127), Target::Container(name)) => {
            Err(missing(format!("psql not found in container {name}")))
        }
        (_, Some(code), _) => bail!("{label}: {} exited with {code}", all[0]),
        (Some(status), None, _) => bail!("{label}: {} {}", all[0], signalled(status)),
    }
}

/// psql's words: no psqlrc, no password prompt, tab-separated rows without a footer, a stop at
/// the first error, and the SQL between `BEGIN READ ONLY` and `ROLLBACK`, each `-c` sent as is,
/// without psql's backslash commands. The connection's options make every transaction
/// read-only by default, bound each statement and keep `\` in plain strings literal, so the
/// server reads the strings where `guard` does.
fn psql(database: Option<&str>, user: Option<&str>, timeout: u64, sql: &str) -> Vec<String> {
    let mut conninfo = String::new();
    for (key, value) in [("dbname", database), ("user", user)] {
        if let Some(value) = value {
            // libpq's quoting: single quotes, with `\` before a `\` or `'` inside.
            let value = value.replace('\\', "\\\\").replace('\'', "\\'");
            conninfo.push_str(&format!("{key}='{value}' "));
        }
    }
    // Last, so no key before it sets options; psql's own -c run before none of them.
    conninfo.push_str(&format!(
        "options='-c default_transaction_read_only=on -c statement_timeout={timeout}s \
         -c standard_conforming_strings=on'"
    ));
    let words = ["psql", "-X", "-q", "-w", "-A", "-F", "\t", "-P", "footer=off"];
    let words = words.into_iter().chain(["-v", "ON_ERROR_STOP=1", &conninfo]);
    let words = words.chain(["-c", "BEGIN READ ONLY", "-c", sql, "-c", "ROLLBACK"]);
    words.map(str::to_owned).collect()
}

/// Statements that end kit's transaction or act outside it, refused as the first word of a
/// statement: a `ROLLBACK` or `COMMIT` would let the statements after it run in transactions of
/// their own.
const FIRST: &[&str] = &[
    "abort",
    "analyse",
    "analyze",
    "begin",
    "checkpoint",
    "cluster",
    "commit",
    "end",
    "load",
    "lock",
    "reindex",
    "rollback",
    "start",
    "vacuum",
];

/// Words refused anywhere: the settings that make a transaction read-write, and functions that
/// act outside the transaction, which a read-only one still runs (PostgreSQL 18 runs all of
/// these in one).
const NAMES: &[&str] = &[
    "characteristics",
    "default_transaction_read_only",
    "lo_export",
    "lo_import",
    "pg_cancel_backend",
    "pg_promote",
    "pg_reload_conf",
    "pg_rotate_logfile",
    "pg_switch_wal",
    "pg_terminate_backend",
    "set_config",
    "transaction_read_only",
];

/// The starts of the names of more such functions: replication slots and origins, backups,
/// statistics resets, dblink's connections and adminpack's files.
const PREFIXES: &[&str] = &[
    "dblink",
    "pg_backup_",
    "pg_copy_",
    "pg_create_",
    "pg_drop_",
    "pg_file_",
    "pg_logical_",
    "pg_replication_",
    "pg_stat_reset",
    "pg_wal_replay_",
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
    if sql.trim_start().starts_with('\\') {
        return Err("it starts with \\, a psql command".into());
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
            return Err(format!("{first} would end the read-only transaction or act outside it"));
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
            if word == "read" && statement.get(at + 1) == Some(&Token::Word("write".into())) {
                return Err("READ WRITE would make the transaction writable".into());
            }
            if NAMES.contains(&word.as_str())
                || PREFIXES.iter().any(|start| word.starts_with(start))
            {
                return Err(format!(
                    "{word} changes the read-only setting or acts outside the transaction"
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

/// The tokens of SQL as PostgreSQL's lexer splits it: comments (`--`, nested `/* */`), strings
/// (`'...'`, `E'...'` with backslash escapes, `$tag$...$tag$`) and the quotes of `"..."` drop
/// out. Something left open runs to the end, where the server fails to parse it and runs none of
/// the SQL. A `U&"..."` identifier, whose escapes could spell any word, is refused.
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
            at += quoted(rest, b'\'', false);
        } else if rest[0] == b'"' {
            let len = quoted(rest, b'"', false);
            let inner = &rest[1..len];
            let inner = inner.strip_suffix(b"\"").unwrap_or(inner);
            tokens.push(Token::Word(String::from_utf8_lossy(inner).to_lowercase()));
            at += len;
        } else if rest[0] == b'$' {
            // A dollar quote, else a parameter such as $1.
            at += dollar(rest).unwrap_or(1);
        } else if rest[0].is_ascii_whitespace() || rest[0] == b'\x0b' {
            at += 1;
        } else if word_byte(rest[0]) {
            // Identifiers may hold `$` after their first character.
            let len = rest.iter().position(|&b| !word_byte(b) && b != b'$').unwrap_or(rest.len());
            let word = String::from_utf8_lossy(&rest[..len]).to_ascii_lowercase();
            at += len;
            match s.get(at) {
                Some(b'\'') if word == "e" => at += quoted(&s[at..], b'\'', true),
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
            "COPY (SELECT 1) TO PROGRAM 'rm x'",
            "COPY t TO '/tmp/x'",
            "LOCK TABLE t",
            " \\copy t to x",
            "SELECT '\\'; COMMIT; --'",
            "SELECT U&\"d\\0065fault_transaction_read_only\"",
        ];
        for sql in refused {
            assert!(guard(sql).is_err(), "passed: {sql}");
        }
        let passed = [
            "SELECT 'COMMIT; END' -- ; COMMIT\n, \"end\" FROM t",
            "SELECT /* /* */ ; COMMIT */ 1",
            "SELECT $$; COMMIT$$, $a$ ; END $a$, $1",
            "SELECT E'\\'; COMMIT; --'",
            "SELECT CASE WHEN read THEN 1 END FROM t; EXPLAIN ANALYZE SELECT 1",
            "COPY (SELECT 1) TO STDOUT WITH (FORMAT csv)",
        ];
        for sql in passed {
            assert_eq!(guard(sql), Ok(()), "{sql}");
        }
    }
}
