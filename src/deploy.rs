//! `kit deploy`: publishes the committed tree to a host over ssh. Each deploy unpacks into a
//! release directory of its own and points the `current` link at it with one rename; a failed
//! `after` command or health check points it back, and so does a signal that comes before
//! they passed. The host's side is `deploy.sh`.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command as Process, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::gitea::git;
use crate::output::{missing, print_json, short, size, usage};
use crate::project::{default_out, new_log, stamp, words};
use crate::ssh::host_name;
use crate::{process, tools, wait};

const SCRIPT: &str = include_str!("deploy.sh");
const KEEP: usize = 5;
/// How long kit waits for ssh past `--timeout`, when `timeout` on the host stops `after`.
const AFTER_GRACE: Duration = Duration::from_secs(5);
/// The line kit writes to the log before the build and each call to the host.
const HEADER: &str = "== kit deploy ";
/// How often kit checks on a call to the host, and for a signal.
const POLL: Duration = Duration::from_millis(20);

/// `[deploy]` in `kit.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployConfig {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    host: Option<String>,
    /// The absolute directory on the host that holds `releases/` and `current`.
    path: Option<String>,
    /// The paths of the commit to publish; all of it by default.
    #[serde(default)]
    paths: Vec<String>,
    /// A command run in the project root before the upload, such as `pnpm build`.
    build: Option<String>,
    /// A directory of the working tree whose files make the release instead of `paths`.
    publish: Option<String>,
    /// Paths each release links to in the host's `shared/`, such as `.env` or `data`.
    #[serde(default)]
    shared: Vec<String>,
    /// How many releases to keep, the live one among them.
    keep: Option<usize>,
    /// A command run on the host in the new `current` after the switch, such as a reload.
    after: Option<String>,
    /// A URL that must answer with a 2xx status after the switch.
    health: Option<String>,
}

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Seconds `after` may run, and the health check waits for a 2xx answer.
    #[arg(long, global = true, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Point `current` back at the release before it, or at RELEASE.
    Rollback { release: Option<String> },
    /// List the releases on the host, oldest first, and mark the live one.
    List,
    /// Remove the lock a deploy or rollback killed with SIGKILL left on the host.
    Unlock,
}

/// The settings checked: where releases go and what proves one works.
struct Target {
    host: String,
    base: String,
    paths: Vec<String>,
    build: String,
    publish: Option<String>,
    shared: Vec<String>,
    keep: usize,
    after: String,
    /// The health URL and its check.
    health: Option<(String, Arc<wait::Target>)>,
}

/// deploy.sh on the host over ssh; its stderr goes to the log, or to kit's without one.
struct Remote<'a> {
    ssh: &'a Path,
    target: &'a Target,
    log: Option<&'a Path>,
    /// The signal kit caught, or 0: `process::interrupted`, or a stand-in in the tests.
    signal: &'a dyn Fn() -> i32,
}

/// The signal that interrupted a deploy or rollback; JSON and messages show its name.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Interrupt(i32);

impl fmt::Display for Interrupt {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            libc::SIGINT => f.write_str("SIGINT"),
            libc::SIGTERM => f.write_str("SIGTERM"),
            libc::SIGHUP => f.write_str("SIGHUP"),
            signal => write!(f, "signal {signal}"),
        }
    }
}

