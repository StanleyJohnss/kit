//! `kit dev`: starts the project's dev server on a free port and waits until it answers, and
//! stops and lists the servers of every worktree. Each server runs in its own process group,
//! with a pidfile and a log in kit's state directory.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::Ctx;
use crate::output::{deadline, missing, print_json, usage};
use crate::process::{self, Record};
use crate::project::{Project, root_hash, state_dir};
use crate::{listen, page, serve, shell, slot, tools, wait};

/// The name of the server `[dev]` describes, or kit guesses.
pub const DEFAULT: &str = "web";

/// Pidfiles of dev servers are `dev-<root hash>-<name>`, the hash of the project root.
pub const PREFIX: &str = "dev-";

/// Seconds `kit dev start` and `--serve` wait for a server to answer.
const START_TIMEOUT: u64 = 120;

/// How long a server may take to end after SIGTERM before it gets SIGKILL.
const GRACE: Duration = Duration::from_secs(5);

/// `[dev]` in kit.toml: the command, with `{port}` where the port goes, and the path that
/// answers 200 once the server is ready; `[dev.servers.NAME]` adds servers of the same shape.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevConfig {
    command: Option<String>,
    ready: Option<String>,
    #[serde(default)]
    servers: BTreeMap<String, ServerConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    command: String,
    ready: Option<String>,
    /// The pages `--pages --serve=NAME` and `kit site check --serve=NAME` take in place of
    /// `[page] pages`.
    pages: Option<page::Pages>,
}

#[derive(clap::Subcommand)]
pub enum Command {
    /// Start a dev server on a free port and wait until it answers; print its URL.
    Start(StartArgs),
    /// Stop a dev server of this worktree.
    Stop {
        /// A server from [dev.servers] [default: web, the [dev] command]
        name: Option<String>,
    },
    /// List the dev servers of every worktree.
    #[command(alias = "list")]
    Ls {
        /// Also list every TCP listener reachable on loopback, with its pid, worktree and
        /// whether kit started it; changes nothing.
        #[arg(long)]
        all: bool,
    },
    /// Serve a folder as static hosting does, in the foreground; meant for [dev] command.
    Serve(serve::Args),
}

#[derive(clap::Args)]
pub struct StartArgs {
    /// A server from [dev.servers] [default: web, the [dev] command]
    name: Option<String>,
    /// Seconds to wait for the server to answer.
    #[arg(long, default_value_t = START_TIMEOUT, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
    /// Open the server for the owner through box's `show --port`.
    #[arg(long)]
    open: bool,
}

#[derive(Serialize)]
struct Server {
    name: String,
    worktree: PathBuf,
    url: Option<String>,
    pid: i32,
    /// Seconds since the server started.
    uptime: Option<u64>,
    log: PathBuf,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Start(args) => start(ctx, args),
        Command::Stop { name } => stop(ctx, name.as_deref()),
        Command::Ls { all } => ls(ctx, all),
        Command::Serve(args) => serve::run(args),
    }
}

fn start(ctx: &Ctx, args: StartArgs) -> Result<()> {
    let project = project(ctx)?;
    let name = args.name.as_deref().unwrap_or(DEFAULT);
    let up = up(project, &project.root, name, args.timeout)?;
    report(ctx, name, &up, args.open)
}

/// A server `up` found running or started, with the lock on its starts.
struct Up {
    key: String,
    record: Record,
    /// How long the server took to answer, when kit started it.
    started: Option<Duration>,
    lock: File,
}

impl Up {
    fn seen(&self) -> String {
        match self.started {
            Some(took) => format!("ready after {:.1}s", took.as_secs_f64()),
            None => "already running".into(),
        }
    }
}

