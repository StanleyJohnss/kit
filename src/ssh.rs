//! `kit ssh run`: runs a local bash or Python script on a host over ssh, feeding it through
//! stdin, saves the whole output to a file and prints its first and last lines. `--write`
//! marks a run that changes the host, so a reader of the command line can tell it from a read.
//! `kit ssh read`: reads a unit's journal, a container's log or a file on a host the same way,
//! or lists a directory, the disks and the memory, units' states, the processes or the docker
//! containers, with a remote command kit builds and quotes itself.
//! `kit ssh put`: copies local files to a host, each replaced in one rename.
//! `kit ssh diff`: compares files on a host with the working tree or a commit by their hashes.
//! `kit ssh get`: copies files from a host, each checked against the host's hash.

mod diff;
mod get;
mod put;

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::img::temp_file;
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{End, Stop};
use crate::project::{stamp, words};
use crate::shell::{quote, quote_bytes};
use crate::{process, tools};

/// The start of the names of the pidfiles of reads' ssh, `ssh-<kit pid>-<ssh pid>`.
const PREFIX: &str = "ssh-";

#[derive(clap::Subcommand)]
#[allow(clippy::large_enum_variant, reason = "parsed once per run")]
pub enum Command {
    /// Run a bash or Python script, or a program given after `--`, on a host and save its
    /// output; reads unless --write.
    Run(RunArgs),
    /// Print the last lines of a unit's journal, a docker container's log or a file on a host,
    /// or list a directory, the disks and the memory, units' states, the processes or the
    /// docker containers there.
    Read(ReadArgs),
    /// Copy local files to a host, each replaced whole in one rename; a write.
    Put(put::PutArgs),
    /// Compare a file or directory on a host with the working tree or a commit, by SHA-256;
    /// a read.
    Diff(diff::DiffArgs),
    /// Copy files, globs and directories from a host to here, each arriving whole or not at
    /// all; a read.
    Get(get::GetArgs),
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("what").required(true).args(["script", "command"]))]
// clap names the required group before ALIAS.
#[command(override_usage = "kit ssh run [OPTIONS] <ALIAS> <SCRIPT>\n       \
                            kit ssh run [OPTIONS] <ALIAS> -- <PROGRAM> [ARGS]...")]
pub struct RunArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// The script: Python for a python or python3 shebang, or a .py file without a shebang;
    /// bash otherwise.
    script: Option<PathBuf>,
    /// Instead of a script, the program to run on the host and its arguments, after `--`: each
    /// one word there, quoted by kit.
    #[arg(last = true, value_name = "PROGRAM")]
    command: Vec<OsString>,
    /// Run in this directory on the host; a relative one is in the home directory, as ~ and one
    /// starting with ~/ are, root's with --sudo, which runs the cd as root too. ~USER/DIR is in
    /// USER's home; a ~ word that is not a user name, an empty DIR and one with a newline exit
    /// 2. For a Python script the cd goes into the remote command, which the login shell reads,
    /// so it needs a POSIX login shell.
    #[arg(long, value_name = "DIR")]
    dir: Option<String>,
    /// Save the output to this file [default: ssh/ALIAS-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Lines of output to print: the first half and the last half.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(2..))]
    lines: u64,
    /// The script or program changes the host. Without it the run declares it only reads.
    #[arg(long)]
    write: bool,
    /// Run the script or program as root through `sudo -n`, which fails rather than ask for a
    /// password.
    #[arg(long)]
    sudo: bool,
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("source").required(true).args(["unit", "status", "container", "file", "ls", "disk", "ps", "containers"]))]
pub struct ReadArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// Read this systemd unit's journal.
    #[arg(long, value_name = "UNIT")]
    unit: Option<String>,
    /// Print the state, pid, memory and restarts of this systemd unit and its last journal
    /// entries; repeat it for more units.
    #[arg(long, value_name = "UNIT")]
    status: Vec<String>,
    /// The units of --unit or --status are the ssh user's own (systemctl --user).
    // `requires` would be met by any member of the group (see --depth).
    #[arg(long, conflicts_with_all = ["container", "file", "ls", "disk", "ps", "containers"])]
    user: bool,
    /// Read this docker container's log, stdout and stderr.
    #[arg(long, value_name = "NAME")]
    container: Option<String>,
    /// Read this file, or with --grep every file under this directory; a relative path or one
    /// starting with ~/ is in the home directory.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// List this file, or the entries of this directory: mode, owner, size, time and name.
    #[arg(long, value_name = "PATH")]
    ls: Option<String>,
    /// Levels of a directory that --ls lists [default: 1].
    // clap takes `requires` on a member of the required group as met by any other member.
    #[arg(long, value_name = "N",
        conflicts_with_all = ["unit", "status", "container", "file", "disk", "ps", "containers"],
        value_parser = clap::value_parser!(u64).range(1..=10))]
    depth: Option<u64>,
    /// Print each filesystem's size, use and free space, and the memory; --disk=PATH prints
    /// the sizes of PATH and of the directories in it, biggest first. PATH needs the `=`.
    #[arg(long, value_name = "PATH", num_args = 0..=1, require_equals = true)]
    disk: Option<Option<String>>,
    /// List the processes, busiest first: pid, parent, user, CPU and memory share, elapsed time
    /// and command; with --grep only the rows that match.
    #[arg(long)]
    ps: bool,
    /// List the docker containers, running or not: name, status, image and age; with --grep
    /// only the rows that match.
    #[arg(long)]
    containers: bool,
    /// Lines from this time: 15m, 2h, 1d ago, or YYYY-MM-DD[ HH:MM[:SS]] on the host's clock.
    #[arg(long, value_name = "TIME", value_parser = parse_time,
        conflicts_with_all = ["status", "file", "ls", "disk", "ps", "containers"])]
    since: Option<Time>,
    /// Lines before this time, in the same forms as --since.
    #[arg(long, value_name = "TIME", value_parser = parse_time,
        conflicts_with_all = ["status", "file", "ls", "disk", "ps", "containers"])]
    until: Option<Time>,
    /// Keep the lines that match this regular expression: extended for grep, --ps and
    /// --containers, PCRE for a journal.
    #[arg(long, value_name = "REGEX", conflicts_with_all = ["status", "ls", "disk"])]
    grep: Option<String>,
    /// Match --grep regardless of case.
    #[arg(short = 'i', long, requires = "grep")]
    ignore_case: bool,
    /// Keep the last N lines, after --grep; entries for a journal, the first N matches under a
    /// directory, the N biggest sizes for --disk=PATH, the first N processes or containers
    /// [default: 50; 5 journal entries for each --status unit].
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=10_000))]
    lines: Option<u64>,
    /// Save the output to this file [default: ssh/ALIAS-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

impl ReadArgs {
    /// `--lines`, or its default: 5 journal entries for each `--status` unit, 50 otherwise.
    fn lines(&self) -> u64 {
        self.lines.unwrap_or(if self.status.is_empty() { 50 } else { 5 })
    }
}

/// A `--since` or `--until` time: an amount and a unit of s, m, h or d ago, or a date with an
/// optional time of day.
#[derive(Clone)]
enum Time {
    Ago(u64, char),
    At(String, Option<String>),
}

impl Time {
    /// The form journalctl takes: `-15min`, `2026-10-29 14:00:00`.
    fn journal(&self) -> String {
        match self {
            Time::Ago(amount, 'm') => format!("-{amount}min"),
            Time::Ago(amount, unit) => format!("-{amount}{unit}"),
            Time::At(date, time) => format!("{date} {}", time.as_deref().unwrap_or("00:00:00")),
        }
    }

    /// The form docker takes: a Go duration without days, `2026-10-29T14:00:00`.
    fn docker(&self) -> String {
        match self {
            Time::Ago(amount, 'd') => format!("{}h", amount.saturating_mul(24)),
            Time::Ago(amount, unit) => format!("{amount}{unit}"),
            Time::At(date, time) => format!("{date}T{}", time.as_deref().unwrap_or("00:00:00")),
        }
    }
}

