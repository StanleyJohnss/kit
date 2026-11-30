//! `kit wait`: waits until a URL answers, a port accepts connections, a file appears, falls
//! quiet, fills or changes, a process exits, no process matches, a git ref moves or a program
//! succeeds, so agents need no `sleep` or `until` loop. Each check repeats every 200 ms until
//! `--timeout`. A wait for markers in a file reads only what the file gained since the last
//! check. `--host` runs the check on a host over ssh instead (see `host`).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, FileType};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Result, bail};
use clap::ArgGroup;
use memchr::memmem;
use regex::bytes::Regex;
use serde::Serialize;

use crate::capture::{self, signalled};
use crate::output::{Fail, deadline, missing, print_json, short, size, usage};
use crate::process::{End, Stop};
use crate::project::{default_out, new_log, stamp, words};
use crate::{Ctx, dev, output, process, run, tools};

mod host;

pub const POLL: Duration = Duration::from_millis(200);

/// How often a wait checks in its first `FAST_FOR`: a server that comes up within a second
/// would wait up to `POLL` more for the next check.
const FAST_POLL: Duration = Duration::from_millis(25);

/// How long a wait checks every `FAST_POLL` before it checks every `POLL`.
const FAST_FOR: Duration = Duration::from_secs(1);

/// The pause before the next check of a wait that began at `begun`: `FAST_POLL` in its first
/// `FAST_FOR`, `POLL` after.
pub fn poll_after(begun: Instant) -> Duration {
    if begun.elapsed() < FAST_FOR { FAST_POLL } else { POLL }
}

/// The answer a check on another thread sends to `receiver`, looked for every `every` so the
/// wait ends once `stop` returns a reason; an answer that came with it still counts. None when
/// the thread ended without one.
pub fn answer<T, S>(
    receiver: &Receiver<T>,
    every: Duration,
    stop: impl Fn() -> Option<S>,
) -> Result<Option<T>, S> {
    loop {
        match receiver.recv_timeout(every) {
            Ok(answer) => return Ok(Some(answer)),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(reason) = stop() {
                    return receiver.try_recv().map(Some).map_err(|_| reason);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Ok(None),
        }
    }
}

/// The longest a single HTTP request or connection attempt may take.
const ATTEMPT: Duration = Duration::from_secs(5);

/// What a request that timed out saw.
const NO_ANSWER: &str = "no answer in time";

/// The most of a file a wait for markers reads at once.
const CHUNK: u64 = 1 << 20;

/// The most of an unfinished line a wait for markers keeps for the next check.
const LINE: usize = 64 << 10;

/// The bytes at the start of a file and before the end of what a wait for markers read that show
/// the file still holds what it read.
const SIGN: usize = 64;

/// The longest a git call of `--ref` may take.
const GIT: Duration = Duration::from_secs(15);

/// How often `--ref origin/NAME` asks origin.
const REMOTE: Duration = Duration::from_secs(5);

/// How often `--ref` reads a local ref, and `--changed` hashes a file whose size, mtime and
/// inode stay the same.
const LOCAL: Duration = Duration::from_secs(1);

/// The most names of changed entries the line of `--changed` lists.
const NAMES: usize = 5;

/// How often `--until` starts its program, at most.
const EVERY: Duration = Duration::from_secs(1);

/// The least time left in which `--until` starts another run.
const SHORTEST: Duration = Duration::from_millis(100);

/// The pidfiles of `--until` runs: `wait-<kit pid>-<program pid>`.
const PREFIX: &str = "wait-";

#[derive(clap::Args)]
#[command(group(
    ArgGroup::new("target")
        .required(true)
        .args(["url", "port", "file", "pid", "changed", "git_ref", "gone", "until", "run"])
))]
pub struct Args {
    /// Wait until a URL answers with --status, following redirects unless it is a 3xx.
    #[arg(long)]
    url: Option<String>,
    /// The HTTP status --url must answer with [default: 200].
    #[arg(long, value_parser = clap::value_parser!(u16).range(100..=599))]
    status: Option<u16>,
    /// Wait until 127.0.0.1 or ::1 accepts TCP connections on a port.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..))]
    port: Option<u16>,
    /// Wait until a file exists.
    #[arg(long)]
    file: Option<PathBuf>,
    /// Wait until a line of the --file holds this text; repeat it to wait for the first of
    /// several.
    #[arg(long, value_name = "TEXT")]
    contains: Vec<String>,
    /// Wait until a line of the --file matches this regular expression; may repeat.
    #[arg(long = "match", value_name = "REGEX")]
    matches: Vec<String>,
    /// Wait until the --file exists and has not changed for S seconds; with markers, whichever
    /// comes first.
    #[arg(long, value_name = "S", value_parser = clap::value_parser!(u64).range(1..))]
    quiet: Option<u64>,
    /// With --file: the file must hold a byte, a directory an entry.
    #[arg(long)]
    nonempty: bool,
    /// With --file: print the file's last N lines after the result.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=200))]
    tail: Option<u64>,
    /// Wait until a process exits.
    #[arg(long, value_parser = clap::value_parser!(i32).range(1..))]
    pid: Option<i32>,
    /// Wait until a file or directory changes, appears or goes after the wait starts.
    #[arg(long, value_name = "PATH")]
    changed: Option<PathBuf>,
    /// Wait until a git ref points at another commit than at the start; origin/NAME asks origin.
    #[arg(long = "ref", value_name = "REF")]
    git_ref: Option<String>,
    /// Wait until no process of this user has a command line matching REGEX, as `pgrep -f`
    /// matches; kit and its parents never count.
    #[arg(long, value_name = "REGEX")]
    gone: Option<String>,
    /// Run the PROGRAM given after `--` every second, without a shell, until it exits with 0.
    #[arg(long, requires = "command")]
    until: bool,
    /// The program --until runs, and its arguments.
    #[arg(last = true, requires = "until", value_name = "PROGRAM")]
    command: Vec<OsString>,
    /// Run the check of --url, --port, --file, --pid or --gone on this host over ssh, an alias
    /// from ~/.ssh/config or USER@HOST, every 2 seconds, where it only reads; --until runs its
    /// program there every second.
    #[arg(long, value_name = "ALIAS")]
    host: Option<String>,
    /// Wait until a run of `kit test --detach` or `kit run --detach` ends, and print what the
    /// call prints, with its exit code; without ID, the one that goes on in this worktree.
    #[arg(long, value_name = "ID", num_args = 0..=1, default_missing_value = "",
        conflicts_with_all = ["host", "status", "contains", "matches", "quiet", "nonempty", "tail"])]
    run: Option<String>,
    /// Seconds to wait before giving up [default: 30; 230 with --run].
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: Option<u64>,
}

