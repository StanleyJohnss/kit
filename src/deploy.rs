//! `kit deploy`: publishes the committed tree to a host over ssh. Each deploy unpacks into a
//! release directory of its own; the switch to it is a transaction that runs on the host
//! detached from the connection: it points the `current` link at the release with one rename,
//! runs `after`, and keeps the release only when kit confirms it healthy, else it switches back
//! on its own. The host's side is `deploy.sh`.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Ctx;
use crate::gitea::{batch_ssh, git, git_raw};
use crate::output::{Fail, missing, print_json, short, size, usage, usage_project};
use crate::project::{default_out, new_log, stamp, words};
use crate::shell::quote;
use crate::ssh::host_name;
use crate::{process, tools, wait};

const SCRIPT: &str = include_str!("deploy.sh");
const KEEP: usize = 5;
/// How long kit waits for the host past `--timeout`, when the host stops `after`.
const AFTER_GRACE: Duration = Duration::from_secs(5);
/// The least bound of a call to the host, whatever `--timeout` says.
const CALL: Duration = Duration::from_secs(60);
/// How long a poll of the transaction's state waits on the host for news.
const POLL_WAIT: u64 = 10;
/// How long the host waits for kit's verdict past `--timeout`, which bounds the health check.
const MARGIN: Duration = Duration::from_secs(60);
/// What to do about a lock a second signal left.
const UNLOCK: &str = "run kit deploy unlock once nothing deploys";
/// The line kit writes to the log before the build and each call to the host.
const HEADER: &str = "== kit deploy ";
/// How often kit checks on a call to the host, and for a signal.
const POLL: Duration = Duration::from_millis(20);
/// How long kit waits past the window it gives the pinned health check on the host: for ssh
/// to connect, up to its ConnectTimeout of 15 s through the proxy, for the second the host adds
/// to the window, and for the last curl of each URL, which may end a second past it. It stays
/// inside `MARGIN`, so kit has the host's answer while the host waits for the verdict.
const HEALTH_GRACE: Duration = Duration::from_secs(25);
/// The least time the verdict's attempts have once kit has the host's health answer: two
/// calls, each ssh connecting within its ConnectTimeout of 15 s.
const VERDICT_ROOM: Duration = Duration::from_secs(30);
// The health check ends up to a second past `--timeout`, as kit rounds the window up, and
// `HEALTH_GRACE` after that; the verdict's attempts then fit inside the host's wait.
const _: () = assert!(HEALTH_GRACE.as_secs() + 1 + VERDICT_ROOM.as_secs() <= MARGIN.as_secs());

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
    /// A URL, or a list of them, that must each answer with a 2xx status after the switch.
    health: Option<Urls>,
    /// The IP each health URL's host is pinned to, such as an origin behind a CDN.
    health_resolve: Option<String>,
    /// A PEM file of CA certificates the https:// health URLs may be signed by, besides the
    /// platform's; relative to the project root or absolute.
    health_cacert: Option<PathBuf>,
}

/// `[deploy] health`: one URL or a list of them.
#[derive(Debug, Deserialize)]
#[serde(untagged, expecting = "a URL or a list of URLs")]
enum Urls {
    One(String),
    Many(Vec<String>),
}

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    /// Seconds, up to a day, that `after` may run and the health check waits for a 2xx answer;
    /// the host waits 60 more for kit's verdict. It bounds each call to the host and an upload
    /// without progress too, but never to less than 60.
    #[arg(long, global = true, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86400))]
    timeout: u64,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Point `current` back at the release before it, or at RELEASE.
    Rollback { release: Option<String> },
    /// List the releases on the host, oldest first, and mark the live one.
    List,
    /// Remove the lock a stopped deploy or rollback, or a switch that ended without a result,
    /// left on the host; never while a switch runs there.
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
    /// The health URLs and their check; None without `health`.
    health: Option<Health>,
}

/// `[deploy] health` with `health_resolve` and `health_cacert`, checked when kit.toml is read.
struct Health {
    /// One URL or more, in kit.toml's order, each as written there and parsed.
    urls: Vec<(String, Url)>,
    /// `health_resolve`: the IP of each URL's host as the deploy host sees it. The check then
    /// runs on the host with curl: from box the proxy covers every public IP and picks the
    /// address by name.
    pin: Option<IpAddr>,
    /// `health_cacert`, a relative path below the project root; `build` expands `~/`.
    cacert: Option<PathBuf>,
    /// Built by `Target::prepare` on the deploy and rollback paths only, so `list` and
    /// `unlock` never stop on the CA file.
    check: Option<Check>,
}

enum Check {
    /// kit asks each URL from its machine, through the proxy, with one client; a check for
    /// each URL, in their order.
    Local(Vec<Arc<wait::Target>>),
    /// curl asks them on the host, pinned; with the CA file's PEM.
    Host(Option<Vec<u8>>),
}

/// deploy.sh on the host over ssh; its stderr goes to the log, or to kit's without one.
struct Remote<'a> {
    ssh: &'a Path,
    target: &'a Target,
    log: Option<&'a Path>,
    /// The last signal kit caught, or 0, and how many it caught: `process::interrupted` and
    /// `process::caught_count`, or a stand-in in the tests.
    signal: &'a (dyn Fn() -> (i32, u32) + Sync),
    /// How long the host waits for kit's verdict past `--timeout`.
    margin: Duration,
    /// The bound of each call to the host, `call_bound` of `--timeout`; of a poll of the state,
    /// past its wait on the host.
    limit: Duration,
    /// The bound of the upload while no byte goes out, and once the last went out: `limit`.
    upload: Duration,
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

/// How a wait for the transaction's state ended.
enum Polled {
    /// The state kit waited for, its last line, or the transaction ended without it.
    Reached,
    Interrupted(Interrupt),
    /// The deadline passed; the last failed call's error, if one failed.
    TimedOut(Option<String>),
}

/// The state lines of a transaction on the host, as far as kit read them.
#[derive(Default)]
struct Run {
    lines: Vec<String>,
    /// The transaction ended without its last line, or kit cannot tell that it runs.
    gone: bool,
    /// The host knows that it ended without its last line.
    over: bool,
}

impl Run {
    /// The rest of the first line that is `word` or starts with `word `.
    fn value(&self, word: &str) -> Option<&str> {
        self.lines.iter().find_map(|line| match line.strip_prefix(word) {
            Some("") => Some(""),
            Some(rest) => rest.strip_prefix(' '),
            None => None,
        })
    }

    /// The rests of every line that starts with `word `.
    fn values<'a>(&'a self, word: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.lines.iter().filter_map(move |line| line.strip_prefix(word)?.strip_prefix(' '))
    }

    /// The last line, `done OUTCOME LIVE`: the outcome and the release live at the end.
    fn done(&self) -> Option<(&str, Option<&str>)> {
        let rest = self.value("done")?;
        let (outcome, live) = rest.split_once(' ').unwrap_or((rest, ""));
        Some((outcome, Some(live.trim()).filter(|live| release_name(live))))
    }

    fn ended(&self) -> bool {
        self.gone || self.done().is_some()
    }

    /// Whether kit stops following: the last line came, or the host knows the end.
    fn finished(&self) -> bool {
        self.over || self.done().is_some()
    }
}

/// A step's first word and the rest, the last line of output the host recorded with it: `CODE
/// LINE` for `after`, `RELEASE LINE` for `back-failed`.
fn split(step: &str) -> (&str, &str) {
    step.split_once(' ').unwrap_or((step, ""))
}

/// `: LINE` for a line the host recorded, or nothing.
fn said(line: &str) -> String {
    let line = line.trim();
    if line.is_empty() { String::new() } else { format!(": {}", short(line)) }
}

#[derive(Default, Serialize)]
struct Outcome {
    /// The release kit uploaded or picked, or None before it named one.
    release: Option<String>,
    bytes: u64,
    /// The working tree had changes or untracked files, which the deploy leaves out.
    uncommitted: bool,
    /// The warning about changes outside a sub-project's folder that the build may have read,
    /// or that kit could not check for them.
    warning: Option<String>,
    /// The release that was live before, if any.
    previous: Option<String>,
    /// What the health check saw, or None without a `health` URL: with one URL what it saw,
    /// with a list `URL: SEEN` for each URL kit checked, failed ones included, joined with `; `.
    health: Option<String>,
    /// Each `health` URL and what kit saw of it, None when kit did not ask it, a signal ended
    /// its check or kit has no result of it; empty without `health`.
    health_checks: Vec<HealthSeen>,
    /// Why the release did not stay live.
    failure: Option<String>,
    /// The release live at the end, or None when kit cannot tell, as after a lock the host
    /// refused, or none is live.
    live: Option<String>,
    rolled_back: bool,
    removed: Vec<String>,
    /// What went wrong besides `failure`: switching back, `after` for the release switched
    /// back to, removing releases, letting the lock go.
    error: Option<String>,
    /// The signal that interrupted the deploy, or None.
    interrupted: Option<Interrupt>,
    /// Whether the outcome is final; false when kit left the transaction to the host, or the
    /// lock call failed, as whoever holds the lock may change what is live.
    settled: bool,
    /// Whether the transaction still ran on the host when kit stopped following it.
    #[serde(skip)]
    running: bool,
    /// Whether `current` was pointed at the release.
    #[serde(skip)]
    switched: bool,
    /// The lock call failed; `previous` is what the host answered was live then.
    #[serde(skip)]
    lock_failed: bool,
    /// Whether `failure` is the signal's, rather than a failure of its own.
    #[serde(skip)]
    signalled: bool,
    log: PathBuf,
}

/// A `health` URL and what kit saw of it, in `--json`.
#[derive(Serialize)]
struct HealthSeen {
    /// The URL as written in kit.toml.
    url: String,
    seen: Option<String>,
}

/// What the health check saw of each URL, in their order.
struct Checked {
    seen: Vec<Seen>,
    /// The signal that ended the check, if one did.
    signal: Option<Interrupt>,
    /// Why the host gave no line for a URL, when no signal ended the call.
    cause: Option<String>,
}

/// What the health check saw of a URL.
enum Seen {
    /// What it answered, `Ok` with a 2xx status, else why it failed.
    Answer(Result<String, String>),
    /// A signal ended its check, on kit's machine or the host, before an answer.
    Stopped,
    /// kit has no result of its check: the host gave no line for it, as when ssh failed.
    Missing,
}

impl Outcome {
    /// An outcome that logs to `log`, each of `target`'s health URLs not asked yet.
    fn new(target: &Target, log: Option<&Path>) -> Outcome {
        let urls = target.health.iter().flat_map(|health| &health.urls);
        let checks = urls.map(|(url, _)| HealthSeen { url: url.clone(), seen: None });
        Outcome {
            health_checks: checks.collect(),
            log: log.map(Path::to_path_buf).unwrap_or_default(),
            ..Outcome::default()
        }
    }

    /// Adds `error` to the errors.
    fn fail(&mut self, error: String) {
        let errors = self.error.take().into_iter().chain([error]);
        self.error = Some(errors.collect::<Vec<_>>().join("; "));
    }
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let project = ctx.project.as_ref().filter(|project| project.git);
    let project = project.ok_or_else(|| usage_project("kit deploy runs in a git repository"))?;
    // In a sub-project git runs in its folder, so `paths`, the archive of HEAD and the check
    // for changes cover that folder alone, relative to it.
    let mut target = Target::new(&project.config.deploy, &project.root)?;
    if matches!(args.command, None | Some(Command::Rollback { .. })) {
        target.prepare()?;
    }
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let timeout = Duration::from_secs(args.timeout);
    let limit = call_bound(timeout);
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
    let caught = || (process::interrupted(), process::caught_count());
    match args.command {
        None => {
            // A signal stops the step under way, and kit cleans up as `deploy` says before it
            // exits. The calls run in groups of their own, so a Ctrl-C reaches kit alone.
            let _signals = process::Signals::catch();
            // Checked before the log exists, so a stop on a bad path leaves no empty log.
            let head = check_head(&project.root, &target, &say, limit)?;
            let log = log_path("deploy")?;
            if let Some(warning) = &head.warning {
                // After SIGHUP the terminal may be gone, and eprintln! would panic.
                let _ = writeln!(io::stderr(), "kit: warning: {warning}");
                note(&log, "warning", warning);
            }
            let remote = Remote {
                ssh: &ssh,
                target: &target,
                log: Some(&log),
                signal: &caught,
                margin: MARGIN,
                limit,
                upload: limit,
            };
            let deployed = deploy(&remote, &project.root, head, timeout, &say);
            let outcome = deployed.map_err(|error| stopped_by(error, &log))?;
            if ctx.json {
                print(&outcome)?;
            }
            let live = summary(&outcome);
            match (outcome.interrupted, &outcome.failure, &outcome.error) {
                (Some(signal), _, error) => interrupted(signal, &live, error.as_deref(), &log),
                (None, None, None) => {
                    record(&log, &live);
                    Ok(())
                }
                (None, _, Some(error)) => failed(&log, format!("{live}, but {error}")),
                (None, Some(_), None) => failed(&log, live),
            }
        }
        Some(Command::Rollback { release }) => {
            let _signals = process::Signals::catch();
            let log = log_path("rollback")?;
            let remote = Remote {
                ssh: &ssh,
                target: &target,
                log: Some(&log),
                signal: &caught,
                margin: MARGIN,
                limit,
                upload: limit,
            };
            let rolled = rollback(&remote, release.as_deref(), timeout, &say);
            let outcome = rolled.map_err(|error| stopped_by(error, &log))?;
            if ctx.json {
                print(&serde_json::json!({
                    "release": outcome.release, "previous": outcome.previous,
                    "health": outcome.health, "health_checks": outcome.health_checks,
                    "failure": outcome.failure, "live": outcome.live,
                    "rolled_back": outcome.rolled_back, "error": outcome.error,
                    "interrupted": outcome.interrupted, "settled": outcome.settled, "log": log,
                }))?;
            }
            let live =
                unchanged(&outcome).unwrap_or_else(|| match (&outcome.live, outcome.settled) {
                    (_, false) => unsettled(&outcome, "rollback"),
                    (Some(live), true) => format!("{live} is live"),
                    (None, true) => "kit cannot tell what is live".to_owned(),
                });
            let to =
                outcome.release.as_ref().map_or(String::new(), |release| format!(" to {release}"));
            match (outcome.interrupted, &outcome.failure, &outcome.error) {
                (Some(signal), failure, error) => {
                    let line = match failure {
                        // A failure of its own, such as a lock the host refused.
                        Some(failure) if !outcome.signalled => {
                            format!(
                                "interrupted by {signal}; rollback{to} failed: {failure}; {live}"
                            )
                        }
                        _ => format!("interrupted by {signal}; {live}"),
                    };
                    interrupted(signal, &line, error.as_deref(), &log)
                }
                (None, None, None) => {
                    record(&log, &live);
                    Ok(())
                }
                (None, Some(failure), error) => {
                    let but =
                        error.as_ref().map_or(String::new(), |error| format!(", but {error}"));
                    failed(&log, format!("rollback{to} failed: {failure}; {live}{but}"))
                }
                (None, None, Some(error)) => failed(&log, format!("{live}, but {error}")),
            }
        }
        Some(Command::Unlock) => {
            let remote = Remote {
                ssh: &ssh,
                target: &target,
                log: None,
                signal: &caught,
                margin: MARGIN,
                limit,
                upload: limit,
            };
            remote.unlock(None)?;
            if ctx.json {
                return print_json(&serde_json::json!({ "unlocked": true }));
            }
            println!("{}:{}: unlocked", target.host, target.base);
            Ok(())
        }
        Some(Command::List) => {
            let remote = Remote {
                ssh: &ssh,
                target: &target,
                log: None,
                signal: &caught,
                margin: MARGIN,
                limit,
                upload: limit,
            };
            let listing = remote.list()?;
            if ctx.json {
                return print_json(&listing.json());
            }
            for line in listing.lines() {
                println!("{line}");
            }
            if listing.releases.is_empty() {
                println!("{}:{}: no releases", target.host, target.base);
            }
            Ok(())
        }
    }
}

/// The JSON of `value` on stdout; a stdout that is gone after SIGHUP is no error.
fn print(value: &impl Serialize) -> Result<()> {
    let _ = write!(io::stdout(), "{}", crate::output::json_text(value)?);
    Ok(())
}

/// What a deploy left live, for its last line.
fn summary(outcome: &Outcome) -> String {
    let release = outcome.release.as_deref().unwrap_or_default();
    let failed = match outcome.interrupted {
        Some(signal) => format!("interrupted by {signal}"),
        None => "the release failed".to_owned(),
    };
    if let Some(live) = unchanged(outcome) {
        return match &outcome.failure {
            // A failure of its own, such as a lock the host refused.
            Some(failure) if outcome.interrupted.is_some() && !outcome.signalled => {
                format!("{failed}; {failure}; {live}")
            }
            Some(failure) => format!("{failure}; {live}"),
            None => format!("{failed} before the switch; {live}"),
        };
    }
    if !outcome.settled {
        let left = unsettled(outcome, "switch");
        return match (outcome.interrupted, &outcome.failure) {
            (None, None) => left,
            _ => format!("{failed}; {left}"),
        };
    }
    match (&outcome.failure, &outcome.live, &outcome.previous) {
        (None, ..) if outcome.interrupted.is_some() => {
            format!("{release} is live and passed its checks; {failed}")
        }
        (None, Some(live), _) if live == release => format!("{release} is live"),
        (_, None, _) => format!("{failed}, and kit cannot tell what is live"),
        (_, Some(live), None) if live == release => {
            format!("{failed}; {release} stays live: there is none to roll back to")
        }
        (_, Some(live), _) if live == release => format!("{failed}; {release} stays live"),
        (_, Some(live), _) if outcome.rolled_back => format!("{failed}; {live} is live again"),
        (_, Some(live), _) => format!("{failed}; {live} is live"),
    }
}

