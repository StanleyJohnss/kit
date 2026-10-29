//! `kit deploy`: publishes the committed tree to a host over ssh. Each deploy unpacks into a
//! release directory of its own and points the `current` link at it with one rename; a failed
//! `after` command or health check points it back. The host's side is `deploy.sh`.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::output::{missing, print_json, short, size, usage};
use crate::project::{default_out, words};
use crate::tools;

const SCRIPT: &str = include_str!("deploy.sh");
const KEEP: usize = 5;
/// How long kit waits for ssh past `--timeout`, when `timeout` on the host stops `after`.
const AFTER_GRACE: Duration = Duration::from_secs(5);
/// The line kit writes to the log before the build and each call to the host.
const HEADER: &str = "== kit deploy ";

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
    /// Remove the lock an interrupted deploy or rollback left on the host.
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
    health: Option<String>,
}

/// deploy.sh on the host over ssh; its stderr goes to the log, or to kit's without one.
struct Remote<'a> {
    ssh: &'a Path,
    target: &'a Target,
    log: Option<&'a Path>,
}

#[derive(Default, Serialize)]
struct Outcome {
    release: String,
    bytes: u64,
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
    log: PathBuf,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let project = ctx.project.as_ref().filter(|project| project.git);
    let project = project.ok_or_else(|| usage("kit deploy runs in a git repository"))?;
    let target = Target::new(&project.config.deploy)?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let timeout = Duration::from_secs(args.timeout);
    let log_path = |action: &str| -> Result<PathBuf> {
        let dir = default_out(Some(project), "deploy")?;
        Ok(dir.join(format!("{}-{}-{action}.log", words(&target.host), utc_stamp())))
    };
    let say = |line: String| {
        if !ctx.json {
            println!("{line}");
        }
    };
    match args.command {
        None => {
            let log = log_path("deploy")?;
            let remote = Remote { ssh: &ssh, target: &target, log: Some(&log) };
            let outcome = deploy(&remote, &project.root, timeout, &say)?;
            if ctx.json {
                print_json(&outcome)?;
            }
            let live = match (&outcome.failure, &outcome.live, &outcome.previous) {
                (None, ..) => format!("{} is live", outcome.release),
                (Some(_), None, _) => "the release failed, and kit cannot tell what is live".into(),
                (Some(_), Some(live), None) if *live == outcome.release => {
                    "the release failed and stays live: there is none to roll back to".to_owned()
                }
                (Some(_), Some(live), _) if *live == outcome.release => {
                    "the release failed and stays live".to_owned()
                }
                (Some(_), Some(live), _) if outcome.rolled_back => {
                    format!("the release failed; {live} is live again")
                }
                (Some(_), Some(live), _) => format!("the release failed; {live} is live"),
            };
            match (&outcome.failure, &outcome.error) {
                (None, None) => Ok(()),
                (_, Some(error)) => bail!("{live}, but {error}; log in {}", log.display()),
                (Some(_), None) => bail!("{live}, log in {}", log.display()),
            }
        }
        Some(Command::Rollback { release }) => {
            let log = log_path("rollback")?;
            let remote = Remote { ssh: &ssh, target: &target, log: Some(&log) };
            let ((previous, release, health), unlocking) =
                remote.locked(|| rollback(&remote, release.as_deref(), timeout, &say))?;
            if ctx.json {
                print_json(&serde_json::json!({
                    "release": release, "previous": previous, "health": health, "log": log,
                }))?;
            }
            match unlocking {
                Some(error) => bail!("{release} is live, but {error}"),
                None => Ok(()),
            }
        }
        Some(Command::Unlock) => {
            let remote = Remote { ssh: &ssh, target: &target, log: None };
            remote.unlock(None)?;
            if ctx.json {
                return print_json(&serde_json::json!({ "unlocked": true }));
            }
            println!("{}:{}: unlocked", target.host, target.base);
            Ok(())
        }
        Some(Command::List) => {
            let remote = Remote { ssh: &ssh, target: &target, log: None };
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

/// Uploads HEAD as a new release, switches to it, runs `after` and the health check, and on a
/// failure switches back to the release that was live. Returns the failure in the outcome
/// rather than as an error, so the caller can print the outcome first.
fn deploy(
    remote: &Remote,
    root: &Path,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let target = remote.target;
    // git archive takes globs and pathspec magic (`:!docs`) as well; kit checks the plain
    // paths before it reaches the host.
    let plain = |path: &&String| !path.starts_with(':') && !path.contains(['*', '?', '[']);
    for path in target.paths.iter().filter(plain) {
        let object = format!("HEAD:./{}", path.trim_end_matches('/'));
        let found = Process::new("git")
            .arg("-C")
            .arg(root)
            .args(["cat-file", "-e", &object])
            .stderr(Stdio::null())
            .status()
            .context("running git")?;
        if !found.success() {
            return Err(usage(format!("kit.toml: [deploy] paths: {path} is not in HEAD")));
        }
    }
    // The build reads the working tree, so the release would hold changes HEAD lacks.
    if !target.build.is_empty() && !git(root, &["status", "--porcelain"])?.is_empty() {
        bail!("uncommitted changes would go into the build: commit them first");
    }
    // The lock comes before the build, so a second deploy cannot rewrite what this one packs.
    let (mut outcome, unlocking) = remote.locked(|| build_and_ship(remote, root, timeout, say))?;
    if let Some(error) = unlocking {
        let errors = outcome.error.take().into_iter().chain([error]);
        outcome.error = Some(errors.collect::<Vec<_>>().join("; "));
    }
    Ok(outcome)
}

/// Runs the build, packs the release and ships it; the caller holds the host's lock.
fn build_and_ship(
    remote: &Remote,
    root: &Path,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let target = remote.target;
    if !target.build.is_empty() {
        let start = Instant::now();
        let (stdout, stderr) = match remote.log_file("build", &[])? {
            Some(file) => (Stdio::from(file.try_clone()?), Stdio::from(file)),
            None => (Stdio::inherit(), Stdio::inherit()),
        };
        let status = Process::new("sh")
            .arg("-c")
            .arg(&target.build)
            .current_dir(root)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .status()
            .context("starting sh")?;
        if !status.success() {
            let code = status.code().map_or("a signal".to_owned(), |code| code.to_string());
            bail!("build exited with {code}{}", remote.last_line());
        }
        say(format!("built in {:.1}s", start.elapsed().as_secs_f64()));
    } else if target.publish.is_none()
        && !git(root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty()
    {
        say("uncommitted changes stay out: kit deploys HEAD".into());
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
    let release = format!("{}-{}", utc_stamp(), git(root, &["rev-parse", "--short", "HEAD"])?);
    ship(remote, &mut archive, &release, timeout, say)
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

/// Uploads the archive as `release` and goes on as `deploy` says, under the host's lock.
fn ship(
    remote: &Remote,
    archive: &mut Process,
    release: &str,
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
    let (code, bytes, _) = remote.call("unpack", &args, Some(input))?;
    let archived = archive.wait()?;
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
    say(format!(
        "{}:{}/current -> {release}, was {}",
        target.host,
        target.base,
        outcome.previous.as_deref().unwrap_or("none")
    ));
    outcome.failure = remote.after(timeout).unwrap_or_else(|error| Some(format!("{error:#}")));
    if outcome.failure.is_none()
        && let Some(url) = &target.health
    {
        match health(url, timeout) {
            Ok(seen) => {
                say(format!("{url}: {seen}"));
                outcome.health = Some(seen);
            }
            Err(seen) => {
                outcome.failure =
                    Some(format!("{url}: no 2xx answer in {}s: {seen}", timeout.as_secs()));
                outcome.health = Some(seen);
            }
        }
    }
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
        match remote.after(timeout) {
            Ok(None) => {}
            Ok(Some(failure)) => errors.push(failure),
            Err(error) => errors.push(format!("{error:#}")),
        }
        // A failed release leaves the list, so a later rollback cannot pick it.
        match remote.remove(&[&release]) {
            Ok(()) => say(format!("removed {release}")),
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
    match prune() {
        Ok(old) => outcome.removed = old,
        Err(error) => outcome.error = Some(format!("removing old releases failed: {error:#}")),
    }
    Ok(outcome)
}

/// Points `current` at `wanted`, or at the release that was live before the live one was
/// deployed, or else at the newest release older than it; runs `after` and the health check.
/// A failure is an error: kit does not switch forward again.
/// Returns the release that was live, the one now live and what the health check saw.
fn rollback(
    remote: &Remote,
    wanted: Option<&str>,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<(Option<String>, String, Option<String>)> {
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
    let previous = remote.switch(&release)?;
    say(format!(
        "{}:{}/current -> {release}, was {}",
        target.host,
        target.base,
        previous.as_deref().unwrap_or("none")
    ));
    if let Some(failure) = remote.after(timeout)? {
        bail!(failure);
    }
    let seen = match &target.health {
        Some(url) => {
            let seen = health(url, timeout).map_err(|seen| {
                anyhow::anyhow!("{url}: no 2xx answer in {}s: {seen}", timeout.as_secs())
            })?;
            say(format!("{url}: {seen}"));
            Some(seen)
        }
        None => None,
    };
    Ok((previous, release, seen))
}

/// The releases past the newest `keep`, oldest first, never one of `spared`: the live one and
/// the one a rollback goes back to.
fn stale(releases: &[String], spared: &[Option<String>], keep: usize) -> Vec<String> {
    let mut kept = 0;
    let mut old: Vec<String> = releases
        .iter()
        .rev()
        .filter(|release| {
            kept += 1;
            kept > keep && !spared.iter().flatten().any(|name| name == *release)
        })
        .cloned()
        .collect();
    old.reverse();
    old
}

impl Remote<'_> {
    /// Runs ACTION of deploy.sh with `args`, `input` on its stdin. Returns the exit code, the
    /// bytes of input sent and the stdout.
    fn call(
        &self,
        action: &str,
        args: &[&str],
        input: Option<ChildStdout>,
    ) -> Result<(Option<i32>, u64, String)> {
        let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
        let mut child = self.spawn(action, args, stdin, Stdio::piped())?;
        let writer = input.zip(child.stdin.take()).map(|(mut input, mut stdin)| {
            thread::spawn(move || io::copy(&mut input, &mut stdin).unwrap_or(0))
        });
        let output = child.wait_with_output()?;
        let bytes = writer.map_or(0, |writer| writer.join().unwrap_or(0));
        Ok((output.status.code(), bytes, String::from_utf8_lossy(&output.stdout).into_owned()))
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
            .spawn()
            .context("starting ssh")
    }

    /// The log opened for appending, with a header for `action` written: the header separates
    /// the steps, so an error quotes its own step's lines. None without a log.
    fn log_file(&self, action: &str, args: &[&str]) -> Result<Option<File>> {
        let Some(log) = self.log else { return Ok(None) };
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(log)
            .with_context(|| format!("writing {}", log.display()))?;
        writeln!(file, "{HEADER}{action} {}", args.join(" "))?;
        Ok(Some(file))
    }

    /// Runs `work` holding the host's lock, so no other deploy or rollback changes the host
    /// meanwhile. Returns its result and why unlocking failed, if it did; after a failed
    /// `work` that reason goes to stderr.
    fn locked<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<(T, Option<String>)> {
        let owner = owner();
        let (code, _, _) = self.call("lock", &[&owner], None)?;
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
                eprintln!("kit: {unlocking}");
                Err(error)
            }
            (Err(error), None) => Err(error),
        }
    }

    /// Removes the lock when `owner` holds it, or whoever holds it without `owner`.
    fn unlock(&self, owner: Option<&str>) -> Result<()> {
        let (code, _, _) = self.call("unlock", &Vec::from_iter(owner), None)?;
        self.check("unlock", code)
    }

    /// Runs `after` in `current`; `timeout` on the host stops it after `timeout`, and kit
    /// stops waiting a little later. Returns why it failed, or None.
    fn after(&self, timeout: Duration) -> Result<Option<String>> {
        if self.target.after.is_empty() {
            return Ok(None);
        }
        let seconds = timeout.as_secs().to_string();
        let args = [seconds.as_str(), &self.target.after];
        let mut child = self.spawn("after", &args, Stdio::null(), Stdio::null())?;
        let deadline = crate::output::deadline(timeout.saturating_add(AFTER_GRACE))?;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(100));
        };
        let host = &self.target.host;
        Ok(match status {
            Some(status) if status.success() => None,
            // `timeout`'s code, unless `after` exits with 124 itself.
            Some(status) if status.code() == Some(124) => Some(format!(
                "{host}: after did not finish in {}s and was stopped{}",
                timeout.as_secs(),
                self.last_line()
            )),
            Some(status) => {
                let code = status.code().map_or("a signal".to_owned(), |code| code.to_string());
                Some(format!("{host}: after exited with {code}{}", self.last_line()))
            }
            // kit stops waiting; the command may still run on the host.
            None => Some(format!(
                "{host}: after did not finish in {}s{}",
                timeout.as_secs(),
                self.last_line()
            )),
        })
    }

    fn remove(&self, names: &[&str]) -> Result<()> {
        let (code, _, _) = self.call("remove", names, None)?;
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
        let (code, _, stdout) = self.call("switch", &[release], None)?;
        self.check("switch", code)?;
        let Some(previous) = stdout.lines().find_map(|line| line.strip_prefix("switched ")) else {
            bail!("{}: switch printed no result", self.target.host);
        };
        Ok(Some(previous.trim()).filter(|name| !name.is_empty()).map(str::to_owned))
    }

    /// The live release, the one live before it was deployed, and every release, oldest first.
    fn list(&self) -> Result<(Option<String>, Option<String>, Vec<String>)> {
        let (code, _, stdout) = self.call("list", &[], None)?;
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
        if host.is_empty() || host.starts_with('-') || host.contains(char::is_whitespace) {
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
        if let Some(url) = &config.health {
            let scheme = url::Url::parse(url).map(|parsed| parsed.scheme().to_owned());
            if !matches!(scheme.as_deref(), Ok("http" | "https")) {
                return Err(usage(format!("kit.toml: [deploy] health {url}: not an http(s) URL")));
            }
        }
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
            health: config.health.clone(),
        })
    }
}

/// Asks `url` every half second until it answers with a 2xx status or `timeout` passes.
/// Returns what the last answer was, such as "answered 200 OK".
fn health(url: &str, timeout: Duration) -> Result<String, String> {
    // ring, a smaller build than reqwest's default provider, aws-lc.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // reqwest takes the proxy from the proxy variables and leaves out the hosts in NO_PROXY.
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let seen = match client
            .get(url)
            .timeout(left.clamp(Duration::from_millis(100), Duration::from_secs(5)))
            .send()
        {
            Ok(response) if response.status().is_success() => {
                return Ok(format!("answered {}", response.status()));
            }
            Ok(response) => format!("answered {}", response.status()),
            Err(error) => crate::wait::root(&error),
        };
        if Instant::now() >= deadline {
            return Err(seen);
        }
        thread::sleep(
            Duration::from_millis(500).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// A name kit gives a release, or one the host lists: no path separators, no leading dot.
fn release_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The trimmed stdout of a git command in `root`.
fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output =
        Process::new("git").arg("-C").arg(root).args(args).output().context("running git")?;
    if !output.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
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
    format!("kit on {machine}, pid {}, since {}", std::process::id(), utc_stamp())
}

/// YYYYMMDDTHHMMSSZ in UTC: release names sort by the time of the deploy.
fn utc_stamp() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let now = now as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and gmtime_r writes only into
    // the tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&now, &mut tm);
        tm
    };
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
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
            thread::sleep(Duration::from_millis(1100));
            fs::write(self.dir.join("repo/version"), version).unwrap();
            self.git(&["add", "version"]);
            self.git(&["commit", "-q", "-m", version]);
            let remote = Remote { ssh: &self.ssh, target, log: None };
            deploy(&remote, &self.dir.join("repo"), Duration::from_secs(1), &|_| {})
        }