/// The words after `wait` of a call that gave what to wait for as plain words, which clap
/// refuses, in the form kit takes, each with what it waits for when there are several: a bare
/// number as `--pid N` (a process) or, up to 65535, `--port N` (a port), a URL as
/// `--url URL`, anything else as the program of `--until -- PROGRAM...`, one quoted line split
/// into its words when it holds no shell syntax, else run under `sh -c`.
/// The flags given stay. None when `tail` holds no plain word, or only an empty one.
pub fn ready_form(
    command: &clap::Command,
    tail: &[String],
) -> Option<Vec<(Vec<String>, &'static str)>> {
    let plain = crate::plain_words(command, tail);
    let end = tail.iter().position(|word| word == "--").unwrap_or(tail.len());
    // After `--until`, the first plain word starts the program, up to a long flag of `kit wait`:
    // `--until test -f x --timeout 5`.
    let until = tail[..end].iter().position(|word| word == "--until");
    let start = until.and_then(|until| plain.iter().copied().find(|&at| at > until));
    let ours = |word: &String| {
        let long = word.strip_prefix("--").map(|long| long.split('=').next().unwrap_or(long));
        long.is_some_and(|long| command.get_arguments().any(|arg| arg.get_long() == Some(long)))
    };
    let stop = start.map(|start| (start..end).find(|&at| ours(&tail[at])).unwrap_or(end));
    let in_program =
        |at: usize| start.zip(stop).is_some_and(|(start, stop)| (start..stop).contains(&at));
    let mut flags: Vec<String> = Vec::new();
    let mut given: Vec<&String> = Vec::new();
    for (at, word) in tail[..end].iter().enumerate() {
        match plain.contains(&at) || in_program(at) {
            true => given.push(word),
            false if word == "--until" => {}
            false => flags.push(word.clone()),
        }
    }
    let program: Vec<&String> = tail.get(end + 1..).unwrap_or_default().iter().collect();
    let with = |more: Vec<String>| flags.iter().cloned().chain(more).collect::<Vec<_>>();
    let forms = match (given.as_slice(), program.is_empty()) {
        ([], _) => return None,
        ([word], true) if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) => {
            let mut forms = vec![(with(vec!["--pid".to_owned(), (*word).clone()]), "a process")];
            if word.parse::<u16>().is_ok() {
                forms.push((with(vec!["--port".to_owned(), (*word).clone()]), "a port"));
            }
            forms
        }
        // An empty line is no program: `sh -c ''` would be ready at once.
        ([word], true) if word.trim().is_empty() => return None,
        ([word], true) if word.starts_with("http://") || word.starts_with("https://") => {
            vec![(with(vec!["--url".to_owned(), (*word).clone()]), "")]
        }
        _ => {
            let mut more = vec!["--until".to_owned(), "--".to_owned()];
            // One word is a command line in quotes: one with no shell syntax splits into its
            // words, any other runs under `sh -c`. More are the words.
            match given.as_slice() {
                [word] if program.is_empty() && plain_line(word) => {
                    more.extend(word.split_whitespace().map(str::to_owned));
                }
                [word] if program.is_empty() => {
                    more.extend(["sh".to_owned(), "-c".to_owned(), (*word).clone()]);
                }
                _ => more.extend(given.into_iter().cloned()),
            }
            more.extend(program.into_iter().cloned());
            vec![(with(more), "")]
        }
    };
    Some(forms)
}