/// Starts server `name` of the project at `root`, the project root of a worktree, and waits
/// until it answers, or waits for the one already running under that root's hash.
fn up(project: &Project, root: &Path, name: &str, timeout: u64) -> Result<Up> {
    let key = key(root, name)?;
    let (command, ready) = spec(project, name)?;
    // One start at a time per server, so two calls never start it twice; a `--serve` run holds
    // the lock while it uses a server it started. The wait for the lock has a --timeout of its
    // own, and the start's --timeout counts from the moment kit gets it.
    let lock = lock(&key, name, deadline(Duration::from_secs(timeout))?, timeout)?;
    let deadline = deadline(Duration::from_secs(timeout))?;
    if let Some(mut record) = process::read(&key)? {
        if record.running() {
            if let Some(url) = &record.url {
                let url = format!("{}{ready}", url.trim_end_matches('/'));
                if record.ready {
                    // A server that answered once stays up when it fails now: an agent may be
                    // using it, and a compile error can fail its page for a while.
                    if let Err(error) = until_ready(&record, &url, deadline, timeout) {
                        if process::interrupted() == 0 {
                            note(&tail(&record.log));
                        }
                        return Err(error);
                    }
                } else {
                    // A start cut off before the server answered leaves it running unchecked.
                    ready_or_stop(&key, &record, &url, deadline, timeout)?;
                    // The server holds the port lock that start took, under the start's record.
                    if let Some(port) = url::Url::parse(&url).ok().and_then(|url| url.port()) {
                        slot::claim_port(port, record.pid, &format!("{name} dev server"), root);
                    }
                    mark_ready(&key, &mut record)?;
                }
            }
            return Ok(Up { key, record, started: None, lock });
        }
        process::stop(&key, GRACE)?;
    }
    // Guessed only now, so a running server is found even when the guess would fail.
    let command = match command {
        Some(command) => command,
        None => guess(root)?,
    };
    let (port, mut port_slot) = slot::port()?;
    let url = format!("http://localhost:{port}/");
    let log = state_dir()?.join("logs").join(format!("{key}.log"));
    let dir = log.parent().context("a log without a directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    File::create(&log).with_context(|| format!("creating {}", log.display()))?;
    let command = command.replace("{port}", &port.to_string());
    let shell = ["sh".to_owned(), "-c".to_owned(), command];
    // The server holds the port's lock as long as it runs, so a start that is cut off before
    // the server binds its port does not free the port for another worktree.
    let spawned = process::spawn(&key, &shell, root, &log, Some(&url), Some(port_slot.file()));
    let mut record = spawned?;
    let begun = Instant::now();
    let ready = format!("http://localhost:{port}{ready}");
    ready_or_stop(&key, &record, &ready, deadline, timeout)?;
    // Only a server that answered keeps the record: on an error the slot drops unclaimed and
    // empties it.
    port_slot.claim(record.pid, &format!("{name} dev server"), root);
    mark_ready(&key, &mut record)?;
    Ok(Up { key, record, started: Some(begun.elapsed()), lock })
}

/// The dev server of `--serve` and the URL of a path on it. Dropping it stops the server when
/// kit started it.
pub struct Served {
    pub url: String,
    /// The pidfile name of a server kit started.
    key: Option<String>,
    /// The lock that keeps other starts waiting while kit uses a server it started.
    lock: Option<File>,
}

/// A server `--serve` started and has not stopped yet.
struct Started {
    key: String,
    name: String,
    /// In a temporary worktree: its log and lock go with it.
    temporary: bool,
}

/// The servers `--serve` started, for `stop_served`.
static SERVED: Mutex<Vec<Started>> = Mutex::new(Vec::new());

/// `path` on a stand-in server, or exit 2 for a target that is not a path there, so a command
/// checks its target before a server starts.
pub fn stand_in(path: &str) -> Result<String> {
    Ok(on_server(&url::Url::parse("http://localhost/")?, path)?.into())
}

/// The project of `--serve=NAME`, or exit 2 outside a project or for a NAME kit.toml does not
/// define, so a command checks them before it makes anything.
pub fn served_project<'a>(ctx: &'a Ctx, name: &str) -> Result<&'a Project> {
    let project = ctx.project.as_ref();
    let project = project
        .ok_or_else(|| usage("--serve runs in a git worktree or a directory with kit.toml"))?;
    spec(project, name)?;
    Ok(project)
}

/// The pages of server `name`: its `pages` in `[dev.servers.NAME]`, else `[page] pages`; and
/// the key they come from, for messages.
pub fn pages<'a>(project: &'a Project, name: &str) -> (&'a page::Pages, String) {
    // `web` is `[dev]`, so a `[dev.servers.web]`, which `--serve` refuses, gives no pages.
    let server = project.config.dev.servers.get(name).filter(|_| name != DEFAULT);
    match server.and_then(|server| server.pages.as_ref()) {
        Some(pages) => (pages, format!("[dev.servers.{name}] pages")),
        None => (&project.config.page.pages, "[page] pages".into()),
    }
}

