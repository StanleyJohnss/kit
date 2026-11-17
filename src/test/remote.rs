//! `kit test --on ALIAS`: uploads HEAD as a shallow git repository to a temporary folder on
//! another host and runs the stages there over ssh, each in a session of its own that a second
//! ssh can stop.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use super::{Home, Lock, Stage, StageResult, git, outcome, xdg};
use crate::output::{missing, usage};
use crate::process::{self, End, Stop};
use crate::shell::quote;
use crate::{ssh, tools};

/// How long the second ssh that stops a stage, and the one that removes the folder, may take.
const HELPER: Duration = Duration::from_secs(45);

/// How long `stop` waits on the host for a stage's pidfile: the stage's ssh may connect
/// later than the stopping one, through a slow proxy.
const PIDFILE_WAIT: Duration = Duration::from_secs(15);

/// How long a stage's ssh gets to exit by itself once the stage on the host has been stopped.
const GRACE: Duration = Duration::from_secs(5);

/// A host `kit test --on` runs on: its alias and the ssh that reaches it.
pub struct Host {
    alias: String,
    ssh: PathBuf,
}

/// An upload whose ssh failed before the host's script started (`ssh::refused`).
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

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

/// The commit `--on` uploads: HEAD's full SHA and its branch, read together before anything
/// else of the run, so the stage selection, `KIT_TEST_BASE`, the copy and the record all name it.
pub struct Head {
    pub sha: String,
    /// `refs/heads/NAME`; None when HEAD is detached.
    pub branch: Option<String>,
}

/// Reads HEAD for `--on`: a HEAD with no commit yet has nothing to upload and exits 2; any
/// other failure keeps git's message.
pub fn head(root: &Path) -> Result<Head> {
    let args = ["rev-parse", "HEAD", "--symbolic-full-name", "HEAD"];
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        // Unborn: HEAD names a branch, and nothing resolves it.
        let unborn = git(root, &["symbolic-ref", "-q", "HEAD"]).is_ok()
            && git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err();
        if unborn {
            return Err(usage("--on uploads HEAD's commit, and HEAD has none yet"));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("git {}: {}", args.join(" "), stderr.trim());
    }
    let read = String::from_utf8_lossy(&output.stdout);
    let mut lines = read.lines().map(str::trim);
    let sha = lines.next().unwrap_or_default().to_owned();
    let branch = lines.next().filter(|name| name.starts_with("refs/")).map(str::to_owned);
    Ok(Head { sha, branch })
}

/// HEAD checked out on the host: `dir` holds `tree/` and the stages' pidfiles and HOMEs,
/// and goes when this is dropped, unless a stage there may still run.
pub struct Upload<'a> {
    host: &'a Host,
    dir: String,
    /// The project's folder in the tree, where the stages run.
    root: String,
    /// The full SHA uploaded.
    pub head: String,
    /// A stage kit could not stop may still run in `dir`.
    running: AtomicBool,
}

/// The base the run compares with: its name as given and its merge base with HEAD.
#[derive(Clone)]
pub struct Base {
    pub name: String,
    pub merge_base: String,
}

/// The host's copy of the repository: the commits to pack, each with its whole tree, the
/// options of its `git init` and the shell commands that set up its refs, origin and shallow
/// commits.
struct Copy {
    commits: String,
    init: String,
    setup: String,
}

