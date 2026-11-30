//! Integration tests for `kit test`: `--force` bypassing another worktree's in-flight run,
//! `reuse = "worktree"` isolation across worktrees, and read-only `kit test --list`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> TempDir {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("kit-test-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn kit_cmd(dir: &Path, state: &Path, out: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kit"));
    cmd.current_dir(dir)
        .args(args)
        .env("XDG_STATE_HOME", state)
        .env_remove("CLAUDE_JOB_DIR")
        .env("KIT_TEST_SLOTS", "4");
    if !args.contains(&"--list") {
        cmd.arg("--out").arg(out);
    }
    cmd
}

fn run_kit(dir: &Path, state: &Path, out: &Path, args: &[&str]) -> Output {
    kit_cmd(dir, state, out, args).output().unwrap()
}

fn wait_for_file(path: &Path, timeout: Duration) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < timeout, "timed out waiting for {}", path.display());
        thread::sleep(Duration::from_millis(25));
    }
}

fn setup_two_worktrees(root: &Path, kit_toml: &str) -> (PathBuf, PathBuf) {
    let w1 = root.join("w1");
    let w2 = root.join("w2");
    fs::create_dir_all(&w1).unwrap();
    git(&w1, &["init", "-q", "-b", "main"]);
    fs::write(w1.join(".gitignore"), "*.marker\n*.gate\n").unwrap();
    fs::write(w1.join("kit.toml"), kit_toml).unwrap();
    fs::write(w1.join("app.txt"), "v1\n").unwrap();
    git(&w1, &["add", ".gitignore", "kit.toml", "app.txt"]);
    git(&w1, &["commit", "-q", "-m", "initial"]);
    git(&w1, &["worktree", "add", "-q", "-b", "wt2", w2.to_str().unwrap()]);
    (w1, w2)
}

