//! `kit test --on ALIAS`: uploads HEAD's tree to a temporary folder on another host and runs
//! the stages there over ssh, each in a session of its own that a second ssh can stop.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{Home, Lock, Stage, StageResult, git, outcome};
use crate::output::{missing, usage};
use crate::process::{self, End, Stop};
use crate::shell::quote;
use crate::{ssh, tools};

/// How long the second ssh that stops a stage, and the one that removes the folder, may take.
const HELPER: Duration = Duration::from_secs(30);

/// A host `kit test --on` runs on: its alias and the ssh that reaches it.
pub struct Host {
    alias: String,
    ssh: PathBuf,
}

/// Checks `--on ALIAS` before anything starts: a git checkout, a host ssh takes and ssh on
/// PATH.
pub fn host(alias: &str, git: bool) -> Result<Host> {
    if !git {
        return Err(usage("--on needs a git checkout: it uploads HEAD's tree"));
    }
    if !ssh::host_name(alias) {
        return Err(usage(format!("--on {alias:?}: not a host")));
    }
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    Ok(Host { alias: alias.to_owned(), ssh })
}

/// HEAD's tree unpacked on the host: `dir` holds `tree/` and the stages' pidfiles and HOMEs,
/// and goes when this is dropped.
pub struct Upload<'a> {
    host: &'a Host,
    dir: String,
    /// The project's folder in the tree, where the stages run.
    root: String,
    /// The full SHA uploaded.
    pub head: String,
}

impl Host {
    /// Refuses a picked stage with `{port}`: kit cannot reserve a port on the host.
    pub fn check(&self, stages: &[&Stage]) -> Result<()> {
        match stages.iter().find(|stage| stage.uses_port()) {
            Some(stage) => Err(usage(format!(
                "stage {}: {{port}} cannot be reserved on {}",
                stage.name, self.alias
            ))),
            None => Ok(()),
        }
    }

    /// An ssh to the host that runs `command`, in a group of its own.
    fn ssh(&self, command: &str) -> Command {
        let mut ssh = Command::new(&self.ssh);
        ssh.args(["-o", "BatchMode=yes", "-T", "--", &self.alias, command]);
        process::own_group(&mut ssh);
        ssh
    }

    /// Streams `git archive` of HEAD from `repo` into a new folder on the host, within
    /// `timeout`; `project` is the project's folder below the repository root.
    pub fn upload(&self, repo: &Path, project: &Path, timeout: Duration) -> Result<Upload<'_>> {
        let head = git(repo, &["rev-parse", "HEAD"])?.trim().to_owned();
        let started = Instant::now();
        let deadline = started + timeout;
        let mut archive = Command::new("git");
        archive.args(["archive", "--format=tar", &head]).current_dir(repo);
        archive.stdin(Stdio::null()).stdout(Stdio::piped());
        process::own_group(&mut archive);
        let mut archive = archive.spawn().context("starting git archive")?;
        let tar = archive.stdout.take().context("git archive without output")?;
        // The folder's name comes first, so a tar that fails still leaves a folder kit removes.
        let script = r#"d=$(mktemp -d "${TMPDIR:-/tmp}/kit-test-XXXXXX") && printf '%s\n' "$d" && mkdir "$d/tree" && tar -x -C "$d/tree""#;
        let mut ssh = self.ssh(script);
        ssh.stdin(tar).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut ssh = match ssh.spawn() {
            Ok(ssh) => ssh,
            Err(error) => {
                process::finish(&mut archive, started, started, Stop::Kill)?;
                return Err(error).context("starting ssh");
            }
        };
        let (out, err) = (ssh.stdout.take().map(read_all), ssh.stderr.take().map(read_all));
        let sent = process::finish(&mut ssh, started, deadline, Stop::Kill);
        // Once ssh has ended, git gets a broken pipe if it is still writing.
        let archived = process::finish(&mut archive, started, deadline, Stop::Kill);
        let text = |read: Option<thread::JoinHandle<String>>| {
            read.and_then(|read| read.join().ok()).unwrap_or_default()
        };
        let printed = text(out);
        let dir = printed.lines().next().unwrap_or_default().to_owned();
        let mut upload = Upload { host: self, dir, root: String::new(), head };
        let (end, status, _) = sent?;
        let alias = &self.alias;
        match end {
            End::Exited if status.success() => {}
            End::Exited => bail!("uploading to {alias}: ssh {status}: {}", text(err).trim()),
            End::TimedOut => bail!("uploading to {alias}: not done in {}s", timeout.as_secs()),
            End::Interrupted => bail!("interrupted"),
        }
        let (_, status, _) = archived?;
        if !status.success() {
            bail!("git archive {}: {status}", upload.head);
        }
        if !removable(&upload.dir) {
            bail!("uploading to {alias}: the host printed {printed:?}, not a kit-test folder");
        }
        upload.root = format!("{}/tree", upload.dir);
        if !project.as_os_str().is_empty() {
            upload.root.push('/');
            upload.root.push_str(&project.to_string_lossy());
        }
        Ok(upload)
    }
}

