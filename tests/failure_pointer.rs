//! A call clap refuses goes into kit's journal masked, and the ID its pointer prints is one
//! `kit issue file --last` lists, also after another failure and from another directory; a
//! failure that is not kit's own prints no pointer. `kit hook` hands an agent the same command
//! once per event, with an ID `--last` lists and an entry that keeps only the skeleton of the
//! command.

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
        self.kit_in(&self.0, args)
    }

    /// `kit ARGS` with this project's journal, run in `dir`.
    fn kit_in(&self, dir: &std::path::Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kit"))
            .args(args)
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env_remove("CLAUDE_JOB_DIR")
            .current_dir(dir)
            .output()
            .unwrap()
    }

    fn journal(&self) -> String {
        std::fs::read_to_string(self.0.join("state/kit/journal.jsonl")).unwrap()
    }

    /// `kit hook`'s answer to a Bash `command` of session s1 run in this project, as text.
    fn hook(&self, command: &str) -> String {
        self.hook_in("s1", command)
    }

    /// `kit hook`'s answer to a Bash `command` of `session` run in this project, as text.
    fn hook_in(&self, session: &str, command: &str) -> String {
        use std::io::Write;
        let input = serde_json::json!({
            "hook_event_name": "PreToolUse", "tool_name": "Bash", "session_id": session,
            "cwd": self.0, "tool_input": { "command": command }
        });
        let mut child = Command::new(env!("CARGO_BIN_EXE_kit"))
            .arg("hook")
            .env("XDG_STATE_HOME", self.0.join("state"))
            .current_dir(&self.0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        String::from_utf8(output.stdout).unwrap()
    }
}

