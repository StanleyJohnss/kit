//! `kit db query`: runs SQL with psql, locally, in a docker container or on a host over ssh,
//! saves its whole output to a log and prints its first and last lines, as `kit run` does. The
//! connection takes the role `pg_read_all_data` at startup, which may read every table and write
//! none, so the role's privileges are the boundary; a superuser that cannot take it is refused.
//! Each statement goes to the server in a `-c` of its own, which psql sends without reading it,
//! between `BEGIN READ ONLY` and `ROLLBACK`, and after each one a check stops psql unless the
//! transaction, the role and the settings that decide how the server reads SQL are still kit's.
//! Before psql starts, kit refuses SQL that could change the role back or how the server reads
//! it, anywhere in the text, and a lexer refuses statements that would leave the transaction or
//! act outside it: a filter for mistakes. On a host, sh reads psql's words from ssh's stdin,
//! each quoted once.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::doctor::install_hint;
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, End, Stop};
use crate::project::{stamp, words};
use crate::run::Program;
use crate::shell::quote;
use crate::{ssh, tools};

pub mod scratch;
mod sqlite;

/// The pidfiles of queries: `db-<kit pid>-<pid>`.
const PREFIX: &str = "db-";

/// The pidfiles of the ssh of queries on a host: `db-ssh-<kit pid>-<pid>`, which the sweep of
/// `PREFIX` passes over, since `ssh` is no pid.
const HOST_PREFIX: &str = "db-ssh-";

/// The oldest psql kit runs: older ones take a single `-c`.
const OLDEST_PSQL: (u32, u32) = (9, 6);

/// The longest statement kit passes: Linux holds one argument to 128 KiB, its NUL included.
const LONGEST_STATEMENT: usize = 128 * 1024 - 1;

/// The role the session takes before the SQL: SELECT on every table, view and sequence and
/// USAGE on every schema, and no other privilege (PostgreSQL 14 and newer).
const READER: &str = "pg_read_all_data";

/// Seconds after `--timeout` at which kit stops docker or ssh itself, when the `timeout`s in the
/// container or on the host, which send SIGKILL 2 s after the limit, did not end psql.
const REMOTE_GRACE: u64 = 4;

/// Bytes kept free of the system's limit on a program's arguments and environment.
const ARGS_MARGIN: usize = 16 * 1024;

/// POSIX sh that prints, after `kit-limits` on a line of their own, a host's limit for a
/// program's arguments and environment, 128 KiB when getconf cannot tell, and the bytes and the
/// entries of the environment sh passes on.
const SIZES: &str = "printf 'kit-limits %s %s %s\\n' \"$(getconf ARG_MAX 2>/dev/null || echo \
                     131072)\" \"$(env | wc -c)\" \"$(env | wc -l)\"\n";

#[derive(clap::Subcommand)]
pub enum Command {
    /// Run read-only SQL with psql, locally, in a docker container or on a host over ssh, or
    /// read a SQLite file, and save its output.
    Query(QueryArgs),
    /// Throwaway PostgreSQL bases in docker for this worktree: start, sql, ls and stop.
    #[command(subcommand)]
    Scratch(scratch::Command),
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
    #[arg(long, value_name = "NAME", conflicts_with = "host")]
    container: Option<String>,
    /// Read the scratch base NAME of this worktree (`kit db scratch start`), in place of [db].
    #[arg(long, value_name = "NAME", conflicts_with_all = ["container", "host", "os_user"])]
    scratch: Option<String>,
    /// Run psql, or read the --sqlite file, on this host over ssh: an alias from
    /// ~/.ssh/config, or USER@HOST [default: `host` in [db]].
    #[arg(long, value_name = "HOST")]
    host: Option<String>,
    /// On the host, run psql or the SQLite reader as this system user with `sudo -n -u`, as
    /// for peer authentication or a file only it may read [default: `os_user` in [db]].
    #[arg(long, value_name = "USER")]
    os_user: Option<String>,
    /// Read this SQLite database file, read-only, in place of PostgreSQL; on a host an absolute
    /// path [default: `sqlite` in [db]].
    #[arg(long, value_name = "PATH", conflicts_with_all = ["container", "database", "user", "scratch"])]
    sqlite: Option<String>,
    /// The database [default: `database` in [db], else psql's].
    #[arg(long, value_name = "NAME")]
    database: Option<String>,
    /// The database role [default: `user` in [db], else psql's].
    #[arg(long, value_name = "ROLE")]
    user: Option<String>,
    /// Save the output to this file [default: db/HOST-TIME.log, db/CONTAINER-TIME.log,
    /// db/local-TIME.log, or db/[HOST-]FILE-TIME.log for --sqlite, in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds the whole run may take, and each statement.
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
    pub host: Option<String>,
    pub os_user: Option<String>,
    pub database: Option<String>,
    pub user: Option<String>,
    /// The image of `kit db scratch start`.
    pub scratch_image: Option<String>,
    /// The SQLite file `kit db query` reads in place of PostgreSQL, on `host` when that is set.
    pub sqlite: Option<String>,
}

/// Where psql runs: on a host, as `os_user` when there is one.
enum Target {
    Local,
    Container(String),
    Host { host: String, os_user: Option<String> },
}

/// When the run ends: `end`, `--timeout` after the start, where `timeout` in a container or on
/// a host stops psql, and `stop`, where kit stops what it started itself.
struct Limit {
    seconds: u64,
    end: Instant,
    stop: Instant,
}

#[derive(Serialize)]
struct Outcome {
    database: Option<String>,
    user: Option<String>,
    container: Option<String>,
    host: Option<String>,
    os_user: Option<String>,
    /// The role the SQL ran as, `pg_read_all_data`, or null for the connecting role's own.
    role: Option<&'static str>,
    #[serde(flatten)]
    ran: Ran,
}

/// A psql that kit runs and watches, its output going to a log: `kit db query`'s and `kit db
/// scratch sql`'s.
struct Psql<'a> {
    /// psql, docker or ssh, and its words, the first its name.
    file: &'a Path,
    all: &'a [String],
    input: Stdio,
    /// The log, else `db/STEM.log` in kit's output directory.
    out: Option<&'a Path>,
    stem: String,
    prefix: &'static str,
    stop: Stop,
    /// When kit stops what it started.
    until: Instant,
    /// When `--timeout` ends: a failure from then on counts as a timeout.
    end: Instant,
    /// Whether psql runs under GNU `timeout`, whose exit 124 is a timeout: in a container or on
    /// a host.
    remote: bool,
    lines: u64,
}

/// What a `Psql` left.
#[derive(Serialize)]
struct Ran {
    #[serde(skip)]
    status: Option<ExitStatus>,
    /// psql's exit code, or docker's or ssh's.
    exit: Option<i32>,
    timed_out: bool,
    seconds: f64,
    output: PathBuf,
    lines: u64,
    bytes: u64,
    /// The lines printed: the first and last ones, with a line for those cut between them.
    shown: Vec<String>,
}

