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
use crate::process::{self, group};
use crate::project::{git_here, repo_top};

/// How long a stop waits after SIGTERM before SIGKILL, and after SIGKILL before it gives up.
const TERM: Duration = Duration::from_secs(5);
const KILL: Duration = Duration::from_secs(2);
/// How long kit looks at the port after a stop, for a supervisor that starts the server again.
const AGAIN: Duration = Duration::from_secs(1);

/// The processes that sit between a published port and its container and are no server of
/// their own: rootless docker's, Docker Desktop's (`com.docker.*` too), podman's (`podman`
/// and `conmon` themselves, as rootlessport may be a re-exec of podman), and the forwarders of
/// Lima and Colima.
const FORWARDERS: [&str; 14] = [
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
    "podman",
    "conmon",
];

/// A listener whose pid kit may not read.
const OTHER_UID: &str = "a process of another uid (another user's, or a rootless container's \
                         under a subordinate uid: docker ps or podman ps names it)";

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
    /// How many processes ran in what kit stopped, the group or the listener and its
    /// descendants, when the stop began.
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

/// Who gets the signals.
struct Scope {
    /// The whole group, or None for the listener and its descendants. A group's id is its
    /// leader's pid, which the system hands out again only once no process is in the group.
    group: Option<i32>,
    /// The listener's pids and the descendants seen so far, each with its start time: a pid
    /// that ended and came back as another process is no member.
    set: BTreeMap<i32, Option<u64>>,
}

