//! `kit init NAME`: a new project in `~/dev/NAME` with a private Gitea repository as its origin,
//! a first commit of AGENTS.md, CLAUDE.md, .gitignore and kit.toml, and the push. The machine
//! settings' `[init]` may add the project's line in a launchers' list and the project on a dev
//! server: a clone there and Claude Code's trust of it (`remote`). Every step skips what is
//! already there, so a rerun finishes a run that stopped halfway and also covers a folder with
//! files and no origin. A project whose origin is already Gitea's repository with commits keeps
//! its git as it is: a rerun only adds what the `[init]` steps lack. Everything that could
//! refuse is checked before the first write.

mod remote;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::Ctx;
use crate::gitea::{Repo, git, name_part};
use crate::output::{Fail, print_json, usage};
use crate::project::{absolute, home};

#[derive(clap::Args)]
pub struct Args {
    /// The repository's name: ASCII letters, digits, `-`, `_` and `.`.
    name: String,
    /// The project folder; `~/dev/NAME` by default.
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Make the Gitea repository public; it is private by default.
    #[arg(long)]
    public: bool,
    /// Skip the steps of the machine settings' `[init] remote` and `trust`: the clone on the
    /// dev server and Claude Code's trust of the folder.
    #[arg(long, alias = "no-box")]
    no_remote: bool,
}

/// The four files of the first commit, in the order they are written.
const FILES: [&str; 4] = ["AGENTS.md", "CLAUDE.md", "kit.toml", ".gitignore"];

/// The lines `.gitignore` gets when it lacks them.
const IGNORED: [&str; 2] = [".claude/", "runtime/"];

#[derive(Serialize)]
struct Step {
    action: &'static str,
    what: String,
}

/// The steps done so far: printed one line each as they happen, or as JSON at the end.
struct Steps {
    json: bool,
    done: Vec<Step>,
}

impl Steps {
    fn add(&mut self, action: &'static str, what: impl Into<String>) {
        let step = Step { action, what: what.into() };
        if !self.json {
            println!("{} {}", step.action, step.what);
        }
        self.done.push(step);
    }
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let name = args.name.as_str();
    check_name(name)?;
    let home = home()?;
    let dir = match &args.dir {
        Some(dir) => {
            absolute(&std::env::current_dir().context("reading the current dir")?.join(dir))
        }
        None => home.join("dev").join(name),
    };
    let local = Local::read(&dir)?;
    let init = &crate::machine::settings()?.init;

