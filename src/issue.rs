//! `kit issue`: show, comment on, edit, close and open Gitea issues.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ctx;
use crate::gitea::{Repo, read_text, replace_once};
use crate::output::{print_json, usage};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print an issue's state, title, URL and body, and with --comments its comments.
    Show {
        number: u64,
        #[arg(long)]
        comments: bool,
    },
    /// Add a comment with this file's text.
    Comment {
        number: u64,
        #[arg(long, value_name = "FILE")]
        file: PathBuf,
    },
    /// Change one place in the body, guarded by the content_version kit reads first.
    Edit(EditArgs),
    /// Close an issue, after a comment with --comment.
    Close {
        number: u64,
        /// Comment with this file's text before closing.
        #[arg(long, value_name = "FILE")]
        comment: Option<PathBuf>,
    },
    /// Open an issue.
    New {
        #[arg(long)]
        title: String,
        #[arg(long, value_name = "FILE")]
        body_file: PathBuf,
    },
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("change").required(true))]
pub struct EditArgs {
    number: u64,
    /// Replace the one occurrence of OLD in the body with NEW.
    #[arg(long, num_args = 2, value_names = ["OLD", "NEW"], group = "change")]
    #[arg(action = clap::ArgAction::Set, allow_hyphen_values = true)]
    replace: Option<Vec<String>>,
    /// Tick the one unticked "- [ ]" item whose line contains TEXT.
    #[arg(long, value_name = "TEXT", group = "change", allow_hyphen_values = true)]
    tick: Option<String>,
}

/// The fields of a Gitea issue kit uses.
#[derive(Deserialize, Serialize)]
struct Issue {
    number: u64,
    state: String,
    title: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(skip_serializing)]
    content_version: Option<u64>,
    /// Set when the number is a pull request, which Gitea also serves as an issue.
    #[serde(default, skip_serializing)]
    pull_request: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct Comment {
    html_url: String,
    #[serde(default)]
    body: String,
    created_at: String,
    user: User,
}

#[derive(Deserialize, Serialize)]
struct User {
    login: String,
}

