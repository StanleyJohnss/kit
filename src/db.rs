//! `kit db query`: runs SQL with psql, locally or in a docker container, saves its whole output
//! to a log and prints its first and last lines, as `kit run` does. The SQL runs between
//! `BEGIN READ ONLY` and `ROLLBACK` in a session whose transactions default to read-only; a
//! setting kit puts in that transaction before the SQL must still be there after it. Before
//! psql starts, kit refuses SQL that holds a word that could leave the transaction, unlock it or
//! reach outside it, wherever the word stands, and a lexer refuses finer cases. That guards
//! against mistakes; a role that may only read is the boundary.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::doctor::install_hint;
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, Stop};
use crate::project::{stamp, words};
use crate::run::Program;
use crate::tools;

/// The pidfiles of queries: `db-<kit pid>-<pid>`.
const PREFIX: &str = "db-";

/// The oldest psql kit runs: older ones take a single `-c`.
const OLDEST_PSQL: (u32, u32) = (9, 6);

/// Seconds after `--timeout` at which kit stops docker itself, when `timeout` in the container,
/// which sends SIGKILL at `--timeout` + 5, did not end psql.
const CONTAINER_GRACE: u64 = 10;

/// The `timeout` words that bound psql in a container, before the seconds.
const TIMEOUT: [&str; 5] = ["timeout", "-s", "INT", "-k", "5"];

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
    let marker = marker();
    let psql = psql(database.as_deref(), user.as_deref(), args.timeout, &marker);
    let (all, stem) = match &target {
        Target::Local => (psql, "local".to_owned()),
        Target::Container(name) => (
            container_words(name, &args.timeout.to_string(), psql),
            Some(words(name)).filter(|stem| !stem.is_empty()).unwrap_or("container".into()),
        ),
    };
    let file = tools::on_path(&all[0])
        .ok_or_else(|| missing(format!("{} is not on PATH: {}", all[0], install_hint(&all[0]))))?;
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
    // The SQL goes through stdin, `-f -`, which has no size limit, unlike an argument. psql
    // reads it, and the server its strings, in UTF-8, the encoding kit's lexer reads.
    let mut command = Process::new(&file);
    command.args(&all[1..]).env("PGCLIENTENCODING", "UTF8");
    command.stdin(Stdio::piped()).stdout(log.try_clone()?).stderr(log);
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
    // GNU timeout exits 124, or 137 after its SIGKILL; busybox's, in Alpine images, passes on
    // psql's exit, so a failure at the limit counts too: the server's statement_timeout and
    // kit's own stop there.
    let stopped = matches!(target, Target::Container(_)) && matches!(exit, Some(124 | 137));
    let timed_out =
        status.is_none() || stopped || (exit != Some(0) && seconds >= args.timeout as f64);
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
    // The end check's error quotes the marker, which the SQL cannot know.
    let left = outcome.shown.last().is_some_and(|line| line.contains(&marker));
    match (status, exit) {
        _ if left => bail!(
            "{label}: the SQL left kit's read-only transaction, so what it ran after that ran \
             outside it"
        ),
        _ if timed_out => bail!("{label}: psql stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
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

/// `docker exec -i -e PGCLIENTENCODING=UTF8 NAME timeout -s INT -k 5 SECONDS` and `psql`.
fn container_words(name: &str, seconds: &str, psql: Vec<String>) -> Vec<String> {
    let docker = ["docker", "exec", "-i", "-e", "PGCLIENTENCODING=UTF8", name];
    let words = docker.into_iter().chain(TIMEOUT).chain([seconds]).map(str::to_owned);
    words.chain(psql).collect()
}

/// A word for this run that the SQL cannot guess: the name of the setting the end check reads.
fn marker() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos());
    format!("kit_guard_{:x}_{nanos:x}", std::process::id())
}