impl Serialize for Interrupt {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// How a call to the host or the build ended.
enum Waited {
    Exited(ExitStatus),
    /// A signal stopped it, and kit killed its process group.
    Interrupted(Interrupt),
    /// Its deadline passed, and kit killed its process group.
    TimedOut,
}

#[derive(Default, Serialize)]
struct Outcome {
    release: String,
    bytes: u64,
    /// The working tree had changes or untracked files, which the deploy leaves out.
    uncommitted: bool,
    /// The release that was live before, if any.
    previous: Option<String>,
    /// What the health check saw, or None without a `health` URL.
    health: Option<String>,
    /// Why the release failed after the switch; kit then points `current` back.
    failure: Option<String>,
    /// The release live at the end, or None when kit cannot tell.
    live: Option<String>,
    rolled_back: bool,
    removed: Vec<String>,
    /// What went wrong after the switch besides `failure`: switching back, `after` for the
    /// release switched back to, removing releases.
    error: Option<String>,
    /// The signal that interrupted the deploy, or None.
    interrupted: Option<Interrupt>,
    /// Whether `current` was pointed at the release.
    #[serde(skip)]
    switched: bool,
    log: PathBuf,
}

/// What a rollback did.
struct Rolled {
    /// The release it switched to, or would have.
    release: String,
    /// The release that was live before the switch.
    previous: Option<String>,
    health: Option<String>,
    /// The release live at the end.
    live: Option<String>,
    interrupted: Option<Interrupt>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let project = ctx.project.as_ref().filter(|project| project.git);
    let project = project.ok_or_else(|| usage("kit deploy runs in a git repository"))?;
    let target = Target::new(&project.config.deploy)?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let timeout = Duration::from_secs(args.timeout);
    // A log of its own for each run; each call to the host appends to it.
    let log_path = |action: &str| -> Result<PathBuf> {
        let dir = default_out(Some(project), "deploy")?;
        Ok(new_log(&dir, &format!("{}-{}-{action}", words(&target.host), stamp(false)))?.0)
    };
    // After SIGHUP the terminal may be gone, and println! would panic halfway through a switch.
    let say = |line: String| {
        if !ctx.json {
            let _ = writeln!(io::stdout(), "{line}");
        }
    };
    match args.command {
        None => {
            // A signal stops the step under way, and kit cleans up as `ship` says before it
            // exits. The calls run in groups of their own, so a Ctrl-C reaches kit alone.
            let _signals = process::Signals::catch();
            // Checked before the log exists, so a stop on a bad path leaves no empty log.
            let uncommitted = check_head(&project.root, &target, &say)?;
            let log = log_path("deploy")?;
            let signal = &process::interrupted;
            let remote = Remote { ssh: &ssh, target: &target, log: Some(&log), signal };
            let outcome = deploy(&remote, &project.root, uncommitted, timeout, &say)?;
            if ctx.json {
                print(&outcome)?;
            }
            let live = summary(&outcome);
            match (outcome.interrupted, &outcome.failure, &outcome.error) {
                (Some(signal), _, error) => interrupted(signal, &live, error.as_deref(), &log),
                (None, None, None) => Ok(()),
                (None, _, Some(error)) => bail!("{live}, but {error}; log in {}", log.display()),
                (None, Some(_), None) => bail!("{live}, log in {}", log.display()),
            }
        }
        Some(Command::Rollback { release }) => {
            let _signals = process::Signals::catch();
            let log = log_path("rollback")?;
            let signal = &process::interrupted;
            let remote = Remote { ssh: &ssh, target: &target, log: Some(&log), signal };
            let (rolled, unlocking) =
                remote.locked(|| rollback(&remote, release.as_deref(), timeout, &say))?;
            let signal = rolled.interrupted.or_else(|| remote.interrupt());
            if ctx.json {
                print(&serde_json::json!({
                    "release": rolled.release, "previous": rolled.previous,
                    "health": rolled.health, "live": rolled.live, "interrupted": signal,
                    "log": log,
                }))?;
            }
            let live = rolled
                .live
                .map_or("no release is live".to_owned(), |live| format!("{live} is live"));
            match (signal, unlocking) {
                (Some(signal), unlocking) => {
                    let line = format!("interrupted by {signal}; {live}");
                    interrupted(signal, &line, unlocking.as_deref(), &log)
                }
                (None, Some(error)) => bail!("{live}, but {error}"),
                (None, None) => Ok(()),
            }
        }
        Some(Command::Unlock) => {
            let remote =
                Remote { ssh: &ssh, target: &target, log: None, signal: &process::interrupted };
            remote.unlock(None)?;
            if ctx.json {
                return print_json(&serde_json::json!({ "unlocked": true }));
            }
            println!("{}:{}: unlocked", target.host, target.base);
            Ok(())
        }
        Some(Command::List) => {
            let remote =
                Remote { ssh: &ssh, target: &target, log: None, signal: &process::interrupted };
            let (live, _, releases) = remote.list()?;
            if ctx.json {
                return print_json(&serde_json::json!({ "live": live, "releases": releases }));
            }
            for release in &releases {
                let mark = if live.as_ref() == Some(release) { " live" } else { "" };
                println!("{release}{mark}");
            }
            if releases.is_empty() {
                println!("{}:{}: no releases", target.host, target.base);
            }
            Ok(())
        }
    }
}

/// The JSON of `value` on stdout; a stdout that is gone after SIGHUP is no error.
fn print(value: &impl Serialize) -> Result<()> {
    let _ = writeln!(io::stdout(), "{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// What a deploy left live, for its last line.
fn summary(outcome: &Outcome) -> String {
    let release = &outcome.release;
    let failed = match outcome.interrupted {
        Some(signal) => format!("interrupted by {signal}"),
        None => "the release failed".to_owned(),
    };
    if !outcome.switched {
        return format!("{failed} before the switch; current is unchanged");
    }
    match (&outcome.failure, &outcome.live, &outcome.previous) {
        (None, ..) if outcome.interrupted.is_some() => {
            format!("{release} is live and passed its checks; {failed}")
        }
        (None, ..) => format!("{release} is live"),
        (Some(_), None, _) => format!("{failed}, and kit cannot tell what is live"),
        (Some(_), Some(live), None) if live == release => {
            format!("{failed}; {release} stays live: there is none to roll back to")
        }
        (Some(_), Some(live), _) if live == release => format!("{failed}; {release} stays live"),
        (Some(_), Some(live), _) if outcome.rolled_back => {
            format!("{failed}; {live} is live again")
        }
        (Some(_), Some(live), _) => format!("{failed}; {live} is live"),
    }
}

/// Prints how an interrupted deploy or rollback ended and exits with 128 + the signal.
fn interrupted(signal: Interrupt, line: &str, error: Option<&str>, log: &Path) -> ! {
    let but = error.map_or(String::new(), |error| format!(", but {error}"));
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(io::stderr(), "kit: {line}{but}; log in {}", log.display());
    std::process::exit(128 + signal.0);
}

/// Checks that HEAD has the plain `paths` and returns whether the working tree has changes or
/// untracked files under them, which the deploy leaves out. With a `build` the working tree
/// must be clean; a `publish` directory leaves nothing out.
fn check_head(root: &Path, target: &Target, say: &dyn Fn(String)) -> Result<bool> {
    // git archive takes globs and pathspec magic (`:!docs`) as well; kit checks the plain
    // paths before it reaches the host.
    let plain = |path: &&String| !path.starts_with(':') && !path.contains(['*', '?', '[']);
    for path in target.paths.iter().filter(plain) {
        let object = format!("HEAD:./{}", path.trim_end_matches('/'));
        if git(root, &["cat-file", "-e", &object]).is_err() {
            return Err(usage(format!("kit.toml: [deploy] paths: {path} is not in HEAD")));
        }
    }
    // The build reads the working tree, so the release would hold changes HEAD lacks.
    if !target.build.is_empty() {
        if !git(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
            bail!("uncommitted changes would go into the build: commit them first");
        }
        return Ok(false);
    }
    if target.publish.is_some() {
        return Ok(false);
    }
    // Untracked files count too, whatever status.showUntrackedFiles says: a build directory
    // git does not ignore stays out as well. Only the deployed paths matter.
    let mut status = vec!["status", "--porcelain", "--untracked-files=normal", "--"];
    status.extend(target.paths.iter().map(String::as_str));
    let uncommitted = !git(root, &status)?.is_empty();
    if uncommitted {
        say("uncommitted changes and untracked files stay out: kit deploys HEAD".into());
    }
    Ok(uncommitted)
}

/// Uploads HEAD as a new release, switches to it, runs `after` and the health check, and on a
/// failure or a signal switches back to the release that was live. Returns the failure and the
/// signal in the outcome rather than as an error, so the caller can print the outcome first.
fn deploy(
    remote: &Remote,
    root: &Path,
    uncommitted: bool,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    // The lock comes before the build, so a second deploy cannot rewrite what this one packs.
    let (mut outcome, unlocking) =
        remote.locked(|| build_and_ship(remote, root, uncommitted, timeout, say))?;
    if let Some(error) = unlocking {
        let errors = outcome.error.take().into_iter().chain([error]);
        outcome.error = Some(errors.collect::<Vec<_>>().join("; "));
    }
    // A signal during the switch back, the removals or the unlock stopped nothing, but kit
    // exits with it.
    outcome.interrupted = outcome.interrupted.or_else(|| remote.interrupt());
    Ok(outcome)
}

/// Runs the build, packs the release and ships it; the caller holds the host's lock.
fn build_and_ship(
    remote: &Remote,
    root: &Path,
    uncommitted: bool,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let target = remote.target;
    // A signal before or while kit took the lock.
    if let Some(signal) = remote.interrupt() {
        return stopped(remote, None, signal);
    }
    if !target.build.is_empty() {
        let start = Instant::now();
        let (stdout, stderr) = match remote.log_file("build", &[])? {
            Some(file) => (Stdio::from(file.try_clone()?), Stdio::from(file)),
            None => (Stdio::inherit(), Stdio::inherit()),
        };
        let mut build = Process::new("sh")
            .arg("-c")
            .arg(&target.build)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .process_group(0)
            .spawn()
            .context("starting sh")?;
        let status = match remote.finish(&mut build, true, None)? {
            Waited::Exited(status) => status,
            Waited::Interrupted(signal) => return stopped(remote, None, signal),
            Waited::TimedOut => unreachable!("the build has no deadline"),
        };
        if !status.success() {
            let code = status.code().map_or("a signal".to_owned(), |code| code.to_string());
            bail!("build exited with {code}{}", remote.last_line());
        }
        say(format!("built in {:.1}s", start.elapsed().as_secs_f64()));
    }
    let mut archive = Process::new("git");
    archive.arg("-C").arg(root).args(["archive", "--format=tar.gz"]);
    match &target.publish {
        None => {
            archive.args(["HEAD", "--"]).args(&target.paths);
        }
        Some(dir) => {
            let dir = root.join(dir);
            if !dir.is_dir() {
                let shown = dir.display();
                return Err(usage(format!(
                    "kit.toml: [deploy] publish: {shown} is not a directory"
                )));
            }
            let mut files = Vec::new();
            walk(&dir, Path::new(""), &mut files)?;
            // A file goes in under the last --prefix before it and its own name.
            let mut prefix = None;
            for (parent, file) in files {
                if prefix.as_ref() != Some(&parent) {
                    let mut arg = OsString::from("--prefix=");
                    if !parent.as_os_str().is_empty() {
                        arg.push(&parent);
                        arg.push("/");
                    }
                    archive.arg(arg);
                    prefix = Some(parent);
                }
                let mut arg = OsString::from("--add-file=");
                arg.push(&file);
                archive.arg(arg);
            }
            // The empty tree, so the release holds only the files added above.
            archive.arg(git(root, &["hash-object", "-t", "tree", "/dev/null"])?);
        }
    }
    let release = format!("{}-{}", stamp(true), git(root, &["rev-parse", "--short", "HEAD"])?);
    ship(remote, &mut archive, &release, uncommitted, timeout, say)
}

/// The files below `dir` with their parents relative to it. A link is a file to it: git
/// archive copies the file it points to and refuses a directory.
fn walk(dir: &Path, parent: &Path, files: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
    let here = dir.join(parent);
    let entries = std::fs::read_dir(&here).with_context(|| format!("reading {}", here.display()));
    let mut entries = entries?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if entry.file_type()?.is_dir() {
            walk(dir, &parent.join(entry.file_name()), files)?;
        } else {
            files.push((parent.to_path_buf(), entry.path()));
        }
    }
    Ok(())
}

/// The outcome of a deploy a signal stopped before the switch: `release`, when kit got as far
/// as uploading it, is removed, so a rollback cannot pick a release that was never live.
fn stopped(remote: &Remote, release: Option<&str>, signal: Interrupt) -> Result<Outcome> {
    let mut outcome = Outcome {
        release: release.unwrap_or_default().to_owned(),
        failure: Some(format!("interrupted by {signal} before the switch")),
        interrupted: Some(signal),
        log: remote.log.map(Path::to_path_buf).unwrap_or_default(),
        ..Outcome::default()
    };
    if let Some(release) = release
        && let Err(error) = remote.remove(&[release])
    {
        outcome.error = Some(format!("{release} stays in releases/: {error:#}"));
    }
    Ok(outcome)
}

/// Uploads the archive as `release` and goes on as `deploy` says, under the host's lock. A
/// signal before the switch stops the upload and removes the release. One after it and before
/// the health check passed stops `after` or the check and switches back as a failure does; the
/// calls that switch back stop for no signal. One after the health check passed skips the
/// removal of old releases.
fn ship(
    remote: &Remote,
    archive: &mut Process,
    release: &str,
    uncommitted: bool,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let target = remote.target;
    let release = release.to_owned();
    let start = Instant::now();
    let mut archive = archive.stdout(Stdio::piped()).spawn().context("starting git archive")?;
    let input = archive.stdout.take().context("git archive without stdout")?;
    let mut args = vec![release.as_str()];
    args.extend(target.shared.iter().map(String::as_str));
    let (code, bytes, _) = remote.call("unpack", &args, Some(input), true)?;
    if remote.interrupt().is_some() {
        let _ = archive.kill();
    }
    let archived = archive.wait()?;
    if let Some(signal) = remote.interrupt() {
        return stopped(remote, Some(&release), signal);
    }
    // The host's error first: when the host stops reading, git archive dies of SIGPIPE.
    remote.check("unpack", code)?;
    if !archived.success() {
        // The host may have unpacked the part git wrote before it failed.
        match remote.remove(&[&release]) {
            Ok(()) => bail!("git archive failed"),
            Err(removing) => {
                bail!("git archive failed; {release} stays in releases/: {removing:#}")
            }
        }
    }
    say(format!(
        "{}:{}/releases/{release}: {} in {:.1}s",
        target.host,
        target.base,
        size(bytes),
        start.elapsed().as_secs_f64()
    ));
    let mut outcome = Outcome {
        release: release.clone(),
        bytes,
        uncommitted,
        log: remote.log.map(Path::to_path_buf).unwrap_or_default(),
        ..Outcome::default()
    };
    outcome.previous = match remote.switch(&release) {
        Ok(previous) => previous,
        // A release that never went live leaves the list, so a later rollback cannot pick it.
        Err(error) => match remote.remove(&[&release]) {
            Ok(()) => return Err(error),
            Err(removing) => bail!("{error:#}; {release} stays in releases/: {removing:#}"),
        },
    };
    outcome.live = Some(release.clone());
    outcome.switched = true;
    say(format!(
        "{}:{}/current -> {release}, was {}",
        target.host,
        target.base,
        outcome.previous.as_deref().unwrap_or("none")
    ));
    outcome.failure = match remote.interrupt() {
        Some(signal) => Some(format!("interrupted by {signal}")),
        None => remote.after(timeout, true).unwrap_or_else(|error| Some(format!("{error:#}"))),
    };
    if outcome.failure.is_none()
        && let Some((url, check)) = &target.health
    {
        match remote.health(check, timeout) {
            Ok(Ok(seen)) => {
                say(format!("{url}: {seen}"));
                outcome.health = Some(seen);
            }
            Ok(Err(seen)) => {
                outcome.failure =
                    Some(format!("{url}: no 2xx answer in {}s: {seen}", timeout.as_secs()));
                outcome.health = Some(seen);
            }
            Err(signal) => outcome.failure = Some(format!("interrupted by {signal}")),
        }
    }
    // The signal that came before the checks passed, or after, which skips the removals.
    outcome.interrupted = remote.interrupt();
    if let Some(failure) = &outcome.failure {
        say(short(failure));
        let Some(previous) = outcome.previous.clone() else { return Ok(outcome) };
        let mut errors = Vec::new();
        if let Err(error) = remote.switch(&previous) {
            errors.push(format!("switching back to {previous} failed: {error:#}"));
            // ssh can fail after the host's rename, so the host's list says what is live.
            outcome.live = match remote.list() {
                Ok((live, ..)) => live,
                Err(error) => {
                    errors.push(format!("listing the releases failed: {error:#}"));
                    None
                }
            };
            if outcome.live.as_ref() != Some(&previous) {
                outcome.error = Some(errors.join("; "));
                return Ok(outcome);
            }
        }
        outcome.live = Some(previous.clone());
        outcome.rolled_back = true;
        say(format!("{}:{}/current -> {previous}, was {release}", target.host, target.base));
        match remote.after(timeout, false) {
            Ok(None) => {}
            Ok(Some(failure)) => errors.push(failure),
            Err(error) => errors.push(format!("{error:#}")),
        }
        // A failed release leaves the list, so a later rollback cannot pick it.
        match remote.remove(&[&release]) {
            Ok(()) => {
                say(format!("removed {release}"));
                outcome.removed.push(release);
            }
            Err(error) => errors.push(format!("removing {release} failed: {error:#}")),
        }
        outcome.error = (!errors.is_empty()).then(|| errors.join("; "));
        return Ok(outcome);
    }
    let prune = || -> Result<Vec<String>> {
        let (live, before, releases) = remote.list()?;
        let old = stale(&releases, &[live, before], target.keep);
        if !old.is_empty() {
            remote.remove(&old.iter().map(String::as_str).collect::<Vec<_>>())?;
            say(format!("removed {} old releases, kept {}", old.len(), releases.len() - old.len()));
        }
        Ok(old)
    };
    if outcome.interrupted.is_some() {
        return Ok(outcome);
    }
    match prune() {
        Ok(old) => outcome.removed = old,
        Err(error) => outcome.error = Some(format!("removing old releases failed: {error:#}")),
    }
    Ok(outcome)
}

/// Points `current` at `wanted`, or at the release that was live before the live one was
/// deployed, or else at the newest release older than it; runs `after` and the health check.
/// A failure is an error: kit does not switch forward again. A signal stops `after` or the
/// health check and ends the rollback where it stands.
fn rollback(
    remote: &Remote,
    wanted: Option<&str>,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Rolled> {
    let target = remote.target;
    let (live, before, releases) = remote.list()?;
    let release = match wanted {
        Some(name) if releases.iter().any(|release| release == name) => name.to_owned(),
        Some(name) => {
            return Err(usage(format!("{name}: no such release on {}", target.host)));
        }
        None => before
            .filter(|before| releases.contains(before) && live.as_ref() != Some(before))
            .or_else(|| {
                let older = |release: &&String| live.as_ref().is_some_and(|live| *release < live);
                releases.iter().rev().find(older).cloned()
            })
            .with_context(|| format!("{}: no release older than the live one", target.host))?,
    };
    let mut rolled = Rolled { release, previous: None, health: None, live, interrupted: None };
    if let Some(signal) = remote.interrupt() {
        rolled.interrupted = Some(signal);
        return Ok(rolled);
    }
    let release = rolled.release.clone();
    rolled.previous = remote.switch(&release)?;
    rolled.live = Some(release.clone());
    say(format!(
        "{}:{}/current -> {release}, was {}",
        target.host,
        target.base,
        rolled.previous.as_deref().unwrap_or("none")
    ));
    let failure = remote.after(timeout, true)?;
    rolled.interrupted = remote.interrupt();
    if rolled.interrupted.is_some() {
        return Ok(rolled);
    }
    if let Some(failure) = failure {
        bail!(failure);
    }
    if let Some((url, check)) = &target.health {
        match remote.health(check, timeout) {
            Ok(Ok(seen)) => {
                say(format!("{url}: {seen}"));
                rolled.health = Some(seen);
            }
            Ok(Err(seen)) => bail!("{url}: no 2xx answer in {}s: {seen}", timeout.as_secs()),
            Err(signal) => rolled.interrupted = Some(signal),
        }
    }
    Ok(rolled)
}

/// The releases past the newest `keep`, oldest first, never one of `spared`: the live one and
/// the one a rollback goes back to.
fn stale(releases: &[String], spared: &[Option<String>], keep: usize) -> Vec<String> {
    let mut old: Vec<String> = releases
        .iter()
        .rev()
        .skip(keep)
        .filter(|release| !spared.iter().flatten().any(|name| name == *release))
        .cloned()
        .collect();
    old.reverse();
    old
}

impl Remote<'_> {
    /// The signal kit caught, or None.
    fn interrupt(&self) -> Option<Interrupt> {
        let signal = (self.signal)();
        (signal != 0).then_some(Interrupt(signal))
    }

    /// Waits for `child`, which runs in a process group of its own, until it exits, `deadline`
    /// passes or, with `stop`, a signal comes; kit then kills the group.
    fn finish(&self, child: &mut Child, stop: bool, deadline: Option<Instant>) -> Result<Waited> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Waited::Exited(status));
            }
            let signal = self.interrupt().filter(|_| stop);
            if signal.is_some() || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                // The whole group before reaping its leader, whose pid is the group's id.
                process::signal_group(i32::try_from(child.id())?, libc::SIGKILL);
                child.wait()?;
                return Ok(signal.map_or(Waited::TimedOut, Waited::Interrupted));
            }
            thread::sleep(POLL);
        }
    }

    /// Runs ACTION of deploy.sh with `args`, `input` on its stdin; with `stop`, a signal kills
    /// it. Returns the exit code, None after a signal, the bytes of input sent and the stdout.
    fn call(
        &self,
        action: &str,
        args: &[&str],
        input: Option<ChildStdout>,
        stop: bool,
    ) -> Result<(Option<i32>, u64, String)> {
        let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
        let mut child = self.spawn(action, args, stdin, Stdio::piped())?;
        let writer = input.zip(child.stdin.take()).map(|(mut input, mut stdin)| {
            thread::spawn(move || io::copy(&mut input, &mut stdin).unwrap_or(0))
        });
        let mut stdout = child.stdout.take().context("ssh without stdout")?;
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            bytes
        });
        let code = match self.finish(&mut child, stop, None)? {
            Waited::Exited(status) => status.code(),
            // The threads end with the pipes; a process left on the host may hold them open.
            Waited::Interrupted(_) | Waited::TimedOut => return Ok((None, 0, String::new())),
        };
        let bytes = writer.map_or(0, |writer| writer.join().unwrap_or(0));
        let stdout = reader.join().unwrap_or_default();
        Ok((code, bytes, String::from_utf8_lossy(&stdout).into_owned()))
    }

    /// Starts ssh running ACTION of deploy.sh with `args`.
    fn spawn(&self, action: &str, args: &[&str], stdin: Stdio, stdout: Stdio) -> Result<Child> {
        // ssh hands the command to the login shell on the host, which splits it into words.
        let mut command =
            format!("sh -c {} kit {action} {}", quote(SCRIPT), quote(&self.target.base));
        for arg in args {
            command.push(' ');
            command.push_str(&quote(arg));
        }
        let stderr = self.log_file(action, args)?.map_or(Stdio::inherit(), Stdio::from);
        // BatchMode fails at once where ssh would ask; ConnectTimeout bounds an unreachable
        // host, and the keepalives end a dead connection.
        let options = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"];
        Process::new(self.ssh)
            .args(options)
            .args(["-o", "ServerAliveInterval=15", "-T", "--"])
            .args([&self.target.host, &command])
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            // Out of kit's group, so a Ctrl-C reaches kit alone, and kit decides what stops.
            .process_group(0)
            .spawn()
            .context("starting ssh")
    }

    /// The log opened for appending, with a header for `action` written: the header separates
    /// the steps, so an error quotes its own step's lines. It stays one line when an argument,
    /// such as `after`, has several. None without a log.
    fn log_file(&self, action: &str, args: &[&str]) -> Result<Option<File>> {
        let Some(log) = self.log else { return Ok(None) };
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(log)
            .with_context(|| format!("writing {}", log.display()))?;
        let args = args.join(" ").replace(['\n', '\r'], " ");
        writeln!(file, "{HEADER}{action} {args}")?;
        Ok(Some(file))
    }

    /// Runs `work` holding the host's lock, so no other deploy or rollback changes the host
    /// meanwhile. Returns its result and why unlocking failed, if it did; after a failed
    /// `work` that reason goes to stderr.
    fn locked<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<(T, Option<String>)> {
        let owner = owner();
        let (code, _, _) = self.call("lock", &[&owner], None, false)?;
        if let Err(error) = self.check("lock", code) {
            // ssh can fail after the host made the lock, so kit lets go of what may be its
            // own; the host's side cleans up after its own failures.
            if matches!(code, None | Some(255)) {
                let _ = self.unlock(Some(&owner));
            }
            return Err(error);
        }
        let result = work();
        let unlocking = self.unlock(Some(&owner)).err().map(|error| format!("{error:#}"));
        match (result, unlocking) {
            (Ok(value), unlocking) => Ok((value, unlocking)),
            (Err(error), Some(unlocking)) => {
                let _ = writeln!(io::stderr(), "kit: {unlocking}");
                Err(error)
            }
            (Err(error), None) => Err(error),
        }
    }

    /// Removes the lock when `owner` holds it, or whoever holds it without `owner`.
    fn unlock(&self, owner: Option<&str>) -> Result<()> {
        let (code, _, _) = self.call("unlock", &Vec::from_iter(owner), None, false)?;
        self.check("unlock", code)
    }

    /// Runs `after` in `current`; `timeout` on the host stops it after `timeout`, and kit
    /// stops waiting a little later, or at a signal with `stop`. Returns why it failed, or None.
    fn after(&self, timeout: Duration, stop: bool) -> Result<Option<String>> {
        if self.target.after.is_empty() {
            return Ok(None);
        }
        let seconds = timeout.as_secs().to_string();
        let args = [seconds.as_str(), &self.target.after];
        let mut child = self.spawn("after", &args, Stdio::null(), Stdio::null())?;
        let deadline = crate::output::deadline(timeout.saturating_add(AFTER_GRACE))?;
        let host = &self.target.host;
        Ok(match self.finish(&mut child, stop, Some(deadline))? {
            Waited::Exited(status) if status.success() => None,
            // `timeout`'s code, unless `after` exits with 124 itself.
            Waited::Exited(status) if status.code() == Some(124) => Some(format!(
                "{host}: after did not finish in {}s and was stopped{}",
                timeout.as_secs(),
                self.last_line()
            )),
            Waited::Exited(status) => {
                let code = status.code().map_or("a signal".to_owned(), |code| code.to_string());
                Some(format!("{host}: after exited with {code}{}", self.last_line()))
            }
            // kit stops waiting in both; the command may still run on the host.
            Waited::Interrupted(signal) => Some(format!("interrupted by {signal}")),
            Waited::TimedOut => Some(format!(
                "{host}: after did not finish in {}s{}",
                timeout.as_secs(),
                self.last_line()
            )),
        })
    }

    /// Asks the health URL until it answers with a 2xx status or `timeout` passes, on a thread
    /// of its own, so a signal ends the wait within `POLL`; that request runs on until kit
    /// exits. Returns what it saw, or the signal.
    fn health(
        &self,
        check: &Arc<wait::Target>,
        timeout: Duration,
    ) -> Result<Result<String, String>, Interrupt> {
        let (sender, receiver) = mpsc::channel();
        let check = Arc::clone(check);
        let deadline = Instant::now() + timeout;
        thread::spawn(move || sender.send(check.until(deadline)));
        loop {
            match receiver.recv_timeout(POLL) {
                Ok(seen) => return Ok(seen),
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(signal) = self.interrupt() {
                        // An answer that came with the signal still counts.
                        return receiver.try_recv().map_err(|_| signal);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(Err("the check failed".into())),
            }
        }
    }

    fn remove(&self, names: &[&str]) -> Result<()> {
        let (code, _, _) = self.call("remove", names, None, false)?;
        self.check("remove", code)
    }

    /// An error naming the action and the last line it wrote, unless it exited 0.
    fn check(&self, action: &str, code: Option<i32>) -> Result<()> {
        if code == Some(0) {
            return Ok(());
        }
        let code = code.map_or("a signal".to_owned(), |code| code.to_string());
        bail!("{}: {action} exited with {code}{}", self.target.host, self.last_line())
    }

    /// `: LINE`, the last line the latest call wrote to the log, or nothing.
    fn last_line(&self) -> String {
        let Some(file) = self.log.and_then(|log| File::open(log).ok()) else {
            return String::new();
        };
        let mut last = None;
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            if line.starts_with(HEADER) {
                last = None;
            } else if !line.trim().is_empty() {
                last = Some(line);
            }
        }
        last.map_or(String::new(), |line| format!(": {}", short(&line)))
    }

    /// Points `current` at `release`; returns the release that was live.
    fn switch(&self, release: &str) -> Result<Option<String>> {
        let (code, _, stdout) = self.call("switch", &[release], None, false)?;
        self.check("switch", code)?;
        let Some(previous) = stdout.lines().find_map(|line| line.strip_prefix("switched ")) else {
            bail!("{}: switch printed no result", self.target.host);
        };
        Ok(Some(previous.trim()).filter(|name| !name.is_empty()).map(str::to_owned))
    }

    /// The live release, the one live before it was deployed, and every release, oldest first.
    fn list(&self) -> Result<(Option<String>, Option<String>, Vec<String>)> {
        let (code, _, stdout) = self.call("list", &[], None, false)?;
        self.check("list", code)?;
        let named = |prefix: &str| {
            let name = stdout.lines().find_map(|line| line.strip_prefix(prefix));
            name.map(str::trim).filter(|name| release_name(name)).map(str::to_owned)
        };
        let (live, before) = (named("live "), named("before "));
        let names = stdout.lines().filter_map(|line| line.strip_prefix("release "));
        let mut releases: Vec<String> =
            names.filter(|name| release_name(name)).map(str::to_owned).collect();
        // Names start with the UTC time of the deploy.
        releases.sort();
        Ok((live, before, releases))
    }
}

