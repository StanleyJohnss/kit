//! The TCP listeners reachable on loopback, for `kit dev ls --all`: which process holds each,
//! in which worktree, and whether kit started it. It only reads.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

use crate::process::{self, group};
use crate::project::repo_top;
use crate::slot::{self, now};
use crate::slots::{Process, Table};

#[derive(Serialize)]
pub struct Listener {
    pub port: u16,
    pub address: IpAddr,
    /// None for a socket of a process of another uid, whose descriptors kit may not read:
    /// another user's, or a rootless container's under a subordinate uid.
    pub pid: Option<i32>,
    /// Every pid that holds the socket, such as the workers that share it; empty for another
    /// user's. `dev stop --port` stops them by their groups.
    #[serde(skip)]
    pub pids: Vec<i32>,
    pub command: Option<String>,
    /// The nearest folder above the process's directory with `.git`, else that directory; a
    /// removed directory as `/path (deleted)`.
    pub worktree: Option<PathBuf>,
    /// What of kit runs it, such as `kit dev web`, `kit browser` or `kit port lease`; None for
    /// a listener kit did not start.
    pub kit: Option<String>,
}

/// A listening socket: its port, address and the pids that hold it.
struct Socket {
    port: u16,
    address: IpAddr,
    pids: Vec<i32>,
}

/// The listeners on 127.0.0.0/8, ::1 and the wildcard addresses, by port and address, only
/// those on `port` when it is given. `dev` maps the process groups of the dev servers to their
/// names.
pub fn listeners(dev: &BTreeMap<i32, String>, port: Option<u16>) -> Result<Vec<Listener>> {
    let mut sockets = sockets(port)?;
    // `::ffff:127.0.0.1` is 127.0.0.1.
    sockets.iter_mut().for_each(|socket| socket.address = socket.address.to_canonical());
    sockets.retain(|socket| socket.address.is_loopback() || socket.address.is_unspecified());
    if sockets.is_empty() {
        return Ok(Vec::new());
    }
    sockets.sort_by_key(|socket| (socket.port, socket.address));
    // Sockets that share a port and address through SO_REUSEPORT make one listener.
    sockets.dedup_by(|next, kept| {
        let same = (next.port, next.address) == (kept.port, kept.address);
        if same {
            kept.pids.append(&mut next.pids);
        }
        same
    });
    // The lowest pid of a socket, usually the parent of the workers that share it.
    let shown: Vec<i32> =
        sockets.iter().filter_map(|socket| socket.pids.iter().min()).copied().collect();
    let described = described(&shown);
    let groups = groups(dev)?;
    let (table, slots, now) = (Table::read(), slot::dir().ok(), now());
    let listeners = sockets.into_iter().map(|socket| {
        let pid = socket.pids.iter().min().copied();
        let own: Vec<i32> = socket.pids.iter().map(|&pid| group(pid)).collect();
        let started = own.iter().find_map(|group| groups.get(group).cloned());
        // The port's lock marks a listener outside kit's groups, such as a container's port
        // proxy, when a process of the listener's group or of a kit group holds it. Only the
        // lock table tells, so kit never takes the lock itself; a lease needs no holder.
        let port = || {
            let path = slots.as_ref()?.join(format!("port-{}.lock", socket.port));
            let meta = std::fs::metadata(&path).ok()?;
            let record = slot::holder(&path);
            if let Some(lockers) = table.lockers(&meta).filter(|pids| !pids.is_empty()) {
                let lockers = lockers.into_iter().filter(|&pid| pid > 0);
                let mut holders = lockers.chain(record.as_ref().map(|record| record.pid));
                let ours = |pid| {
                    let group = group(pid);
                    group > 0 && (own.contains(&group) || groups.contains_key(&group))
                };
                if holders.any(ours) {
                    return Some("kit port lock".to_owned());
                }
            }
            let until = record?.until?;
            (until > now).then(|| "kit port lease".to_owned())
        };
        let process = pid.and_then(|pid| described.get(&pid).cloned()).unwrap_or_default();
        Listener {
            port: socket.port,
            address: socket.address,
            pid,
            pids: socket.pids,
            command: process.command,
            worktree: process.cwd.map(|cwd| worktree(&cwd)),
            kit: started.or_else(port),
        }
    });
    Ok(listeners.collect())
}