impl Copy {
    /// HEAD and, for each of `bases`, its best merge bases with HEAD and every commit since that
    /// descends from them on both sides, each with its whole tree, cut below the merge bases by
    /// `.git/shallow`; so `git diff BASE...HEAD` and `git log` work there, and the pack holds
    /// about one tree and the changes since. A history merged in that does not descend from the
    /// merge base, an unrelated one or a branch forked before it, ships only the commits where
    /// it joins, each cut at itself, so a merge base at a root commit ships no other root's
    /// history.
    fn of(repo: &Path, head: &Head, bases: &[Base]) -> Result<Copy> {
        let mut setup = String::new();
        // HEAD, the merge bases and, added below, the joins: listed by one rev-list --no-walk.
        let mut ends = vec![head.sha.clone()];
        // The commits since the merge bases, whose parents outside the list are joins.
        let mut since = String::new();
        let origin_head = git(repo, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]);
        let origin_head = origin_head.unwrap_or_default();
        for base in bases {
            let tip = format!("{}^{{commit}}", base.name);
            let tip = git(repo, &["rev-parse", "--verify", "--quiet", &tip])?.trim().to_owned();
            // Every best merge base, so a criss-cross history ships the whole ancestry path;
            // `base.merge_base` is one of them.
            let merge_bases = git(repo, &["merge-base", "--all", &head.sha, &tip])?;
            let bottoms: Vec<String> =
                merge_bases.split_whitespace().map(|commit| format!("^{commit}")).collect();
            let mut args = vec!["rev-list", "--parents", "--ancestry-path", &head.sha, &tip];
            args.extend(bottoms.iter().map(String::as_str));
            since.push_str(&git(repo, &args)?);
            ends.extend(merge_bases.split_whitespace().map(str::to_owned));
            let full = git(repo, &["rev-parse", "--symbolic-full-name", &base.name])?;
            let full = full.trim();
            if full.starts_with("refs/") && !full.contains('\n') {
                let _ = write!(setup, "git update-ref {} {tip} && ", quote(full));
                if origin_head.trim() == full {
                    let full = quote(full);
                    let _ = write!(setup, "git symbolic-ref refs/remotes/origin/HEAD {full} && ");
                }
            }
        }
        // A parent of a commit since a merge base that the list lacks is where another history
        // joins: it ships, so every commit since keeps its parents, and is cut at itself below.
        let joins: Vec<String> = {
            let firsts = since.lines().filter_map(|line| line.split_whitespace().next());
            let known: HashSet<&str> = ends.iter().map(String::as_str).chain(firsts).collect();
            let parents = since.lines().flat_map(|line| line.split_whitespace().skip(1));
            parents.filter(|parent| !known.contains(parent)).map(str::to_owned).collect()
        };
        ends.extend(joins);
        ends.sort_unstable();
        ends.dedup();
        let mut args = vec!["rev-list", "--parents", "--no-walk"];
        args.extend(ends.iter().map(String::as_str));
        let mut listed = git(repo, &args)?;
        listed.push_str(&since);
        let commits: Vec<Vec<&str>> =
            listed.lines().map(|line| line.split_whitespace().collect()).collect();
        let shipped: HashSet<&str> =
            commits.iter().filter_map(|line| line.first().copied()).collect();
        let mut shallow: Vec<&str> = commits
            .iter()
            .filter(|line| line.iter().skip(1).any(|parent| !shipped.contains(parent)))
            .map(|line| line[0])
            .collect();
        // A shallow clone here lists its own cut commits without parents.
        let paths = git(repo, &["rev-parse", "--show-object-format", "--git-path", "shallow"])?;
        let (format, path) = paths.trim().split_once('\n').unwrap_or_default();
        let cut = std::fs::read_to_string(repo.join(path)).unwrap_or_default();
        shallow.extend(cut.lines().filter(|commit| shipped.contains(commit)));
        shallow.sort_unstable();
        shallow.dedup();
        if !shallow.is_empty() {
            let _ = write!(setup, "printf '%s\\n' {} >.git/shallow && ", shallow.join(" "));
        }
        if let Ok(url) = git(repo, &["remote", "get-url", "origin"])
            && shareable(url.trim())
        {
            let _ = write!(
                setup,
                "git config remote.origin.url {} && git config remote.origin.fetch \
                 '+refs/heads/*:refs/remotes/origin/*' && ",
                quote(url.trim())
            );
        }
        let sha = &head.sha;
        match &head.branch {
            Some(branch) => {
                let branch = quote(branch);
                let _ = write!(setup, "git symbolic-ref HEAD {branch} && ");
                let _ = write!(setup, "git update-ref {branch} {sha} && ");
            }
            None => {
                let _ = write!(setup, "git update-ref --no-deref HEAD {sha} && ");
            }
        }
        // Also sha1, as the host's git may default to sha256.
        let init = format!("--object-format={} ", quote(format));
        let commits = shipped.into_iter().map(|commit| format!("{commit}\n")).collect();
        Ok(Copy { commits, init, setup })
    }
}