/// A process from the table: pid, parent, group, start time and whether it ended but is not
/// yet reaped.
#[derive(Clone, Copy)]
struct Entry {
    pid: i32,
    parent: i32,
    group: i32,
    started: Option<u64>,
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
        bail!("port {port} ({}) is held by {OTHER_UID}, which kit may not stop", listener.address);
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
    let programs = programs(&all);
    // `outermost` runs git, so it runs once, and only when a folder is to be compared.
    let home_cell = std::cell::OnceCell::new();
    let home = || home_cell.get_or_init(|| request.here.map(outermost)).as_deref();
    for held in groups.values() {
        let pid = *held.pids.first().expect("a group holds a pid");
        for &member in &held.pids {
            if let Some(name) = programs.get(&member).and_then(|names| forwarder(names)) {
                bail!("{}", held_by_forwarder(port, member, name));
            }
        }
        if let Some(pid) = held.pids.iter().find(|pid| lineage.contains(pid)) {
            bail!("port {port} is held by pid {pid}, which runs this kit; kit does not stop it");
        }
        let folder = held.folder.as_deref();
        if !request.force && another(folder, home) {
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
    // Whether kit stopped anything but the whole group of a dev server its pidfiles register,
    // which a supervisor may start again; a dev server's keeper starts nothing again, but a
    // server stopped in its descendants only (its group holds kit's shell) gets the look.
    let mut look = false;
    for (group, held) in groups {
        let key = servers.get(&group);
        let whole = group > 1 && !mine.contains(&group);
        let pids = held.pids;
        let mut scope = Scope::new(whole.then_some(group), &pids);
        let live = scope.live(&table);
        let before = live.len();
        look |= !(whole && key.is_some());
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
            kit: key.filter(|_| whole).map(|key| format!("kit dev {}", super::name_of(key))),
            descendants_only: !whole,
        };
        if !request.json {
            println!("{}", line(&result));
        }
        results.push(result);
    }
    // A supervisor (nodemon, npm, cargo watch, a service manager) may start the server again.
    if failure.is_none() && look {
        failure = listens_again(port, home, &relist).err();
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

/// An error naming the listener, its folder and its parent when anything listens on `port` again
/// within `AGAIN`; it does not say whether that is a restart or another process.
fn listens_again<'a>(
    port: u16,
    home: impl Fn() -> Option<&'a Path>,
    relist: &impl Fn() -> Result<Vec<Listener>>,
) -> Result<()> {
    let until = Instant::now() + AGAIN;
    loop {
        let again = relist()?.into_iter().find(|listener| listener.port == port);
        if let Some(listener) = again {
            // A listener that closes between the read of the sockets and that of the processes
            // shows no pid, so only one that stays without a pid to the end counts as another
            // uid's.
            let Some(pid) = listener.pid else {
                if Instant::now() >= until {
                    bail!("port {port} listens again: {OTHER_UID}");
                }
                thread::sleep(Duration::from_millis(100));
                continue;
            };
            let command = listener.command.as_deref().unwrap_or("-");
            let folder = listener.worktree.as_deref();
            let in_folder = folder.map_or(String::new(), |folder| {
                let owner = if another(Some(folder), &home) { " (another worktree's)" } else { "" };
                format!(" in {}{owner}", folder.display())
            });
            let parent = table().iter().find(|entry| entry.pid == pid).map(|entry| entry.parent);
            let by = parent.map_or(String::new(), |parent| {
                let shown = listen::described(&[parent]);
                let shown = shown.get(&parent).and_then(|process| process.command.as_deref());
                format!(", parent pid {parent} {}", shown.unwrap_or("-"))
            });
            bail!("port {port} listens again: pid {pid} {command}{in_folder}{by}");
        }
        if Instant::now() >= until {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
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
    let what =
        if result.descendants_only { "the listener and its descendants" } else { "its group" };
    line.push_str(&format!(": stopped {what}, {} {many}", result.stopped));
    if let Some(kit) = &result.kit {
        line.push_str(&format!(" ({kit})"));
    }
    if result.descendants_only {
        line.push_str(" (the group holds the shell that runs kit, which stays)");
    }
    line
}

/// Whether `cwd` (the listener's `worktree`) is in a git worktree other than `here`, the
/// current project's repository root; a git submodule counts as the worktree it lies in. A
/// directory outside any git tree, or one that was removed, is in none; with no current
/// project every git tree is another. `home` gives `outermost` of the current project's root,
/// asked only when `cwd` is in a git tree.
fn another<'a>(cwd: Option<&Path>, home: impl FnOnce() -> Option<&'a Path>) -> bool {
    let Some(cwd) = cwd else { return false };
    if cwd.to_str().is_some_and(|cwd| cwd.ends_with(" (deleted)")) && !cwd.exists() {
        return false;
    }
    let Some(top) = repo_top(cwd) else { return false };
    let Some(home) = home() else { return true };
    outermost(top) != home
}

/// The worktree root `top`, canonical, or the outermost superproject of the submodule it is;
/// git answers nothing outside a submodule. Git runs without the repository variables kit
/// inherited (`project::git_here`), which would point every folder at one repository.
fn outermost(top: &Path) -> PathBuf {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let superproject = |dir: &Path| {
        let mut git = git_here(dir);
        git.args(["rev-parse", "--show-superproject-working-tree"]);
        let output = git.output().ok().filter(|output| output.status.success())?;
        let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (!text.is_empty()).then_some(text)
    };
    let mut top = canonical(top);
    for _ in 0..8 {
        match superproject(&top) {
            Some(text) => top = canonical(Path::new(&text)),
            None => break,
        }
    }
    top
}

/// The file names `pids` run under: the executable's and `argv[0]`'s on Linux (`/proc/PID/exe`
/// and `/proc/PID/cmdline`: podman 3's rootlessport is a re-exec of podman with another
/// `argv[0]`), `argv[0]`'s on the Mac from the ps listing `listen::described` reads.
#[cfg(target_os = "linux")]
fn programs(pids: &[i32]) -> BTreeMap<i32, Vec<String>> {
    let name = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let mut found = BTreeMap::new();
    for &pid in pids {
        let mut names = Vec::new();
        if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
            names.push(name(exe.to_string_lossy().trim_end_matches(" (deleted)")));
        }
        if let Ok(command) = std::fs::read(format!("/proc/{pid}/cmdline")) {
            let first = command.split(|&byte| byte == 0).next().unwrap_or_default();
            names.push(name(&String::from_utf8_lossy(first)));
        }
        found.insert(pid, names);
    }
    found
}

/// ps's `comm`, the last column, so a path with spaces stays whole.
#[cfg(target_os = "macos")]
fn programs(pids: &[i32]) -> BTreeMap<i32, Vec<String>> {
    let list: Vec<String> = pids.iter().map(i32::to_string).collect();
    let mut found = BTreeMap::new();
    if list.is_empty() {
        return found;
    }
    let output = Command::new("ps").args(["-o", "pid=,comm=", "-p", &list.join(",")]).output();
    let Ok(output) = output else { return found };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((pid, path)) = line.trim_start().split_once(' ') else { continue };
        let Ok(pid) = pid.parse() else { continue };
        let name = path.trim().rsplit('/').next().unwrap_or_default().to_owned();
        found.insert(pid, vec![name]);
    }
    found
}

/// The file name of the container port forwarder that a process is, when either of its `names`
/// (executable, `argv[0]`) is one; in doubt kit refuses.
fn forwarder(names: &[String]) -> Option<&str> {
    let is =
        |name: &&String| FORWARDERS.contains(&name.as_str()) || name.starts_with("com.docker.");
    names.iter().find(is).map(String::as_str)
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
    fn new(group: Option<i32>, pids: &BTreeSet<i32>) -> Scope {
        let set = pids.iter().map(|&pid| (pid, process::start_time(pid))).collect();
        Scope { group, set }
    }

    /// Whether `entry` is a member, the process kit saw under its pid.
    fn member(&self, entry: &Entry) -> bool {
        entry.started.is_some() && self.set.get(&entry.pid).copied().flatten() == entry.started
    }

    /// The members that run: the group's processes, or the listener's pids with every
    /// descendant seen so far; a zombie has ended.
    fn live(&mut self, table: &[Entry]) -> Vec<i32> {
        match self.group {
            Some(group) => {
                let members = table.iter().filter(|entry| entry.group == group && !entry.zombie);
                members.map(|entry| entry.pid).collect()
            }
            None => {
                let by_pid: BTreeMap<i32, &Entry> =
                    table.iter().map(|entry| (entry.pid, entry)).collect();
                // A pid that came back as a new child of a member is added with its new start.
                loop {
                    let parent = |entry: &Entry| by_pid.get(&entry.parent).copied();
                    let new = table.iter().filter(|entry| {
                        entry.started.is_some()
                            && !self.member(entry)
                            && parent(entry).is_some_and(|parent| self.member(parent))
                    });
                    let children: Vec<(i32, Option<u64>)> =
                        new.map(|entry| (entry.pid, entry.started)).collect();
                    if children.is_empty() {
                        break;
                    }
                    self.set.extend(children);
                }
                let alive = table.iter().filter(|entry| !entry.zombie && self.member(entry));
                alive.map(|entry| entry.pid).collect()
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
    let entry = |(pid, stat): (i32, process::Stat)| Entry {
        pid,
        parent: stat.parent,
        group: stat.group,
        started: Some(stat.started),
        zombie: stat.zombie,
    };
    process::stats().into_iter().map(entry).collect()
}

/// Every process of the machine from ps.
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
            let started = process::start_time(pid);
            table.push(Entry { pid, parent, group, started, zombie });
        }
    }
    table
}
