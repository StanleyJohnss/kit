//! `kit task land NAME` from a folder inside the task's own worktree, where the harness refuses
//! `cd`: kit works from the main checkout and removes the worktree around the current directory.

use std::path::Path;
use std::process::{Command, Output};

/// `program` in `dir`, shielded from the user's and the system's git config and from GIT_*
/// variables a caller set.
fn command(program: &str, dir: &Path, state: &Path) -> Command {
    let mut command = Command::new(program);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("XDG_STATE_HOME", state)
        .current_dir(dir);
    command
}

fn git(dir: &Path, state: &Path, args: &[&str]) {
    let identity = ["-c", "user.name=kit", "-c", "user.email=kit@localhost"];
    let mut git = command("git", dir, state);
    let output = git.args(identity).args(["-c", "commit.gpgsign=false"]).args(args).output();
    let output = output.unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn land_from_inside_the_tasks_worktree() {
    let dir = std::env::temp_dir().join(format!("kit-land-inside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (root, state) = (dir.join("repo"), dir.join("state"));
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join(".gitignore"), ".claude/\nruntime/\n").unwrap();
    std::fs::write(root.join("sub/file"), "x\n").unwrap();
    git(&root, &state, &["init", "-q", "-b", "main"]);
    git(&root, &state, &["add", "."]);
    git(&root, &state, &["commit", "-q", "-m", "init"]);
    git(&root, &state, &["worktree", "add", "-q", "-b", "t1", ".claude/worktrees/t1"]);
    let worktree = root.join(".claude/worktrees/t1");
    git(&worktree, &state, &["commit", "-q", "--allow-empty", "-m", "work"]);
    git(&root, &state, &["merge", "-q", "--no-ff", "-m", "merge", "t1"]);
    let kit = command(env!("CARGO_BIN_EXE_kit"), &worktree.join("sub"), &state)
        .args(["task", "land", "t1"])
        .output();
    let Output { status, stdout, stderr } = kit.unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    let gone = !worktree.exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success(), "{stdout}{stderr}");
    assert!(gone && stdout.contains("deleted branch t1"), "{stdout}");
    let last = stdout.lines().last().unwrap_or_default();
    assert!(last.starts_with("removed the current directory") && last.contains("main checkout"));
}