impl Psql<'_> {
    /// Runs psql with `signals` caught since before the first program kit started for it, so
    /// Ctrl-C stops each one, and until then no empty log is left.
    fn run(self, ctx: &Ctx, signals: process::Signals) -> Result<Ran> {
        let cwd = std::env::current_dir().context("reading the current directory")?;
        let (path, log, unstarted) = open_out(ctx.project.as_ref(), self.out, "db", &self.stem)?;
        process::stop_orphans(PREFIX)?;
        // A killed kit's ssh is stopped by its pid alone, as `kit ssh read` stops its own: on
        // Linux it died with kit, and its ProxyCommand with it.
        process::stop_orphan_leaders(HOST_PREFIX)?;
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let mut command = Process::new(self.file);
        command.args(&self.all[1..]).stdin(self.input).stdout(log.try_clone()?).stderr(log);
        let (file, words, prefix) = (self.file, self.all, self.prefix);
        let runner = Program { file, words, cwd: &cwd, log: &path, prefix };
        let mut child = runner.start(&mut command)?;
        unstarted.keep();
        let ran = Instant::now();
        let (finished, forgotten) = runner.watch(&mut child, self.until, self.stop)?;
        let (status, seconds) = settle(&path, signals, finished)?;
        forgotten?;
        let capped = read_capped(&path, self.lines, None, false)?;
        let exit = status.and_then(|status| status.code());
        // GNU timeout exits 124, or 137 after its SIGKILL at the limit; busybox's, in Alpine
        // images, passes on psql's exit. A failure at the limit counts: `timeout`, the server's
        // statement_timeout and kit's own stop all come there.
        let at_limit = ran + Duration::from_secs_f64(seconds) >= self.end;
        let gnu = self.remote && exit == Some(124);
        let timed_out = status.is_none() || gnu || (exit != Some(0) && at_limit);
        Ok(Ran {
            status,
            exit,
            timed_out,
            seconds,
            bytes: fs::metadata(&path).map_or(0, |meta| meta.len()),
            output: path,
            lines: capped.lines,
            shown: capped.shown(),
        })
    }
}

impl Ran {
    /// Prints the lines shown, then `WHAT exit 0 after 0.1s: 25 lines, 832 B in PATH`.
    fn print(&self, what: &str, timeout: u64) {
        for line in &self.shown {
            println!("{line}");
        }
        let ended = match self.timed_out {
            true => format!("stopped after {timeout}s"),
            false => ended(self.status, self.seconds, timeout),
        };
        println!(
            "{what} {ended}: {} lines, {} in {}",
            self.lines,
            size(self.bytes),
            self.output.display()
        );
    }
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Query(args) => query(ctx, args),
        Command::Scratch(command) => scratch::run(ctx, command),
    }
}