/// What is live after a deploy or rollback that stopped before its switch, with `current` as
/// kit found it, or None for one whose switch started. After a failed lock call whoever holds
/// the lock may change what is live, so kit names only what the host answered then.
fn unchanged(outcome: &Outcome) -> Option<String> {
    if outcome.lock_failed {
        return Some(match &outcome.previous {
            Some(asked) => format!("{asked} was live when kit asked"),
            None => "kit cannot tell what is live".to_owned(),
        });
    }
    if !outcome.settled || outcome.switched {
        return None;
    }
    let live = outcome.live.as_deref();
    Some(live.map_or("current is unchanged".to_owned(), |live| format!("{live} is live")))
}

/// What kit can say of a transaction whose end it did not see: the host still ran it, or kit
/// cannot tell whether it runs, ended or started.
fn unsettled(outcome: &Outcome, what: &str) -> String {
    if outcome.running {
        let release = outcome.release.as_deref().unwrap_or_default();
        format!("kit left the {what} to {release} to the host")
    } else {
        "kit cannot tell what is live".to_owned()
    }
}

/// Appends kit's last line to the log, which outlives a terminal that closed.
fn record(log: &Path, line: &str) {
    note(log, "outcome", line);
}

/// Appends `line` under a header for `what` to the log.
fn note(log: &Path, what: &str, line: &str) {
    if let Ok((mut file, _)) = append(log) {
        let _ = writeln!(file, "{HEADER}{what}\n{line}");
    }
}

/// The log opened for appending at the start of a line: a newline goes first when the log does
/// not end with one, as the build's output may not. Returns the log's last line when it fits
/// in the last 256 bytes, else nothing.
fn append(log: &Path) -> io::Result<(File, Vec<u8>)> {
    let mut file = File::options().create(true).read(true).append(true).open(log)?;
    let length = file.metadata()?.len();
    let read = length.min(256);
    let mut tail = vec![0; read as usize];
    file.read_exact_at(&mut tail, length - read)?;
    let whole = read == length;
    if tail.pop().is_some_and(|byte| byte != b'\n') {
        file.write_all(b"\n")?;
        return Ok((file, Vec::new()));
    }
    let start = match tail.iter().rposition(|&byte| byte == b'\n') {
        Some(end) => end + 1,
        None if whole => 0,
        None => return Ok((file, Vec::new())),
    };
    Ok((file, tail.split_off(start)))
}

/// Records an error that ended a deploy or rollback before its outcome. After a signal it
/// prints the error, which `output::exit` would replace with "interrupted", and exits with
/// 128 + the signal.
fn stopped_by(error: anyhow::Error, log: &Path) -> anyhow::Error {
    let line = format!("{error:#}");
    match process::interrupted() {
        0 => {
            record(log, &line);
            error
        }
        signal => interrupted(Interrupt(signal), &line, None, log),
    }
}

/// Records how a deploy or rollback failed and returns it as the error.
fn failed(log: &Path, line: String) -> Result<()> {
    record(log, &line);
    bail!("{line}; log in {}", log.display())
}

/// Prints how an interrupted deploy or rollback ended and exits with 128 + the signal.
fn interrupted(signal: Interrupt, line: &str, error: Option<&str>, log: &Path) -> ! {
    let but = error.map_or(String::new(), |error| format!(", but {error}"));
    record(log, &format!("{line}{but}"));
    // After SIGHUP the terminal may be gone, and eprintln! would panic.
    let _ = writeln!(io::stderr(), "kit: {line}{but}; log in {}", log.display());
    crate::journal::finish(128 + signal.0);
    std::process::exit(128 + signal.0);
}

/// The commit `check_head` checked and what it found in the working tree.
#[derive(Debug)]
struct Head {
    /// The full SHA HEAD named before the lock. Without a `publish` directory the archive packs
    /// this commit's `paths`, whatever HEAD names later, and a build that moves HEAD gets a
    /// warning. With one the release holds the directory's files as they are on disk at the
    /// upload, which a checkout or write in another shell changes, and the SHA only names it;
    /// a build that moves HEAD stops the deploy before the upload.
    sha: String,
    /// Its short form, for the release's name.
    short: String,
    /// The `publish` directory's files listed before the lock when there is no build, so the
    /// archive takes them without a second walk.
    files: Option<Vec<(PathBuf, PathBuf)>>,
    /// Changes or untracked files under `paths`, which the deploy leaves out.
    uncommitted: bool,
    /// About changes outside a sub-project's folder that a build may read.
    warning: Option<String>,
}

/// Resolves HEAD once into the commit the deploy ships, checks that it has the plain `paths`
/// and returns whether the working tree has changes or untracked files under them, which the
/// deploy leaves out. With a `build` the working tree must be clean, and a build with a
/// `publish` directory gets a warning about changes outside a sub-project's folder; a `publish`
/// directory leaves nothing out, and without a `build` it is checked and listed here. `limit`
/// bounds the archive that checks the selection holds a file.
fn check_head(root: &Path, target: &Target, say: &dyn Fn(String), limit: Duration) -> Result<Head> {
    let (sha, short) = head_commit(root)?;
    // In a sub-project git runs in its folder, `prefix` below the toplevel. Before 2.41 git
    // archive run there applied .gitattributes and paths outside it wrongly. An untracked
    // folder would go up as an empty release; a publish directory is packed from disk.
    // Untrimmed: a folder's name may start with a space, and status paths must match it.
    let prefix = git_raw(root, &["rev-parse", "--show-prefix"])?;
    let prefix = prefix.trim_end_matches('\n');
    if !prefix.is_empty() {
        if !git_since(root, (2, 41))? {
            return Err(missing(
                "kit deploy in a sub-project needs git 2.41 or later, whose git archive applies \
                 .gitattributes and paths in a subdirectory correctly",
            ));
        }
        let tree = format!("{sha}:./");
        if target.publish.is_none() && git(root, &["cat-file", "-e", &tree]).is_err() {
            return Err(usage(format!("{prefix} is not in HEAD: commit the sub-project first")));
        }
    }
    for path in &target.paths {
        let magic = path.strip_prefix(":(").and_then(|rest| rest.split_once(')'));
        let top = path.starts_with(":/")
            || magic.is_some_and(|(words, _)| words.split(',').any(|word| word == "top"));
        let up = path.split('/').any(|part| part == "..");
        if up || (top && !prefix.is_empty()) {
            return Err(usage(format!(
                "kit.toml: [deploy] paths: {path} reaches outside the project's folder"
            )));
        }
    }
    // git archive takes globs and pathspec magic (`:!docs`) as well; kit checks the plain
    // paths before it reaches the host.
    let plain = |path: &&String| !path.starts_with(':') && !path.contains(['*', '?', '[']);
    for path in target.paths.iter().filter(plain) {
        let object = format!("{sha}:./{}", path.trim_end_matches('/'));
        if git(root, &["cat-file", "-e", &object]).is_err() {
            return Err(usage(format!("kit.toml: [deploy] paths: {path} is not in HEAD")));
        }
    }
    // git archive takes each pathspec alone, so `app` with `:!app`, or a folder whose files are
    // all export-ignore, passes it and packs an empty release.
    if target.publish.is_none() && !archive_has_file(root, &sha, &target.paths, limit)? {
        return Err(usage(if target.paths.is_empty() {
            "the release would be empty: the archive of HEAD here holds no file (all of them \
             export-ignore, submodules only, or an empty tree)"
                .to_owned()
        } else {
            let paths = target.paths.join(" ");
            format!("kit.toml: [deploy] paths: {paths} select no file of HEAD")
        }));
    }
    // Without a build the directory ships as it is now, so it is checked before the host, as
    // `paths` are.
    let files = match target.publish.as_ref().filter(|_| target.build.is_empty()) {
        Some(publish) => match published(root, target, publish)? {
            Published::Files(files) => Some(files),
            Published::Refused(why) => return Err(usage(why)),
        },
        None => None,
    };
    // The build reads the working tree, so the release would hold changes HEAD lacks. `.` is
    // the project's folder, a sub-project's alone.
    if !target.build.is_empty() {
        // A build that reads files outside the sub-project's folder takes their changes into the
        // publish directory; without one the release is HEAD's. One status of the whole
        // repository, split by the folder, finds both; the outside ones only warn, and a git
        // error there warns as well and falls back to the folder, unless a signal stopped git.
        let status = |scope| {
            let status = ["status", "--porcelain", "-z", "--untracked-files=normal", "--", scope];
            git_raw(root, &status)
        };
        let whole = !prefix.is_empty() && target.publish.is_some();
        let mut warning = None;
        let changes = match status(if whole { ":/" } else { "." }) {
            Ok(changes) => changes,
            Err(error) if whole && process::interrupted() == 0 => {
                warning = Some(format!("no check for changes outside {prefix}: {error:#}"));
                status(".")?
            }
            Err(error) => return Err(error),
        };
        let (inside, outside) = split_status(&changes, prefix);
        if inside {
            bail!("uncommitted changes would go into the build: commit them first");
        }
        if let Some(files) = few(&outside) {
            warning = Some(format!(
                "uncommitted changes outside {prefix} ({files}): a build that reads them puts \
                 them into the release"
            ));
        }
        return Ok(Head { sha, short, files, uncommitted: false, warning });
    }
    if target.publish.is_some() {
        return Ok(Head { sha, short, files, uncommitted: false, warning: None });
    }
    // Untracked files count too, whatever status.showUntrackedFiles says: a build directory
    // git does not ignore stays out as well. Only the deployed paths matter.
    // Without a path that names a part of the folder, such as with exclusions alone, git status
    // would look at the whole repository: `.` keeps it to the project's folder.
    let excluded = |path: &String| {
        let magic = path.strip_prefix(":(").and_then(|rest| rest.split_once(')'));
        path.starts_with(":!")
            || path.starts_with(":^")
            || magic.is_some_and(|(words, _)| words.split(',').any(|word| word == "exclude"))
    };
    let mut status = vec!["status", "--porcelain", "--untracked-files=normal", "--"];
    status.extend(target.paths.iter().map(String::as_str));
    if target.paths.iter().all(excluded) {
        status.push(".");
    }
    let uncommitted = !git(root, &status)?.is_empty();
    if uncommitted {
        say("uncommitted changes and untracked files stay out: kit deploys HEAD".into());
    }
    Ok(Head { sha, short, files, uncommitted, warning: None })
}

/// HEAD's commit, its full and short SHA, from one git call. A HEAD that names no commit yet,
/// an unborn branch, is a bad setting that names the fix; any other failure keeps git's message.
fn head_commit(root: &Path) -> Result<(String, String)> {
    let named = match git(root, &["rev-parse", "HEAD^{commit}", "--short", "HEAD^{commit}"]) {
        Ok(named) => named,
        Err(error) => {
            // Unborn: HEAD names a branch, and nothing resolves it.
            let unborn = git(root, &["symbolic-ref", "-q", "HEAD"]).is_ok()
                && git(root, &["rev-parse", "-q", "--verify", "HEAD"]).is_err();
            if unborn {
                return Err(usage("HEAD names no commit yet: commit first, then kit deploy"));
            }
            return Err(error);
        }
    };
    match named.split_once('\n') {
        Some((sha, short)) => Ok((sha.to_owned(), short.to_owned())),
        None => bail!("reading HEAD's SHA from {named:?}"),
    }
}

/// Splits `git status --porcelain -z`, whose paths are relative to the toplevel, by the folder
/// `prefix`: whether a change lies inside it, and the paths of those outside. A rename or copy
/// counts on each side its two paths lie.
fn split_status<'a>(status: &'a str, prefix: &str) -> (bool, Vec<&'a str>) {
    let (mut inside, mut outside) = (false, Vec::new());
    let mut fields = status.split('\0').filter(|field| !field.is_empty());
    while let Some(entry) = fields.next() {
        let (code, path) = (entry.get(..2).unwrap_or_default(), entry.get(3..).unwrap_or_default());
        let from = if code.contains(['R', 'C']) { fields.next() } else { None };
        for path in [Some(path), from].into_iter().flatten() {
            // An untracked directory that holds the folder lies on both sides.
            let holds = path.ends_with('/') && prefix.starts_with(path);
            inside |= holds || path.starts_with(prefix);
            if !path.starts_with(prefix) {
                outside.push(path);
            }
        }
    }
    (inside, outside)
}

/// The first few of `paths` and how many more, or None without any.
fn few(paths: &[&str]) -> Option<String> {
    const SHOWN: usize = 3;
    let shown = paths.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", ");
    match paths.len() {
        0 => None,
        count if count <= SHOWN => Some(shown),
        count => Some(format!("{shown} and {} more", count - SHOWN)),
    }
}

/// Whether the archive of `sha` with `paths`, as `build_and_ship` packs it, holds an entry other
/// than a directory: git archive keeps the directory of files it leaves out as export-ignore.
/// kit reads the tar's headers up to the first such entry and stops git's group there. git runs
/// under `limit`, as it may fetch blobs in a partial clone, never prompts, and its messages are
/// in English, so kit can tell a refused pathspec. A signal ends it with an error that
/// `output::exit` reports as interrupted.
fn archive_has_file(root: &Path, sha: &str, paths: &[String], limit: Duration) -> Result<bool> {
    let mut archive = Process::new("git");
    archive.arg("-C").arg(root).args(["archive", "--format=tar", sha, "--"]).args(paths);
    archive.env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0");
    if let Some(ssh) = batch_ssh(root) {
        archive.env("GIT_SSH_COMMAND", ssh);
    }
    let mut scan = ArchiveScan::default();
    let ran = process::run_streamed(&mut archive, limit, |chunk| scan.feed(chunk));
    // A signal wins over a file found in the same round: the deploy stops before the lock.
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    if scan.found {
        return Ok(true);
    }
    let ran = ran.context("running git archive")?;
    let Some(status) = ran.status else {
        bail!("git archive HEAD did not end in {}s", limit.as_secs());
    };
    if scan.bad {
        bail!("reading git archive's output: a header without a size");
    }
    if !status.success() {
        let stderr = String::from_utf8_lossy(&ran.err);
        let said = said(stderr.lines().last().unwrap_or_default());
        // A pathspec git refuses is a bad setting; a broken repository is not.
        if stderr.contains("pathspec") {
            return Err(usage(format!("kit.toml: [deploy] paths: git archive refuses them{said}")));
        }
        bail!("git archive HEAD failed{said}");
    }
    Ok(false)
}

/// A tar read as it comes, up to its first entry other than a directory; past its end, two
/// blocks of zeros, or a header kit cannot read, it takes no more.
#[derive(Default)]
struct ArchiveScan {
    /// The header read so far.
    header: Vec<u8>,
    /// The bytes of an entry's data still to skip.
    skip: u64,
    found: bool,
    end: bool,
    bad: bool,
}

impl ArchiveScan {
    /// Reads `chunk`; returns whether the archive holds a file.
    fn feed(&mut self, mut chunk: &[u8]) -> bool {
        while !chunk.is_empty() && !(self.found || self.end || self.bad) {
            if self.skip > 0 {
                let skipped = chunk.len().min(usize::try_from(self.skip).unwrap_or(usize::MAX));
                self.skip -= skipped as u64;
                chunk = &chunk[skipped..];
                continue;
            }
            let taken = chunk.len().min(512 - self.header.len());
            self.header.extend_from_slice(&chunk[..taken]);
            chunk = &chunk[taken..];
            if self.header.len() < 512 {
                break;
            }
            let header = std::mem::take(&mut self.header);
            if header.iter().all(|&byte| byte == 0) {
                self.end = true;
            } else if !matches!(header[156], b'g' | b'x' | b'5') {
                // Not a pax header, global (`g`) or of the next entry (`x`), nor a directory.
                self.found = true;
            } else {
                // Their data, rounded up to whole blocks, is skipped.
                let size = std::str::from_utf8(&header[124..136]).ok().and_then(|size| {
                    u64::from_str_radix(size.trim_matches(|c: char| c == '\0' || c == ' '), 8).ok()
                });
                match size {
                    Some(size) => self.skip = size.div_ceil(512) * 512,
                    None => self.bad = true,
                }
            }
        }
        self.found
    }
}

/// Whether git is `wanted` (major, minor) or later, read from `git version` (`git version
/// 2.39.5 (Apple Git-154)`).
fn git_since(root: &Path, wanted: (u32, u32)) -> Result<bool> {
    let text = git(root, &["version"])?;
    match tools::major_minor(&text) {
        Some(version) => Ok(version >= wanted),
        None => bail!("reading git's version from {text:?}"),
    }
}

/// Uploads `head` as a new release and switches to it in a transaction on the host. Returns the
/// failure and the signal in the outcome rather than as an error, so the caller can print the
/// outcome first; only bad settings and a missing program are errors.
fn deploy(
    remote: &Remote,
    root: &Path,
    mut head: Head,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let owner = owner();
    let mut outcome = Outcome {
        uncommitted: head.uncommitted,
        warning: head.warning.take(),
        ..Outcome::new(remote.target, remote.log)
    };
    // The lock comes before the build, so a second deploy cannot rewrite what this one packs.
    let (live, locked) = remote.lock(&owner);
    if let Err(error) = locked {
        // A host that lacks a program refuses before it takes the lock.
        if error.downcast_ref::<Fail>().is_some() {
            return Err(error);
        }
        lock_failed(&mut outcome, live, &error, remote);
        return Ok(outcome);
    }
    let shipped = build_and_ship(remote, root, &head, &owner, timeout, &mut outcome, say);
    // Once the transaction started, it lets the lock go.
    if !matches!(shipped, Ok(true)) {
        remote.let_go(&owner, &mut outcome);
    }
    match shipped {
        Ok(true) => {}
        // A signal stopped the deploy before the switch.
        Ok(false) => unswitched(&mut outcome, live),
        Err(error) => stopped_before(remote, &mut outcome, live, error)?,
    }
    // A signal after the transaction started stopped nothing on the host, but kit exits with it.
    outcome.interrupted = outcome.interrupted.or_else(|| remote.interrupt());
    Ok(outcome)
}