fn parse_time(text: &str) -> Result<Time, String> {
    let digits =
        |text: &str, len: usize| text.len() == len && text.bytes().all(|b| b.is_ascii_digit());
    if let Some(unit) = text.chars().last().filter(|unit| "smhd".contains(*unit))
        && let Ok(amount) = text[..text.len() - 1].parse::<u64>()
        && text.as_bytes()[0].is_ascii_digit()
    {
        return Ok(Time::Ago(amount, unit));
    }
    let (date, time) = match text.split_once([' ', 'T']) {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    let date_ok = matches!(date.split('-').collect::<Vec<_>>()[..],
        [year, month, day] if digits(year, 4) && digits(month, 2) && digits(day, 2));
    // Hours, minutes and seconds within their ranges.
    let clock = |parts: &[&str]| {
        parts.iter().zip([24, 60, 60]).all(|(part, most)| {
            digits(part, 2) && part.parse::<u8>().is_ok_and(|value| value < most)
        })
    };
    let time = match time.map(|time| time.split(':').collect::<Vec<_>>()) {
        None => Some(None),
        Some(parts) if clock(&parts) => match parts.len() {
            2 => Some(Some(format!("{}:00", parts.join(":")))),
            3 => Some(Some(parts.join(":"))),
            _ => None,
        },
        Some(_) => None,
    };
    // A month or day out of range, such as 2026-13-01 or 2026-02-30, which the host would
    // refuse, and a date before 1970-01-02, which no log holds: the time is on the host's
    // clock, so `1970-01-01 01:00` at UTC+3 is before the epoch, and a day later stays after it
    // at any offset up to 14 hours.
    let real = date_ok
        && crate::sessions::seconds(&format!("{date}T00:00:00")).is_some_and(|s| s >= 86_400);
    match time {
        Some(time) if real => Ok(Time::At(date.to_string(), time)),
        _ => {
            Err("expected 15m, 2h, 1d, or a date from 1970-01-02 on, YYYY-MM-DD[ HH:MM[:SS]]"
                .into())
        }
    }
}

#[derive(Serialize)]
struct Outcome {
    host: String,
    /// The local script of `kit ssh run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    script: Option<PathBuf>,
    /// The commands `kit ssh read` ran, or the PROGRAM and arguments of `kit ssh run`, quoted.
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    /// The `--dir` of `kit ssh run`.
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<String>,
    interpreter: String,
    write: bool,
    sudo: bool,
    /// The exit code of ssh: the script's, or 255 when ssh could not connect or log in.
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
        Command::Run(args) => run_script(ctx, args),
        Command::Read(args) => read(ctx, args),
        Command::Put(args) => put::run(ctx, args),
        Command::Diff(args) => diff::run(ctx, args),
        Command::Get(args) => get::run(ctx, args),
    }
}

/// A host ssh takes as one: not empty, no leading `-` that it would read as an option, no
/// whitespace.
pub fn host_name(host: &str) -> bool {
    !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace)
}

/// POSIX sh commands as the input of `sh -s`, in a group, which sh parses whole before it runs
/// any of it, so a command that reads stdin cannot eat the lines after it.
fn grouped(command: &[u8]) -> Vec<u8> {
    [b"{ ", command, b"\n}\n"].concat()
}

/// Whether an ssh call of `sh` writes a pidfile, by which the next kit stops the ssh a killed
/// kit left (see `spawn_ssh`): a read's may, a write's never does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pidfile {
    Write,
    Skip,
}

/// Runs `command`, POSIX sh, on `host` through `sh -s`, as `kit ssh read` runs
/// the commands it builds, with `options` such as `ControlMaster` before the host; see
/// `exchange`. A timeout or a signal kills ssh alone, never a ControlMaster it forked. The
/// caller sweeps once (`sweep`) and bounds each call. Returns ssh's exit code and its stdout
/// and stderr together, the last MiB, or Err with how a signal killed ssh; None when `limit`
/// passed first. `on_refusal` says what a connection that failed before the command started
/// gets: a retry and, when that fails too, `Refusal`'s text as the output's last line; that line
/// alone; or nothing.
pub fn sh(
    ssh: &Path,
    host: &str,
    options: &[String],
    command: &[u8],
    pidfile: Pidfile,
    on_refusal: OnRefusal,
    limit: Duration,
) -> Result<Option<Result<(i32, String), String>>> {
    let input = Input::Sh(command);
    let read = pidfile == Pidfile::Write;
    let retry = on_refusal == OnRefusal::Retry;
    let stop = Stop::Leader;
    let answer = exchange(ssh, host, options, "sh -s", input, true, read, retry, limit, stop)?;
    Ok(answer.map(|answer| match answer.status.code() {
        Some(code) => {
            let mut output = String::from_utf8_lossy(&answer.stdout).into_owned();
            match answer.refusal.text() {
                Some(text) if on_refusal != OnRefusal::Ignore => {
                    output = format!("{}\n{text}\n", output.trim_end());
                }
                _ => {}
            }
            Ok((code, output))
        }
        None => Err(format!("ssh {}", signalled(answer.status))),
    }))
}

/// What `sh` does about a connection that failed before the command started (`refused`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OnRefusal {
    /// Tries once more, as a read may: see `retry_refused`.
    Retry,
    /// Runs once, as a call that may write, and says so in the output.
    Report,
    /// Runs once and adds nothing, as a poll of `kit wait --host`, which polls again, or a
    /// call that runs its own `retry_refused`.
    Ignore,
}

/// ssh's arguments, after the program, that run `command` on `host`: BatchMode, so ssh fails
/// at once where it would ask for a password or a new host key, `options`, and no terminal.
pub(crate) fn ssh_args(options: &[String], host: &str, command: &str) -> Vec<String> {
    let words = ["-o", "BatchMode=yes"].map(str::to_owned).into_iter().chain(options.to_vec());
    let end = ["-T", "--", host, command].map(str::to_owned);
    words.chain(end).collect()
}

/// The pause before kit's one retry of an ssh that failed before the remote command started;
/// none in unit tests.
pub(crate) const RETRY_PAUSE: Duration =
    if cfg!(test) { Duration::ZERO } else { Duration::from_millis(1500) };

/// How an ssh call went that may have failed before the remote command started (`refused`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Refusal {
    /// It did not, or kit's retry got past the login.
    No,
    /// It did, on a read with no time left for kit's retry.
    Once,
    /// It did, also on kit's retry.
    Twice,
    /// It seemed to, on a call that may write, which kit does not retry: its program's own
    /// output may look like ssh's lines.
    Write,
}

impl Refusal {
    /// What an error says after ssh's 255 for this refusal; None for `No`.
    pub(crate) fn text(self) -> Option<String> {
        let (what, then) = match self {
            Refusal::No => return None,
            Refusal::Once => (
                "the host refused or dropped the connection before the command started",
                "run the same kit command again then, as plain ssh meets the same refusal",
            ),
            Refusal::Twice => (
                "the host refused or dropped the connection twice, before the command started",
                "run the same kit command again then, as plain ssh meets the same refusal",
            ),
            Refusal::Write => (
                "the connection failed with a message like a refusal, yet the command may have \
                 run on the host",
                "check the host's state (with kit ssh read, for one) before running it again",
            ),
        };
        Some(format!("{what}; such a refusal often passes within a minute: {then}"))
    }

    /// The error `AT: ssh exited with 255: …` for this refusal; None for `No`.
    pub(crate) fn error(self, at: &str) -> Option<anyhow::Error> {
        self.text().map(|text| anyhow::anyhow!("{at}: ssh exited with 255: {text}"))
    }
}

/// Runs `attempt`, given whether it is kit's retry, which returns its result and whether ssh
/// failed before the remote command started (`refused`). After such a failure, when `retry`
/// allows (a read: a call that may write runs once) and `deadline` leaves room, it runs once
/// more after `RETRY_PAUSE`. Returns the last result and how the refusals went.
pub(crate) fn retry_refused<T>(
    retry: bool,
    deadline: Instant,
    mut attempt: impl FnMut(bool) -> Result<(T, bool)>,
) -> Result<(T, Refusal)> {
    let (value, refused) = attempt(false)?;
    if !refused {
        return Ok((value, Refusal::No));
    }
    if !retry {
        return Ok((value, Refusal::Write));
    }
    if !pause_for_retry(deadline) {
        return Ok((value, Refusal::Once));
    }
    let (value, refused) = attempt(true)?;
    Ok((value, if refused { Refusal::Twice } else { Refusal::No }))
}

/// Whether ssh's exit `code` and `output`, its stderr (or its stdout and stderr together when
/// nothing else wrote there), show a connection that failed before the login, so the remote
/// command never started: ssh exited 255, and every line is one of ssh's own lines, or of nc's
/// as box's ProxyCommand, of a refused, unroutable, reset or closed connection or of a banner
/// exchange that timed out, with at least one from before the key exchange. `Connection closed
/// by`, `Connection reset by` and `Connection to … timed out` alone also end a session that
/// ran, so they count only beside such a line.
pub(crate) fn refused(code: i32, output: &[u8]) -> bool {
    let text = String::from_utf8_lossy(output);
    let mut early = false;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let connect = (line.starts_with("ssh: connect to host ")
            && (line.ends_with(": Connection refused") || line.ends_with(": No route to host")))
            || line.starts_with("nc: connection failed, SOCKSv");
        let exchange = line.starts_with("kex_exchange_identification: ")
            || line.starts_with("ssh_exchange_identification: ")
            || line.contains("Connection timed out during banner exchange")
            || (line.starts_with("banner exchange: ") && line.ends_with("timed out"));
        let ended = (line.starts_with("Connection closed by ")
            || line.starts_with("Connection reset by ")
            || (line.starts_with("Connection to ") && line.ends_with(" timed out")))
            && line.contains(" port ");
        if !(connect || exchange || ended) {
            return false;
        }
        early |= connect || exchange;
    }
    code == 255 && early
}

/// Waits `RETRY_PAUSE` for a retry when `deadline` leaves room for it and a second try; false,
/// at once, when it does not or a signal came.
fn pause_for_retry(deadline: Instant) -> bool {
    let room = RETRY_PAUSE + Duration::from_secs(1);
    if process::interrupted() != 0 || deadline.saturating_duration_since(Instant::now()) < room {
        return false;
    }
    thread::sleep(RETRY_PAUSE);
    process::interrupted() == 0
}