/// What a write did: one line, or one object with `--json`.
#[derive(Serialize)]
struct Done {
    number: u64,
    action: &'static str,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl Done {
    fn print(&self, json: bool) -> Result<()> {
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

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    let repo = Repo::find(ctx)?;
    match command {
        Command::Show { number, comments } => show(ctx, &repo, number, comments),
        Command::Comment { number, file } => {
            let text = read_text(&file)?;
            read(&repo, number)?;
            comment(&repo, number, &text)?.print(ctx.json)
        }
        Command::Edit(args) => edit(ctx, &repo, args),
        Command::Close { number, comment: file } => {
            let text = file.as_deref().map(read_text).transpose()?;
            let issue = read(&repo, number)?;
            if issue.state != "open" {
                bail!("#{number} is already {}", issue.state);
            }
            let commented = text.map(|text| comment(&repo, number, &text)).transpose()?;
            // A state-only change needs no content_version, which would fail it after an edit
            // of the body made since the read.
            let issue = patch(&repo, number, json!({ "state": "closed" }))?;
            done(&issue, "closed", commented.map(|commented| commented.url)).print(ctx.json)
        }
        Command::New { title, body_file } => {
            let body = read_text(&body_file)?;
            let new = json!({ "title": title, "body": body });
            let issue = repo.send("POST", "repos/{owner}/{repo}/issues", &new)?;
            let issue: Issue = serde_json::from_value(issue).context("reading the new issue")?;
            done(&issue, "opened", None).print(ctx.json)
        }
    }
}

fn path(number: u64) -> String {
    format!("repos/{{owner}}/{{repo}}/issues/{number}")
}

/// Reads an issue, refusing a pull request: Gitea serves both on the same endpoint.
fn read(repo: &Repo, number: u64) -> Result<Issue> {
    let issue: Issue =
        serde_json::from_value(repo.get(&path(number))?).context("reading the issue")?;
    if issue.pull_request.is_some() {
        return Err(usage(format!("#{number} is a pull request; use kit pr")));
    }
    Ok(issue)
}

fn patch(repo: &Repo, number: u64, change: Value) -> Result<Issue> {
    serde_json::from_value(repo.send("PATCH", &path(number), &change)?).context("reading the issue")
}

fn done(issue: &Issue, action: &'static str, detail: Option<String>) -> Done {
    Done { number: issue.number, action, url: issue.html_url.clone(), detail }
}

fn comment(repo: &Repo, number: u64, text: &str) -> Result<Done> {
    let endpoint = format!("{}/comments", path(number));
    let comment = repo.send("POST", &endpoint, &json!({ "body": text }))?;
    let url = comment["html_url"].as_str().context("reading the new comment")?;
    Ok(Done { number, action: "commented", url: url.to_owned(), detail: None })
}

fn show(ctx: &Ctx, repo: &Repo, number: u64, with_comments: bool) -> Result<()> {
    let issue = read(repo, number)?;
    let comments: Vec<Comment> = if with_comments {
        let list = repo.get(&format!("{}/comments", path(number)))?;
        serde_json::from_value(list).context("reading the comments")?
    } else {
        Vec::new()
    };
    if ctx.json {
        let mut value = serde_json::to_value(&issue)?;
        if with_comments {
            value["comments"] = serde_json::to_value(&comments)?;
        }
        return print_json(&value);
    }
    println!("#{} {} {}  {}", issue.number, issue.state, issue.title, issue.html_url);
    if !issue.body.trim().is_empty() {
        println!("\n{}", issue.body.trim_end());
    }
    for comment in &comments {
        println!("\n--- {} {}  {}", comment.user.login, comment.created_at, comment.html_url);
        println!("{}", comment.body.trim_end());
    }
    Ok(())
}

fn edit(ctx: &Ctx, repo: &Repo, args: EditArgs) -> Result<()> {
    let issue = read(repo, args.number)?;
    let (body, action, detail) = if let Some([old, new]) = args.replace.as_deref() {
        let body = replace_once(&issue.body, old, new, issue.number)?;
        (body, "replaced", format!("{old:?} with {new:?}"))
    } else if let Some(text) = &args.tick {
        let (body, line) = tick(&issue.body, text, issue.number)?;
        (body, "ticked", line)
    } else {
        unreachable!("clap requires --replace or --tick")
    };
    // The content_version the issue was read at makes a concurrent edit fail instead of being
    // overwritten.
    let mut change = json!({ "body": body });
    if let Some(version) = issue.content_version {
        change["content_version"] = version.into();
    }
    let issue = patch(repo, issue.number, change)?;
    done(&issue, action, Some(detail)).print(ctx.json)
}

/// The body with the one unticked `- [ ]` item that contains `text` ticked, and that line.
fn tick(body: &str, text: &str, number: u64) -> Result<(String, String)> {
    if text.is_empty() {
        return Err(usage("--tick: TEXT is empty"));
    }
    let item = |line: &str, mark: &str| {
        line.trim_start().strip_prefix(mark).is_some_and(|rest| rest.contains(text))
    };
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let found: Vec<usize> = (0..lines.len()).filter(|&i| item(lines[i], "- [ ]")).collect();
    let index = match found.as_slice() {
        [index] => *index,
        [] if lines.iter().any(|line| item(line, "- [x]") || item(line, "- [X]")) => {
            return Err(usage(format!("--tick: the {text:?} item of #{number} is already ticked")));
        }
        [] => return Err(usage(format!("--tick: #{number} has no unticked item with {text:?}"))),
        many => {
            return Err(usage(format!(
                "--tick: {} unticked items of #{number} contain {text:?}",
                many.len()
            )));
        }
    };
    let ticked = lines[index].replacen("- [ ]", "- [x]", 1);
    let line = ticked.trim().to_owned();
    let mut body = String::with_capacity(body.len());
    for (i, original) in lines.iter().enumerate() {
        body.push_str(if i == index { &ticked } else { original });
    }
    Ok((body, line))
}