fn query(ctx: &Ctx, mut args: QueryArgs) -> Result<()> {
    // One --timeout for the wait for a scratch base's server and the run.
    let end = deadline(Duration::from_secs(args.timeout))?;
    let sql = match (args.sql.take(), &args.file) {
        (Some(sql), _) => sql,
        (None, Some(file)) => fs::read_to_string(file)
            .map_err(|error| usage(format!("{}: {error}", file.display())))?,
        (None, None) => unreachable!("clap requires --sql or --file"),
    };
    if let Some(database) = sqlite::wanted(ctx, &args)? {
        return sqlite::query(ctx, database, &sql, &args, end);
    }
    let statements =
        guard(&sql).map_err(|problem| usage(format!("kit runs only reads: {problem}")))?;
    if statements.is_empty() {
        return Err(usage("the SQL is empty"));
    }
    if let Some(long) = statements.iter().find(|statement| statement.len() > LONGEST_STATEMENT) {
        return Err(usage(format!(
            "a statement has {} bytes; psql takes each as one argument, of {LONGEST_STATEMENT} \
             bytes at most",
            long.len()
        )));
    }
    // A scratch base is a container with its own role and database, and [db] names another.
    if let Some(name) = &args.scratch {
        let (_, base) = scratch::find(ctx, name, end)?;
        args.container = Some(base.container);
        args.database = args.database.or(Some(base.database));
        args.user = args.user.or(Some(base.user));
    }
    let config = ctx.project.as_ref().map(|project| &project.config.db);
    let config = config.filter(|_| args.scratch.is_none());
    if let Some(db) = config {
        if db.container.is_some() && db.host.is_some() {
            return Err(usage("kit.toml: [db] has both host and container: keep one"));
        }
        if db.os_user.is_some() && db.host.is_none() {
            return Err(usage("kit.toml: [db] os_user needs host in [db]"));
        }
    }
    // A flag that names where psql runs replaces both keys that do, and os_user with them.
    let flagged = args.container.is_some() || args.host.is_some();
    let container = config.and_then(|db| db.container.as_ref()).filter(|_| !flagged);
    let container = setting(args.container, container, "container")?;
    let (host, os_user) = host_and_os_user(args.host, args.os_user, config, flagged)?;
    let database = setting(args.database, config.and_then(|db| db.database.as_ref()), "database")?;
    let user = setting(args.user, config.and_then(|db| db.user.as_ref()), "user")?;
    if container.is_none() && host.is_none() && database.is_none() && user.is_none() {
        return Err(usage(
            "no database: give --database, --user, --container or --host, or a [db] section in \
             kit.toml",
        ));
    }
    let target = match (container.clone(), host.clone()) {
        (Some(name), _) => Target::Container(name),
        (None, Some(host)) => Target::Host { host, os_user: os_user.clone() },
        (None, None) => Target::Local,
    };
    let label = database.clone().or_else(|| host.clone()).or_else(|| container.clone());
    let label = label.unwrap_or("psql".into());
    // In a container or on a host `timeout` stops psql, which cancels its query on SIGINT; kit
    // stops docker or ssh only when that fails.
    let grace = match target {
        Target::Local => 0,
        Target::Container(_) | Target::Host { .. } => REMOTE_GRACE,
    };
    let limit = Limit { seconds: args.timeout, end, stop: end + Duration::from_secs(grace) };
    let program = match target {
        Target::Local => "psql",
        Target::Container(_) => "docker",
        Target::Host { .. } => "ssh",
    };
    let file = tools::on_path(program)
        .ok_or_else(|| missing(format!("{program} is not on PATH: {}", install_hint(program))))?;
    // Caught from before the first psql, so Ctrl-C stops each one kit starts, and from before
    // open_out, so one until psql starts leaves no empty --out.
    let signals = process::Signals::catch();
    let asking = conninfo(database.as_deref(), user.as_deref(), &limit, None);
    let (role, room, took) = match target {
        Target::Host { ref host, ref os_user } => {
            let checks = host_checks(&file, host, os_user.as_deref(), &asking, &label, &limit)?;
            (checks.role, Some(checks.room), checks.took)
        }
        Target::Local | Target::Container(_) => {
            check_psql(&target, &file, &limit)?;
            (reader(&target, &file, &asking, &label, &limit)?, None, Duration::ZERO)
        }
    };
    if role.is_none() {
        eprintln!(
            "kit: warning: {label}: the role cannot take {READER}, so the SQL runs with its own \
             privileges"
        );
    }
    let conninfo = conninfo(database.as_deref(), user.as_deref(), &limit, role);
    let marker = marker();
    let psql = psql(&conninfo, role, &marker, limit.seconds, &statements);
    // The longest `timeout` seconds stand in for the real ones, set below.
    let system = host.as_deref().unwrap_or("the system");
    check_size(&wrapped(&target, limit.seconds, psql.clone()), room, system)?;
    let stem = match &target {
        Target::Local => "local".to_owned(),
        Target::Container(name) => stem(name, "container"),
        Target::Host { host, .. } => stem(host, "host"),
    };
    let stem = format!("{stem}-{}", stamp(false));
    let (all, input) = started(&target, wrapped(&target, seconds_left(limit.end), psql))?;
    // On kit's timeout or a signal SIGINT first, on which local psql cancels its query, then
    // SIGTERM, since psql lets a SIGINT pass between its `-c`s. ssh's whole group gets SIGKILL,
    // a ProxyCommand with it, as `kit ssh read` kills it, after the `timeout`s on the host had
    // their time, counted from the login, which takes about as long as the first one did.
    let (prefix, stop, until) = match target {
        Target::Host { .. } => {
            (HOST_PREFIX, Stop::Kill, limit.stop.checked_add(took).unwrap_or(limit.stop))
        }
        Target::Local | Target::Container(_) => (PREFIX, Stop::Prompt, limit.stop),
    };
    let remote = !matches!(target, Target::Local);
    let (out, lines) = (args.out.as_deref(), args.lines);
    let psql = Psql {
        file: &file,
        all: &all,
        input,
        out,
        stem,
        prefix,
        stop,
        until,
        end: limit.end,
        remote,
        lines,
    };
    let ran = psql.run(ctx, signals)?;
    let (status, exit, timed_out) = (ran.status, ran.exit, ran.timed_out);
    let outcome = Outcome { database, user, container, host, os_user, role, ran };
    if ctx.json {
        print_json(&outcome)?;
    } else {
        let role = role.map(|role| format!(" as {role}")).unwrap_or_default();
        outcome.ran.print(&format!("{label} read{role}"), args.timeout);
    }
    // A failed check quotes the marker, which the SQL cannot know beforehand, and its tag.
    let failed = |tag: &str| -> Result<bool> {
        let quoted = format!("{marker}{tag}");
        Ok(exit != Some(0) && mentions(&outcome.ran.output, quoted.as_bytes())?)
    };
    match (status, exit) {
        _ if failed(CONNECTED)? => bail!(
            "{label}: the connection did not get the role and settings kit puts in its startup \
             options, so no statement ran; a pooler such as PgBouncer may drop them: connect to \
             PostgreSQL itself"
        ),
        _ if failed("")? => bail!(
            "{label}: a statement left kit's read-only transaction, or changed the role or how \
             the server reads SQL, so psql stopped after it"
        ),
        _ if timed_out => bail!("{label}: psql stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
        (_, Some(code)) => match &target {
            Target::Host { host, .. } => {
                let last = outcome.ran.shown.last().map_or("", |line| line.trim());
                match code {
                    255 => bail!("{label}: ssh exited with 255: no connection or login to {host}"),
                    _ => match not_found(code, last, host, &PSQL_NAMES) {
                        Some(error) => Err(error),
                        None => bail!("{label}: psql on {host} exited with {code}"),
                    },
                }
            }
            _ => bail!("{label}: {} exited with {code}", all[0]),
        },
        (Some(status), None) => bail!("{label}: {} {}", all[0], signalled(status)),
        (None, None) => unreachable!("a run without a status timed out"),
    }
}

/// Whether the file at `path` holds `needle`, read in pieces.
fn mentions(path: &Path, needle: &[u8]) -> Result<bool> {
    let mut file = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let (mut held, mut piece) = (Vec::new(), vec![0; 1 << 16]);
    loop {
        let read = file.read(&mut piece).with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            return Ok(false);
        }
        held.extend_from_slice(&piece[..read]);
        if held.windows(needle.len()).any(|window| window == needle) {
            return Ok(true);
        }
        // A needle split between two pieces starts in the last bytes kept.
        held.drain(..held.len().saturating_sub(needle.len() - 1));
    }
}

/// The value of `--NAME`, else of `NAME` in `[db]`: not empty, without a NUL byte, for a
/// container or a system user not starting with `-`, where docker or sudo would read an
/// option, and for a host one ssh takes as one.
fn setting(flag: Option<String>, key: Option<&String>, name: &str) -> Result<Option<String>> {
    let (value, source) = match (flag, key) {
        (Some(value), _) => (value, format!("--{}", name.replace('_', "-"))),
        (None, Some(value)) => (value.clone(), format!("kit.toml: [db] {name}")),
        (None, None) => return Ok(None),
    };
    if value.is_empty() || value.contains('\0') {
        return Err(usage(format!("{source}: empty or with a NUL byte")));
    }
    if matches!(name, "container" | "os_user") && value.starts_with('-') {
        return Err(usage(format!("{source}: the name cannot start with -")));
    }
    if name == "host" && !ssh::host_name(&value) {
        return Err(usage(format!("{source}: {value:?} is not a host")));
    }
    Ok(Some(value))
}

/// The host and system user a read runs on and as: `--host` and `--os-user`, else `host` and
/// `os_user` of `config`, the `[db]` the read uses, unless `flagged`, a flag that names where it
/// runs, replaces both keys. `--os-user` without a host exits 2.
fn host_and_os_user(
    host: Option<String>,
    os_user: Option<String>,
    config: Option<&DbConfig>,
    flagged: bool,
) -> Result<(Option<String>, Option<String>)> {
    let keys = config.filter(|_| !flagged);
    let host = setting(host, keys.and_then(|db| db.host.as_ref()), "host")?;
    let os_user = setting(os_user, keys.and_then(|db| db.os_user.as_ref()), "os_user")?;
    if os_user.is_some() && host.is_none() {
        return Err(usage("--os-user needs a host: give --host, or host in [db]"));
    }
    Ok((host, os_user))
}