        fn target(&self, health: Option<String>) -> Target {
            let base = self.dir.join("host").display().to_string();
            let after = "cat version > ../../after".into();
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
        let remote = Remote { ssh: &bench.ssh, target: &target, log: None };
        let first = bench.deploy(&target, "1");
        bench.deploy(&target, "2");
        rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
        // Three releases with keep = 2, but the first is the one a rollback goes back to.
        let third = bench.deploy(&target, "3");
        assert_eq!(third.previous.as_deref(), Some(first.release.as_str()));
        assert!(third.removed.is_empty());
        let (_, release, _) = rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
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
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        assert_eq!(fs::read_to_string(bench.dir.join("host/after")).unwrap(), "1");
        assert_eq!(bench.releases(), vec![first.release.clone()]);
        // Keeps the first release through the fourth deploy below.
        let target = Target { keep: 3, ..bench.target(None) };
        let second = bench.deploy(&target, "3");
        let remote = Remote { ssh: &bench.ssh, target: &target, log: None };
        let (previous, release, _) =
            rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!((previous, release), (Some(second.release), first.release.clone()));
        assert_eq!(bench.live(), (format!("releases/{}", first.release), "1".into()));
        assert!(rollback(&remote, None, Duration::from_secs(1), &|_| {}).is_err());
        // The release rolled back from is newer, but the one live before the deploy wins.
        bench.deploy(&target, "4");
        let (_, release, _) = rollback(&remote, None, Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!(release, first.release);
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
        Remote { ssh: &bench.ssh, target: &target, log: None }.unlock(None).unwrap();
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
