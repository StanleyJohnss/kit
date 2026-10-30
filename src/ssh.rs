//! `kit ssh run`: runs a local bash or Python script on a host over ssh, feeding it through
//! stdin, saves the whole output to a file and prints its first and last lines. `--write`
//! marks a run that changes the host, so a reader of the command line can tell it from a read.
//! `kit ssh read`: reads a unit's journal, a container's log or a file on a host the same way,
//! with a remote command kit builds and quotes itself.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::Stop;
use crate::project::{stamp, words};
use crate::shell::quote;
use crate::{process, tools};

/// The start of the names of the pidfiles of reads' ssh, `ssh-<kit pid>-<ssh pid>`.
const PREFIX: &str = "ssh-";

#[derive(clap::Subcommand)]
pub enum Command {
    /// Run a bash or Python script on a host and save its output; reads unless --write.
    Run(RunArgs),
    /// Print the last lines of a unit's journal, a docker container's log or a file on a host.
    Read(ReadArgs),
}

#[derive(clap::Args)]
pub struct RunArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// The script: Python for a python or python3 shebang, or a .py file without a shebang;
    /// bash otherwise.
    script: PathBuf,
    /// Save the output to this file [default: ssh/ALIAS-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Lines of output to print: the first half and the last half.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(2..))]
    lines: u64,
    /// The script changes the host. Without it the run declares it only reads.
    #[arg(long)]
    write: bool,
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("source").required(true).args(["unit", "container", "file"]))]
pub struct ReadArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// Read this systemd unit's journal.
    #[arg(long, value_name = "UNIT")]
    unit: Option<String>,
    /// The unit is the ssh user's own (journalctl --user).
    #[arg(long, requires = "unit")]
    user: bool,
    /// Read this docker container's log, stdout and stderr.
    #[arg(long, value_name = "NAME")]
    container: Option<String>,
    /// Read this file; a relative path or one starting with ~/ is in the home directory.
    #[arg(long, value_name = "PATH")]
    file: Option<String>,
    /// Lines from this time: 15m, 2h, 1d ago, or YYYY-MM-DD[ HH:MM[:SS]] on the host's clock.
    #[arg(long, value_name = "TIME", value_parser = parse_time, conflicts_with = "file")]
    since: Option<Time>,
    /// Lines before this time, in the same forms as --since.
    #[arg(long, value_name = "TIME", value_parser = parse_time, conflicts_with = "file")]
    until: Option<Time>,
    /// Keep the lines that match this regular expression: extended for grep, PCRE for a journal.
    #[arg(long, value_name = "REGEX")]
    grep: Option<String>,
    /// Match --grep regardless of case.
    #[arg(short = 'i', long, requires = "grep")]
    ignore_case: bool,
    /// Keep the last N lines, after --grep; entries for a journal.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..=10_000))]
    lines: u64,
    /// Save the output to this file [default: ssh/ALIAS-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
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
    /// The commands `kit ssh read` ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    interpreter: String,
    write: bool,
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
    }
}

/// A host ssh takes as one: not empty, no leading `-` that it would read as an option, no
/// whitespace.
pub fn host_name(host: &str) -> bool {
    !host.is_empty() && !host.starts_with('-') && !host.contains(char::is_whitespace)
}

fn run_script(ctx: &Ctx, args: RunArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    let script = fs::read(&args.script)
        .map_err(|error| usage(format!("{}: {error}", args.script.display())))?;
    let interpreter = interpreter(&args.script, &script)?;
    let script = if interpreter.starts_with("bash") {
        // bash parses a group whole before it runs any of it, so a command in the script that
        // reads stdin cannot eat the lines after it, and a script cut short in transfer is a
        // syntax error rather than run in part. `{ ` with no newline keeps the line numbers in
        // bash's errors and `$LINENO`, and turns a shebang into a comment.
        [b"{ ", &script[..], b"\n}\n"].concat()
    } else {
        script
    };
    let out = args.out.clone();
    let job = Job {
        host: args.alias,
        script: Some(args.script),
        command: None,
        interpreter,
        input: script,
        write: args.write,
        timeout: args.timeout,
        lines: args.lines,
    };
    execute(ctx, job, out.as_deref())
}

