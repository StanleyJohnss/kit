//! `kit pr`: open, update, list, show, comment on and merge pull requests on Gitea.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::body::{self, Select};
use crate::gitea::{
    self, CloseComment, CommentArgs, Done, Repo, User, comment_command, comments, fetch, git,
    git_raw, minute, read_body_file, replaced,
};
use crate::issue::State;
use crate::output::{bug, deadline, print_json, usage};
use crate::{Ctx, checks, markdown, merge};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Push the branch and open its PR, or update the open PR with the same head and base.
    #[command(alias = "create")]
    Open {
        /// The PR description.
        #[arg(long, value_name = "FILE")]
        body_file: PathBuf,
        #[arg(long, default_value = "main")]
        base: String,
        /// [default: the subject of the branch's first commit]
        #[arg(long)]
        title: Option<String>,
        /// Put the kit test results on HEAD into the body's "## Checks" section.
        #[arg(long)]
        checks: bool,
        /// Fill Gitea's PR template at origin/BASE with the body file's "## " sections.
        #[arg(long)]
        template: bool,
    },
    /// Change a PR's title, body or base, guarded by the content_version kit reads first.
    #[command(alias = "edit")]
    Update(UpdateArgs),
    /// List PRs, newest first: number, head, base, title, author and last update.
    #[command(alias = "list")]
    Ls {
        #[arg(long, value_enum, default_value_t = State::Open)]
        state: State,
        /// Only the newest N PRs.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
    },
    /// Print whether a PR is merged and mergeable, its head and base SHAs, its line counts and
    /// its URL; the files that conflict when it is open and not mergeable.
    #[command(alias = "view")]
    Show {
        /// [default: the PR of the current branch]
        number: Option<u64>,
        #[arg(long)]
        comments: bool,
        /// Print the PR's description under its line.
        #[arg(long)]
        body: bool,
        #[command(flatten)]
        select: Select,
    },
    /// Add a comment with --body or --body-file's text, or with --edit replace a comment's text.
    Comment(CommentArgs),
    /// Merge a PR at the full head SHA your checks ran on.
    Merge(MergeArgs),
    /// Close a PR without merging it, after a comment with --comment or --body.
    Close {
        number: u64,
        #[command(flatten)]
        comment: CloseComment,
    },
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
pub struct UpdateArgs {
    number: u64,
    #[arg(long, group = "change")]
    title: Option<String>,
    /// Replace the body with this file's text.
    #[arg(long, value_name = "FILE", group = "change")]
    #[arg(conflicts_with_all = ["replace", "old_file"])]
    body_file: Option<PathBuf>,
    /// Fill Gitea's PR template at origin/BASE with the body file's "## " sections.
    #[arg(long, requires = "body_file")]
    template: bool,
    /// Replace the one occurrence of OLD in the body with NEW.
    #[arg(long, num_args = 2, value_names = ["OLD", "NEW"], group = "change")]
    #[arg(action = clap::ArgAction::Set, allow_hyphen_values = true)]
    replace: Option<Vec<String>>,
    /// Replace the one occurrence of the text in this file with the text in --new-file, as
    /// --replace does; the trailing newlines of either file are dropped.
    #[arg(long, value_name = "OLD", group = "change", requires = "new_file")]
    #[arg(conflicts_with = "replace")]
    old_file: Option<PathBuf>,
    /// The text that takes the place of the one in --old-file.
    #[arg(long, value_name = "NEW", requires = "old_file")]
    new_file: Option<PathBuf>,
    /// Move the PR onto another base branch.
    #[arg(long, group = "change")]
    base: Option<String>,
    /// Put the kit test results on the PR's head into the body's "## Checks" section.
    #[arg(long, group = "change")]
    checks: bool,
    /// Merge the base into the branch on the server (Gitea's update), after the other changes.
    /// The new head is unchecked.
    #[arg(long, group = "change", conflicts_with = "checks")]
    from_base: bool,
}

#[derive(clap::Args)]
pub struct MergeArgs {
    number: u64,
    /// The full 40-character head SHA your checks ran on; never one read from the server.
    #[arg(long, value_name = "FULLSHA")]
    head: String,
    /// Merge the base into the branch first (Gitea's update), then merge that merge commit.
    #[arg(long)]
    update: bool,
    /// Wait until Gitea finds the PR mergeable and stops answering the merge "try again later".
    #[arg(long)]
    wait: bool,
    /// Seconds to wait for mergeable and retry the merge with --wait or --update.
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// The fields of a Gitea pull request kit uses.
#[derive(Deserialize, Serialize)]
pub(crate) struct Pull {
    pub(crate) number: u64,
    #[serde(default)]
    title: String,
    pub(crate) state: String,
    pub(crate) merged: bool,
    #[serde(default)]
    pub(crate) mergeable: bool,
    #[serde(default)]
    draft: bool,
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files: Option<u64>,
    html_url: String,
    #[serde(skip_serializing)]
    body: Option<String>,
    #[serde(skip_serializing)]
    content_version: Option<u64>,
    merge_base: Option<String>,
    merge_commit_sha: Option<String>,
    head: Branch,
    base: Branch,
}

impl Pull {
    /// Whether the PR is from `branch`, also after Gitea moved `ref` of a deleted branch.
    pub(crate) fn is_from(&self, branch: &str) -> bool {
        self.head.name == branch || self.head.branch() == branch
    }

    /// Whether the PR is from a branch of `repo` itself, not of a fork.
    fn is_in(&self, repo: &Repo) -> bool {
        self.head.repo.as_ref().is_some_and(|r| r.full_name.eq_ignore_ascii_case(&repo.slug))
    }

    /// How the PR ended: "merged", or its state such as "closed"; None while it is open.
    fn ended(&self) -> Option<&str> {
        if self.merged {
            Some("merged")
        } else if self.state != "open" {
            Some(&self.state)
        } else {
            None
        }
    }

    /// Exit 1 unless the PR is open.
    fn require_open(&self) -> Result<()> {
        match self.ended() {
            Some("merged") => bail!("#{} is already merged", self.number),
            Some(state) => bail!("#{} is {state}", self.number),
            None => Ok(()),
        }
    }

