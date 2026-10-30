//! `kit init NAME`: a new project in `~/dev/NAME` with a private Gitea repository as its origin,
//! a first commit of AGENTS.md, CLAUDE.md, .gitignore and kit.toml, and its line in the Claude
//! launchers' project list. Every step skips what is already there, so a rerun finishes a run
//! that stopped halfway and also covers a folder with files and no origin. Everything that
//! could refuse is checked before the first write.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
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
}

/// The launchers' project list, one name per line.
const LAUNCHERS: &str = ".local/share/claude-launchers/projects";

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

    // Gitea: the owner is the login of tea's selfhost user.
    let mut repo = Repo::new(name.to_owned(), home.clone())?;
    let user = repo.get("user")?;
    let owner = user["login"].as_str().context("GET user: no login")?.to_owned();
    repo.slug = format!("{owner}/{name}");
    let endpoint = format!("repos/{owner}/{name}");
    let remote = repo.lookup(&endpoint)?;
    if let Some(remote) = &remote {
        local.check_remote(&repo, remote)?;
    } else if let Some(origin) = &local.origin {
        let dir = dir.display();
        return Err(usage(format!("{dir}: origin {origin}, but Gitea has no {owner}/{name}")));
    }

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
    let mut commit: Vec<&str> = Vec::new();
    for file in FILES {
        let path = dir.join(file);
        let text = match file {
            "AGENTS.md" => agents(name),
            "CLAUDE.md" => "@AGENTS.md\n".to_owned(),
            "kit.toml" => KIT_TOML.to_owned(),
            _ => IGNORED.iter().map(|line| format!("{line}\n")).collect(),
        };
        if !path.exists() {
            fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
            steps.add("created", file);
            commit.push(file);
        } else if file == ".gitignore" {
            let added = ignore(&path)?;
            match added.is_empty() {
                true => steps.add("exists", file),
                false => {
                    steps.add("added", format!("{file}: {}", added.join(" ")));
                    commit.push(file);
                }
            }
        } else {
            steps.add("exists", file);
        }
    }
    // A file a run before wrote and did not commit is still untracked.
    for file in FILES {
        let tracked = git(&dir, &["ls-files", "--error-unmatch", "--", file]).is_ok();
        if !tracked && !commit.contains(&file) && dir.join(file).is_file() {
            commit.push(file);
        }
    }
    if !commit.is_empty() {
        let mut add = vec!["add", "--"];
        add.extend(&commit);
        git(&dir, &add)?;
        let mut staged = vec!["diff", "--cached", "--name-only", "--"];
        staged.extend(&commit);
        if !git(&dir, &staged)?.is_empty() {
            let message = format!("Start {name}: AGENTS.md, CLAUDE.md, .gitignore, kit.toml");
            let mut command = vec!["commit", "-q", "-m", &message, "--"];
            command.extend(&commit);
            git(&dir, &command)?;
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
    git(&dir, &["push", "-q", "-u", "origin", "main"])?;
    steps.add("pushed", format!("main {}", git(&dir, &["rev-parse", "main"])?));

    let launchers = home.join(LAUNCHERS);
    match launcher(&launchers, name)? {
        true => steps.add("added", format!("{name} to {}", launchers.display())),
        false => steps.add("exists", format!("{name} in {}", launchers.display())),
    }
    if ctx.json {
        print_json(&steps.done)?;
    }
    Ok(())
}

/// Exits 2 on a name Gitea would refuse or git could take for an option.
fn check_name(name: &str) -> Result<()> {
    let reserved = [".git", ".wiki", ".rss", ".atom"].iter().any(|end| name.ends_with(end));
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
    origin: Option<String>,
}

impl Local {
    /// Reads `dir`, exiting 2 when it is a file, lies inside another repository, or is a
    /// repository on a branch other than main.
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
        let git = match top {
            None => false,
            Some(top) if exists && fs::canonicalize(dir).is_ok_and(|dir| dir == top) => true,
            Some(top) => {
                let top = top.display();
                return Err(usage(format!("{shown}: inside the repository {top}")));
            }
        };
        let mut origin = None;
        if git {
            let head = git_ok(dir, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
            if head != "refs/heads/main" {
                let head = head.strip_prefix("refs/heads/").unwrap_or("a detached HEAD");
                return Err(usage(format!("{shown}: on {head}; kit init commits to main")));
            }
            origin = git_ok(dir, &["remote", "get-url", "origin"]);
        }
        Ok(Local { dir: dir.to_owned(), exists, git, origin })
    }

    /// Exits 2 when the Gitea repository `remote` has commits local main lacks, or origin
    /// points elsewhere.
    fn check_remote(&self, repo: &Repo, remote: &Value) -> Result<()> {
        let shown = self.dir.display();
        let slug = &repo.slug;
        if let Some(origin) = &self.origin {
            let urls = [&remote["ssh_url"], &remote["clone_url"]];
            if !urls.iter().any(|url| url.as_str() == Some(origin)) {
                return Err(usage(format!("{shown}: origin {origin} is not {slug}")));
            }
        }
        if remote["empty"].as_bool() == Some(false) {
            let branch = remote["default_branch"].as_str().unwrap_or("main");
            let head = repo.get(&format!("repos/{slug}/branches/{branch}"))?;
            let sha = head["commit"]["id"].as_str().context("the branch has no commit")?;
            let has = self.git
                && git_ok(&self.dir, &["merge-base", "--is-ancestor", sha, "refs/heads/main"])
                    .is_some();
            if !has {
                return Err(usage(format!(
                    "{slug} already has commits that {shown} lacks ({branch} at {sha}): \
                     clone it instead"
                )));
            }
        }
        Ok(())
    }
}

/// The output of a git command, or None when it fails.
fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args).ok()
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
         dev servers, test stages and deploys use `kit` (owner/toolkit, docs/commands.md); \
         its settings are in kit.toml.\n"
    )
}

const KIT_TOML: &str = "# Settings of kit, the shared dev CLI (owner/toolkit, docs/commands.md).\n\
# No [dev] yet: kit dev start guesses the server from package.json or index.html.\n";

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
