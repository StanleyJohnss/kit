//! `kit dev stop --port N`: stops what listens on a loopback TCP port, found by its socket and
//! never by name, and never the shell that runs kit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Serialize;

use crate::listen::{self, Listener};
use crate::output::print_json;
use crate::process;
use crate::project::repo_top;

/// How long a stop waits after SIGTERM before SIGKILL, and after SIGKILL before it gives up.
const TERM: Duration = Duration::from_secs(5);
const KILL: Duration = Duration::from_secs(2);

/// The processes that sit between a published port and its container and are no server of
/// their own: rootless docker's, Docker Desktop's (`com.docker.*` too), podman's, and the
/// forwarders of Lima and Colima.
const FORWARDERS: [&str; 12] = [
    "rootlessport",
    "docker-proxy",
    "rootlesskit",
    "vpnkit",
    "vpnkit-bridge",
    "pasta",
    "pasta.avx2",
    "slirp4netns",
    "gvproxy",
    "limactl",
    "lima-hostagent",
    "colima",
];

pub struct Request<'a> {
    pub port: u16,
    /// Also stop a listener that runs in another worktree.
    pub force: bool,
    /// The repository root of the current project, None outside a project.
    pub here: Option<&'a Path>,
    pub json: bool,
}

/// One process group that holds the port, as the line and `--json` show it.
#[derive(Serialize)]
struct Stopped {
    port: u16,
    pid: i32,
    command: Option<String>,
    folder: Option<PathBuf>,
    /// The processes that ended.
    stopped: usize,
    /// `kit dev NAME` for a dev server of kit.
    kit: Option<String>,
    /// True when the group holds kit's shell, so only the listener and its descendants stopped.
    descendants_only: bool,
}

/// One process group that holds the port, with what the lookup shows of its lowest pid.
struct Held {
    pids: BTreeSet<i32>,
    command: Option<String>,
    folder: Option<PathBuf>,
}

/// What the stop leaves for the check of a respawn.
struct Stop {
    /// The groups kit signalled whole.
    groups: BTreeSet<i32>,
    /// Every process that was in a stopped group, kit's own lineage left out: a process of
    /// them that survives may be the supervisor that starts the server again.
    members: BTreeSet<i32>,
}

/// Who gets the signals.
struct Scope {
    /// The whole group, or None for the listener and its descendants.
    group: Option<i32>,
    set: BTreeSet<i32>,
}

/// A process from the table: pid, parent, group and whether it ended but is not yet reaped.
#[derive(Clone, Copy)]
struct Entry {
    pid: i32,
    parent: i32,
    group: i32,
    zombie: bool,
}

