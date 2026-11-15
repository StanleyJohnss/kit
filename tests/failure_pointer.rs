//! A call clap refuses goes into kit's journal masked, and the ID its pointer prints is one
//! `kit issue file --last` lists, also after another failure.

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
        Project(dir)
    }

    fn kit(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kit"))
            .args(args)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env_remove("CLAUDE_JOB_DIR")
            .current_dir(&self.0)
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
    assert!(last.contains("kit issue file --repo toolkit --last "), "{stderr}");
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
    assert!(!journal.contains("--repo toolkit"), "{journal}");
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