/// Starts the project's server `name`, or takes the one the worktree runs, for a command that
/// opens `path` on it.
pub fn serve(ctx: &Ctx, name: &str, path: &str) -> Result<Served> {
    // Checked on a stand-in base first, so a target that leaves the server starts nothing.
    stand_in(path)?;
    let project = served_project(ctx, name)?;
    serve_in(project, &project.root, name, path, None)
}

/// As `serve`, in the worktree at `root`; `at` names the commit of a temporary worktree, whose
/// server kit always starts and whose log goes when it stops.
pub fn serve_in(
    project: &Project,
    root: &Path,
    name: &str,
    path: &str,
    at: Option<&str>,
) -> Result<Served> {
    // A signal then ends the waits early, and kit stops a server it started before it exits.
    process::catch_signals();
    let up = match up(project, root, name, START_TIMEOUT) {
        Ok(up) => up,
        Err(error) => {
            // The temporary worktree's key is new each run, so nothing else would stop a server
            // left running there or remove its files; they stay only with a server kit could
            // not stop.
            if at.is_some()
                && let Ok(key) = key(root, name)
            {
                match process::stop(&key, GRACE) {
                    Ok(_) => remove_files(&key),
                    Err(stop) => note(&format!(
                        "kit: warning: stopping {name}: {stop:#}; its log and lock stay"
                    )),
                }
            }
            return Err(error);
        }
    };
    let (seen, base) = (up.seen(), up.record.url.clone().unwrap_or_default());
    // Built before anything else can fail, so a server kit started is stopped on any error.
    let mut served = Served { url: String::new(), key: None, lock: None };
    if up.started.is_some() {
        let (key, name, temporary) = (up.key.clone(), name.to_owned(), at.is_some());
        served_keys().push(Started { key, name, temporary });
        served.key = Some(up.key);
        served.lock = Some(up.lock);
    }
    let after = if served.lock.is_some() { "kit stops it after the run" } else { "it stays" };
    let at = at.map(|at| format!(" at {at}")).unwrap_or_default();
    note(&format!("kit: {name}{at} {base} {seen}, {after}"));
    let base =
        url::Url::parse(&base).map_err(|_| anyhow!("{name} {base:?}: cannot open {path} on it"))?;
    served.url = on_server(&base, path)?.into();
    Ok(served)
}

/// `path` on the server at `base`, or exit 2 for a target that is not a path there.
fn on_server(base: &url::Url, path: &str) -> Result<url::Url> {
    let url = Some(path).filter(|path| path.starts_with('/'));
    url.and_then(|path| page::on_site(base, path))
        .ok_or_else(|| usage(format!("{path}: with --serve the target is a path such as /pricing")))
}

fn served_keys() -> MutexGuard<'static, Vec<Started>> {
    SERVED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Stops the servers `--serve` started that have not been stopped yet: when a signal interrupts
/// the browser, which exits without dropping `Served`.
pub fn stop_served() {
    let started = std::mem::take(&mut *served_keys());
    started.into_iter().for_each(stop_started);
}

fn stop_started(started: Started) {
    if let Err(error) = process::stop(&started.key, GRACE) {
        note(&format!("kit: warning: stopping {}: {error:#}", started.name));
    }
    if started.temporary {
        remove_files(&started.key);
    }
}

/// Stops the servers that run in the folder at `path`, a temporary worktree a killed kit left,
/// and removes their files: their key is that worktree's, which no later call names.
pub fn stop_in(path: &Path) {
    let Ok(keys) = process::list(PREFIX) else { return };
    for key in keys {
        let Ok(Some(record)) = process::read(&key) else { continue };
        if !record.cwd.starts_with(path) {
            continue;
        }
        match process::stop(&key, GRACE) {
            Ok(_) => remove_files(&key),
            Err(error) => note(&format!("kit: warning: stopping {key}: {error:#}")),
        }
    }
}

/// Removes the log and the start lock of the server `key` names.
fn remove_files(key: &str) {
    if let Ok(state) = state_dir() {
        let _ = fs::remove_file(state.join("logs").join(format!("{key}.log")));
        let _ = fs::remove_file(state.join("pids").join(format!("{key}.lock")));
    }
}