/// Stops the groups that hold `request.port` among `listeners`. `servers` maps the groups of
/// kit's dev servers to their pidfile names, which `stop_server` stops as `kit dev stop` does.
/// `relist` reads the listeners again, to see whether the port came back after the stop.
pub fn run(
    request: &Request,
    listeners: Vec<Listener>,
    servers: &BTreeMap<i32, String>,
    stop_server: impl Fn(&str) -> Result<()>,
    relist: impl Fn() -> Result<Vec<Listener>>,
) -> Result<()> {
    let port = request.port;
    let listeners: Vec<Listener> =
        listeners.into_iter().filter(|listener| listener.port == port).collect();
    if listeners.is_empty() {
        bail!("nothing listens on port {port} on loopback (kit dev ls --all lists the listeners)");
    }
    if let Some(listener) = listeners.iter().find(|listener| listener.pids.is_empty()) {
        bail!(
            "port {port} ({}) is held by another user's process, which kit may not stop",
            listener.address
        );
    }
    let lineage = process::lineage();
    let mine: BTreeSet<i32> = lineage.iter().map(|&pid| group(pid)).filter(|&g| g > 1).collect();
    // The processes that hold the port, by group.
    let mut groups: BTreeMap<i32, Held> = BTreeMap::new();
    for &pid in listeners.iter().flat_map(|listener| &listener.pids) {
        let held = groups.entry(group(pid)).or_insert_with(|| Held {
            pids: BTreeSet::new(),
            command: None,
            folder: None,
        });
        held.pids.insert(pid);
    }
    // A process that ended meanwhile has no group.
    groups.remove(&-1);
    if groups.is_empty() {
        bail!("nothing listens on port {port} on loopback any more");
    }
    // Each group is judged by its own processes: its command and folder are its lowest pid's.
    let all: Vec<i32> = groups.values().flat_map(|held| held.pids.iter().copied()).collect();
    let described = listen::described(&all);
    for held in groups.values_mut() {
        let lowest = described.get(held.pids.first().expect("a group holds a pid"));
        held.command = lowest.and_then(|process| process.command.clone());
        held.folder = lowest.and_then(|process| process.cwd.as_deref()).map(listen::worktree);
    }

    // Everything is checked before the first signal.
    for held in groups.values() {
        let pid = *held.pids.first().expect("a group holds a pid");
        for &member in &held.pids {
            let command = described.get(&member).and_then(|process| process.command.as_deref());
            if let Some(name) = forwarder(member, command) {
                bail!("{}", held_by_forwarder(port, member, &name));
            }
        }
        if let Some(pid) = held.pids.iter().find(|pid| lineage.contains(pid)) {
            bail!("port {port} is held by pid {pid}, which runs this kit; kit does not stop it");
        }
        let folder = held.folder.as_deref();
        if !request.force && another(folder, request.here) {
            let command = held.command.as_deref().unwrap_or("-");
            let folder = folder.map_or("-".into(), |folder| folder.display().to_string());
            let than = match request.here {
                Some(here) => format!("another worktree than {}", here.display()),
                None => "a worktree, and this directory is in no project".into(),
            };
            bail!(
                "port {port} is held by pid {pid} {command} in {folder}, {than}; --force stops it"
            );
        }
    }

    // Each group's line prints as soon as it is stopped, so an error on a later group leaves
    // the earlier lines; with `--json` the array, or an object with the error, comes last.
    let table = table();
    let mut results = Vec::new();
    let mut failure = None;
    let mut stop = Stop { groups: BTreeSet::new(), members: BTreeSet::new() };
    // Whether a process outside the listeners and kit's lineage, such as nodemon, may start the
    // server of a group that stays; the shell that runs kit is no supervisor.
    let mut supervised = false;
    for (group, held) in groups {
        let key = servers.get(&group);
        let whole = group > 1 && !mine.contains(&group);
        let members = table.iter().filter(|entry| entry.group == group && !entry.zombie);
        stop.members.extend(members.map(|entry| entry.pid).filter(|pid| !lineage.contains(pid)));
        if whole {
            stop.groups.insert(group);
        } else {
            let parents = table.iter().filter(|entry| held.pids.contains(&entry.pid));
            let parents = parents.map(|entry| entry.parent);
            supervised |= parents.into_iter().any(|parent| {
                parent > 1
                    && !held.pids.contains(&parent)
                    && !lineage.contains(&parent)
                    && table.iter().any(|entry| entry.pid == parent)
            });
        }
        let pids = held.pids;
        let mut scope = Scope { group: whole.then_some(group), set: pids.clone() };
        let before = scope.live(&table).len();
        let ended = match key {
            // Only a group that kit's shell is not in is a server's own.
            Some(key) if whole => stop_server(key),
            _ => scope.end(&lineage),
        };
        if let Err(error) = ended {
            failure = Some(error);
            break;
        }
        let result = Stopped {
            port,
            pid: *pids.first().expect("a group holds a pid"),
            command: held.command,
            folder: held.folder,
            stopped: before,
            kit: key.filter(|_| whole).map(|key| format!("kit dev {}", name_of(key))),
            descendants_only: !whole,
        };
        if !request.json {
            println!("{}", line(&result));
        }
        results.push(result);
    }
    if failure.is_none() {
        // A supervisor in the shell's group (nodemon, npm, cargo watch) starts the server again.
        let wait = if supervised { Duration::from_secs(1) } else { Duration::ZERO };
        failure = respawned(port, wait, &stop, &relist, request.json).err();
    }
    if request.json {
        match &failure {
            None => print_json(&results)?,
            Some(error) => print_json(&Failed { stopped: &results, error: format!("{error:#}") })?,
        }
    }
    failure.map_or(Ok(()), Err)
}

/// What `--json` prints when a group could not be stopped, or the port came back.
#[derive(Serialize)]
struct Failed<'a> {
    stopped: &'a [Stopped],
    error: String,
}

