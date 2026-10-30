//! `kit run`: runs a program without a shell in a process group of its own, saves its whole
//! output, stdout and stderr in order, to one log and prints its first and last lines, as
//! `kit ssh run` does. Agents cut build and test output with `| tail` and lose the errors in
//! the middle; the log keeps them.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::{ERRORS, ErrorLine, ended, open_out, read_capped, settle, signalled};
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, Stop};
use crate::project::{absolute, stamp, words};
use crate::{img, tools};

/// The pidfiles of runs: `run-<kit pid>-<program pid>`.
const PREFIX: &str = "run-";

#[derive(clap::Args)]
pub struct Args {
    /// Save the output to this file [default: run/PROGRAM-TIME.log in kit's output directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds before kit stops the program: SIGINT, SIGTERM 3 s later, SIGKILL at 5 s.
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
    /// The error lines of the cut middle of a failed program's output, which the text output
    /// prints under the cut line.
    errors: Vec<ErrorLine>,
}

/// Runs the program in `dir`, the `--project` value as given, or in the current directory.
pub fn run(ctx: &Ctx, args: Args, dir: Option<&Path>) -> Result<()> {
    let current = std::env::current_dir().context("reading the current directory")?;
    // The directory Ctx found the project from, so the program, kit.toml and the log agree.
    let cwd = match dir {
        Some(dir) => absolute(&current.join(dir)),
        None => current,
    };
    let gone = |cwd: &Path| usage(format!("{}: not a directory any more", cwd.display()));
    let timeout = Duration::from_secs(args.timeout);
    deadline(timeout)?;
    let program = args.command[0].as_os_str();
    let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy().into_owned();
    let file = found(program, &cwd)
        .ok_or_else(|| missing(format!("{}: no such program", program.display())))?;
    // An --out that names the program or a file an argument names would replace it.
    if let Some(out) = &args.out {
        let named = std::iter::once(file.clone())
            .chain(args.command[1..].iter().map(|word| cwd.join(word)));
        if named.into_iter().any(|path| img::same_file(out, &path)) {
            return Err(usage(format!(
                "--out {}: the output would replace a file the command names",
                out.display()
            )));
        }
    }
    if !cwd.is_dir() {
        return Err(gone(&cwd));
    }
    process::stop_orphans(PREFIX)?;
    // Without --out, a new log named by the program and the local time.
    let stem = match words(&name) {
        stem if stem.is_empty() => format!("run-{}", stamp(false)),
        stem => format!("{stem}-{}", stamp(false)),
    };
    let (path, log) = open_out(ctx.project.as_ref(), args.out.as_deref(), "run", &stem, None)?;
    // The program runs in a group of its own, so kit catches the signals and stops it itself.
    let signals = process::Signals::catch();
    // The file kit found, so the check and the start agree; the program sees its name as given.
    let mut command = Command::new(&file);
    // One file description for both: their writes keep their order.
    command
        .arg0(program)
        .args(&args.command[1..])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    process::own_group(&mut command);
    let started = Instant::now();
    let deadline = deadline(timeout)?;
    let mut child = match command.spawn() {
        Ok(child) => child,
        // The directory or the file went away since kit checked them, or the file's #! line
        // names an interpreter that does not exist.
        Err(error) if error.kind() == ErrorKind::NotFound && !cwd.is_dir() => {
            return Err(gone(&cwd));
        }
        Err(error) if error.kind() == ErrorKind::NotFound && !file.is_file() => {
            return Err(missing(format!("{}: no such program", program.display())));
        }
        Err(error) if error.kind() == ErrorKind::NotFound && shebang(&file) => {
            return Err(missing(format!("{}: its interpreter is missing", program.display())));
        }
        Err(error) => {
            return Err(error).with_context(|| format!("starting {}", program.display()));
        }
    };
    let pid = child.id() as libc::pid_t;
    // With the program's pid, so a later kit that gets this kit's pid writes another pidfile.
    let key = format!("{PREFIX}{}-{pid}", std::process::id());
    let all: Vec<String> = args.command.iter().map(|word| lossy(word)).collect();
    if let Err(error) = process::register(&key, pid, &all, &cwd, &path, None) {
        // register killed the group.
        let _ = child.wait();
        return Err(error);
    }
    // On a timeout or signal, stop_group; after the program exits, what it left running in its
    // group, such as an sccache server, goes on.
    let finished = process::finish(&mut child, started, deadline, Stop::Leave);
    let forgotten = process::forget(&key, pid);
    let (status, seconds) = settle(&path, signals, finished)?;
    forgotten?;
    // A program that exited 0 has no errors to show.
    let failed = status.is_none_or(|status| !status.success());
    let capped = read_capped(&path, args.lines, failed.then_some(&*ERRORS))?;
    let outcome = Outcome {
        program: lossy(program),
        args: all[1..].to_vec(),
        cwd,
        exit: status.and_then(|status| status.code()),
        signal: status.and_then(|status| status.signal()),
        timed_out: status.is_none(),
        seconds,
        bytes: fs::metadata(&path).map_or(0, |meta| meta.len()),
        output: path,
        lines: capped.lines,
        shown: capped.shown(),
        errors: capped.errors.clone(),
    };
    if ctx.json {
        print_json(&outcome)?;
    } else {
        for line in capped.printed(&outcome.output) {
            println!("{line}");
        }
        println!(
            "{name} {}: {} lines, {} in {}",
            ended(status, seconds, args.timeout),
            outcome.lines,
            size(outcome.bytes),
            outcome.output.display()
        );
    }
    match (status, outcome.exit) {
        (None, _) => bail!("{name} stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
        (_, Some(code)) => bail!("{name} exited with {code}"),
        (Some(status), None) => bail!("{name} {}", signalled(status)),
    }
}

/// The program's file: a name without a `/` is looked up on PATH, as the start of the program
/// would; a path, and a relative directory on PATH, are taken from `cwd`, where the program
/// starts.
pub(crate) fn found(program: &OsStr, cwd: &Path) -> Option<PathBuf> {
    if program.as_encoded_bytes().contains(&b'/') {
        let file = cwd.join(program);
        return file.is_file().then_some(file);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| cwd.join(dir).join(program))
        .find(|path| tools::is_executable(path))
}

/// Whether the file starts with `#!`.
fn shebang(file: &Path) -> bool {
    let mut start = [0; 2];
    fs::File::open(file).and_then(|mut file| file.read_exact(&mut start)).is_ok() && start == *b"#!"
}

fn lossy(word: &OsStr) -> String {
    word.to_string_lossy().into_owned()
}