/// A thread that reads `pipe` to the end.
fn read_all(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut text = Vec::new();
        let _ = pipe.read_to_end(&mut text);
        String::from_utf8_lossy(&text).into_owned()
    })
}

/// Whether `dir` may go to `rm -rf` on the host: an absolute path of plain components whose
/// last is a `kit-test-` folder, so never empty, `/`, `~` or a relative path.
fn removable(dir: &str) -> bool {
    let plain = |part: &str| !matches!(part, "" | "." | "..");
    let Some(rest) = dir.strip_prefix('/') else { return false };
    let last = rest.rsplit('/').next().unwrap_or_default();
    !dir.contains(['\n', '\0'])
        && rest.split('/').all(plain)
        && last.strip_prefix("kit-test-").is_some_and(|tail| !tail.is_empty())
}

impl Upload<'_> {
    pub fn alias(&self) -> &str {
        &self.host.alias
    }

    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// Runs `stage` on the host as `super::run_stage` runs it here, with its output in `log`
    /// and the local ssh's pidfile under `key`. It takes no test slots there; `lock_key` names
    /// the host's flock for `lock = "project"`.
    pub fn run_stage(
        &self,
        stage: &Stage,
        log: &Path,
        key: &str,
        lock_key: Option<&str>,
        vars: &[(&str, Option<std::ffi::OsString>)],
        timeout: Duration,
    ) -> Result<StageResult> {
        let file = File::create(log).with_context(|| format!("creating {}", log.display()))?;
        let _ = writeln!(&file, "kit: on {}:{}", self.host.alias, self.root);
        let command = self.command(stage, vars, lock_key, timeout);
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let started = Instant::now();
        let mut ssh = self.host.ssh(&command);
        ssh.stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file.try_clone()?);
        let mut child = ssh.spawn().context("starting ssh")?;
        let pid = child.id() as libc::pid_t;
        let argv: Vec<String> = std::iter::once(ssh.get_program())
            .chain(ssh.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let here = std::env::current_dir().unwrap_or_default();
        if let Err(error) = process::register(key, pid, &argv, &here, log, None) {
            // register killed the group.
            let _ = child.wait();
            return Err(error);
        }
        let deadline = started + timeout;
        let end = process::wait(pid, Some(deadline));
        let seconds = started.elapsed().as_secs_f64();
        // The stage's session on the host outlives the local ssh, so a second ssh ends it first.
        if !matches!(end, Ok(End::Exited)) {
            self.stop(stage, &file);
        }
        let finished = process::finish(&mut child, started, deadline, Stop::Grace);
        if let Err(error) = process::forget(key, pid) {
            let _ = writeln!(io::stderr(), "kit: warning: {error:#}");
        }
        let (end, (_, status, _)) = (end?, finished?);
        outcome(stage, log, &file, end, status, seconds, timeout)
    }

    /// The remote command line of `stage`: in its folder, with `vars`, its `env` and its HOME,
    /// in a new session whose leader writes its pid to `NAME.pid` for `stop`.
    fn command(
        &self,
        stage: &Stage,
        vars: &[(&str, Option<std::ffi::OsString>)],
        lock_key: Option<&str>,
        timeout: Duration,
    ) -> String {
        let assign = |name: &str, value: &str| quote(&format!("{name}={value}"));
        let mut words = vec!["exec".to_owned(), "env".to_owned()];
        // A value kit's caller set does not reach the host, so None needs no removal there.
        for (name, value) in vars {
            if let Some(value) = value {
                words.push(assign(name, &value.to_string_lossy()));
            }
        }
        words.extend(stage.env.iter().map(|(name, value)| assign(name, value)));
        let mut prepare = String::new();
        if let Some(Home::Temp) = stage.home {
            let home = format!("{}/home-{}", self.dir, stage.name);
            prepare = format!("mkdir {} && ", quote(&home));
            words.push(assign("HOME", &home));
            for (name, dir) in [("XDG_CONFIG_HOME", ".config"), ("XDG_DATA_HOME", ".local/share")] {
                if !stage.env.contains_key(name) {
                    words.push(assign(name, &format!("{home}/{dir}")));
                }
            }
            // Caches and state stay the host's: its values, or the real HOME's folders, which
            // the shell expands before env sets HOME.
            for (name, dir) in [("XDG_CACHE_HOME", ".cache"), ("XDG_STATE_HOME", ".local/state")] {
                if !stage.env.contains_key(name) {
                    words.push(format!("\"{name}=${{{name}:-$HOME/{dir}}}\""));
                }
            }
        }
        // The session's leader writes its pid, then becomes the stage's shell, or with
        // `lock = "project"` the flock that starts it; the lock file's name is a hex hash.
        let (run, lock) = match (&stage.lock, lock_key) {
            (Some(Lock::Project), Some(key)) => (
                format!("exec flock -w {} \"$2\" sh -c \"$1\"", timeout.as_secs()),
                format!(" \"${{TMPDIR:-/tmp}}/kit-test-{key}.lock\""),
            ),
            _ => ("exec sh -c \"$1\"".to_owned(), String::new()),
        };
        let leader = quote(&format!("echo $$ >\"$0\"; {run}"));
        let pidfile = quote(&self.pidfile(stage));
        let command = quote(&stage.command);
        words.push(format!("setsid -w sh -c {leader} {pidfile} {command}{lock}"));
        format!("{prepare}cd {} && {}", quote(&self.root), words.join(" "))
    }

    fn pidfile(&self, stage: &Stage) -> String {
        format!("{}/{}.pid", self.dir, stage.name)
    }

    /// Ends the stage's session on the host as `process::stop_group` ends a group here: SIGINT,
    /// SIGTERM 3 s later and SIGKILL 2 s after that, each once the group is still there.
    fn stop(&self, stage: &Stage, log: &File) {
        let _ = writeln!(&*log, "\nkit: stopping the stage on {}", self.host.alias);
        let pidfile = quote(&self.pidfile(stage));
        let script = format!(
            "p=$(cat {pidfile}) || exit 0; k() {{ kill -s $1 -- -$p 2>/dev/null || exit 0; \
             i=0; while [ $i -lt $2 ] && kill -0 -- -$p 2>/dev/null; do sleep 1; i=$((i+1)); \
             done; }}; k INT 3; k TERM 2; kill -s KILL -- -$p 2>/dev/null; exit 0"
        );
        self.helper(&script, Some(log));
    }

    /// Runs `script` on the host within `HELPER`, its output to `log`; a failure is a warning.
    /// It runs to its end after a signal too: it cleans up after one.
    fn helper(&self, script: &str, log: Option<&File>) {
        let mut ssh = self.host.ssh(script);
        let copy = || log.and_then(|log| log.try_clone().ok());
        let (out, err) = (copy().map_or(Stdio::null(), Stdio::from), copy());
        ssh.stdin(Stdio::null()).stdout(out).stderr(err.map_or(Stdio::inherit(), Stdio::from));
        let deadline = Instant::now() + HELPER;
        let result = ssh.spawn().map_err(anyhow::Error::from).and_then(|mut child| {
            let pid = child.id() as libc::pid_t;
            while !process::exited(pid)? && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            // Unreaped, ssh still names its group: what is left of it goes.
            process::signal_group(pid, libc::SIGKILL);
            Ok(child.wait()?)
        });
        let what = match result {
            Ok(status) if status.success() => return,
            Ok(_) if Instant::now() >= deadline => format!("not done in {}s", HELPER.as_secs()),
            Ok(status) => format!("ssh {status}"),
            Err(error) => format!("{error:#}"),
        };
        let alias = &self.host.alias;
        let _ = writeln!(io::stderr(), "kit: warning: {alias}: {script:.40}…: {what}");
    }
}

impl Drop for Upload<'_> {
    /// Removes the folder on the host, only a path `removable` takes.
    fn drop(&mut self) {
        if removable(&self.dir) {
            self.helper(&format!("rm -rf -- {}", quote(&self.dir)), None);
        } else if !self.dir.is_empty() {
            let (alias, dir) = (&self.host.alias, &self.dir);
            let _ = writeln!(
                io::stderr(),
                "kit: warning: {alias}: left {dir:?}, not a kit-test folder"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::removable;

    #[test]
    fn only_an_absolute_kit_test_folder_is_removed() {
        for dir in ["", "/", "~", "~/kit-test-a", "tmp/kit-test-a", "/tmp/other", "/tmp/kit-test-"]
        {
            assert!(!removable(dir), "{dir:?}");
        }
        for dir in ["/tmp/kit-test-a/..", "/tmp/kit-test-a/../..", "/tmp/../kit-test-a/x"] {
            assert!(!removable(dir), "{dir:?}");
        }
        assert!(!removable("/tmp/kit-test-a\n/"));
        assert!(!removable("//kit-test-a"));
        assert!(removable("/tmp/kit-test-Ab12Cd"));
        assert!(removable("/var/tmp/user 1/kit-test-x"));
    }
}