impl Target {
    fn new(config: &DeployConfig) -> Result<Target> {
        let host = config.host.clone().ok_or_else(|| usage("kit.toml: [deploy] needs host"))?;
        if !host_name(&host) {
            return Err(usage(format!("kit.toml: [deploy] host {host:?} is not a host")));
        }
        let base = config.path.clone().ok_or_else(|| usage("kit.toml: [deploy] needs path"))?;
        let base = base.trim_end_matches('/').to_owned();
        if !base.starts_with('/') || base.split('/').any(|part| part == ".." || part == ".") {
            return Err(usage(format!(
                "kit.toml: [deploy] path {:?} is not an absolute directory below /",
                config.path.as_deref().unwrap_or_default()
            )));
        }
        let keep = config.keep.unwrap_or(KEEP);
        if keep == 0 {
            return Err(usage("kit.toml: [deploy] keep must be at least 1"));
        }
        let health = match &config.health {
            Some(url) if !wait::http_url(url) => {
                return Err(usage(format!("kit.toml: [deploy] health {url}: not an http(s) URL")));
            }
            Some(url) => Some((url.clone(), Arc::new(wait::Target::url(url.clone(), None)?))),
            None => None,
        };
        // Relative paths below the root, for the project's publish and the host's shared/.
        let relative = |key: &str, path: &str| -> Result<String> {
            let path = path.trim_end_matches('/');
            let parts = path.split('/');
            if path.is_empty() || parts.clone().any(|part| ["", ".", ".."].contains(&part)) {
                return Err(usage(format!(
                    "kit.toml: [deploy] {key} {path:?} is not a relative path"
                )));
            }
            Ok(path.to_owned())
        };
        let publish = config.publish.as_deref().map(|path| relative("publish", path));
        let publish = publish.transpose()?;
        if publish.is_some() && !config.paths.is_empty() {
            return Err(usage("kit.toml: [deploy] takes paths or publish, not both"));
        }
        let shared = config.shared.iter().map(|path| relative("shared", path));
        Ok(Target {
            host,
            base,
            paths: config.paths.clone(),
            build: config.build.clone().unwrap_or_default(),
            publish,
            shared: shared.collect::<Result<_>>()?,
            keep,
            after: config.after.clone().unwrap_or_default(),
            health,
        })
    }
}