/// A deploy or rollback whose lock call failed, with `asked` live when the host answered it.
/// The outcome stays unsettled, as whoever holds the lock may change what is live.
fn lock_failed(
    outcome: &mut Outcome,
    asked: Option<String>,
    error: &anyhow::Error,
    remote: &Remote,
) {
    outcome.failure = Some(format!("{error:#}"));
    outcome.lock_failed = true;
    outcome.previous = asked;
    outcome.interrupted = remote.interrupt();
}

/// A deploy or rollback that ended under its lock before its switch, with `live` live: `current`
/// is as it was.
fn unswitched(outcome: &mut Outcome, live: Option<String>) {
    outcome.settled = true;
    outcome.previous.clone_from(&live);
    outcome.live = live;
}

/// Makes `error`, which stopped a deploy or rollback under its lock and before its switch, the
/// outcome's failure. Bad settings and a missing program stay errors, which exit 2 and 3
/// without the outcome; a failure to let the lock go is then a warning.
fn stopped_before(
    remote: &Remote,
    outcome: &mut Outcome,
    live: Option<String>,
    error: anyhow::Error,
) -> Result<()> {
    if error.downcast_ref::<Fail>().is_some() {
        if let Some(unlocking) = outcome.error.take() {
            remote.warn(&unlocking);
        }
        return Err(error);
    }
    outcome.failure = Some(format!("{error:#}"));
    unswitched(outcome, live);
    Ok(())
}

/// Runs the build, packs the release, ships it and starts the transaction; the caller holds the
/// host's lock. Without a `publish` directory the release holds the `paths` of `head`'s commit,
/// and a build that moved HEAD off it gets a warning. With one it holds the directory's files
/// as they are on disk at the upload, after the build or as `check_head` listed them without
/// one, and a build that moved HEAD stops the deploy before the upload. Either way the release
/// is named after `head`'s commit. Returns whether the transaction started, which then lets the
/// lock go.
fn build_and_ship(
    remote: &Remote,
    root: &Path,
    head: &Head,
    owner: &str,
    timeout: Duration,
    outcome: &mut Outcome,
    say: &dyn Fn(String),
) -> Result<bool> {
    let target = remote.target;
    // A signal before or while kit took the lock.
    if let Some(signal) = remote.interrupt() {
        stopped(remote, None, signal, outcome);
        return Ok(false);
    }
    if !target.build.is_empty() {
        let start = Instant::now();
        let (stdout, stderr) = match remote.log_file("build", &[])? {
            Some(file) => (Stdio::from(file.try_clone()?), Stdio::from(file)),
            None => (Stdio::inherit(), Stdio::inherit()),
        };
        let mut build = Process::new("sh");
        build.arg("-c").arg(&target.build).current_dir(root);
        build.stdin(Stdio::null()).stdout(stdout).stderr(stderr);
        let mut build = process::own_group(&mut build).spawn().context("starting sh")?;
        let status = match remote.finish(&mut build, 1, &|| None)? {
            Waited::Exited(status) => status,
            Waited::Interrupted(signal) => {
                stopped(remote, None, signal, outcome);
                return Ok(false);
            }
            Waited::TimedOut => unreachable!("the build has no deadline"),
        };
        if !status.success() {
            let code = status.code().map_or("a signal".to_owned(), |code| code.to_string());
            bail!("build exited with {code}{}", remote.last_line());
        }
        say(format!("built in {:.1}s", start.elapsed().as_secs_f64()));
        // A signal while the build ended.
        if let Some(signal) = remote.interrupt() {
            stopped(remote, None, signal, outcome);
            return Ok(false);
        }
        // Under the lock any failure here fails the deploy with its log and outcome, an unborn
        // HEAD included.
        let read = head_commit(root);
        let (now, moved) =
            read.map_err(|error| anyhow!("reading HEAD after the build: {error:#}"))?;
        if now != head.sha {
            // The release is named after the checked commit, so a build that commits, or a
            // commit in another shell, would put a `publish` directory made of another commit
            // live under its name. The archive of `paths` holds the checked commit anyway.
            if target.publish.is_some() {
                bail!(
                    "HEAD moved during the build ({} -> {moved}): kit ships only the commit it \
                     checked; commit before kit deploy, not in [deploy] build",
                    head.short
                );
            }
            let line = format!(
                "HEAD moved during the build ({} -> {moved}); the release holds {}, the checked \
                 commit",
                head.short, head.short
            );
            // After SIGHUP the terminal may be gone, and eprintln! would panic.
            let _ = writeln!(io::stderr(), "kit: warning: {line}");
            if let Some(log) = remote.log {
                note(log, "warning", &line);
            }
            // Without `publish` check_head gives no warning, so this one takes the field.
            outcome.warning = Some(line);
        }
    }
    let mut archive = Process::new("git");
    archive.arg("-C").arg(root).args(["archive", "--format=tar.gz"]);
    match &target.publish {
        None => {
            archive.args([head.sha.as_str(), "--"]).args(&target.paths);
        }
        Some(publish) => {
            let walked;
            let files = match &head.files {
                Some(files) => files,
                None => match published(root, target, publish)? {
                    Published::Files(files) => {
                        walked = files;
                        &walked
                    }
                    // Under the lock a stop fails the deploy with its log and outcome, as a
                    // failed build does.
                    Published::Refused(why) => bail!(why),
                },
            };
            // A file goes in under the last --prefix before it and its own name.
            let mut prefix = None;
            for (parent, file) in files {
                if prefix != Some(parent) {
                    let mut arg = OsString::from("--prefix=");
                    if !parent.as_os_str().is_empty() {
                        arg.push(parent);
                        arg.push("/");
                    }
                    archive.arg(arg);
                    prefix = Some(parent);
                }
                let mut arg = OsString::from("--add-file=");
                arg.push(file);
                archive.arg(arg);
            }
            // The empty tree, so the release holds only the files added above.
            archive.arg(git(root, &["hash-object", "-t", "tree", "/dev/null"])?);
        }
    }
    outcome.release = Some(format!("{}-{}", stamp(true), head.short));
    ship(remote, &mut archive, owner, timeout, outcome, say)
}

/// What the `publish` directory gives the release.
enum Published {
    /// Its files with their parents relative to it, as `walk` lists them.
    Files(Vec<(PathBuf, PathBuf)>),
    /// Why it makes no release: a bad setting before the lock (exit 2), and a failed deploy,
    /// with the log and the outcome, after the build (exit 1).
    Refused(String),
}

/// What the `publish` directory gives the release. It gives none when it is not a directory,
/// when it holds anything but regular files, directories and links to regular files, which git
/// archive refuses, and when it holds no file: git archive would pack the empty tree alone, and
/// the switch would put an empty release live.
fn published(root: &Path, target: &Target, publish: &str) -> Result<Published> {
    let dir = root.join(publish);
    let built = if target.build.is_empty() { "" } else { " after the build" };
    if !dir.is_dir() {
        let shown = dir.display();
        let why = format!("kit.toml: [deploy] publish: {shown} is not a directory{built}");
        return Ok(Published::Refused(why));
    }
    let mut files = Vec::new();
    if let Some(link) = walk(&dir, Path::new(""), &mut files)? {
        return Ok(Published::Refused(format!("kit.toml: [deploy] publish: {link}{built}")));
    }
    if files.is_empty() {
        let why = format!("the release would be empty: {publish}/ holds no file{built}");
        return Ok(Published::Refused(why));
    }
    Ok(Published::Files(files))
}

/// Lists the files below `dir` with their parents relative to it. git archive --add-file takes
/// a regular file alone and follows a link to one, so anything else, a link to a directory, a
/// FIFO, a socket, a device or a link to one, and a link kit cannot follow, stops the walk,
/// which returns what that entry is.
fn walk(dir: &Path, parent: &Path, files: &mut Vec<(PathBuf, PathBuf)>) -> Result<Option<String>> {
    use std::os::unix::fs::FileTypeExt;
    let here = dir.join(parent);
    let entries = std::fs::read_dir(&here).with_context(|| format!("reading {}", here.display()));
    let mut entries = entries?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if let Some(refused) = walk(dir, &parent.join(entry.file_name()), files)? {
                return Ok(Some(refused));
            }
            continue;
        }
        let path = entry.path();
        let shown = path.display();
        let link = if kind.is_symlink() { "a link to " } else { "" };
        let meta = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) if kind.is_symlink() => {
                return Ok(Some(format!("{shown} is a link kit cannot follow ({error})")));
            }
            Err(error) => return Ok(Some(format!("{shown} cannot be read ({error})"))),
        };
        if !meta.is_file() {
            let what = meta.file_type();
            let what = if what.is_dir() {
                "a directory"
            } else if what.is_fifo() {
                "a FIFO"
            } else if what.is_socket() {
                "a socket"
            } else if what.is_block_device() || what.is_char_device() {
                "a device"
            } else {
                "no regular file"
            };
            return Ok(Some(format!("{shown} is {link}{what}, which git archive cannot add")));
        }
        files.push((parent.to_path_buf(), path));
    }
    Ok(None)
}

/// A deploy a signal stopped before the transaction: `release`, when kit got as far as
/// uploading it, is removed, so a rollback cannot pick a release that was never live. A second
/// signal leaves it.
fn stopped(remote: &Remote, release: Option<&str>, signal: Interrupt, outcome: &mut Outcome) {
    outcome.failure = Some(format!("interrupted by {signal} before the switch"));
    outcome.signalled = true;
    outcome.interrupted = Some(signal);
    outcome.settled = true;
    let Some(release) = release else { return };
    if remote.hurried() {
        outcome.fail(format!("{release} stays in releases/ after a second signal"));
    } else if let Err(error) = remote.remove(&[release]) {
        outcome.fail(format!("{release} stays in releases/: {error:#}"));
    }
}

/// Uploads the archive as the outcome's release and starts the transaction that switches to
/// it. A signal before the start stops the upload and removes the release. Returns whether
/// the transaction started.
fn ship(
    remote: &Remote,
    archive: &mut Process,
    owner: &str,
    timeout: Duration,
    outcome: &mut Outcome,
    say: &dyn Fn(String),
) -> Result<bool> {
    let target = remote.target;
    let release = outcome.release.clone().unwrap_or_default();
    let start = Instant::now();
    let mut archive = archive.stdout(Stdio::piped()).spawn().context("starting git archive")?;
    let input = archive.stdout.take().context("git archive without stdout")?;
    let mut args = vec![release.as_str()];
    args.extend(target.shared.iter().map(String::as_str));
    let called = remote.call("unpack", &args, Some(Box::new(input)), 1, Some(remote.upload));
    // git archive ends with the upload, also one that failed.
    if remote.interrupt().is_some() || called.is_err() {
        let _ = archive.kill();
    }
    let archived = archive.wait()?;
    let (code, bytes, stalled) = match called {
        Ok((code, bytes, _)) => (code, bytes, None),
        Err(error) if error.downcast_ref::<Stalled>().is_some() => (None, 0, Some(error)),
        Err(error) => return Err(error),
    };
    if let Some(signal) = remote.interrupt() {
        stopped(remote, Some(&release), signal, outcome);
        return Ok(false);
    }
    let checked = match stalled {
        Some(error) => Err(anyhow!("{}: {error}", target.host)),
        None => remote.check("unpack", code),
    };
    // The host's error first: when the host stops reading, git archive dies of SIGPIPE.
    if let Err(error) = checked {
        // ssh failed, died or stalled, perhaps after the host unpacked the whole release, which
        // was never live.
        if matches!(code, None | Some(255))
            && let Err(removing) = remote.remove(&[&release])
        {
            bail!("{error:#}; {release} may stay in releases/: {removing:#}");
        }
        return Err(error);
    }
    if !archived.success() {
        // The host may have unpacked the part git wrote before it failed.
        match remote.remove(&[&release]) {
            Ok(()) => bail!("git archive failed"),
            Err(removing) => {
                bail!("git archive failed; {release} stays in releases/: {removing:#}")
            }
        }
    }
    outcome.bytes = bytes;
    say(format!(
        "{}:{}/releases/{release}: {} in {:.1}s",
        target.host,
        target.base,
        size(bytes),
        start.elapsed().as_secs_f64()
    ));
    if let Some(signal) = remote.interrupt() {
        stopped(remote, Some(&release), signal, outcome);
        return Ok(false);
    }
    let id = run_id();
    match remote.start(&id, "deploy", &release, owner, timeout) {
        Started::Yes => {}
        // A release that never went live leaves the list, so a later rollback cannot pick it.
        Started::No(error) => match remote.remove(&[&release]) {
            Ok(()) => return Err(error),
            Err(removing) => bail!("{error:#}; {release} stays in releases/: {removing:#}"),
        },
        Started::Unknown(error) => {
            outcome.fail(error);
            return Ok(true);
        }
    }
    transaction(remote, &id, timeout, outcome, say);
    Ok(true)
}

/// Points `current` at `wanted`, or at the release a bare rollback goes back to
/// (`Listing::rollback`), in the same transaction as a deploy: a failed `after` or health check
/// switches back to the release that was live.
fn rollback(
    remote: &Remote,
    wanted: Option<&str>,
    timeout: Duration,
    say: &dyn Fn(String),
) -> Result<Outcome> {
    let target = remote.target;
    let owner = owner();
    let mut outcome = Outcome::new(target, remote.log);
    let (asked, locked) = remote.lock(&owner);
    if let Err(error) = locked {
        // A host that lacks a program refuses before it takes the lock.
        if error.downcast_ref::<Fail>().is_some() {
            return Err(error);
        }
        lock_failed(&mut outcome, asked, &error, remote);
        return Ok(outcome);
    }
    let picked = remote.list().and_then(|listing| {
        let release = match wanted {
            Some(name) if listing.releases.iter().any(|release| release == name) => name.to_owned(),
            Some(name) => {
                return Err(usage(format!("{name}: no such release on {}", target.host)));
            }
            // Never by name: the newest older release may be the one rolled back from.
            None => listing.rollback().cloned().with_context(|| {
                let host = &target.host;
                let current = &listing.current;
                match &listing.live {
                    Some(live) if listing.releases.contains(live) => format!(
                        "{host}: no record of the release before {live}: name one (kit deploy list)"
                    ),
                    _ if current.is_empty() => {
                        format!("{host}: nothing is live: name a release (kit deploy list)")
                    }
                    _ => format!(
                        "{host}: current points at {current:?}, not at a release kit lists: \
                         name one (kit deploy list)"
                    ),
                }
            })?,
        };
        Ok((release, listing.live))
    });
    let (release, live) = match picked {
        Ok(picked) => picked,
        Err(error) => {
            // A signal stopped the list: current is unchanged, and kit prints the outcome.
            if let Some(signal) = remote.interrupt() {
                outcome.failure = Some(format!("interrupted by {signal} before the switch"));
                outcome.signalled = true;
                outcome.interrupted = Some(signal);
                remote.let_go(&owner, &mut outcome);
                unswitched(&mut outcome, asked);
                return Ok(outcome);
            }
            remote.let_go(&owner, &mut outcome);
            stopped_before(remote, &mut outcome, asked, error)?;
            // A signal while kit let the lock go keeps the failure.
            outcome.interrupted = remote.interrupt();
            return Ok(outcome);
        }
    };
    outcome.release = Some(release.clone());
    outcome.previous = live.clone();
    outcome.live = live;
    outcome.settled = true;
    if let Some(signal) = remote.interrupt() {
        outcome.interrupted = Some(signal);
        remote.let_go(&owner, &mut outcome);
        return Ok(outcome);
    }
    let id = run_id();
    match remote.start(&id, "rollback", &release, &owner, timeout) {
        Started::Yes => transaction(remote, &id, timeout, &mut outcome, say),
        Started::No(error) => {
            remote.let_go(&owner, &mut outcome);
            let live = outcome.live.take();
            stopped_before(remote, &mut outcome, live, error)?;
        }
        Started::Unknown(error) => {
            outcome.settled = false;
            outcome.live = None;
            outcome.fail(error);
        }
    }
    outcome.interrupted = outcome.interrupted.or_else(|| remote.interrupt());
    Ok(outcome)
}