/// The words that run `psql` in `target` with `seconds` of `--timeout` left: psql's own on this
/// machine; in a container `docker exec NAME`, then `timeout -s INT -k 1 SECONDS+1 timeout -s
/// INT -k 2 SECONDS`; on a host `sudo -n -u OS_USER --` for an `os_user`, then the two
/// `timeout`s, which so run as the user psql runs as and may signal it. The `timeout`s send
/// SIGINT at SECONDS, on which psql cancels its query, a second one a second later, since psql
/// lets a SIGINT that comes between two `-c`s pass and cancels the next statement on the second,
/// and SIGKILL at SECONDS+2. The outer `timeout` sends its SIGINT on to the inner one, which has
/// begun its SIGKILL countdown by then and passes it to psql.
fn wrapped(target: &Target, seconds: u64, psql: Vec<String>) -> Vec<String> {
    let (inner, outer) = (seconds.to_string(), (seconds + 1).to_string());
    let timeouts = ["timeout", "-s", "INT", "-k", "1", &outer];
    let timeouts = timeouts.into_iter().chain(["timeout", "-s", "INT", "-k", "2", &inner]);
    let words: Vec<&str> = match target {
        Target::Local => return psql,
        Target::Container(name) => ["docker", "exec", name].into_iter().chain(timeouts).collect(),
        Target::Host { os_user, .. } => return host_words(os_user.as_deref(), seconds, psql),
    };
    words.into_iter().map(str::to_owned).chain(psql).collect()
}

/// `wrapped` on a host: `sudo -n -u OS_USER --` for an `os_user`, then the two `timeout`s.
fn host_words(os_user: Option<&str>, seconds: u64, psql: Vec<String>) -> Vec<String> {
    let (inner, outer) = (seconds.to_string(), (seconds + 1).to_string());
    let sudo = os_user.map(|user| ["sudo", "-n", "-u", user, "--"]);
    let timeouts = ["timeout", "-s", "INT", "-k", "1", &outer];
    let timeouts = timeouts.into_iter().chain(["timeout", "-s", "INT", "-k", "2", &inner]);
    let words = sudo.into_iter().flatten().chain(timeouts);
    words.map(str::to_owned).chain(psql).collect()
}

/// What `kit db query` needs on a host for psql, as `not_found` names them.
const PSQL_NAMES: [&str; 3] = ["psql", "timeout", "sudo"];

/// The start of every script kit runs on a host: `/`, which every user may enter, so psql run
/// as another user does not warn on stderr that it cannot enter the login's home.
const CD: &str = "cd / || exit 1\n";

/// What kit starts to run `words`, which `wrapped` gave, and its stdin: the words themselves,
/// with no stdin, on this machine or in a container; for a host, ssh running `sh -s`, which
/// reads `remote(words)` from stdin.
fn started(target: &Target, words: Vec<String>) -> Result<(Vec<String>, Stdio)> {
    let Target::Host { host, .. } = target else {
        return Ok((words, Stdio::null()));
    };
    let ssh = std::iter::once("ssh".to_owned()).chain(ssh::ssh_args(&[], host, "sh -s"));
    Ok((ssh.collect(), ssh::sh_input(&remote(&words))?))
}

/// POSIX sh that runs `words` in place of the shell, from `/` (`CD`).
fn remote(words: &[String]) -> String {
    format!("{CD}exec {}", line(words))
}

/// `words` as one sh command, each quoted once, so the SQL reaches psql as kit split it
/// whatever it holds, with stdin from /dev/null.
fn line(words: &[String]) -> String {
    let words: Vec<String> = words.iter().map(|word| quote(word)).collect();
    format!("{} </dev/null", words.join(" "))
}

/// A word of a log's name from `text`, else `fallback`.
fn stem(text: &str, fallback: &str) -> String {
    Some(words(text)).filter(|stem| !stem.is_empty()).unwrap_or(fallback.into())
}

/// The error for an ssh that exited 255 with `last`, ssh's last line: after a refusal on kit's
/// retry too, `refusal`'s text alone; after one without a retry, the line and the advice.
fn unreached(host: &str, last: &str, refusal: ssh::Refusal) -> anyhow::Error {
    match (refusal, refusal.text()) {
        (ssh::Refusal::Twice, Some(text)) => anyhow::anyhow!("{host}: ssh exited with 255: {text}"),
        (_, Some(text)) => crate::output::foreign_line(
            format!("{host}: ssh exited with 255: no connection or login: {last}; {text}"),
            format!(
                "{host}: ssh exited with 255: no connection or login: {}; {text}",
                crate::journal::skeleton_stderr(last)
            ),
        ),
        (_, None) => crate::output::foreign(
            format!("{host}: ssh exited with 255: no connection or login"),
            last,
        ),
    }
}

/// The whole seconds until `end`, at least 1: what is left of `--timeout`.
fn seconds_left(end: Instant) -> u64 {
    let left = end.saturating_duration_since(Instant::now());
    let rounded = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    rounded.max(1)
}

/// A word for this run that the SQL cannot guess: the name of the setting the end check reads.
fn marker() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos());
    format!("kit_guard_{:x}_{nanos:x}", std::process::id())
}

/// Exits 3 unless psql, run as the query will run it (in a container under `timeout`), prints
/// a version of 9.6 or newer. A container that docker cannot run in exits 1 with docker's
/// message.
fn check_psql(target: &Target, file: &Path, limit: &Limit) -> Result<()> {
    let (code, text) = probe(target, file, version_words(), limit)?;
    let first = tools::first_line(&text);
    match (code, target) {
        (Some(0), _) => {}
        // docker exec's codes for a program it cannot start, and timeout's.
        (Some(126 | 127), Target::Container(name)) => {
            return Err(missing(format!("{name}: no psql or timeout in the container: {first}")));
        }
        (Some(code), Target::Container(name)) => {
            bail!("{name}: docker exec exited with {code}: {first}")
        }
        (None, Target::Container(name)) => bail!("{name}: docker exec: {first}"),
        (_, Target::Local | Target::Host { .. }) => {
            return Err(missing(format!(
                "psql --version failed ({first}): {}",
                install_hint("psql")
            )));
        }
    }
    let what = match target {
        Target::Container(name) => format!("psql in container {name}"),
        _ => "psql".to_owned(),
    };
    check_version(&what, first)
}

fn version_words() -> Vec<String> {
    vec!["psql".into(), "--version".into()]
}

