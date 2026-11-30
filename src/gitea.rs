//! Gitea through `tea api`, with the login of the machine settings' `[gitea] login` or tea's
//! default, for the repository of origin, and the git commands around it. tea keeps the token; kit never reads or prints it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ctx;
use crate::output::{missing, print_json, usage, usage_project};
use crate::{markdown, process, tools};

/// The Gitea repository of the project's origin.
pub struct Repo {
    pub slug: String,
    pub root: PathBuf,
    tea: PathBuf,
    /// The tea login every call names, or None for tea's default.
    login: Option<&'static str>,
    /// When set, no request runs past it: a stalled one is killed then and not tried again.
    deadline: Option<Instant>,
}

impl Repo {
    /// The project's repository; exits 2 outside git or without an origin, 3 without tea.
    pub fn find(ctx: &Ctx) -> Result<Repo> {
        let project =
            ctx.project.as_ref().ok_or_else(|| usage_project("not in a git repository"))?;
        let slug = project.slug.clone().ok_or_else(|| {
            let root = project.repo_root().display();
            usage(format!("{root}: no origin remote to take OWNER/REPO from"))
        })?;
        Repo::new(slug, project.repo_root().to_owned())
    }

    /// The repository `--repo` names: `OWNER/REPO`, or `REPO` of the owner of origin's slug;
    /// without `--repo` the project's. Works outside a project when it needs no origin.
    pub fn named(ctx: &Ctx, name: Option<&str>) -> Result<Repo> {
        let Some(name) = name else { return Repo::find(ctx) };
        let origin = ctx.project.as_ref().and_then(|project| project.slug.as_deref());
        let slug = slug(name, origin)?;
        let root = match &ctx.project {
            Some(project) => project.repo_root().to_owned(),
            None => std::env::current_dir().context("reading the current directory")?,
        };
        Repo::new(slug, root)
    }

    /// `slug` through tea run in `root`; exits 3 without tea, 2 on a broken machine file.
    pub(crate) fn new(slug: String, root: PathBuf) -> Result<Repo> {
        let tea = tools::on_path("tea").ok_or_else(|| {
            missing("tea is not on PATH: install it and add a Gitea login (kit doctor)")
        })?;
        let login = crate::machine::login()?;
        Ok(Repo { slug, root, tea, login, deadline: None })
    }

    /// The repository with every request ending by `deadline`.
    pub(crate) fn until(self, deadline: Instant) -> Repo {
        Repo { deadline: Some(deadline), ..self }
    }

    pub fn get(&self, endpoint: &str) -> Result<Value> {
        self.call("GET", endpoint, None)
    }

    /// A GET that answers None where Gitea says 404.
    pub fn lookup(&self, endpoint: &str) -> Result<Option<Value>> {
        match self.get(endpoint) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.downcast_ref::<Status>().is_some_and(|s| s.code == 404) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn send(&self, method: &str, endpoint: &str, body: &Value) -> Result<Value> {
        self.call(method, endpoint, Some(body))
    }

    /// Every page of a list `endpoint`, which already has a query string.
    pub fn pages<T: DeserializeOwned>(&self, endpoint: &str) -> Result<Vec<T>> {
        self.pages_up_to(endpoint, None, |_| true)
    }

    /// The items of a list `endpoint` that `keep` accepts, page by page in the server's order,
    /// until `limit` of them are in hand; the pages are `limit` items long when that is under 50.
    /// The list ends at an empty page or once as many items as Gitea's X-Total-Count are read, so
    /// a server that caps its pages below the size asked for is read on; without that header a
    /// page shorter than asked ends it.
    pub fn pages_up_to<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        limit: Option<usize>,
        keep: impl Fn(&T) -> bool,
    ) -> Result<Vec<T>> {
        let size = limit.map_or(50, |n| n.clamp(1, 50));
        let mut all = Vec::new();
        let mut seen = 0;
        for page in 1.. {
            let page = format!("{endpoint}&limit={size}&page={page}");
            let (list, total) = self.request("GET", &page, None)?;
            let items: Vec<T> =
                serde_json::from_value(list).with_context(|| format!("reading {endpoint}"))?;
            let got = items.len();
            seen += got;
            let last = got == 0 || total.map_or(got < size, |total| seen >= total);
            all.extend(items.into_iter().filter(&keep));
            if last || limit.is_some_and(|n| all.len() >= n) {
                break;
            }
        }
        Ok(all)
    }