    // Gitea: the owner is the user of the tea login kit calls with. tea reads a `--repo` value that
    // names a folder as a local repository, and with no value the repository around its cwd,
    // so the first call names none and runs in /.
    let mut repo = Repo::new(String::new(), PathBuf::from("/"))?;
    let user = repo.get("user")?;
    let owner = user["login"].as_str().context("GET user: no login")?.to_owned();
    repo.slug = format!("{owner}/{name}");
    let endpoint = format!("repos/{owner}/{name}");
    let remote = repo.lookup(&endpoint)?;
    // The default branch and its head, when Gitea's repository has commits.
    let head = match &remote {
        Some(remote) if remote["empty"].as_bool() == Some(false) => {
            let branch = remote["default_branch"].as_str().unwrap_or("main").to_owned();
            let answer = repo.get(&format!("repos/{owner}/{name}/branches/{branch}"))?;
            let sha = answer["commit"]["id"].as_str().context("the branch has no commit")?;
            Some((branch, sha.to_owned()))
        }
        _ => None,
    };
    // A project whose origin is Gitea's repository with commits is published: its branch, its
    // files and its commits stay as they are. A run that stopped before its push is not: what
    // Gitea lacks is only its own commit.
    let published = match &remote {
        Some(remote) => {
            local.check_origin(&repo, remote)?;
            local.origin.is_some()
                && head.as_ref().is_some_and(|(_, sha)| !local.only_start_ahead(name, sha))
        }
        None => {
            if let Some(origin) = &local.origin {
                let dir = dir.display();
                return Err(usage(format!(
                    "{dir}: origin {origin}, but Gitea has no {owner}/{name}"
                )));
            }
            false
        }
    };
    if !published {
        local.check_main()?;
        if let Some((branch, sha)) = &head {
            local.check_commits(&repo.slug, branch, sha)?;
        }
    }
    // The launchers and the dev server know a project by its name, as ~/dev/NAME.
    let in_dev = real(&dir) == real(&home.join("dev").join(name));
    let launchers = init.launchers.as_deref().map(|list| match list.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(list),
    });
    if let Some(launchers) = launchers.as_ref().filter(|list| in_dev && list.is_dir()) {
        let shown = launchers.display();
        return Err(usage(format!("[init] launchers {shown}: a folder, not a file")));
    }
    let mut server = remote::Remote::plan(init, args.no_remote, in_dev, name, &dir);
    server.check(name, &repo.slug, remote.as_ref())?;

    // Nothing refused: the writes.
    let mut steps = Steps { json: ctx.json, done: Vec::new() };
    let shown = dir.display().to_string();
    match local.exists {
        true => steps.add("exists", &shown),
        false => {
            fs::create_dir_all(&dir).with_context(|| format!("creating {shown}"))?;
            steps.add("created", &shown);
        }
    }
    match local.git {
        true => steps.add("exists", "git repository"),
        false => {
            git(&dir, &["init", "-q", "-b", "main"])?;
            steps.add("created", "git repository, branch main");
        }
    }
    // A file git ignores is no project file, and `git add` would refuse it on every rerun.
    // check-ignore does not report a file in the index.
    let files: &[&str] = if published { &[] } else { &FILES };
    let (ignored, kept): (Vec<&str>, Vec<&str>) =
        files.iter().partition(|file| git(&dir, &["check-ignore", "-q", "--", file]).is_ok());
    for file in ignored {
        steps.add("skipped", format!("{file}: ignored by git"));
    }
    // What this run wrote, and a file HEAD lacks (one a run before wrote, or the folder had),
    // get added; a file in HEAD with edits of the user's does not.
    let mut add: Vec<&str> = Vec::new();
    for &file in &kept {
        let path = dir.join(file);
        let text = match file {
            "AGENTS.md" => agents(name),
            "CLAUDE.md" => "@AGENTS.md\n".to_owned(),
            "kit.toml" => kit_toml(),
            _ => IGNORED.iter().map(|line| format!("{line}\n")).collect(),
        };
        if !path.exists() {
            fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
            steps.add("created", file);
            add.push(file);
        } else if file == ".gitignore" {
            let added = ignore(&path)?;
            match added.is_empty() {
                true => steps.add("exists", file),
                false => {
                    steps.add("added", format!("{file}: {}", added.join(" ")));
                    add.push(file);
                }
            }
        } else {
            steps.add("exists", file);
        }
        if !add.contains(&file) && path.is_file() && !in_head(&dir, file) {
            add.push(file);
        }
    }
    if !add.is_empty() {
        git(&dir, &[&["add", "--"], &add[..]].concat())?;
    }
    // The commit holds the kit files whose staged content differs from HEAD (on an unborn HEAD,
    // all staged ones), so one a failed commit left staged goes in too, and no other file.
    if !kept.is_empty() {
        let staged = git(&dir, &[&["diff", "--cached", "--name-only", "--"], &kept[..]].concat())?;
        let staged: Vec<&str> = staged.lines().collect();
        if !staged.is_empty() {
            let message = format!("Start {name}: {}", staged.join(", "));
            git(&dir, &[&["commit", "-q", "-m", &message, "--"], &staged[..]].concat())?;
            steps.add("committed", git(&dir, &["rev-parse", "HEAD"])?);
        }
    }

    let remote = match remote {
        Some(remote) => {
            steps.add("exists", url(&remote, &repo.slug));
            remote
        }
        None => {
            let body = json!({ "name": name, "private": !args.public });
            let created = repo.send("POST", "user/repos", &body)?;
            steps.add("created", url(&created, &repo.slug));
            created
        }
    };
    let ssh_url = remote["ssh_url"].as_str().context("the repository has no ssh_url")?;
    match &local.origin {
        Some(origin) => steps.add("exists", format!("origin {origin}")),
        None => {
            git(&dir, &["remote", "add", "origin", ssh_url])?;
            steps.add("added", format!("origin {ssh_url}"));
        }
    }
    if published {
        let slug = &repo.slug;
        steps.add("skipped", format!("kit files, commit and push: {slug} has commits already"));
    } else {
        git(&dir, &["push", "-q", "-u", "origin", "main"])?;
        steps.add("pushed", format!("main {}", git(&dir, &["rev-parse", "main"])?));
    }

    // A launcher step that fails is a `failed` line, and the steps on the server still run.
    let mut failed_here = false;
    if let Some(launchers) = &launchers {
        let shown = launchers.display();
        if !in_dev {
            steps.add(
                "skipped",
                format!(
                    "{name} in {shown}: the launchers open a name as ~/dev/{name}, not {}",
                    dir.display()
                ),
            );
        } else {
            match launcher(launchers, name) {
                Ok(true) => steps.add("added", format!("{name} to {shown}")),
                Ok(false) => steps.add("exists", format!("{name} in {shown}")),
                Err(error) => {
                    steps.add("failed", format!("{name} in {shown}: {error:#}"));
                    failed_here = true;
                }
            }
        }
    }
    let place = server.place();
    let before = steps.done.len();
    server.run(&mut steps, &home, name, &dir, ssh_url)?;
    if ctx.json {
        print_json(&steps.done)?;
    }
    let failed_there = steps.done[before..].iter().any(|step| step.action == "failed");
    let place = match (failed_here, failed_there) {
        (true, true) if place != "this machine" => format!("this machine and on {place}"),
        (true, _) => "this machine".to_owned(),
        (false, true) => place,
        (false, false) => return Ok(()),
    };
    bail!("a step on {place} failed; once its cause is gone, kit init {name} does the rest")
}