/// Follows the transaction `id` on the host: once the host is ready, runs the health check and
/// writes kit's verdict, then waits for the final state, which fills in `outcome`. A signal
/// writes `abort`; a second one, or a wait that runs out, leaves the rest to the host.
fn transaction(
    remote: &Remote,
    id: &str,
    timeout: Duration,
    outcome: &mut Outcome,
    say: &dyn Fn(String),
) {
    let target = remote.target;
    let release = outcome.release.clone().unwrap_or_default();
    let place = format!("{}:{}", target.host, target.base);
    let show = |line: &str| {
        let (word, rest) = split(line);
        match word {
            "switched" => {
                let was = Some(rest).filter(|rest| !rest.is_empty()).unwrap_or("none");
                say(format!("{place}/current -> {release}, was {was}"));
            }
            "after" if split(rest).0 != "0" => say(short(&remote.after_failed(rest, timeout))),
            "back" => say(format!("{place}/current -> {rest}, was {release}")),
            "removed" => say(format!("removed {rest}")),
            "pruned" => say(format!("removed old release {rest}")),
            _ => {}
        }
    };
    let mut run = Run::default();
    // Why kit aborts, if it does, and the verdict the host got.
    let mut reason = None;
    let mut written = None;
    // The verdict kit could not write, and why.
    let mut unwritten = None;
    // `after` runs on the host under `timeout`: a host that cannot bound it refuses the lock.
    let ready_by = later(ready_wait(timeout, remote.limit));
    let ready = |run: &Run| run.finished() || run.value("ready").is_some();
    let polled = remote.poll(id, &mut run, ready_by, 1, &ready, &show);
    // The host waits for the verdict from `ready`, which came no later than kit saw it.
    let ready_seen = Instant::now();
    let verdict = match polled {
        Polled::Reached if run.finished() => None,
        Polled::Reached => {
            // Every URL at once, each until it answers or `timeout` passes.
            let mut failures = Vec::new();
            let mut signal = None;
            if let Some(health) = &target.health {
                let checked = remote.health(health, timeout);
                let mut checks = Vec::new();
                // Every URL, also one a shorter list of results lacks.
                let mut results = checked.seen.into_iter();
                for (url, _) in &health.urls {
                    let seen = match results.next().unwrap_or(Seen::Missing) {
                        Seen::Answer(Ok(seen)) => {
                            say(format!("{url}: {seen}"));
                            Some(seen)
                        }
                        Seen::Answer(Err(seen)) => {
                            let seconds = timeout.as_secs();
                            failures.push(format!("{url}: no 2xx answer in {seconds}s: {seen}"));
                            Some(seen)
                        }
                        Seen::Stopped => None,
                        Seen::Missing => {
                            failures.push(format!("{url}: kit has no result of its check"));
                            None
                        }
                    };
                    checks.push(HealthSeen { url: url.clone(), seen });
                }
                failures.extend(checked.cause);
                signal = checked.signal;
                outcome.health_checks = checks;
            }
            // One URL's answer alone; with several, each answer led by its URL.
            let seen = outcome.health_checks.iter();
            let seen: Vec<_> =
                seen.filter_map(|check| Some((&check.url, check.seen.as_ref()?))).collect();
            outcome.health = match seen.as_slice() {
                [] => None,
                [(_, seen)] if outcome.health_checks.len() == 1 => Some(seen.to_string()),
                seen => {
                    let seen = seen.iter().map(|(url, seen)| format!("{url}: {seen}"));
                    Some(seen.collect::<Vec<_>>().join("; "))
                }
            };
            // A signal keeps the failures seen before it.
            if let Some(signal) = signal {
                failures.push(format!("interrupted by {signal}"));
                reason = Some(failures.join("; "));
                outcome.interrupted = Some(signal);
            } else if !failures.is_empty() {
                reason = Some(failures.join("; "));
            }
            Some(if reason.is_some() { "abort" } else { "ok" })
        }
        Polled::Interrupted(signal) => {
            reason = Some(format!("interrupted by {signal}"));
            outcome.interrupted = Some(signal);
            Some("abort")
        }
        Polled::TimedOut(error) => {
            let why = error.map_or(String::new(), |error| format!(": {error}"));
            let waited = ready_wait(timeout, remote.limit).as_secs();
            reason = Some(format!("{}: the switch was not ready in {waited}s{why}", target.host));
            Some("abort")
        }
    };
    if let Some(word) = verdict {
        if let Some(reason) = &reason {
            say(short(reason));
        }
        if remote.hurried() {
            outcome.fail(format!("kit wrote no {word} after a second signal"));
        } else {
            // The write is a rename, so kit tries again while the host waits for it.
            let until = ready_seen + timeout + remote.margin;
            loop {
                // Each attempt within what remains of the host's wait, a second at least.
                let left = until.saturating_duration_since(Instant::now());
                match remote.verdict(id, word, left.clamp(Duration::from_secs(1), remote.limit)) {
                    Ok(()) => written = Some(word),
                    Err(error) if remote.hurried() || Instant::now() >= until => {
                        unwritten = Some((word, format!("writing {word} failed: {error:#}")));
                    }
                    Err(_) => {
                        remote.pause(2);
                        continue;
                    }
                }
                break;
            }
        }
    }
    // A run that looks gone may only have stalled, so kit asks until the last line, the host's
    // word that it ended, or the deadline.
    if !run.finished() && !remote.hurried() {
        // The host may wait for a verdict that never came, then run `after` again.
        let wait = timeout + remote.margin;
        let done_by = later(wait + timeout + AFTER_GRACE + remote.limit);
        let polled = remote.poll(id, &mut run, done_by, 2, &Run::finished, &show);
        if let Polled::TimedOut(Some(error)) = polled {
            outcome.fail(format!("asking the host failed: {error}"));
        }
    }
    if run.ended() {
        remote.keep_output(id);
    }
    settle(remote, id, &run, reason, written, timeout, outcome);
    // ssh may have dropped after the host took the verdict: its state says.
    if let Some((word, error)) = unwritten
        && run.value("verdict") != Some(word)
    {
        outcome.fail(error);
    }
}

/// Fills in `outcome` from the transaction's state: its last line is the truth kit reports.
fn settle(
    remote: &Remote,
    id: &str,
    run: &Run,
    reason: Option<String>,
    written: Option<&str>,
    timeout: Duration,
    outcome: &mut Outcome,
) {
    let release = outcome.release.clone().unwrap_or_default();
    let host = &remote.target.host;
    // The transaction sets `interrupted` only with a signal's `reason`.
    let by_signal = reason.is_some() && outcome.interrupted.is_some();
    if let Some(previous) = run.value("switched") {
        outcome.switched = true;
        outcome.previous = Some(previous).filter(|name| !name.is_empty()).map(str::to_owned);
    }
    let Some((word, live)) = run.done() else {
        outcome.settled = false;
        outcome.live = None;
        outcome.failure = reason;
        outcome.signalled = by_signal;
        let wait = (timeout + remote.margin).as_secs();
        let previous = outcome.previous.as_deref().unwrap_or("the release that was live");
        let left = match written {
            Some("ok") => format!("the host keeps {release}, as kit wrote ok"),
            Some(_) => format!("the host switches back to {previous}, as kit wrote abort"),
            None => format!(
                "kit wrote no verdict, so the host switches back to {previous} {wait}s after \
                 `after` passed"
            ),
        };
        outcome.running = !run.gone;
        outcome.fail(if run.gone {
            format!(
                "the host's switch to {release} ended without a result; see kit deploy list, \
                 then kit deploy unlock"
            )
        } else {
            format!(
                "{left}; kit stopped waiting: see kit deploy list, and its output in {}",
                remote.output(id)
            )
        });
        return;
    };
    outcome.settled = true;
    outcome.live = live.map(str::to_owned);
    outcome.rolled_back = word == "rolled-back";
    let after = run.value("after").filter(|step| split(step).0 != "0");
    outcome.failure = match (word, run.value("switch-failed"), after, run.value("verdict")) {
        ("kept", ..) => None,
        (_, Some(why), ..) => Some(format!("{host}: switch failed{}", said(why))),
        (_, _, Some(step), _) => Some(remote.after_failed(step, timeout)),
        (_, _, None, Some("none")) => {
            Some(format!("{host}: no verdict from kit in {}s", (timeout + remote.margin).as_secs()))
        }
        _ if !outcome.switched => {
            outcome.signalled = by_signal;
            Some(format!("{} before the switch", reason.as_deref().unwrap_or("aborted")))
        }
        _ => {
            outcome.signalled = by_signal;
            Some(reason.unwrap_or_else(|| "aborted".to_owned()))
        }
    };
    outcome.removed =
        run.values("pruned").chain(run.values("removed")).map(str::to_owned).collect();
    if let Some(step) = run.value("back-after").filter(|step| split(step).0 != "0") {
        let previous = outcome.previous.as_deref().unwrap_or_default();
        let failed = remote.after_failed(step, timeout);
        outcome.fail(format!("after for {previous}: {failed}"));
    }
    if let Some((previous, why)) = run.value("back-failed").map(split) {
        outcome.fail(format!("switching back to {previous} failed{}", said(why)));
    }
    for name in run.values("remove-failed") {
        outcome.fail(format!("removing {name} failed"));
    }
    let stuck: Vec<&str> = run.values("prune-failed").collect();
    if !stuck.is_empty() {
        outcome.fail(format!("removing old releases failed: {}", stuck.join(", ")));
    }
    if run.value("history-failed").is_some() {
        outcome.fail(format!(
            "the host could not write {}/history, which a bare rollback reads",
            remote.target.base
        ));
    }
    if run.value("unlock-failed").is_some() {
        outcome.fail("the host could not let the lock go: run kit deploy unlock".to_owned());
    }
    if run.value("unlock-not-ours").is_some() {
        outcome.fail("the lock was no longer this deploy's, so the host left it".to_owned());
    }
}

/// The bound of each call to the host for `--timeout`, and of the upload while no byte goes out:
/// at least `CALL`, so a short `--timeout` leaves ssh the time to connect, and the lock call the
/// time to write its owner.
fn call_bound(timeout: Duration) -> Duration {
    timeout.max(CALL)
}

/// How long kit waits for the host's `ready`: `after` and, when it fails, `after` for the
/// release switched back to may each run `--timeout` and the grace, then a call brings the news.
fn ready_wait(timeout: Duration, limit: Duration) -> Duration {
    (timeout + AFTER_GRACE) * 2 + limit
}

/// The instant `wait` from now, or a year from now when that is later.
fn later(wait: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(wait.min(Duration::from_secs(365 * 86400))).unwrap_or(now)
}

/// A name for a transaction's files on the host: the time, kit's pid and a count, so two runs
/// of one kit in one second, as in the tests, cannot share files. The pid is padded, so names
/// sort by start up to the second, by the clock of the machine kit runs on.
fn run_id() -> String {
    static RUNS: AtomicU32 = AtomicU32::new(0);
    let count = RUNS.fetch_add(1, Ordering::Relaxed);
    format!("{}-{:010}-{count:04}", stamp(true), std::process::id())
}

/// The context of an error before ssh started, so the host saw nothing of the call.
#[derive(Debug)]
struct Unsent;

impl fmt::Display for Unsent {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("ssh did not start")
    }
}

/// What a call to the host returned: its exit code, None when a signal stopped ssh (kit's, at a
/// signal kit caught or the call's bound, or another's), the bytes of input sent and the stdout.
type Called = Result<(Option<i32>, u64, String)>;

/// An upload that kit stopped, as no byte went out for the bound, or it ran that long past the
/// last one.
#[derive(Debug)]
struct Stalled(Duration);

impl fmt::Display for Stalled {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "the upload stalled for {}s", self.0.as_secs())
    }
}

/// ssh's stdin, which records when a byte last went out.
struct Progress {
    stdin: ChildStdin,
    sent: Arc<Mutex<Instant>>,
}

impl Write for Progress {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.stdin.write(bytes)?;
        *self.sent.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stdin.flush()
    }
}

/// Whether the transaction started on the host.
enum Started {
    Yes,
    /// The host refused it.
    No(anyhow::Error),
    /// ssh failed, and so did asking the host: kit cannot tell.
    Unknown(String),
}