/// Exits 3 unless psql, run as the query will run it (in a container under `timeout`), prints
/// a version of 9.6 or newer. A container that docker cannot run in exits 1 with docker's
/// message.
fn check_psql(target: &Target, file: &Path) -> Result<()> {
    let version = ["psql".to_owned(), "--version".to_owned()];
    let (words, what) = match target {
        Target::Local => (version.to_vec(), "psql".to_owned()),
        Target::Container(name) => {
            (container_words(name, "30", version.to_vec()), format!("psql in container {name}"))
        }
    };
    let (code, text) = probe(file, &words[1..])?;
    let first = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
    match (code, target) {
        (Some(0), _) => {}
        // docker exec's codes for a program it cannot start, and timeout's.
        (Some(126 | 127), Target::Container(name)) => {
            return Err(missing(format!("{name}: no psql or timeout in the container: {first}")));
        }
        (Some(code), Target::Container(name)) => {
            bail!("{name}: docker exec exited with {code}: {first}")
        }
        (code, _) => bail!("{what} --version failed ({code:?}): {first}"),
    }
    let number =
        first.split_whitespace().find(|word| word.starts_with(|c: char| c.is_ascii_digit()));
    let parts: Vec<u32> = number
        .unwrap_or("")
        .split('.')
        .map(|part| part.chars().take_while(char::is_ascii_digit).collect::<String>())
        .map_while(|digits| digits.parse().ok())
        .collect();
    let (major, minor) = match parts[..] {
        [major, minor, ..] => (major, minor),
        [major] => (major, 0),
        [] => return Err(missing(format!("{what}: no version in {first:?}"))),
    };
    // From 10 on the first number is the major version: 18beta1 and 19devel count.
    if major >= 10 || (major, minor) >= OLDEST_PSQL {
        return Ok(());
    }
    let (oldest, oldest_minor) = OLDEST_PSQL;
    Err(missing(format!(
        "{what} is {major}.{minor}; kit needs psql {oldest}.{oldest_minor} or newer"
    )))
}

/// Runs `file` with `args` for at most 40 seconds and returns its exit code, None after a
/// timeout or a signal, and its stdout and stderr.
fn probe(file: &Path, args: &[String]) -> Result<(Option<i32>, String)> {
    let mut command = Process::new(file);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = process::own_group(&mut command)
        .spawn()
        .with_context(|| format!("starting {}", file.display()))?;
    let pid = child.id() as libc::pid_t;
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut text = String::new();
        if let Some(out) = &mut out {
            let _ = out.read_to_string(&mut text);
        }
        if let Some(err) = &mut err {
            let _ = err.read_to_string(&mut text);
        }
        let _ = send.send(text);
    });
    let text = receive.recv_timeout(Duration::from_secs(40));
    // The group goes before the leader is reaped, so its id cannot name another group.
    process::signal_group(pid, libc::SIGKILL);
    let status = child.wait().context("waiting for the version check")?;
    let text = text.unwrap_or_else(|_| "no answer in 40 s".into());
    Ok((status.code(), text))
}

/// psql's words: no psqlrc, no password prompt, tab-separated rows without a footer. The
/// connection's options make every transaction read-only by default, bound each statement, keep
/// `\` in plain strings literal and read UTF-8, so the server and psql read the SQL as `guard`
/// does. After `BEGIN READ ONLY` kit sets `kit.MARKER` in the transaction; the SQL follows from
/// stdin, and an error in it leaves the transaction aborted. Then the end check, its output
/// thrown away, fails on an aborted transaction, and quotes the marker when the setting is gone:
/// the SQL left kit's transaction. The `ROLLBACK` comes last.
fn psql(database: Option<&str>, user: Option<&str>, timeout: u64, marker: &str) -> Vec<String> {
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
        "client_encoding='UTF8' options='-c default_transaction_read_only=on \
         -c statement_timeout={timeout}s -c standard_conforming_strings=on \
         -c client_encoding=UTF8'"
    ));
    let set = format!("SET LOCAL kit.{marker} = 'on'");
    // Not constant, so the planner leaves the cast to run time, where it fails only when the
    // setting is not 'on' and then quotes the marker.
    let check = format!(
        "SELECT CASE WHEN pg_catalog.current_setting('kit.{marker}', true) = 'on' THEN 1 \
         ELSE pg_catalog.concat('{marker}', pg_catalog.current_setting('kit.{marker}', true))\
         ::pg_catalog.int4 END"
    );
    let words = ["psql", "-X", "-q", "-w", "-A", "-F", "\t", "-P", "footer=off"];
    let words = words.into_iter().chain(["-v", "ON_ERROR_STOP=1", &conninfo]);
    let words = words.chain(["-c", "BEGIN READ ONLY", "-c", &set]);
    let words =
        words.chain(["-c", "\\set ON_ERROR_STOP 0", "-f", "-", "-c", "\\set ON_ERROR_STOP 1"]);
    let words = words.chain(["-c", "\\o /dev/null", "-c", &check, "-c", "ROLLBACK"]);
    words.map(str::to_owned).collect()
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

