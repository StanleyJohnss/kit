//! A call clap refuses goes into kit's journal masked, and the ID its pointer prints is one
//! `kit issue file --last` lists, also after another failure and from another directory; a
//! failure that is not kit's own prints no pointer. The stub left of `kit hook` (#384) never
//! blocks a Bash call of a session started while it was the PreToolUse hook.

use std::path::PathBuf;
use std::process::{Command, Output};

/// A project outside git, a folder with a kit.toml, with a journal of its own; removed when
/// the test ends.
struct Project(PathBuf);

impl Project {
    fn new(name: &str) -> Project {
        let dir = std::env::temp_dir().join(format!("kit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("kit.toml"), "").unwrap();
        // The machine settings name a repository for kit's own bugs, which the pointer needs.
        std::fs::create_dir_all(dir.join("config/kit")).unwrap();
        let settings = "[reports]\nrepo = \"owner/toolkit\"\n";
        std::fs::write(dir.join("config/kit/config.toml"), settings).unwrap();
        Project(dir)
    }

    fn kit(&self, args: &[&str]) -> Output {
        self.kit_in(&self.0, args)
    }

    /// `kit ARGS` with this project's journal, run in `dir`.
    fn kit_in(&self, dir: &std::path::Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kit"))
            .args(args)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env_remove("CLAUDE_JOB_DIR")
            .current_dir(dir)
            .output()
            .unwrap()
    }

    fn journal(&self) -> String {
        std::fs::read_to_string(self.0.join("state/kit/journal.jsonl")).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The ID in the pointer on the last line of `output`'s stderr.
fn pointed(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().last().unwrap_or_default();
    assert!(last.contains(" issue file --repo owner/toolkit --last "), "{stderr}");
    let id = last.split("--last ").nth(1).unwrap().split(' ').next().unwrap();
    assert!(id.len() == 8 && id.chars().all(|c| c.is_ascii_hexdigit()), "{last}");
    id.to_owned()
}

#[test]
fn a_refused_call_is_journaled_masked() {
    let project = Project::new("refused-masked");
    let unknown =
        project.kit(&["shot", "--no-such-flag", "--token", "s3cret", "https://u:pw@h.example/"]);
    assert_eq!(unknown.status.code(), Some(2));
    let guessed = project.kit(&["https://u:pw@h.example/"]);
    assert_eq!(guessed.status.code(), Some(2));
    let journal = project.journal();
    assert_eq!(journal.lines().count(), 2, "{journal}");
    assert!(!journal.contains("s3cret") && !journal.contains("pw@"), "{journal}");
    assert!(journal.contains(r#""--token","***","https://***@h.example/""#), "{journal}");
    assert!(journal.contains("unrecognized subcommand 'https://***@h.example/'"), "{journal}");
    // The pointer stays out of the entry.
    assert!(!journal.contains("--repo owner/toolkit"), "{journal}");
}

#[test]
fn the_pointer_names_an_id_last_accepts() {
    let project = Project::new("pointer-id");
    let first = pointed(&project.kit(&["nosuchcommand"]));
    let second = pointed(&project.kit(&["shot", "--no-such-flag"]));
    let listed = project.kit(&["issue", "file", "--last"]);
    assert_eq!(listed.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&listed.stdout);
    for id in [first, second] {
        assert!(stdout.lines().any(|line| line == format!("--last {id}")), "{id}\n{stdout}");
    }
}

#[test]
fn a_failure_not_kits_own_prints_no_pointer() {
    let project = Project::new("not-own");
    let failed = project.kit(&["json", "/dev/null"]);
    assert_eq!(failed.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!stderr.contains("kit issue file"), "{stderr}");
}

#[test]
fn a_call_in_another_project_points_with_its_project() {
    let project = Project::new("pointer-project");
    let other = Project::new("pointer-other");
    let root = project.0.to_str().unwrap();
    let refused = project.kit_in(&other.0, &["--project", root, "shot", "--no-such-flag"]);
    let id = pointed(&refused);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    let printed = format!("kit --project {root} issue file --repo owner/toolkit --last {id} ");
    assert!(stderr.lines().last().unwrap().contains(&printed), "{stderr}");
    let listed = project.kit_in(&other.0, &["--project", root, "issue", "file", "--last"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.lines().any(|line| line == format!("--last {id}")), "{id}\n{stdout}");
}

/// Claude Code blocks a Bash call when its PreToolUse hook exits 2, so the `kit hook` that
/// sessions started before its removal still call must exit 0, silent, and write nothing; and
/// a kit.toml that kept its `[hook]` table must still load. Delete with the stub (#384).
#[test]
fn the_old_hook_lets_every_call_run_and_its_table_still_loads() {
    use std::io::Write;
    let project = Project::new("old-hook");
    std::fs::write(project.0.join("kit.toml"), "[hook]\nsleep = \"deny\"\n").unwrap();
    let input =
        r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"sleep 5"}}"#;
    let dir = project.0.to_str().unwrap();
    for args in [
        &["hook"][..],
        &["hook", "--check", "sleep 5"],
        &["--json", "hook"],
        &["--project", dir, "hook"],
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kit"))
            .args(args)
            .env("XDG_STATE_HOME", project.0.join("state"))
            .current_dir(&project.0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert!(output.stdout.is_empty() && output.stderr.is_empty(), "{output:?}");
    }
    assert!(!project.0.join("state").exists());
    let slots = project.kit(&["slots"]);
    assert_eq!(slots.status.code(), Some(0), "{slots:?}");
}