/// `dir` through symlinks: its nearest existing ancestor resolved, with the rest of the path.
fn real(dir: &Path) -> PathBuf {
    for base in dir.ancestors() {
        if let (Ok(real), Ok(rest)) = (fs::canonicalize(base), dir.strip_prefix(base)) {
            return real.join(rest);
        }
    }
    dir.to_owned()
}

/// Exits 2 on a name Gitea would refuse or git could take for an option.
fn check_name(name: &str) -> Result<()> {
    // Gitea lowercases a name before it checks the endings.
    let lower = name.to_ascii_lowercase();
    let reserved = [".git", ".wiki", ".rss", ".atom"].iter().any(|end| lower.ends_with(end));
    if !name_part(name) || name.starts_with(['-', '.']) || reserved || name.len() > 100 {
        return Err(usage(format!(
            "{name:?}: a name is up to 100 ASCII letters, digits, '-', '_' and '.', starts with \
             a letter, digit or '_', and does not end with .git, .wiki, .rss or .atom"
        )));
    }
    Ok(())
}

/// What the project folder already holds.
struct Local {
    dir: PathBuf,
    exists: bool,
    /// The folder is the top of a git repository.
    git: bool,
    /// The repository's HEAD, `refs/heads/BRANCH`, or empty when it is detached.
    head: String,
    origin: Option<String>,
}

impl Local {
    /// Reads `dir`, exiting 2 when it is a file or lies inside another repository.
    fn read(dir: &Path) -> Result<Local> {
        let shown = dir.display();
        let exists = dir.exists();
        if exists && !dir.is_dir() {
            return Err(usage(format!("{shown}: not a folder")));
        }
        // The repository around the folder, or around its nearest existing parent.
        let around = dir.ancestors().find(|dir| dir.is_dir()).unwrap_or(Path::new("/"));
        let top = match git(around, &["rev-parse", "--show-toplevel"]) {
            Ok(top) => Some(PathBuf::from(top)),
            Err(error) if error.downcast_ref::<Fail>().is_some() => return Err(error),
            Err(_) => None,
        };
        let is_repo = match top {
            None => false,
            Some(top) if exists && fs::canonicalize(dir).is_ok_and(|dir| dir == top) => true,
            Some(top) => {
                let top = top.display();
                return Err(usage(format!("{shown}: inside the repository {top}")));
            }
        };
        let (mut head, mut origin) = (String::new(), None);
        if is_repo {
            head = git(dir, &["symbolic-ref", "-q", "HEAD"]).ok().unwrap_or_default();
            origin = git(dir, &["remote", "get-url", "origin"]).ok();
        }
        Ok(Local { dir: dir.to_owned(), exists, git: is_repo, head, origin })
    }

    /// Exits 2 when the folder is a repository on a branch other than main.
    fn check_main(&self) -> Result<()> {
        if self.git && self.head != "refs/heads/main" {
            let head = self.head.strip_prefix("refs/heads/").unwrap_or("a detached HEAD");
            let shown = self.dir.display();
            return Err(usage(format!("{shown}: on {head}; kit init commits to main")));
        }
        Ok(())
    }

    /// Exits 2 when origin is not the Gitea repository `remote`.
    fn check_origin(&self, repo: &Repo, remote: &Value) -> Result<()> {
        match &self.origin {
            Some(origin)
                if !same_repo(origin, &repo.slug, remote, |user, host| {
                    ssh_target(&ssh_arg(user, host))
                }) =>
            {
                let (shown, slug) = (self.dir.display(), &repo.slug);
                Err(usage(format!("{shown}: origin {origin} is not Gitea's {slug}")))
            }
            _ => Ok(()),
        }
    }

