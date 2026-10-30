//! `kit run`: runs a program without a shell in a process group of its own, saves its whole
//! output, stdout and stderr in order, to one log and prints its first and last lines, as
//! `kit ssh run` does. Agents cut build and test output with `| tail` and lose the errors in
//! the middle; the log keeps them.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::{interrupted, open_out, read_capped, signalled};
use crate::output::{deadline, missing, print_json, size};
use crate::process::{self, End, Stop};
use crate::project::{absolute, stamp, words};
use crate::tools;

/// The pidfiles of runs: `run-<kit pid>`.
const PREFIX: &str = "run-";

#[derive(clap::Args)]
pub struct Args {
    /// Save the output to this file [default: run/PROGRAM-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops the program: SIGTERM, then SIGKILL 5 seconds later.
    #[arg(long, default_value_t = 540, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Lines of output to print: the first half and the last half.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(2..))]
    lines: u64,
    /// The program and its arguments, after `--`. No shell runs them.
    #[arg(
        required = true,
        trailing_var_arg = true,
        allow_hyphen_values = true,
        value_name = "PROGRAM"
    )]
    command: Vec<OsString>,
}

/// The `--json` shape of a run.
#[derive(Serialize)]
struct Outcome {
    program: String,
    args: Vec<String>,
    cwd: PathBuf,
    exit: Option<i32>,
    signal: Option<i32>,
    timed_out: bool,
    seconds: f64,
    output: PathBuf,
    lines: u64,
    bytes: u64,
    shown: Vec<String>,
}

/// Runs the program in `dir`, the `--project` value as given, or in the current directory.
pub fn run(ctx: &Ctx, args: Args, dir: Option<&Path>) -> Result<()> {
    let current = std::env::current_dir().context("reading the current directory")?;
    // Ctx has checked that --project names a directory.
    let cwd = match dir {
        Some(dir) => absolute(&current.join(dir)),
        None => current,
    };
    let deadline = deadline(Duration::from_secs(args.timeout))?;
    let program = args.command[0].as_os_str();
    let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy().into_owned();
    let file = found(program, &cwd)
        .ok_or_else(|| missing(format!("{}: no such program", program.display())))?;
    process::stop_orphans(PREFIX)?;
    // Without --out, a new log named by the program and the local time.
    let stem = match words(&name) {
        stem if stem.is_empty() => format!("run-{}", stamp(false)),
        stem => format!("{stem}-{}", stamp(false)),
    };
    let guard = Some((file.as_path(), "program"));
    let (path, log) = open_out(ctx.project.as_ref(), args.out.as_deref(), "run", &stem, guard)?;
    // The program runs in a group of its own, so kit catches the signals and stops it itself.
    let signals = process::Signals::catch();
    let mut command = Command::new(program);
    // One file description for both: their writes keep their order.
    command
        .args(&args.command[1..])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    process::own_group(&mut command);
    let started = std::time::Instant::now();
    let mut child = match command.spawn() {
        Ok(child) => child,
        // The file exists, so its #! line names an interpreter that does not.
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(missing(format!("{}: its interpreter is missing", program.display())));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("starting {}", program.display()));
        }
    };
    let pid = child.id() as libc::pid_t;
    let key = format!("{PREFIX}{}", std::process::id());
    let all: Vec<String> = args.command.iter().map(|word| lossy(word)).collect();
    if let Err(error) = process::register(&key, pid, &all, &cwd, &path, None) {
        // register killed the group.
        let _ = child.wait();
        return Err(error);
    }
    // On a timeout or signal: SIGTERM to the group, 5 s for its cleanup, then SIGKILL.
    let finished = process::finish(&mut child, started, deadline, Stop::Grace);
    let forgotten = process::forget(&key, pid);
    // From here a signal stops kit at once, also while it reads a long log; one that came
    // before still counts, also when finish failed.
    drop(signals);
    let signal = process::interrupted();
    if signal != 0 {
        interrupted(&path, signal);
    }
    let (end, status, seconds) = finished?;
    forgotten?;
    let timed_out = match end {
        End::Exited => false,
        End::TimedOut => true,
        // The signal check above has exited already.
        End::Interrupted => interrupted(&path, process::interrupted()),
    };
    let (lines, shown) = read_capped(&path, args.lines)?;
    let outcome = Outcome {
        program: lossy(program),
        args: all[1..].to_vec(),
        cwd,
        exit: status.code().filter(|_| !timed_out),
        signal: status.signal().filter(|_| !timed_out),
        timed_out,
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
        let ended = match outcome.exit {
            _ if timed_out => format!("stopped after {}s", args.timeout),
            Some(code) => format!("exit {code} after {seconds:.1}s"),
            None => format!("{} after {seconds:.1}s", signalled(status)),
        };
        println!(
            "{name} {ended}: {} lines, {} in {}",
            outcome.lines,
            size(outcome.bytes),
            outcome.output.display()
        );
    }
    match outcome.exit {
        _ if timed_out => bail!("{name} stopped after {}s", args.timeout),
        Some(0) => Ok(()),
        Some(code) => bail!("{name} exited with {code}"),
        None => bail!("{name} {}", signalled(status)),
    }
}

/// The program's file: a name without a `/` is looked up on PATH, as the start of the program
/// does; a path is taken from `cwd`, where the program starts.
fn found(program: &OsStr, cwd: &Path) -> Option<PathBuf> {
    if program.as_encoded_bytes().contains(&b'/') {
        let file = cwd.join(program);
        return file.is_file().then_some(file);
    }
    tools::on_path(program.to_str()?)
}

fn lossy(word: &OsStr) -> String {
    word.to_string_lossy().into_owned()
}
