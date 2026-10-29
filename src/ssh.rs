//! `kit ssh run`: runs a local bash or Python script on a host over ssh, feeding it through
//! stdin, saves the whole output to a file and prints its first and last lines. `--write`
//! marks a run that changes the host, so a reader of the command line can tell it from a read.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::output::{missing, print_json, short, size, usage};
use crate::project::{default_out, words};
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
    script: PathBuf,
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

fn run_script(ctx: &Ctx, args: RunArgs) -> Result<()> {
    if args.alias.is_empty()
        || args.alias.starts_with('-')
        || args.alias.contains(char::is_whitespace)
    {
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
    let start = Instant::now();
    let deadline = start
        .checked_add(Duration::from_secs(args.timeout))
        .ok_or_else(|| usage(format!("--timeout {}: too long", args.timeout)))?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let (path, file) = open_out(ctx, &args)?;
    let errors = file.try_clone()?;
    let previous = catch_signals();
    // BatchMode fails at once where ssh would ask for a password or a new host key. The
    // process group lets kit stop ssh together with a ProxyCommand it started.
    let mut command = Process::new(ssh);
    command
        .args(["-o", "BatchMode=yes", "-T", "--", &args.alias, &interpreter])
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
    let writer = thread::spawn(move || {
        let _ = stdin.write_all(&script);
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        let signal = CAUGHT.load(Ordering::SeqCst);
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
    restore_signals(previous);
    let signal = CAUGHT.load(Ordering::SeqCst);
    if signal != 0 {
        interrupted(&path, signal);
    }
    let _ = writer.join();
    let seconds = start.elapsed().as_secs_f64();
    let (lines, shown) = read_capped(&path, args.lines)?;
    let outcome = Outcome {
        host: args.alias,
        script: args.script,
        interpreter,
        write: args.write,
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
            (None, _) => format!("ssh stopped after {}s", args.timeout),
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
            "{}: ssh stopped after {}s; the script may still be running on the host",
            outcome.host,
            args.timeout
        ),
        (_, Some(255)) => {
            bail!(
                "{}: ssh exited with 255: no connection or login, or the script's 255",
                outcome.host
            )
        }
        (_, Some(code)) => bail!("{}: the script exited with {code}", outcome.host),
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
fn open_out(ctx: &Ctx, args: &RunArgs) -> Result<(PathBuf, File)> {
    if let Some(path) = &args.out {
        if path.is_dir() {
            return Err(usage(format!("--out {}: a directory, not a file", path.display())));
        }
        if img::same_file(path, &args.script) {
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
        return Ok((path.clone(), file));
    }
    let dir = default_out(ctx.project.as_ref(), "ssh")?;
    let mode = if args.write { "-write" } else { "" };
    let stem = format!("{}-{}{mode}", words(&args.alias), local_time());
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.log") } else { format!("{stem}-{n}.log") };
        let path = dir.join(name);
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).with_context(|| format!("writing {}", path.display())),
        }
    }
    unreachable!("the loop returns")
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

/// YYYYMMDD-HHMMSS in local time, for file names.
fn local_time() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let now = now as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and localtime_r writes only
    // into the tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// The first of SIGINT, SIGTERM and SIGHUP kit received, or 0.
static CAUGHT: AtomicI32 = AtomicI32::new(0);

extern "C" fn caught(signal: libc::c_int) {
    CAUGHT.store(signal, Ordering::SeqCst);
}

const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// ssh runs in a group of its own, out of reach of a Ctrl-C or a kill of kit's group, so kit
/// catches those signals and stops ssh's group itself. Returns the handlers it replaced.
fn catch_signals() -> [libc::sighandler_t; 3] {
    // SAFETY: the handler only stores into an atomic, which is async-signal-safe.
    SIGNALS.map(|signal| unsafe { libc::signal(signal, caught as *const () as libc::sighandler_t) })
}

/// Puts back the handlers `catch_signals` replaced, once ssh has ended.
fn restore_signals(previous: [libc::sighandler_t; 3]) {
    for (signal, handler) in SIGNALS.into_iter().zip(previous) {
        // SAFETY: the handler is one the process had installed before.
        unsafe { libc::signal(signal, handler) };
    }
}