/// The process groups of kit's processes from their pidfiles: the dev servers of `dev` as
/// `kit dev NAME`, and the other running ones by the kind their pidfile's name starts with,
/// such as `kit browser`, `kit test` or `kit run`.
fn groups(dev: &BTreeMap<i32, String>) -> Result<BTreeMap<i32, String>> {
    let mut groups = BTreeMap::new();
    for key in process::list("")? {
        if key.starts_with(crate::dev::PREFIX) {
            continue;
        }
        let Ok(Some(record)) = process::read(&key) else { continue };
        if record.running() {
            let kind = key.split('-').next().unwrap_or(&key);
            groups.insert(record.pgid, format!("kit {kind}"));
        }
    }
    groups.extend(dev.iter().map(|(group, name)| (*group, format!("kit dev {name}"))));
    Ok(groups)
}

/// One listener: `4321 127.0.0.1 pid 777 node astro dev in /home/u/dev/appdock (kit dev web)`.
pub fn line(listener: &Listener) -> String {
    let pid = listener.pid.map_or("-".into(), |pid| pid.to_string());
    let mut line = format!("{} {} pid {pid}", listener.port, listener.address);
    if let Some(command) = &listener.command {
        line.push_str(&format!(" {command}"));
    }
    if let Some(worktree) = &listener.worktree {
        line.push_str(&format!(" in {}", worktree.display()));
    }
    match &listener.kit {
        Some(kit) => line.push_str(&format!(" ({kit})")),
        None => line.push_str(" (not kit)"),
    }
    line
}

/// The repository of `cwd`, or `cwd` when it is in none. Linux reads a removed directory as
/// `/path (deleted)`, which stays as it is rather than taking the repository of its parents.
pub fn worktree(cwd: &Path) -> PathBuf {
    let removed = cwd.to_str().is_some_and(|cwd| cwd.ends_with(" (deleted)"));
    if removed && !cwd.exists() {
        return cwd.to_owned();
    }
    repo_top(cwd).unwrap_or(cwd).to_owned()
}

/// The listening TCP sockets from `/proc/net/tcp` and `tcp6` (state 0A), only those on `port`
/// when it is given, with the pids of kit's user whose descriptors hold them:
/// `/proc/PID/fd/N` links to `socket:[INODE]`. Without a socket kit reads no descriptors.
#[cfg(target_os = "linux")]
fn sockets(port: Option<u16>) -> Result<Vec<Socket>> {
    use anyhow::Context;
    use std::fs;

    let mut found: Vec<(u64, Socket)> = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        // A kernel without IPv6 has no tcp6.
        let Ok(text) = fs::read_to_string(table) else { continue };
        let parsed = text.lines().skip(1).filter_map(parse_tcp);
        found.extend(parsed.filter(|(_, socket)| port.is_none_or(|port| socket.port == port)));
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let mut owners: BTreeMap<u64, Vec<i32>> =
        found.iter().map(|(inode, _)| (*inode, Vec::new())).collect();
    for entry in fs::read_dir("/proc").context("reading /proc")?.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        // Other users' descriptors are closed to kit.
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else { continue };
        for fd in fds.flatten() {
            let Ok(link) = fs::read_link(fd.path()) else { continue };
            let link = link.to_string_lossy();
            let inode = link.strip_prefix("socket:[").and_then(|rest| rest.strip_suffix(']'));
            let pids = inode.and_then(|inode| owners.get_mut(&inode.parse().ok()?));
            if let Some(pids) = pids
                && !pids.contains(&pid)
            {
                pids.push(pid);
            }
        }
    }
    let sockets = found.into_iter().map(|(inode, socket)| Socket {
        pids: owners.remove(&inode).unwrap_or_default(),
        ..socket
    });
    Ok(sockets.collect())
}

/// A listening socket's inode, port and address from a line of `/proc/net/tcp{,6}`:
/// `0: 0100007F:10E1 00000000:0000 0A … inode …`. The address is in words of 4 bytes, each
/// printed as a number in the machine's byte order.
#[cfg(target_os = "linux")]
fn parse_tcp(line: &str) -> Option<(u64, Socket)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.get(3) != Some(&"0A") {
        return None;
    }
    let (address, port) = fields.get(1)?.split_once(':')?;
    let mut bytes = Vec::with_capacity(16);
    for word in 0..address.len() / 8 {
        let word = u32::from_str_radix(address.get(word * 8..word * 8 + 8)?, 16).ok()?;
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    let address = match bytes.len() {
        4 => IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?),
        16 => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
        _ => return None,
    };
    let port = u16::from_str_radix(port, 16).ok()?;
    let inode = fields.get(9)?.parse().ok()?;
    Some((inode, Socket { port, address, pids: Vec::new() }))
}

/// The command lines and directories of processes `pids`.
#[cfg(target_os = "linux")]
pub fn described(pids: &[i32]) -> BTreeMap<i32, Process> {
    pids.iter().map(|&pid| (pid, crate::slots::process(pid))).collect()
}