/// A line on stderr, lost where eprintln! would panic: after SIGHUP the terminal may be gone.
fn note(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

impl Drop for Served {
    fn drop(&mut self) {
        let Some(key) = &self.key else { return };
        let mut keys = served_keys();
        let at = keys.iter().position(|started| &started.key == key);
        let started = at.map(|at| keys.remove(at));
        drop(keys);
        if let Some(started) = started {
            stop_started(started);
        }
    }
}

/// Records in the pidfile that the server has answered, so a later start never stops it.
fn mark_ready(key: &str, record: &mut Record) -> Result<()> {
    record.ready = true;
    process::save(key, record)
}

/// Waits until `url` answers 200; prints the end of the log and stops the server when it exits
/// first or `deadline` passes.
fn ready_or_stop(
    key: &str,
    record: &Record,
    url: &str,
    deadline: Instant,
    timeout: u64,
) -> Result<()> {
    if let Err(error) = until_ready(record, url, deadline, timeout) {
        if process::interrupted() == 0 {
            note(&tail(&record.log));
        }
        process::stop(key, GRACE)?;
        return Err(error);
    }
    Ok(())
}

/// Waits until `url` answers 200, while the server runs. A request may take all the time left,
/// since a page compiled on its first request can take longer than kit wait's 5 seconds.
fn until_ready(record: &Record, url: &str, deadline: Instant, timeout: u64) -> Result<()> {
    let target = Arc::new(wait::Target::url(url.to_owned(), Some(200), vec![])?);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let checked = check(&target, left);
        // Also after a request that succeeded: the signal came while it ran.
        if process::interrupted() != 0 {
            bail!("{url}: interrupted");
        }
        let seen = match checked {
            Ok(_) => return Ok(()),
            Err(seen) => seen,
        };
        // The shell, the group's leader, runs as long as the command it started.
        if !process::alive(record.pid) {
            bail!("{url}: the server exited before it answered");
        }
        if Instant::now() >= deadline {
            bail!("{url}: gave up after {timeout}s: {seen}");
        }
        thread::sleep(wait::POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
}

/// `target.check(limit)` on a thread of its own, so a signal ends the wait within `wait::POLL`
/// instead of after a request that can take all the time left; that request runs on until kit
/// exits.
fn check(target: &Arc<wait::Target>, limit: Duration) -> Result<String, String> {
    let (sender, receiver) = mpsc::channel();
    let request = Arc::clone(target);
    thread::spawn(move || sender.send(request.check(limit)));
    loop {
        match receiver.recv_timeout(wait::POLL) {
            Ok(seen) => return seen,
            Err(RecvTimeoutError::Timeout) if process::interrupted() == 0 => {}
            Err(RecvTimeoutError::Timeout) => return Err("interrupted".into()),
            Err(RecvTimeoutError::Disconnected) => return Err("the request failed".into()),
        }
    }
}

fn report(ctx: &Ctx, name: &str, up: &Up, open: bool) -> Result<()> {
    let server = server(name, &up.record);
    if ctx.json {
        let mut json = serde_json::to_value(&server)?;
        json["started"] = up.started.is_some().into();
        json["ready_after"] = up.started.map(|took| took.as_secs_f64()).into();
        print_json(&json)?;
    } else {
        let url = server.url.as_deref().unwrap_or("-");
        let seen = up.seen();
        println!("{name} {url} {seen}, pid {}, log {}", server.pid, server.log.display());
    }
    if open {
        show(server.url.as_deref());
    }
    Ok(())
}

/// Puts the server in front of the owner through box's `show`, whose notice stays off kit's
/// output; a warning where it fails.
fn show(url: Option<&str>) {
    let port = url.and_then(|url| url::Url::parse(url).ok()?.port());
    let (Some(show), Some(port)) = (tools::on_path("show"), port) else {
        eprintln!("kit: warning: no `show` on PATH to open the server with");
        return;
    };
    let shown =
        Process::new(show).arg("--port").arg(port.to_string()).stdout(Stdio::null()).status();
    match shown {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("kit: warning: show --port {port} exited with {status}"),
        Err(error) => eprintln!("kit: warning: show --port {port}: {error}"),
    }
}

fn stop(ctx: &Ctx, name: Option<&str>) -> Result<()> {
    let project = project(ctx)?;
    let name = name.unwrap_or(DEFAULT);
    let key = key(&project.root, name)?;
    let running = process::read(&key)?.is_some_and(|record| record.running());
    let record = process::stop(&key, GRACE)?.filter(|_| running);
    if ctx.json {
        let pid = record.as_ref().map(|record| record.pid);
        return print_json(&serde_json::json!({ "name": name, "stopped": running, "pid": pid }));
    }
    match record {
        Some(record) => println!("{name} stopped, pid {}", record.pid),
        None => println!("{name} is not running in {}", project.root.display()),
    }
    Ok(())
}

/// Lists the servers of every worktree and removes the pidfiles of those that ended; with
/// `all` it lists the loopback listeners too and removes nothing.
fn ls(ctx: &Ctx, all: bool) -> Result<()> {
    let mut servers = Vec::new();
    // The process groups of the running servers, to tell the listeners kit started.
    let mut groups = BTreeMap::new();
    for key in process::list(PREFIX)? {
        let Some(record) = process::read(&key)? else { continue };
        if !record.running() {
            if all {
                continue;
            }
            // Only under the lock that starts hold, and only the record seen to have ended, so
            // a start that replaces it meanwhile keeps its server and its pidfile.
            if let Some(_lock) = try_lock(&key)? {
                process::forget(&key, record.pid)?;
            }
            continue;
        }
        // The root hash is 16 hex digits and a dash.
        let name = key.get(PREFIX.len() + 17..).unwrap_or(&key);
        groups.insert(record.pgid, name.to_owned());
        servers.push(server(name, &record));
    }
    let listeners = if all { Some(listen::listeners(&groups)?) } else { None };
    if ctx.json {
        return match listeners {
            Some(listeners) => print_json(&serde_json::json!({
                "servers": servers,
                "listeners": listeners,
            })),
            None => print_json(&servers),
        };
    }
    if servers.is_empty() {
        println!("no dev servers");
    }
    for server in servers {
        let url = server.url.as_deref().unwrap_or("-");
        let uptime = server.uptime.map_or("-".into(), age);
        println!(
            "{} {} {url} pid {} up {uptime} log {}",
            server.name,
            server.worktree.display(),
            server.pid,
            server.log.display()
        );
    }
    match listeners {
        Some(listeners) if listeners.is_empty() => println!("no listeners on loopback"),
        Some(listeners) => {
            listeners.iter().for_each(|listener| println!("{}", listen::line(listener)))
        }
        None => {}
    }
    Ok(())
}

fn server(name: &str, record: &Record) -> Server {
    Server {
        name: name.to_owned(),
        worktree: record.cwd.clone(),
        url: record.url.clone(),
        pid: record.pid,
        uptime: record.uptime().map(|uptime| uptime.as_secs()),
        log: record.log.clone(),
    }
}

fn project(ctx: &Ctx) -> Result<&Project> {
    let project = ctx.project.as_ref();
    project.ok_or_else(|| usage("kit dev runs in a git worktree or a directory with kit.toml"))
}

/// The pidfile name of server `name` of the project at `root`: `dev-<root hash>-NAME`.
fn key(root: &Path, name: &str) -> Result<String> {
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || !name.chars().all(valid) {
        return Err(usage(format!("{name:?}: a server name takes letters, digits, - and _")));
    }
    Ok(format!("{PREFIX}{}-{name}", root_hash(root)))
}

/// FNV-1a of `bytes`, stable across Rust releases, unlike DefaultHasher.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_from(0xcbf2_9ce4_8422_2325, bytes)
}

/// FNV-1a continued from `hash` over `bytes`.
pub fn fnv1a_from(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3))
}

