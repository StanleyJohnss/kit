//! Gitea through `tea api --login selfhost`, for the repository of origin, and the git commands
//! around it. tea keeps the token; kit never reads or prints it.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::Ctx;
use crate::output::{missing, usage};
use crate::{process, tools};

/// The Gitea repository of the project's origin.
pub struct Repo {
    pub slug: String,
    pub root: PathBuf,
    tea: PathBuf,
}

impl Repo {
    /// The project's repository; exits 2 outside git or without an origin, 3 without tea.
    pub fn find(ctx: &Ctx) -> Result<Repo> {
        let project = ctx.project.as_ref().ok_or_else(|| usage("not in a git repository"))?;
        let slug = project.slug.clone().ok_or_else(|| {
            usage(format!("{}: no origin remote to take OWNER/REPO from", project.root.display()))
        })?;
        Repo::new(slug, project.root.clone())
    }

    /// The repository `--repo` names: `OWNER/REPO`, or `REPO` of the owner of origin's slug;
    /// without `--repo` the project's. Works outside a project when it needs no origin.
    pub fn named(ctx: &Ctx, name: Option<&str>) -> Result<Repo> {
        let Some(name) = name else { return Repo::find(ctx) };
        let part = |part: &str| {
            !part.is_empty()
                && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        let slug = match name.split_once('/') {
            Some((owner, repo)) if part(owner) && part(repo) => name.to_owned(),
            None if part(name) => {
                let origin = ctx.project.as_ref().and_then(|project| project.slug.as_deref());
                let owner = origin.and_then(|slug| slug.split_once('/')).ok_or_else(|| {
                    usage(format!(
                        "--repo {name}: no origin to take the owner from; give OWNER/REPO"
                    ))
                })?;
                format!("{}/{name}", owner.0)
            }
            _ => return Err(usage(format!("--repo {name:?}: expected NAME or OWNER/REPO"))),
        };
        let root = match &ctx.project {
            Some(project) => project.root.clone(),
            None => std::env::current_dir().context("reading the current directory")?,
        };
        Repo::new(slug, root)
    }

    /// `slug` through tea run in `root`; exits 3 without tea.
    fn new(slug: String, root: PathBuf) -> Result<Repo> {
        let tea = tools::on_path("tea").ok_or_else(|| {
            missing("tea is not on PATH: install it and set up the selfhost login (kit doctor)")
        })?;
        Ok(Repo { slug, root, tea })
    }

    pub fn get(&self, endpoint: &str) -> Result<Value> {
        self.call("GET", endpoint, None)
    }

    pub fn send(&self, method: &str, endpoint: &str, body: &Value) -> Result<Value> {
        self.call(method, endpoint, Some(body))
    }

    /// One request, `{owner}/{repo}` filled in by tea. The body goes as JSON on stdin, so text
    /// keeps its type and newlines. tea exits 0 on HTTP errors, so the status comes from the
    /// response line `-i` writes to stderr.
    fn call(&self, method: &str, endpoint: &str, body: Option<&Value>) -> Result<Value> {
        let mut command = Command::new(&self.tea);
        command.args(["api", "--login", "selfhost", "--repo", &self.slug, "-i", "-X", method]);
        if body.is_some() {
            command.args(["--data", "@-"]);
        }
        let mut child = command
            .arg(endpoint)
            .current_dir(&self.root)
            .stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .context("starting tea")?;
        // Threads write and read the pipes, so a large body or response cannot block the wait.
        let writer = match (body, child.stdin.take()) {
            (Some(body), Some(mut stdin)) => {
                let bytes = body.to_string().into_bytes();
                Some(thread::spawn(move || stdin.write_all(&bytes)))
            }
            _ => None,
        };
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let stdout = drain(child.stdout.take().map(|pipe| Box::new(pipe) as _));
        let stderr = drain(child.stderr.take().map(|pipe| Box::new(pipe) as _));
        let deadline = Instant::now() + TEA_TIMEOUT;
        let exit = loop {
            if let Some(exit) = child.try_wait().context("running tea")? {
                break Some(exit);
            }
            if Instant::now() >= deadline {
                // End the whole group before reaping the leader: until then its pid, which is
                // the group id, cannot be reused by an unrelated process.
                process::signal_group(i32::try_from(child.id())?, libc::SIGKILL);
                child.wait().context("running tea")?;
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let written = writer.map(|writer| writer.join());
        let stdout = stdout.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned();
        let Some(exit) = exit else {
            bail!("{method} {endpoint}: tea gave no answer in {}s", TEA_TIMEOUT.as_secs());
        };
        let status = stderr.lines().find_map(|line| {
            let mut words = line.strip_prefix("HTTP/")?.split_whitespace().skip(1);
            Some((words.next()?.parse::<u16>().ok()?, words.collect::<Vec<_>>().join(" ")))
        });
        let text = String::from_utf8_lossy(&stdout);
        let value = serde_json::from_str::<Value>(&text);
        match status {
            Some((code, reason)) if code >= 400 => {
                let value = value.unwrap_or_default();
                match value["message"].as_str().filter(|message| !message.is_empty()) {
                    Some(message) => bail!("{method} {endpoint}: {code} {reason}: {message}"),
                    None => bail!("{method} {endpoint}: {code} {reason}"),
                }
            }
            Some(_) if exit.success() => {
                if let Some(Ok(Err(error))) = written {
                    bail!("{method} {endpoint}: writing the body to tea: {error}");
                }
                match value {
                    _ if text.trim().is_empty() => Ok(Value::Null),
                    value => value.with_context(|| format!("{method} {endpoint}: not JSON")),
                }
            }
            // tea failed after a good status line, or without one: what it said is the cause.
            _ => bail!("tea api {method} {endpoint}: {exit}: {}", said(&stderr)),
        }
    }
}

/// What tea wrote to stderr besides the response line and headers of `-i`.
fn said(stderr: &str) -> String {
    let mut headers = false;
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| {
            if line.starts_with("HTTP/") {
                headers = true;
            } else if headers {
                headers = !line.trim().is_empty();
            } else {
                return true;
            }
            false
        })
        .collect();
    lines.join("\n").trim().to_owned()
}

/// The longest one tea call may take: a proxy stall would otherwise block kit for good, past
/// `kit pr merge --timeout`, which bounds only the waits between calls.
const TEA_TIMEOUT: Duration = Duration::from_secs(60);

/// The trimmed output of a git command in `dir`, or an error with what git said.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!("git {}: {}", args.join(" "), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Fetches `branch` from origin into `refs/remotes/origin/BRANCH` and returns that ref.
pub fn fetch(dir: &Path, branch: &str) -> Result<String> {
    let remote = format!("refs/remotes/origin/{branch}");
    git(dir, &["fetch", "-q", "origin", &format!("+refs/heads/{branch}:{remote}")])?;
    Ok(remote)
}

/// A file's text, or exit 2 naming the file.
pub fn read_text(file: &Path) -> Result<String> {
    std::fs::read_to_string(file).map_err(|error| usage(format!("{}: {error}", file.display())))
}

/// The long options of `kit pr update` and `kit issue edit`, global ones included.
const OPTIONS: &[&str] =
    &["--base", "--body-file", "--replace", "--tick", "--json", "--project", "--help"];

/// `body` with its one occurrence of `old` replaced by `new`; exit 2 when `old` is empty, missing
/// or repeated in #`number`.
pub fn replace_once(body: &str, old: &str, new: &str, number: u64) -> Result<String> {
    // --replace takes the next two tokens even when they start with -, so a left-out NEW would
    // silently take the option after it.
    if let Some(option) = [old, new].into_iter().find(|text| {
        let name = text.split('=').next().unwrap_or_default();
        OPTIONS.contains(&name)
    }) {
        return Err(usage(format!("--replace takes OLD and NEW, and {option:?} is an option")));
    }
    match body.matches(old).count() {
        _ if old.is_empty() => Err(usage("--replace: OLD is empty")),
        1 => Ok(body.replacen(old, new, 1)),
        0 => Err(usage(format!("--replace: #{number} has no {old:?}"))),
        n => Err(usage(format!("--replace: {old:?} is in #{number} {n} times"))),
    }
}