    /// Exits 2 when Gitea's `branch` at `sha` has commits local main lacks.
    fn check_commits(&self, slug: &str, branch: &str, sha: &str) -> Result<()> {
        let has = self.git
            && git(&self.dir, &["merge-base", "--is-ancestor", sha, "refs/heads/main"]).is_ok();
        if !has {
            let shown = self.dir.display();
            return Err(usage(format!(
                "{slug} already has commits that {shown} lacks ({branch} at {sha}): clone it \
                 instead, and kit init on the clone adds only the steps of [init]"
            )));
        }
        Ok(())
    }

    /// Local main is ahead of Gitea's head `sha` by kit init's own `Start NAME:` commits alone,
    /// so a run stopped before its push; false when git does not know `sha`.
    fn only_start_ahead(&self, name: &str, sha: &str) -> bool {
        let range = format!("{sha}..refs/heads/main");
        let start = format!("Start {name}: ");
        git(&self.dir, &["log", "--format=%s", &range])
            .is_ok_and(|log| !log.is_empty() && log.lines().all(|line| line.starts_with(&start)))
    }
}

/// The default ssh port.
const SSH_PORT: &str = "22";

/// `origin` is a URL of Gitea's repository `slug`, which Gitea answered with as `remote`: the
/// same slug and host, since one repository has many URLs: scp-like or ssh:// (also git+ssh://
/// and ssh+git://), with or without .git, http or https, and an ssh alias of Gitea's host.
/// Other schemes (git://, file://) match nothing. An http(s) origin compares its host alone,
/// since a reverse proxy may serve either scheme.
///
/// For an ssh origin `resolve` takes the URL's user and host and gives the hostname and port
/// ssh's config has for them (see `parse_g`). The port, compared as a number, is the URL's own,
/// else the config's, and Gitea's is `ssh_url`'s, else 22. When `resolve` has no answer, the
/// origin's own host must be one of Gitea's and its explicit port, if any, Gitea's.
fn same_repo(
    origin: &str,
    slug: &str,
    remote: &Value,
    resolve: impl Fn(Option<&str>, &str) -> Option<(String, String)>,
) -> bool {
    if !crate::project::slug(origin).is_some_and(|origin| origin.eq_ignore_ascii_case(slug)) {
        return false;
    }
    let hosts: Vec<String> = [&remote["ssh_url"], &remote["clone_url"]]
        .into_iter()
        .filter_map(|url| url_host(url.as_str()?))
        .collect();
    let Some(host) = url_host(origin) else { return false };
    let kind = scheme(origin);
    if !is_ssh(&kind) {
        return matches!(kind.as_str(), "http" | "https") && hosts.contains(&host);
    }
    let gitea = remote["ssh_url"].as_str().and_then(url_port);
    let gitea = port_number(gitea.as_deref().unwrap_or(SSH_PORT));
    let explicit = url_port(origin);
    match resolve(url_user(origin).as_deref(), &host) {
        Some((name, config_port)) => {
            let port = port_number(explicit.as_deref().unwrap_or(&config_port));
            hosts.contains(&name) && port.is_some() && port == gitea
        }
        None => hosts.contains(&host) && explicit.is_none_or(|port| port_number(&port) == gitea),
    }
}

/// A port as a number; None when it is not one.
fn port_number(port: &str) -> Option<u16> {
    port.parse().ok()
}

/// The lowercased scheme of a git URL; an scp-like one is ssh.
fn scheme(url: &str) -> String {
    url.split_once("://").map_or("ssh".to_owned(), |(scheme, _)| scheme.to_ascii_lowercase())
}

/// The schemes git speaks ssh with.
fn is_ssh(scheme: &str) -> bool {
    matches!(scheme, "ssh" | "git+ssh" | "ssh+git")
}

/// What `ssh -G` takes for a URL's user and host, as git's ssh would get it.
fn ssh_arg(user: Option<&str>, host: &str) -> String {
    user.map_or(host.to_owned(), |user| format!("{user}@{host}"))
}

/// `file` is in HEAD's tree; false on an unborn HEAD.
fn in_head(dir: &Path, file: &str) -> bool {
    git(dir, &["cat-file", "-e", &format!("HEAD:{file}")]).is_ok()
}

/// The `user@host:port` part of a git URL: `scheme://user@host:port/path` or scp-like
/// `user@host:path`.
fn authority(url: &str) -> Option<&str> {
    match url.split_once("://") {
        Some((_, rest)) => rest.split('/').next(),
        None => Some(url.split_once(':')?.0),
    }
}

/// The user of a git URL, if it names one.
fn url_user(url: &str) -> Option<String> {
    let (user, _) = authority(url)?.rsplit_once('@')?;
    (!user.is_empty()).then(|| user.to_owned())
}