/// The ID in a line of the hook that hands over `kit issue file --last ID`.
fn handed(answer: &str) -> String {
    let id = answer.split("--last ").nth(1).expect(answer).split(' ').next().unwrap();
    assert!(id.len() == 8 && id.chars().all(|c| c.is_ascii_hexdigit()), "{answer}");
    id.to_owned()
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
    assert!(last.contains(" issue file --repo toolkit --last "), "{stderr}");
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
    let printed = format!("kit --project {root} issue file --repo toolkit --last {id} ");
    assert!(stderr.lines().last().unwrap().contains(&printed), "{stderr}");
    let listed = project.kit_in(&other.0, &["--project", root, "issue", "file", "--last"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.lines().any(|line| line == format!("--last {id}")), "{id}\n{stdout}");
}

#[test]
fn a_command_that_ran_after_a_denial_is_handed_its_filing_once() {
    let project = Project::new("hook-ran");
    assert!(project.hook("sleep 30").contains(r#""permissionDecision":"deny""#));
    let ran = project.hook("sleep 30");
    assert!(ran.contains("kit hook [sleep ran]: this command ran as it is."), "{ran}");
    assert!(!ran.contains("permissionDecision"), "{ran}");
    assert_eq!(project.hook("sleep 30"), "");
    // The ID is one `kit issue file --last` lists.
    let listed = project.kit(&["issue", "file", "--last"]);
    let stdout = String::from_utf8_lossy(&listed.stdout);
    let id = handed(&ran);
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(stdout.lines().any(|line| line == format!("--last {id}")), "{id}\n{stdout}{stderr}");
}

#[test]
fn an_ignored_hint_is_handed_its_filing_once() {
    let project = Project::new("hook-again");
    let hint = project.hook("sed -n 1,5p README.md");
    assert!(hint.contains("kit hook [docs-range]: `kit docs show README.md:1-5`"), "{hint}");
    let again = project.hook("sed -n 6,9p README.md");
    let expected = "kit hook [docs-range again]: `kit docs show README.md:6-9` prints that range, or a section by heading. If it does not fit here, file why: kit issue file --repo toolkit --last ";
    assert!(again.contains(expected), "{again}");
    handed(&again);
    assert_eq!(project.hook("sed -n 1,2p README.md"), "");
}

#[test]
fn a_hook_event_is_journaled_masked() {
    let project = Project::new("hook-masked");
    let line = "curl -s --token FAKEMARK90 https://u:FAKEMARK91@h.example/x; sleep 30; python3 - <<'EOF'\npassword=FAKEMARK92\nEOF";
    project.hook(line);
    let ran = project.hook(line);
    handed(&ran);
    let journal = std::fs::read_to_string(project.0.join("state/kit/hook-journal.jsonl")).unwrap();
    assert!(!journal.contains("FAKEM") && !ran.contains("FAKEM"), "{journal}\n{ran}");
    let skeleton = "curl -s --token …; sleep …; python3 - << … … (+2 lines)";
    assert!(journal.contains(&serde_json::to_string(skeleton).unwrap()), "{journal}");
    // One command per shape of a leak, each in a session of its own: denied, then run. `@@`
    // is the case's number.
    let leaks = [
        "python3 - <<'PY'\nimport re\npassword = \"FAKEMARK@@\"\nPY",
        "python3 - <<'PY'\nTOKEN='FAKEMARK@@'\nPY",
        r#"curl -d '{"token": "FAKEMARK@@"}' https://h.example/"#,
        r#"python3 -c "import requests; requests.get(u, headers={'Authorization': 'Bearer FAKEMARK@@'})""#,
        "tool --token='FAKEMARK@@'",
        r#"export GITEA_TOKEN="FAKEMARK@@""#,
        r#"curl -d '{"password": "FAKEMARK@@"}' https://h.example/"#,
        "curl -u user:FAKEMARK@@ https://h.example/",
        "mysql -pFAKEMARK@@ -e 'select 1'",
        "cat > id <<'EOF'\n-----BEGIN OPENSSH PRIVATE KEY-----\nFAKEMARK@@\n-----END OPENSSH PRIVATE KEY-----\nEOF",
        "echo aws_secret_access_key = FAKEMARK@@ >> creds; aws configure set aws_secret_access_key FAKEMARK@@",
        "cat > c.yml <<'EOF'\ntoken: FAKEMARK@@\nEOF",
        "sshpass -p FAKEMARK@@ ssh host true",
        "echo FAKEMARK@@ | docker login --password-stdin -u u registry.example",
        "curl https://h.example/?q=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.FAKEMARK@@",
        "echo ghp_FAKEMARK@@AbCdEfGh > token-file",
        "PASS=FAKEMARK@@ ./run",
        "tool --pass FAKEMARK@@",
        "tool --pw FAKEMARK@@",
        "tool --private-key FAKEMARK@@",
        "tool --credentials FAKEMARK@@",
        "curl -HAuthorization:FAKEMARK@@ https://h.example/",
        "token: FAKEMARK@@",
        "curl -s -H 'Authorization: Bearer FAKEMARK@@' https://h.example/ | grep -q ok",
        r#"echo "$(vault read -field=t "secret/FAKEMARK@@")""#,
        r#"echo "`printf "FAKEMARK@@"`""#,
        r#"echo "${X:-"FAKEMARK@@"}""#,
        "FOO_TOKEN='y'FAKEMARK@@ ./run",
        r#"curl --token=""FAKEMARK@@ https://h.example/"#,
        "ansible-playbook --vault-password-file <(echo FAKEMARK@@) site.yml",
        "vault login FAKEMARK@@",
        "docker login -p FAKEMARK@@",
        "curl https://h/x?key=FAKEMARK@@",
        "redis-cli -a FAKEMARK@@",
        "tool --key FAKEMK@@",
        "export FAKEKEYNAME=FAKEMARK@@",
        "echo FAKEMARK@@ | gh auth login --with-token",
        "kubectl create secret generic s --from-literal=k=FAKEMARK@@",
        "mysql -pFAKEMARK@@",
        "./FAKEMARK@@-tool run",
        // A variable's name is kept, its value is not.
        "FAKENAME=FAKEMARK@@ make",
        "git show 'HEAD:docs/FAKEMARK@@ notes.rs' | sed -n 1,5p",
        "until grep -q FAKEMARK@@ log; do sleep 5; done",
        "tea comment 5 FAKEMARK@@",
        "pkill -f FAKEMARK@@",
        "sed -n 1,5p FAKEMARK@@.md",
        "kit run -- FAKEMARK@@ | tail -1",
        "cargo FAKEMARK@@ | tail -1",
    ];
    for (at, leak) in leaks.iter().enumerate() {
        let session = format!("leak{at}");
        let leak = leak.replace("@@", &format!("{:02}", at + 1));
        let command = format!("sleep 30; {leak}");
        assert!(project.hook_in(&session, &command).contains("permissionDecision"), "{leak}");
        let ran = project.hook_in(&session, &command);
        handed(&ran);
        let listed = project.kit(&["issue", "file", "--last"]);
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned()
            + &String::from_utf8_lossy(&listed.stderr);
        assert!(listed.contains("sleep …; "), "{listed}");
        let marker = format!("{:02}", at + 1);
        let marker = [format!("FAKEMARK{marker}"), format!("FAKEMK{marker}")];
        let leaked = |text: &str| marker.iter().any(|marker| text.contains(marker.as_str()));
        assert!(!leaked(&ran) && !leaked(&listed), "{leak}\n{ran}\n{listed}");
    }
    let journal = std::fs::read_to_string(project.0.join("state/kit/hook-journal.jsonl")).unwrap();
    assert!(!journal.contains("FAKEM"), "{journal}");
    assert!(journal.contains(r#""skeleton":"sleep …; FAKENAME=… make""#), "{journal}");
    assert_eq!(journal.lines().count(), leaks.len() + 1, "{journal}");
}