impl Remote<'_> {
    /// The signal kit caught, or None.
    fn interrupt(&self) -> Option<Interrupt> {
        self.stop_at(1)
    }

    /// The last signal, once kit caught `count` or more.
    fn stop_at(&self, count: u32) -> Option<Interrupt> {
        let (signal, caught) = (self.signal)();
        (signal != 0 && caught >= count).then_some(Interrupt(signal))
    }

    /// Whether a second signal came: kit then stops waiting on the host.
    fn hurried(&self) -> bool {
        self.stop_at(2).is_some()
    }

    /// Waits a second before kit tries a call again, or less once kit has caught `kill_at`
    /// signals.
    fn pause(&self, kill_at: u32) {
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until && self.stop_at(kill_at).is_none() {
            thread::sleep(POLL);
        }
    }

    /// Waits for `child`, which runs in a process group of its own, until it exits, the
    /// deadline, which may move, passes or kit has caught `kill_at` signals; kit then kills the
    /// group.
    fn finish(
        &self,
        child: &mut Child,
        kill_at: u32,
        deadline: &dyn Fn() -> Option<Instant>,
    ) -> Result<Waited> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Waited::Exited(status));
            }
            let signal = self.stop_at(kill_at);
            if signal.is_some() || deadline().is_some_and(|deadline| Instant::now() >= deadline) {
                // The whole group before reaping its leader, whose pid is the group's id.
                process::signal_group(i32::try_from(child.id())?, libc::SIGKILL);
                child.wait()?;
                return Ok(signal.map_or(Waited::TimedOut, Waited::Interrupted));
            }
            thread::sleep(POLL);
        }
    }

    /// Runs ACTION of deploy.sh with `args`, `input` on its stdin, until it ends, `bound`
    /// passes or kit has caught `kill_at` signals. With `input`, `bound` counts from the last
    /// byte that went out, and a call it ends fails with `Stalled`. Returns `Called`: the exit
    /// code, None when a signal stopped ssh (kit's or another's), the bytes of input sent and
    /// the stdout.
    fn call(
        &self,
        action: &str,
        args: &[&str],
        input: Option<Box<dyn Read + Send>>,
        kill_at: u32,
        bound: Option<Duration>,
    ) -> Called {
        self.exchange(action, args, input, None, kill_at, bound)
    }

    /// `call`, with the stdout going to `output` when given, as it is, rather than returned.
    fn exchange(
        &self,
        action: &str,
        args: &[&str],
        input: Option<Box<dyn Read + Send>>,
        output: Option<File>,
        kill_at: u32,
        bound: Option<Duration>,
    ) -> Called {
        let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
        let stdout = output.map_or(Stdio::piped(), Stdio::from);
        let mut child = self.spawn(action, args, stdin, stdout).context(Unsent)?;
        let sent = Arc::new(Mutex::new(Instant::now()));
        let writer = input.zip(child.stdin.take()).map(|(mut input, stdin)| {
            let mut stdin = Progress { stdin, sent: Arc::clone(&sent) };
            thread::spawn(move || io::copy(&mut input, &mut stdin).unwrap_or(0))
        });
        let reader = child.stdout.take().map(|mut stdout| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = stdout.read_to_end(&mut bytes);
                bytes
            })
        });
        let deadline =
            || bound.map(|bound| *sent.lock().unwrap_or_else(|e| e.into_inner()) + bound);
        let waited = self.finish(&mut child, kill_at, &deadline).inspect_err(|_| {
            // ssh's group ends with the call, also one kit failed to wait for.
            if let Ok(group) = i32::try_from(child.id()) {
                process::signal_group(group, libc::SIGKILL);
            }
            let _ = child.wait();
        });
        let code = match waited? {
            Waited::Exited(status) => status.code(),
            Waited::TimedOut if writer.is_some() => {
                return Err(anyhow::Error::msg(Stalled(bound.unwrap_or_default())));
            }
            // The threads end with the pipes; a process left on the host may hold them open.
            Waited::Interrupted(_) | Waited::TimedOut => return Ok((None, 0, String::new())),
        };
        let bytes = writer.map_or(0, |writer| writer.join().unwrap_or(0));
        let stdout = reader.map_or(Vec::new(), |reader| reader.join().unwrap_or_default());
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
        let mut ssh = Process::new(self.ssh);
        ssh.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"]);
        ssh.args(["-o", "ServerAliveInterval=15", "-T", "--", &self.target.host, &command]);
        ssh.stdin(stdin).stdout(stdout).stderr(stderr);
        // Out of kit's group, so a Ctrl-C reaches kit alone, and kit decides what stops.
        process::own_group(&mut ssh).spawn().context("starting ssh")
    }

    /// The log opened for appending, with a header for `action` written on a line of its own:
    /// the header separates the steps, so an error quotes its own step's lines. It stays one
    /// line when an argument, such as `after`, has several. Polls of a run that bring nothing
    /// share one header. None without a log.
    fn log_file(&self, action: &str, args: &[&str]) -> Result<Option<File>> {
        let Some(log) = self.log else { return Ok(None) };
        let (mut file, last) = append(log).with_context(|| format!("writing {}", log.display()))?;
        let args = args.join(" ").replace(['\n', '\r'], " ");
        let polled = format!("{HEADER}status {} ", args.split(' ').next().unwrap_or_default());
        if action != "status" || !last.starts_with(polled.as_bytes()) {
            writeln!(file, "{HEADER}{action} {args}")?;
        }
        Ok(Some(file))
    }

    /// Takes the host's lock for `owner`, so no other deploy or rollback changes the host
    /// meanwhile. Returns the release the host answered is live, also when it refused the
    /// lock, or None without an answer, and whether kit took the lock.
    /// A host that cannot bound `after` answers `refuse no-setsid`, and one without curl for a
    /// pinned health check `refuse no-curl`, before it takes the lock: a missing program, which
    /// exits 3 without the outcome.
    fn lock(&self, owner: &str) -> (Option<String>, Result<()>) {
        let mut args = vec![owner];
        if !self.target.after.is_empty() {
            args.push("after");
        }
        if self.target.health.as_ref().is_some_and(|health| health.pin.is_some()) {
            args.push("curl");
        }
        match self.call("lock", &args, None, 2, Some(self.limit)) {
            Ok((code, _, stdout))
                if stdout
                    .lines()
                    .any(|line| ["refuse no-setsid", "refuse no-curl"].contains(&line)) =>
            {
                let refused = self.check("lock", code);
                (answer(&stdout, "live "), refused.map_err(|error| missing(format!("{error:#}"))))
            }
            Ok((code, _, stdout)) => (answer(&stdout, "live "), self.settle_lock(owner, code)),
            Err(error) => (None, Err(error)),
        }
    }

    /// Checks the lock call that exited with `code`, and lets go of the lock when ssh failed
    /// after the host may have made it.
    fn settle_lock(&self, owner: &str, code: Option<i32>) -> Result<()> {
        let checked = self.check("lock", code);
        // ssh can fail after the host made the lock, so kit lets go of what may be its own; the
        // host's side cleans up after its own failures.
        if checked.is_err() && matches!(code, None | Some(255)) {
            if self.hurried() {
                return checked.map_err(|error| {
                    anyhow!("{error:#}; the lock may stay after a second signal: {UNLOCK}")
                });
            }
            // A lock the host answered is not this deploy's is no lock this deploy left.
            if let Err(unlocking) = self.unlock(Some(owner)) {
                return checked.map_err(|error| {
                    anyhow!("{error:#}; the lock may stay: {unlocking:#}; {UNLOCK}")
                });
            }
        }
        checked
    }

    /// A line that no outcome carries, such as a lock left after an error: on stderr and in
    /// the log.
    fn warn(&self, line: &str) {
        // After SIGHUP the terminal may be gone, and eprintln! would panic.
        let _ = writeln!(io::stderr(), "kit: {line}");
        if let Some(log) = self.log {
            note(log, "warning", line);
        }
    }

    /// Lets the lock go before a transaction started, unless a second signal came; a failure
    /// goes into the outcome's errors.
    fn let_go(&self, owner: &str, outcome: &mut Outcome) {
        if self.hurried() {
            outcome.fail("the lock stays after a second signal: run kit deploy unlock".to_owned());
            return;
        }
        match self.unlock(Some(owner)) {
            Ok(true) => {}
            Ok(false) => {
                let lock = format!("{}:{}/deploy.lock", self.target.host, self.target.base);
                outcome.fail(format!("{lock} is no longer this deploy's; left as it is"));
            }
            Err(error) => {
                // A second signal stops the unlock under way.
                let stays = if self.hurried() {
                    format!("; the lock may stay: {UNLOCK}")
                } else {
                    String::new()
                };
                outcome.fail(format!("{error:#}{stays}"));
            }
        }
    }

    /// Removes the lock when `owner` holds it, or whoever holds it without `owner`. False when
    /// the host answered that the lock is not `owner`'s: there is none, or another deploy's.
    fn unlock(&self, owner: Option<&str>) -> Result<bool> {
        let (code, _, stdout) =
            self.call("unlock", &Vec::from_iter(owner), None, 2, Some(self.limit))?;
        if code == Some(2) && stdout.lines().any(|line| line == "run not-ours") {
            return Ok(false);
        }
        self.check("unlock", code).map(|()| true)
    }

    /// Starts the transaction `id` that switches to `release`, MODE `deploy` or `rollback`.
    fn start(
        &self,
        id: &str,
        mode: &str,
        release: &str,
        owner: &str,
        timeout: Duration,
    ) -> Started {
        let seconds = timeout.as_secs().to_string();
        let wait = (timeout + self.margin).as_secs().to_string();
        let keep = self.target.keep.to_string();
        let args = [id, mode, release, owner, &seconds, &wait, &keep, &self.target.after];
        let error = match self.call("start", &args, None, 2, Some(self.limit)) {
            Ok((Some(0), _, stdout)) if stdout.lines().any(|line| line == "run started") => {
                return Started::Yes;
            }
            Ok((code, ..)) => self.check("start", code.filter(|code| *code != 0)).unwrap_err(),
            Err(error) if error.downcast_ref::<Unsent>().is_some() => return Started::No(error),
            // kit lost ssh after it started: the host may have started the switch.
            Err(error) => error,
        };
        // ssh, or the host's side after it forked the transaction, can fail once the switch
        // started, so the host's state says: the state file exists before the fork, and the
        // heartbeat before the switch. A state without a heartbeat may still start switching.
        let asked = if self.hurried() {
            Err(anyhow!("not asked after a second signal"))
        } else {
            self.call("status", &[id, "0", "0"], None, 2, Some(self.limit))
                .and_then(|(code, _, stdout)| self.check("status", code).map(|()| stdout))
        };
        let answered = |stdout: &str, word: &str| stdout.lines().any(|line| line == word);
        let asked = asked.and_then(|stdout| {
            if answered(&stdout, "run unknown") {
                bail!("the host has its state but no heartbeat");
            }
            Ok(stdout)
        });
        match asked {
            Ok(stdout) if answered(&stdout, "run none") => Started::No(error),
            Ok(_) => Started::Yes,
            Err(asking) => Started::Unknown(format!(
                "{error:#}; kit cannot tell whether the switch to {release} started ({asking:#}): \
                 see kit deploy list, then kit deploy unlock, which refuses while the switch \
                 runs, and its output, if it started, in {}",
                self.output(id)
            )),
        }
    }

    /// Reads the transaction's state until `reached` holds, `until` passes or kit has caught
    /// `kill_at` signals. Each call waits on the host up to `POLL_WAIT` seconds for news; `show`
    /// sees each new line. A failed call is tried again a second later.
    fn poll(
        &self,
        id: &str,
        run: &mut Run,
        until: Instant,
        kill_at: u32,
        reached: &dyn Fn(&Run) -> bool,
        show: &dyn Fn(&str),
    ) -> Polled {
        let mut failed = None;
        loop {
            if reached(run) {
                return Polled::Reached;
            }
            if let Some(signal) = self.stop_at(kill_at) {
                return Polled::Interrupted(signal);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Polled::TimedOut(failed);
            }
            let wait = left.as_secs().clamp(1, POLL_WAIT);
            let (wait, seen) = (wait.to_string(), run.lines.len().to_string());
            let bound = Duration::from_secs(POLL_WAIT) + self.limit;
            let called = self.call("status", &[id, &wait, &seen], None, kill_at, Some(bound));
            let stdout = match called.and_then(|(code, _, stdout)| match code {
                // kit killed it: the loop says why.
                None => Ok(None),
                code => self.check("status", code).map(|()| Some(stdout)),
            }) {
                Ok(Some(stdout)) => {
                    // An error is news only until a call works again.
                    failed = None;
                    stdout
                }
                Ok(None) => continue,
                Err(error) => {
                    failed = Some(format!("{error:#}"));
                    self.pause(kill_at);
                    continue;
                }
            };
            let lines: Vec<String> = stdout
                .lines()
                .filter_map(|line| line.strip_prefix("state "))
                .map(str::to_owned)
                .collect();
            for line in lines.iter().skip(run.lines.len()) {
                show(line);
            }
            if lines.len() > run.lines.len() {
                run.lines = lines;
            }
            // `run ended`: the transaction ended without its last line, as its parent saw.
            // `run none`: the state is gone, which only another run removes, and cannot come
            // back. Both end the following. `run gone`, a stale heartbeat, and `run unknown`, a
            // heartbeat removed, may come from a host that stalled, as when it was suspended,
            // and beats again: each answer replaces the last.
            let said = |word: &str| stdout.lines().any(|line| line == word);
            run.over = said("run ended") || said("run none");
            run.gone = run.over || said("run gone") || said("run unknown");
        }
    }

    /// Appends the transaction's output, `runs/ID.out` and each `after`'s, to the log, with one call;
    /// when that fails, says where the output stays.
    fn keep_output(&self, id: &str) {
        let Some(log) = self.log else { return };
        let path = self.output(id);
        if self.hurried() {
            self.warn(&format!("after a second signal the switch's output stays in {path}"));
            return;
        }
        let called = (self.exchange_logged(log, "output", &[id], None, 2, self.limit))
            .and_then(|(_, called)| called);
        // Not `check`, which would quote the transaction's own output, the call's last lines.
        let error = match called {
            Ok((Some(0), ..)) => return,
            // The host's answer for a missing file.
            Ok((Some(3), ..)) => {
                self.warn(&format!("the switch's output is gone: a later run removed {path}"));
                return;
            }
            Ok((Some(code), ..)) => format!("output exited with {code}"),
            Ok((None, ..)) => "output got no answer".to_owned(),
            Err(error) => format!("{error:#}"),
        };
        self.warn(&format!("the switch's output stays in {path}: {error}"));
    }

    /// Where the transaction `id` keeps its output and each `after`'s on the host, until a later
    /// run removes them.
    fn output(&self, id: &str) -> String {
        let (host, base) = (&self.target.host, &self.target.base);
        format!("{host}:{base}/runs/{id}.out, .after and .back-after")
    }

    /// Writes kit's verdict on the transaction `id`: `ok` or `abort`, the call bounded by
    /// `bound`.
    fn verdict(&self, id: &str, word: &str, bound: Duration) -> Result<()> {
        let (code, _, _) = self.call("verdict", &[id, word], None, 2, Some(bound))?;
        self.check("verdict", code)
    }

    /// Why `after` failed on the host, from its step `CODE LINE`: the exit code and the last
    /// line of its output.
    fn after_failed(&self, step: &str, timeout: Duration) -> String {
        let host = &self.target.host;
        let (code, line) = split(step);
        let last = said(line);
        match code {
            // `timeout`'s code, unless `after` exits with 124 itself.
            "124" => format!(
                "{host}: after did not finish in {}s and was stopped{last}",
                timeout.as_secs(),
            ),
            code => format!("{host}: after exited with {code}{last}"),
        }
    }

    /// Asks each health URL until it answers with a 2xx status or `timeout` passes: all at once
    /// from kit's machine, or, pinned, all with one call to the host. Returns what kit saw of
    /// each URL, in their order, led by `origin HOST at IP (on the host)` when pinned, and
    /// writes what each URL answered to the log under one header, each URL as kit.toml writes
    /// it.
    fn health(&self, health: &Health, timeout: Duration) -> Checked {
        let mut checked = match (&health.check, health.pin) {
            (Some(Check::Host(pem)), Some(ip)) => {
                self.host_health(health, ip, pem.as_deref(), timeout)
            }
            (Some(Check::Local(checks)), _) => self.local_health(checks, timeout),
            _ => Checked {
                seen: (health.urls.iter())
                    .map(|_| Seen::Answer(Err("kit built no health check".to_owned())))
                    .collect(),
                signal: None,
                cause: None,
            },
        };
        if let Some(ip) = health.pin {
            for ((_, url), seen) in health.urls.iter().zip(&mut checked.seen) {
                if let Seen::Answer(Ok(seen) | Err(seen)) = seen {
                    *seen = format!("{}: {seen}", origin(url, ip));
                }
            }
        }
        if let Some(log) = self.log {
            let lines = health.urls.iter().zip(&checked.seen).filter_map(|((text, _), seen)| {
                let Seen::Answer(Ok(seen) | Err(seen)) = seen else { return None };
                Some(format!("{text}: {seen}"))
            });
            let lines = lines.collect::<Vec<_>>();
            if !lines.is_empty() {
                note(log, "health", &lines.join("\n"));
            }
        }
        checked
    }

    /// deploy.sh's `health` on the host, one call for every URL: curl with `--connect-to` asks
    /// each URL, all at once, every 200 ms until a 2xx answer from `ip` or the window passes.
    /// `pem`, the CA file, goes on stdin into a temporary file on the host, which the check
    /// removes. The window is `timeout` in whole seconds rounded up, and the call's bound the
    /// window and `HEALTH_GRACE`, so the host's answer comes before kit ends the call. The
    /// host's lines come in any order, and each stands once it came. A call ssh failed (255)
    /// is not tried again, as the checks it started on the host may still run. A signal ends
    /// the call at once, and none starts after one; the URLs without a line are then
    /// `Seen::Stopped`. Without a signal, a URL the host gave no line for is `Seen::Missing`.
    fn host_health(
        &self,
        health: &Health,
        ip: IpAddr,
        pem: Option<&[u8]>,
        timeout: Duration,
    ) -> Checked {
        let mut seen: Vec<Option<Seen>> = health.urls.iter().map(|_| None).collect();
        let (signal, cause) = match self.interrupt() {
            Some(signal) => (Some(signal), None),
            None => self.ask_host(health, ip, pem, timeout, &mut seen),
        };
        let left = || if signal.is_some() { Seen::Stopped } else { Seen::Missing };
        let seen = seen.into_iter().map(|seen| seen.unwrap_or_else(left)).collect();
        Checked { seen, signal, cause }
    }

    /// The one call of `host_health`: fills in `seen` from the host's lines and returns the
    /// signal that ended the call, or why the host gave no line for a URL, when one lacks it.
    fn ask_host(
        &self,
        health: &Health,
        ip: IpAddr,
        pem: Option<&[u8]>,
        timeout: Duration,
        seen: &mut [Option<Seen>],
    ) -> (Option<Interrupt>, Option<String>) {
        // As the url crate writes them, percent-encoded: one word each, as the host's lines
        // carry them.
        let urls: Vec<_> = health.urls.iter().map(|(_, url)| url.to_string()).collect();
        let connects: Vec<_> = health.urls.iter().map(|(_, url)| connect_to(url, ip)).collect();
        let pin = ip.to_string();
        let ca = if pem.is_some() { "ca" } else { "-" };
        let window = (timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0)).max(1);
        let seconds = window.to_string();
        let mut args = vec![seconds.as_str(), pin.as_str(), ca];
        for (url, connect) in urls.iter().zip(&connects) {
            args.extend([url.as_str(), connect.as_str()]);
        }
        let input = pem.map(|pem| Box::new(io::Cursor::new(pem.to_vec())) as Box<_>);
        let bound = Duration::from_secs(window) + HEALTH_GRACE;
        let started = Instant::now();
        let (called, answer) = self.call_logged("health", &args, input, bound);
        // Whole lines only: a signal or a cut may end the last one early.
        let lines = answer.split_inclusive('\n').filter_map(|line| line.strip_suffix('\n'));
        for (sent, line) in lines.filter_map(|line| line.strip_prefix("health ")?.split_once(' ')) {
            // The first URL without a line, so a URL kit.toml lists twice takes two.
            let at = (0..urls.len()).find(|&at| seen[at].is_none() && urls[at] == sent);
            if let Some(at) = at {
                let answered = line.starts_with("answered ");
                let line = line.to_owned();
                seen[at] = Some(Seen::Answer(if answered { Ok(line) } else { Err(line) }));
            }
        }
        if seen.iter().all(Option::is_some) {
            return (None, None);
        }
        // Only the URLs without a line take a signal.
        if let Some(signal) = self.interrupt() {
            return (Some(signal), None);
        }
        let why = match called {
            Err(error) if error.downcast_ref::<Stalled>().is_none() => {
                format!("failed: {error:#}")
            }
            // kit kills ssh at the bound alone, and a signal of its own was handled above.
            Ok((None, ..)) if started.elapsed() < bound => {
                "ended: a signal kit did not send stopped ssh".to_owned()
            }
            Err(_) | Ok((None, ..)) => format!("did not end in {}s", bound.as_secs()),
            // The host's last line is its `checked`: a check ended without a line of its own,
            // even the one the host gives a check that ends early, as when SIGKILL ends it.
            Ok((Some(code), ..)) if answer.lines().any(|line| line == "checked") => {
                format!("exited with {code}, without a line for every URL")
            }
            Ok((Some(code), ..)) => format!("exited with {code}{}", self.last_line()),
        };
        (None, Some(format!("{}: the health check on the host {why}", self.target.host)))
    }

    /// `call` with `kill_at` 1, its stdout appended to the log as it comes and read back from
    /// there, so lines that came before a signal or a cut stay; without a log, as `call`
    /// returns it. Returns the call's result and its stdout.
    fn call_logged(
        &self,
        action: &str,
        args: &[&str],
        input: Option<Box<dyn Read + Send>>,
        bound: Duration,
    ) -> (Called, String) {
        let Some(log) = self.log else {
            let called = self.call(action, args, input, 1, Some(bound));
            let stdout = called.as_ref().map_or(String::new(), |(.., stdout)| stdout.clone());
            return (called, stdout);
        };
        let (start, called) = match self.exchange_logged(log, action, args, input, 1, bound) {
            Ok(logged) => logged,
            Err(error) => return (Err(error), String::new()),
        };
        let mut stdout = Vec::new();
        if let Ok(mut file) = File::open(log) {
            let _ = file.seek(SeekFrom::Start(start)).and_then(|_| file.read_to_end(&mut stdout));
        }
        (called, String::from_utf8_lossy(&stdout).into_owned())
    }

    /// `exchange` with its stdout appended to `log` as it comes. Returns the log's length before
    /// the call, where its stdout starts, and the call's result; fails when kit cannot open the
    /// log.
    fn exchange_logged(
        &self,
        log: &Path,
        action: &str,
        args: &[&str],
        input: Option<Box<dyn Read + Send>>,
        kill_at: u32,
        bound: Duration,
    ) -> Result<(u64, Called)> {
        let opened = append(log).and_then(|(file, _)| Ok((file.metadata()?.len(), file)));
        let (start, file) = opened.with_context(|| format!("writing {}", log.display()))?;
        Ok((start, self.exchange(action, args, input, Some(file), kill_at, Some(bound))))
    }

    /// Asks each URL from kit's machine with `checks`, each on a thread of its own, all until
    /// one deadline `timeout` from now.
    fn local_health(&self, checks: &[Arc<wait::Target>], timeout: Duration) -> Checked {
        let deadline = Instant::now() + timeout;
        let results: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> =
                checks.iter().map(|check| scope.spawn(move || self.ask(check, deadline))).collect();
            threads.into_iter().map(|thread| thread.join()).collect()
        });
        let mut signal = None;
        let seen = results.into_iter().map(|result| match result {
            Ok(Ok(seen)) => Seen::Answer(seen),
            Ok(Err(caught)) => {
                signal = Some(caught);
                Seen::Stopped
            }
            // A thread that panicked.
            Err(_) => Seen::Answer(Err("the check failed".to_owned())),
        });
        let seen = seen.collect();
        Checked { seen, signal, cause: None }
    }

    /// Asks the health URL from kit's machine until `deadline` on a thread of its own, so a
    /// signal ends the wait within `POLL`; that request runs on until kit exits.
    fn ask(
        &self,
        check: &Arc<wait::Target>,
        deadline: Instant,
    ) -> Result<Result<String, String>, Interrupt> {
        let (sender, receiver) = mpsc::channel();
        let check = Arc::clone(check);
        thread::spawn(move || sender.send(check.until(deadline)));
        let seen = wait::answer(&receiver, POLL, || self.interrupt())?;
        Ok(seen.unwrap_or_else(|| Err("the check failed".into())))
    }

    fn remove(&self, names: &[&str]) -> Result<()> {
        let (code, _, _) = self.call("remove", names, None, 2, Some(self.limit))?;
        self.check("remove", code)
    }

    /// An error naming the action and the last line it wrote, unless it exited 0.
    fn check(&self, action: &str, code: Option<i32>) -> Result<()> {
        if code == Some(0) {
            return Ok(());
        }
        let code = code.map_or("no answer".to_owned(), |code| code.to_string());
        bail!("{}: {action} exited with {code}{}", self.target.host, self.last_line())
    }

    /// `: LINE`, the last line the latest call wrote to the log, or nothing.
    fn last_line(&self) -> String {
        let Some(file) = self.log.and_then(|log| File::open(log).ok()) else {
            return String::new();
        };
        // Bytes, as the transaction's output in the log need not be UTF-8.
        let mut last = Vec::new();
        for line in BufReader::new(file).split(b'\n').map_while(Result::ok) {
            if line.starts_with(HEADER.as_bytes()) {
                last.clear();
            } else if !line.trim_ascii().is_empty() {
                last = line;
            }
        }
        said(&String::from_utf8_lossy(&last))
    }

    /// What the host lists: the live release, its history and every release.
    fn list(&self) -> Result<Listing> {
        let (code, _, stdout) = self.call("list", &[], None, 1, Some(self.limit))?;
        self.check("list", code)?;
        let names = |prefix: &'static str| {
            let names = stdout.lines().filter_map(move |line| line.strip_prefix(prefix));
            names.filter(|name| release_name(name)).map(str::to_owned)
        };
        let mut releases: Vec<String> = names("release ").collect();
        // Names start with the UTC time of the deploy.
        releases.sort();
        let history = names("history ").filter(|name| releases.contains(name)).collect();
        let (live, before) = (answer(&stdout, "live "), answer(&stdout, "before "));
        let current = stdout.lines().find_map(|line| line.strip_prefix("live "));
        let current = current.unwrap_or_default().trim().to_owned();
        Ok(Listing { current, live, before, history, releases })
    }
}