/// `command` as the stdin of `sh -s` (see `grouped`), from an unlinked file, which ssh reads at
/// its own pace.
pub(crate) fn sh_input(command: &str) -> Result<Stdio> {
    bytes_input(command.as_bytes())
}

/// `sh_input` for a command that need not be UTF-8.
fn bytes_input(command: &[u8]) -> Result<Stdio> {
    let (path, mut file) = temp_file(&std::env::temp_dir())?;
    let input = File::open(&path);
    fs::remove_file(&path)?;
    let input = input.with_context(|| format!("reading {}", path.display()))?;
    file.write_all(&grouped(command))?;
    Ok(Stdio::from(input))
}

/// Stops the ssh of reads that a killed kit left (see `spawn_ssh`).
pub fn sweep() -> Result<()> {
    process::stop_orphan_leaders(PREFIX)
}

/// `words` as one line of POSIX sh, each word single-quoted, which sh reads back byte for byte.
pub fn command_line(words: &[OsString]) -> Vec<u8> {
    let words: Vec<Vec<u8>> = words.iter().map(|word| quote_bytes(word.as_bytes())).collect();
    words.join(&b' ')
}

fn run_script(ctx: &Ctx, args: RunArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    let cd = cd_prefix(args.dir.as_deref())?;
    let (interpreter, input, command) = match &args.script {
        Some(path) => {
            let (interpreter, input) = script_input(path, &cd)?;
            (interpreter, input, None)
        }
        None => {
            // The words go through stdin, so the login shell, which parses the remote command,
            // never sees them.
            let line = command_line(&args.command);
            let text = String::from_utf8_lossy(&line).into_owned();
            ("sh -s".to_string(), grouped(&[cd.as_bytes(), &line].concat()), Some(text))
        }
    };
    let out = args.out.clone();
    let host = args.alias.clone();
    let job = Job {
        host: args.alias,
        script: args.script,
        command,
        dir: args.dir,
        interpreter: if args.sudo { format!("{SUDO}{interpreter}") } else { interpreter },
        input,
        write: args.write,
        sudo: args.sudo,
        timeout: args.timeout,
        lines: args.lines,
        relay_pointer: true,
    };
    let result = execute(ctx, job, out.as_deref());
    match result.as_ref().err().and_then(exited) {
        Some(exited) if args.sudo && sudo_refused(exited.code, exited.last.as_deref()) => {
            bail!("{host}: sudo needs a password (sudo -n)")
        }
        _ => result,
    }
}

/// The remote command that runs the script at `path`, and the input to feed it; `cd` is the
/// `cd_prefix` to run first.
fn script_input(path: &Path, cd: &str) -> Result<(String, Vec<u8>)> {
    let script = fs::read(path).map_err(|error| usage(format!("{}: {error}", path.display())))?;
    let interpreter = interpreter(path, &script)?;
    if interpreter.starts_with("bash") {
        // bash parses a group whole before it runs any of it, so a command in the script that
        // reads stdin cannot eat the lines after it, and a script cut short in transfer is a
        // syntax error rather than run in part. `{ ` with no newline keeps the line numbers in
        // bash's errors and `$LINENO`, and turns a shebang into a comment; so does the cd on
        // the same line, which bash parses with the group.
        return Ok((interpreter, [cd.as_bytes(), b"{ ", &script, b"\n}\n"].concat()));
    }
    if cd.is_empty() {
        return Ok((interpreter, script));
    }
    // Python reads its script from stdin, so the cd goes into the remote command, and the
    // python3 it then execs reads the script unchanged.
    Ok((format!("sh -c {}", quote(&format!("{cd}exec {interpreter}"))), script))
}

/// `CDPATH= cd -- DIR || exit; ` for `--dir`, or nothing without it, so a DIR that cannot be
/// entered fails with the host's error before anything else runs. A relative DIR is in `$HOME`,
/// as `~` and one starting with `~/` are, so all three are in root's home under a sudo that
/// sets HOME, as its default does. `~USER` is USER's home. A `~` word that is not a user name,
/// an empty DIR and a newline, which would move bash's line numbers off the script's lines
/// and, for Python, land in the command the login shell parses, exit 2.
fn cd_prefix(dir: Option<&str>) -> Result<String> {
    let Some(dir) = dir else {
        return Ok(String::new());
    };
    if dir.is_empty() {
        return Err(usage("--dir: empty"));
    }
    if dir.contains('\n') {
        return Err(usage(format!("--dir {dir:?}: a newline is not allowed")));
    }
    let word = match dir.strip_prefix('~') {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => {
            let user = rest.split('/').next().unwrap_or_default();
            if !user_name(user) {
                return Err(usage(format!("--dir {dir:?}: {user:?} is not a user name")));
            }
            remote_path(dir)
        }
        Some(_) => remote_path(dir),
        None if dir.starts_with('/') => quote(dir),
        None => format!("\"$HOME\"/{}", quote(dir)),
    };
    // A ~USER whose user the host lacks stays relative: CDPATH must not move it.
    Ok(format!("CDPATH= cd -- {word} || exit; "))
}

/// The start of a remote command that runs the rest as root, failing where sudo would ask for
/// a password.
const SUDO: &str = "sudo -n -- ";

/// Whether `sudo -n` exited `code` because it needs a password, with `last` its output's last
/// line: sudo's `a password is required` or sudo-rs's `interactive authentication is required`,
/// after `sudo: ` or `sudo-rs: `, matched in English only.
pub(crate) fn sudo_refused(code: i32, last: Option<&str>) -> bool {
    let refusals = ["a password is required", "interactive authentication is required"];
    let message = last
        .map(str::trim_end)
        .and_then(|line| line.strip_prefix("sudo: ").or_else(|| line.strip_prefix("sudo-rs: ")));
    code == 1 && message.is_some_and(|message| refusals.contains(&message))
}

fn read(ctx: &Ctx, mut args: ReadArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    let named = [
        ("--unit", args.unit.as_deref()),
        ("--container", args.container.as_deref()),
        ("--file", args.file.as_deref()),
        ("--ls", args.ls.as_deref()),
        ("--disk", args.disk.as_ref().and_then(Option::as_deref)),
    ];
    if let Some((flag, _)) = named.iter().find(|(_, value)| *value == Some("")) {
        return Err(usage(format!("{flag}: empty")));
    }
    if args.status.iter().any(String::is_empty) {
        return Err(usage("--status: empty"));
    }
    // systemctl expands a pattern to any number of units, which kit cannot pair with names.
    if let Some(unit) = args.status.iter().find(|unit| unit.contains(['*', '?', '['])) {
        return Err(usage(format!("--status {unit}: a pattern; name each unit")));
    }
    let mut seen = std::collections::HashSet::new();
    args.status.retain(|unit| seen.insert(unit.clone()));
    let command = remote_command(&args);
    let out = args.out.clone();
    let host = args.alias.clone();
    let job = Job {
        host: host.clone(),
        script: None,
        input: grouped(command.as_bytes()),
        command: Some(command),
        dir: None,
        interpreter: "sh -s".to_string(),
        write: false,
        sudo: false,
        timeout: args.timeout,
        // Room for a journal's boot lines and the errors the host prints besides the N lines;
        // for --status a line and N entries for each unit.
        lines: match args.status.len() as u64 {
            0 => args.lines() + 20,
            units => (args.lines() + 2) * units + 20,
        },
        relay_pointer: false,
    };
    let result = execute(ctx, job, out.as_deref());
    let Some(exited) = result.as_ref().err().and_then(exited) else {
        return result;
    };
    // `--file` without `--grep` exits 64 for a directory, which has no last lines.
    if let (Some(path), None, 64) = (&args.file, &args.grep, exited.code) {
        return Err(usage(format!(
            "{host}: --file {path} is a directory; use --ls {path}, or --grep to search its files"
        )));
    }
    // `--status` exits 4 when a unit is down, after its last line `kit: not active: a, b`.
    if !args.status.is_empty() && exited.code == 4 {
        let down = exited.last.as_deref().and_then(|line| line.strip_prefix("kit: not active: "));
        bail!("{host}: not active: {}", down.unwrap_or("a unit"));
    }
    result
}

/// The POSIX sh commands that print the last lines, so a host without bash, such as Alpine's
/// BusyBox, runs them too: every value from the arguments is one quoted word, so the host's
/// shell reads it back as it was given. A filter that matches nothing exits 0; an error, such
/// as a missing file or container or a bad pattern, keeps its code.
fn remote_command(args: &ReadArgs) -> String {
    if let Some(unit) = &args.unit {
        journal(args, unit)
    } else if !args.status.is_empty() {
        status(args)
    } else if let Some(name) = &args.container {
        container(args, name)
    } else if let Some(path) = &args.file {
        file(args, path)
    } else if let Some(path) = &args.ls {
        ls(args, path)
    } else if let Some(path) = &args.disk {
        disk(args, path.as_deref())
    } else if args.ps {
        // BusyBox ps takes none of these options and prints its whole usage.
        let ps = "ps -ww -eo pid,ppid,user,pcpu,pmem,etime,args --sort=-pcpu,-rss";
        format!(
            "case $(ps -V 2>&1) in *procps*) ;; *) echo 'kit: --ps needs the procps ps' >&2; \
             exit 1 ;; esac\n{}",
            rows(args, Some(PS), PS_CUT, ps)
        )
    } else if args.containers {
        let format = r"table {{.Names}}\t{{.Status}}\t{{.Image}}\t{{.RunningFor}}";
        rows(args, None, "", &format!("docker ps -a --format {}", quote(format)))
    } else {
        unreachable!("clap requires a source: --unit, --status, --container, --file, --ls, ...")
    }
}