/// The host of a git URL, lowercased.
pub(crate) fn url_host(url: &str) -> Option<String> {
    let authority = authority(url)?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(ip) => ip.split(']').next()?,
        None => host.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The explicit port of a `scheme://user@host:port/path` URL.
fn url_port(url: &str) -> Option<String> {
    let authority = url.split_once("://")?.1.split('/').next()?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let port = host.rsplit_once(':')?.1;
    (!port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())).then(|| port.to_owned())
}

/// The hostname (lowercased) and port from the lines of `ssh -G HOST`, which connects nowhere:
/// the address behind an alias like gitea-ssh. The port is 22 when no line has one.
fn parse_g(text: &str) -> Option<(String, String)> {
    let field = |key: &str| text.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(' '));
    let name = field("hostname")?.trim().to_ascii_lowercase();
    let port = field("port").map_or(SSH_PORT, str::trim);
    Some((name, port.to_owned()))
}

/// `parse_g` of `ssh -G TARGET` on this machine, TARGET being `host` or `user@host`.
fn ssh_target(target: &str) -> Option<(String, String)> {
    if !crate::ssh::host_name(target) {
        return None;
    }
    let output = std::process::Command::new("ssh")
        .args(["-G", "--", target])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_g(&String::from_utf8_lossy(&output.stdout))
}

/// The names of a git URL's host, lowercased: its own, and for an ssh URL the hostname
/// `ssh -G` gives it, the address behind an alias like gitea-ssh.
pub(crate) fn origin_hosts(origin: &str) -> Vec<String> {
    let Some(host) = url_host(origin) else { return Vec::new() };
    let mut hosts = vec![host.clone()];
    if is_ssh(&scheme(origin)) {
        let resolved = ssh_target(&ssh_arg(url_user(origin).as_deref(), &host));
        hosts.extend(resolved.map(|(name, _)| name).filter(|name| *name != host));
    }
    hosts
}

/// The web URL of a repository Gitea answered with.
fn url(remote: &Value, slug: &str) -> String {
    match remote["html_url"].as_str() {
        Some(url) => format!("{slug} {url}"),
        None => slug.to_owned(),
    }
}

fn agents(name: &str) -> String {
    format!(
        "# {name}\n\nCodex and Claude Code both read this file on top of their global \
         instructions.\n\nFor screenshots, layout, images, Gitea PRs and issues, task worktrees, \
         dev servers, test stages and deploys use `kit` (`kit skill`); \
         its settings are in kit.toml.\n"
    )
}

fn kit_toml() -> String {
    "# Settings of kit, the shared dev CLI (`kit skill`).\n# No [dev] yet: kit dev start guesses \
     the server from package.json or index.html.\n"
        .to_owned()
}

/// Appends the lines of `IGNORED` that `.gitignore` lacks, with or without their slashes, and
/// returns them.
fn ignore(path: &Path) -> Result<Vec<&'static str>> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let bare = |line: &str| line.trim().trim_matches('/').to_owned();
    let have: Vec<String> = text.lines().map(bare).collect();
    let missing: Vec<&str> =
        IGNORED.into_iter().filter(|line| !have.contains(&bare(line))).collect();
    if !missing.is_empty() {
        let mut add = String::new();
        if !text.is_empty() && !text.ends_with('\n') {
            add.push('\n');
        }
        for line in &missing {
            add.push_str(line);
            add.push('\n');
        }
        append(path, &add)?;
    }
    Ok(missing)
}

/// Appends `name` to the launchers' list unless a line holds it; true when it did.
fn launcher(path: &Path, name: &str) -> Result<bool> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    if text.lines().any(|line| line.trim() == name) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let newline = if !text.is_empty() && !text.ends_with('\n') { "\n" } else { "" };
    append(path, &format!("{newline}{name}\n"))?;
    Ok(true)
}

fn append(path: &Path, text: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file whose commit failed after `git add` sits in the index only, and a rerun still
    /// commits it.
    #[test]
    fn staged_file_is_not_in_head() {
        let dir = std::env::temp_dir().join(format!("kit-init-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        fs::write(dir.join("AGENTS.md"), "# test\n").unwrap();
        git(&dir, &["add", "--", "AGENTS.md"]).unwrap();
        assert!(!in_head(&dir, "AGENTS.md"));
        let commit = [
            "-c",
            "user.name=kit",
            "-c",
            "user.email=kit@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "start",
        ];
        git(&dir, &commit).unwrap();
        assert!(in_head(&dir, "AGENTS.md"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