    /// Exit 1 for a draft (a WIP title), which Gitea never finds mergeable.
    fn require_ready(&self) -> Result<()> {
        if self.draft {
            bail!(
                "#{0} is a draft (its title starts with a WIP prefix), which Gitea does not \
                 merge: take the prefix off the title (kit pr update {0} --title TITLE)",
                self.number
            );
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct Branch {
    #[serde(rename = "ref")]
    name: String,
    /// The branch name, which stays when Gitea moves `ref` to `refs/pull/N/head` after the
    /// branch is deleted.
    #[serde(default, skip_serializing)]
    label: Option<String>,
    sha: String,
    #[serde(skip_serializing)]
    repo: Option<RepoName>,
}

impl Branch {
    /// The branch name, also after Gitea moved `ref` of a deleted branch.
    fn branch(&self) -> &str {
        self.label.as_deref().filter(|label| !label.is_empty()).unwrap_or(&self.name)
    }
}

#[derive(Deserialize)]
struct RepoName {
    full_name: String,
}

/// A PR in `kit pr ls`.
#[derive(Deserialize)]
struct Listed {
    number: u64,
    title: String,
    state: String,
    merged: bool,
    user: User,
    updated_at: String,
    html_url: String,
    head: Branch,
    base: Branch,
}

/// A line of `kit pr ls --json`.
#[derive(Serialize)]
struct Row<'a> {
    number: u64,
    title: &'a str,
    /// `open`, `closed` or `merged`.
    state: &'a str,
    head: &'a str,
    base: &'a str,
    user: &'a str,
    updated_at: &'a str,
    html_url: &'a str,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    let repo = Repo::find(ctx)?;
    match command {
        Command::Open { body_file, base, title, checks, template } => {
            open(ctx, &repo, &body_file, &base, title, checks, template)
        }
        Command::Update(args) => update(ctx, &repo, args),
        Command::Ls { state, limit } => list(ctx, &repo, state, limit),
        Command::Comment(args) => {
            comment_command(&repo, args, |repo, number| read(repo, number).map(drop))?
                .print(ctx.json)
        }
        Command::Show { number, comments: with_comments, body: with_body, select } => {
            // Sections are of the description; `--field body` needs the body too.
            let with_body =
                with_body || !select.section.is_empty() || crate::output::field_wanted("body");
            let with_comments = with_comments || crate::output::field_wanted("comments");
            let pr = match number {
                // An issue prints as `kit issue show N` would, reusing the JSON `lookup` read so
                // it makes no second Gitea request; it has a body always.
                Some(number) => match lookup(&repo, number)? {
                    Found::Pull(pr) => *pr,
                    Found::Issue(issue) => {
                        crate::issue::other_kind(ctx, number, "an issue");
                        return crate::issue::show_fetched(
                            ctx,
                            &repo,
                            issue,
                            with_comments,
                            select,
                        );
                    }
                },
                None => {
                    let branch = git(&repo.root, &["symbolic-ref", "--short", "-q", "HEAD"])
                        .map_err(|_| usage("HEAD is detached: give the PR number"))?;
                    let found = of_branch(&repo, &branch)?.ok_or_else(|| {
                        usage(format!("{branch} has no PR in {}: give the PR number", repo.slug))
                    })?;
                    // The list Gitea gives has no line counts.
                    read(&repo, found.number)?
                }
            };
            let comments = if with_comments { comments(&repo, pr.number)? } else { Vec::new() };
            let description = pr.body.as_deref().unwrap_or_default().trim_end();
            // Only a printed body needs its headings.
            let headings = if with_body { markdown::outline(description) } else { Vec::new() };
            let picks = match select.section.is_empty() {
                true => None,
                false => Some(body::pick(&headings, &select.section, &format!("#{}", pr.number))?),
            };
            let blocked = !pr.merged && pr.state == "open" && !pr.mergeable;
            let conflicts = if blocked { conflicts(&repo, &pr) } else { None };
            if ctx.json {
                let mut value = serde_json::to_value(&pr)?;
                if with_body {
                    value["body"] = pr.body.as_deref().unwrap_or_default().into();
                }
                if let Some(conflicts) = &conflicts {
                    value["conflicts"] = serde_json::to_value(conflicts)?;
                }
                if with_comments {
                    value["comments"] = serde_json::to_value(&comments)?;
                }
                if let Some(picks) = &picks {
                    value["sections"] = body::json_sections(description, &headings, picks);
                }
                return print_json(&value);
            }
            let status = match &pr.merge_commit_sha {
                Some(sha) if pr.merged => format!("merged {sha}"),
                _ if pr.merged => "merged".into(),
                _ if pr.state != "open" => pr.state.clone(),
                // Gitea reports a draft (a WIP title) not mergeable, conflicts or not.
                _ if pr.draft => match conflicts.as_deref() {
                    Some([]) => "open draft: no conflict here".into(),
                    Some(files) => format!("open draft: conflicts in {}", files.join(", ")),
                    None => "open draft".into(),
                },
                _ if pr.mergeable => "open mergeable".into(),
                _ => match conflicts.as_deref() {
                    Some([]) => {
                        "open not mergeable: no conflict here, Gitea may still be checking".into()
                    }
                    Some(files) => format!("open not mergeable: conflicts in {}", files.join(", ")),
                    None => "open not mergeable".into(),
                },
            };
            let (head, base) = (&pr.head, &pr.base);
            let size = match (pr.additions, pr.deletions, pr.changed_files) {
                (Some(added), Some(deleted), Some(files)) => {
                    let s = if files == 1 { "" } else { "s" };
                    format!("+{added} -{deleted} in {files} file{s}  ")
                }
                _ => String::new(),
            };
            let first = format!(
                "#{} {status}  head {} {}  base {} {}  {size}{}",
                pr.number,
                head.branch(),
                head.sha,
                base.name,
                base.sha,
                pr.html_url
            );
            let mut command = format!("kit pr show {}", pr.number);
            if with_comments {
                command.push_str(" --comments");
            }
            if let Some(flag) = body::project_flag(ctx) {
                command.push(' ');
                command.push_str(&flag);
            }
            let rendered: Vec<String> = comments.iter().map(gitea::Comment::rendered).collect();
            let input = body::Input {
                body: with_body.then_some(description),
                headings: &headings,
                picks: picks.as_deref(),
                comments: &rendered,
                select: &select,
                command: &command,
                whole: "--body",
            };
            body::print(&first, &input);
            Ok(())
        }
        Command::Merge(args) => merge(ctx, &repo, args),
        Command::Close { number, comment } => {
            let text = comment.text()?;
            close(&repo, number, text.as_deref())?.print(ctx.json)
        }
    }
}

/// Closes PR `number` unmerged, after a comment with `comment`; exits 2 for an issue, 1 for a
/// PR that is not open.
pub fn close(repo: &Repo, number: u64, comment: Option<&str>) -> Result<Done> {
    read(repo, number)?.require_open()?;
    let commented = comment.map(|text| gitea::comment(repo, number, text)).transpose()?;
    let url = commented.map(|commented| commented.url);
    // A state-only change needs no content_version, which would fail it after an edit of the
    // body made since the read, with the comment already posted.
    let closed = repo.send("PATCH", &path(number), &json!({ "state": "closed" }));
    let closed = closed.map_err(|error| match &url {
        Some(url) => error.context(format!(
            "closing #{number} failed and it may still be open (kit pr show {number}); {url} stays"
        )),
        None => error,
    })?;
    let pr: Pull = serde_json::from_value(closed).context("reading the pull request")?;
    Ok(Done { number, action: "closed", url: pr.html_url, detail: url })
}

/// Closes the open PR from `branch` of this repository, if there is one.
pub fn close_open(repo: &Repo, branch: &str) -> Result<Option<Done>> {
    match of_branch(repo, branch)? {
        Some(pr) if pr.state == "open" => close(repo, pr.number, None).map(Some),
        _ => Ok(None),
    }
}

/// The files that conflict when the head Gitea reports merges into its base, predicted with
/// `git merge-tree` when both commits are here; kit fetches nothing, so `pr show` stays a read.
/// None, after a warning, when kit cannot tell.
fn conflicts(repo: &Repo, pr: &Pull) -> Option<Vec<String>> {
    match predicted(repo, pr, None) {
        Ok(files) => Some(files),
        Err(why) => {
            eprintln!("kit: warning: {why}");
            None
        }
    }
}

fn has_commit(root: &Path, sha: &str) -> bool {
    git(root, &["cat-file", "-e", &format!("{sha}^{{commit}}")]).is_ok()
}

/// The prediction of `conflicts`, or the reason there is none; `failed` is why a fetch for the
/// missing commits failed.
fn predicted(repo: &Repo, pr: &Pull, failed: Option<&str>) -> Result<Vec<String>, String> {
    let (root, head, base) = (&repo.root, &pr.head.sha, &pr.base.sha);
    if !has_commit(root, head) || !has_commit(root, base) {
        return Err(match failed {
            Some(why) => format!("{why}; run `git fetch origin` to see which files conflict"),
            None => "run `git fetch origin` to see which files conflict".into(),
        });
    }
    match merge::predict(root, base, head) {
        Ok(Ok(prediction)) => Ok(prediction.conflicts),
        Ok(Err(error)) => Err(format!("cannot predict the merge of #{}: {error}", pr.number)),
        Err(error) => Err(format!("cannot predict the merge of #{}: {error:#}", pr.number)),
    }
}

fn path(number: u64) -> String {
    format!("repos/{{owner}}/{{repo}}/pulls/{number}")
}

/// What `lookup` found at a number: a pull request, or an issue with its already-fetched JSON.
enum Found {
    Pull(Box<Pull>),
    Issue(Value),
}

/// PR `number`; exit 2 when it is an issue, as `kit issue` exits 2 on a PR.
fn read(repo: &Repo, number: u64) -> Result<Pull> {
    match lookup(repo, number)? {
        Found::Pull(pr) => Ok(*pr),
        Found::Issue(_) => Err(usage(format!("#{number} is an issue; use kit issue"))),
    }
}

/// PR `number`, or `Found::Issue` with the already-fetched issue JSON when it is an issue.
fn lookup(repo: &Repo, number: u64) -> Result<Found> {
    let value = match repo.get(&path(number)) {
        Ok(value) => value,
        Err(error) if error.to_string().contains(": 404 ") => {
            let issue = repo.get(&format!("repos/{{owner}}/{{repo}}/issues/{number}"));
            if let Ok(issue) = issue
                && issue["pull_request"].is_null()
            {
                return Ok(Found::Issue(issue));
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let pr: Pull = serde_json::from_value(value).context("reading the pull request")?;
    Ok(Found::Pull(Box::new(pr)))
}

/// Sends a change to a PR with the content_version it was read at, so a concurrent edit fails
/// instead of being overwritten.
fn patch(repo: &Repo, pr: &Pull, mut change: Value) -> Result<Pull> {
    if let Some(version) = pr.content_version {
        change["content_version"] = version.into();
    }
    serde_json::from_value(repo.send("PATCH", &path(pr.number), &change)?)
        .context("reading the pull request")
}

#[derive(Serialize)]
struct Opened {
    number: u64,
    action: &'static str,
    url: String,
    head_sha: String,
}

/// `body` with a new "## Checks" section from `runs`, this machine's kit test runs, on `sha`,
/// for the stages the PR's `diff` needs, with the passes on its code or carried to it.
fn with_checks(
    root: &Path,
    runs: &[checks::Run],
    body: &str,
    sha: &str,
    diff: Option<&checks::Diff>,
) -> String {
    let code = checks::Code::of(root, sha);
    checks::put_section(body, &checks::section(runs, sha, &code, diff))
}

/// What `head` changes against `remote_base` (see `pr_files`), with the projects at `head`.
fn pr_diff(root: &Path, remote_base: Result<String>, head: &str) -> Option<checks::Diff> {
    let files = pr_files(root, remote_base, head)?;
    Some(checks::Diff { files, projects: head_projects(root, head) })
}

/// The projects at `head`: the folders of its tracked kit.toml files, the root only with its
/// own, each with whether it has `[test.NAME]` stages (a kit.toml kit cannot read counts as
/// having them). Empty when git cannot list them, so a file falls in no project.
fn head_projects(root: &Path, head: &str) -> Vec<checks::HeadProject> {
    let Ok(tree) = git_raw(root, &["ls-tree", "-r", "--name-only", "-z", head]) else {
        return Vec::new();
    };
    let tomls = tree.split('\0').filter(|path| *path == "kit.toml" || path.ends_with("/kit.toml"));
    let project = |path: &str| {
        let folder = path.strip_suffix("kit.toml").unwrap_or_default().trim_end_matches('/');
        let text = git_raw(root, &["show", &format!("{head}:{path}")]);
        let table = text.ok().and_then(|text| toml::from_str::<toml::Table>(&text).ok());
        let tested = table.is_none_or(|table| {
            table.get("test").and_then(|test| test.as_table()).is_some_and(|test| !test.is_empty())
        });
        checks::HeadProject { folder: folder.to_owned(), tested }
    };
    tomls.map(project).collect()
}

/// The files `head` changes since its merge base with `remote_base`, the fetched base,
/// relative to the repository root, both names of a rename. None, after a warning that says
/// why, when the fetch failed or git cannot tell, so every stage `kit test --all` runs counts.
fn pr_files(root: &Path, remote_base: Result<String>, head: &str) -> Option<Vec<String>> {
    let list = remote_base.and_then(|remote_base| {
        let base = git(root, &["merge-base", &remote_base, head])?;
        git_raw(root, &["diff", "--name-only", "--no-relative", "--no-renames", "-z", &base, head])
    });
    match list {
        Ok(list) => {
            Some(list.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect())
        }
        Err(error) => {
            eprintln!("kit: warning: cannot list the PR's files: {error:#}; every stage counts");
            None
        }
    }
}

fn open(
    ctx: &Ctx,
    repo: &Repo,
    body_file: &Path,
    base: &str,
    title: Option<String>,
    with_checks_section: bool,
    with_template: bool,
) -> Result<()> {
    // A blank file would wipe the body of a PR already open, as `pr update` refuses.
    let mut body = read_body_file(body_file)?;
    let root = &repo.root;
    let branch = git(root, &["symbolic-ref", "--short", "-q", "HEAD"])
        .map_err(|_| usage("HEAD is detached: check out the task branch"))?;
    if branch == base {
        return Err(usage(format!("{branch} is the base: check out the task branch")));
    }
    // The default branch moves only through merges, whatever --base names.
    let settings = repo.get("repos/{owner}/{repo}")?;
    if settings["default_branch"].as_str() == Some(branch.as_str()) {
        return Err(usage(format!("{branch} is the default branch: check out the task branch")));
    }
    let remote_base = fetch(root, base)?;
    let subjects =
        git(root, &["log", "--reverse", "--format=%s", &format!("{remote_base}..HEAD")])?;
    let Some(first) = subjects.lines().next() else {
        return Err(usage(format!("{branch} has no commits ahead of origin/{base}")));
    };
    // An open PR keeps its title unless --title gives one.
    let new_title = title.clone();
    let title = title.unwrap_or_else(|| first.to_owned());
    let head_sha = git(root, &["rev-parse", "HEAD"])?;
    if with_template {
        body = fill_template(root, &remote_base, base, body_file, &body, with_checks_section)?;
    } else if let Err(error) =
        warn_unfilled(root, &remote_base, body_file, &body, with_checks_section)
    {
        // Only advice: a template kit cannot read does not stop the PR.
        eprintln!("kit: warning: cannot read the PR template: {error:#}");
    }
    // Before the push, so records kit cannot read stop it before anything changes.
    if with_checks_section {
        let diff = pr_diff(root, Ok(remote_base.clone()), &head_sha);
        body = with_checks(root, &checks::load(root)?, &body, &head_sha, diff.as_ref());
    }
    git(root, &["push", "-q", "-u", "origin", &branch])?;
    let (pr, action) = match find_open(repo, &branch, base)? {
        Some(pr) => {
            let mut change = json!({ "body": body });
            if let Some(title) = new_title {
                change["title"] = title.into();
            }
            (patch(repo, &pr, change)?, "updated")
        }
        None => {
            let new = json!({ "title": title, "head": branch, "base": base, "body": body });
            let pr = repo.send("POST", "repos/{owner}/{repo}/pulls", &new)?;
            (serde_json::from_value(pr).context("reading the new pull request")?, "opened")
        }
    };
    let opened = Opened { number: pr.number, action, url: pr.html_url, head_sha };
    if ctx.json {
        return print_json(&opened);
    }
    println!("#{} {action} {} {}", opened.number, opened.url, opened.head_sha);
    Ok(())
}

/// The paths Gitea reads its PR template from, in its order (`pullRequestTemplateCandidates`
/// in routers/web/repo/pull.go): the first one present is the template.
const TEMPLATES: &[&str] = &[
    "PULL_REQUEST_TEMPLATE.md",
    "PULL_REQUEST_TEMPLATE.yaml",
    "PULL_REQUEST_TEMPLATE.yml",
    "pull_request_template.md",
    "pull_request_template.yaml",
    "pull_request_template.yml",
    ".gitea/PULL_REQUEST_TEMPLATE.md",
    ".gitea/PULL_REQUEST_TEMPLATE.yaml",
    ".gitea/PULL_REQUEST_TEMPLATE.yml",
    ".gitea/pull_request_template.md",
    ".gitea/pull_request_template.yaml",
    ".gitea/pull_request_template.yml",
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/PULL_REQUEST_TEMPLATE.yaml",
    ".github/PULL_REQUEST_TEMPLATE.yml",
    ".github/pull_request_template.md",
    ".github/pull_request_template.yaml",
    ".github/pull_request_template.yml",
];

/// A PR template's blob, as `git ls-tree` lists it.
struct Template {
    path: &'static str,
    symlink: bool,
    object: String,
}

impl Template {
    /// Why `--template` cannot fill it: a symlink or a form.
    fn refusal(&self) -> Option<&'static str> {
        if self.symlink {
            Some("a symlink")
        } else if !self.path.ends_with(".md") {
            Some("a form, not Markdown")
        } else {
            None
        }
    }

    /// Its text without the YAML front matter Gitea leaves out of the PR body.
    fn text(&self, root: &Path) -> Result<String> {
        let text = git_raw(root, &["cat-file", "blob", &self.object])?;
        Ok(without_front_matter(&text).to_owned())
    }
}

/// The PR template in `remote_base`, a fetched branch: the first of TEMPLATES that is a blob
/// there. A directory or a submodule at a path is no template, as for Gitea's `HasFile`.
fn find_template(root: &Path, remote_base: &str) -> Result<Option<Template>> {
    let mut args = vec!["ls-tree", remote_base, "--"];
    args.extend(TEMPLATES);
    let listed = git(root, &args)?;
    let mut blobs = HashMap::new();
    for line in listed.lines() {
        let Some((meta, name)) = line.split_once('\t') else { continue };
        if let [mode, "blob", object] = meta.split(' ').collect::<Vec<_>>()[..] {
            blobs.insert(name, (mode, object));
        }
    }
    Ok(TEMPLATES.iter().find_map(|&path| {
        let &(mode, object) = blobs.get(path)?;
        Some(Template { path, symlink: mode == "120000", object: object.to_owned() })
    }))
}

/// Warns when `remote_base` has a Markdown PR template and `body` has none of its sections, with
/// Checks counted as shared when `--checks` fills it.
fn warn_unfilled(
    root: &Path,
    remote_base: &str,
    file: &Path,
    body: &str,
    with_checks_section: bool,
) -> Result<()> {
    let Some(template) = find_template(root, remote_base)? else { return Ok(()) };
    if template.refusal().is_some() {
        return Ok(());
    }
    let text = template.text(root)?;
    let (wanted, given) = (markdown::titles(&text), markdown::titles(body));
    let shared = |title: &&str| {
        (with_checks_section && title.eq_ignore_ascii_case("checks"))
            || given.iter().any(|own| own.eq_ignore_ascii_case(title))
    };
    if !wanted.is_empty() && !wanted.iter().any(shared) {
        let (file, path) = (file.display(), template.path);
        eprintln!("kit: warning: {file} has none of the sections of {path}: --template fills it");
    }
    Ok(())
}

/// `text` without its front matter, as Gitea strips one: from a first separator line, three or
/// more `-`s after spaces, to the next, with text between them that parses as the template's
/// YAML mapping. kit has no YAML parser, so it strips the block only when each line in it is
/// blank, a `#` comment, a top-level `key:` or `key: value` (the key of letters, digits, `_` and
/// `-`) or indented with a space, and at least one is a `key:` line.
fn without_front_matter(text: &str) -> &str {
    let separator = |line: &str| {
        let dashes = line.trim_start_matches(' ').trim_end();
        dashes.len() >= 3 && dashes.bytes().all(|b| b == b'-')
    };
    let key = |line: &str| {
        line.split_once(':').is_some_and(|(key, value)| {
            let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            !key.is_empty()
                && key.bytes().all(word)
                && (value.is_empty() || value.starts_with([' ', '\t']))
        })
    };
    let yaml = |line: &str| {
        let line = line.trim_end();
        line.is_empty() || line.starts_with(['#', ' ']) || key(line)
    };
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|line| separator(line)) else {
        return text;
    };
    let mut offset = first.len();
    for line in lines {
        let start = offset;
        offset += line.len();
        if separator(line) {
            let front = &text[first.len()..start];
            let strip = front.lines().all(yaml) && front.lines().any(|line| key(line.trim_end()));
            return if strip { &text[offset..] } else { text };
        }
    }
    text
}

/// Gitea's PR template at `remote_base`, origin's fetched `base`, filled with `body`'s sections,
/// with a warning for each template section `body` lacks, but Checks with `--checks`; exit 2
/// when there is no template or kit cannot fill it.
fn fill_template(
    root: &Path,
    remote_base: &str,
    base: &str,
    file: &Path,
    body: &str,
    with_checks_section: bool,
) -> Result<String> {
    let Some(template) = find_template(root, remote_base)? else {
        return Err(usage(format!(
            "origin/{base} has no PR template: kit looks for PULL_REQUEST_TEMPLATE and \
             pull_request_template (.md, .yaml, .yml) at the root, in .gitea/ and in .github/"
        )));
    };
    if let Some(why) = template.refusal() {
        return Err(usage(format!("{} at origin/{base} is {why}", template.path)));
    }
    let (filled, missing) = markdown::fill(&template.text(root)?, body);
    for title in missing {
        if !(with_checks_section && title.eq_ignore_ascii_case("checks")) {
            let file = file.display();
            eprintln!("kit: warning: no \"## {title}\" section in {file}: the template's stays");
        }
    }
    Ok(filled)
}

/// The open PR from `branch` of this repository into `base`.
fn find_open(repo: &Repo, branch: &str, base: &str) -> Result<Option<Pull>> {
    find(repo, "open", |pr| pr.head.name == branch && pr.base.name == base)
}

/// What `kit task land` needs of a PR.
pub struct Landing {
    pub number: u64,
    pub merged: bool,
    pub state: String,
    pub base: String,
    pub head_sha: String,
}

impl Landing {
    fn from_pull(pr: Pull) -> Landing {
        Landing {
            number: pr.number,
            merged: pr.merged,
            state: pr.state,
            base: pr.base.name,
            head_sha: pr.head.sha,
        }
    }
}

/// The PRs `kit task land` weighs for `branch` of this repository: its open PR if one exists
/// (unmerged work stops the land), else every merged PR from `branch` (so a branch with a second
/// merged PR checks all of them even if an earlier one was updated more recently), else the most
/// recently updated closed PR, else empty.
pub fn landings(repo: &Repo, branch: &str) -> Result<Vec<Landing>> {
    let from = |pr: &Pull| pr.is_from(branch);
    if let Some(open) = find(repo, "open", from)? {
        return Ok(vec![Landing::from_pull(open)]);
    }
    let closed: Vec<Pull> = repo.pages_up_to(
        "repos/{owner}/{repo}/pulls?state=closed&sort=recentupdate",
        None,
        |pr: &Pull| pr.is_in(repo) && pr.is_from(branch),
    )?;
    Ok(select_landings(closed))
}

/// Picks what `landings` returns from the closed PRs of a branch, newest-updated first: every
/// merged PR when at least one merged, else the most recently updated closed one, else empty.
fn select_landings(closed: Vec<Pull>) -> Vec<Landing> {
    let mut merged: Vec<Landing> = Vec::new();
    let mut first_closed: Option<Landing> = None;
    for pr in closed {
        if pr.merged {
            merged.push(Landing::from_pull(pr));
        } else if first_closed.is_none() {
            first_closed = Some(Landing::from_pull(pr));
        }
    }
    if !merged.is_empty() { merged } else { first_closed.into_iter().collect() }
}

/// The open PR from `branch` of this repository, or else the most recently updated one in any
/// state.
fn of_branch(repo: &Repo, branch: &str) -> Result<Option<Pull>> {
    let from = |pr: &Pull| pr.is_from(branch);
    match find(repo, "open", from)? {
        Some(pr) => Ok(Some(pr)),
        None => find(repo, "all", from),
    }
}

fn list(ctx: &Ctx, repo: &Repo, state: State, limit: Option<u64>) -> Result<()> {
    let endpoint = format!("repos/{{owner}}/{{repo}}/pulls?state={}", state.query());
    // Gitea lists pulls newest first by default (checked against the server, read-only), so a
    // limit stops at the first pages; the sort below keeps the order if that ever changes.
    let mut pulls: Vec<Listed> =
        repo.pages_up_to(&endpoint, limit.map(|n| n as usize), |_| true)?;
    pulls.sort_by_key(|pr| std::cmp::Reverse(pr.number));
    pulls.truncate(limit.map_or(usize::MAX, |n| n as usize));
    let rows: Vec<Row> = pulls
        .iter()
        .map(|pr| Row {
            number: pr.number,
            title: &pr.title,
            state: if pr.merged { "merged" } else { &pr.state },
            head: pr.head.branch(),
            base: &pr.base.name,
            user: &pr.user.login,
            updated_at: &pr.updated_at,
            html_url: &pr.html_url,
        })
        .collect();
    if ctx.json {
        return print_json(&rows);
    }
    for row in &rows {
        let mut line = format!(
            "#{} {} -> {} {}  {} {}",
            row.number,
            row.head,
            row.base,
            row.title,
            row.user,
            minute(row.updated_at)
        );
        if row.state != "open" {
            line.push_str(&format!(" {}", row.state));
        }
        println!("{line}");
    }
    Ok(())
}

/// The first PR in `state` from this repository that `matches`, the most recently updated
/// first, looked for on every page.
fn find(repo: &Repo, state: &str, matches: impl Fn(&Pull) -> bool) -> Result<Option<Pull>> {
    for page in 1.. {
        let list = repo.get(&format!(
            "repos/{{owner}}/{{repo}}/pulls?state={state}&sort=recentupdate&limit=50&page={page}"
        ))?;
        let pulls: Vec<Pull> = serde_json::from_value(list).context("reading the pull requests")?;
        if pulls.is_empty() {
            break;
        }
        if let Some(pr) = pulls.into_iter().find(|pr| pr.is_in(repo) && matches(pr)) {
            return Ok(Some(pr));
        }
    }
    Ok(None)
}

/// The PRs a batch read takes in one state: the most Gitea lists on a page by default.
pub(crate) const RECENT: usize = 50;

/// The `RECENT` most recently updated PRs in `state` (`open`, `closed`), or all when fewer, from
/// more than one page when the server lists fewer on one, kept to this repository's own branches;
/// and whether the server has `RECENT` or more, so that more may lie beyond.
pub(crate) fn recent(repo: &Repo, state: &str) -> Result<(Vec<Pull>, bool)> {
    let endpoint = format!("repos/{{owner}}/{{repo}}/pulls?state={state}&sort=recentupdate");
    let mut pulls: Vec<Pull> = repo.pages_up_to(&endpoint, Some(RECENT), |_| true)?;
    let full = pulls.len() >= RECENT;
    pulls.truncate(RECENT);
    pulls.retain(|pr| pr.is_in(repo));
    Ok((pulls, full))
}

fn update(ctx: &Ctx, repo: &Repo, args: UpdateArgs) -> Result<()> {
    let pr = read(repo, args.number)?;
    // Before any change, so a refused --from-base changes nothing.
    if args.from_base {
        pr.require_open()?;
    }
    let mut change = json!({});
    if let Some(title) = &args.title {
        if title.trim().is_empty() {
            return Err(usage("--title is empty"));
        }
        change["title"] = title.as_str().into();
    }
    let base = args.base.as_deref().unwrap_or(&pr.base.name);
    // Fetched once for --template and --checks.
    let fetched = (args.template || args.checks).then(|| fetch(&repo.root, base));
    if let Some(file) = &args.body_file {
        let mut body = read_body_file(file)?;
        if let Some(fetched) = fetched.as_ref().filter(|_| args.template) {
            let remote_base = match fetched {
                Ok(remote_base) => remote_base.clone(),
                // The template from the last fetch, so the update goes on as --checks does.
                Err(error) => {
                    let local = format!("refs/remotes/origin/{base}");
                    if git(&repo.root, &["rev-parse", "--verify", "--quiet", &local]).is_err() {
                        bail!("{error:#}");
                    }
                    eprintln!(
                        "kit: warning: cannot fetch origin/{base}: {error:#}; the template comes \
                         from the last fetch"
                    );
                    local
                }
            };
            body = fill_template(&repo.root, &remote_base, base, file, &body, args.checks)?;
        }
        change["body"] = body.into();
    }
    let files = (args.old_file.as_deref(), args.new_file.as_deref());
    let current = pr.body.as_deref().unwrap_or_default();
    if let Some((body, _)) = replaced(current, args.replace.as_deref(), files, pr.number)? {
        change["body"] = body.into();
    }
    if args.checks {
        let runs = checks::load(&repo.root)?;
        // A failed fetch leaves every stage counted, as in the merge.
        let remote_base = fetched.unwrap_or_else(|| fetch(&repo.root, base));
        let diff = pr_diff(&repo.root, remote_base, &pr.head.sha);
        let body = change["body"].as_str().or(pr.body.as_deref()).unwrap_or_default();
        change["body"] = with_checks(&repo.root, &runs, body, &pr.head.sha, diff.as_ref()).into();
    }
    if let Some(base) = &args.base {
        change["base"] = base.as_str().into();
    }
    // Before the PATCH, so a failed fetch changes nothing on the server; against the base the
    // PR will have.
    let up_to_date = match args.from_base {
        true => has_base(repo, &pr, args.base.as_deref().unwrap_or(&pr.base.name))?,
        false => true,
    };
    let mut pr = if change == json!({}) { pr } else { patch(repo, &pr, change)? };
    // With --from-base: the new head, or None when the branch had the base's head already.
    let mut updated = None;
    if !up_to_date {
        pr = from_base(repo, &pr)?;
        updated = Some(pr.head.sha.clone());
    }
    if ctx.json {
        let mut value = serde_json::to_value(&pr)?;
        if args.from_base {
            value["updated_head"] = updated.into();
        }
        return print_json(&value);
    }
    let detail = match updated {
        Some(head) => Some(format!("head {head}")),
        None if args.from_base => Some("up to date".into()),
        None => None,
    };
    Done { number: pr.number, action: "updated", url: pr.html_url, detail }.print(false)
}

/// Whether the PR's head has the head of `base` already, by git after fetching both branches:
/// Gitea recomputes `merge_base` in the background, so it can lag. A branch head other than the
/// one the API reported, after a push in between, counts as not, and Gitea's update decides.
fn has_base(repo: &Repo, pr: &Pull, base: &str) -> Result<bool> {
    let root = &repo.root;
    let base = fetch(root, base)?;
    let head = fetch(root, pr.head.branch())?;
    if git(root, &["rev-parse", &head])? != pr.head.sha {
        return Ok(false);
    }
    Ok(git(root, &["merge-base", "--is-ancestor", &base, &pr.head.sha]).is_ok())
}

/// Merges the base into the open PR's branch on the server, Gitea's update, and reads the PR
/// again. A conflict exits 1 with the hint to merge with `kit task sync`.
fn from_base(repo: &Repo, pr: &Pull) -> Result<Pull> {
    let number = pr.number;
    let endpoint = format!("{}/update?style=merge", path(number));
    if let Err(error) = repo.send("POST", &endpoint, &json!({})) {
        if error.to_string().contains(": 409 ") {
            bail!(
                "#{number}: merging {} into {} conflicts: run kit task sync in the task's \
                 worktree, resolve the conflicts and push ({error})",
                pr.base.name,
                pr.head.branch()
            );
        }
        return Err(error);
    }
    read(repo, number)
}

#[derive(Serialize)]
struct Merged {
    number: u64,
    merge_commit_sha: String,
    base: String,
}

fn merge(ctx: &Ctx, repo: &Repo, args: MergeArgs) -> Result<()> {
    let typed = full_sha(&args.head).map_err(usage)?;
    // Before the update, so a --timeout the clock cannot hold changes nothing.
    let deadline = deadline(Duration::from_secs(args.timeout))?;
    let number = args.number;
    let mut pr = read(repo, number)?;
    pr.require_open()?;
    // Before any update: a draft never becomes mergeable, so --wait does not wait for it.
    pr.require_ready()?;
    // Before the head check and the update: a stage the PR touches without a pass or a decision
    // on FULLSHA's code stops the merge. Without records that require a stage, and with no
    // project with stages that lacks a run, kit can only warn.
    let loaded = checks::load(&repo.root);
    let diff = pr_diff(&repo.root, fetch(&repo.root, &pr.base.name), &typed);
    let code = checks::Code::of(&repo.root, &typed);
    let lacking = loaded.as_ref().map(|runs| checks::lacking(runs, &typed, &code, diff.as_ref()));
    match lacking {
        Err(error) => eprintln!("kit: warning: no proof that kit test passed: {error:#}"),
        Ok(Err(why)) => eprintln!("kit: warning: {why}"),
        Ok(Ok(lacking)) if !lacking.is_empty() => bail!("{}", unchecked(number, &typed, &lacking)),
        Ok(Ok(_)) => {}
    }
    same_head(&typed, &pr.head.sha).map_err(|error| anyhow!("#{number}: {error}"))?;
    // The head kit will merge: the SHA typed, or the update's merge commit on top of it.
    let mut head = typed.clone();
    if args.update && !has_base(repo, &pr, &pr.base.name)? {
        let checked_base = match &loaded {
            Ok(runs) => {
                let remote_base = format!("refs/remotes/origin/{}", pr.base.name);
                check_update_stale(
                    &repo.root,
                    number,
                    &pr.base.name,
                    &remote_base,
                    &typed,
                    runs,
                    &code,
                    diff.as_ref(),
                    false,
                )?
            }
            Err(_) => None,
        };
        pr = from_base(repo, &pr)?;
        if pr.head.sha != typed {
            let commit =
                repo.get(&format!("repos/{{owner}}/{{repo}}/git/commits/{}", pr.head.sha))?;
            let parents: Vec<String> = commit["parents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|parent| Some(parent["sha"].as_str()?.to_owned()))
                .collect();
            if !update_accepted(&typed, &parents, &pr.base.sha) {
                bail!(
                    "#{number}: after the update the head is {}, with parents {}, not a merge of \
                     {typed} and base {}",
                    pr.head.sha,
                    parents.join(" "),
                    pr.base.sha
                );
            }
            // If `base` advanced on Gitea between the pre-update check and `from_base`, re-check
            // the commit Gitea actually merged before posting the merge.
            if let (Ok(runs), Some(before_sha)) = (&loaded, checked_base)
                && pr.base.sha != before_sha
            {
                let _ = fetch(&repo.root, &pr.base.name);
                check_update_stale(
                    &repo.root,
                    number,
                    &pr.base.name,
                    &pr.base.sha,
                    &typed,
                    runs,
                    &code,
                    diff.as_ref(),
                    true,
                )?;
            }
            head = pr.head.sha.clone();
        }
    }
    let endpoint = format!("{}/merge", path(number));
    // The repository's merge style, read once per call.
    let mut style: Option<String> = None;
    let post = || {
        if style.is_none() {
            let settings = repo.get("repos/{owner}/{repo}")?;
            style = Some(settings["default_merge_style"].as_str().unwrap_or("merge").to_owned());
        }
        let request = json!({ "Do": style.as_deref(), "head_commit_id": head });
        repo.send("POST", &endpoint, &request).map(drop)
    };
    let mut forecast = Forecast::default();
    let left = || deadline.saturating_duration_since(Instant::now());
    let by_others = merge_when_ready(
        &args,
        &head,
        left,
        pr,
        || read(repo, number),
        |pr| forecast.conflicts(repo, pr, !left().is_zero()),
        post,
    )?;
    if by_others {
        eprintln!("kit: #{number} was merged by someone else at {head} while kit waited");
    }
    let pr = read(repo, number)?;
    let sha = match pr.merge_commit_sha {
        Some(sha) if pr.merged => sha,
        _ => {
            return Err(bug(format!(
                "#{number}: Gitea accepted the merge, but the PR is not merged"
            )));
        }
    };
    let base = pr.base.name;
    let remote = fetch(&repo.root, &base)?;
    git(&repo.root, &["merge-base", "--is-ancestor", &sha, &remote])
        .map_err(|_| anyhow!("#{number}: {sha} is not in origin/{base} after a fetch"))?;
    let merged = Merged { number, merge_commit_sha: sha, base };
    if ctx.json {
        return print_json(&merged);
    }
    println!("#{number} merged {} into {}", merged.merge_commit_sha, merged.base);
    Ok(())
}

/// The merge-tree predictions `kit pr merge` makes while it waits for a PR Gitea calls not
/// mergeable. For each (head, base) pair it fetches what is missing here, the base's branch and
/// the PR's `refs/pull/N/head`, which Gitea keeps for forks and deleted branches too, once,
/// whether it works or not, and predicts once; a failed fetch is warned about with its cause
/// and leaves that pair without a prediction. Each reason is warned about once.
#[derive(Default)]
struct Forecast {
    tried: Option<(String, String, Option<String>)>,
    warned: HashSet<String>,
    last: Option<(String, String, Vec<String>)>,
}

impl Forecast {
    /// The files that conflict, or None when the commits are missing or git cannot predict.
    /// `may_fetch` is false once the time is out.
    fn conflicts(&mut self, repo: &Repo, pr: &Pull, may_fetch: bool) -> Option<Vec<String>> {
        let (head, base) = (&pr.head.sha, &pr.base.sha);
        if let Some((seen_head, seen_base, files)) = &self.last
            && (seen_head, seen_base) == (head, base)
        {
            return Some(files.clone());
        }
        if may_fetch && self.tried.as_ref().is_none_or(|(h, b, _)| (h, b) != (head, base)) {
            self.tried = Some((head.clone(), base.clone(), fetch_missing(repo, pr)));
        }
        let failed = self.tried.as_ref().and_then(|(_, _, failed)| failed.as_deref());
        match predicted(repo, pr, failed) {
            Ok(files) => {
                self.last = Some((head.clone(), base.clone(), files.clone()));
                Some(files)
            }
            Err(why) => {
                if self.warned.insert(why.clone()) {
                    eprintln!("kit: warning: {why}");
                }
                None
            }
        }
    }
}

/// Fetches the base's branch and the PR's head when their commits are not here; the first line
/// of each error, or None when nothing failed. `merge` has usually fetched the base already.
fn fetch_missing(repo: &Repo, pr: &Pull) -> Option<String> {
    let root = &repo.root;
    let mut failed = Vec::new();
    let mut note = |what: &str, error: anyhow::Error| {
        let text = format!("{error:#}");
        failed.push(format!("fetching {what} failed: {}", text.lines().next().unwrap_or("")));
    };
    if !has_commit(root, &pr.base.sha)
        && let Err(error) = fetch(root, &pr.base.name)
    {
        note(&pr.base.name, error);
    }
    if !has_commit(root, &pr.head.sha) {
        let pull = format!("refs/pull/{}/head", pr.number);
        if let Err(error) = git(root, &["fetch", "-q", "origin", &pull]) {
            note(&pull, error);
        }
    }
    (!failed.is_empty()).then(|| failed.join("; "))
}

/// The files `onto` changes since its merge base with `head`, relative to the repository root,
/// both names of a rename.
fn incoming_files(root: &Path, head: &str, onto: &str) -> Result<Vec<String>> {
    let base = git(root, &["merge-base", head, onto])?;
    let list = git_raw(
        root,
        &["diff", "--name-only", "--no-relative", "--no-renames", "-z", &base, onto],
    )?;
    Ok(list.split('\0').filter(|file| !file.is_empty()).map(str::to_owned).collect())
}

/// Refuses `--update` when commits on `base_rev` (`base_name`) touch files covered by stages
/// checked on `typed`, so `kit pr merge --update` never merges unchecked interactions. Returns
/// the resolved `base_rev` SHA when the repo has recorded stages and none went stale; `updated`
/// is true only on the post-update re-check when `base` moved on Gitea during `from_base`.
#[allow(clippy::too_many_arguments)]
fn check_update_stale(
    root: &Path,
    number: u64,
    base_name: &str,
    base_rev: &str,
    typed: &str,
    runs: &[checks::Run],
    code: &checks::Code,
    diff: Option<&checks::Diff>,
    updated: bool,
) -> Result<Option<String>> {
    if !checks::has_required(runs, typed, code) {
        return Ok(None);
    }
    let base_sha = git(root, &["rev-parse", base_rev]).with_context(|| {
        format!(
            "#{number}: cannot read {base_name} before --update; sync with kit task sync, run \
             kit test, push, and merge again"
        )
    })?;
    let incoming = incoming_files(root, typed, &base_sha).with_context(|| {
        let when = if updated {
            format!("after --update moved {base_name}")
        } else {
            "before --update; nothing updated".to_owned()
        };
        format!(
            "#{number}: cannot list files changed on {base_name} since {typed} ({when}); sync \
             with kit task sync, run kit test, push, and merge again"
        )
    })?;
    let stale = checks::stale_on_update(runs, typed, code, diff, &incoming);
    if !stale.is_empty() {
        let short = base_sha.get(..7).unwrap_or(&base_sha);
        let list = stale.iter().map(|stage| format!("\n  {stage}")).collect::<String>();
        let header = match updated {
            false => format!(
                "#{number}: updating from {base_name} ({short}) brings changes that touch \
                 checked stages; nothing updated:{list}\n\
                 sync with `kit task sync`, run `kit test`, push, and merge again"
            ),
            true => format!(
                "#{number}: {base_name} moved to {short} during --update and brings changes that \
                 touch checked stages; merge refused:{list}\n\
                 sync with `kit task sync`, run `kit test`, push, and merge again"
            ),
        };
        bail!("{header}");
    }
    Ok(Some(base_sha))
}

/// Why `kit pr merge` refuses: what kit test has not checked on `sha`'s code, each with the
/// command that would settle it, and the two decisions.
fn unchecked(number: u64, sha: &str, lacking: &[checks::Lack]) -> String {
    let mut text = format!(
        "#{number}: kit test has not checked {sha}'s code; settle each, at the repository root:"
    );
    for lack in lacking {
        text.push_str(&format!("\n  {lack}: {}", lack.settle()));
    }
    text.push_str(
        "\n  or decide: kit test --stage NAME --target T --enough \"WHY\" for a stage the \
         targets cover, kit test --unaffected NAME --reason \"WHY\" for one the change cannot \
         reach",
    );
    text
}

/// How long kit waits between reads of a PR Gitea is still checking.
const PAUSE: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 2 });

/// Posts the merge of `head` once Gitea finds the PR mergeable; true when someone else merged
/// the PR at `head` while kit waited. With --wait or --update it waits up to the deadline for
/// `mergeable` and, since Gitea goes on reporting the old head's `mergeable` for a moment after
/// a push and then answers the merge with 405 "Please try again later" while it checks the new
/// head, retries the merge on that answer, reading the PR again each time. A PR Gitea reports
/// not mergeable fails at once when `conflicts` finds files that conflict (None: it cannot
/// tell, an empty list: Gitea may still be checking). A head other than `head`, or a PR closed
/// meanwhile, stops it, and so does a PR turned draft; any other error fails at once. The first merge goes out whatever the time `left`; a
/// retry only while some is left.
fn merge_when_ready(
    args: &MergeArgs,
    head: &str,
    left: impl Fn() -> Duration,
    mut pr: Pull,
    mut read: impl FnMut() -> Result<Pull>,
    mut conflicts: impl FnMut(&Pull) -> Option<Vec<String>>,
    mut post: impl FnMut() -> Result<()>,
) -> Result<bool> {
    let number = args.number;
    let waiting = args.wait || args.update;
    // The last "try again later" Gitea answered a merge with.
    let mut refusal = None;
    loop {
        if !pr.mergeable {
            if !waiting {
                bail!("#{number} is not mergeable: conflicts, or Gitea is still checking (--wait)");
            }
            if let Some(files) = conflicts(&pr).filter(|files| !files.is_empty()) {
                bail!(
                    "#{number} conflicts with {} in {}: run kit task sync NAME in the task's \
                     worktree, resolve the conflicts, push, check, and merge again",
                    pr.base.name,
                    files.join(", ")
                );
            }
        } else {
            match post() {
                Err(error) if waiting && checking(&error) => refusal = Some(error),
                done => return done.map(|()| false),
            }
        }
        let remaining = left();
        if remaining.is_zero() {
            return Err(timed_out(args, &pr, refusal));
        }
        thread::sleep(PAUSE.min(remaining));
        pr = read()?;
        match pr.ended() {
            Some("merged") if pr.head.sha == head => return Ok(true),
            Some("merged") => {
                bail!("#{number} was merged while kit waited, at {} not {head}", pr.head.sha)
            }
            Some(how) => bail!("#{number} was {how} while kit waited"),
            None => {}
        }
        if pr.head.sha != head {
            bail!("#{number}: the head moved to {} while kit waited", pr.head.sha);
        }
        pr.require_ready()?;
        // No merge after --timeout.
        if left().is_zero() {
            return Err(timed_out(args, &pr, refusal));
        }
    }
}

/// The error for a wait that ran out of time: the state of the last read of `pr`, with the
/// last refusal of a merge, if there was one, as its cause.
fn timed_out(args: &MergeArgs, pr: &Pull, refusal: Option<anyhow::Error>) -> anyhow::Error {
    let (number, timeout) = (args.number, args.timeout);
    let state = if pr.mergeable {
        format!(
            "#{number} is mergeable, but --timeout {timeout}s ran out before kit merged it: run \
             kit pr merge again"
        )
    } else {
        format!("#{number} is not mergeable after {timeout}s")
    };
    match refusal {
        Some(error) => error.context(state),
        None => anyhow!(state),
    }
}

/// Whether Gitea refused a merge because the PR is not in a mergeable state yet, which it
/// answers with 405 and the message "Please try again later" (also for a conflict).
fn checking(error: &anyhow::Error) -> bool {
    error.downcast_ref::<gitea::Status>().is_some_and(|status| {
        status.code == 405 && status.to_string().ends_with(": Please try again later")
    })
}

/// The SHA the agent typed, in lower case, when it is a full 40-character one.
fn full_sha(text: &str) -> Result<String, String> {
    if text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(text.to_ascii_lowercase())
    } else {
        Err(format!("--head {text}: not a full 40-character SHA; pass the one your checks ran on"))
    }
}

fn same_head(typed: &str, server: &str) -> Result<(), String> {
    if typed == server {
        Ok(())
    } else {
        Err(format!("the head on the server is {server}, not the {typed} you checked"))
    }
}

/// Whether the head after `--update` is what the update should make: a merge commit whose
/// first parent is the SHA the agent checked and whose second is the base's head. Anything
/// else (another push, a rebase) carries changes nobody checked.
fn update_accepted(typed: &str, parents: &[String], base_head: &str) -> bool {
    matches!(parents, [first, second] if first == typed && second == base_head)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef01234567";
    const B: &str = "89abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn head_guard() {
        assert_eq!(full_sha(&A.to_uppercase()).as_deref(), Ok(A));
        assert!(full_sha(&A[..8]).is_err());
        assert!(full_sha(&format!("{}g", &A[..39])).is_err());
        assert!(full_sha(&format!("{A}0")).is_err());
        assert!(same_head(A, A).is_ok());
        assert!(same_head(A, B).is_err());
    }