/// Exits 3 unless `first`, the first line of `psql --version` from `what`, names 9.6 or newer.
fn check_version(what: &str, first: &str) -> Result<()> {
    let Some((major, minor)) = tools::major_minor(first) else {
        return Err(missing(format!("{what}: no version in {first:?}")));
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

/// The role the SQL runs as: `pg_read_all_data` when the connecting role can take it, else
/// None, the role's own privileges, unless the role is a superuser, which exits 2. One psql
/// session asks whether the role is a superuser, takes `pg_read_all_data` and prints the
/// current user.
fn reader(
    target: &Target,
    file: &Path,
    conninfo: &str,
    label: &str,
    limit: &Limit,
) -> Result<Option<&'static str>> {
    let (code, text) = probe(target, file, role_words(conninfo), limit)?;
    role_of(code, &text, label)
}

/// psql's words that ask for the role: see `reader`.
fn role_words(conninfo: &str) -> Vec<String> {
    let ask = ["psql", "-X", "-q", "-w", "-A", "-t", conninfo];
    let ask = ask.into_iter().chain([
        "-c",
        "SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user",
        "-c",
        "SET ROLE pg_read_all_data",
        "-c",
        "SELECT current_user",
    ]);
    ask.map(str::to_owned).collect()
}

/// The role `reader` names from its psql's exit `code` and `text`, stdout then stderr.
fn role_of(code: Option<i32>, text: &str, label: &str) -> Result<Option<&'static str>> {
    let mut lines = text.lines().map(str::trim);
    match (code, lines.next(), lines.next()) {
        (Some(0), _, Some(READER)) => Ok(Some(READER)),
        (Some(0), Some("f"), _) => Ok(None),
        (Some(0), Some("t"), _) => Err(usage(format!(
            "{label}: the role is a superuser and the server has no {READER} for it to take: \
             kit needs PostgreSQL 14 or newer, or a role that is not a superuser"
        ))),
        // psql's error is its last line.
        _ => bail!(
            "{label}: psql could not connect or read the role: {}",
            text.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("no output")
        ),
    }
}

/// What the first ssh login to a host found.
struct HostChecks {
    /// As `reader` returns it.
    role: Option<&'static str>,
    /// The bytes the host's limit leaves for psql's arguments.
    room: usize,
    /// How long ssh took to log in, until sh printed its limits: what the query's ssh may take
    /// before the `timeout`s on the host start.
    took: Duration,
}

/// The longest `psql --version` may take on a host, which answers at once; the role's session
/// gets the rest of `--timeout`.
const VERSION_SECONDS: u64 = 5;

/// The end of each `timeout` ladder after its limit: its SIGKILL.
const LADDER: u64 = 2;

/// `check_psql` and `reader` on a host, in one ssh login: sh prints the host's limits (`SIZES`),
/// runs `psql --version` and, when it exits 0, prints `kit-role` and runs the role's session,
/// each as the query will run (`host_words`). The version step gets `VERSION_SECONDS` at most,
/// the role's session what is left after it and its ladder, and kit kills ssh's group only
/// after both ladders had their time from the login. The answers come from stdout, what went
/// wrong from the last line of the step's own stderr, which sh marks: ssh's 255, a sudo that
/// wants a password, a missing psql, `timeout` or sudo, a failed connection.
fn host_checks(
    file: &Path,
    host: &str,
    os_user: Option<&str>,
    conninfo: &str,
    label: &str,
    limit: &Limit,
) -> Result<HostChecks> {
    let stopped = || anyhow::anyhow!("psql stopped after {}s, before the SQL ran", limit.seconds);
    // Files rather than pipes: a ControlMaster ssh starts keeps them open.
    let stream = || -> Result<(fs::File, fs::File)> {
        let (path, file) = crate::img::temp_file(&std::env::temp_dir())?;
        let reader = fs::File::open(&path);
        fs::remove_file(&path)?;
        Ok((reader.with_context(|| format!("reading {}", path.display()))?, file))
    };
    // A connection that failed before sh started: once more, from the start, its timeouts from
    // the time left then.
    let ((status, took, seen, errors), refusal) = ssh::retry_refused(true, limit.end, |_| {
        let left = seconds_left(limit.end);
        let first = (left / 2).clamp(1, VERSION_SECONDS);
        let second = left.saturating_sub(first + LADDER).max(1);
        let version = line(&host_words(os_user, first, version_words()));
        let role = line(&host_words(os_user, second, role_words(conninfo)));
        let script = format!(
            "{CD}{SIZES}echo kit-version >&2\n{version} || exit $?\necho kit-role\n\
             echo kit-role >&2\nexec {role}"
        );
        let ((mut out, out_file), (mut err, err_file)) = (stream()?, stream()?);
        let mut command = Process::new(file);
        command.args(ssh::ssh_args(&[], host, "sh -s"));
        command.stdin(ssh::sh_input(&script)?).stdout(out_file).stderr(err_file);
        let begin = Instant::now();
        let mut child = process::own_group(&mut command).spawn().context("starting ssh")?;
        let pid = child.id() as libc::pid_t;
        // The login ends when sh prints its limits, the first thing it does.
        let mut seen = Vec::new();
        let login = loop {
            let from = seen.len().saturating_sub(MARK.len());
            out.read_to_end(&mut seen)?;
            if seen[from..].windows(MARK.len()).any(|window| window == MARK) {
                break Some(Instant::now());
            }
            let now = Instant::now();
            if process::exited(pid)? || process::interrupted() != 0 || now >= limit.stop {
                break None;
            }
            thread::sleep(Duration::from_millis(50));
        };
        let ladders = Duration::from_secs(first + second + 2 * LADDER + REMOTE_GRACE);
        let backstop = login.map_or(limit.stop, |at| (at + ladders).max(limit.stop));
        // At the backstop, or on a signal, ssh's whole group, a ProxyCommand with it.
        let (end, status, _) = process::finish(&mut child, begin, backstop, Stop::Kill)?;
        match end {
            End::Exited => {}
            End::TimedOut => return Err(stopped()),
            End::Interrupted => bail!("interrupted"),
        }
        let took = login.map_or(Duration::ZERO, |at| at - begin);
        out.read_to_end(&mut seen)?;
        let mut errors = Vec::new();
        err.read_to_end(&mut errors)?;
        let early = seen.is_empty() && ssh::refused(status.code().unwrap_or(-1), &errors);
        Ok(((status, took, seen, errors), early))
    })?;
    let out = String::from_utf8_lossy(tail(&seen));
    let errors = String::from_utf8_lossy(tail(&errors));
    let Some(code) = status.code() else {
        bail!("{host}: ssh {}", signalled(status));
    };
    let lines: Vec<&str> = errors.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let mark = |name: &str| lines.iter().position(|line| *line == name);
    let (at_version, at_role) = (mark("kit-version"), mark("kit-role"));
    let whole = lines.last().copied().unwrap_or("no output");
    if code == 255 {
        return Err(unreached(host, whole, refusal));
    }
    // A failure at the end of `--timeout` is `timeout`'s stop on the host.
    if code != 0 && Instant::now() >= limit.end {
        return Err(stopped());
    }
    let mut stdout = out.lines().map(str::trim).filter(|line| !line.is_empty());
    let room = room_on(host, stdout.find_map(|line| line.strip_prefix("kit-limits ")))?;
    let rest: Vec<&str> = stdout.collect();
    let Some(at) = rest.iter().position(|line| *line == "kit-role") else {
        let step = &lines[at_version.map_or(0, |at| at + 1)..];
        let last = step.last().copied().unwrap_or(whole);
        if let Some(user) = os_user.filter(|_| ssh::sudo_refused(code, Some(last))) {
            bail!(
                "{host}: sudo needs a password to run timeout and psql as {user} (sudo -n): \
                 let the login user run any command as {user} without one, as timeout needs, \
                 or leave out os_user"
            );
        }
        if let Some(error) = not_found(code, last, host, &PSQL_NAMES) {
            return Err(error);
        }
        return Err(crate::output::foreign(
            format!("{host}: psql --version exited with {code}"),
            last,
        ));
    };
    check_version(&format!("psql on {host}"), rest.first().copied().unwrap_or(""))?;
    let step = at_role.map_or(&[][..], |at| &lines[at + 1..]);
    let text = format!("{}\n{}", rest[at + 1..].join("\n"), step.join("\n"));
    let role = role_of(Some(code), &text, label)?;
    Ok(HostChecks { role, room, took })
}