/// Whether origin's URL may go to the host: a login in a URL other than ssh may be a token,
/// and one with a password stays here too.
fn shareable(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else { return true };
    let ssh = ["ssh", "git+ssh", "ssh+git"].iter().any(|ssh| scheme.eq_ignore_ascii_case(ssh));
    // The last `@`, as a raw password may hold a `/`.
    match rest.rsplit_once('@') {
        Some((login, _)) => ssh && !login.contains(':'),
        None => true,
    }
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

    /// Streams a pack of the commit `head`, which kit read as HEAD, and the commits since its
    /// merge bases with `bases` into a new git repository on the host and checks `head` out
    /// there, on its branch, within `timeout`; `project` is the project's folder below the
    /// repository root. A connection that failed before the host's script started is tried once
    /// more after a short pause, when `timeout` leaves room.
    pub fn upload(
        &self,
        repo: &Path,
        project: &Path,
        head: &Head,
        bases: &[Base],
        timeout: Duration,
    ) -> Result<Upload<'_>> {
        let deadline = Instant::now() + timeout;
        match self.upload_once(repo, project, head, bases, timeout) {
            Err(error) if error.is::<Refused>() && ssh::pause_for_retry(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                self.upload_once(repo, project, head, bases, left).map_err(|error| {
                    match error.is::<Refused>() {
                        true => {
                            anyhow::anyhow!("uploading to {}: {}", self.alias, ssh::REFUSED_TWICE)
                        }
                        false => error,
                    }
                })
            }
            result => result,
        }
    }

    /// One try of `upload`.
    fn upload_once(
        &self,
        repo: &Path,
        project: &Path,
        head: &Head,
        bases: &[Base],
        timeout: Duration,
    ) -> Result<Upload<'_>> {
        let started = Instant::now();
        let deadline = started + timeout;
        let copy = Copy::of(repo, head, bases)?;
        let head = head.sha.clone();
        // rev-list reads the whole list before it writes, so the list goes in before the pack.
        let mut list = Command::new("git");
        list.args(["rev-list", "--objects", "--no-walk", "--stdin"]).current_dir(repo);
        list.stdin(Stdio::piped()).stdout(Stdio::piped());
        process::own_group(&mut list);
        let mut list = list.spawn().context("starting git rev-list")?;
        let fed = list.stdin.take().map(|mut input| input.write_all(copy.commits.as_bytes()));
        let objects = list.stdout.take().context("git rev-list without output")?;
        // The Command goes with this block, and with it kit's copy of rev-list's output, so
        // rev-list gets a broken pipe as soon as pack-objects is gone.
        let spawned = {
            let mut pack = Command::new("git");
            pack.args(["pack-objects", "--stdout", "-q"]).current_dir(repo);
            pack.stdin(objects).stdout(Stdio::piped());
            process::own_group(&mut pack);
            pack.spawn()
        };
        let mut pack = match spawned {
            Ok(pack) => pack,
            Err(error) => {
                process::finish(&mut list, started, started, Stop::Kill)?;
                return Err(error).context("starting git pack-objects");
            }
        };
        let stream = pack.stdout.take().context("git pack-objects without output")?;
        // First the tools the stages need on the host, which stop the upload when one is
        // missing. The folder's name comes next, after a marker that output of the login shell
        // cannot fake by accident, so a pack that fails still leaves a folder kit removes.
        let script = format!(
            r#"for c in pkill pgrep setsid git; do command -v $c >/dev/null || {{ echo KIT_MISSING=$c; exit 0; }}; done; setsid -w true 2>/dev/null || {{ echo 'KIT_MISSING=setsid -w'; exit 0; }}; t=${{TMPDIR:-/tmp}}; t=${{t%/}}; d=$(mktemp -d "$t/kit-test-XXXXXX") && printf 'KIT_DIR=%s\n' "$d" && git init -q {}"$d/tree" && cd "$d/tree" && git index-pack --stdin >/dev/null && {}git reset -q --hard"#,
            copy.init, copy.setup
        );
        // The Command goes with this statement, and with it kit's copy of the pipe's read end,
        // so git gets a broken pipe as soon as ssh is gone.
        let spawned =
            self.ssh(&script).stdin(stream).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let mut ssh = match spawned {
            Ok(ssh) => ssh,
            Err(error) => {
                let packed = process::finish(&mut pack, started, started, Stop::Kill);
                process::finish(&mut list, started, started, Stop::Kill)?;
                packed?;
                return Err(error).context("starting ssh");
            }
        };
        let (out, err) = (ssh.stdout.take().map(read_all), ssh.stderr.take().map(read_all));
        let sent = process::finish(&mut ssh, started, deadline, Stop::Kill);
        let packed = process::finish(&mut pack, started, deadline, Stop::Kill);
        let listed = process::finish(&mut list, started, deadline, Stop::Kill);
        let text = |read: Option<thread::JoinHandle<String>>| {
            read.and_then(|read| read.join().ok()).unwrap_or_default()
        };
        let printed = text(out);
        let dir = printed.lines().filter_map(|line| line.strip_prefix("KIT_DIR=")).next_back();
        let dir = dir.unwrap_or_default().to_owned();
        let running = AtomicBool::new(false);
        let mut upload = Upload { host: self, dir, root: String::new(), head, running };
        let (end, status, _) = sent?;
        let (_, listed, _) = listed?;
        let alias = &self.alias;
        match end {
            End::Exited if status.success() => {}
            // rev-list failed by itself, not of a pipe ssh broke, and the host then on what
            // pack-objects made of its output.
            End::Exited if listed.code().is_some_and(|code| code != 0) => {
                bail!("git rev-list --objects {}: {listed}", upload.head)
            }
            End::Exited => {
                let err = text(err);
                let message = format!("uploading to {alias}: ssh {status}: {}", err.trim());
                // ssh failed before the script started.
                if printed.is_empty() && ssh::refused(status.code().unwrap_or(-1), err.as_bytes()) {
                    return Err(Refused(message).into());
                }
                bail!(message)
            }
            End::TimedOut => bail!("uploading to {alias}: not done in {}s", timeout.as_secs()),
            End::Interrupted => bail!("interrupted"),
        }
        if let Some(tool) = printed.lines().find_map(|line| line.strip_prefix("KIT_MISSING=")) {
            return Err(missing(format!("{alias} has no {tool}, which --on needs")));
        }
        let (_, status, _) = packed?;
        if !status.success() {
            bail!("git pack-objects {}: {status}", upload.head);
        }
        if !listed.success() {
            bail!("git rev-list --objects {}: {listed}", upload.head);
        }
        if !matches!(fed, Some(Ok(()))) {
            bail!("git rev-list --objects {}: its list of commits was cut short", upload.head);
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

/// What `Upload::after_drop` found of a stage on the host.
enum There {
    /// It ended with this exit status.
    Ended(i32),
    /// It never started: no pidfile, no status.
    Unstarted,
    /// It may still run, or the host could not be asked.
    Unknown,
}

/// Waits until kit's child `pid` exits or `deadline` passes, also after kit caught a signal,
/// then kills its group unless it exited by itself, as `kit ssh` does: a ControlMaster may
/// still use the ProxyCommand in it. Reaps it, and says whether it exited by itself.
fn reap(child: &mut std::process::Child, deadline: Instant) -> Result<(bool, ExitStatus)> {
    let pid = child.id() as libc::pid_t;
    let end = process::wait_with(pid, Some(deadline), false);
    let exited = matches!(end, Ok(End::Exited));
    if !exited {
        process::signal_group(pid, libc::SIGKILL);
    }
    let status = child.wait().context("waiting for ssh")?;
    end?;
    Ok((exited, status))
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
        let argv: Vec<String> = std::iter::once(ssh.get_program())
            .chain(ssh.get_args())
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let mut child = ssh.spawn().context("starting ssh")?;
        drop(ssh);
        let pid = child.id() as libc::pid_t;
        let here = std::env::current_dir().unwrap_or_default();
        if let Err(error) = process::register(key, pid, &argv, &here, log, None) {
            // register killed the group.
            let _ = child.wait();
            return Err(error);
        }
        let end = process::wait(pid, Some(started + timeout));
        let seconds = started.elapsed().as_secs_f64();
        // The stage's session on the host outlives the local ssh, so a second ssh ends it
        // first; ssh then exits by itself once the stage's output ends.
        let by_itself = matches!(end, Ok(End::Exited));
        if !by_itself {
            self.stop(stage, &file);
        }
        let mut reaped =
            reap(&mut child, Instant::now() + if by_itself { Duration::ZERO } else { GRACE });
        // ssh's own 255 is a connection that dropped, maybe with the stage still running.
        if by_itself && reaped.as_ref().is_ok_and(|(_, status)| status.code() == Some(255)) {
            let _ = writeln!(&file, "\nkit: ssh exited with 255");
            match self.after_drop(stage) {
                There::Ended(code) => {
                    let _ = writeln!(&file, "kit: the stage had ended there with exit {code}");
                    reaped = Ok((true, ExitStatus::from_raw(code << 8)));
                }
                There::Unstarted => {
                    let _ = writeln!(&file, "kit: the stage had not started there");
                }
                There::Unknown => self.stop(stage, &file),
            }
        }
        if let Err(error) = process::forget(key, pid) {
            let _ = writeln!(io::stderr(), "kit: warning: {error:#}");
        }
        let (end, (_, status)) = (end?, reaped?);
        outcome(stage, log, &file, end, status, seconds, timeout)
    }

    /// The remote command line of `stage`: in its folder, with `vars`, its `env` and its HOME,
    /// a shell that starts the stage in a session of its own, whose leader writes its pid to
    /// `NAME.pid` for `stop`. Once the stage has exited, the shell ends what it left in the
    /// session and exits with the stage's status.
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
            let (fresh, _) = xdg(Path::new(&home), &stage.env);
            for (name, path) in fresh {
                words.push(assign(name, &path.to_string_lossy()));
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
        // The shell waits for the stage in the foreground, so SIGINT is not ignored, and `-w`
        // keeps a setsid that forks waiting too. Then, unless `stop` is ending the session
        // (its flag file), what the stage left in its session gets SIGTERM and, if it is
        // still there after a second, SIGKILL.
        let leader = quote(&format!("echo $$ >\"$0\"; {run}"));
        let shell = format!(
            "setsid -w sh -c {leader} \"$0\" \"$1\" \"$2\"; s=$?; p=$(cat \"$0\" 2>/dev/null); \
             if [ -n \"$p\" ] && [ ! -e \"$0.stop\" ] && pkill -TERM -s \"$p\"; then i=0; \
             while [ $i -lt 10 ] && pgrep -s \"$p\" >/dev/null; do sleep 0.1; i=$((i+1)); done; \
             pkill -KILL -s \"$p\"; fi; echo $s >\"$0.status\"; exit $s"
        );
        let pidfile = quote(&self.pidfile(stage));
        let command = quote(&stage.command());
        words.push(format!("sh -c {} {pidfile} {command}{lock}", quote(&shell)));
        format!("{prepare}cd {} && {}", quote(&self.root), words.join(" "))
    }

    fn pidfile(&self, stage: &Stage) -> String {
        format!("{}/{}.pid", self.dir, stage.name)
    }

    /// Where the stage is on the host after its ssh exited 255: the status file its shell
    /// writes when it ends, or neither that nor a pidfile when it never started.
    fn after_drop(&self, stage: &Stage) -> There {
        let pidfile = self.pidfile(stage);
        let (status, pid) = (quote(&format!("{pidfile}.status")), quote(&pidfile));
        let script = format!(
            "if [ -e {status} ]; then echo KIT_STATUS=$(cat {status}); \
             elif [ ! -e {pid} ]; then echo KIT_STATUS=none; fi"
        );
        let mut ssh = self.host.ssh(&script);
        ssh.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        let Ok(mut child) = ssh.spawn() else { return There::Unknown };
        let out = child.stdout.take().map(read_all);
        if !matches!(reap(&mut child, Instant::now() + HELPER), Ok((true, s)) if s.success()) {
            return There::Unknown;
        }
        let text = out.and_then(|out| out.join().ok()).unwrap_or_default();
        match text.lines().find_map(|line| line.strip_prefix("KIT_STATUS=")) {
            Some("none") => There::Unstarted,
            Some(code) => code.trim().parse().map_or(There::Unknown, There::Ended),
            None => There::Unknown,
        }
    }

    /// Ends the stage's whole session on the host as `process::stop_group` ends a group here:
    /// SIGINT, SIGTERM 3 s later and SIGKILL 2 s after that, each while something of it is
    /// left. Its flag file keeps the stage's own shell from cutting that short. A pidfile
    /// still missing after `PIDFILE_WAIT`, or a stop that fails, means the stage may still
    /// run: a warning, and the folder stays.
    fn stop(&self, stage: &Stage, log: &File) {
        let _ = writeln!(&*log, "\nkit: stopping the stage on {}", self.host.alias);
        let pidfile = quote(&self.pidfile(stage));
        let flag = quote(&format!("{}.stop", self.pidfile(stage)));
        let wait = PIDFILE_WAIT.as_secs();
        let script = format!(
            ": >{flag}; i=0; while [ ! -s {pidfile} ] && [ $i -lt {wait} ]; do sleep 1; \
             i=$((i+1)); done; p=$(cat {pidfile} 2>/dev/null); [ -n \"$p\" ] || exit 3; \
             k() {{ pkill -$1 -s \"$p\"; r=$?; [ $r -eq 1 ] && exit 0; [ $r -eq 0 ] || exit 4; \
             i=0; while [ $i -lt $2 ] && pgrep -s \"$p\" >/dev/null; do sleep 0.1; \
             i=$((i+1)); done; }}; \
             k INT 30; k TERM 20; pkill -KILL -s \"$p\"; [ $? -le 1 ] || exit 4; exit 0"
        );
        // pkill exits 1 when nothing matched; anything else but 0 is a stop that failed.
        let what = match self.helper(&script, Some(log)) {
            Ok(status) if status.success() => return,
            Ok(status) if status.code() == Some(3) => format!("it wrote no pidfile in {wait}s"),
            Ok(status) if status.code() == Some(4) => "pkill failed".to_owned(),
            Ok(status) => format!("ssh {status}"),
            Err(what) => what,
        };
        self.running.store(true, Ordering::SeqCst);
        let (alias, name, dir) = (&self.host.alias, &stage.name, &self.dir);
        let warning = format!("kit: warning: {alias}: stage {name} may still run in {dir}: {what}");
        let _ = writeln!(&*log, "{warning}");
        let _ = writeln!(io::stderr(), "{warning}");
    }

    /// Runs `script` on the host within `HELPER`, its output to `log`: ssh's status, or how it
    /// failed to end in time. It runs to its end after a signal too: it cleans up after one.
    fn helper(&self, script: &str, log: Option<&File>) -> Result<ExitStatus, String> {
        let copy = || log.and_then(|log| log.try_clone().ok());
        let (out, err) = (copy().map_or(Stdio::null(), Stdio::from), copy());
        let mut ssh = self.host.ssh(script);
        ssh.stdin(Stdio::null()).stdout(out).stderr(err.map_or(Stdio::inherit(), Stdio::from));
        let deadline = Instant::now() + HELPER;
        let mut child = ssh.spawn().map_err(|error| format!("starting ssh: {error}"))?;
        match reap(&mut child, deadline) {
            Ok((true, status)) => Ok(status),
            Ok((false, _)) => Err(format!("not done in {}s", HELPER.as_secs())),
            Err(error) => Err(format!("{error:#}")),
        }
    }
}

impl Drop for Upload<'_> {
    /// Removes the folder on the host, only a path `removable` takes, and only when no stage
    /// may still run in it.
    fn drop(&mut self) {
        let (alias, dir) = (&self.host.alias, &self.dir);
        let left = if !removable(dir) {
            "not a kit-test folder".to_owned()
        } else if self.running.load(Ordering::SeqCst) {
            "a stage may still run there".to_owned()
        } else {
            match self.helper(&format!("rm -rf -- {}", quote(dir)), None) {
                Ok(status) if status.success() => return,
                Ok(status) => format!("ssh {status}"),
                Err(what) => what,
            }
        };
        if !dir.is_empty() {
            let _ = writeln!(io::stderr(), "kit: warning: {alias}: left {dir:?}: {left}");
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