/// Whether a command line holds no shell syntax, so its words are its program: only ASCII letters,
/// digits, spaces and `-_./:=,@%+`, and no leading `NAME=` assignment.
fn plain_line(line: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == ' ' || "-_./:=,@%+".contains(c);
    let first = line.split_whitespace().next().unwrap_or_default();
    let assignment = first.split_once('=').is_some_and(|(name, _)| {
        name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    !first.is_empty() && line.chars().all(plain) && !assignment
}

/// What kit waits for; a `Url` whose `status` is None takes any 2xx status.
pub enum Target {
    Url {
        url: String,
        status: Option<u16>,
        client: reqwest::blocking::Client,
    },
    Port(u16),
    File {
        path: PathBuf,
        markers: Vec<Marker>,
        scan: Mutex<Scan>,
        quiet: Option<Quiet>,
        nonempty: bool,
    },
    Pid(i32),
    /// `--gone`: the regex, and kit's pid and its ancestors, which never count.
    Gone(Regex, Vec<i32>),
    Until(Until),
    Changed {
        path: PathBuf,
        before: State,
        last: Mutex<Option<(State, Instant)>>,
        changes: Mutex<Vec<String>>,
    },
    Ref(GitRef),
    Remote(host::Remote),
}

/// What `--changed` compares: a file's size, mtime in ns, inode and hash when it is 1 MiB or
/// less, or a directory's entries with their type, size, mtime and inode.
#[derive(Clone, PartialEq)]
pub enum State {
    Missing,
    File { len: u64, mtime: i128, ino: u64, hash: Option<u64> },
    Dir(BTreeMap<OsString, (FileType, u64, i128, u64)>),
}

/// `--quiet`: how long the file must stay unchanged, and its size, mtime and inode when kit
/// last saw them change, with the moment it saw that and whether the mtime was in the future.
pub struct Quiet {
    after: Duration,
    seen: Mutex<Option<(Stamp, SystemTime, bool)>>,
}

/// A file's size, mtime in nanoseconds and inode.
type Stamp = (u64, i128, u64);

/// `--ref`: the ref, the branch on origin for `origin/NAME`, the checkout to ask, and the
/// commits seen.
pub struct GitRef {
    name: String,
    branch: Option<String>,
    root: PathBuf,
    /// GIT_SSH_COMMAND for `ls-remote`, unless the user set one.
    ssh: Option<&'static str>,
    seen: Mutex<RefSeen>,
}

/// `--until`: the program's file, the command as given and as text, where it runs, the log each
/// run writes its output to, and what the runs saw.
pub struct Until {
    file: PathBuf,
    command: Vec<OsString>,
    words: Vec<String>,
    cwd: PathBuf,
    log: PathBuf,
    seen: Mutex<UntilSeen>,
}

/// The runs so far, when the next may start, what the last one ended with, its exit code, and
/// the error that ends the wait when the program cannot start.
#[derive(Default)]
struct UntilSeen {
    runs: u32,
    next: Option<Instant>,
    last: String,
    exit: Option<i32>,
    fatal: Option<anyhow::Error>,
}

/// The commit at the start and the one the wait ended on, None for a missing ref; when origin
/// may be asked next and what it last said.
#[derive(Default)]
struct RefSeen {
    from: Option<Option<String>>,
    to: Option<Option<String>>,
    next: Option<Instant>,
    last: String,
}

/// A text or a regular expression a line of the file must hold.
pub enum Marker {
    Text(String),
    Regex(Regex),
}

/// How far the checks have read a file: its inode, the bytes read, the first and the last of
/// them, the line they ended in the middle of and whether its start was cut off, the count of
/// whole lines, the last line that was not blank and the marker found.
#[derive(Default)]
pub struct Scan {
    inode: u64,
    read: u64,
    head: Vec<u8>,
    tail: Vec<u8>,
    cut: bool,
    partial: Vec<u8>,
    lines: usize,
    last: String,
    found: Option<Hit>,
}

/// A marker found: its index in the markers, its line number and the line as output.
struct Hit {
    marker: usize,
    line: usize,
    text: String,
}

#[derive(Serialize)]
struct Outcome {
    target: String,
    /// The host of `--host`, null without one.
    host: Option<String>,
    ready: bool,
    seconds: f64,
    /// What made the target ready, or the last thing kit saw before it gave up.
    last: String,
    /// The marker found, its text as given or `/regex/`, its kind, `text` or `regex`, and its
    /// line number.
    marker: Option<String>,
    kind: Option<&'static str>,
    line: Option<usize>,
    /// What `--changed` saw change, one item per change.
    changes: Vec<String>,
    /// The full SHAs of `--ref` at the start and at the end, null for a missing ref.
    from: Option<String>,
    to: Option<String>,
    /// The exit code of `--until`'s last run, null without one.
    exit: Option<i32>,
    /// The last lines of the file with `--tail`.
    tail: Vec<String>,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    if let Some(id) = args.run {
        let timeout = Duration::from_secs(args.timeout.unwrap_or(230));
        return crate::detach::wait(ctx, Some(id).filter(|id| !id.is_empty()), timeout);
    }
    let timeout = Duration::from_secs(args.timeout.unwrap_or(30));
    let tail = args.tail.map(|lines| lines as usize);
    let target = Target::new(ctx, args)?;
    // The program of --until and the git of --ref run in a group of their own, so kit catches
    // the signals and stops the group itself.
    let catches = matches!(target, Target::Until(_) | Target::Ref(_));
    let signals = catches.then(process::Signals::catch);
    let start = Instant::now();
    let waited = deadline(timeout).map(|deadline| target.until(deadline));
    drop(signals);
    // A program that cannot start ends the wait with its own error, after the JSON.
    let mut fatal = None;
    if let Target::Remote(remote) = &target {
        remote.close();
        fatal = lock(&remote.seen).fatal.take();
    }
    if let Target::Until(until) = &target {
        let _ = fs::remove_file(&until.log);
        fatal = lock(&until.seen).fatal.take();
    }
    if catches && process::interrupted() != 0 {
        bail!("interrupted");
    }
    let (ready, last) = match waited? {
        Ok(ready) => (true, ready),
        Err(last) => (false, last),
    };
    let found = target.found();
    let (from, to) = match &target {
        Target::Ref(git_ref) => {
            let seen = lock(&git_ref.seen);
            (seen.from.clone().flatten(), seen.to.clone().flatten())
        }
        _ => (None, None),
    };
    let changes = match &target {
        Target::Changed { changes, .. } => lock(changes).clone(),
        _ => Vec::new(),
    };
    let outcome = Outcome {
        target: target.label(),
        host: match &target {
            Target::Remote(remote) => Some(remote.host.clone()),
            _ => None,
        },
        ready,
        seconds: start.elapsed().as_secs_f64(),
        last,
        marker: found.as_ref().map(|found| found.0.clone()),
        kind: found.as_ref().map(|found| found.1),
        line: found.map(|found| found.2),
        changes,
        from,
        to,
        exit: match &target {
            Target::Until(until) => lock(&until.seen).exit,
            Target::Remote(remote) => lock(&remote.seen).exit,
            _ => None,
        },
        tail: match (&target, tail) {
            (Target::File { path, .. }, Some(lines)) => last_lines(path, lines),
            (Target::Remote(remote), Some(_)) => lock(&remote.seen).tail.clone(),
            _ => Vec::new(),
        },
    };
    if ctx.json {
        print_json(&outcome)?;
    } else {
        if ready {
            println!("{} {} after {:.1}s", outcome.target, outcome.last, outcome.seconds);
        }
        // Before kit's line on stderr when it gave up.
        for line in &outcome.tail {
            println!("{line}");
        }
    }
    if let Some(error) = fatal {
        return Err(error);
    }
    if !ready {
        let shown =
            format!("{}: gave up after {}s: {}", outcome.target, timeout.as_secs(), outcome.last);
        if let Some(jtarget) = target.journal_label() {
            let jlast = sanitize_wait_last(&outcome.last);
            return Err(crate::output::foreign_line(
                shown,
                format!("{jtarget}: gave up after {}s: {jlast}", timeout.as_secs()),
            ));
        }
        if outcome.last.contains(", last line: ") {
            return Err(crate::output::foreign_line(
                shown,
                format!(
                    "{}: gave up after {}s: {}",
                    crate::journal::sanitize_kit_text(&outcome.target),
                    timeout.as_secs(),
                    sanitize_wait_last(&outcome.last)
                ),
            ));
        }
        bail!("{shown}");
    }
    Ok(())
}

impl Target {
    fn new(ctx: &Ctx, mut args: Args) -> Result<Target> {
        if args.status.is_some() && args.url.is_none() {
            return Err(usage("--status goes with --url"));
        }
        if args.file.is_none() && !(args.contains.is_empty() && args.matches.is_empty()) {
            return Err(usage("--contains and --match go with --file"));
        }
        for (given, flag) in [
            (args.quiet.is_some(), "--quiet"),
            (args.nonempty, "--nonempty"),
            (args.tail.is_some(), "--tail"),
        ] {
            if given && args.file.is_none() {
                return Err(usage(format!("{flag} goes with --file")));
            }
        }
        if let Some(text) = args.contains.iter().find(|text| text.contains(['\n', '\r'])) {
            return Err(usage(format!("--contains {text:?}: a marker is one line")));
        }
        if let Some(url) = args.url.as_ref().filter(|url| !http_url(url)) {
            return Err(usage(format!("--url {url}: not an http:// or https:// URL")));
        }
        if let Some(host) = args.host.take() {
            return host::Remote::new(host, args).map(Target::Remote);
        }
        if let Some(pattern) = args.gone {
            return Ok(Target::Gone(regex("--gone", &pattern)?, process::lineage()));
        }
        if args.until {
            return Ok(Target::Until(Until::new(ctx, args.command)?));
        }
        if let Some(path) = args.changed {
            let (before, _) = State::read(&path, None)
                .map_err(|error| usage(format!("--changed {}: {error}", path.display())))?;
            let last = Mutex::new(Some((before.clone(), Instant::now())));
            return Ok(Target::Changed { path, before, last, changes: Mutex::default() });
        }
        if let Some(name) = args.git_ref {
            let Some(project) = ctx.project.as_ref().filter(|project| project.git) else {
                return Err(usage(format!("--ref {name}: not in a git checkout")));
            };
            if tools::on_path("git").is_none() {
                return Err(missing("git is not on PATH"));
            }
            let branch = name.strip_prefix("origin/").map(str::to_owned);
            let root = project.repo_root().to_owned();
            let ssh = branch.as_ref().and_then(|_| crate::gitea::batch_ssh(&root));
            return Ok(Target::Ref(GitRef { name, branch, root, ssh, seen: Mutex::default() }));
        }
        if let Some(url) = args.url {
            // Checked above, with --host as well.
            return Target::client(url, Some(args.status.unwrap_or(200)), vec![]);
        }
        if let Some(port) = args.port {
            return Ok(Target::Port(port));
        }
        if let Some(path) = args.file {
            let mut markers = Vec::new();
            markers.extend(args.contains.into_iter().map(Marker::Text));
            for pattern in args.matches {
                markers.push(Marker::Regex(regex("--match", &pattern)?));
            }
            let quiet = args
                .quiet
                .map(|secs| Quiet { after: Duration::from_secs(secs), seen: Mutex::default() });
            let nonempty = args.nonempty;
            return Ok(Target::File { path, markers, scan: Mutex::default(), quiet, nonempty });
        }
        // Clap requires one of the eight.
        Ok(Target::Pid(args.pid.unwrap_or_default()))
    }

    /// A check that `url` answers with `status`, or with any 2xx status for None. A redirect
    /// status is the first answer, so kit follows no redirects for it. `roots` are trusted
    /// beside the platform's, such as an origin's CA.
    pub fn url(
        url: String,
        status: Option<u16>,
        roots: Vec<reqwest::Certificate>,
    ) -> Result<Target> {
        if !http_url(&url) {
            return Err(usage(format!("--url {url}: not an http:// or https:// URL")));
        }
        Target::client(url, status, roots)
    }

    /// `url` with any 2xx status for each of `urls`, which share one client.
    pub fn urls(urls: Vec<String>, roots: Vec<reqwest::Certificate>) -> Result<Vec<Target>> {
        let mut urls = urls.into_iter();
        let Some(first) = urls.next() else { return Ok(Vec::new()) };
        let first = Target::url(first, None, roots)?;
        let Target::Url { client, .. } = &first else { unreachable!("Target::url gives a Url") };
        let client = client.clone();
        let rest = urls.map(|url| match http_url(&url) {
            true => Ok(Target::Url { url, status: None, client: client.clone() }),
            false => Err(usage(format!("--url {url}: not an http:// or https:// URL"))),
        });
        std::iter::once(Ok(first)).chain(rest).collect()
    }

    /// `url` for a URL already checked.
    fn client(
        url: String,
        status: Option<u16>,
        roots: Vec<reqwest::Certificate>,
    ) -> Result<Target> {
        // ring, a smaller build than reqwest's default provider, aws-lc.
        let _ = rustls::crypto::ring::default_provider().install_default();
        // reqwest takes the proxy from HTTPS_PROXY, HTTP_PROXY and ALL_PROXY, and leaves out
        // the hosts in NO_PROXY.
        let mut client = reqwest::blocking::Client::builder().connect_timeout(ATTEMPT);
        if status.is_some_and(|status| (300..400).contains(&status)) {
            client = client.redirect(reqwest::redirect::Policy::none());
        }
        if !roots.is_empty() {
            client = client.tls_certs_merge(roots);
        }
        let client = client.build()?;
        Ok(Target::Url { url, status, client })
    }

    fn label(&self) -> String {
        match self {
            Target::Url { url, .. } => url.clone(),
            Target::Port(port) => format!("port {port}"),
            Target::File { path, .. } => path.display().to_string(),
            Target::Pid(pid) => format!("pid {pid}"),
            Target::Changed { path, .. } => path.display().to_string(),
            Target::Ref(git_ref) => git_ref.name.clone(),
            Target::Gone(regex, _) => format!("/{regex}/"),
            Target::Until(until) => short(&until.words.join(" ")),
            Target::Remote(remote) => remote.label(),
        }
    }

    /// The journal-safe label when the target is a foreign `--until` command.
    fn journal_label(&self) -> Option<String> {
        match self {
            Target::Until(until) => Some(crate::journal::skeleton_command(&until.words)),
            Target::Remote(remote) => remote.journal_label(),
            _ => None,
        }
    }

    /// The marker a wait for markers found, its text as given or `/regex/`, its kind and its
    /// line number.
    fn found(&self) -> Option<(String, &'static str, usize)> {
        if let Target::Remote(remote) = self {
            let (marker, line) = lock(&remote.seen).found?;
            let (name, kind) = remote.marker(marker)?;
            return Some((name, kind, line));
        }
        let Target::File { markers, scan, .. } = self else { return None };
        let scan = lock(scan);
        let hit = scan.found.as_ref()?;
        Some(match &markers[hit.marker] {
            Marker::Text(text) => (text.clone(), "text", hit.line),
            Marker::Regex(regex) => (format!("/{regex}/"), "regex", hit.line),
        })
    }

    /// Checks every `POLL` until the target is ready or `deadline` passes, a URL, port, file or
    /// pid as `poll_after` says. Returns what made it ready, or the last thing kit saw.
    pub fn until(&self, deadline: Instant) -> Result<String, String> {
        let mut before = None;
        let mut skipped = false;
        let begun = Instant::now();
        // The other targets run a program, scan the processes or hash a file at each check.
        let quick = matches!(
            self,
            Target::Url { .. } | Target::Port(_) | Target::File { .. } | Target::Pid(_)
        );
        loop {
            // `--until` and `--ref` catch signals and end on one, the group of their program or
            // git stopped already, and `--until` on a program that cannot start; other targets,
            // also deploy's, never stop here.
            if let Target::Until(until) = self
                && until.stopped()
            {
                return Err(lock(&until.seen).last.clone());
            }
            if let Target::Ref(git_ref) = self
                && process::interrupted() != 0
            {
                return Err(lock(&git_ref.seen).last.clone());
            }
            if let Target::Remote(remote) = self {
                let seen = lock(&remote.seen);
                if seen.fatal.is_some() {
                    return Err(seen.last.clone());
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let (result, more) = self.probe(left);
            match result {
                Ok(ready) => return Ok(ready),
                Err(seen) if Instant::now() >= deadline => {
                    // The deadline cuts the last request short, so its timeout hides what the
                    // attempt before it saw.
                    return Err(match before {
                        Some(before) if seen == NO_ANSWER => before,
                        _ => seen,
                    });
                }
                Err(seen) => {
                    before = Some(seen);
                    // A file read only in part is read on at once, but never twice in a row,
                    // so a log that grows fast cannot keep a core busy.
                    skipped = more && !skipped;
                    if !skipped {
                        let poll = if quick { poll_after(begun) } else { POLL };
                        thread::sleep(poll.min(deadline.saturating_duration_since(Instant::now())));
                    }
                }
            }
        }
    }

    /// `check`, and whether it read a file only in part. `limit` is the time left.
    fn probe(&self, limit: Duration) -> (Result<String, String>, bool) {
        match self {
            Target::File { path, markers, scan, quiet, nonempty }
                if !markers.is_empty() || quiet.is_some() =>
            {
                let mut wanted = None;
                let mut scan = (!markers.is_empty()).then(|| lock(scan));
                if let Some(scan) = scan.as_mut() {
                    let until = Instant::now() + limit.clamp(Duration::from_millis(100), ATTEMPT);
                    match scan.read_on(path, markers, until) {
                        Ok((Err(seen), false)) => wanted = Some(seen),
                        Ok(read) => return read,
                        Err(error) => return (Err(seen(error)), false),
                    }
                }
                // Markers go first: the file falls quiet only once they have read it all.
                let Some(quiet) = quiet else { return (Err(wanted.unwrap_or_default()), false) };
                let last = scan.as_ref().map(|scan| scan.last.as_str());
                // A marker found shows the file holds something; quiet alone does not.
                let quiet = quiet.check(path, last).and_then(|ready| {
                    if *nonempty {
                        filled(path)?;
                    }
                    Ok(ready)
                });
                match (quiet, wanted) {
                    (Ok(ready), _) => (Ok(ready), false),
                    (Err(seen), Some(wanted)) => (Err(format!("{wanted}; {seen}")), false),
                    (Err(seen), None) => (Err(seen), false),
                }
            }
            Target::Ref(git_ref) => (git_ref.check(limit.min(GIT)), false),
            Target::Until(until) => (until.check(limit), false),
            Target::Remote(remote) => (remote.check(limit), false),
            _ => (self.check(limit.min(ATTEMPT)), false),
        }
    }

    /// What became ready, or what kit saw instead; `limit` bounds a request.
    pub fn check(&self, limit: Duration) -> Result<String, String> {
        let attempt = limit.max(Duration::from_millis(100));
        match self {
            Target::Url { url, status, client } => {
                let response = client.get(url).timeout(attempt).send().map_err(|error| {
                    if error.is_timeout() { NO_ANSWER.into() } else { root(&error) }
                })?;
                let answered = format!("answered {}", response.status());
                let ready = match status {
                    Some(status) => response.status() == *status,
                    None => response.status().is_success(),
                };
                if ready { Ok(answered) } else { Err(answered) }
            }
            Target::Port(port) => {
                let mut refused = Vec::new();
                for ip in [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()] {
                    match TcpStream::connect_timeout(&SocketAddr::new(ip, *port), attempt) {
                        Ok(_) => return Ok(format!("accepts connections on {ip}")),
                        Err(error) => refused.push(format!("{} on {ip}", error.kind())),
                    }
                }
                Err(refused.join(", "))
            }
            // Only a wait for markers reads the file; a directory exists as well.
            Target::File { path, markers, quiet: None, nonempty, .. } if markers.is_empty() => {
                if *nonempty {
                    return filled(path);
                }
                fs::metadata(path).map(|_| "exists".into()).map_err(seen)
            }
            Target::File { .. } => self.probe(limit).0,
            Target::Pid(pid) => {
                if process::alive(*pid) {
                    Err("still running".into())
                } else {
                    Ok("exited".into())
                }
            }
            Target::Changed { path, before, last, changes } => {
                // A file whose size, mtime and inode stay the same is hashed once per LOCAL.
                let mut last = lock(last);
                let recent = last.as_ref().filter(|(_, hashed)| hashed.elapsed() < LOCAL);
                let (after, hashed) =
                    State::read(path, recent.map(|(state, _)| state)).map_err(seen)?;
                let found = before.diff(&after);
                let missing = matches!(after, State::Missing);
                let hashed_at = match last.take() {
                    Some((_, at)) if !hashed => at,
                    _ => Instant::now(),
                };
                *last = Some((after, hashed_at));
                if found.is_empty() {
                    return Err(if missing { "missing" } else { "unchanged" }.into());
                }
                let text = summary(&found);
                *lock(changes) = found;
                Ok(text)
            }
            Target::Ref(git_ref) => git_ref.check(limit),
            Target::Gone(regex, skip) => {
                let all =
                    process::listing(process::user()).map_err(|error| format!("{error:#}"))?;
                let mut found = all.iter().filter(|listed| {
                    !skip.contains(&listed.pid)
                        && !listed.command.is_empty()
                        && regex.is_match(&listed.command)
                });
                match found.next() {
                    Some(listed) => Err(format!(
                        "pid {} still runs: {}",
                        listed.pid,
                        short(&String::from_utf8_lossy(&listed.command))
                    )),
                    None => Ok(format!("no process matches /{regex}/")),
                }
            }
            Target::Until(until) => until.check(limit),
            Target::Remote(remote) => remote.check(limit),
        }
    }
}

/// Whether `path` holds something: a file a byte, a directory an entry.
fn filled(path: &Path) -> Result<String, String> {
    let meta = fs::metadata(path).map_err(seen)?;
    let holds = if meta.is_dir() {
        fs::read_dir(path).map_err(seen)?.next().is_some()
    } else {
        meta.len() > 0
    };
    match (holds, meta.is_dir()) {
        (false, _) => Err("empty".into()),
        (true, true) => Ok("not empty".into()),
        (true, false) => Ok(format!("not empty: {}", size(meta.len()))),
    }
}

/// The last `count` lines of `path`, from at most its last LINE bytes per line, each as one line
/// of output; none for a file kit cannot read or a directory.
pub(crate) fn last_lines(path: &Path, count: usize) -> Vec<String> {
    let read = || -> io::Result<(Vec<u8>, bool)> {
        let mut file = File::open(path)?;
        let cap = (LINE * count) as u64;
        let from = file.metadata()?.len().saturating_sub(cap);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(cap).read_to_end(&mut bytes)?;
        Ok((bytes, from > 0))
    };
    let Ok((bytes, cut)) = read() else { return Vec::new() };
    let mut lines: Vec<&[u8]> = bytes.split(|&byte| byte == b'\n').collect();
    if bytes.ends_with(b"\n") {
        lines.pop();
    }
    // The first line read from the middle of the file lost its start.
    let cut = cut && lines.len() <= count;
    if bytes.is_empty() {
        lines.clear();
    }
    let skip = lines.len().saturating_sub(count);
    lines[skip..]
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let line = capture::plain(&String::from_utf8_lossy(line));
            if cut && index == 0 { format!("…{line}") } else { line }
        })
        .collect()
}

/// A regular expression a flag gives; one that does not parse exits with 2.
fn regex(flag: &str, pattern: &str) -> Result<Regex> {
    Regex::new(pattern)
        .map_err(|error| usage(format!("{flag} {pattern}: {}", output::regex_error(error))))
}

impl Until {
    /// Finds the program, which must exist (exit 3), stops the runs a killed kit left and
    /// removes their logs, and makes the log the runs write to.
    fn new(ctx: &Ctx, command: Vec<OsString>) -> Result<Until> {
        let cwd = ctx.start.clone();
        let program = command[0].as_os_str();
        let file = run::found(program, &cwd)
            .ok_or_else(|| missing(format!("{}: no such program", program.display())))?;
        process::stop_orphans(PREFIX)?;
        let dir = default_out(ctx.project.as_ref(), "wait")?;
        sweep_logs(&dir);
        let name = Path::new(program).file_name().unwrap_or(program).to_string_lossy();
        let stem = format!("until-{}-{}-{}", std::process::id(), words(&name), stamp(false));
        let (log, _) = new_log(&dir, &stem)?;
        let words = command.iter().map(|word| run::lossy(word)).collect();
        Ok(Until { file, command, words, cwd, log, seen: Mutex::default() })
    }

    /// Whether the wait has to end now: kit caught a signal, or the program cannot start.
    fn stopped(&self) -> bool {
        process::interrupted() != 0 || lock(&self.seen).fatal.is_some()
    }

    /// Runs the program once EVERY at most, each run bounded by `limit`, the time left, and
    /// ready when it exits with 0. Between runs, and with less than SHORTEST left, it gives
    /// what the last run ended with.
    fn check(&self, limit: Duration) -> Result<String, String> {
        let mut seen = lock(&self.seen);
        let now = Instant::now();
        if seen.next.is_some_and(|next| now < next) || (seen.runs > 0 && limit < SHORTEST) {
            return Err(seen.last.clone());
        }
        seen.next = Some(now + EVERY);
        let opened = File::create(&self.log).and_then(|log| Ok((log.try_clone()?, log)));
        let (out, err) = match opened {
            Ok(pair) => pair,
            Err(error) => {
                seen.last = format!("writing {}: {error}", self.log.display());
                return Err(seen.last.clone());
            }
        };
        seen.runs += 1;
        let run = seen.runs;
        let mut command = Command::new(&self.file);
        command
            .arg0(&self.command[0])
            .args(&self.command[1..])
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err);
        let program = run::Program {
            file: &self.file,
            words: &self.words,
            cwd: &self.cwd,
            log: &self.log,
            prefix: PREFIX,
        };
        let mut child = match program.start(&mut command) {
            Ok(child) => child,
            Err(error) => {
                seen.last = format!("{error:#}");
                // A program that cannot start on the first run is not one to wait for; later,
                // as while its binary is relinked, a failed start is a failed run.
                if run == 1 {
                    let fatal = if error.downcast_ref::<Fail>().is_some() {
                        error
                    } else {
                        missing(seen.last.clone())
                    };
                    seen.fatal = Some(fatal);
                }
                return Err(seen.last.clone());
            }
        };
        let watched = program.watch(&mut child, now + limit, Stop::Sweep);
        let finished = watched.and_then(|(finished, forgotten)| {
            let finished = finished?;
            forgotten?;
            Ok(finished)
        });
        let last = || last_line(&self.log).map(|line| format!(", last line: {line}"));
        let (text, exit, cut) = match finished {
            Ok((End::Exited, status, _)) => {
                let (ended, exit) = match status.code() {
                    Some(code) => (format!("exit {code} on run {run}"), Some(code)),
                    None => (format!("{} on run {run}", signalled(status)), None),
                };
                (ended + &last().unwrap_or_default(), exit, false)
            }
            Ok((End::TimedOut, _, seconds)) => {
                let ended = format!("run {run} stopped at the deadline after {seconds:.1}s");
                (ended + &last().unwrap_or_default(), None, true)
            }
            Ok((End::Interrupted, ..)) => return Err("interrupted".into()),
            Err(error) => (format!("{error:#}"), None, false),
        };
        // A run the deadline cut short says less than the run before it.
        if cut && run > 1 {
            seen.last = format!("{}; {text}", seen.last);
        } else {
            seen.exit = exit;
            seen.last = text;
        }
        if exit == Some(0) { Ok(seen.last.clone()) } else { Err(seen.last.clone()) }
    }
}

/// Removes the logs `until-<pid>-…` in `dir` of `--until` runs whose kit no longer runs, as
/// one killed with SIGKILL leaves them; a process that only reuses the pid, this kit included,
/// started after the log was last written. It runs before this kit makes its own log.
fn sweep_logs(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|name| name.strip_prefix("until-")?.split('-').next());
        let Some(pid) = pid.and_then(|pid| pid.parse::<i32>().ok()) else { continue };
        if !process::wrote(pid, &entry.path()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Keeps kit's status prefix before `, last line: ` verbatim and reduces everything after it
/// (foreign output) to a closed-vocabulary skeleton plus lengths.
fn sanitize_wait_last(last: &str) -> String {
    match last.split_once(", last line: ") {
        Some((prefix, foreign)) => format!(
            "{}, last line: {}",
            crate::journal::sanitize_kit_text(prefix),
            crate::journal::skeleton_stderr(foreign)
        ),
        None => crate::journal::sanitize_kit_text(last),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The mtime of `meta` in nanoseconds.
fn mtime(meta: &fs::Metadata) -> i128 {
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

impl State {
    /// What `path` holds now, following a symlink; a directory's entries are not followed. A
    /// regular file of 1 MiB or less is hashed, unless `reuse` holds its size, mtime and inode,
    /// whose hash it takes; the bool says whether it hashed. Other files are never opened.
    fn read(path: &Path, reuse: Option<&State>) -> io::Result<(State, bool)> {
        let missing = |error: io::Error| match error.kind() {
            ErrorKind::NotFound => Ok((State::Missing, false)),
            _ => Err(error),
        };
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) => return missing(error),
        };
        if meta.is_dir() {
            let mut entries = BTreeMap::new();
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                // An entry removed after the listing is gone.
                let Ok(meta) = entry.metadata() else { continue };
                let entry_state = (meta.file_type(), meta.len(), mtime(&meta), meta.ino());
                entries.insert(entry.file_name(), entry_state);
            }
            return Ok((State::Dir(entries), false));
        }
        let (len, mtime, ino) = (meta.len(), mtime(&meta), meta.ino());
        let mut hash = None;
        let mut hashed = false;
        match reuse {
            Some(State::File { len: l, mtime: m, ino: i, hash: h })
                if (*l, *m, *i) == (len, mtime, ino) =>
            {
                hash = *h;
            }
            _ if meta.is_file() && len <= CHUNK => {
                let mut file = match File::open(path) {
                    Ok(file) => file,
                    Err(error) => return missing(error),
                };
                let mut bytes = Vec::new();
                file.by_ref().take(CHUNK + 1).read_to_end(&mut bytes)?;
                hash = (bytes.len() as u64 <= CHUNK).then(|| dev::fnv1a(&bytes));
                hashed = true;
            }
            _ => {}
        }
        Ok((State::File { len, mtime, ino, hash }, hashed))
    }

    /// What changed from `self` to `after`: for a directory `added NAME`, `removed NAME` and
    /// `changed NAME` in that order, otherwise one item.
    fn diff(&self, after: &State) -> Vec<String> {
        let one = |text: &str| vec![text.to_owned()];
        match (self, after) {
            (State::Missing, State::Missing) => Vec::new(),
            (State::Missing, _) => one("created"),
            (_, State::Missing) => one("removed"),
            (State::Dir(old), State::Dir(new)) => {
                let name =
                    |verb: &str, name: &OsString| format!("{verb} {}", name.to_string_lossy());
                let added = new.keys().filter(|key| !old.contains_key(*key));
                let removed = old.keys().filter(|key| !new.contains_key(*key));
                let changed = new
                    .iter()
                    .filter(|(key, entry)| old.get(*key).is_some_and(|old| old != *entry));
                let mut changes: Vec<String> = added.map(|key| name("added", key)).collect();
                changes.extend(removed.map(|key| name("removed", key)));
                changes.extend(changed.map(|(key, _)| name("changed", key)));
                changes
            }
            (State::Dir(_), _) => one("replaced by a file"),
            (_, State::Dir(_)) => one("replaced by a directory"),
            (
                State::File { len, mtime, ino, hash },
                State::File { len: new_len, mtime: new_mtime, ino: new_ino, hash: new_hash },
            ) => {
                if len != new_len {
                    vec![format!("size {} → {}", size(*len), size(*new_len))]
                } else if hash != new_hash {
                    one("content changed")
                } else if mtime != new_mtime || ino != new_ino {
                    one("modified")
                } else {
                    Vec::new()
                }
            }
        }
    }
}

/// The changes as one line, `added a, b; removed c`, with at most NAMES of them and then
/// `and N more`.
fn summary(changes: &[String]) -> String {
    let mut text = String::new();
    let mut last = "";
    for change in changes.iter().take(NAMES) {
        let (verb, name) = change.split_once(' ').unwrap_or((change, ""));
        if verb == last {
            text += ", ";
        } else {
            if !text.is_empty() {
                text += "; ";
            }
            text += verb;
            text += " ";
            last = verb;
        }
        text += name;
    }
    if changes.len() > NAMES {
        text += &format!(" and {} more", changes.len() - NAMES);
    }
    text.trim_end().to_owned()
}

impl Quiet {
    /// Whether `path` has kept its size, mtime and inode for `after`, counted from its mtime
    /// or from the check that saw them change, whichever is later; an mtime in the future
    /// counts only from the check that saw it. `last` is the last line the markers read.
    fn check(&self, path: &Path, last: Option<&str>) -> Result<String, String> {
        let meta = fs::metadata(path).map_err(seen)?;
        let stamp = (meta.len(), mtime(&meta), meta.ino());
        let now = SystemTime::now();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let mut seen = lock(&self.seen);
        let (changed, future) = match *seen {
            Some((before, at, future)) if before == stamp => (at, future),
            Some(_) => (now, modified > now),
            None if modified > now => (now, true),
            None => (SystemTime::UNIX_EPOCH, false),
        };
        *seen = Some((stamp, changed, future));
        let since = if future { changed } else { modified.max(changed) };
        let quiet = now.duration_since(since).unwrap_or_default();
        if quiet < self.after {
            return Err(format!("{}, written {:.1}s ago", size(meta.len()), quiet.as_secs_f64()));
        }
        let mut ready = format!("quiet for {}s: {}", quiet.as_secs(), size(meta.len()));
        let last =
            last.map(str::to_owned).or_else(|| last_line(path)).filter(|line| !line.is_empty());
        if let Some(line) = last {
            ready += &format!(", last line: {line}");
        }
        Ok(ready)
    }
}

/// The last line of `path` that is not blank, within its last LINE bytes.
fn last_line(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    // One byte more, which `text` drops from a line cut at the start.
    let from = file.metadata().ok()?.len().saturating_sub(LINE as u64 + 1);
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(LINE as u64 + 1).read_to_end(&mut bytes).ok()?;
    let lines = bytes.split(|&byte| byte == b'\n' || byte == b'\r').enumerate();
    let blank = |line: &[u8]| line.iter().all(u8::is_ascii_whitespace);
    let (index, line) = lines.filter(|(_, line)| !blank(line)).last()?;
    Some(text(line, from > 0 && index == 0))
}

impl GitRef {
    /// Reads the ref, or takes what git last said until LOCAL, or REMOTE for origin, has
    /// passed since kit asked it. The first answer is the start; a ref that points elsewhere,
    /// appeared or went is ready.
    fn check(&self, limit: Duration) -> Result<String, String> {
        let mut seen = lock(&self.seen);
        if seen.next.is_some_and(|next| Instant::now() < next) {
            return Err(seen.last.clone());
        }
        let every = if self.branch.is_some() { REMOTE } else { LOCAL };
        seen.next = Some(Instant::now() + every);
        let now = match self.read(limit, seen.from.is_some()) {
            Ok(now) => now,
            // A call cut short after an answer keeps that answer as the last thing seen.
            Err(error) if error == NO_ANSWER && seen.from.is_some() => {
                return Err(seen.last.clone());
            }
            Err(error) => {
                seen.last = error.clone();
                return Err(error);
            }
        };
        let short = |sha: &String| sha.chars().take(7).collect::<String>();
        let from = seen.from.get_or_insert_with(|| now.clone()).clone();
        let ready = match (&from, &now) {
            (Some(from), Some(to)) if from != to => {
                format!("moved {} → {}", short(from), short(to))
            }
            (None, Some(to)) => format!("created at {}", short(to)),
            (Some(from), None) => format!("deleted, was at {}", short(from)),
            (_, Some(at)) => {
                seen.last = format!("at {}", short(at));
                return Err(seen.last.clone());
            }
            (None, None) => {
                seen.last = "missing".into();
                return Err(seen.last.clone());
            }
        };
        seen.to = Some(now);
        Ok(ready)
    }

    /// The commit the ref points at, None when it is missing: `git rev-parse`, or for
    /// `origin/NAME` `git ls-remote`, which never prompts, through `process::run_bounded`
    /// within `limit`. A call cut short gives NO_ANSWER, or with `answered` false git's
    /// first error line before it.
    fn read(&self, limit: Duration, answered: bool) -> Result<Option<String>, String> {
        let mut command = Command::new("git");
        let head = self.branch.as_ref().map(|branch| format!("refs/heads/{branch}"));
        match &head {
            Some(head) => command.args(["ls-remote", "origin", head]),
            None => {
                command.args(["rev-parse", "--verify", "-q", &format!("{}^{{commit}}", self.name)])
            }
        };
        command.env("GIT_TERMINAL_PROMPT", "0");
        if let Some(ssh) = self.ssh {
            command.env("GIT_SSH_COMMAND", ssh);
        }
        command.current_dir(&self.root);
        let ran = process::run_bounded(&mut command, limit)
            .map_err(|error| format!("running git: {error}"))?;
        let (out, err) = (String::from_utf8_lossy(&ran.out), String::from_utf8_lossy(&ran.err));
        let said = ran.said();
        let Some(status) = ran.status else {
            return Err(match said {
                Some(said) if !answered => format!("git: {said}; {NO_ANSWER}"),
                _ => NO_ANSWER.into(),
            });
        };
        match &head {
            Some(head) if status.success() => Ok(out.lines().find_map(|line| {
                let (sha, name) = line.split_once('\t')?;
                (name == head).then(|| sha.to_owned())
            })),
            None if status.success() => Ok(Some(out.trim().to_owned())),
            // rev-parse -q says nothing and exits with 1 for a ref that is missing.
            None if status.code() == Some(1) && err.trim().is_empty() => Ok(None),
            _ => match said {
                Some(said) => Err(format!("git: {said}")),
                None => Err(format!("git: {status}")),
            },
        }
    }
}
/// An http:// or https:// URL.
pub fn http_url(url: &str) -> bool {
    let scheme = url::Url::parse(url).map(|parsed| parsed.scheme().to_owned());
    matches!(scheme.as_deref(), Ok("http" | "https"))
}

/// What kit saw instead of a file it could not read.
fn seen(error: io::Error) -> String {
    match error.kind() {
        ErrorKind::NotFound => "missing".to_owned(),
        _ => error.to_string(),
    }
}

/// The innermost cause of a request error, such as "Connection refused (os error 111)".
fn root(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    cause.to_string()
}

impl Marker {
    /// Whether `line` holds the marker; a match of a regular expression starts at `start` or
    /// later, and `^` matches only at 0.
    fn hits(&self, line: &[u8], start: usize) -> bool {
        match self {
            Marker::Text(text) => memmem::find(line, text.as_bytes()).is_some(),
            Marker::Regex(regex) => regex.is_match_at(line, start),
        }
    }

    fn name(&self) -> String {
        match self {
            Marker::Text(text) => format!("{text:?}"),
            Marker::Regex(regex) => format!("/{regex}/"),
        }
    }
}

impl Scan {
    /// Reads what `path` gained since the last call, or all of it when it shrank, another file
    /// took its name or the first or last bytes read changed, and looks for the markers line by
    /// line, a line ending at \n, \r\n or \r, the unfinished last line included. It reads no
    /// further chunk once `until` passes; the next call goes on from there. Ok holds the first
    /// marker found or what kit saw instead, and whether bytes remain unread; Err is an I/O
    /// error.
    fn read_on(
        &mut self,
        path: &Path,
        markers: &[Marker],
        until: Instant,
    ) -> io::Result<(Result<String, String>, bool)> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        // A log cut and written again past its old end between two checks keeps its inode and
        // grows, but holds other bytes at its start, as a restarted server's new banner, or
        // where the last check stopped. A header rewritten in place is read again whole too,
        // and its new first bytes are kept, so only its next change reads it again.
        let holds = |bytes: &[u8], at: u64| {
            let mut seen = vec![0; bytes.len()];
            file.read_exact_at(&mut seen, at).is_ok() && seen == bytes
        };
        let kept = meta.len() >= self.read
            && holds(&self.head, 0)
            && holds(&self.tail, self.read - self.tail.len() as u64);
        if meta.ino() != self.inode || !kept {
            *self = Scan { inode: meta.ino(), ..Scan::default() };
        }
        file.seek(SeekFrom::Start(self.read))?;
        if let Some(found) = self.feed(&mut file, markers, until)? {
            return Ok((Ok(found), false));
        }
        // The length after the read, so a file that grew meanwhile counts as unread.
        let more = self.read < file.metadata()?.len();
        let names: Vec<String> = markers.iter().map(Marker::name).collect();
        let mut seen = format!("no {} in {}", names.join(" or "), size(self.read));
        if more {
            seen += " so far";
        }
        if !self.last.is_empty() {
            seen += &format!(", last line: {}", self.last);
        }
        Ok((Err(seen), more))
    }

    /// Reads `reader` to its end, a chunk at a time, while `until` has not passed, and returns
    /// the first marker found in what it gained.
    fn feed(
        &mut self,
        reader: &mut impl Read,
        markers: &[Marker],
        until: Instant,
    ) -> io::Result<Option<String>> {
        loop {
            // A read that fails partway leaves `partial` as it was, and the next check reads
            // again from the same place.
            let before = self.partial.len();
            let gained = match (&mut *reader).take(CHUNK).read_to_end(&mut self.partial) {
                Ok(gained) => gained,
                Err(error) => {
                    self.partial.truncate(before);
                    return Err(error);
                }
            };
            self.read += gained as u64;
            let new = &self.partial[before..];
            // The head holds the first bytes of the file, and so all it read until it is full.
            let more = SIGN.saturating_sub(self.head.len()).min(new.len());
            self.head.extend_from_slice(&new[..more]);
            let keep = SIGN.saturating_sub(new.len()).min(self.tail.len());
            self.tail.drain(..self.tail.len() - keep);
            self.tail.extend_from_slice(&new[new.len().saturating_sub(SIGN)..]);
            if let Some(hit) = self.scan(markers) {
                return Ok(Some(self.hit(markers, hit)));
            }
            if gained < CHUNK as usize || Instant::now() >= until {
                return Ok(None);
            }
        }
    }

    /// Keeps the marker found and names it with its line.
    fn hit(&mut self, markers: &[Marker], hit: Hit) -> String {
        let marker = &markers[hit.marker];
        let how = if matches!(marker, Marker::Text(_)) { "contains" } else { "matches" };
        let found = format!("{how} {} on line {}: {}", marker.name(), hit.line, hit.text);
        self.found = Some(hit);
        found
    }

    /// Looks for the markers in the lines of `partial`, keeps the unfinished last line there, up
    /// to its last LINE bytes so that a line without breaks is not searched again whole on every
    /// check, and returns the first marker found with its line. A line cut that way keeps one
    /// byte more, before the place a regular expression may start, so `^` cannot match there.
    fn scan(&mut self, markers: &[Marker]) -> Option<Hit> {
        let buffer = std::mem::take(&mut self.partial);
        let mut rest = &buffer[..];
        let mut last = None;
        let mut cut = self.cut;
        loop {
            let end = rest.iter().position(|&byte| byte == b'\n' || byte == b'\r');
            let line = &rest[..end.unwrap_or(rest.len())];
            // The unfinished last line counts once it holds a byte, so nothing matches the
            // empty space after the final line break.
            if end.is_none() && line.is_empty() {
                break;
            }
            let start = usize::from(cut);
            if let Some(marker) = markers.iter().position(|marker| marker.hits(line, start)) {
                return Some(Hit { marker, line: self.lines + 1, text: text(line, cut) });
            }
            if line.iter().any(|byte| !byte.is_ascii_whitespace()) {
                last = Some((line, cut));
            }
            let Some(end) = end else { break };
            // \r\n ends one line, so a \r at the end keeps its line until the next byte shows.
            let mut next = end + 1;
            if rest[end] == b'\r' {
                match rest.get(next) {
                    Some(b'\n') => next += 1,
                    None => break,
                    Some(_) => {}
                }
            }
            self.lines += 1;
            cut = false;
            rest = &rest[next..];
        }
        if let Some((line, cut)) = last {
            self.last = text(line, cut);
        }
        if rest.len() > LINE + 1 {
            rest = &rest[rest.len() - LINE - 1..];
            cut = true;
        }
        self.cut = cut;
        self.partial = rest.to_vec();
        None
    }
}

/// A line of the file as one line of output. A line whose start was cut off starts with `…`,
/// without the byte kept before it or the rest of a character the cut split.
fn text(line: &[u8], cut: bool) -> String {
    if !cut {
        return short(String::from_utf8_lossy(line).trim());
    }
    let line = line.get(1..).unwrap_or_default();
    let start = line.iter().position(|&byte| byte & 0xC0 != 0x80).unwrap_or(line.len());
    short(&format!("…{}", String::from_utf8_lossy(&line[start..]).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that gives its bytes and then fails, as a read error partway through a file.
    struct Failing(&'static [u8]);

    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::other("read failed"));
            }
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// A read that fails partway keeps none of its bytes, so the next check, which reads again
    /// from the same place, does not see them twice.
    #[test]
    fn failed_read_keeps_nothing() {
        let markers = [Marker::Regex(Regex::new("^ready$").unwrap())];
        let until = Instant::now() + ATTEMPT;
        let mut scan = Scan::default();
        assert!(scan.feed(&mut Failing(b"rea"), &markers, until).is_err());
        let found = scan.feed(&mut &b"ready\n"[..], &markers, until).unwrap();
        assert_eq!(found.as_deref(), Some("matches /^ready$/ on line 1: ready"));
    }
}