/// grep's options for `--grep`: `-E [-i] -e REGEX`.
fn grep(args: &ReadArgs) -> Option<String> {
    let case = if args.ignore_case { " -i" } else { "" };
    let pattern = args.grep.as_deref()?;
    Some(format!("-E{case} -e {}", quote(pattern)))
}

/// Runs `stages`, pairs of a shell variable's name and a command, as one pipeline whose last
/// stage writes to the output, and sets each variable to its stage's exit code, or leaves it
/// empty when the stage wrote none. POSIX sh has no `pipefail`, so each stage writes
/// `kit:NAME=CODE` to fd 3, which `$( )` reads, while the output leaves through fd 4. `other`
/// holds the `case` arms for any other line on fd 3, such as a stage's errors sent there.
fn pipeline(stages: &[(&str, &str)], other: &str) -> String {
    let body: Vec<String> = stages
        .iter()
        .map(|(name, command)| format!("{{ {command}\necho kit:{name}=$? >&3; }}"))
        .collect();
    let names: Vec<String> = stages.iter().map(|(name, _)| format!("{name}=")).collect();
    let arms: String = stages
        .iter()
        .map(|(name, _)| format!("kit:{name}=*) {name}=${{x#kit:{name}=}} ;;\n"))
        .collect();
    format!(
        "exec 4>&1\n\
         s=$( {{ {} >&4; }} 3>&1 )\n\
         {}\n\
         while IFS= read -r x; do\n\
         case $x in\n\
         {arms}{other}esac\n\
         done <<EOF\n\
         $s\n\
         EOF\n",
        body.join(" | "),
        names.join(" ")
    )
}

/// ` --since=T --until=T` in the form the reading command takes.
fn times(args: &ReadArgs, form: fn(&Time) -> String) -> String {
    let mut flags = String::new();
    for (flag, time) in [("--since", &args.since), ("--until", &args.until)] {
        if let Some(time) = time {
            flags.push_str(&format!(" {flag}={}", quote(&form(time))));
        }
    }
    flags
}

/// Keeps the last lines that `grep` prints of `source`'s output, or of the file it names when
/// there is no source, and exits with the first failure of grep, the source and tail, in that
/// order, or 0; grep's 1 (no line matched) is no failure. grep goes first because its error
/// kills the source with SIGPIPE.
fn last_matches(source: Option<&str>, grep: &str, lines: u64) -> String {
    let tail = format!("tail -n {lines}");
    let mut stages = vec![("g", grep), ("t", tail.as_str())];
    if let Some(source) = source {
        stages.insert(0, ("p", source));
    }
    let codes = if source.is_some() { "\"$g\" \"$p\" \"$t\"" } else { "\"$g\" \"$t\"" };
    format!(
        "{}case $g in 1) g=0 ;; esac\n\
         for x in {codes}; do [ \"$x\" = 0 ] || exit ${{x:-1}}; done\n\
         exit 0",
        pipeline(&stages, "")
    )
}

/// The journal's `-- Boot ID --` and `-- Reboot --` lines, as an extended regular expression.
const BOOT: &str = "^-- (Boot [0-9a-f]+|Reboot) --$";

/// journalctl for the unit `word`, a word for the host's shell, with `--user`, `--since` and
/// `--until` of the arguments.
fn journalctl(args: &ReadArgs, word: &str) -> String {
    let user = if args.user { " --user" } else { "" };
    let since = times(args, Time::journal);
    format!("journalctl --no-pager -o short-iso{user} --unit={word}{since}")
}

/// `--unit`: the unit's journal through journalctl.
fn journal(args: &ReadArgs, unit: &str) -> String {
    let lines = args.lines();
    let journal = journalctl(args, &quote(unit));
    let Some(pattern) = &args.grep else {
        return format!("{journal} -n {lines}");
    };
    // -n with -g stops at the N newest matching entries, where tail would wait for the
    // whole journal. journalctl 255 prints them newest first even without -r, so kit asks
    // for that order and awk turns the entries around, keeping each entry's indented
    // continuation lines under it. It drops the `-- Boot ID --` lines, which name the boot
    // on the wrong side once the entries are turned around. -g exits 1 both when nothing
    // matched, printing `-- No entries --` on stdout, and on a bad pattern, with the error
    // on stderr.
    let case = if args.ignore_case { "no" } else { "yes" };
    format!(
        "out=$({journal} --grep={} --case-sensitive={case} -r -n {lines})\n\
         status=$?\n\
         if [ $status = 0 ]; then\n\
         printf '%s\\n' \"$out\" | awk '/{BOOT}/ {{ next }} \
         /^[[:space:]]/ && n {{ e[n] = e[n] \"\\n\" $0; next }} \
         {{ e[++n] = $0 }} END {{ while (n) print e[n--] }}'\n\
         else\n\
         [ -n \"$out\" ] && printf '%s\\n' \"$out\"\n\
         [ $status = 1 ] && [ \"$out\" = '-- No entries --' ] && status=0\n\
         fi\n\
         exit $status",
        quote(pattern)
    )
}

/// `--container`: the container's log, stdout and stderr, through docker logs.
fn container(args: &ReadArgs, name: &str) -> String {
    let lines = args.lines();
    let name = quote(name);
    let since = times(args, Time::docker);
    let Some(options) = grep(args) else {
        return format!("docker logs --timestamps --tail {lines}{since} -- {name} 2>&1");
    };
    // grep would filter out docker's own error for a missing container.
    let logs = format!("docker logs --timestamps{since} -- {name} 2>&1");
    format!(
        "docker inspect --type container --format . -- {name} >/dev/null || exit\n{}",
        last_matches(Some(&logs), &format!("grep {options}"), lines)
    )
}

/// PATH as one word for the host's shell. The local shell expands an unquoted ~ to the local
/// home; a quoted one is the host's, so a leading ~ becomes `"$HOME"`. `~USER` and `~USER/`
/// stay unquoted, which the host's shell expands to USER's home, with the rest quoted after the
/// slash; any other `~` word, such as `~0` (bash's directory stack) or `~a@b`, stays a literal
/// path.
pub fn remote_path(path: &str) -> String {
    let Some(rest) = path.strip_prefix('~') else {
        return quote(path);
    };
    let (user, after) =
        rest.split_once('/').map_or((rest, None), |(user, after)| (user, Some(after)));
    if !user.is_empty() && !user_name(user) {
        return quote(path);
    }
    let home = if user.is_empty() { "\"$HOME\"".to_owned() } else { format!("~{user}") };
    match after {
        None => home,
        Some("") => format!("{home}/"),
        Some(after) => format!("{home}/{}", quote(after)),
    }
}

/// Whether `user` is a user name the host's shell expands after `~`: letters, digits, `.`, `_`
/// and `-`, not starting with `-`, and not digits alone, which bash reads as its directory
/// stack.
fn user_name(user: &str) -> bool {
    let allowed = user.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    let digits = user.bytes().all(|b| b.is_ascii_digit());
    !user.is_empty() && allowed && !digits && !user.starts_with('-')
}

/// The start of a remote sh script whose messages must be English: `LC_MESSAGES=C`, while an
/// `LC_ALL` moves to LC_CTYPE, so `grep -i` still folds the case of the host's letters.
const LOCALE: &str = "if [ -n \"${LC_ALL-}\" ]; then export LC_CTYPE=\"$LC_ALL\"; unset LC_ALL; fi\n\
                      export LC_MESSAGES=C LANGUAGE=\n";

/// The errors of an entry below PATH that a walk meets: one a user other than root may not
/// read, which any system directory holds, or one removed while the walk ran.
const UNREADABLE: [&str; 3] =
    ["Permission denied", "Operation not permitted", "No such file or directory"];

