//! `kit ssh run`: runs a local bash or Python script on a host over ssh, feeding it through
//! stdin, saves the whole output to a file and prints its first and last lines. `--write`
//! marks a run that changes the host, so a reader of the command line can tell it from a read.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::output::{missing, print_json, short, size, usage};
use crate::project::{default_out, new_log, stamp, words};
use crate::{img, process, tools};

const POLL: Duration = Duration::from_millis(50);

#[derive(clap::Subcommand)]
pub enum Command {
    /// Run a bash or Python script on a host and save its output; reads unless --write.
    Run(RunArgs),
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
    let start = Instant::now();
    let deadline = start
        .checked_add(Duration::from_secs(job.timeout))
        .ok_or_else(|| usage(format!("--timeout {}: too long", job.timeout)))?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let (path, file) = open_out(ctx, &job, out)?;
    let errors = file.try_clone()?;
    // ssh runs in a group of its own, so kit catches the signals and stops ssh's group itself.
    let signals = process::Signals::catch();
    // BatchMode fails at once where ssh would ask for a password or a new host key. The
    // process group lets kit stop ssh together with a ProxyCommand it started.
    let mut command = Process::new(ssh);
    command
        .args(["-o", "BatchMode=yes", "-T", "--", &job.host, &job.interpreter])
        .stdin(Stdio::piped())
        .stdout(file)
        .stderr(errors)
        .process_group(0);
    // Out of kit's group, ssh would outlive a kit killed with SIGKILL, which kit cannot catch.
    // On Linux ssh dies with kit, and its ProxyCommand loses its connection. A kit killed
    // before prctl runs leaves the child reparented, so the child checks its parent and exits.
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // SAFETY: prctl, getppid and _exit are async-signal-safe and touch no memory.
        unsafe {
            command.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                if u32::try_from(libc::getppid()).ok() != Some(parent) {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().context("starting ssh")?;
    let mut stdin = child.stdin.take().context("ssh without stdin")?;
    // A script larger than the pipe would block until the host reads it.
    let input = job.input;
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        let signal = process::interrupted();
        if signal != 0 || Instant::now() >= deadline {
            // End the whole group before reaping the leader: until then its pid, which is the
            // group id, cannot be reused by an unrelated process.
            process::signal_group(i32::try_from(child.id())?, libc::SIGKILL);
            child.wait()?;
            if signal != 0 {
                interrupted(&path, signal);
            }
            break None;
        }
        thread::sleep(POLL);
    };
    // From here a signal stops kit at once, also while it reads a long log; one that came
    // before still counts.
    drop(signals);
    let signal = process::interrupted();
    if signal != 0 {
        interrupted(&path, signal);
    }
    let _ = writer.join();
    let seconds = start.elapsed().as_secs_f64();
    let (lines, shown) = read_capped(&path, job.lines)?;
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
        let ended = match (status, outcome.exit) {
            (None, _) => format!("ssh stopped after {}s", job.timeout),
            (_, Some(code)) => format!("exit {code} after {seconds:.1}s"),
            (Some(status), None) => format!("{} after {seconds:.1}s", signalled(status)),
        };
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

/// The output file: `--out`, replaced if it exists and is not a symbolic link, or a new file
/// named by the host and the local time in kit's output directory.
fn open_out(ctx: &Ctx, job: &Job, out: Option<&Path>) -> Result<(PathBuf, File)> {
    if let Some(path) = out {
        if path.is_dir() {
            return Err(usage(format!("--out {}: a directory, not a file", path.display())));
        }
        if job.script.as_ref().is_some_and(|script| img::same_file(path, script)) {
            return Err(usage(format!(
                "--out {}: the output would replace the script",
                path.display()
            )));
        }
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        // O_NOFOLLOW: through a link kit would empty the file it points to, wherever that is.
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|error| match error.raw_os_error() {
                Some(libc::ELOOP) => usage(format!("--out {}: a symbolic link", path.display())),
                _ => anyhow::Error::new(error).context(format!("writing {}", path.display())),
            })?;
        return Ok((path.to_path_buf(), file));
    }
    let dir = default_out(ctx.project.as_ref(), "ssh")?;
    let mode = if job.write { "-write" } else { "" };
    new_log(&dir, &format!("{}-{}{mode}", words(&job.host), stamp(false)))
}

/// The number of lines in the file and the ones to print: all of them when there are at most
/// `keep`, else the first half and the last half around a line that says how many were cut.
fn read_capped(path: &Path, keep: u64) -> Result<(u64, Vec<String>)> {
    let mut reader =
        BufReader::new(File::open(path).with_context(|| format!("reading {}", path.display()))?);
    let half = keep / 2;
    let (mut head, mut tail) = (Vec::new(), VecDeque::new());
    let mut lines = 0;
    let mut bytes = Vec::new();
    while read_line(&mut reader, &mut bytes)? {
        let line = short(String::from_utf8_lossy(&bytes).trim_end_matches(['\n', '\r']));
        lines += 1;
        if lines <= half {
            head.push(line);
        } else {
            tail.push_back(line);
            if tail.len() as u64 > keep - half {
                tail.pop_front();
            }
        }
    }
    if lines > keep {
        head.push(format!("[{} lines cut, all of them in {}]", lines - keep, path.display()));
    }
    head.extend(tail);
    Ok((lines, head))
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

/// Prints that a signal stopped the run and exits with 128 + the signal.
fn interrupted(path: &Path, signal: i32) -> ! {
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(std::io::stderr(), "kit: interrupted: {}", path.display());
    std::process::exit(128 + signal);
}

/// "killed by signal 9" for an ssh that exited without a code.
fn signalled(status: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    match status.signal() {
        Some(signal) => format!("killed by signal {signal}"),
        None => status.to_string(),
    }
}