/// The line sh prints its limits on starts with this.
const MARK: &[u8] = b"kit-limits ";

/// The last MiB of `bytes`, which holds the steps' answers after whatever the host's rc files
/// printed.
fn tail(bytes: &[u8]) -> &[u8] {
    &bytes[bytes.len().saturating_sub(1 << 20)..]
}

/// The bytes left for psql's arguments by `limits`, the numbers `SIZES` printed after
/// `kit-limits`; anything else exits 1.
fn room_on(host: &str, limits: Option<&str>) -> Result<usize> {
    let text = limits.unwrap_or("none");
    let numbers: Vec<usize> = text.split_whitespace().map_while(|n| n.parse().ok()).collect();
    let room = match numbers[..] {
        [max, bytes, entries] => {
            let used = entries.checked_mul(std::mem::size_of::<usize>());
            let used = used.and_then(|used| used.checked_add(bytes)?.checked_add(ARGS_MARGIN));
            used.and_then(|used| max.checked_sub(used))
        }
        _ => None,
    };
    room.ok_or_else(|| {
        anyhow::anyhow!(
            "{host}: sh printed limits kit cannot use: {text:?} (ARG_MAX, then the bytes and the \
             entries of the environment)"
        )
    })
}

/// Exit 3 naming which of `names` is missing on `host`, for sh's or timeout's 126 or 127, or
/// sudo's 1 with `command not found`, from `last`, the last line of the output.
fn not_found(code: i32, last: &str, host: &str, names: &[&str]) -> Option<anyhow::Error> {
    let sudo = code == 1 && last.starts_with("sudo") && last.ends_with("command not found");
    if !matches!(code, 126 | 127) && !sudo {
        return None;
    }
    let name = match names.iter().find(|name| last.contains(*name)) {
        Some(name) => name.to_string(),
        None => match names.split_last() {
            Some((final_name, rest)) => format!("{} or {final_name}", rest.join(", ")),
            None => "a program".into(),
        },
    };
    Some(missing(format!("{name} not found on {host}: {last}")))
}

/// Runs `psql` in `target`, on this machine or in a container, in a process group of its own,
/// and returns its exit code, None after a signal, and its stdout followed by its stderr. At the
/// end of `limit`, or on a signal kit caught, kit kills the group and fails, exiting 128 + the
/// signal after one.
fn probe(
    target: &Target,
    file: &Path,
    psql: Vec<String>,
    limit: &Limit,
) -> Result<(Option<i32>, String)> {
    let words = wrapped(target, seconds_left(limit.end), psql);
    let mut command = Process::new(file);
    command.args(&words[1..]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = process::own_group(&mut command)
        .spawn()
        .with_context(|| format!("starting {}", file.display()))?;
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|pipe| Box::new(pipe) as _),
        child.stderr.take().map(|pipe| Box::new(pipe) as _),
    ];
    let (send, receive) = mpsc::channel();
    // A thread for each pipe, so a full one cannot stall the other.
    for (index, pipe) in pipes.into_iter().enumerate() {
        let send = send.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = send.send((index, String::from_utf8_lossy(&bytes).into_owned()));
        });
    }
    drop(send);
    let (end, status, _) = process::finish(&mut child, Instant::now(), limit.stop, Stop::Sweep)?;
    // A failure at the end of `--timeout` is `timeout`'s stop in a container.
    let late = !status.success() && Instant::now() >= limit.end;
    match end {
        End::Exited if !late => {}
        End::Exited | End::TimedOut => {
            bail!("psql stopped after {}s, before the SQL ran", limit.seconds)
        }
        End::Interrupted => bail!("interrupted"),
    }
    // The group is gone, so the pipes are closed, unless something outside it holds one.
    let mut texts = [String::new(), String::new()];
    let until = Instant::now() + Duration::from_secs(2);
    while let Ok((index, text)) =
        receive.recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        texts[index] = text;
    }
    let [mut text, errors] = texts;
    text.push_str(&errors);
    Ok((status.code(), text))
}

/// psql's connection: the database and the role, quoted for libpq, then the client encoding
/// kit's lexer reads, and options that take `role` for the session from its start, make every
/// transaction read-only by default, bound each statement and keep `\` in plain strings
/// literal.
fn conninfo(
    database: Option<&str>,
    user: Option<&str>,
    limit: &Limit,
    role: Option<&str>,
) -> String {
    let mut conninfo = String::from("--dbname=");
    for (key, value) in [("dbname", database), ("user", user)] {
        if let Some(value) = value {
            // libpq's quoting: single quotes, with `\` before a `\` or `'` inside.
            let value = value.replace('\\', "\\\\").replace('\'', "\\'");
            conninfo.push_str(&format!("{key}='{value}' "));
        }
    }
    let role = role.map(|role| format!("-c role={role} ")).unwrap_or_default();
    // Last, so no key before it sets them.
    conninfo.push_str(&format!(
        "client_encoding='UTF8' options='{role}-c default_transaction_read_only=on \
         -c statement_timeout={}s -c standard_conforming_strings=on'",
        limit.seconds
    ));
    conninfo
}