/// Runs `command` with its output through the `filters` stages (see `pipeline`), and turns the
/// lines of `programs` on stderr that end in one of `UNREADABLE` into one
/// `(N entries unreadable)` line after the output. Messages are in English (`LC_MESSAGES=C`),
/// while LC_CTYPE stays the host's, so `grep -i` still folds the case of non-ASCII letters. A
/// `path` that is missing, out of reach or a directory the user cannot list fails before
/// anything runs, and one gone after the walk fails after it, so only entries below it are
/// counted. `adjust` runs on the stages' codes before they are checked. A failing filter
/// fails the script; any other error line is printed and fails it with the command's code or
/// with 1. Otherwise the script exits 0 when the command's code matches `fine`, a `case` pattern, or
/// when every error was counted.
fn unreadable(
    path: Option<&str>,
    programs: &[&str],
    command: &str,
    filters: &[(&str, &str)],
    fine: &str,
    adjust: &str,
) -> String {
    let (check, gone) = path.map_or_else(Default::default, |path| {
        (
            format!(
                "[ -e {path} ] || [ -L {path} ] || {{ ls -d -- {path} >/dev/null; exit 1; }}\n\
                 [ ! -d {path} ] || {{ [ -r {path} ] && [ -x {path} ]; }} || \
                 {{ printf 'kit: %s: Permission denied\\n' {path} >&2; exit 1; }}\n"
            ),
            format!(
                "[ -e {path} ] || [ -L {path} ] || \
                 {{ printf 'kit: %s: No such file or directory\\n' {path} >&2; exit 1; }}\n"
            ),
        )
    });
    let counted: Vec<String> = programs
        .iter()
        .flat_map(|program| UNREADABLE.map(|error| format!("'{program}: '*': {error}'")))
        .collect();
    let arms = format!(
        "{}) n=$((n + 1)) ;;\n?*) printf '%s\\n' \"$x\" >&2; other=1 ;;\n",
        counted.join(" | ")
    );
    let command = format!("{{ {command}\n}} 2>&3");
    let stages: Vec<(&str, &str)> =
        [("c", command.as_str())].into_iter().chain(filters.iter().copied()).collect();
    // Last filter first: a filter that fails kills the one before it with SIGPIPE.
    let codes: String = filters.iter().rev().map(|(name, _)| format!(" \"${name}\"")).collect();
    format!(
        "{LOCALE}{check}n=0 other=\n\
         {}\
         {gone}{adjust}\n\
         [ $n = 0 ] || echo \"($n entries unreadable)\"\n\
         for x in{codes}; do [ \"$x\" = 0 ] || exit ${{x:-1}}; done\n\
         [ -z \"$other\" ] || {{ [ \"${{c:-0}}\" = 0 ] && exit 1; exit $c; }}\n\
         case $c in {fine}) exit 0 ;; esac\n\
         [ $n = 0 ] || exit 0\n\
         exit ${{c:-1}}",
        pipeline(&stages, &arms)
    )
}

/// An awk function `h` that prints a size in KiB as `512K`, `4.2M` or `394G`. It rounds before
/// it picks the unit, so 1023.6K prints as 1.0M and 9.97M as 10M.
const HUMAN: &str = r#"function h(k, u, r) { u = "KMGTP"; for (;;) { r = sprintf(k < 9.95 && u != "KMGTP" ? "%.1f" : "%.0f", k); if (r + 0 < 1024 || length(u) == 1) break; k /= 1024; u = substr(u, 2) } return r substr(u, 1, 1) }"#;

/// `--file`: the file's last lines through tail. With `--grep` a directory's files are searched
/// with `grep -r`, binary ones skipped, and the first N matches printed as `path:line: text`; a
/// directory without `--grep` exits 64, which kit turns into a usage error.
fn file(args: &ReadArgs, path: &str) -> String {
    let lines = args.lines();
    let path = remote_path(path);
    let Some(options) = grep(args) else {
        return format!(
            "if [ -d {path} ]; then printf 'kit: %s is a directory\\n' {path} >&2; exit 64; fi\n\
             tail -n {lines} -- {path}"
        );
    };
    // awk quits after N matches, so grep stops early on a large tree, and exits 3 to say so:
    // grep's 141 (SIGPIPE) is then the cut, not a failure.
    let filter = format!(
        r#"awk 'NR > {lines} {{ more = 1; exit }} {{ sub(/:[0-9]+:/, "& "); print }} END {{ if (more) {{ print "(more matches; the first {lines} shown)"; exit 3 }} }}'"#
    );
    let search = unreadable(
        Some(&path),
        &["grep"],
        &format!("grep -rnI {options} -- {path}"),
        &[("a", &filter)],
        "0|1",
        "[ \"$a\" = 3 ] && { a=0; [ \"$c\" = 141 ] && c=0; }",
    );
    format!(
        "if [ -d {path} ]; then\n{search}\nfi\n{}",
        last_matches(None, &format!("grep {options} -- {path}"), lines)
    )
}

/// `--ls`: a file's own line, or a directory's entries down to `--depth` levels sorted by name,
/// as `MODE USER:GROUP BYTES YYYY-MM-DD HH:MM NAME [-> TARGET]`. GNU stat quotes names unless
/// QUOTING_STYLE says otherwise; BusyBox quotes only a link and its target, which sed undoes.
fn ls(args: &ReadArgs, path: &str) -> String {
    let path = remote_path(path);
    let depth = args.depth.unwrap_or(1);
    let stat = "stat -c '%A %U:%G %s %y %N'";
    let command = format!(
        "export QUOTING_STYLE=literal\n\
         if [ -d {path} ]; then\n\
         CDPATH= cd -- {path} && find . -xdev -mindepth 1 -maxdepth {depth} -exec {stat} {{}} +\n\
         else {stat} -- {path}; fi"
    );
    let sed = r#"sed -E -e "s/ '(.*)' -> '(.*)'\$/ \1 -> \2/" -e 's/ ([0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}):[0-9.]+ [-+][0-9]{4} (\.\/)?/ \1 /'"#;
    let filters = [("e", sed), ("o", "LC_ALL=C sort -k 6")];
    unreadable(Some(&path), &["find", "stat"], &command, &filters, "0", "")
}

/// `--disk`: a line `MOUNT SIZE USED FREE USE% TYPE` for each filesystem, without those that
/// live in memory or the kernel and without a second mount of the same source, then the memory
/// and swap. `--disk=PATH`: the N biggest of PATH and the directories in it, on its filesystem.
fn disk(args: &ReadArgs, path: Option<&str>) -> String {
    let Some(path) = path else {
        let skip = "tmpfs|devtmpfs|overlay|squashfs|proc|sysfs|cgroup.*|devpts|efivarfs|ramfs|nsfs";
        let filter = format!(
            r#"awk '{HUMAN} NR > 1 && $2 !~ /^({skip})$/ && !seen[$1]++ {{ m = $7; for (i = 8; i <= NF; i++) m = m " " $i; print m, h($3), h($4), h($5), $6, $2 }}' &&
awk '{HUMAN} /^MemTotal:/ {{ t = $2 }} /^MemAvailable:/ {{ a = $2 }} /^SwapTotal:/ {{ st = $2 }} /^SwapFree:/ {{ sf = $2 }} END {{ printf "memory %s, %s used, %s available; swap %s, %s used\n", h(t), h(t - a), h(a), h(st), h(st - sf) }}' /proc/meminfo"#
        );
        return unreadable(None, &["df"], "df -PTk", &[("a", &filter)], "0", "");
    };
    let path = remote_path(path);
    // awk reads on past the first N, so sort ends by itself.
    let filter = format!(
        r#"awk '{HUMAN} NR <= {} {{ k = $1; sub(/^[0-9]+\t/, ""); print h(k), $0 }}'"#,
        args.lines()
    );
    let filters = [("o", "sort -rn"), ("a", filter.as_str())];
    // -H follows PATH when it is a link, as --ls does.
    let du = format!("du -H -x -k -d 1 -- {path}");
    unreadable(Some(&path), &["du"], &du, &filters, "0", "")
}

/// `--status`: for each unit a line from `systemctl show`, `UNIT ACTIVE (SUB) since TIME, pid
/// P, MEMORY, N restarts, LOAD` with the parts systemd knows and a LoadState other than
/// `loaded`, or `UNIT not-found`, then its last journal entries, indented. A unit that is
/// inactive, failed, deactivating, restarting after a failure or not found is down: the script
/// prints `kit: not active: a, b` last and exits 4, or 1 when systemctl or journalctl failed.
fn status(args: &ReadArgs) -> String {
    let units: Vec<String> = args.status.iter().map(|unit| quote(unit)).collect();
    let units = units.join(" ");
    let user = if args.user { " --user" } else { "" };
    let properties = "LoadState,ActiveState,SubState,ActiveEnterTimestamp,InactiveEnterTimestamp,\
                      MainPID,MemoryCurrent,NRestarts";
    // systemctl prints a block of KEY=VALUE lines for each unit, in order, with an empty line
    // between them; awk turns each into `CODE STATE...`, CODE 0 for up, 1 for down and 3 for a
    // unit not found. systemd prints `[not set]` for a memory it does not count, older ones
    // 2^64 - 1. The time is the host's, without the day of the week.
    let state = format!(
        r#"awk '{HUMAN} BEGIN {{ RS = ""; FS = "\n" }}
{{ split("", v); for (i = 1; i <= NF; i++) {{ k = $i; sub(/=.*/, "", k); v[k] = substr($i, length(k) + 2) }}
a = v["ActiveState"]; s = v["SubState"]; load = v["LoadState"]
down = (a ~ /^(inactive|failed|deactivating)?$/) || (a == "activating" && s == "auto-restart")
if (load == "not-found" && a ~ /^(inactive)?$/) {{ print 3, "not-found"; next }}
line = a " (" s ")"
t = a == "inactive" || a == "failed" ? v["InactiveEnterTimestamp"] : a == "active" || a == "reloading" ? v["ActiveEnterTimestamp"] : ""
sub(/^[A-Z][a-z][a-z] /, "", t)
if (t != "" && t != "n/a") line = line " since " t
if (v["MainPID"] + 0 > 0) line = line ", pid " v["MainPID"]
m = v["MemoryCurrent"]; if (m ~ /^[0-9]+$/ && length(m) < 19) line = line ", " h(m / 1024)
r = v["NRestarts"]; if (r != "") line = line ", " r (r == 1 ? " restart" : " restarts")
if (load == "not-found") line = line " (unit file gone)"
else if (load != "loaded") line = line ", " load
print (down ? 1 : 0), line }}'"#
    );
    // One systemctl call fails for all units when one name is invalid, such as a template's
    // `x@.service`; then each unit gets a call of its own, and code 2 marks the unit whose call
    // failed after its error. The loop reads awk's lines from a here-document, which
    // journalctl must not read, so it gets /dev/null.
    let journal = journalctl(args, "\"$u\"");
    format!(
        "show() {{ systemctl{user} show --no-pager -p {properties} -- \"$@\"; }}\n\
         state() {{ printf '%s\\n' \"$1\" | {state}; }}\n\
         if p=$(show {units} 2>/dev/null); then\n\
         r=$(state \"$p\") || exit 1\n\
         else\n\
         r=\n\
         for u in {units}; do\n\
         if p=$(show \"$u\"); then x=$(state \"$p\") || exit 1; else x=2; fi\n\
         r=\"$r$x\n\"\n\
         done\n\
         fi\n\
         down= err=\n\
         for u in {units}; do\n\
         IFS=' ' read -r c x || {{ err=1; break; }}\n\
         [ \"$c\" = 2 ] && {{ err=1; continue; }}\n\
         printf '%s %s\\n' \"$u\" \"$x\"\n\
         case $c in 1|3) down=\"$down${{down:+, }}$u\" ;; esac\n\
         [ \"$c\" = 3 ] && continue\n\
         j=$({journal} -n {} </dev/null 2>&1) || err=1\n\
         [ -z \"$j\" ] || printf '%s\\n' \"$j\" | awk '/{BOOT}/ {{ next }} {{ print \"  \" $0 }}'\n\
         done <<EOF\n\
         $r\n\
         EOF\n\
         [ -z \"$down\" ] || echo \"kit: not active: $down\" >&2\n\
         [ -z \"$err\" ] || exit 1\n\
         [ -z \"$down\" ] || exit 4",
        args.lines()
    )
}