/// A name kit gives a release, or one the host lists: no path separators, no leading dot.
fn release_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// A word the host's shell reads back as `text`.
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Who holds the host's lock: this machine, kit's pid and the time, for the error another
/// deploy prints.
fn owner() -> String {
    let mut name = [0u8; 256];
    // SAFETY: gethostname writes at most name.len() bytes into name.
    let found = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
    let end = name.iter().position(|&byte| byte == 0).unwrap_or(name.len());
    let machine = if found { String::from_utf8_lossy(&name[..end]) } else { "?".into() };
    format!("kit on {machine}, pid {}, since {}", std::process::id(), stamp(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    /// A repository, a stub ssh that runs the command here, and a "host" directory.
    struct Bench {
        dir: PathBuf,
        ssh: PathBuf,
    }

    impl Bench {
        fn new(name: &str) -> Bench {
            let dir =
                std::env::temp_dir().join(format!("kit-deploy-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("repo")).unwrap();
            let ssh = dir.join("ssh");
            // Drops the options and the host, and runs the command as the login shell would.
            fs::write(
                &ssh,
                "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nexec sh -c \"$3\"\n",
            )
            .unwrap();
            fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
            let bench = Bench { dir, ssh };
            bench.git(&["init", "-q"]);
            bench
        }

        fn git(&self, args: &[&str]) {
            let status = Process::new("git")
                .arg("-C")
                .arg(self.dir.join("repo"))
                .args(["-c", "user.name=kit", "-c", "user.email=kit@example.com"])
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        }

        /// Commits `version` and deploys it after a second, so release names sort in order.
        fn deploy(&self, target: &Target, version: &str) -> Outcome {
            self.try_deploy(target, version).unwrap()
        }

        fn try_deploy(&self, target: &Target, version: &str) -> Result<Outcome> {
            self.deploy_until(target, version, &|| 0, &|_| {})
        }

        /// Deploys `version` with `signal` standing in for the signals kit caught; `say` sees
        /// the lines kit prints.
        fn deploy_until(
            &self,
            target: &Target,
            version: &str,
            signal: &dyn Fn() -> i32,
            say: &dyn Fn(String),
        ) -> Result<Outcome> {
            thread::sleep(Duration::from_millis(1100));
            fs::write(self.dir.join("repo/version"), version).unwrap();
            self.git(&["add", "version"]);
            self.git(&["commit", "-q", "-m", version]);
            let remote = Remote { ssh: &self.ssh, target, log: None, signal };
            let repo = self.dir.join("repo");
            let uncommitted = check_head(&repo, target, &|_| {})?;
            deploy(&remote, &repo, uncommitted, Duration::from_secs(1), say)
        }

        fn target(&self, health: Option<String>) -> Target {
            let base = self.dir.join("host").display().to_string();
            let after = "cat version > ../../after".into();
            let health =
                health.map(|url| (url.clone(), Arc::new(wait::Target::url(url, None).unwrap())));
            Target {
                host: "stub".into(),
                base,
                paths: vec![],
                build: String::new(),
                publish: None,
                shared: vec![],
                keep: 2,
                after,
                health,
            }
        }

        fn live(&self) -> (String, String) {
            let link = fs::read_link(self.dir.join("host/current")).unwrap();
            let version = fs::read_to_string(self.dir.join("host/current/version")).unwrap();
            (link.display().to_string(), version)
        }

        fn releases(&self) -> Vec<String> {
            let names = fs::read_dir(self.dir.join("host/releases")).unwrap();
            // Directories only: each release has a `.previous` file beside it.
            let mut names: Vec<String> = names
                .map(Result::unwrap)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn switch_keeps_the_newest() {
        let bench = Bench::new("switch");
        let target = bench.target(None);
        let first = bench.deploy(&target, "1");
        assert_eq!(first.previous, None);
        let second = bench.deploy(&target, "2");
        assert_eq!(second.previous.as_deref(), Some(first.release.as_str()));
        assert_eq!(bench.live(), (format!("releases/{}", second.release), "2".into()));
        assert_eq!(fs::read_to_string(bench.dir.join("host/after")).unwrap(), "2");
        let third = bench.deploy(&target, "3");
        assert_eq!(third.removed, vec![first.release]);
        assert_eq!(bench.releases(), vec![second.release, third.release]);
        assert!(!bench.dir.join("host/current.next").exists());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn prune_keeps_the_release_before() {
        let bench = Bench::new("prune");
        let target = bench.target(None);
        let remote = Remote { ssh: &bench.ssh, target: &target, log: None, signal: &|| 0 };
        let first = bench.deploy(&target, "1");
        bench.deploy(&target, "2");
        rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
        // Three releases with keep = 2, but the first is the one a rollback goes back to.
        let third = bench.deploy(&target, "3");
        assert_eq!(third.previous.as_deref(), Some(first.release.as_str()));
        assert!(third.removed.is_empty());
        let release = rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap().release;
        assert_eq!(release, first.release);
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn rollback_on_failure_and_on_request() {
        let bench = Bench::new("rollback");
        let first = bench.deploy(&bench.target(None), "1");
        // A port nobody listens on: the health check fails and kit switches back.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let failing = bench.target(Some(format!("http://127.0.0.1:{port}/")));
        let failed = bench.deploy(&failing, "2");
        assert!(failed.failure.is_some() && failed.rolled_back);
        assert_eq!(failed.removed, vec![failed.release.clone()]);
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        assert_eq!(fs::read_to_string(bench.dir.join("host/after")).unwrap(), "1");
        assert_eq!(bench.releases(), vec![first.release.clone()]);
        // Keeps the first release through the fourth deploy below.
        let target = Target { keep: 3, ..bench.target(None) };
        let second = bench.deploy(&target, "3");
        let remote = Remote { ssh: &bench.ssh, target: &target, log: None, signal: &|| 0 };
        let rolled = rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!(
            (rolled.previous, rolled.release),
            (Some(second.release), first.release.clone())
        );
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        assert!(rollback(&remote, None, Duration::from_secs(1), &|_| {}).is_err());
        // The release rolled back from is newer, but the one live before the deploy wins.
        bench.deploy(&target, "4");
        let release = rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap().release;
        assert_eq!(release, first.release);
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn interrupt_in_each_phase() {
        let bench = Bench::new("interrupt");
        let host = bench.dir.join("host");
        let first = bench.deploy(&bench.target(None), "1");
        let term = |when: bool| if when { libc::SIGTERM } else { 0 };
        let entries = || fs::read_dir(host.join("releases")).unwrap().count();
        // Before the switch, while or after the release unpacks: it goes, current stays.
        let signal = || term(entries() > 2);
        let before = bench.deploy_until(&bench.target(None), "2", &signal, &|_| {}).unwrap();
        assert_eq!(before.interrupted, Some(Interrupt(libc::SIGTERM)));
        assert!(!before.switched && before.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        // The first release and its .previous file.
        assert_eq!(entries(), 2);
        assert!(!host.join("deploy.lock").exists());
        // While `after` runs for the new release: kit stops it and switches back.
        let after = "cat version > ../../after; [ \"$(cat version)\" = 1 ] || sleep 5";
        let target = Target { after: after.into(), ..bench.target(None) };
        let signal = || term(fs::read_to_string(host.join("after")).unwrap() == "3");
        let failed = bench.deploy_until(&target, "3", &signal, &|_| {}).unwrap();
        assert_eq!(failed.failure.as_deref(), Some("interrupted by SIGTERM"));
        assert!(failed.rolled_back && failed.error.is_none());
        assert_eq!(failed.removed, vec![failed.release.clone()]);
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        assert_eq!(fs::read_to_string(host.join("after")).unwrap(), "1");
        assert_eq!(bench.releases(), vec![first.release.clone()]);
        assert!(!host.join("deploy.lock").exists());
        // After the health check passed: the release stays live, and so do the old ones,
        // which keep = 1 would remove.
        let second = bench.deploy(&bench.target(None), "4");
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        thread::spawn(move || {
            for mut stream in server.incoming().map_while(Result::ok) {
                let _ = stream.read(&mut [0; 1024]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let target = Target { keep: 1, ..bench.target(Some(url.clone())) };
        // kit prints the answer as soon as the check passed.
        let passed = std::cell::Cell::new(false);
        let say = |line: String| passed.set(passed.get() || line.starts_with(&url));
        let good = bench.deploy_until(&target, "5", &|| term(passed.get()), &say).unwrap();
        assert_eq!((good.failure, good.interrupted), (None, Some(Interrupt(libc::SIGTERM))));
        assert!(good.removed.is_empty());
        assert_eq!(bench.live(), (format!("releases/{}", good.release), "5".into()));
        assert_eq!(bench.releases(), vec![first.release, second.release, good.release]);
        assert!(!host.join("deploy.lock").exists());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn lock_build_and_shared() {
        let bench = Bench::new("lock");
        let host = bench.dir.join("host");
        fs::create_dir_all(host.join("shared/data")).unwrap();
        fs::write(host.join("shared/data/kept"), "kept").unwrap();
        fs::write(bench.dir.join("repo/.gitignore"), "dist/\n").unwrap();
        bench.git(&["add", ".gitignore"]);
        let target = Target {
            build: "mkdir -p dist/sub && cp version dist/sub/".into(),
            publish: Some("dist".into()),
            shared: vec!["data".into()],
            after: String::new(),
            ..bench.target(None)
        };
        // A lock that another deploy holds stops this one before the upload.
        fs::create_dir_all(host.join("deploy.lock")).unwrap();
        fs::create_dir_all(host.join("releases/old.partial")).unwrap();
        assert!(bench.try_deploy(&target, "1").is_err());
        assert!(host.join("releases/old.partial").exists());
        assert!(!bench.dir.join("repo/dist").exists());
        Remote { ssh: &bench.ssh, target: &target, log: None, signal: &|| 0 }.unlock(None).unwrap();
        // A leftover kit cannot remove stays and stops nothing.
        let stuck = host.join("releases/stuck.partial/ro");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("file"), "").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = bench.try_deploy(&target, "2");
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o755)).unwrap();
        let release = host.join("releases").join(&outcome.unwrap().release);
        assert_eq!(fs::read_to_string(release.join("sub/version")).unwrap(), "2");
        assert_eq!(fs::read_to_string(release.join("data/kept")).unwrap(), "kept");
        assert!(!host.join("releases/old.partial").exists());
        assert!(!host.join("deploy.lock").exists());
        fs::remove_dir_all(&bench.dir).unwrap();
    }
}