/// psql's words: no psqlrc, no password prompt, tab-separated rows without a footer, a stop at
/// the first error. psql sends each `-c` to the server as one message without reading it, so no
/// statement holds a psql command, and nothing in one changes how the server reads the rest of
/// it. kit's steps run with their output thrown away, after `BEGIN READ ONLY`, so a pooler that
/// hands out a server per transaction keeps them on the one the statements run on: with `role`,
/// `$user` in search_path set to the connecting role's name, since `$user` would name the role;
/// the check, prepared; `kit.MARKER` set in the transaction. The check runs once before the
/// first statement and once after each, and stops psql, quoting the marker, unless the setting
/// is still there, the transaction and the default read-only, statement_timeout `timeout`
/// seconds, the role kit's, and the client encoding and standard_conforming_strings, which
/// decide how the server reads the next statement, unchanged. The `ROLLBACK` comes last.
fn psql(
    conninfo: &str,
    role: Option<&str>,
    marker: &str,
    timeout: u64,
    statements: &[&str],
) -> Vec<String> {
    let user = role.map_or("session_user".to_owned(), |role| format!("'{role}'"));
    let setting =
        |name: &str| format!("pg_catalog.current_setting('{name}') OPERATOR(pg_catalog.=)");
    let mine = format!("pg_catalog.current_setting('kit.{marker}', true)");
    // Not constant, so the planner leaves the cast to run time, where it fails only when
    // something changed and then quotes the marker and the tag $1.
    let prepare = format!(
        "PREPARE {marker}(text) AS SELECT CASE \
         WHEN {mine} OPERATOR(pg_catalog.=) 'on' \
         AND {} 'UTF8' AND {} 'on' AND {} 'on' AND {} 'on' \
         AND pg_catalog.current_setting('statement_timeout')::pg_catalog.interval \
         OPERATOR(pg_catalog.=) '{timeout}s'::pg_catalog.interval \
         AND current_user OPERATOR(pg_catalog.=) {user} THEN 1 \
         ELSE pg_catalog.concat('{marker}', $1, '-', {mine})::pg_catalog.int4 END",
        setting("client_encoding"),
        setting("standard_conforming_strings"),
        setting("transaction_read_only"),
        setting("default_transaction_read_only"),
    );
    // A SELECT, so the transaction has its snapshot and no statement can make it read-write.
    let set = format!("SELECT pg_catalog.set_config('kit.{marker}', 'on', true)");
    let first = format!("EXECUTE {marker}('{CONNECTED}')");
    let check = format!("EXECUTE {marker}('')");
    let words = ["psql", "-X", "-q", "-w", "-A", "-F", "\t", "-P", "footer=off"];
    let mut words: Vec<&str> = words
        .into_iter()
        .chain(["-v", "ON_ERROR_STOP=1", conninfo, "-c", "\\o /dev/null", "-c", "BEGIN READ ONLY"])
        .collect();
    if role.is_some() {
        words.extend(["-c", SEARCH_PATH]);
    }
    words.extend(["-c", &prepare, "-c", &set, "-c", &first]);
    for statement in statements {
        words.extend(["-c", "\\o", "-c", statement, "-c", "\\o /dev/null", "-c", &check]);
    }
    words.extend(["-c", "ROLLBACK"]);
    words.into_iter().map(str::to_owned).collect()
}

/// The tag of the check before the first statement.
const CONNECTED: &str = "connect";

/// Puts the connecting role's name, quoted, for a `$user` or `"$user"` entry of search_path, for
/// the session. The name, `\` doubled for regexp_replace, replaces the entry.
const SEARCH_PATH: &str = r#"SELECT pg_catalog.set_config('search_path', pg_catalog.regexp_replace(pg_catalog.current_setting('search_path'), '(^|,)(\s*)("\$user"|\$user)(\s*)(?=,|$)', '\1\2"' OPERATOR(pg_catalog.||) pg_catalog.replace(pg_catalog.replace(session_user::pg_catalog.text, '"', '""'), '\', '\\') OPERATOR(pg_catalog.||) '"\4', 'g'), false)"#;