/// The awk program of `--ps` that drops kit's own shell and the processes it started. The rows
/// come busiest first, so a parent may come after its child, and awk reads them all before it
/// prints any.
const PS: &str = r#"awk -v me=$$ 'NR == 1 { print; next } { n++; row[n] = $0; up[$1] = $2 }
END { for (i = 1; i <= n; i++) { $0 = row[i]; p = $1
for (d = 0; d < 64 && p != "" && p != me; d++) p = up[p]
if (p != me) print row[i] } }'"#;

/// The awk statements of `--ps` that cut a row's command to 200 characters.
const PS_CUT: &str = "match($0, /^ *[0-9]+ +[0-9]+ +[^ ]+ +[^ ]+ +[^ ]+ +[^ ]+ /); $0 = substr($0, 1, RLENGTH + 200); ";

/// `--ps` and `--containers`: the header and the first N rows of `command`'s table, after
/// `prepare` and with `--grep` the rows that grep matches, each passed through the awk
/// statements `cut`, then `(M more; the first N shown)`.
fn rows(args: &ReadArgs, prepare: Option<&str>, cut: &str, command: &str) -> String {
    let lines = args.lines();
    let mut stages = vec![("p", command.to_string())];
    if let Some(prepare) = prepare {
        stages.push(("a", prepare.to_string()));
    }
    if let Some(options) = grep(args) {
        stages.push(("g", format!("IFS= read -r h && printf '%s\\n' \"$h\"\ngrep {options}")));
    }
    stages.push((
        "n",
        format!(
            r#"awk 'NR == 1 {{ print; next }} ++k <= {lines} {{ {cut}print; next }} {{ more++ }} END {{ if (more) print "(" more " more; the first {lines} shown)" }}'"#
        ),
    ));
    let stages: Vec<(&str, &str)> =
        stages.iter().map(|(name, command)| (*name, command.as_str())).collect();
    // Last stage first: a stage that fails kills the one before it with SIGPIPE. grep's 1 (no
    // row matched) is no failure.
    let codes: String = stages.iter().rev().map(|(name, _)| format!(" \"${name}\"")).collect();
    format!(
        "{}case $g in 1) g=0 ;; esac\n\
         for x in{codes}; do [ \"$x\" = 0 ] || exit ${{x:-1}}; done\n\
         exit 0",
        pipeline(&stages, "")
    )
}

/// What kit runs on a host: the input it feeds to `interpreter` through stdin.
struct Job {
    host: String,
    /// The local script of `kit ssh run`.
    script: Option<PathBuf>,
    /// The commands `kit ssh read` built, or the PROGRAM and arguments of `kit ssh run`.
    command: Option<String>,
    /// The `--dir` of `kit ssh run`.
    dir: Option<String>,
    interpreter: String,
    input: Vec<u8>,
    write: bool,
    sudo: bool,
    timeout: u64,
    lines: u64,
    /// Whether to add a note when the host's output holds a remote kit failure pointer (`ssh run`
    /// only, never `ssh read`, whose logs may quote past lines).
    relay_pointer: bool,
}

/// The script or command exited with a code other than 0 and 255.
#[derive(Debug)]
struct Exited {
    host: String,
    what: &'static str,
    code: i32,
    /// The last line of the output, which a read's command can end with its own message.
    last: Option<String>,
}

impl std::fmt::Display for Exited {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}: the {} exited with {}", self.host, self.what, self.code)
    }
}

impl std::error::Error for Exited {}

/// The exit of a script or command that `execute` failed for.
fn exited(error: &anyhow::Error) -> Option<&Exited> {
    error.downcast_ref::<Exited>()
}

/// The `kit [--project P] issue file --repo REPO --last ID` command from a kit failure pointer
/// `line` (printed by `output::report`), matched via `output::FILE_POINTER`.
fn pointer_command(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("kit: ")?;
    let start = rest.find(": kit ")? + 2;
    let command = &rest[start..];
    let pointer = command.find(crate::output::FILE_POINTER)?;
    let after_repo = &command[pointer + crate::output::FILE_POINTER.len()..];
    let repo_len = after_repo.find(' ')?;
    if repo_len == 0 {
        return None;
    }
    let after_last = after_repo[repo_len..].strip_prefix(" --last ")?;
    let id_len = after_last.find(' ').unwrap_or(after_last.len());
    let id = &after_last[..id_len];
    if id.len() != 8 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let end = pointer + crate::output::FILE_POINTER.len() + repo_len + " --last ".len() + id_len;
    Some(&command[..end])
}

/// The command that files the entry a remote kit's pointer `line` names: `kit ssh run` on
/// `host` with the call's `--dir` and `--sudo`, so it reads that user's journal of that
/// project, around the pointer's `kit [--project P] issue file --repo REPO --last ID`.
fn relayed(line: &str, host: &str, dir: Option<&str>, sudo: bool) -> Option<String> {
    let file = pointer_command(line)?;
    let dir = dir.map(|dir| format!(" --dir {}", crate::shell::word(dir))).unwrap_or_default();
    let sudo = if sudo { " --sudo" } else { "" };
    Some(format!("kit ssh run {}{dir}{sudo} -- {file}", crate::shell::word(host)))
}

/// The stderr note printed after `kit ssh run` when the remote output includes a remote kit
/// failure pointer, telling the caller how to file that ID on `host`.
fn remote_pointer_note(
    shown: &[String],
    host: &str,
    dir: Option<&str>,
    sudo: bool,
) -> Option<String> {
    let command = shown.iter().rev().find_map(|line| relayed(line, host, dir, sudo))?;
    Some(format!(
        "kit: that ID is in {host}'s kit journal, not this machine's; file it there: {command}"
    ))
}