    fn pull(sha: &str, mergeable: bool) -> Pull {
        let base = json!({ "ref": "main", "sha": B });
        serde_json::from_value(json!({
            "number": 7, "state": "open", "merged": false, "mergeable": mergeable,
            "html_url": "", "head": { "ref": "task", "sha": sha }, "base": base,
        }))
        .unwrap()
    }

    fn later() -> anyhow::Error {
        gitea::Status::new(405, "POST merge: 405 Method Not Allowed: Please try again later").into()
    }

    /// What `merge_when_ready` did: its result, the merges it sent and the predictions it asked.
    struct Waited {
        result: Result<bool>,
        sent: u32,
        asked: u32,
    }

    /// Runs it on `first`, with `files` as the predicted conflicts, and the PRs and merge
    /// answers given; a read or a merge beyond them fails the test.
    fn wait_with(
        left: &dyn Fn() -> Duration,
        wait: bool,
        first: Pull,
        files: Option<Vec<String>>,
        reads: Vec<Pull>,
        posts: Vec<Result<()>>,
    ) -> Waited {
        let args = MergeArgs { number: 7, head: A.into(), update: false, wait, timeout: 9 };
        let (mut reads, mut posts) = (reads.into_iter(), posts.into_iter());
        let (mut sent, mut asked) = (0, 0);
        let result = merge_when_ready(
            &args,
            A,
            left,
            first,
            || Ok(reads.next().expect("an unexpected read")),
            |_| {
                asked += 1;
                files.clone()
            },
            || {
                sent += 1;
                posts.next().expect("an unexpected merge")
            },
        );
        Waited { result, sent, asked }
    }