#[test]
fn force_runs_immediately_while_another_worktree_holds_in_flight_turn() {
    let temp = TempDir::new("force-turn");
    let state = temp.0.join("state");
    let out1 = temp.0.join("out1");
    let out2 = temp.0.join("out2");
    let gate = temp.0.join("release.gate");
    let kit_toml = format!(
        r#"
[test.shared]
command = "echo ran >> run.marker; if [ -f hold.gate ]; then while [ ! -f '{gate}' ]; do sleep 0.05; done; fi"
paths = ["app.txt"]
"#,
        gate = gate.display()
    );
    let (w1, w2) = setup_two_worktrees(&temp.0, &kit_toml);
    // Only w1 blocks on the gate, so w1 holds the shared in-flight turn lock while w2 runs.
    fs::write(w1.join("hold.gate"), "1").unwrap();

    let child = kit_cmd(&w1, &state, &out1, &["test", "--stage", "shared"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&w1.join("run.marker"), Duration::from_secs(10));

    // With `--force`, w2 must NOT wait on w1's in-flight run or reuse its result.
    let res = run_kit(&w2, &state, &out2, &["test", "--stage", "shared", "--force"]);
    fs::write(&gate, "go").unwrap();
    let w1_out = child.wait_with_output().unwrap();
    assert!(w1_out.status.success(), "w1 failed: {}", String::from_utf8_lossy(&w1_out.stderr));

    let stdout = String::from_utf8_lossy(&res.stdout);
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(res.status.success(), "w2 failed: {stdout}\n{stderr}");
    assert!(!stderr.contains("waiting for its result"), "w2 waited on w1: {stderr}");
    assert!(!stdout.contains("reused"), "w2 reused w1: {stdout}");
    assert!(w2.join("run.marker").exists(), "w2 did not actually run the stage");
}

#[test]
fn reuse_worktree_isolates_passes_and_in_flight_waits_across_worktrees() {
    let temp = TempDir::new("reuse-wt");
    let state = temp.0.join("state");
    let out1 = temp.0.join("out1");
    let out2 = temp.0.join("out2");
    let gate = temp.0.join("release.gate");
    let kit_toml = format!(
        r#"
[test.install]
command = "echo installed >> install.marker; if [ -f hold.gate ]; then while [ ! -f '{gate}' ]; do sleep 0.05; done; fi"
paths = ["app.txt"]
reuse = "worktree"
"#,
        gate = gate.display()
    );
    let (w1, w2) = setup_two_worktrees(&temp.0, &kit_toml);

    // 1. In-flight isolation: w1 runs install and blocks; w2 runs install WITHOUT --force and
    //    must execute immediately in w2 rather than waiting for w1.
    fs::write(w1.join("hold.gate"), "1").unwrap();
    let child = kit_cmd(&w1, &state, &out1, &["test", "--stage", "install"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&w1.join("install.marker"), Duration::from_secs(10));

    let w2_first = run_kit(&w2, &state, &out2, &["test", "--stage", "install"]);
    fs::write(&gate, "go").unwrap();
    let w1_out = child.wait_with_output().unwrap();
    assert!(w1_out.status.success(), "w1 failed: {}", String::from_utf8_lossy(&w1_out.stderr));

    let w2_stdout = String::from_utf8_lossy(&w2_first.stdout);
    let w2_stderr = String::from_utf8_lossy(&w2_first.stderr);
    assert!(w2_first.status.success(), "w2 first failed: {w2_stdout}\n{w2_stderr}");
    assert!(!w2_stderr.contains("waiting for its result"), "w2 waited on w1: {w2_stderr}");
    assert!(!w2_stdout.contains("reused"), "w2 reused w1: {w2_stdout}");
    assert_eq!(fs::read_to_string(w2.join("install.marker")).unwrap().lines().count(), 1);

    // 2. Re-running in w2 reuses w2's own pass.
    let w2_second = run_kit(&w2, &state, &out2, &["test", "--stage", "install"]);
    let w2_second_out = String::from_utf8_lossy(&w2_second.stdout);
    assert!(w2_second.status.success(), "w2 second failed: {w2_second_out}");
    assert!(w2_second_out.contains("1 reused"), "w2 should reuse its own pass: {w2_second_out}");
    assert_eq!(fs::read_to_string(w2.join("install.marker")).unwrap().lines().count(), 1);

    // 3. A third fresh worktree on the same commit must NOT reuse w1's or w2's pass.
    let w3 = temp.0.join("w3");
    let out3 = temp.0.join("out3");
    git(&w1, &["worktree", "add", "-q", "-b", "wt3", w3.to_str().unwrap()]);
    let w3_run = run_kit(&w3, &state, &out3, &["test", "--stage", "install"]);
    let w3_stdout = String::from_utf8_lossy(&w3_run.stdout);
    assert!(w3_run.status.success(), "w3 failed: {w3_stdout}");
    assert!(!w3_stdout.contains("reused"), "w3 reused another worktree: {w3_stdout}");
    assert_eq!(fs::read_to_string(w3.join("install.marker")).unwrap().lines().count(), 1);
}

#[test]
fn list_is_read_only_and_supports_text_json_and_profile() {
    let temp = TempDir::new("list");
    let state = temp.0.join("state");
    let out = temp.0.join("out");
    let project = temp.0.join("acme");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("kit.toml"),
        r#"
[test.install]
command = "pnpm install"
paths = ["package.json"]
reuse = "worktree"

[test.unit]
command = "pytest"
paths = ["src/**"]
needs = ["install"]
profiles = ["quick"]
targets = "pytest {targets}"

[test.nightly]
command = "pytest --slow"
manual = true
profiles = ["full"]
"#,
    )
    .unwrap();

    // Works even outside git and creates nothing in state or out directories.
    let text = run_kit(&project, &state, &out, &["test", "--list"]);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(text.status.success(), "list failed: {}", String::from_utf8_lossy(&text.stderr));
    assert!(stdout.contains("install: pnpm install; paths: package.json; reuse: worktree"));
    assert!(stdout.contains(
        "unit: pytest; profiles: quick; needs: install; paths: src/**; targets: pytest {targets}"
    ));
    assert!(stdout.contains("nightly: pytest --slow; manual; profiles: full"));
    assert!(!state.exists(), "--list must not write to state dir");
    assert!(!out.exists(), "--list must not create out dir");

    // Supports --json and --profile filtering.
    let json = run_kit(&project, &state, &out, &["--json", "test", "--list", "--profile", "full"]);
    assert!(json.status.success(), "list --json failed: {}", String::from_utf8_lossy(&json.stderr));
    let parsed: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    let stages = parsed["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 1);
    assert_eq!(stages[0]["name"], "nightly");
    assert_eq!(stages[0]["manual"], true);

    // Unknown profile exits 2.
    let bad = run_kit(&project, &state, &out, &["test", "--list", "--profile", "missing"]);
    assert_eq!(bad.status.code(), Some(2));
}