/// Words refused anywhere in the SQL, strings and comments too, so no disagreement between
/// kit's lexer and the server's hides them: those that leave or unlock the transaction, change
/// how the server or psql read the SQL, switch the role or lift the timeouts, `EXECUTE` and the
/// functions that run SQL text, and those that act outside the transaction, which a read-only
/// one still runs (PostgreSQL 18 runs them in one).
const NAMES: &[&str] = &[
    "abort",
    "backslash_quote",
    "client_encoding",
    "commit",
    "connectby",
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
    "prepare",
    "query_to_xml",
    "query_to_xml_and_xmlschema",
    "query_to_xmlschema",
    "release",
    "role",
    "rollback",
    "savepoint",
    "session_authorization",
    "set_config",
    "standard_conforming_strings",
    "statement_timeout",
    "transaction_read_only",
    "transaction_timeout",
    "ts_rewrite",
    "ts_stat",
];

/// The starts of more such words: dblink's and pg_background's functions, which run SQL text
/// in other sessions, and tablefunc's crosstab ones, which run it in this one.
const PREFIXES: &[&str] = &["crosstab", "dblink", "pg_background"];

/// Pairs of words refused anywhere with only whitespace or comments between them.
const PAIRS: &[(&str, &str)] = &[
    ("end", "transaction"),
    ("end", "work"),
    ("read", "write"),
    ("session", "authorization"),
    ("session", "characteristics"),
    ("set", "names"),
];

/// What the lexer sees of SQL: words and quoted identifiers in lower case, the `;` that ends a
/// statement, parentheses, and any other character outside strings and comments.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    End,
    Open,
    Close,
    Other,
}

/// What the lexer found: the tokens, and where the `E'...'` strings are, the only place a `\`
/// may stand.
struct Lexed {
    tokens: Vec<Token>,
    escapes: Vec<(usize, usize)>,
}

/// Why kit refuses the SQL, if it does.
fn guard(sql: &str) -> Result<(), String> {
    if sql.contains('\0') {
        return Err("the SQL has a NUL byte".into());
    }
    let lexed = tokens(sql)?;
    raw(sql, &lexed.escapes)?;
    for statement in lexed.tokens.split(|token| *token == Token::End) {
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
    }
    Ok(())
}

/// Refuses, in the SQL as written, strings and comments included: the words of `NAMES` and
/// `PREFIXES`, the pairs of `PAIRS`, an `END` where a statement starts (one in `CASE ... END`
/// follows a value), `u&`, and a `\` outside the `E'...'` strings at `escapes`.
fn raw(sql: &str, escapes: &[(usize, usize)]) -> Result<(), String> {
    let text = sql.to_ascii_lowercase();
    let s = text.as_bytes();
    if text.contains("u&") {
        return Err("U& strings and identifiers hide their text from kit".into());
    }
    let escaped = |at: usize| escapes.iter().any(|&(from, to)| from <= at && at < to);
    if let Some(at) = s.iter().enumerate().position(|(at, &b)| b == b'\\' && !escaped(at)) {
        return Err(format!(
            "a \\ outside an E'...' string (byte {at}) could be a psql command or change how a \
             string ends"
        ));
    }
    let word_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80;
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    while at < s.len() {
        if word_byte(s[at]) {
            let len = s[at..].iter().position(|&b| !word_byte(b)).unwrap_or(s.len() - at);
            words.push((at, at + len));
            at += len;
        } else {
            at += 1;
        }
    }
    let refuse = |word: &str, why: &str| {
        Err(format!("{word} {why}; kit refuses it anywhere in the SQL, strings and comments too"))
    };
    for (index, &(from, to)) in words.iter().enumerate() {
        let word = &text[from..to];
        if NAMES.contains(&word) || PREFIXES.iter().any(|start| word.starts_with(start)) {
            return refuse(word, "could leave, unlock or reach outside the read-only transaction");
        }
        if let Some(&(next_from, next_to)) = words.get(index + 1) {
            let next = &text[next_from..next_to];
            if PAIRS.contains(&(word, next)) && blank(&text[to..next_from]) {
                return refuse(&format!("{word} {next}"), "could leave or unlock the transaction");
            }
        }
        if word == "end" && !after_value(&text[..from]) {
            return refuse("END", "where a statement starts would commit the transaction");
        }
    }
    Ok(())
}

