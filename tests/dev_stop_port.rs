//! `kit dev stop --port` from a shell whose process group holds the listener, as a server
//! started with `&` does: the listener stops and the shell lives on. `pkill -f` killed that
//! shell, with exit 144.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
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

fn in_shell(name: &str, serve: &str, script: &str) -> Run {
    let dir = std::env::temp_dir().join(format!("kit-{name}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("site")).unwrap();
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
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
    let until = Instant::now() + Duration::from_secs(20);
    while !listening(port) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    let up = listening(port);
    shell.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let mut out = String::new();
    shell.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    shell.wait().unwrap();
    let down = !listening(port);
    std::fs::remove_dir_all(&dir).unwrap();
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

/// A supervisor in the shell's group starts the server again, as nodemon does: kit exits 1
/// naming the new pid instead of reporting success.
#[test]
fn stop_port_reports_a_respawned_listener() {
    let serve =
        r#"( while :; do "$KIT" dev serve "$DIR/site" --port "$PORT" >/dev/null 2>&1; done ) &"#;
    // `kill 0` ends the supervisor and the server it started again, with the shell.
    let script = r#"
        "$KIT" dev stop --port "$PORT" 2>&1
        echo "stop exit $?"
        kill 0
    "#;
    let run = in_shell("stop-respawn", serve, script);
    assert!(run.up, "the server never listened");
    assert!(run.out.contains("listens again"), "{}", run.out);
    assert!(run.out.contains("stop exit 1"), "{}", run.out);
}
