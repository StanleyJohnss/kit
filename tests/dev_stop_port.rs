//! `kit dev stop --port` from a shell whose process group holds the listener, as a server
//! started with `&` does: the listener stops and the shell lives on. `pkill -f` killed that
//! shell, with exit 144.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn listening(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&address, Duration::from_millis(200)).is_ok()
}

/// What a shell of its own process group printed after it started `kit dev serve` in the
/// background, saw the port listen and ran `script`; and whether the port was up before and is
/// down after.
struct Run {
    out: String,
    up: bool,
    down: bool,
}

/// Kills the shell's process group, the server in it too, ends the port's lease and removes the
/// test's folder when the test ends, also when it fails before the stop or the stop fails.
/// `group` is set only while the shell is not reaped, so its pid, the group's id, cannot belong
/// to another process.
struct Cleanup {
    group: Option<i32>,
    port: Option<u16>,
    dir: PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(group) = self.group {
            // SAFETY: killpg has no memory effects; a group that is gone gives ESRCH.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        if let Some(port) = self.port {
            let release = Command::new(env!("CARGO_BIN_EXE_kit"))
                .args(["port", "--release", &port.to_string()])
                .stdout(Stdio::null())
                .status();
            drop(release);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A port leased from the machine's port lock with `kit port`, as a test harness takes one: below
/// the ephemeral range where the system has one, so no bind to port 0 elsewhere takes it, and
/// skipped by every other kit that takes a port while the lease lasts.
fn leased_port() -> u16 {
    let output = Command::new(env!("CARGO_BIN_EXE_kit"))
        .args(["port", "--hold", "120"])
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success(), "kit port failed");
    String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
}

fn in_shell(name: &str, serve: &str, script: &str) -> Run {
    let dir = std::env::temp_dir().join(format!("kit-{name}-{}", std::process::id()));
    let mut cleanup = Cleanup { group: None, port: None, dir: dir.clone() };
    std::fs::create_dir_all(dir.join("site")).unwrap();
    let port = leased_port();
    cleanup.port = Some(port);
    // The shell is the leader of a group of its own, and the server joins it.
    let script = format!("{serve}\nread go\n{script}");
    let mut shell = Command::new("sh")
        .args(["-c", &script])
        .env("KIT", env!("CARGO_BIN_EXE_kit"))
        .env("DIR", &dir)
        .env("PORT", port.to_string())
        .env("XDG_STATE_HOME", dir.join("state"))
        .current_dir(&dir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    cleanup.group = Some(shell.id() as i32);
    let until = Instant::now() + Duration::from_secs(20);
    while !listening(port) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    let up = listening(port);
    shell.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut out = String::new();
    shell.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    let down = !listening(port);
    // The group goes before the shell is reaped, while its id still names it.
    // SAFETY: killpg has no memory effects; a group that is gone gives ESRCH.
    unsafe { libc::killpg(shell.id() as i32, libc::SIGKILL) };
    cleanup.group = None;
    shell.wait().unwrap();
    Run { out, up, down }
}

const SERVE: &str = r#""$KIT" dev serve "$DIR/site" --port "$PORT" >/dev/null 2>&1 &"#;

#[test]
fn stop_port_leaves_the_shell_that_holds_the_group() {
    let script = r#"
        "$KIT" dev stop --port "$PORT"
        echo "stop exit $?"
        echo shell alive
    "#;
    let run = in_shell("stop-port", SERVE, script);
    assert!(run.up, "the server never listened");
    assert!(run.out.contains("stop exit 0"), "{}", run.out);
    assert!(run.out.contains("shell alive"), "{}", run.out);
    assert!(run.down, "the port still listens");
}