fn read(ctx: &Ctx, args: ReadArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    let named = [("--unit", &args.unit), ("--container", &args.container), ("--file", &args.file)];
    if let Some((flag, _)) = named.iter().find(|(_, value)| value.as_deref() == Some("")) {
        return Err(usage(format!("{flag}: empty")));
    }
    let command = remote_command(&args);
    let out = args.out.clone();
    let job = Job {
        host: args.alias,
        script: None,
        input: [b"{ ", command.as_bytes(), b"\n}\n"].concat(),
        command: Some(command),
        interpreter: "sh -s".to_string(),
        write: false,
        timeout: args.timeout,
        // Room for a journal's boot lines and the errors the host prints besides the N lines.
        lines: args.lines + 20,
    };
    execute(ctx, job, out.as_deref())
}

/// The POSIX sh commands that print the last lines, so a host without bash, such as Alpine's
/// BusyBox, runs them too: every value from the arguments is one quoted word, so the host's
/// shell reads it back as it was given. A filter that matches nothing exits 0; an error, such
/// as a missing file or container or a bad pattern, keeps its code.
fn remote_command(args: &ReadArgs) -> String {
    match (&args.unit, &args.container, &args.file) {
        (Some(unit), _, _) => journal(args, unit),
        (_, Some(name), _) => container(args, name),
        (_, _, Some(path)) => file(args, path),
        (None, None, None) => unreachable!("clap requires --unit, --container or --file"),
    }
}