    /// A PR that is merged or, without `merged`, closed.
    fn ended(merged: bool, sha: &str) -> Pull {
        let mut pr = pull(sha, false);
        (pr.merged, pr.state) = (merged, "closed".into());
        pr
    }

    /// Right after a push Gitea still reports the old head's `mergeable`, then refuses the
    /// merge with 405 "Please try again later" while it checks the new head (#269).
    #[test]
    fn merge_retries_while_gitea_checks() {
        let run = |wait, reads, posts| wait_with(&far, wait, pull(A, true), None, reads, posts);
        let done = run(true, vec![pull(A, false), pull(A, true)], vec![Err(later()), Ok(())]);
        assert!(matches!(done.result, Ok(false)), "{:?}", done.result);
        assert_eq!(done.sent, 2);
        // Without --wait, a moved head, and any other refusal fail at once.
        assert!(run(false, vec![], vec![Err(later())]).result.is_err());
        let done = run(true, vec![pull(B, true)], vec![Err(later())]);
        assert!(done.result.unwrap_err().to_string().contains("head moved"));
        assert_eq!(done.sent, 1);
        let text = "POST merge: 405 Method Not Allowed";
        let other = anyhow::Error::from(gitea::Status::new(405, text));
        assert_eq!(run(true, vec![], vec![Err(other)]).sent, 1);
        // Past --timeout the last "try again later" fails.
        let done = wait_with(&spent, true, pull(A, true), None, vec![], vec![Err(later())]);
        let text = format!("{:#}", done.result.unwrap_err());
        assert!(text.contains("is mergeable, but --timeout 9s ran out"), "{text}");
        assert!(text.contains("Please try again later"), "{text}");
        assert_eq!(done.sent, 1);
        // No merge goes out after --timeout, even when the PR turns mergeable during the read:
        // the time is left at the first look and gone after the read.
        let looks = std::cell::Cell::new(0);
        let once = || if looks.replace(looks.get() + 1) == 0 { far() } else { Duration::ZERO };
        let reads = vec![pull(A, true)];
        let done = wait_with(&once, true, pull(A, true), None, reads, vec![Err(later())]);
        let text = format!("{:#}", done.result.unwrap_err());
        assert!(text.contains("is mergeable, but --timeout 9s ran out"), "{text}");
        assert!(text.contains("Please try again later"), "{text}");
        assert_eq!(done.sent, 1);
    }