/// An error naming the new listener when something that relates to the stopped processes
/// listens on `port` again within `wait`: it is in a group that was stopped whole, or a
/// process that was in a stopped group and stayed started it. An unrelated process that took
/// the freed port is only noted, on stderr with `--json`.
fn respawned(
    port: u16,
    wait: Duration,
    stop: &Stop,
    relist: &impl Fn() -> Result<Vec<Listener>>,
    json: bool,
) -> Result<()> {
    let until = Instant::now() + wait;
    loop {
        let again: Vec<Listener> =
            relist()?.into_iter().filter(|listener| listener.port == port).collect();
        if !again.is_empty() {
            let table = table();
            let related = again
                .iter()
                .find(|listener| listener.pids.iter().any(|&pid| restarted(pid, stop, &table)));
            if let Some(listener) = related {
                let pid = listener.pid.expect("a related listener has a pid");
                let command = listener.command.as_deref().unwrap_or("-");
                let parent = table.iter().find(|entry| entry.pid == pid).map(|e| e.parent);
                let by = parent.map_or(String::new(), |parent| {
                    let parent_command = listen::described(&[parent]);
                    let parent_command =
                        parent_command.get(&parent).and_then(|process| process.command.as_deref());
                    let parent_command = parent_command.unwrap_or("-");
                    format!(", respawned by its parent pid {parent} {parent_command}")
                });
                bail!(
                    "port {port} listens again: pid {pid} {command}{by}; stop its supervisor too, \
                     or it keeps starting the server"
                );
            }
            let holder = &again[0];
            let who = holder.pid.map_or("another user's process".into(), |pid| {
                format!("pid {pid} {}", holder.command.as_deref().unwrap_or("-"))
            });
            let note = format!("port {port} now held by {who}, not a restart");
            if json {
                eprintln!("{note}");
            } else {
                println!("{note}");
            }
            return Ok(());
        }
        if Instant::now() >= until {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Whether the new process `pid` is the stopped server again: it is in a group stopped whole,
/// or one of its ancestors was in a stopped group and still runs.
fn restarted(pid: i32, stop: &Stop, table: &[Entry]) -> bool {
    let mut at = pid;
    for _ in 0..256 {
        let Some(entry) = table.iter().find(|entry| entry.pid == at) else { return false };
        if at == pid && stop.groups.contains(&entry.group) {
            return true;
        }
        if at != pid && stop.members.contains(&at) && !entry.zombie {
            return true;
        }
        if entry.parent <= 1 {
            return false;
        }
        at = entry.parent;
    }
    false
}

fn line(result: &Stopped) -> String {
    let mut line = format!("{} pid {}", result.port, result.pid);
    if let Some(command) = &result.command {
        line.push_str(&format!(" {command}"));
    }
    if let Some(folder) = &result.folder {
        line.push_str(&format!(" in {}", folder.display()));
    }
    let many = if result.stopped == 1 { "process" } else { "processes" };
    line.push_str(&format!(": stopped {} {many}", result.stopped));
    if let Some(kit) = &result.kit {
        line.push_str(&format!(" ({kit})"));
    }
    if result.descendants_only {
        line.push_str(" (its group holds the shell that runs kit, which stays)");
    }
    line
}

/// The server name of a pidfile name `dev-<root hash>-NAME`; the hash is 16 hex digits.
fn name_of(key: &str) -> &str {
    key.get(super::PREFIX.len() + 17..).unwrap_or(key)
}

/// Whether `cwd` (the listener's `worktree`) is in a git worktree other than `here`, the
/// current project's repository root. A directory outside any git tree, or one that was removed, is in none; with no current
/// project every git tree is another.
fn another(cwd: Option<&Path>, here: Option<&Path>) -> bool {
    let Some(cwd) = cwd else { return false };
    if cwd.to_str().is_some_and(|cwd| cwd.ends_with(" (deleted)")) && !cwd.exists() {
        return false;
    }
    let Some(top) = repo_top(cwd) else { return false };
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    here.is_none_or(|here| canonical(top) != canonical(here))
}

/// The process group of `pid`, or -1 when it is gone.
fn group(pid: i32) -> i32 {
    // SAFETY: getpgid has no preconditions.
    unsafe { libc::getpgid(pid) }
}

/// The file name of the container port forwarder that process `pid` runs, when it is one. Only
/// the program counts, never an argument: its executable on Linux, and the program of the
/// command line (the first word, or the path up to the first space after `.app/`).
fn forwarder(pid: i32, command: Option<&str>) -> Option<String> {
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let exe = exe.map(|exe| exe.to_string_lossy().trim_end_matches(" (deleted)").to_owned());
    let command = command.map(|command| match command.find(".app/") {
        Some(app) => {
            let from = app + ".app/".len();
            let end = command[from..].find(' ').map_or(command.len(), |space| from + space);
            &command[..end]
        }
        None => command.split_whitespace().next().unwrap_or(""),
    });
    [exe.as_deref(), command]
        .into_iter()
        .flatten()
        .filter_map(|program| program.rsplit('/').next())
        .find(|name| FORWARDERS.contains(name) || name.starts_with("com.docker."))
        .map(str::to_owned)
}

/// The refusal for a port a container forwarder holds, naming the container when docker shows it.
fn held_by_forwarder(port: u16, pid: i32, helper: &str) -> String {
    let mut command = Command::new("docker");
    command.args(["ps", "--filter", &format!("publish={port}")]);
    command.args(["--format", "{{.Names}}\t{{.Label \"kit.scratch\"}}"]);
    let shown = process::run_bounded(&mut command, Duration::from_secs(10)).ok();
    let shown = shown.filter(|shown| shown.status.is_some_and(|status| status.success()));
    let text = shown.map(|shown| String::from_utf8_lossy(&shown.out).into_owned());
    let mut what = String::new();
    for found in text.iter().flat_map(|text| text.lines()) {
        let (name, scratch) = found.split_once('\t').unwrap_or((found, ""));
        if name.is_empty() {
            continue;
        }
        what.push_str(&if scratch.is_empty() {
            format!("; stop container {name} with docker stop {name}")
        } else {
            format!("; stop container {name} with kit db scratch stop {scratch}")
        });
    }
    if what.is_empty() {
        what = "; stop the container that publishes it with the tool that runs it (docker, \
                podman, Colima or Lima)"
            .into();
    }
    format!(
        "port {port} is held by a container port forwarder ({helper}, pid {pid}), not by a process kit stops{what}"
    )
}

impl Scope {
    /// The members that run: the group's processes, or the listener's pids with every
    /// descendant seen so far; a zombie has ended.
    fn live(&mut self, table: &[Entry]) -> Vec<i32> {
        match self.group {
            Some(group) => {
                let members = table.iter().filter(|entry| entry.group == group && !entry.zombie);
                members.map(|entry| entry.pid).collect()
            }
            None => {
                loop {
                    let before = self.set.len();
                    let children = table.iter().filter(|entry| self.set.contains(&entry.parent));
                    let children: Vec<i32> = children.map(|entry| entry.pid).collect();
                    self.set.extend(children);
                    if self.set.len() == before {
                        break;
                    }
                }
                let alive = table.iter().filter(|entry| !entry.zombie);
                alive.map(|entry| entry.pid).filter(|pid| self.set.contains(pid)).collect()
            }
        }
    }

    /// SIGTERM, then SIGKILL to what is left after `TERM`; an error when something survives
    /// that, too. The processes of `spare` get no signal.
    fn end(&mut self, spare: &[i32]) -> Result<()> {
        for (signal, wait) in [(libc::SIGTERM, TERM), (libc::SIGKILL, KILL)] {
            let live = self.live(&table());
            if live.is_empty() {
                return Ok(());
            }
            match self.group {
                Some(group) => process::signal_group(group, signal),
                None => live.iter().filter(|pid| !spare.contains(pid)).for_each(|&pid| {
                    // SAFETY: kill has no memory effects; a process that is gone gives ESRCH.
                    unsafe { libc::kill(pid, signal) };
                }),
            }
            let until = Instant::now() + wait;
            while Instant::now() < until {
                if self.live(&table()).is_empty() {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        let left = self.live(&table());
        if left.is_empty() {
            return Ok(());
        }
        let left: Vec<String> = left.iter().map(i32::to_string).collect();
        bail!("still running after SIGKILL: pid {}", left.join(", "));
    }
}

/// Every process of the machine with its parent and group, from `/proc/PID/stat`.
#[cfg(target_os = "linux")]
fn table() -> Vec<Entry> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    let mut table = Vec::new();
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        // The command name in parentheses may hold spaces and parentheses.
        let Some((_, rest)) = text.rsplit_once(')') else { continue };
        let mut fields = rest.split_whitespace();
        let (state, parent, group) = (fields.next(), fields.next(), fields.next());
        let numbers = (parent.and_then(|n| n.parse().ok()), group.and_then(|n| n.parse().ok()));
        if let (Some(parent), Some(group)) = numbers {
            table.push(Entry { pid, parent, group, zombie: state == Some("Z") });
        }
    }
    table
}

/// Every process of the machine from ps. Unverified on a Mac.
#[cfg(target_os = "macos")]
fn table() -> Vec<Entry> {
    let output = Command::new("ps").args(["-axo", "pid=,ppid=,pgid=,stat="]).output();
    let Ok(output) = output else { return Vec::new() };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut table = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let number = |at: usize| fields.get(at).and_then(|field| field.parse::<i32>().ok());
        if let (Some(pid), Some(parent), Some(group)) = (number(0), number(1), number(2)) {
            let zombie = fields.get(3).is_some_and(|state| state.starts_with('Z'));
            table.push(Entry { pid, parent, group, zombie });
        }
    }
    table
}