/// What `list` answers about the host.
struct Listing {
    /// What `current` points at, as the host answered it: empty when nothing is live.
    current: String,
    live: Option<String>,
    /// The release live before the live one was deployed, from `releases/LIVE.previous`.
    before: Option<String>,
    /// The releases that went live and were not rolled back from, oldest first, from
    /// `BASE/history`, without those that are gone.
    history: Vec<String>,
    /// Every release kit named, oldest first.
    releases: Vec<String>,
}

impl Listing {
    /// The release a bare rollback goes back to: the line before the live release in the
    /// history, when its last line is the live one. A host without a history, or with one out
    /// of step, starts it again from the chain of `releases/NAME.previous` (`chronicle` in
    /// deploy.sh), whose line before the live one is the one live before it was deployed. None
    /// when that names no release that exists.
    fn rollback(&self) -> Option<&String> {
        let live = self.live.as_ref()?;
        match self.history.split_last() {
            Some((last, earlier)) if last == live => earlier.last(),
            _ => self.before.as_ref().filter(|before| self.releases.contains(before)),
        }
        .filter(|name| *name != live)
    }

    /// The lines `deploy list` prints: the releases, oldest first, with ` live` after the live
    /// one and ` rollback` after the one a bare rollback picks.
    fn lines(&self) -> Vec<String> {
        let back = self.rollback();
        let mark = |release: &String| match () {
            () if self.live.as_ref() == Some(release) => " live",
            () if back == Some(release) => " rollback",
            () => "",
        };
        self.releases.iter().map(|release| format!("{release}{}", mark(release))).collect()
    }

    /// What `deploy list --json` prints.
    fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "live": self.live, "rollback": self.rollback(), "history": self.history,
            "releases": self.releases,
        })
    }
}

impl Target {
    fn new(config: &DeployConfig, root: &Path) -> Result<Target> {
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
        let health = Health::new(config, root)?;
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

    /// Reads the CA file and builds the health check, for a deploy or a rollback.
    fn prepare(&mut self) -> Result<()> {
        if let Some(health) = &mut self.health {
            health.check = Some(health.build()?);
        }
        Ok(())
    }
}

impl Health {
    /// The `health` URLs with `health_resolve` and `health_cacert`, which apply to each of
    /// them, their syntax checked; each mistake exits 2. The CA file is read by `build`.
    fn new(config: &DeployConfig, root: &Path) -> Result<Option<Health>> {
        let (resolve, cacert) = (config.health_resolve.as_deref(), config.health_cacert.as_deref());
        let texts = match &config.health {
            None if resolve.is_some() || cacert.is_some() => {
                return Err(usage(
                    "kit.toml: [deploy] health_resolve and health_cacert need health",
                ));
            }
            None => return Ok(None),
            Some(Urls::One(text)) => std::slice::from_ref(text),
            Some(Urls::Many(texts)) if texts.is_empty() => {
                return Err(usage("kit.toml: [deploy] health is an empty list"));
            }
            Some(Urls::Many(texts)) => texts.as_slice(),
        };
        let pin = resolve.map(|resolve| {
            let ip = resolve.strip_prefix('[').and_then(|ip| ip.strip_suffix(']'));
            ip.unwrap_or(resolve).parse::<IpAddr>().map_err(|_| {
                usage(format!("kit.toml: [deploy] health_resolve {resolve}: not an IP address"))
            })
        });
        let pin = pin.transpose()?;
        let urls = texts.iter().map(|text| {
            let url = Url::parse(text).ok().filter(|url| matches!(url.scheme(), "http" | "https"));
            let url = url.ok_or_else(|| {
                usage(format!("kit.toml: [deploy] health {text}: not an http(s) URL"))
            })?;
            if let Some(resolve) = resolve.filter(|_| url.domain().is_none()) {
                return Err(usage(format!(
                    "kit.toml: [deploy] health_resolve {resolve}: {url} has no host name to pin"
                )));
            }
            if cacert.is_some() && url.scheme() != "https" {
                return Err(usage(format!(
                    "kit.toml: [deploy] health_cacert needs https://, not {url}"
                )));
            }
            Ok((text.clone(), url))
        });
        let urls = urls.collect::<Result<_>>()?;
        // `~/` waits for `build`, so `list` and `unlock` need no HOME.
        let cacert = cacert.map(|path| match path.starts_with("~") {
            true => path.to_path_buf(),
            false => root.join(path),
        });
        Ok(Some(Health { urls, pin, cacert, check: None }))
    }

    /// Reads the CA file once, each certificate checked as a trust anchor, and builds the
    /// check: curl on the host with a pin, else kit's own, one client for every URL.
    fn build(&self) -> Result<Check> {
        let name = "kit.toml: [deploy] health_cacert";
        let path = match self.cacert.as_deref().map(|path| path.strip_prefix("~")) {
            None => None,
            Some(Ok(rest)) => Some(crate::project::home()?.join(rest)),
            Some(Err(_)) => self.cacert.clone(),
        };
        let pem = path.as_deref().map(|path| {
            let pem = std::fs::read(path);
            let pem = pem.map_err(|error| usage(format!("{name} {}: {error}", path.display())))?;
            let roots = crate::origin::certificates_in(&pem, path, name)?;
            Ok::<_, anyhow::Error>((pem, roots))
        });
        let pem = pem.transpose()?;
        if self.pin.is_some() {
            return Ok(Check::Host(pem.map(|(pem, _)| pem)));
        }
        let roots = pem.map(|(_, roots)| roots).unwrap_or_default();
        let roots = roots.iter().map(|root| reqwest::Certificate::from_der(root.as_ref()));
        let roots = roots.collect::<Result<Vec<_>, _>>()?;
        let urls = self.urls.iter().map(|(_, url)| url.to_string()).collect();
        let checks = wait::Target::urls(urls, roots)?;
        Ok(Check::Local(checks.into_iter().map(Arc::new).collect()))
    }
}

/// `origin HOST at IP (on the host)` for a check of `url` pinned to `ip`.
fn origin(url: &Url, ip: IpAddr) -> String {
    let host = url.host_str().unwrap_or_default();
    format!("origin {host} at {ip} (on the host)")
}

/// curl's `--connect-to HOST::IP:` for `url`: IP for HOST on any port, IPv6 in brackets.
fn connect_to(url: &Url, ip: IpAddr) -> String {
    let host = url.host_str().unwrap_or_default();
    match ip {
        IpAddr::V4(_) => format!("{host}::{ip}:"),
        IpAddr::V6(_) => format!("{host}::[{ip}]:"),
    }
}

/// A name kit gives a release, or one the host lists: no path separators, no leading dot.
fn release_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// The release the host's first answer line that starts with `prefix` names, if it names one.
fn answer(stdout: &str, prefix: &str) -> Option<String> {
    let name = answer_line(stdout, prefix)?.trim().to_owned();
    release_name(&name).then_some(name)
}

/// The rest of the host's first answer line that starts with `prefix`.
fn answer_line(stdout: &str, prefix: &str) -> Option<String> {
    stdout.lines().find_map(|line| line.strip_prefix(prefix)).map(str::to_owned)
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

    /// The bound of the archive `check_head` runs.
    const LIMIT: Duration = Duration::from_secs(60);

    /// A repository, a stub ssh that runs the command here, and a "host" directory.
    struct Bench {
        dir: PathBuf,
        ssh: PathBuf,
        log: PathBuf,
        /// The bound of the upload instead of the one kit takes for the tests' `--timeout` of 1
        /// second.
        upload: Option<Duration>,
    }

    /// Drops the options and the host and runs the command as the login shell would. Like
    /// sshd, it starts the command in a process group of its own, which outlives a kill of
    /// ssh's group. With the file `drop-ACTION`, a start or verdict the host ran ends with the
    /// code the file holds, or 255, as when ssh drops. With `stall-unpack`, the host reads the
    /// next upload 3 seconds late, and its unpack runs on once ssh is gone, then makes
    /// `stall-done`; with `host-path`, the command runs with the PATH the file holds.
    const SSH: &str = r#"#!/bin/sh
while [ "$1" != -- ]; do shift; done
# A login script on the host may print lines of its own.
echo started; echo none; echo gone
stall=
case $3 in *"' kit unpack '"*)
    if [ -e "$dir/stall-unpack" ]; then rm "$dir/stall-unpack"; stall=1; fi ;;
esac
perl=$(command -v perl)
if [ -e "$dir/host-path" ]; then PATH=$(cat "$dir/host-path"); fi
if [ -n "$stall" ]; then
    # A background job reads /dev/null unless it gets stdin anew.
    exec 3<&0
    "$perl" -e 'setpgrp(0, 0); exec @ARGV' sh -c '{ sleep 3; cat; } | sh -c "$0"; : >"$1"' \
        "$3" "$dir/stall-done" <&3 &
    wait $!
else
    "$perl" -e 'setpgrp(0, 0); exec @ARGV' sh -c "$3"
fi
code=$?
for action in start verdict; do
    case $3 in *"' kit $action '"*)
        if [ -e "$dir/drop-$action" ]; then
            code=$(cat "$dir/drop-$action")
            rm "$dir/drop-$action"
            exit "${code:-255}"
        fi ;;
    esac