    /// A PR merged or closed while kit waits stops it, and a merge by someone else at the head
    /// kit holds counts as done.
    #[test]
    fn merge_stops_when_the_pr_ends() {
        let run = |read| wait_with(&far, true, pull(A, false), None, vec![read], vec![]);
        assert!(matches!(run(ended(true, A)).result, Ok(true)));
        let text = format!("{:#}", run(ended(true, B)).result.unwrap_err());
        assert!(text.contains("merged while kit waited"), "{text}");
        let text = format!("{:#}", run(ended(false, A)).result.unwrap_err());
        assert!(text.contains("closed while kit waited"), "{text}");
    }

    fn far() -> Duration {
        Duration::from_secs(9)
    }

    fn spent() -> Duration {
        Duration::ZERO
    }

    /// A conflict merge-tree predicts exits at once, without a read, a pause or a merge; no
    /// conflict, or no prediction, goes on waiting for Gitea.
    #[test]
    fn predicted_conflict_does_not_wait() {
        let files = Some(vec!["a.rs".to_owned(), "b.rs".to_owned()]);
        let done = wait_with(&far, true, pull(A, false), files, vec![], vec![]);
        let text = done.result.unwrap_err().to_string();
        assert!(text.contains("a.rs, b.rs") && text.contains("kit task sync"), "{text}");
        assert_eq!((done.asked, done.sent), (1, 0));
        for none in [Some(vec![]), None] {
            let (reads, posts) = (vec![pull(A, true)], vec![Ok(())]);
            let done = wait_with(&far, true, pull(A, false), none, reads, posts);
            assert!(matches!(done.result, Ok(false)));
        }
    }