/// The lock on the starts of server `name`, `key` on disk. kit waits for it until `deadline`, and
/// says so when another start or a `--serve` run holds it.
fn lock(key: &str, name: &str, deadline: Instant, timeout: u64) -> Result<File> {
    let mut waiting = false;
    loop {
        if let Some(file) = try_lock(key)? {
            return Ok(file);
        }
        if process::interrupted() != 0 {
            bail!("{name}: interrupted");
        }
        if Instant::now() >= deadline {
            bail!("{name}: another kit command kept starting or using it for {timeout}s");
        }
        if !waiting {
            note(&format!("kit: waiting for another kit command that starts or uses {name}"));
            waiting = true;
        }
        thread::sleep(wait::POLL);
    }
}

/// The lock on the starts of the server `key` names, or None while another command holds it.
fn try_lock(key: &str) -> Result<Option<File>> {
    let path = state_dir()?.join("pids").join(format!("{key}.lock"));
    let dir = path.parent().context("a lock without a directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    slot::try_lock(&path)
}

/// The command template of server `name`, None when kit has to guess it, and its ready path.
fn spec(project: &Project, name: &str) -> Result<(Option<String>, String)> {
    let dev = &project.config.dev;
    if dev.servers.contains_key(DEFAULT) {
        return Err(usage(format!("[dev.servers.{DEFAULT}]: {DEFAULT} is the [dev] command")));
    }
    let (command, ready) = if name == DEFAULT {
        (dev.command.clone(), dev.ready.clone())
    } else {
        let server = dev.servers.get(name);
        let server = server.ok_or_else(|| usage(format!("no [dev.servers.{name}] in kit.toml")))?;
        // An empty list would quietly take the sitemap in site check.
        if let Some(page::Pages::List(paths)) = &server.pages
            && paths.is_empty()
        {
            return Err(usage(format!(
                "[dev.servers.{name}] pages is empty: list paths, or leave it out for [page] pages"
            )));
        }
        (Some(server.command.clone()), server.ready.clone())
    };
    if let Some(command) = command.as_ref().filter(|command| !command.contains("{port}")) {
        return Err(usage(format!("dev command {command:?} has no {{port}} for the port")));
    }
    let ready = ready.unwrap_or_else(|| "/".into());
    if !ready.starts_with('/') {
        return Err(usage(format!("dev ready path {ready:?} does not start with /")));
    }
    Ok((command, ready))
}

/// The dev command of a project without `[dev] command`: its package.json `dev` script when
/// that runs astro, next or vite, else `kit dev serve` for a folder with index.html.
fn guess(root: &Path) -> Result<String> {
    let package = root.join("package.json");
    if let Ok(text) = fs::read_to_string(&package) {
        let json: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| usage(format!("{}: {error}", package.display())))?;
        if let Some(script) = json["scripts"]["dev"].as_str() {
            let words: Vec<&str> = script.split_whitespace().collect();
            let flags = if words.contains(&"vite") {
                "--port {port} --strictPort"
            } else if words.contains(&"astro") {
                // Astro 7 moves itself to the background when it detects an agent, unless
                // --ignore-lock keeps it in kit's process group.
                "--port {port} --ignore-lock"
            } else if words.contains(&"next") {
                // next dev listens on every interface unless told otherwise.
                "--port {port} --hostname 127.0.0.1"
            } else {
                return Err(usage(format!(
                    "the dev script {script:?} runs none of astro, next or vite: set [dev] command \
                     in kit.toml"
                )));
            };
            let locks = [
                ("pnpm-lock.yaml", "pnpm"),
                ("yarn.lock", "yarn"),
                ("bun.lock", "bun"),
                ("bun.lockb", "bun"),
            ];
            let manager = locks
                .iter()
                .find(|(lock, _)| root.join(lock).is_file())
                .map_or("npm", |(_, manager)| manager);
            need(manager)?;
            // npm alone passes flags to the script only after `--`.
            let pass = if manager == "npm" { "-- " } else { "" };
            return Ok(format!("{manager} run dev {pass}{flags}"));
        }
    }
    if root.join("index.html").is_file() {
        let exe = std::env::current_exe().context("finding kit's own binary")?;
        // Linux names the binary `kit (deleted)` once `cargo install` has replaced it, and the
        // new one is at the old path.
        let exe = exe.to_string_lossy();
        let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
        return Ok(format!("{} dev serve . --port {{port}}", shell::quote(exe)));
    }
    Err(usage(
        "no [dev] command in kit.toml, no package.json dev script and no index.html to guess from",
    ))
}

pub fn need(program: &str) -> Result<()> {
    match tools::on_path(program) {
        Some(_) => Ok(()),
        None => Err(missing(format!("{program} is not on PATH"))),
    }
}

/// The last 20 lines of the log, to show why a server did not come up.
fn tail(log: &Path) -> String {
    let text = fs::read(log).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let text = text.unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return format!("kit: {} is empty", log.display());
    }
    let shown = lines[lines.len().saturating_sub(20)..].join("\n");
    format!("kit: the last lines of {}:\n{shown}", log.display())
}

/// A duration in its largest whole unit: 45s, 12m, 3h, 2d.
pub fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}