done
exit "$code"
"#;

    /// No signal.
    fn calm() -> (i32, u32) {
        (0, 0)
    }

    impl Outcome {
        /// The release of a deploy or rollback that named one.
        fn name(&self) -> String {
            self.release.clone().unwrap()
        }
    }

    impl Bench {
        fn new(name: &str) -> Bench {
            let dir =
                std::env::temp_dir().join(format!("kit-deploy-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("repo")).unwrap();
            let ssh = dir.join("ssh");
            let script = SSH.replacen('\n', &format!("\ndir='{}'\n", dir.display()), 1);
            fs::write(&ssh, script).unwrap();
            fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
            let log = dir.join("log");
            let bench = Bench { dir, ssh, log, upload: None };
            bench.git(&["init", "-q"]);
            bench
        }

        /// The host waits 3 seconds for kit's verdict past `--timeout`, room for a slow host
        /// shell such as BusyBox's between `ready` and the verdict. A pinned health check takes
        /// `HEALTH_GRACE` past its window, so with one the host waits `MARGIN`, which holds it
        /// and the verdict's attempts.
        fn remote<'a>(
            &'a self,
            target: &'a Target,
            signal: &'a (dyn Fn() -> (i32, u32) + Sync),
        ) -> Remote<'a> {
            let pinned = target.health.as_ref().is_some_and(|health| health.pin.is_some());
            let margin = if pinned { MARGIN } else { Duration::from_secs(3) };
            let limit = call_bound(Duration::from_secs(1));
            let upload = self.upload.unwrap_or(limit);
            Remote { ssh: &self.ssh, target, log: Some(&self.log), signal, margin, limit, upload }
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
            self.deploy_until(target, version, &calm, &|_| {})
        }

        /// Deploys `version` with `signal` standing in for the signals kit caught; `say` sees
        /// the lines kit prints.
        fn deploy_until(
            &self,
            target: &Target,
            version: &str,
            signal: &(dyn Fn() -> (i32, u32) + Sync),
            say: &dyn Fn(String),
        ) -> Result<Outcome> {
            thread::sleep(Duration::from_millis(1100));
            fs::write(self.dir.join("repo/version"), version).unwrap();
            self.git(&["add", "version"]);
            self.git(&["commit", "-q", "-m", version]);
            let remote = self.remote(target, signal);
            let repo = self.dir.join("repo");
            let head = check_head(&repo, target, &|_| {}, LIMIT)?;
            deploy(&remote, &repo, head, Duration::from_secs(1), say)
        }

        fn rollback(&self, target: &Target) -> Result<Outcome> {
            rollback(&self.remote(target, &calm), None, Duration::from_secs(1), &|_| {})
        }

        fn target(&self, health: Option<String>) -> Target {
            let base = self.dir.join("host").display().to_string();
            let after = "cat version > ../../after".into();
            let health = health.map(Urls::One);
            let health = checked(&DeployConfig { health, ..DeployConfig::default() }, &self.dir);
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

        fn after(&self) -> String {
            fs::read_to_string(self.dir.join("host/after")).unwrap_or_default()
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

        /// The state of the latest transaction on the host; run names sort by their start.
        fn state(&self) -> String {
            let Ok(runs) = fs::read_dir(self.dir.join("host/runs")) else { return String::new() };
            let state = runs
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|extension| extension == "state"))
                .max();
            state.map(|path| fs::read_to_string(path).unwrap()).unwrap_or_default()
        }

        fn locked(&self) -> bool {
            self.dir.join("host/deploy.lock").exists()
        }

        /// The host's history of switches, oldest first.
        fn history(&self) -> Vec<String> {
            let history = fs::read_to_string(self.dir.join("host/history")).unwrap_or_default();
            history.lines().map(str::to_owned).collect()
        }
    }

    /// The names of `outcomes`' releases.
    fn names(outcomes: &[&Outcome]) -> Vec<String> {
        outcomes.iter().map(|outcome| outcome.name()).collect()
    }

    /// A health URL that answers 200 to every request.
    fn healthy() -> String {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        thread::spawn(move || {
            for mut stream in server.incoming().map_while(Result::ok) {
                let _ = stream.read(&mut [0; 1024]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        url
    }

    /// A health URL nobody listens on.
    fn unhealthy() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        format!("http://127.0.0.1:{port}/")
    }

    #[test]
    fn switch_keeps_the_newest() {
        let bench = Bench::new("switch");
        let target = bench.target(Some(healthy()));
        let first = bench.deploy(&target, "1");
        assert_eq!(first.previous, None);
        let second = bench.deploy(&target, "2");
        assert_eq!(second.previous.as_deref(), Some(first.name().as_str()));
        assert_eq!(bench.live(), (format!("releases/{}", second.name()), "2".into()));
        assert_eq!(bench.after(), "2");
        assert!(bench.state().ends_with(&format!("verdict ok\ndone kept {}\n", second.name())));
        // ssh drops after the host started the transaction: kit asks the host's state.
        fs::write(bench.dir.join("drop-start"), "").unwrap();
        let third = bench.deploy(&target, "3");
        assert!(!bench.dir.join("drop-start").exists());
        assert!(third.settled && third.failure.is_none() && third.error.is_none());
        assert_eq!(third.live.as_deref(), Some(third.name().as_str()));
        assert_eq!(third.removed, vec![first.name()]);
        assert_eq!(bench.releases(), vec![second.name(), third.name()]);
        // A start that fails after it forked the transaction: kit asks the host too.
        fs::write(bench.dir.join("drop-start"), "1").unwrap();
        let fourth = bench.deploy(&target, "4");
        assert!(fourth.settled && fourth.failure.is_none() && fourth.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", fourth.name()), "4".into()));
        assert_eq!(bench.releases(), vec![third.name(), fourth.name()]);
        // ssh drops after the host took kit's ok: kit writes it again and reads the host's end.
        fs::write(bench.dir.join("drop-verdict"), "").unwrap();
        let fifth = bench.deploy(&target, "5");
        assert!(!bench.dir.join("drop-verdict").exists());
        assert!(fifth.settled && fifth.failure.is_none() && fifth.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", fifth.name()), "5".into()));
        assert_eq!(bench.releases(), vec![fourth.name(), fifth.name()]);
        assert!(!bench.dir.join("host/current.next").exists() && !bench.locked());
        // A pinned health URL, which curl asks on the host. The stub's host is this machine,
        // whose proxy variables leave out only localhost.
        let pinned = Target { health: pinned(&healthy(), "127.0.0.1"), ..bench.target(None) };
        let sixth = bench.deploy(&pinned, "6");
        assert!(sixth.settled && sixth.failure.is_none() && sixth.error.is_none());
        let seen = "origin localhost at 127.0.0.1 (on the host): answered 200";
        assert_eq!(sixth.health.as_deref(), Some(seen));
        assert_eq!(bench.live(), (format!("releases/{}", sixth.name()), "6".into()));
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    /// The built health check of `config`.
    fn checked(config: &DeployConfig, root: &Path) -> Option<Health> {
        let mut health = Health::new(config, root).unwrap()?;
        health.check = Some(health.build().unwrap());
        Some(health)
    }

    /// The health check of `url` on localhost, pinned to `ip` on the host.
    fn pinned(url: &str, ip: &str) -> Option<Health> {
        let config = DeployConfig {
            health: Some(Urls::One(url.replace("127.0.0.1", "localhost"))),
            health_resolve: Some(ip.into()),
            ..DeployConfig::default()
        };
        checked(&config, Path::new("/"))
    }

    #[test]
    fn second_health_url_failing_switches_back() {
        let bench = Bench::new("health-list");
        let first = bench.deploy(&bench.target(None), "1");
        let (good, bad) = (healthy(), unhealthy());
        let config = DeployConfig {
            health: Some(Urls::Many(vec![good.clone(), bad.clone()])),
            ..DeployConfig::default()
        };
        let target = Target { health: checked(&config, &bench.dir), ..bench.target(None) };
        let failed = bench.deploy(&target, "2");
        let failure = failed.failure.as_deref().unwrap();
        assert!(failure.starts_with(&format!("{bad}: no 2xx answer in 1s")), "{failure}");
        let seen = failed.health.as_deref().unwrap();
        assert!(seen.starts_with(&format!("{good}: answered 200 OK; {bad}: ")), "{seen}");
        assert!(failed.settled && failed.rolled_back && failed.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert!(bench.state().contains("ready\nverdict abort\nback "));
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn pinned_health_runs_on_the_host() {
        let bench = Bench::new("pinned");
        let first = bench.deploy(&bench.target(None), "1");
        // Pinned to ::1, where nothing listens, curl fails though localhost answers on
        // 127.0.0.1: the pin holds, and the host switches back.
        let target = Target { health: pinned(&healthy(), "::1"), ..bench.target(None) };
        let failed = bench.deploy(&target, "2");
        let seen = failed.health.as_deref().unwrap();
        assert!(seen.starts_with("origin localhost at ::1 (on the host): "), "{seen}");
        assert!(failed.failure.as_deref().unwrap().contains("no 2xx answer in 1s"));
        assert!(failed.settled && failed.rolled_back && failed.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert!(bench.state().contains("ready\nverdict abort\nback "));
        // Two URLs pinned to 127.0.0.1, the second failing: one call to the host asks both,
        // and the host switches back.
        let local = |url: String| url.replace("127.0.0.1", "localhost");
        let (good, bad) = (local(healthy()), local(unhealthy()));
        let config = DeployConfig {
            health: Some(Urls::Many(vec![good.clone(), bad.clone()])),
            health_resolve: Some("127.0.0.1".into()),
            ..DeployConfig::default()
        };
        let both = Target { health: checked(&config, Path::new("/")), ..bench.target(None) };
        let calls =
            || fs::read_to_string(&bench.log).unwrap().matches("== kit deploy health ").count();
        let before = calls();
        let failed = bench.deploy(&both, "3");
        assert_eq!(calls(), before + 1);
        let origin = "origin localhost at 127.0.0.1 (on the host)";
        let failure = failed.failure.as_deref().unwrap();
        let reason = format!("{bad}: no 2xx answer in 1s: {origin}: curl: ");
        assert!(failure.starts_with(&reason), "{failure}");
        let seen = failed.health.as_deref().unwrap();
        assert!(seen.starts_with(&format!("{good}: {origin}: answered 200; {bad}: ")), "{seen}");
        assert!(failed.health_checks.iter().all(|check| check.seen.is_some()));
        assert!(failed.settled && failed.rolled_back && failed.error.is_none());
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert!(bench.state().contains("ready\nverdict abort\nback "));
        // A host without curl refuses before the lock, a missing program: nothing switches.
        let bare = bench.dir.join("bare");
        fs::create_dir(&bare).unwrap();
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
            for entry in fs::read_dir(dir).into_iter().flatten().map_while(Result::ok) {
                if entry.file_name() != "curl" {
                    let _ = std::os::unix::fs::symlink(entry.path(), bare.join(entry.file_name()));
                }
            }
        }
        fs::write(bench.dir.join("host-path"), bare.display().to_string()).unwrap();
        let error = bench.try_deploy(&target, "4").map(|_| ()).unwrap_err();
        assert!(matches!(error.downcast_ref::<Fail>(), Some(Fail::Missing(_))), "{error:#}");
        let line =
            "stub: lock exited with 3: kit: health_resolve needs curl 7.49 or newer on the host";
        assert!(format!("{error:#}").starts_with(line), "{error:#}");
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn prune_keeps_the_release_before() {
        let bench = Bench::new("prune");
        let target = Target { keep: 3, ..bench.target(None) };
        let first = bench.deploy(&target, "1");
        // Directories kit did not name neither count nor go.
        let others =
            ["0-old", "backup copy"].map(|name| bench.dir.join("host/releases").join(name));
        others.iter().for_each(|dir| fs::create_dir(dir).unwrap());
        let second = bench.deploy(&target, "2");
        let third = bench.deploy(&target, "3");
        assert_eq!(bench.rollback(&target).unwrap().name(), second.name());
        // Four releases with keep = 3: the third, rolled back from, goes, though it is newer
        // than the first, which the history keeps.
        let fourth = bench.deploy(&target, "4");
        assert_eq!(fourth.removed, vec![third.name()]);
        let mut listed = vec!["0-old".to_owned()];
        listed.extend(names(&[&first, &second, &fourth]));
        listed.push("backup copy".into());
        assert_eq!(bench.releases(), listed);
        assert_eq!(bench.history(), names(&[&first, &second, &fourth]));
        assert!(others.iter().all(|dir| dir.is_dir()));
        // A rollback by name to the release rolled back from keeps the one that was live: a
        // bare rollback returns to it, and the next deploy's prune keeps it.
        assert_eq!(bench.rollback(&target).unwrap().name(), second.name());
        let remote = bench.remote(&target, &calm);
        rollback(&remote, Some(&fourth.name()), Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!(bench.history(), names(&[&first, &second, &fourth]));
        assert_eq!(bench.rollback(&target).unwrap().name(), second.name());
        let fifth = bench.deploy(&target, "5");
        assert_eq!(fifth.removed, vec![fourth.name()]);
        assert_eq!(bench.history(), names(&[&first, &second, &fifth]));
        assert_eq!(bench.rollback(&target).unwrap().name(), second.name());
        assert_eq!(bench.rollback(&target).unwrap().name(), first.name());
        // The first release has none before it: `0-old` is no release to go back to. The
        // outcome names the live release, and nothing was picked.
        let none = bench.rollback(&target).unwrap();
        let record = format!("no record of the release before {}: name one", first.name());
        assert!(none.failure.as_deref().unwrap().contains(&record), "{:?}", none.failure);
        assert!(none.settled && !none.switched && none.release.is_none());
        assert_eq!(none.live.as_deref(), Some(first.name().as_str()));
        assert!(!bench.locked());
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn after_failure_switches_back() {
        let bench = Bench::new("after");
        let first = bench.deploy(&bench.target(None), "1");
        // Output that is no UTF-8 reaches the log as it is, and backslashes stay in the line
        // kit quotes, which dash's echo would read as escapes.
        let after = "cat version > ../../after; printf '\\377\\nbroken C:\\\\cache\\n'; \
                     [ \"$(cat version)\" = 1 ]";
        let target = Target { after: after.into(), ..bench.target(None) };
        let failed = bench.deploy(&target, "2");
        let quoted = Some("stub: after exited with 1: broken C:\\cache");
        assert_eq!(failed.failure.as_deref(), quoted);
        assert!(bench.state().contains("\nafter 1 broken C:\\cache\n"));
        assert!(fs::read(&bench.log).unwrap().windows(8).any(|bytes| bytes == b"\xff\nbroken"));
        assert!(failed.settled && failed.rolled_back && failed.error.is_none());
        assert_eq!(failed.live.as_deref(), Some(first.name().as_str()));
        // A switch back leaves the history as it was.
        assert_eq!(bench.history(), names(&[&first]));
        assert_eq!(failed.removed, vec![failed.name()]);
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.after(), "1");
        assert_eq!(bench.releases(), vec![first.name()]);
        let done = format!("done rolled-back {}\n", first.name());
        assert!(bench.state().starts_with("switched ") && bench.state().ends_with(&done));
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn slow_after_is_stopped_with_its_children() {
        let bench = Bench::new("slow");
        let first = bench.deploy(&bench.target(None), "1");
        // Version 2's `after` outlives --timeout, and so does a child of it that ignores SIGTERM.
        let child = bench.dir.join("child");
        let after = format!(
            "cat version > ../../after; [ \"$(cat version)\" = 1 ] || \
             {{ sh -c 'trap \"\" TERM; echo $$ > {}; exec sleep 30' & sleep 30; }}",
            child.display()
        );
        let failed = bench.deploy(&Target { after, ..bench.target(None) }, "2");
        assert!(failed.failure.as_deref().unwrap().contains("after did not finish in 1s"));
        assert!(failed.settled && failed.rolled_back);
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.releases(), vec![first.name()]);
        // The child died with `after`'s group; whoever adopted it reaps it in a moment.
        let pid: i32 = fs::read_to_string(&child).unwrap().trim().parse().unwrap();
        // SAFETY: kill has no memory effects.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(50));
        }
        if alive() {
            // SAFETY: as above.
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("a child of after outlived the switch back");
        }
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn health_failure_switches_back() {
        let bench = Bench::new("health");
        let first = bench.deploy(&bench.target(None), "1");
        let failed = bench.deploy(&bench.target(Some(unhealthy())), "2");
        assert!(failed.failure.as_deref().unwrap().contains("no 2xx answer in 1s"));
        assert!(failed.settled && failed.rolled_back && failed.error.is_none());
        assert_eq!(failed.removed, vec![failed.name()]);
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.after(), "1");
        assert_eq!(bench.releases(), vec![first.name()]);
        assert!(bench.state().contains("ready\nverdict abort\nback "));
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn interrupt_before_and_after_the_start() {
        let bench = Bench::new("interrupt");
        let host = bench.dir.join("host");
        let first = bench.deploy(&bench.target(None), "1");
        let term = |when: bool| if when { (libc::SIGTERM, 1) } else { (0, 0) };
        let entries = || fs::read_dir(host.join("releases")).unwrap().count();
        // Before the start, while or after the release unpacks: it goes, current stays.
        let signal = || term(entries() > 2);
        let before = bench.deploy_until(&bench.target(None), "2", &signal, &|_| {}).unwrap();
        assert_eq!(before.interrupted, Some(Interrupt(libc::SIGTERM)));
        assert!(!before.switched && before.settled && before.error.is_none());
        assert_eq!(before.live.as_deref(), Some(first.name().as_str()));
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        // The first release and its .previous file.
        assert_eq!(entries(), 2);
        assert!(!bench.locked());
        // While the health check runs: kit writes abort, and the host switches back.
        let target = bench.target(Some(unhealthy()));
        // `after` for this release ran, so the state is this transaction's.
        let signal = || term(bench.after() == "3" && bench.state().contains("ready"));
        let aborted = bench.deploy_until(&target, "3", &signal, &|_| {}).unwrap();
        assert_eq!(aborted.interrupted, Some(Interrupt(libc::SIGTERM)));
        assert_eq!(aborted.failure.as_deref(), Some("interrupted by SIGTERM"));
        assert!(aborted.settled && aborted.rolled_back && aborted.error.is_none());
        assert_eq!(aborted.removed, vec![aborted.name()]);
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.after(), "1");
        assert!(bench.state().contains("verdict abort\nback "));
        assert_eq!(bench.releases(), vec![first.name()]);
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn kit_gone_leaves_the_rollback_to_the_host() {
        let bench = Bench::new("gone");
        let first = bench.deploy(&bench.target(None), "1");
        // A second signal once the host is ready: kit writes no verdict and stops waiting.
        let ready = || bench.after() == "2" && bench.state().contains("ready");
        let signal = || if ready() { (libc::SIGTERM, 2) } else { (0, 0) };
        let left = bench.deploy_until(&bench.target(None), "2", &signal, &|_| {}).unwrap();
        assert!(!left.settled && left.live.is_none());
        assert!(left.error.as_deref().unwrap().contains("see kit deploy list"));
        assert_eq!(bench.live(), (format!("releases/{}", left.name()), "2".into()));
        // The switch keeps the lock while it runs: deploy unlock refuses.
        let target = bench.target(None);
        let unlocked = bench.remote(&target, &calm).unlock(None);
        assert!(unlocked.unwrap_err().to_string().contains("a switch still runs"));
        assert!(bench.locked());
        // The host waits 3 seconds past --timeout for the verdict, then switches back.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !bench.state().contains("done ") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(100));
        }
        let done = format!(
            "verdict none\nback {0}\nback-after 0\nremoved {1}\ndone rolled-back {0}\n",
            first.name(),
            left.name()
        );
        assert!(bench.state().ends_with(&done), "{}", bench.state());
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.releases(), vec![first.name()]);
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn rollback_on_request_and_its_failure() {
        let bench = Bench::new("rollback");
        // Keeps the releases kit rolls back to below.
        let target = Target { keep: 4, ..bench.target(None) };
        let first = bench.deploy(&target, "1");
        let second = bench.deploy(&target, "2");
        let third = bench.deploy(&target, "3");
        assert_eq!(bench.history(), names(&[&first, &second, &third]));
        // A bare rollback walks the history back, one release a time.
        let rolled = bench.rollback(&target).unwrap();
        assert_eq!((rolled.previous.clone(), rolled.name()), (Some(third.name()), second.name()));
        assert!(rolled.settled && rolled.failure.is_none());
        let kept = format!("verdict ok\ndone kept {}\n", second.name());
        assert!(bench.state().ends_with(&kept), "{}", bench.state());
        assert_eq!(bench.history(), names(&[&first, &second]));
        // A rollback by name to a release in the history cuts the lines after it.
        let remote = bench.remote(&target, &calm);
        rollback(&remote, Some(&first.name()), Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
        assert_eq!(bench.history(), names(&[&first]));
        // Without a history, the release live before the deploy: here the first.
        let fourth = bench.deploy(&target, "4");
        assert_eq!(bench.history(), names(&[&first, &fourth]));
        fs::remove_file(bench.dir.join("host/history")).unwrap();
        assert_eq!(bench.rollback(&target).unwrap().name(), first.name());
        assert_eq!(bench.history(), names(&[&first]));
        // Without either, kit refuses and leaves the pick to the owner.
        let fifth = bench.deploy(&target, "5");
        let before = format!("host/releases/{}.previous", fifth.name());
        fs::remove_file(bench.dir.join("host/history")).unwrap();
        fs::remove_file(bench.dir.join(before)).unwrap();
        let none = bench.rollback(&target).unwrap();
        let record = format!(
            "stub: no record of the release before {}: name one (kit deploy list)",
            fifth.name()
        );
        assert_eq!(none.failure.as_deref(), Some(record.as_str()));
        assert_eq!(bench.live().1, "5");
        // A rollback by name to a release outside the history appends it after the live one.
        let wanted = third.name();
        let remote = bench.remote(&target, &calm);
        rollback(&remote, Some(&wanted), Duration::from_secs(1), &|_| {}).unwrap();
        assert_eq!(bench.history(), names(&[&fifth, &third]));
        // A rollback whose health check fails goes back to the release that was live, keeps
        // the one it tried, and leaves the history.
        let failing =
            Target { health: bench.target(Some(unhealthy())).health, ..bench.target(None) };
        let remote = bench.remote(&failing, &calm);
        let wanted = fifth.name();
        let failed = rollback(&remote, Some(&wanted), Duration::from_secs(1), &|_| {}).unwrap();
        let failure = failed.failure.as_deref().unwrap();
        assert!(failure.contains("no 2xx answer"), "{failure}: {}", bench.state());
        assert!(failed.rolled_back && failed.settled);
        assert_eq!(bench.live().1, "3");
        assert!(bench.releases().contains(&fifth.name()));
        assert_eq!(bench.history(), names(&[&fifth, &third]));
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn rollback_without_history_walks_the_previous_chain() {
        let bench = Bench::new("chain");
        let target = Target { keep: 5, ..bench.target(None) };
        let deployed = ["1", "2", "3", "4"].map(|version| bench.deploy(&target, version));
        let [first, second, third, _] = &deployed;
        // A history the host cannot read counts as none, as on a host an older kit deployed
        // to: list still answers, and each bare rollback goes one release further back.
        let history = bench.dir.join("host/history");
        fs::set_permissions(&history, fs::Permissions::from_mode(0o000)).unwrap();
        let listing = bench.remote(&target, &calm).list().unwrap();
        assert_eq!(listing.rollback(), Some(&third.name()));
        for (back, kept) in [(third, 3), (second, 2), (first, 1)] {
            assert_eq!(bench.rollback(&target).unwrap().name(), back.name());
            assert_eq!(bench.history(), names(&deployed.iter().take(kept).collect::<Vec<_>>()));
        }
        let none = bench.rollback(&target).unwrap();
        assert!(none.failure.as_deref().unwrap().contains("no record of the release before"));
        assert_eq!(bench.live().1, "1");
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
        // A lock that another deploy holds stops this one before the upload, with an outcome.
        fs::create_dir_all(host.join("deploy.lock")).unwrap();
        fs::create_dir_all(host.join("releases/old.partial")).unwrap();
        let refused = bench.deploy(&target, "1");
        assert!(refused.failure.as_deref().unwrap().contains("is locked by"));
        assert!(!refused.settled && !refused.switched && refused.live.is_none());
        assert!(refused.release.is_none() && refused.error.is_none());
        assert!(host.join("releases/old.partial").exists());
        assert!(!bench.dir.join("repo/dist").exists());
        bench.remote(&target, &calm).unlock(None).unwrap();
        // A leftover kit cannot remove stays and stops nothing.
        let stuck = host.join("releases/stuck.partial/ro");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(stuck.join("file"), "").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o555)).unwrap();
        let second = bench.deploy(&target, "2");
        // It stays renamed out of the way, so no unpack can fill it.
        let dead: Vec<PathBuf> = fs::read_dir(host.join("releases"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.display().to_string().contains("/.stuck.partial.dead."))
            .collect();
        assert_eq!(dead.len(), 1, "{dead:?}");
        fs::set_permissions(dead[0].join("ro"), fs::Permissions::from_mode(0o755)).unwrap();
        let release = host.join("releases").join(second.name());
        assert_eq!(fs::read_to_string(release.join("sub/version")).unwrap(), "2");
        assert_eq!(fs::read_to_string(release.join("data/kept")).unwrap(), "kept");
        assert!(!host.join("releases/old.partial").exists());
        assert!(!bench.locked());
        // A build that fails names the release that stays live.
        let broken = Target { build: "echo broken; exit 3".into(), ..target };
        let built = bench.deploy(&broken, "3");
        assert_eq!(built.failure.as_deref(), Some("build exited with 3: broken"));
        assert!(built.settled && !built.switched && built.release.is_none());
        assert_eq!(built.live.as_deref(), Some(second.name().as_str()));
        let line = format!("build exited with 3: broken; {} is live", second.name());
        assert_eq!(summary(&built), line);
        assert_eq!(bench.releases(), vec![second.name()]);
        assert!(!bench.locked());
        // So does a build that exits 0 but leaves only an empty folder to publish, before the
        // upload: git archive would pack the empty tree, and with no `after` to fail, the
        // switch would keep it live.
        let hollow = Target {
            build: "rm -rf dist && mkdir -p dist/sub".into(),
            publish: Some("dist".into()),
            after: String::new(),
            ..bench.target(None)
        };
        let empty = bench.deploy(&hollow, "hollow");
        let failure = "the release would be empty: dist/ holds no file after the build";
        assert_eq!(empty.failure.as_deref(), Some(failure));
        assert!(empty.settled && !empty.switched && empty.release.is_none());
        assert_eq!(summary(&empty), format!("{failure}; {} is live", second.name()));
        assert!(fs::read_link(host.join("current")).unwrap().ends_with(second.name()));
        assert_eq!(bench.releases(), vec![second.name()]);
        assert!(!bench.locked());
        // Without a build that folder is a bad setting, which exits 2 before the host.
        let unbuilt = Target { build: String::new(), ..hollow };
        let error = check_head(&bench.dir.join("repo"), &unbuilt, &|_| {}, LIMIT).unwrap_err();
        assert!(crate::output::is_usage(&error), "{error:#}");
        assert_eq!(error.to_string(), "the release would be empty: dist/ holds no file");
        // So is an entry git archive --add-file would refuse under the lock, named.
        let pipe = bench.dir.join("repo/dist/sub/pipe");
        assert!(Process::new("mkfifo").arg(&pipe).status().unwrap().success());
        let error = check_head(&bench.dir.join("repo"), &unbuilt, &|_| {}, LIMIT).unwrap_err();
        assert!(crate::output::is_usage(&error), "{error:#}");
        let refused = "dist/sub/pipe is a FIFO, which git archive cannot add";
        assert!(error.to_string().ends_with(refused), "{error}");
        // A build that removes the folder fails the deploy under the lock the same way, with
        // the outcome and the log.
        let gone = Target { build: "rm -rf dist".into(), ..unbuilt };
        let removed = bench.deploy(&gone, "gone").failure.unwrap();
        assert!(removed.ends_with("/dist is not a directory after the build"), "{removed}");
        assert!(fs::read_link(host.join("current")).unwrap().ends_with(second.name()));
        assert!(!bench.locked());
        // A refused lock leaves the outcome unsettled, as whoever holds it may switch, and names
        // what was live when kit asked; nothing goes up.
        fs::create_dir_all(host.join("deploy.lock")).unwrap();
        let refused = bench.deploy(&broken, "4");
        assert!(refused.failure.as_deref().unwrap().contains("is locked by"));
        assert!(!refused.settled && refused.live.is_none() && refused.release.is_none());
        assert_eq!(refused.previous.as_deref(), Some(second.name().as_str()));
        let asked = format!("; {} was live when kit asked", second.name());
        assert!(summary(&refused).ends_with(&asked), "{}", summary(&refused));
        assert_eq!(bench.releases(), vec![second.name()]);
        // So does a lock a switch holds that still runs: its fresh heartbeat.
        fs::create_dir_all(host.join("runs")).unwrap();
        fs::write(host.join("runs/switch.state"), "").unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        fs::write(host.join("runs/switch.beat"), now.as_secs().to_string()).unwrap();
        let remote = bench.remote(&broken, &calm);
        let repo = bench.dir.join("repo");
        let head = check_head(&repo, &broken, &|_| {}, LIMIT).unwrap();
        let busy = deploy(&remote, &repo, head, Duration::from_secs(1), &|_| {}).unwrap();
        assert!(busy.failure.as_deref().unwrap().contains("is locked by the switch"));
        assert!(!busy.settled && busy.live.is_none());
        assert_eq!(busy.previous.as_deref(), Some(second.name().as_str()));
        fs::remove_dir_all(host.join("runs")).unwrap();
        remote.unlock(None).unwrap();
        // A lock that became another deploy's stays, and kit does not say to remove it.
        let after = "echo another > ../../deploy.lock/owner".into();
        let error = bench.deploy(&Target { after, ..bench.target(None) }, "5").error.unwrap();
        assert!(error.contains("no longer this deploy's") && !error.contains("unlock"), "{error}");
        assert!(bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn sub_project_deploys_its_folder() {
        let bench = Bench::new("sub");
        let (repo, sub) = (bench.dir.join("repo"), bench.dir.join("repo/sub"));
        fs::create_dir_all(sub.join("app")).unwrap();
        fs::write(repo.join("top"), "top").unwrap();
        fs::write(sub.join("version"), "1").unwrap();
        fs::write(sub.join("app/page"), "page").unwrap();
        bench.git(&["add", "."]);
        bench.git(&["commit", "-q", "-m", "init"]);
        // A change outside the sub-project neither stops its build nor counts as left out.
        fs::write(repo.join("top"), "changed").unwrap();
        let plain = || Target { after: String::new(), ..bench.target(None) };
        let built = Target { build: "true".into(), ..plain() };
        let paths = |paths: &[&str]| Target {
            paths: paths.iter().map(|path| path.to_string()).collect(),
            ..plain()
        };
        assert!(!check_head(&sub, &built, &|_| {}, LIMIT).unwrap().uncommitted);
        // With a publish directory, which the build may fill from outside, it gets a warning.
        let published = Target { publish: Some("app".into()), build: "true".into(), ..plain() };
        let warning = check_head(&sub, &published, &|_| {}, LIMIT).unwrap().warning.unwrap();
        assert!(warning.starts_with("uncommitted changes outside sub/ (top)"), "{warning}");
        assert!(!check_head(&sub, &plain(), &|_| {}, LIMIT).unwrap().uncommitted);
        assert!(!check_head(&sub, &paths(&[":!app"]), &|_| {}, LIMIT).unwrap().uncommitted);
        // A path that reaches outside the folder exits 2 before the host.
        for outside in ["../top", ":/top", ":(top)top"] {
            let error =
                check_head(&sub, &paths(&[outside]), &|_| {}, LIMIT).unwrap_err().to_string();
            assert!(error.ends_with("reaches outside the project's folder"), "{outside}: {error}");
        }
        // The release holds the folder alone, and its paths are relative to it.
        let all = plain();
        let remote = bench.remote(&all, &calm);
        let head = check_head(&sub, &all, &|_| {}, LIMIT).unwrap();
        let whole = deploy(&remote, &sub, head, Duration::from_secs(1), &|_| {}).unwrap();
        let release = bench.dir.join("host/releases").join(whole.name());
        assert!(release.join("version").exists() && !release.join("top").exists());
        thread::sleep(Duration::from_millis(1100));
        let target = paths(&["app"]);
        let remote = bench.remote(&target, &calm);
        let head = check_head(&sub, &target, &|_| {}, LIMIT).unwrap();
        let outcome = deploy(&remote, &sub, head, Duration::from_secs(1), &|_| {}).unwrap();
        assert!(outcome.switched, "{:?}", outcome.failure);
        let release = bench.dir.join("host/releases").join(outcome.name());
        assert_eq!(fs::read_to_string(release.join("app/page")).unwrap(), "page");
        assert!(!release.join("version").exists() && !release.join("top").exists());
        // A sub-project HEAD lacks would go up as an empty release.
        fs::create_dir_all(repo.join("new")).unwrap();
        fs::write(repo.join("new/page"), "new").unwrap();
        let error =
            check_head(&repo.join("new"), &plain(), &|_| {}, LIMIT).unwrap_err().to_string();
        assert!(error.ends_with("commit the sub-project first"), "{error}");
        // A change inside it counts.
        fs::write(sub.join("app/page"), "changed").unwrap();
        assert!(check_head(&sub, &target, &|_| {}, LIMIT).unwrap().uncommitted);
        assert!(check_head(&sub, &built, &|_| {}, LIMIT).is_err());
        assert!(check_head(&sub, &published, &|_| {}, LIMIT).is_err());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn paths_that_select_nothing_exit_2() {
        let bench = Bench::new("empty");
        let repo = bench.dir.join("repo");
        fs::create_dir_all(repo.join("app")).unwrap();
        fs::create_dir_all(repo.join("docs")).unwrap();
        fs::write(repo.join("app/page"), "page").unwrap();
        fs::write(repo.join("docs/notes"), "notes").unwrap();
        fs::write(repo.join(".gitattributes"), "docs/** export-ignore\n").unwrap();
        bench.git(&["add", "."]);
        bench.git(&["commit", "-q", "-m", "init"]);
        let paths = |paths: &[&str]| Target {
            paths: paths.iter().map(|path| path.to_string()).collect(),
            ..bench.target(None)
        };
        assert!(!check_head(&repo, &paths(&["app", "docs"]), &|_| {}, LIMIT).unwrap().uncommitted);
        // Each pathspec matches alone, and git archive would pack an empty release.
        for empty in [&["app", ":!app"][..], &["docs"]] {
            let error = check_head(&repo, &paths(empty), &|_| {}, LIMIT).unwrap_err();
            assert!(crate::output::is_usage(&error), "{error:#}");
            assert!(error.to_string().ends_with("select no file of HEAD"), "{error:#}");
        }
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn build_that_moves_head_stops_before_the_upload() {
        let bench = Bench::new("moved");
        let first = bench.deploy(&bench.target(None), "1");
        // The release would hold what the build made of the new commit under the old one's name.
        let commit = "git -c user.name=kit -c user.email=kit@example.com commit -q --allow-empty";
        let build = format!("mkdir -p dist && cp version dist/ && {commit} -m moved");
        let target = Target { build, publish: Some("dist".into()), ..bench.target(None) };
        let outcome = bench.deploy(&target, "2");
        let repo = bench.dir.join("repo");
        let checked = git(&repo, &["rev-parse", "--short", "HEAD~1"]).unwrap();
        let moved = git(&repo, &["rev-parse", "--short", "HEAD"]).unwrap();
        let failure = format!(
            "HEAD moved during the build ({checked} -> {moved}): kit ships only the commit it \
             checked; commit before kit deploy, not in [deploy] build"
        );
        assert_eq!(outcome.failure.as_deref(), Some(failure.as_str()));
        assert!(outcome.settled && !outcome.switched && outcome.release.is_none());
        assert_eq!(outcome.live.as_deref(), Some(first.name().as_str()));
        assert_eq!(bench.releases(), vec![first.name()]);
        assert!(!bench.locked());
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn commit_during_the_build_ships_the_checked_one() {
        let bench = Bench::new("committed");
        let commit = "git -c user.name=kit -c user.email=kit@example.com commit -qam moved";
        let build = format!("echo moved > version && {commit}");
        let target = Target { build, ..bench.target(None) };
        let outcome = bench.deploy(&target, "checked");
        assert!(outcome.switched, "{:?}", outcome.failure);
        // HEAD moved under the lock; the release is the commit kit checked, by content and name.
        let repo = bench.dir.join("repo");
        let checked = git(&repo, &["rev-parse", "--short", "HEAD~1"]).unwrap();
        let moved = git(&repo, &["rev-parse", "--short", "HEAD"]).unwrap();
        assert!(outcome.name().ends_with(&format!("-{checked}")), "{}", outcome.name());
        assert_eq!(bench.live().1, "checked");
        let warning = format!(
            "HEAD moved during the build ({checked} -> {moved}); the release holds {checked}, \
             the checked commit"
        );
        assert_eq!(outcome.warning.as_deref(), Some(warning.as_str()));
        fs::remove_dir_all(&bench.dir).unwrap();
    }

    #[test]
    fn stalled_upload_and_unbounded_after_leave_current() {
        let mut bench = Bench::new("stall");
        let target = bench.target(None);
        let first = bench.deploy(&target, "1");
        let unchanged = |bench: &Bench| {
            assert_eq!(bench.live(), (format!("releases/{}", first.name()), "1".into()));
            assert_eq!(bench.releases(), vec![first.name()]);
            assert!(!bench.locked());
        };
        // The host reads the upload late: kit stops it the bound after the last byte went out
        // and removes the partial release, which the host's unpack, still running, fills later.
        bench.upload = Some(Duration::from_secs(1));
        fs::write(bench.dir.join("stall-unpack"), "").unwrap();
        fs::create_dir_all(bench.dir.join("host/shared/data")).unwrap();
        let shared = Target { shared: vec!["data".into()], ..bench.target(None) };
        let start = Instant::now();
        let stalled = bench.deploy(&shared, "2");
        assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
        assert!(!bench.dir.join("stall-unpack").exists());
        let failure = stalled.failure.as_deref().unwrap();
        assert_eq!(failure, "stub: the upload stalled for 1s");
        assert!(stalled.settled && !stalled.switched && stalled.error.is_none());
        assert_eq!(stalled.live.as_deref(), Some(first.name().as_str()));
        unchanged(&bench);
        // Once the host's unpack got the data and ended, no release came in.
        let done = bench.dir.join("stall-done");
        while !done.exists() && start.elapsed() < Duration::from_secs(20) {
            thread::sleep(POLL);
        }
        assert!(done.exists());
        let releases = bench.dir.join("host/releases");
        assert!(!releases.join(stalled.name()).exists());
        assert!(!releases.join(format!("{}.partial", stalled.name())).exists());
        unchanged(&bench);
        // A host with neither setsid nor perl cannot stop `after` past --timeout: the lock call
        // refuses a deploy and a rollback before the build, a missing program.
        bench.upload = None;
        let bare = bench.dir.join("bare");
        fs::create_dir(&bare).unwrap();
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
            for entry in fs::read_dir(dir).into_iter().flatten().map_while(Result::ok) {
                if !["setsid", "perl"].map(OsString::from).contains(&entry.file_name()) {
                    // The first of a name on PATH wins, as it does for the shell.
                    let _ = std::os::unix::fs::symlink(entry.path(), bare.join(entry.file_name()));
                }
            }
        }
        fs::write(bench.dir.join("host-path"), bare.display().to_string()).unwrap();
        let built = bench.dir.join("built");
        let target = Target { build: format!("touch '{}'", built.display()), ..target };
        let deployed = bench.try_deploy(&target, "3").map(|_| ());
        let rolled = bench.rollback(&target).map(|_| ());
        for refused in [deployed, rolled] {
            let error = refused.unwrap_err();
            assert!(matches!(error.downcast_ref::<Fail>(), Some(Fail::Missing(_))), "{error:#}");
            let line = "stub: lock exited with 3: kit: after needs setsid or perl on the host";
            assert!(format!("{error:#}").starts_with(line), "{error:#}");
        }
        assert!(!built.exists());
        unchanged(&bench);
        fs::remove_dir_all(&bench.dir).unwrap();
    }
}