    /// One request, `{owner}/{repo}` filled in by tea. tea exits 0 on HTTP errors, so the status
    /// comes from the response line `-i` writes to stderr. A GET that stalls is tried once more
    /// while the deadline allows; a write never is, since it may have gone through.
    fn call(&self, method: &str, endpoint: &str, body: Option<&Value>) -> Result<Value> {
        Ok(self.request(method, endpoint, body)?.0)
    }

    /// `call`, with the X-Total-Count header Gitea sends with a list.
    fn request(
        &self,
        method: &str,
        endpoint: &str,
        body: Option<&Value>,
    ) -> Result<(Value, Option<usize>)> {
        let stalled =
            format!("{method} {endpoint}: tea gave no answer in {}s", TEA_TIMEOUT.as_secs());
        let timed_out = || self.deadline.is_some_and(|deadline| Instant::now() >= deadline);
        let answer = match self.tea(method, endpoint, body)? {
            Some(answer) => answer,
            None if timed_out() => bail!("{method} {endpoint}: --timeout reached"),
            None if method == "GET" => {
                eprintln!("kit: {stalled}; trying once more");
                match self.tea(method, endpoint, body)? {
                    Some(answer) => answer,
                    None if timed_out() => bail!("{method} {endpoint}: --timeout reached"),
                    None => bail!("{stalled}, twice"),
                }
            }
            None => bail!("{stalled}"),
        };
        let Answer { exit, stdout, stderr, written } = answer;
        let status = stderr.lines().find_map(|line| {
            let mut words = line.strip_prefix("HTTP/")?.split_whitespace().skip(1);
            Some((words.next()?.parse::<u16>().ok()?, words.collect::<Vec<_>>().join(" ")))
        });
        let total = stderr.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim().eq_ignore_ascii_case("x-total-count").then(|| value.trim().parse().ok())?
        });
        let text = String::from_utf8_lossy(&stdout);
        let value = serde_json::from_str::<Value>(&text);
        match status {
            Some((code, reason)) if code >= 400 => {
                let value = value.unwrap_or_default();
                let text = match value["message"].as_str().filter(|message| !message.is_empty()) {
                    Some(message) => format!("{method} {endpoint}: {code} {reason}: {message}"),
                    None => format!("{method} {endpoint}: {code} {reason}"),
                };
                Err(Status::new(code, text).into())
            }
            Some(_) if exit.success() => {
                if let Some(error) = written {
                    bail!("{method} {endpoint}: writing the body to tea: {error}");
                }
                let value = match value {
                    _ if text.trim().is_empty() => Value::Null,
                    value => value.with_context(|| format!("{method} {endpoint}: not JSON"))?,
                };
                Ok((value, total))
            }
            // tea failed after a good status line, or without one: what it said is the cause.
            _ => bail!("tea api {method} {endpoint}: {exit}: {}", said(&stderr)),
        }
    }

    /// One run of `tea api`, or None when it gave no answer in `TEA_TIMEOUT`, or by the deadline,
    /// and was killed. The body goes as JSON on stdin, so text keeps its type and newlines.
    fn tea(&self, method: &str, endpoint: &str, body: Option<&Value>) -> Result<Option<Answer>> {
        let mut command = Command::new(&self.tea);
        command.arg("api");
        if let Some(login) = self.login {
            command.args(["--login", login]);
        }
        command.args(["--repo", &self.slug, "-i", "-X", method]);
        if body.is_some() {
            command.args(["--data", "@-"]);
        }
        let mut child = command
            .arg(endpoint)
            .current_dir(&self.root)
            .stdin(if body.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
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
        let limit = Instant::now() + TEA_TIMEOUT;
        let deadline = self.deadline.map_or(limit, |deadline| deadline.min(limit));
        let exit = loop {
            if let Some(exit) = child.try_wait().context("running tea")? {
                break Some(exit);
            }
            if Instant::now() >= deadline {
                // tea is one Go binary with no children, so killing its pid is enough. It stays
                // in kit's process group, so a Ctrl-C or a kill of the group ends it too.
                let _ = child.kill();
                child.wait().context("running tea")?;
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let written = writer.and_then(|writer| writer.join().ok()).and_then(Result::err);
        let stdout = stdout.join().unwrap_or_default();
        let stderr = String::from_utf8_lossy(&stderr.join().unwrap_or_default()).into_owned();
        Ok(exit.map(|exit| Answer { exit, stdout, stderr, written }))
    }
}

/// What one run of tea gave: its exit, output, and an error writing the body.
struct Answer {
    exit: ExitStatus,
    stdout: Vec<u8>,
    stderr: String,
    written: Option<std::io::Error>,
}

/// An HTTP error status Gitea answered with.
#[derive(Debug)]
pub struct Status {
    pub code: u16,
    text: String,
}

impl Status {
    /// The error for HTTP status `code`, whose message line is `text`.
    pub fn new(code: u16, text: impl Into<String>) -> Self {
        Status { code, text: text.into() }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Status {}

/// Whether `part` may be an owner or a repository name: ASCII letters, digits, `-`, `_` and
/// `.`, and not dots alone, since `..` would put a path segment into the endpoint.
pub fn name_part(part: &str) -> bool {
    part.chars().any(|c| c != '.')
        && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The slug `--repo NAME` names: `OWNER/REPO`, or `REPO` under the owner of `origin`, each
/// part passing `name_part`.
pub(crate) fn slug(name: &str, origin: Option<&str>) -> Result<String> {
    match name.split_once('/') {
        Some((owner, repo)) if name_part(owner) && name_part(repo) => Ok(name.to_owned()),
        None if name_part(name) => {
            let owner = origin.and_then(|slug| slug.split_once('/')).ok_or_else(|| {
                usage(format!("--repo {name}: no origin to take the owner from; give OWNER/REPO"))
            })?;
            Ok(format!("{}/{name}", owner.0))
        }
        _ => Err(usage(format!("--repo {name:?}: expected NAME or OWNER/REPO"))),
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

/// A comment on an issue or a pull request: Gitea keeps both under `issues/N/comments`.
#[derive(Deserialize, Serialize)]
pub struct Comment {
    id: u64,
    html_url: String,
    #[serde(default)]
    body: String,
    created_at: String,
    user: User,
}

#[derive(Deserialize, Serialize)]
pub struct User {
    pub login: String,
}

fn comments_path(number: u64) -> String {
    format!("repos/{{owner}}/{{repo}}/issues/{number}/comments")
}

impl Comment {
    /// The comment as it prints: a line with its author, time and URL, then its text.
    pub fn rendered(&self) -> String {
        format!(
            "--- {} {}  {}\n{}",
            self.user.login,
            self.created_at,
            self.html_url,
            self.body.trim_end()
        )
    }
}

/// All comments on issue or pull request `number`, oldest first; Gitea does not page them.
pub fn comments(repo: &Repo, number: u64) -> Result<Vec<Comment>> {
    serde_json::from_value(repo.get(&comments_path(number))?).context("reading the comments")
}

/// Adds a comment to issue or pull request `number`.
pub fn comment(repo: &Repo, number: u64, text: &str) -> Result<Done> {
    let comment = repo.send("POST", &comments_path(number), &json!({ "body": text }))?;
    let url = comment["html_url"].as_str().context("reading the new comment")?;
    Ok(Done { number, action: "commented", url: url.to_owned(), detail: None })
}

/// The arguments of `kit issue comment` and `kit pr comment`.
#[derive(clap::Args)]
pub struct CommentArgs {
    number: u64,
    #[command(flatten)]
    body: Body,
    /// Your comment to edit: the number after #issuecomment- in its URL.
    #[arg(long, value_name = "ID")]
    edit: Option<u64>,
}

/// `kit issue comment` or `kit pr comment`, after `check` confirms that `number` is of the
/// command's kind. With `--edit` the comment must be on `number` and posted by the token's
/// user: Gitea lets anyone with write access edit any comment, so a mistyped ID would
/// otherwise overwrite someone else's. kit edits only your own comments.
pub fn comment_command(
    repo: &Repo,
    args: CommentArgs,
    check: impl FnOnce(&Repo, u64) -> Result<()>,
) -> Result<Done> {
    let CommentArgs { number, body, edit } = args;
    let text = body.text()?;
    match check(repo, number) {
        Err(error) if error.to_string().contains(": 404 ") => {
            return Err(usage(format!("#{number} not found in {}", repo.slug)));
        }
        checked => checked?,
    }
    let Some(id) = edit else { return comment(repo, number, &text) };
    let endpoint = format!("repos/{{owner}}/{{repo}}/issues/comments/{id}");
    let comment = match repo.get(&endpoint) {
        Err(error) if error.to_string().contains(": 404 ") => {
            return Err(usage(format!("comment {id} is not in {}: {error:#}", repo.slug)));
        }
        comment => comment?,
    };
    // Gitea answers 204 with no body for a review comment and the other kinds it keeps apart.
    if comment.is_null() {
        return Err(usage(format!("comment {id} is not a plain comment kit can edit")));
    }
    // Gitea fills issue_url for an issue and pull_request_url for a PR, each ending in the number.
    let on = ["issue_url", "pull_request_url"]
        .iter()
        .filter_map(|key| comment[key].as_str())
        .find(|url| !url.is_empty())
        .and_then(|url| url.rsplit('/').next()?.parse::<u64>().ok());
    if on != Some(number) {
        let url = comment["html_url"].as_str().unwrap_or("Gitea gave no URL");
        return Err(usage(format!("comment {id} is not on #{number}: {url}")));
    }
    // Without the read:user scope GET user fails with 403; kit then refuses rather than guess.
    let me = repo
        .get("user")
        .and_then(|user| user["login"].as_str().map(str::to_owned).context("no login in it"))
        .map_err(|error| usage(format!("can't confirm who posted comment {id}: {error:#}")))?;
    let poster = comment["user"]["login"].as_str().unwrap_or("an unknown user");
    if poster != me {
        return Err(usage(format!("comment {id} is by {poster}, not by {me}")));
    }
    let comment = repo.send("PATCH", &endpoint, &json!({ "body": text }))?;
    let url = comment["html_url"].as_str().context("reading the edited comment")?;
    Ok(Done { number, action: "edited", url: url.to_owned(), detail: None })
}

/// What a write did: one line, or one object with `--json`.
#[derive(Serialize)]
pub struct Done {
    pub number: u64,
    pub action: &'static str,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Done {
    pub fn print(&self, json: bool) -> Result<()> {
        if json {
            return print_json(self);
        }
        match &self.detail {
            Some(detail) => println!("#{} {} {} {detail}", self.number, self.action, self.url),
            None => println!("#{} {} {}", self.number, self.action, self.url),
        }
        Ok(())
    }
}

/// The names of the Gitea servers kit reaches, lowercase and without ports: the URL and SSH
/// hosts of tea's logins (`tea login list`, which prints no token), and the host of the
/// project's origin, an ssh alias's as well, when it or what `ssh -G` resolves it to is one of
/// them. Without tea or any tea logins, falls back to the project's origin unless it is a known
/// non-Gitea forge (GitHub, GitLab, Bitbucket, Azure DevOps).
pub fn hosts(ctx: &Ctx) -> Vec<String> {
    let listed = tools::on_path("tea").and_then(|tea| {
        for format in ["json", "tsv", "simple"] {
            let output = Command::new(&tea)
                .args(["login", "list", "--output", format])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if output.status.success() {
                return Some(String::from_utf8_lossy(&output.stdout).into_owned());
            }
        }
        None
    });
    let tea_hosts = login_hosts(listed.as_deref().unwrap_or_default());
    let root = ctx.project.as_ref().map(|project| project.repo_root());
    let origin = root.and_then(|root| git(root, &["remote", "get-url", "origin"]).ok());
    let origin = origin.as_deref().map(crate::init::origin_hosts).unwrap_or_default();
    resolve_hosts(tea_hosts, origin)
}

/// Combines tea's login hosts with the project's origin hosts: with tea logins, origin counts
/// only when it matches one of them; without tea logins, origin serves as a fallback unless it
/// belongs to a known non-Gitea forge.
fn resolve_hosts(mut hosts: Vec<String>, origin: Vec<String>) -> Vec<String> {
    if hosts.is_empty() {
        if !origin.is_empty() && !origin.iter().any(|host| is_non_gitea_forge(host)) {
            hosts.extend(origin);
        }
    } else if origin.iter().any(|host| hosts.contains(host)) {
        hosts.extend(origin);
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

fn is_non_gitea_forge(host: &str) -> bool {
    const FORGES: [&str; 4] = ["github.com", "gitlab.com", "bitbucket.org", "dev.azure.com"];
    FORGES.iter().any(|forge| {
        host == *forge || host.strip_suffix(forge).is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// A login row as `tea login list --output json` prints it (no token).
#[derive(Deserialize)]
struct TeaLogin {
    url: Option<String>,
    ssh_host: Option<String>,
}

/// The hosts of `tea login list` (`json`, `tsv` or `simple`), lowercase and without ports: each
/// login's URL host and SSH host (`host:2222`, `host`, `[::1]:2222`, empty). Login names with
/// spaces never shift the columns.
fn login_hosts(listed: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let trimmed = listed.trim();
    if trimmed.is_empty() {
        return hosts;
    }
    let push_pair = |hosts: &mut Vec<String>, url: &str, ssh: &str| {
        if url.contains("://") {
            hosts.extend(crate::init::url_host(url));
        }
        let ssh = ssh.trim();
        if !ssh.is_empty() {
            let ssh = if ssh.contains("://") {
                ssh.to_owned()
            } else if ssh.matches(':').count() > 1 && !ssh.starts_with('[') {
                format!("ssh://[{ssh}]")
            } else {
                format!("ssh://{ssh}")
            };
            hosts.extend(crate::init::url_host(&ssh));
        }
    };
    if trimmed == "null" || trimmed.starts_with('[') {
        if let Ok(Some(logins)) = serde_json::from_str::<Option<Vec<TeaLogin>>>(trimmed) {
            for login in logins {
                push_pair(
                    &mut hosts,
                    login.url.as_deref().unwrap_or_default(),
                    login.ssh_host.as_deref().unwrap_or_default(),
                );
            }
        }
        return hosts;
    }
    if listed.contains('\t') {
        for line in listed.lines() {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.get(1).is_some_and(|col| col.eq_ignore_ascii_case("url")) {
                continue;
            }
            push_pair(
                &mut hosts,
                cols.get(1).copied().unwrap_or_default(),
                cols.get(2).copied().unwrap_or_default(),
            );
        }
        return hosts;
    }
    for line in listed.lines() {
        let cols: Vec<&str> = line.split(' ').collect();
        let Some(url_at) = cols.iter().position(|col| col.contains("://")) else { continue };
        let url = cols[url_at];
        let ssh = cols.get(url_at + 1).copied().unwrap_or_default();
        push_pair(&mut hosts, url, ssh);
    }
    hosts
}

/// A Gitea time, `2026-10-29T20:13:49+01:00`, as `2026-10-29 20:13` in the server's zone.
pub fn minute(time: &str) -> String {
    time.get(..16).unwrap_or(time).replacen('T', " ", 1)
}

/// The longest one tea call may take: a proxy stall would otherwise block kit for good, past
/// `kit pr merge --timeout`, which bounds only the waits between calls.
const TEA_TIMEOUT: Duration = Duration::from_secs(60);

/// The trimmed output of a git command in `dir`, or an error with what git said.
pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    git_raw(dir, args).map(|out| out.trim().to_owned())
}

/// The longest a git call that reaches origin (fetch, push, ls-remote) may take: a stalled
/// proxy or ssh connection would otherwise block kit for good.
const GIT_REMOTE_TIMEOUT: Duration = Duration::from_secs(180);

/// Set once a call to origin got no answer: later ones in the run fail at once.
static ORIGIN_SILENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The output of a git command in `dir` as it is, or an error with what git said. A call that
/// reaches origin never prompts and runs through `process::run_bounded` within
/// `GIT_REMOTE_TIMEOUT`, which stops its process group, ssh included.
pub fn git_raw(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir);
    let what = || format!("git {}", args.join(" "));
    let (status, out, err) = if matches!(args.first(), Some(&("fetch" | "push" | "ls-remote"))) {
        // Not `NoAnswer`: this call never reached origin, so it cannot have gone through.
        if ORIGIN_SILENT.load(std::sync::atomic::Ordering::SeqCst) {
            let seconds = GIT_REMOTE_TIMEOUT.as_secs();
            bail!("{}: not run, origin gave no answer in {seconds}s before", what());
        }
        command.env("GIT_TERMINAL_PROMPT", "0");
        if let Some(ssh) = batch_ssh(dir) {
            command.env("GIT_SSH_COMMAND", ssh);
        }
        // git runs out of kit's group: a Ctrl-C or SIGTERM to kit stops it here, and so does
        // one caught before, which kit has not acted on yet.
        let signals = process::Signals::catch();
        let ran = process::run_bounded(&mut command, GIT_REMOTE_TIMEOUT);
        // Restored first, so a signal after the check takes its old action instead of none.
        drop(signals);
        let signal = process::interrupted();
        if signal != 0 {
            let _ = writeln!(std::io::stderr(), "kit: interrupted: {}", what());
            crate::journal::finish(128 + signal);
            std::process::exit(128 + signal);
        }
        let ran = ran.map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => missing("git is not on PATH"),
            _ => anyhow!("{}: {error}", what()),
        })?;
        let Some(status) = ran.status else {
            ORIGIN_SILENT.store(true, std::sync::atomic::Ordering::SeqCst);
            let said = ran.said().map(|said| format!(" ({said})")).unwrap_or_default();
            let seconds = GIT_REMOTE_TIMEOUT.as_secs();
            return Err(
                NoAnswer(format!("{}: no answer in {seconds}s{said}, stopped", what())).into()
            );
        };
        (status, ran.out, ran.err)
    } else {
        let output =
            command.stdin(Stdio::null()).output().map_err(|_| missing("git is not on PATH"))?;
        (output.status, output.stdout, output.stderr)
    };
    if !status.success() {
        let stderr = String::from_utf8_lossy(&err);
        return Err(anyhow!("{}: {}", what(), stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// A git call to origin that `GIT_REMOTE_TIMEOUT` stopped: what it did on the server is unknown.
#[derive(Debug)]
pub struct NoAnswer(String);

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NoAnswer {}

/// `ssh -o BatchMode=yes`, so ssh under git fails at once where it would ask for a password or
/// a new host key; None when GIT_SSH_COMMAND, GIT_SSH or core.sshCommand already says which
/// ssh runs.
pub fn batch_ssh(root: &Path) -> Option<&'static str> {
    if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
        return None;
    }
    let mut config = Command::new("git");
    config.args(["config", "--get", "core.sshCommand"]).current_dir(root).stdin(Stdio::null());
    let set = config.output().is_ok_and(|output| output.status.success());
    (!set).then_some("ssh -o BatchMode=yes")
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

/// A text given inline with `--body`, which needs no scratch file in a worktree-isolated
/// session, or read from `--body-file`; one of them is required.
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
pub struct Body {
    /// The text itself, instead of --body-file.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    body: Option<String>,
    #[arg(long, value_name = "FILE", visible_alias = "file")]
    body_file: Option<PathBuf>,
}

impl Body {
    pub fn text(self) -> Result<String> {
        let text = optional_text(self.body, self.body_file.as_deref())?;
        text.ok_or_else(|| usage("--body TEXT or --body-file F is required"))
    }
}

/// A comment before a close: `--comment FILE` or `--body TEXT`, or none.
#[derive(clap::Args)]
pub struct CloseComment {
    /// Comment with this file's text before closing.
    #[arg(long, value_name = "FILE", visible_alias = "body-file")]
    comment: Option<PathBuf>,
    /// Comment with this text before closing, instead of --comment.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true, conflicts_with = "comment")]
    body: Option<String>,
}

impl CloseComment {
    pub fn text(self) -> Result<Option<String>> {
        optional_text(self.body, self.comment.as_deref())
    }
}

/// The text of an optional `--body TEXT` or `FILE`, which clap keeps from coming both. A body
/// that is blank, or a lone `--flag` that took a forgotten value's place, exits 2 before any
/// write; a blank file does too.
pub fn optional_text(body: Option<String>, file: Option<&Path>) -> Result<Option<String>> {
    match (body, file) {
        (Some(text), _) => {
            let rest = text.strip_prefix("--").unwrap_or_default();
            let flag = rest.starts_with(|c: char| c.is_ascii_lowercase())
                && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            if flag {
                return Err(usage(format!(
                    "--body {text}: a flag, not a text; give --body a value"
                )));
            }
            if text.trim().is_empty() {
                return Err(usage("--body is empty"));
            }
            Ok(Some(text))
        }
        (None, Some(file)) => read_body_file(file).map(Some),
        (None, None) => Ok(None),
    }
}

/// The text of a `--body-file`; exit 2 when the file is missing or blank, which would wipe the
/// body or file an empty one.
pub fn read_body_file(file: &Path) -> Result<String> {
    let text = read_text(file)?;
    if text.trim().is_empty() {
        return Err(usage(format!("{}: the body file is empty", file.display())));
    }
    Ok(text)
}

/// The long options of `kit pr update` and `kit issue edit`, global ones included.
const OPTIONS: &[&str] = &[
    "--base",
    "--body-file",
    "--template",
    "--checks",
    "--from-base",
    "--title",
    "--replace",
    "--tick",
    "--old-file",
    "--new-file",
    "--json",
    "--project",
    "--help",
];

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
    replace_in(body, old, new, number, "--replace")
}

/// `body` with the one occurrence of the text in `old_file` replaced by the text in `new_file`.
/// Every trailing newline and carriage return of either file is dropped, as `$(cat FILE)` drops
/// the newlines. Returns the new body and the sizes in bytes of the two texts.
pub fn replace_files(
    body: &str,
    old_file: &Path,
    new_file: &Path,
    number: u64,
) -> Result<(String, usize, usize)> {
    let trim = |text: String| text.trim_end_matches(['\n', '\r']).to_owned();
    let old = trim(read_text(old_file)?);
    let new = trim(read_text(new_file)?);
    let body = replace_in(body, &old, &new, number, "--old-file")?;
    Ok((body, old.len(), new.len()))
}

/// The body after `--replace OLD NEW` or `--old-file` with `--new-file`, whichever was given,
/// and a phrase for what changed; None when neither was. clap keeps the two apart.
pub fn replaced(
    body: &str,
    replace: Option<&[String]>,
    files: (Option<&Path>, Option<&Path>),
    number: u64,
) -> Result<Option<(String, String)>> {
    if let Some([old, new]) = replace {
        let body = replace_once(body, old, new, number)?;
        return Ok(Some((body, format!("{old:?} with {new:?}"))));
    }
    if let (Some(old), Some(new)) = files {
        let (body, old, new) = replace_files(body, old, new, number)?;
        return Ok(Some((body, format!("{old} bytes with {new} bytes"))));
    }
    Ok(None)
}

/// `text` cut to its first non-blank line and 60 characters, quoted, for a message; blank lines
/// before that line are counted, since they are what a near miss often turns on. A text of only
/// blank lines is quoted as it is.
fn glimpse(text: &str) -> String {
    let quote = |line: &str, more: bool| {
        let cut: String = line.chars().take(60).collect();
        let dots = if more || cut.len() < line.len() { "..." } else { "" };
        format!("{cut:?}{dots}")
    };
    if text.trim().is_empty() {
        return quote(text, false);
    }
    let blank = leading_blanks(text);
    let mut lines = text.trim_end().lines().skip(blank);
    let first = lines.next().unwrap_or_default();
    let quoted = quote(first, lines.next().is_some());
    match blank {
        0 => quoted,
        1 => format!("{quoted} (OLD starts with 1 blank line)"),
        n => format!("{quoted} (OLD starts with {n} blank lines)"),
    }
}

/// How many blank lines `text` starts with.
fn leading_blanks(text: &str) -> usize {
    text.lines().take_while(|line| line.trim().is_empty()).count()
}

/// `body` with the one occurrence of `old` replaced by `new`. A line break matches whether it is
/// CRLF or LF, so an `old` with LF finds a body Gitea keeps with CRLF (one edited in the web
/// editor), the reverse, and a body with both. `new` takes the ending of the first line break at
/// or after the match, else of the last one before it. Only the matched bytes change.
fn replace_in(body: &str, old: &str, new: &str, number: u64, flag: &str) -> Result<String> {
    if old.is_empty() {
        return Err(usage(format!("{flag}: OLD is empty")));
    }
    let old = markdown::with_ending(old, "\n");
    let lf = markdown::with_ending(body, "\n");
    match lf.matches(old.as_str()).count() {
        0 => {}
        1 => {
            // The match's offsets in `body`: each CRLF before an offset of `lf` adds its CR. The
            // LF of the i-th CRLF, at `k` in `body`, is at `k - i` in `lf`. One pass counts both.
            let bytes = body.as_bytes();
            let from = lf.find(old.as_str()).unwrap_or_default();
            let to = from + old.len();
            let (mut start, mut end) = (from, to);
            for (i, (k, _)) in body.match_indices("\r\n").enumerate() {
                match k - i {
                    lf_at if lf_at < from => start += 1,
                    lf_at if lf_at < to => {}
                    _ => break,
                }
                end += 1;
            }
            let after = body[start..].find('\n').map(|n| start + n);
            let eol = match after.or_else(|| body[..start].rfind('\n')) {
                Some(n) if n > 0 && bytes[n - 1] == b'\r' => "\r\n",
                _ => "\n",
            };
            let new = markdown::with_ending(new, eol);
            return Ok(format!("{}{new}{}", &body[..start], &body[end..]));
        }
        n => return Err(usage(format!("{flag}: {} is in #{number} {n} times", glimpse(&old)))),
    }
    // The first line of OLD may be there while a later one differs.
    let first = old.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim();
    let near = (old.contains('\n') && !first.is_empty())
        .then(|| body.lines().position(|line| line.contains(first)))
        .flatten();
    let hint = near.map_or(String::new(), |at| {
        let rest = match leading_blanks(&old) {
            0 => "the rest differs",
            _ => "the blank lines before it or the rest differ",
        };
        format!(" (its first line is on line {}, {rest})", at + 1)
    });
    Err(usage(format!("{flag}: #{number} has no {}{hint}", glimpse(&old))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_refuses_parts_of_dots() {
        for name in [".", "..", "../x", "x/..", "./x", ".../x"] {
            assert!(slug(name, Some("owner/toolkit")).is_err(), "{name}");
        }
        assert_eq!(slug("a.b", Some("owner/toolkit")).unwrap(), "owner/a.b");
        assert_eq!(slug("o/.x", None).unwrap(), "o/.x");
    }

    #[test]
    fn replace_matches_mixed_line_endings() {
        // A CRLF start (the web editor) with an LF tail (an API edit).
        let body = "a\r\nb\r\nc\nd\n";
        let replace = |old: &str, new: &str| replace_in(body, old, new, 1, "--replace");
        assert_eq!(replace("b\nc", "x\ny").unwrap(), "a\r\nx\r\ny\nd\n");
        assert_eq!(replace("c\r\nd", "x\ny").unwrap(), "a\r\nb\r\nx\ny\n");
        assert!(replace("b\nd", "x").is_err());
    }

    #[test]
    fn login_hosts_handles_spaces_in_login_name() {
        let json = r#"[
            {"name":"my gitea server","url":"https://gitea.example.com","ssh_host":"192.0.2.10:2222","user":"alice","default":true},
            {"name":"ipv6 login","url":"https://[2001:db8::1]:3000","ssh_host":"2001:db8::2","user":"bob","default":false},
            {"name":"no ssh","url":"https://git.acme.test","ssh_host":"","user":"carol","default":false}
        ]"#;
        let mut hosts = login_hosts(json);
        hosts.sort();
        assert_eq!(
            hosts,
            vec!["192.0.2.10", "2001:db8::1", "2001:db8::2", "git.acme.test", "gitea.example.com"]
        );

        let tsv = "Name\tURL\tSSHHost\tUser\tDefault\nmy gitea server\thttps://gitea.example.com\t192.0.2.10:2222\talice\ttrue\n";
        assert_eq!(login_hosts(tsv), vec!["gitea.example.com", "192.0.2.10"]);

        let simple = "my gitea server https://gitea.example.com 192.0.2.10:2222 alice true\n\
                      another space name https://git.acme.test  bob false\n";
        assert_eq!(login_hosts(simple), vec!["gitea.example.com", "192.0.2.10", "git.acme.test"]);

        assert!(login_hosts("null").is_empty());
        assert!(login_hosts("[]").is_empty());
    }

    #[test]
    fn resolve_hosts_falls_back_to_origin_without_tea() {
        // Without tea logins, a self-hosted origin serves as fallback.
        assert_eq!(
            resolve_hosts(vec![], vec!["gitea-ssh".into(), "gitea.example.com".into()]),
            vec!["gitea-ssh", "gitea.example.com"]
        );
        // Without tea logins, GitHub/GitLab/Bitbucket/Azure origins still add nothing.
        assert!(resolve_hosts(vec![], vec!["github.com".into()]).is_empty());
        assert!(resolve_hosts(vec![], vec!["ssh.github.com".into()]).is_empty());
        assert!(resolve_hosts(vec![], vec!["gitlab.com".into()]).is_empty());
        assert!(resolve_hosts(vec![], vec!["bitbucket.org".into()]).is_empty());
        assert!(resolve_hosts(vec![], vec!["dev.azure.com".into()]).is_empty());
        // With tea logins, an unrelated origin adds nothing; a matching alias adds itself.
        assert_eq!(
            resolve_hosts(vec!["gitea.example.com".into()], vec!["github.com".into()]),
            vec!["gitea.example.com"]
        );
        assert_eq!(
            resolve_hosts(vec!["192.0.2.10".into()], vec!["gitea-ssh".into(), "192.0.2.10".into()]),
            vec!["192.0.2.10", "gitea-ssh"]
        );
    }
}