/// `grep -E [-i] -e REGEX` for `--grep`.
fn grep(args: &ReadArgs) -> Option<String> {
    let case = if args.ignore_case { " -i" } else { "" };
    let pattern = args.grep.as_deref()?;
    Some(format!("grep -E{case} -e {}", quote(pattern)))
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
/// kills the source with SIGPIPE. POSIX sh has no `pipefail`, so each stage writes its code,
/// tagged `p`, `g` or `t`, to fd 3, which `$( )` reads, while tail writes to the output
/// through fd 4.
fn last_matches(source: Option<&str>, grep: &str, lines: u64) -> String {
    let source = source.map_or(String::new(), |source| format!("{{ {source}; echo p$? >&3; }} | "));
    format!(
        "exec 4>&1\n\
         s=$( {{ {source}{{ {grep}; echo g$? >&3; }} | {{ tail -n {lines}; echo t$? >&3; }} >&4; }} 3>&1 )\n\
         g= p= t=\n\
         for x in $s; do\n\
         case $x in g0|g1|p0|t0) ;; g*) g=${{x#g}} ;; p*) p=${{x#p}} ;; t*) t=${{x#t}} ;; esac\n\
         done\n\
         exit ${{g:-${{p:-${{t:-0}}}}}}"
    )
}

/// `--unit`: the unit's journal through journalctl.
fn journal(args: &ReadArgs, unit: &str) -> String {
    let lines = args.lines;
    let user = if args.user { " --user" } else { "" };
    let since = times(args, Time::journal);
    let journal = format!("journalctl --no-pager -o short-iso{user} --unit={}{since}", quote(unit));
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
         printf '%s\\n' \"$out\" | awk '/^-- (Boot [0-9a-f]+|Reboot) --$/ {{ next }} \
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
    let lines = args.lines;
    let name = quote(name);
    let since = times(args, Time::docker);
    let Some(grep) = grep(args) else {
        return format!("docker logs --timestamps --tail {lines}{since} -- {name} 2>&1");
    };
    // grep would filter out docker's own error for a missing container.
    let logs = format!("docker logs --timestamps{since} -- {name} 2>&1");
    format!(
        "docker inspect --type container --format . -- {name} >/dev/null || exit\n{}",
        last_matches(Some(&logs), &grep, lines)
    )
}

/// `--file`: the file's last lines through tail.
fn file(args: &ReadArgs, path: &str) -> String {
    let lines = args.lines;
    // The local shell expands an unquoted ~ to the local home; a quoted one is the host's.
    let path = match path.strip_prefix('~') {
        Some("") => "\"$HOME\"".to_string(),
        Some(rest) if rest.starts_with('/') => format!("\"$HOME\"{}", quote(rest)),
        _ => quote(path),
    };
    match grep(args) {
        Some(grep) => last_matches(None, &format!("{grep} -- {path}"), lines),
        None => format!("tail -n {lines} -- {path}"),
    }
}

/// What kit runs on a host: the input it feeds to `interpreter` through stdin.
struct Job {
    host: String,
    /// The local script of `kit ssh run`.
    script: Option<PathBuf>,
    /// The commands `kit ssh read` built.
    command: Option<String>,
    interpreter: String,
    input: Vec<u8>,
    write: bool,
    timeout: u64,
    lines: u64,
}

/// Runs the job over ssh, saves its output to `--out` or a new log, prints the output's first
/// and last lines and a summary, and fails unless the job exited 0.
fn execute(ctx: &Ctx, job: Job, out: Option<&Path>) -> Result<()> {
    let what = if job.script.is_some() { "script" } else { "command" };
    let timeout = Duration::from_secs(job.timeout);
    deadline(timeout)?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    // Without --out, a new log named by the host and the local time.
    let suffix = if job.write { "-write" } else { "" };
    let stem = format!("{}-{}{suffix}", words(&job.host), stamp(false));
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
    let errors = file.try_clone()?;
    // BatchMode fails at once where ssh would ask for a password or a new host key. The
    // process group lets kit stop ssh together with a ProxyCommand it started.
    let mut command = Process::new(ssh);
    command
        .args(["-o", "BatchMode=yes", "-T", "--", &job.host, &job.interpreter])
        .stdin(Stdio::piped())
        .stdout(file)
        .stderr(errors);
    // On Linux ssh dies with kit, and its ProxyCommand loses its connection.
    process::own_group(&mut command);
    let mut child = command.spawn().context("starting ssh")?;
    // ssh started: what it writes stays, also when its pidfile cannot be written.
    unstarted.keep();
    // A pidfile for a read, so the next kit ssh call stops an ssh this kit left: on the Mac ssh
    // outlives a kit killed with SIGKILL. A --write ssh gets none, so no later call stops it.
    // With ssh's pid, so a later kit that gets this kit's pid writes another pidfile.
    let pid = child.id() as libc::pid_t;
    let key = (!job.write).then(|| format!("{PREFIX}{}-{pid}", std::process::id()));
    if let Some(key) = &key {
        let all: Vec<String> = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let cwd = std::env::current_dir().unwrap_or_default();
        if let Err(error) = process::register(key, pid, &all, &cwd, &path, None) {
            // register killed the group.
            let _ = child.wait();
            return Err(error);
        }
    }
    let mut stdin = child.stdin.take().context("ssh without stdin")?;
    // A script larger than the pipe would block until the host reads it.
    let input = job.input;
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    // On a timeout or signal finish kills ssh's whole group at once, a ProxyCommand with it,
    // before it reaps ssh, whose pid names the group until then. An ssh that exits by itself
    // leaves its group alone: a ControlMaster it started still uses the ProxyCommand.
    let finished = process::finish(&mut child, start, deadline, Stop::Kill);
    let forgotten = key.map_or(Ok(()), |key| process::forget(&key, pid));
    let (status, seconds) = settle(&path, signals, finished)?;
    forgotten?;
    let _ = writer.join();
    let capped = read_capped(&path, job.lines, None)?;
    let (lines, shown) = (capped.lines, capped.shown());
    let outcome = Outcome {
        host: job.host,
        script: job.script,
        command: job.command,
        interpreter: job.interpreter,
        write: job.write,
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
        (_, Some(code)) => bail!("{}: the {what} exited with {code}", outcome.host),
        (Some(status), None) => bail!("{}: ssh {}", outcome.host, signalled(status)),
    }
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