    /// A draft is refused, as the first thing `merge` does after the PR is known to be open.
    #[test]
    fn draft_is_refused() {
        assert!(pull(A, false).require_ready().is_ok());
        let mut draft = pull(A, true);
        draft.draft = true;
        assert!(draft.require_ready().unwrap_err().to_string().contains("#7 is a draft"));
    }

    #[test]
    fn update_parents() {
        let parents = |list: &[&str]| list.iter().map(|sha| sha.to_string()).collect::<Vec<_>>();
        assert!(update_accepted(A, &parents(&[A, B]), B));
        assert!(!update_accepted(A, &parents(&[B, A]), B));
        assert!(!update_accepted(A, &parents(&[A]), B));
        assert!(!update_accepted(A, &parents(&[A, B, B]), B));
        assert!(!update_accepted(A, &parents(&[A, A]), B));
    }

    #[test]
    fn select_landings_keeps_all_merged_prs_or_falls_back_to_closed() {
        let make = |number: u64, merged: bool, sha: &str| {
            let mut pr = pull(sha, false);
            pr.number = number;
            pr.merged = merged;
            pr.state = "closed".into();
            pr
        };
        // Two merged PRs (even when older PR #11 was touched after #12) and a closed unmerged PR:
        // both merged PRs stay so `task land` checks HEAD against every merged PR.
        let picked =
            select_landings(vec![make(13, false, B), make(11, true, A), make(12, true, B)]);
        let nums: Vec<u64> = picked.iter().map(|pr| pr.number).collect();
        assert_eq!(nums, [11, 12]);
        // Only closed-unmerged PRs: keeps the most recently updated one so `land` refuses naming it.
        let picked = select_landings(vec![make(13, false, B), make(10, false, A)]);
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].number, 13);
        assert!(!picked[0].merged);
        // No PRs at all: empty (triggers no-PR land path).
        assert!(select_landings(vec![]).is_empty());
    }

    #[test]
    fn check_update_stale_refuses_overlapping_base_changes_and_allows_disjoint() {
        use std::collections::BTreeMap;
        use std::fs;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("kit-pr-stale-{}-{nanos}", std::process::id()));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("docs")).unwrap();
        let run_git = |args: &[&str]| crate::task::tests::run(&dir, args);
        run_git(&["init", "-q", "-b", "main"]);
        fs::write(dir.join("src/api.rs"), "fn f() {}\n").unwrap();
        fs::write(dir.join("docs/guide.md"), "guide\n").unwrap();
        fs::write(
            dir.join("kit.toml"),
            "[test.unit]\ncommand = \"true\"\npaths = [\"src/**\"]\n\
             [test.docs]\ncommand = \"true\"\npaths = [\"docs/**\"]\n",
        )
        .unwrap();
        run_git(&["add", "-A"]);
        run_git(&["commit", "-q", "-m", "initial"]);

        // PR branch edits src/caller.rs and passes `unit`.
        run_git(&["checkout", "-q", "-b", "feat"]);
        fs::write(dir.join("src/caller.rs"), "fn call() { f(); }\n").unwrap();
        run_git(&["add", "src/caller.rs"]);
        run_git(&["commit", "-q", "-m", "add caller"]);
        let pr_head = run_git(&["rev-parse", "HEAD"]);

        let runs = vec![checks::Run {
            time: "20261122T043900Z".into(),
            machine: "box".into(),
            project: String::new(),
            worktree: None,
            head: pr_head.clone(),
            tree: checks::CLEAN.into(),
            code: Some(run_git(&["rev-parse", "HEAD^{tree}"])),
            selection: checks::Selection { pick: "changed".into(), profile: None, base: None },
            required: vec!["unit".into(), "docs".into()],
            rules: BTreeMap::from([
                ("unit".into(), checks::Rule { paths: Some(vec!["src/**".into()]), needs: vec![] }),
                (
                    "docs".into(),
                    checks::Rule { paths: Some(vec!["docs/**".into()]), needs: vec![] },
                ),
            ]),
            stages: vec![checks::StageRun {
                name: "unit".into(),
                status: "ok".into(),
                ..checks::StageRun::default()
            }],
        }];
        let code = checks::Code::of(&dir, &pr_head);
        let diff = checks::Diff {
            files: vec!["src/caller.rs".into()],
            projects: vec![checks::HeadProject { folder: String::new(), tested: true }],
        };

        // Advance `main` with a disjoint docs commit -> --update is allowed.
        run_git(&["checkout", "-q", "main"]);
        fs::write(dir.join("docs/guide.md"), "guide v2\n").unwrap();
        run_git(&["add", "docs/guide.md"]);
        run_git(&["commit", "-q", "-m", "docs update"]);
        let docs_main = run_git(&["rev-parse", "HEAD"]);
        let ok =
            check_update_stale(&dir, 7, "main", "main", &pr_head, &runs, &code, Some(&diff), false);
        assert_eq!(ok.unwrap().as_deref(), Some(docs_main.as_str()));

        // Advance `main` with a commit touching src/api.rs -> `unit` is stale; refused before update!
        fs::write(dir.join("src/api.rs"), "fn f(_x: i32) {}\n").unwrap();
        run_git(&["add", "src/api.rs"]);
        run_git(&["commit", "-q", "-m", "change signature"]);
        let err =
            check_update_stale(&dir, 7, "main", "main", &pr_head, &runs, &code, Some(&diff), false)
                .unwrap_err()
                .to_string();
        assert!(err.contains("nothing updated"), "{err}");
        assert!(err.contains("\n  unit"), "{err}");
        assert!(err.contains("kit task sync") && err.contains("kit test"), "{err}");

        // Post-update re-check wording when `base` moved during `from_base`.
        let err =
            check_update_stale(&dir, 7, "main", "main", &pr_head, &runs, &code, Some(&diff), true)
                .unwrap_err()
                .to_string();
        assert!(err.contains("merge refused") && err.contains("\n  unit"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