/// Runs the job over ssh, saves its output to `--out` or a new log, prints the output's first
/// and last lines and a summary, and fails unless the job exited 0.
fn execute(ctx: &Ctx, job: Job, out: Option<&Path>) -> Result<()> {
    let what = if job.script.is_some() { "script" } else { "command" };
    let timeout = Duration::from_secs(job.timeout);
    deadline(timeout)?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    // Without --out, a new log named by the host and the local time.
    let write = if job.write { "-write" } else { "" };
    let sudo = if job.sudo { "-sudo" } else { "" };
    let stem = format!("{}-{}{write}{sudo}", words(&job.host), stamp(false));
    // ssh runs in a group of its own, so kit catches the signals and stops ssh's group itself.
    // Caught from before open_out, so a signal until ssh starts leaves no empty --out.
    let signals = process::Signals::catch();
    let (path, file, unstarted) = open_out(ctx.project.as_ref(), out, "ssh", &stem)?;
    // The ssh of a read whose kit was killed: on Linux it died with kit and only its pidfile is
    // left; on the Mac it still runs.
    process::stop_orphan_leaders(PREFIX)?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let start = Instant::now();
    let deadline = deadline(timeout)?;
    let mut unstarted = Some(unstarted);
    // A connection that failed before the command started: the log holds only ssh's lines. A
    // read is tried once more, its log anew; a write runs once, as its script's own output may
    // look like ssh's.
    let (finished, refusal) = retry_refused(!job.write, deadline, |retried| {
        if retried {
            file.set_len(0)?;
            std::io::Seek::rewind(&mut &file)?;
        }
        let mut command = Process::new(&ssh);
        command
            .args(ssh_args(&[], &job.host, &job.interpreter))
            .stdin(Stdio::piped())
            .stdout(file.try_clone()?)
            .stderr(file.try_clone()?);
        // ssh started: what it writes stays, also when its pidfile cannot be written.
        let (mut child, key) = spawn_ssh(&mut command, !job.write, &path, || {
            if let Some(unstarted) = unstarted.take() {
                unstarted.keep();
            }
        })?;
        let pid = child.id() as libc::pid_t;
        let mut stdin = child.stdin.take().context("ssh without stdin")?;
        // A script larger than the pipe would block until the host reads it.
        let input = job.input.clone();
        let writer = thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        // On a timeout or signal finish kills ssh's whole group at once, a ProxyCommand with
        // it, before it reaps ssh, whose pid names the group until then. An ssh that exits by
        // itself leaves its group alone: a ControlMaster it started still uses the
        // ProxyCommand.
        let finished = process::finish(&mut child, start, deadline, Stop::Kill);
        let forgotten = key.map_or(Ok(()), |key| process::forget(&key, pid));
        let _ = writer.join();
        let exited =
            matches!(&finished, Ok((End::Exited, status, _)) if status.code() == Some(255));
        if exited && refused_log(&path) {
            forgotten?;
            return Ok(((finished, Ok(())), true));
        }
        Ok(((finished, forgotten), false))
    })?;
    let (finished, forgotten) = finished;
    let (status, seconds) = settle(&path, signals, finished)?;
    forgotten?;
    let capped = read_capped(&path, job.lines, None, true)?;
    let (lines, shown) = (capped.lines, capped.shown());
    let outcome = Outcome {
        host: job.host,
        script: job.script,
        command: job.command,
        dir: job.dir,
        interpreter: job.interpreter,
        write: job.write,
        sudo: job.sudo,
        exit: status.and_then(|status| status.code()),
        timed_out: status.is_none(),
        seconds,
        bytes: fs::metadata(&path).map_or(0, |meta| meta.len()),
        output: path,
        lines,
        shown,
    };
    if ctx.json {
        print_json(&outcome)?;
    } else {
        for line in &outcome.shown {
            println!("{line}");
        }
        let mode = if outcome.write { "write" } else { "read" };
        let mode = if outcome.sudo { format!("{mode} sudo") } else { mode.to_string() };
        let ended = ended(status, seconds, job.timeout);
        let ended = if status.is_none() { format!("ssh {ended}") } else { ended };
        println!(
            "{} {mode} {ended}: {} lines, {} in {}",
            outcome.host,
            outcome.lines,
            size(outcome.bytes),
            outcome.output.display()
        );
    }
    // A remote kit's pointer names an entry of the host's journal, which kit here cannot read:
    // the note files it there, as the same user in the same directory, written straight to
    // stderr so the filing hint stays out of this machine's journal.
    if job.relay_pointer
        && let Some(note) =
            remote_pointer_note(&outcome.shown, &outcome.host, outcome.dir.as_deref(), outcome.sudo)
    {
        let _ = writeln!(std::io::stderr(), "{note}");
    }
    if let Some(error) = refusal.error(&outcome.host).filter(|_| outcome.exit == Some(255)) {
        return Err(error);
    }
    match (status, outcome.exit) {
        (_, Some(0)) => Ok(()),
        (None, _) => bail!(
            "{}: ssh stopped after {}s; the {what} may still be running on the host",
            outcome.host,
            job.timeout
        ),
        (_, Some(255)) => {
            bail!(
                "{}: ssh exited with 255: no connection or login, or the {what}'s 255",
                outcome.host
            )
        }
        (_, Some(code)) => {
            let last = outcome.shown.last().cloned();
            Err(Exited { host: outcome.host, what, code, last }.into())
        }
        (Some(status), None) => bail!("{}: ssh {}", outcome.host, signalled(status)),
    }
}

/// Whether the log of `execute` holds only the lines of an ssh whose connection failed before
/// the command started (see `refused`).
fn refused_log(path: &Path) -> bool {
    let mut text = Vec::new();
    let read = File::open(path).and_then(|file| file.take(1 << 16).read_to_end(&mut text));
    read.is_ok() && text.len() < 1 << 16 && refused(255, &text)
}

/// Starts `command`, an ssh, in a process group of its own, and runs `spawned` once it has
/// started. BatchMode fails at once where ssh would ask for a password or a new host key; the
/// group lets kit stop ssh together with a ProxyCommand it started, and on Linux ssh dies with
/// kit. A `read` gets a pidfile `ssh-<kit pid>-<ssh pid>` naming `log`, so the next kit ssh
/// call stops an ssh this kit left: on the Mac ssh outlives a kit killed with SIGKILL. A write
/// gets none, so no later call stops it. Returns ssh and its pidfile's name.
fn spawn_ssh(
    command: &mut Process,
    read: bool,
    log: &Path,
    spawned: impl FnOnce(),
) -> Result<(std::process::Child, Option<String>)> {
    process::own_group(command);
    let mut child = command.spawn().context("starting ssh")?;
    spawned();
    // With ssh's pid, so a later kit that gets this kit's pid writes another pidfile.
    let pid = child.id() as libc::pid_t;
    let key = read.then(|| format!("{PREFIX}{}-{pid}", std::process::id()));
    if let Some(key) = &key {
        let all: Vec<String> = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let cwd = std::env::current_dir().unwrap_or_default();
        if let Err(error) = process::register(key, pid, &all, &cwd, log, None) {
            // register killed the group.
            let _ = child.wait();
            return Err(error);
        }
    }
    Ok((child, key))
}

/// What `call` got back from ssh.
pub(crate) struct Answer {
    /// ssh's exit code: the remote command's, or 255 when ssh could not connect or log in.
    pub(crate) code: i32,
    status: std::process::ExitStatus,
    /// With stderr when merged, then the last MiB.
    pub(crate) stdout: Vec<u8>,
    /// Empty when stderr went with stdout; the first MiB.
    pub(crate) stderr: Vec<u8>,
    seconds: f64,
    /// Whether the connection failed before the command started (`retry_refused`).
    pub(crate) refusal: Refusal,
    merged: bool,
}

impl Answer {
    /// The connection failed before the remote command started (see `refused`): judged by
    /// the merged output, or by ssh's stderr when nothing came on stdout.
    fn refused(&self) -> bool {
        match self.merged {
            true => refused(self.code, &self.stdout),
            false => self.stdout.is_empty() && refused(self.code, &self.stderr),
        }
    }
}

/// The stdin of the ssh of `call` and `sh`, given anew to a retry.
pub(crate) enum Input<'a> {
    Null,
    /// The commands of `sh -s` (see `bytes_input`).
    Sh(&'a [u8]),
    /// A file, read from its start.
    File(&'a File),
}

impl Input<'_> {
    fn stdio(&self) -> Result<Stdio> {
        Ok(match self {
            Input::Null => Stdio::null(),
            Input::Sh(command) => bytes_input(command)?,
            Input::File(file) => {
                let mut file = file.try_clone()?;
                std::io::Seek::rewind(&mut file)?;
                Stdio::from(file)
            }
        })
    }
}

/// Runs `command` on `host` over ssh with `input` on its stdin, and returns what it printed.
/// stdout and stderr go to unlinked files, or one file when `merge`, rather than pipes: a
/// ControlMaster that ssh starts keeps its stderr open. A `read` stops the ssh that a killed
/// kit left first and gets a pidfile (see `spawn_ssh`). A timeout or a signal kills ssh's group;
/// a timeout's error is `AT: ssh stopped after Ns` followed by `note`.
#[allow(clippy::too_many_arguments, reason = "the options of one ssh call")]
pub(crate) fn call(
    ssh: &Path,
    host: &str,
    at: &str,
    command: &str,
    input: Input,
    merge: bool,
    read: bool,
    timeout: u64,
    note: &str,
) -> Result<Answer> {
    let limit = Duration::from_secs(timeout);
    if read {
        sweep()?;
    }
    // A read is tried once more after a refusal; a call that may write runs once.
    let (retry, stop) = (read, Stop::Kill);
    let answer = exchange(ssh, host, &[], command, input, merge, read, retry, limit, stop)?;
    let answer =
        answer.ok_or_else(|| anyhow::anyhow!("{at}: ssh stopped after {timeout}s{note}"))?;
    if answer.status.code().is_none() {
        bail!("{at}: ssh {}", signalled(answer.status));
    }
    Ok(answer)
}

/// `call` with `options` before the host, its time `limit` and how a timeout or a signal stops
/// ssh, without the sweep: a `read` gets a pidfile; None when the limit passed. An ssh killed
/// by a signal kit did not send has a `status` without a code, and `code` -1. A connection
/// that failed before the command started (`refused`) is tried once more within the limit when
/// `retry` allows (`retry_refused`); `refusal` says how that went.
#[allow(clippy::too_many_arguments, reason = "the options of one ssh call")]
fn exchange(
    ssh: &Path,
    host: &str,
    options: &[String],
    command: &str,
    input: Input,
    merge: bool,
    read: bool,
    retry: bool,
    limit: Duration,
    stop: Stop,
) -> Result<Option<Answer>> {
    let end = deadline(limit)?;
    let (answer, refusal) = retry_refused(retry, end, |retried| {
        let limit = if retried { end.saturating_duration_since(Instant::now()) } else { limit };
        let stdin = input.stdio()?;
        let answer = exchange_once(ssh, host, options, command, stdin, merge, read, limit, stop)?;
        let refused = answer.as_ref().is_some_and(Answer::refused);
        Ok((answer, refused))
    })?;
    Ok(answer.map(|answer| Answer { refusal, ..answer }))
}