/// Whether only whitespace and comments stand in `gap`.
fn blank(gap: &str) -> bool {
    let mut rest = gap.trim_start();
    while !rest.is_empty() {
        rest = if let Some(after) = rest.strip_prefix("--") {
            after.find(['\n', '\r']).map_or("", |at| &after[at..])
        } else if let Some(after) = rest.strip_prefix("/*") {
            after.find("*/").map_or("", |at| &after[at + 2..])
        } else {
            return false;
        };
        rest = rest.trim_start();
    }
    true
}

/// Whether `before`, the SQL before an `END`, ends in a value, as in `CASE ... THEN 1 END`, once
/// whitespace and `--` comments are dropped: a word, `)`, `]`, a quote or `$`. A statement's
/// `END` follows a `;`, a comment's `*/` or nothing.
fn after_value(before: &str) -> bool {
    let mut lines: Vec<&str> = before.split(['\n', '\r']).collect();
    while let Some(line) = lines.pop() {
        let line = line.find("--").map_or(line, |at| &line[..at]).trim_end();
        if let Some(last) = line.bytes().last() {
            return last.is_ascii_alphanumeric() || b"_$)]'\"".contains(&last) || last >= 0x80;
        }
    }
    false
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
/// to the end, where the server fails to parse it and runs none of the SQL. Refused: a `\`
/// outside a string, which psql reads as one of its commands, a psql variable such as `:NAME`,
/// which psql replaces with its value (lower-case names in `[...]` pass: psql's are upper case),
/// and a `U&"..."` identifier, whose escapes could spell any word.
fn tokens(sql: &str) -> Result<Lexed, String> {
    let s = sql.as_bytes();
    let word_byte = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let mut lexed = Lexed { tokens: Vec::new(), escapes: Vec::new() };
    let (mut at, mut brackets) = (0, 0i32);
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
            lexed.tokens.push(Token::Word(String::from_utf8_lossy(inner).to_lowercase()));
            at += len;
        } else if rest[0] == b'$' {
            // A dollar quote, else a parameter such as $1.
            at += dollar(rest).unwrap_or(1);
        } else if rest[0] == b'\\' {
            return Err("\\ outside a string is a psql command".into());
        } else if rest.starts_with(b"::") {
            // A cast, which psql leaves alone.
            lexed.tokens.push(Token::Other);
            at += 2;
        } else if rest[0] == b':' && variable(&rest[1..], brackets > 0) {
            return Err("psql would put a variable's value in for a :NAME".into());
        } else if rest[0].is_ascii_whitespace() || rest[0] == b'\x0b' {
            at += 1;
        } else if word_byte(rest[0]) {
            // Identifiers may hold `$` after their first character.
            let len = rest.iter().position(|&b| !word_byte(b) && b != b'$').unwrap_or(rest.len());
            let word = String::from_utf8_lossy(&rest[..len]).to_ascii_lowercase();
            at += len;
            match s.get(at) {
                Some(b'\'') if word == "e" => {
                    let end = string(s, at, true);
                    lexed.escapes.push((at, end));
                    at = end;
                }
                Some(b'&') if word == "u" && s.get(at + 1) == Some(&b'"') => {
                    return Err("a U&\"...\" identifier hides its name from kit".into());
                }
                _ => lexed.tokens.push(Token::Word(word)),
            }
        } else {
            match rest[0] {
                b'[' => brackets += 1,
                b']' => brackets -= 1,
                _ => {}
            }
            lexed.tokens.push(match rest[0] {
                b';' => Token::End,
                b'(' => Token::Open,
                b')' => Token::Close,
                _ => Token::Other,
            });
            at += 1;
        }
    }
    Ok(lexed)
}