/// The listening TCP sockets from lsof, which shows a user only their own processes' sockets;
/// only those on `port` when it is given.
#[cfg(target_os = "macos")]
fn sockets(port: Option<u16>) -> Result<Vec<Socket>> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    crate::dev::need("lsof")?;
    // `p` starts a process, `t` is IPv4 or IPv6, `n` the address: `127.0.0.1:4321`,
    // `[::1]:4321` or `*:4321`.
    let tcp = port.map_or("-iTCP".to_owned(), |port| format!("-iTCP:{port}"));
    let text = lsof(&["-nP", &tcp, "-sTCP:LISTEN", "-Fptn"])?;
    let mut sockets = Vec::new();
    let (mut pid, mut v6) = (0, false);
    for line in text.lines() {
        let (field, value) = line.split_at(line.len().min(1));
        match field {
            "p" => pid = value.parse().unwrap_or(0),
            "t" => v6 = value == "IPv6",
            "n" => {
                let Some((host, port)) = value.rsplit_once(':') else { continue };
                let address = match host.trim_start_matches('[').trim_end_matches(']') {
                    "*" if v6 => IpAddr::from(Ipv6Addr::UNSPECIFIED),
                    "*" => IpAddr::from(Ipv4Addr::UNSPECIFIED),
                    host => match host.parse() {
                        Ok(address) => address,
                        Err(_) => continue,
                    },
                };
                let Ok(port) = port.parse() else { continue };
                sockets.push(Socket { port, address, pids: vec![pid] });
            }
            _ => {}
        }
    }
    Ok(sockets)
}

/// The output of lsof with `args`. lsof exits 1 when it finds nothing, and when one of the
/// pids asked for has ended while it still prints the others, so exit 1 with output, or with
/// none and only warnings, counts; any other failure is an error.
#[cfg(target_os = "macos")]
fn lsof(args: &[&str]) -> Result<String> {
    use anyhow::{Context, bail};
    use std::process::{Command, Stdio};

    let output =
        Command::new("lsof").args(args).stdin(Stdio::null()).output().context("running lsof")?;
    let error = String::from_utf8_lossy(&output.stderr);
    // Warnings such as `lsof: WARNING: can't stat() …` come with exit 1 and nothing found.
    let warned = error.lines().all(|line| line.trim().is_empty() || line.contains("WARNING"));
    let found = !output.stdout.is_empty() || warned;
    if !output.status.success() && !(output.status.code() == Some(1) && found) {
        bail!("lsof: {}: {}", output.status, crate::output::short(error.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The command lines of processes `pids` from ps, another user's too, and their directories
/// from one lsof.
#[cfg(target_os = "macos")]
pub fn described(pids: &[i32]) -> BTreeMap<i32, Process> {
    use crate::output::short;

    let mut described: BTreeMap<i32, Process> =
        pids.iter().map(|&pid| (pid, Process { pid, ..Process::default() })).collect();
    if pids.is_empty() {
        return described;
    }
    for listed in process::listing(process::user()).unwrap_or_default() {
        if let Some(process) = described.get_mut(&listed.pid) {
            process.command = Some(short(&String::from_utf8_lossy(&listed.command)));
        }
    }
    // Another user's process, such as launchd as a restarted server's parent: ps shows its
    // command, and lsof below its folder only to root.
    let others: Vec<String> = described
        .values()
        .filter(|process| process.command.is_none())
        .map(|process| process.pid.to_string())
        .collect();
    if !others.is_empty() {
        let ps = std::process::Command::new("ps")
            .args(["-o", "pid=,args=", "-p", &others.join(",")])
            .stdin(std::process::Stdio::null())
            .output();
        for line in ps.map(|ps| ps.stdout).unwrap_or_default().split(|&byte| byte == b'\n') {
            let line = String::from_utf8_lossy(line);
            let Some((pid, command)) = line.trim_start().split_once(' ') else { continue };
            if let Some(process) = pid.parse().ok().and_then(|pid| described.get_mut(&pid)) {
                process.command = Some(short(command.trim()));
            }
        }
    }
    let list: Vec<String> = pids.iter().map(i32::to_string).collect();
    let Ok(text) = lsof(&["-a", "-d", "cwd", "-p", &list.join(","), "-Fn"]) else {
        return described;
    };
    let mut pid = 0;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse().unwrap_or(0);
        } else if let Some(path) = line.strip_prefix('n')
            && let Some(process) = described.get_mut(&pid)
        {
            process.cwd = Some(PathBuf::from(path));
        }
    }
    described
}