/// One try of `exchange`.
#[allow(clippy::too_many_arguments, reason = "the options of one ssh call")]
fn exchange_once(
    ssh: &Path,
    host: &str,
    options: &[String],
    command: &str,
    input: Stdio,
    merge: bool,
    read: bool,
    limit: Duration,
    stop: Stop,
) -> Result<Option<Answer>> {
    let dir = std::env::temp_dir();
    let mut streams = Vec::new();
    for _ in 0..if merge { 1 } else { 2 } {
        let (path, file) = crate::img::temp_file(&dir)?;
        let reader = fs::File::open(&path);
        fs::remove_file(&path)?;
        streams.push((reader.with_context(|| format!("reading {}", path.display()))?, file, path));
    }
    let signals = process::Signals::catch();
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let begin = Instant::now();
    let deadline = deadline(limit)?;
    let errors = match streams.get(1) {
        Some((_, file, _)) => file.try_clone()?,
        None => streams[0].1.try_clone()?,
    };
    let mut ssh = Process::new(ssh);
    ssh.args(ssh_args(options, host, command))
        .stdin(input)
        .stdout(streams[0].1.try_clone()?)
        .stderr(errors);
    let (mut child, key) = spawn_ssh(&mut ssh, read, &streams[0].2, || {})?;
    let pid = child.id() as libc::pid_t;
    let finished = process::finish(&mut child, begin, deadline, stop);
    let forgotten = key.map_or(Ok(()), |key| process::forget(&key, pid));
    drop(signals);
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let (end, status, seconds) = finished?;
    forgotten?;
    if matches!(end, End::TimedOut) {
        return Ok(None);
    }
    // Merged output, as put's, is a few lines unless the host floods it: its last MiB, which
    // holds the result line and the last error.
    if merge {
        let length = streams[0].0.metadata()?.len();
        std::io::Seek::seek(
            &mut streams[0].0,
            std::io::SeekFrom::Start(length.saturating_sub(1 << 20)),
        )?;
    }
    let mut stdout = Vec::new();
    streams[0].0.read_to_end(&mut stdout)?;
    let mut stderr = Vec::new();
    if let Some((reader, ..)) = streams.get_mut(1) {
        reader.take(1 << 20).read_to_end(&mut stderr)?;
    }
    let code = status.code().unwrap_or(-1);
    let (refusal, merged) = (Refusal::No, merge);
    Ok(Some(Answer { code, status, stdout, stderr, seconds, refusal, merged }))
}

/// The remote command that reads the script from stdin: `python3 -` for a python or python3
/// shebang or a `.py` file without a shebang, `bash -O extglob -s` for a bash or sh shebang or
/// none, with the shebang's options before the `-` or `-s` (`#!/bin/bash -e` runs
/// `bash -O extglob -e -s`). bash parses the script whole, before a `shopt -s extglob` in it
/// runs, so kit turns extglob on itself.
fn interpreter(path: &Path, script: &[u8]) -> Result<String> {
    let first = script.split(|&byte| byte == b'\n').next().unwrap_or_default();
    let first = String::from_utf8_lossy(first);
    let Some(shebang) = first.strip_prefix("#!") else {
        let python = path.extension().is_some_and(|extension| extension == "py");
        return Ok(if python { "python3 -" } else { "bash -O extglob -s" }.to_string());
    };
    let mut words = shebang.split_whitespace();
    let mut program = words.next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
    if program == "env" {
        program = words.find(|word| !word.starts_with('-')).unwrap_or_default();
    }
    let (program, last) = match program {
        // A python2 script would run with python3, unnoticed until it fails.
        _ if program.starts_with("python") && !program.starts_with("python2") => ("python3", "-"),
        "bash" | "sh" => ("bash -O extglob", "-s"),
        _ => {
            return Err(usage(format!(
                "{}: runs {shebang:?}; kit runs bash and python3",
                path.display()
            )));
        }
    };
    // The remote shell parses the command, so an option must be a plain word. `-` and `--`
    // end the options, which the `-` or `-s` after them does.
    let plain =
        |word: &str| word.chars().all(|c| c.is_ascii_alphanumeric() || "-_.,=+/:".contains(c));
    let options: Vec<&str> = words.filter(|word| !matches!(*word, "-" | "--")).collect();
    if let Some(word) = options.iter().find(|word| !plain(word)) {
        return Err(usage(format!(
            "{}: shebang option {word:?} is not a plain word",
            path.display()
        )));
    }
    Ok([program].into_iter().chain(options).chain([last]).collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::{pointer_command, refused, relayed, remote_pointer_note};

    /// kit retries only a connection that failed before the remote command started: never after
    /// the command printed, nor on a drop that may end a running session. Each case is ssh's
    /// stderr and whether it qualifies, ssh's own lines and those through box's
    /// `ProxyCommand nc -X 5`.
    #[test]
    fn retries_only_a_connection_that_never_started() {
        let cases: [(i32, &str, bool); 7] = [
            (
                255,
                "kex_exchange_identification: read: Connection reset by peer\n\
                 Connection reset by 10.0.0.1 port 22\n",
                true,
            ),
            (255, "ssh: connect to host box port 22: Connection refused\n", true),
            (
                255,
                "nc: connection failed, SOCKSv5 error: Connection refused\n\
                 kex_exchange_identification: Connection closed by remote host\n\
                 Connection closed by UNKNOWN port 65535\n",
                true,
            ),
            (
                255,
                "Connection timed out during banner exchange\n\
                 Connection to UNKNOWN port 65535 timed out\n",
                true,
            ),
            (1, "ssh: connect to host box port 22: Connection refused\n", false),
            (255, "Connection reset by 10.0.0.1 port 22\n", false),
            (255, "started\nssh: connect to host box port 22: No route to host\n", false),
        ];
        for (code, stderr, expected) in cases {
            assert_eq!(refused(code, stderr.as_bytes()), expected, "{code} {stderr:?}");
        }
    }

    #[test]
    fn remote_pointer_note_wraps_remote_kit_pointer_with_host_dir_sudo_and_project() {
        let lacking = r#"kit: if kit lacks what you needed, file it: kit issue file --repo owner/toolkit --last 1a2b3c4d --title "…" --body "…""#;
        assert_eq!(
            relayed(lacking, "web", None, false).as_deref(),
            Some("kit ssh run web -- kit issue file --repo owner/toolkit --last 1a2b3c4d")
        );

        let bug_with_project = r#"kit: this is a bug in kit; file it: kit --project /srv/acme issue file --repo owner/toolkit --last deadbeef --title "…" --body "…""#;
        assert_eq!(
            relayed(bug_with_project, "web", Some("/srv/acme"), true).as_deref(),
            Some(
                "kit ssh run web --dir /srv/acme --sudo -- kit --project /srv/acme issue file --repo owner/toolkit --last deadbeef"
            )
        );

        // Quoted `--project` and `--dir` with spaces, plus `USER@HOST`.
        let quoted_project = r#"kit: this is a bug in kit; file it: kit --project '/srv/my app' issue file --repo toolkit --last 0123abcd --title "…" --body "…""#;
        assert_eq!(
            relayed(quoted_project, "deploy@web.example.com", Some("/srv/my app"), false)
                .as_deref(),
            Some(
                "kit ssh run deploy@web.example.com --dir '/srv/my app' -- kit --project '/srv/my app' issue file --repo toolkit --last 0123abcd"
            )
        );

        // Picks the latest pointer in shown lines and builds the full note.
        let shown = vec!["some output".to_owned(), lacking.to_owned(), bug_with_project.to_owned()];
        assert_eq!(
            remote_pointer_note(&shown, "web", Some("/srv/acme"), true).as_deref(),
            Some(
                "kit: that ID is in web's kit journal, not this machine's; file it there: \
                 kit ssh run web --dir /srv/acme --sudo -- kit --project /srv/acme issue file --repo owner/toolkit --last deadbeef"
            )
        );

        // Non-pointers, truncated IDs and bad hex IDs produce no note.
        for non_pointer in [
            "kit: warning: something went wrong",
            "kit: see kit skill issue",
            r#"plain text: kit issue file --repo owner/toolkit --last 1a2b3c4d --title "…""#,
            r#"kit: this is a bug in kit; file it: kit issue file --repo owner/toolkit --last 1a2b"#,
            r#"kit: this is a bug in kit; file it: kit issue file --repo owner/toolkit --last nothex12 --title "…""#,
            r#"kit: this is a bug in kit; file it: kit issue file --repo  --last 1a2b3c4d --title "…""#,
        ] {
            assert_eq!(pointer_command(non_pointer), None, "{non_pointer}");
        }
        assert_eq!(remote_pointer_note(&["plain output".to_owned()], "web", None, false), None);
    }
}