/// Whether psql reads what follows a `:` as a variable to put in: a quote, or a name; in
/// `[...]`, where `a[1:n]` takes a slice, only a name with an upper-case letter, as all of
/// psql's own have.
fn variable(rest: &[u8], in_brackets: bool) -> bool {
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    match rest.first() {
        Some(b'\'' | b'"') => true,
        Some(&b) if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 => {
            !in_brackets || rest.iter().take_while(|&&b| name_byte(b)).any(u8::is_ascii_uppercase)
        }
        _ => false,
    }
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

    /// One case for each rule: the SQL it refuses, and reads that pass.
    #[test]
    fn guard_refuses_writes_and_passes_reads() {
        let refused = [
            // Statements the lexer finds.
            "select 1;\n/* x */ BEGIN",
            "PREPARE TRANSACTION 'x'",
            "LOCK TABLE t",
            "DO $$BEGIN PERFORM 1; END$$",
            "CALL p()",
            "COPY (SELECT 1) TO PROGRAM 'rm x'",
            "COPY t TO '/tmp/x'",
            "SELECT 1;\n\\! rm x",
            "SELECT :DBNAME",
            "SELECT a[1:ROW_COUNT] FROM t",
            "SELECT U&\"d\\0065fault_transaction_read_only\"",
            // Words refused anywhere, strings included.
            "SELECT 1; COMMIT; DELETE FROM t",
            "SET standard_conforming_strings = off; SELECT 'a\\'; LOCK t; --'",
            "SET client_encoding = 'SJIS'",
            "SELECT pg_catalog.set_config('x', 'y', false)",
            "SET \"Default_Transaction_Read_Only\" = off",
            "SET LOCAL statement_timeout = 0",
            "SET ROLE admin",
            "SELECT pg_stat_statements_reset()",
            "SELECT pg_drop_replication_slot('s')",
            "SELECT ts_rewrite('a'::tsquery, 'SELECT 1')",
            "SELECT * FROM crosstab('SELECT dblink_exec(1)')",
            "SELECT pg_background_launch('x')",
            "EXECUTE p",
            "SELECT 'x' AS role",
            // Pairs, END where a statement starts, u&, and a \ outside E'...'.
            "SET TRANSACTION READ /* */ WRITE",
            "SET SESSION AUTHORIZATION admin",
            "SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            "SET NAMES 'SJIS'",
            "SELECT 1; -- note\nEND",
            "END WORK",
            "SELECT U&'\\0041'",
            "SELECT '\\d'",
            "SELECT E'a'\n'\\''; LOCK t; --'",
        ];
        for sql in refused {
            assert!(guard(sql).is_err(), "passed: {sql}");
        }
        let passed = [
            "SELECT 'BEGIN; LOCK' -- ; LOCK\n, \"end\" FROM t",
            "SELECT /* /* */ ; LOCK */ 1",
            "SELECT $$; LOCK$$, $a$ ; LOCK $a$, $1",
            "SELECT E'\\'; LOCK t; --'",
            "SELECT E'a'\n'\\'; LOCK t; --'",
            "SELECT CASE WHEN read THEN 'x' END;\nSELECT CASE\n  WHEN a THEN b\nEND AS c FROM t",
            "EXPLAIN ANALYZE SELECT 1",
            "COPY (SELECT 1) TO STDOUT WITH (FORMAT csv)",
            "SELECT characteristics, id::text, a[1:n] FROM pg_replication_slots, pg_file_settings",
            "SELECT pg_get_wal_replay_pause_state(), pg_logical_slot_peek_changes('s', NULL, NULL)",
            "SELECT * FROM pg_replication_origin_status; SHOW search_path",
        ];
        for sql in passed {
            assert_eq!(guard(sql), Ok(()), "{sql}");
        }
    }
}