/// Exits 2 when `words` would pass the system's limit for a program's arguments, with kit's
/// environment, or `remote`, the bytes the host `place` leaves for them, as too many or too long
/// statements do.
fn check_size(words: &[String], remote: Option<usize>, place: &str) -> Result<()> {
    let pointer = std::mem::size_of::<usize>();
    let entry = |bytes: usize| bytes + 1 + pointer;
    let room = remote.unwrap_or_else(|| {
        // SAFETY: sysconf only reads a system setting.
        let limit = usize::try_from(unsafe { libc::sysconf(libc::_SC_ARG_MAX) }).unwrap_or(0);
        let environment: usize =
            std::env::vars_os().map(|(key, value)| entry(key.len() + 1 + value.len())).sum();
        limit.saturating_sub(environment + ARGS_MARGIN)
    });
    let arguments: usize = words.iter().map(|word| entry(word.len())).sum();
    if arguments > room {
        return Err(usage(format!(
            "the SQL makes psql's arguments {arguments} bytes, and {place} takes {room}: run \
             fewer or shorter statements at a time"
        )));
    }
    Ok(())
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

/// Words refused anywhere in the SQL, in strings and comments too, so no difference between
/// kit's lexer and the server's can hide them: those that change the role back to the
/// connecting one, or change how the server reads SQL.
const RAW: &[&str] = &[
    "authorization",
    "backslash_quote",
    "client_encoding",
    "discard",
    "reset",
    "role",
    "session_authorization",
    "set_config",
    "standard_conforming_strings",
];

/// Pairs refused anywhere with only whitespace or comments between them.
const RAW_PAIRS: &[(&str, &str)] =
    &[("read", "write"), ("set", "names"), ("local", "names"), ("session", "names")];

/// Words refused outside strings and comments, except in a `SHOW`: those that leave or unlock
/// the transaction or lift its timeouts, `EXECUTE` and the functions that run SQL text, and
/// those that act outside the transaction, which a read-only one still runs (PostgreSQL 18 runs
/// them in one).
const NAMES: &[&str] = &[
    "abort",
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
    "rollback",
    "savepoint",
    "statement_timeout",
    "transaction_read_only",
    "transaction_timeout",
    "ts_rewrite",
    "ts_stat",
];

/// The starts of more such words: dblink's and pg_background's functions, which run SQL text
/// in other sessions, and tablefunc's crosstab ones, which run it in this one.
const PREFIXES: &[&str] = &["crosstab", "dblink", "pg_background"];

/// Pairs of adjacent words refused outside strings and comments.
const PAIRS: &[(&str, &str)] =
    &[("end", "transaction"), ("end", "work"), ("session", "characteristics")];

/// What the lexer sees of SQL: words and quoted identifiers in lower case, the `;` that ends a
/// statement, at its byte, parentheses, and any other character outside strings and comments.
#[derive(Debug, PartialEq)]
enum Token {
    Word(String),
    End(usize),
    Open,
    Close,
    Other,
}

/// The statements of the SQL, without their `;` and those of only whitespace and comments, or
/// why kit refuses the SQL.
fn guard(sql: &str) -> Result<Vec<&str>, String> {
    if sql.contains('\0') {
        return Err("the SQL has a NUL byte".into());
    }
    raw(sql)?;
    let tokens = tokens(sql)?;
    for statement in tokens.split(|token| matches!(token, Token::End(_))) {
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
        // SHOW only reads a setting.
        if first == "show" {
            continue;
        }
        for (at, token) in statement.iter().enumerate() {
            let Token::Word(word) = token else { continue };
            if let Some(Token::Word(next)) = statement.get(at + 1)
                && PAIRS.contains(&(word.as_str(), next.as_str()))
            {
                return Err(format!("{word} {next} could leave or change the transaction"));
            }
            if NAMES.contains(&word.as_str())
                || PREFIXES.iter().any(|start| word.starts_with(start))
            {
                return Err(format!(
                    "{word} could leave the transaction, lift its timeouts, run SQL kit cannot \
                     read or act outside the transaction"
                ));
            }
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

/// Refuses, in the SQL as written, strings and comments included: the words of `RAW`, the pairs
/// of `RAW_PAIRS` and a `U&` string or identifier.
fn raw(sql: &str) -> Result<(), String> {
    let text = sql.to_ascii_lowercase();
    let s = text.as_bytes();
    let word_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80;
    let unicode = s.windows(3).enumerate().any(|(at, window)| {
        window[..2] == *b"u&"
            && (window[2] == b'\'' || window[2] == b'"')
            && (at == 0 || !word_byte(s[at - 1]))
    });
    if unicode {
        return Err("U& strings and identifiers hide their text from kit".into());
    }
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
    let why = "kit refuses it anywhere in the SQL, strings and comments too";
    for (from, to) in words {
        let word = &text[from..to];
        if RAW.contains(&word) {
            return Err(format!("{word} could change the role or how the SQL is read; {why}"));
        }
        // The word after the whitespace and comments that follow, not one inside a comment.
        let next = to + blank(&s[to..]);
        let len = s[next..].iter().position(|&b| !word_byte(b)).unwrap_or(s.len() - next);
        let next = &text[next..next + len];
        if RAW_PAIRS.contains(&(word, next)) {
            return Err(format!(
                "{word} {next} could unlock the transaction or change how the SQL is read; {why}"
            ));
        }
    }
    Ok(())
}

/// The length of the whitespace and comments, block ones nested as PostgreSQL nests them, at
/// the start of `rest`.
fn blank(rest: &[u8]) -> usize {
    let mut at = 0;
    while at < rest.len() {
        if rest[at].is_ascii_whitespace() || rest[at] == b'\x0b' {
            at += 1;
        } else if rest[at..].starts_with(b"--") {
            let line = rest[at..].iter().position(|&b| b == b'\n' || b == b'\r');
            at += line.unwrap_or(rest.len() - at);
        } else if rest[at..].starts_with(b"/*") {
            at += comment(&rest[at..]).unwrap_or(rest.len() - at);
        } else {
            break;
        }
    }
    at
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
/// (`'...'`, `E'...'` with backslash escapes, each with the strings it continues into,
/// `$tag$...$tag$`) and the quotes of `"..."` drop out. Something left open runs to the end,
/// where the server fails to parse it and runs none of the SQL. Refused: a `\` outside a string,
/// which psql would run as one of its commands at the start of a `-c`, and a `U&"..."`
/// identifier, whose escapes could spell any word.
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
            at += comment(rest).ok_or("a /* comment does not end")?;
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
                b';' => Token::End(at),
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

/// The length of a block comment at the start of `rest`, PostgreSQL's nest; None when it does
/// not end.
fn comment(rest: &[u8]) -> Option<usize> {
    let (mut depth, mut at) = (0, 0);
    while at < rest.len() {
        if rest[at..].starts_with(b"/*") {
            depth += 1;
            at += 2;
        } else if rest[at..].starts_with(b"*/") {
            depth -= 1;
            at += 2;
            if depth == 0 {
                return Some(at);
            }
        } else {
            at += 1;
        }
    }
    None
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
    use super::{Target, guard, remote, wrapped};
    use std::process::{Command, Stdio};

    /// What a host's sh runs is what kit split: each word reaches the program whole, whatever
    /// shell syntax it holds, after sudo and the `timeout`s.
    #[test]
    fn remote_words_reach_the_program_intact() {
        let sql = "SELECT 'it''s', \"q\" ; $(id) `id` $HOME \\ * ~ \n -- x & | > < #";
        let words = ["printf", "<%s>"].into_iter().chain([sql, "", "-c", " "]);
        let words = words.map(str::to_owned).collect();
        let host = Target::Host { host: "h".into(), os_user: Some("postgres".into()) };
        let all = wrapped(&host, 5, words);
        let start = "sudo -n -u postgres -- timeout -s INT -k 1 6 timeout -s INT -k 2 5";
        assert_eq!(all[..17].join(" "), start);
        // The program's words, after those of sudo and the `timeout`s, fed to sh as ssh feeds
        // them.
        let input = crate::ssh::sh_input(&remote(&all[17..])).unwrap();
        let sh = Command::new("sh").arg("-s").stdin(input).stdout(Stdio::piped()).spawn();
        let output = sh.unwrap().wait_with_output().unwrap();
        assert_eq!(String::from_utf8(output.stdout).unwrap(), format!("<{sql}><><-c>< >"));
    }

    /// One case for each rule: the SQL it refuses, and reads that pass.
    #[test]
    fn guard_refuses_writes_and_passes_reads() {
        let refused = [
            // A statement's first word, PREPARE TRANSACTION and COPY.
            "select 1;\n/* x */ BEGIN",
            "PREPARE TRANSACTION 'x'",
            "COPY t TO '/tmp/x'",
            // What psql or the lexer cannot read: a \ outside a string, an open comment, U&.
            "SELECT 1;\n\\! rm x",
            "SELECT 1 /* x",
            "SELECT U&\"d\\0065fault_transaction_read_only\"",
            // A string an E'...' continues into keeps its escapes.
            "SELECT E'a'\n'\\''; LOCK t; --'",
            // Words, prefixes and pairs outside strings.
            "SELECT 1; SELECT pg_terminate_backend(1)",
            "SELECT * FROM crosstab('SELECT 1')",
            "SET SESSION /* x */ CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL SERIALIZABLE",
            // Words and pairs anywhere, strings and comments too, comments between pairs.
            "SELECT 'set_config'",
            "SET TRANSACTION READ /* x */ WRITE",
            "SET TRANSACTION READ /* /* */ */ WRITE",
            "SET LOCAL NAMES 'SJIS'",
        ];
        for sql in refused {
            assert!(guard(sql).is_err(), "passed: {sql}");
        }
        let passed = [
            "SELECT 'BEGIN; COMMIT' -- ; COMMIT\n, \"end\", t.end, $$; COMMIT$$, $a$ ; END $a$, $1",
            "SELECT E'\\'; LOCK t; --'",
            "SELECT 'front-end', CASE WHEN a THEN 'x' /* c */ END FROM t",
            "COPY (SELECT 1) TO STDOUT WITH (FORMAT csv)",
            "SHOW transaction_read_only",
            "SELECT pg_catalog.current_setting('default_transaction_read_only')",
            "SELECT read /* c */ , write, names FROM t -- read\n WHERE name ~ '\\d'",
        ];
        for sql in passed {
            assert!(guard(sql).is_ok(), "{sql}: {:?}", guard(sql));
        }
    }

    /// psql gets each statement in a `-c` of its own: split at the `;` outside strings and
    /// comments, empty ones left out.
    #[test]
    fn guard_splits_statements() {
        let sql = "SELECT ';' /* ; */, $$;$$;\n-- only a comment;\n; SELECT 2;  ";
        let statements = guard(sql).unwrap();
        assert_eq!(statements, ["SELECT ';' /* ; */, $$;$$", " SELECT 2"]);
    }
}
