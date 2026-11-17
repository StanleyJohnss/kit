//! `kit issue`: list, show, comment on, edit, close, open and file Gitea issues.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ctx;
use crate::body::{self, Select};
use crate::gitea::{
    Body, CloseComment, Comment, CommentArgs, Done, Repo, User, comment, comment_command, comments,
    git, minute, optional_text, read_body_file, replaced,
};
use crate::markdown;
use crate::output::{print_json, usage, usage_project};
use crate::shell::word;
use crate::{journal, slot};

#[derive(clap::Subcommand)]
pub enum Command {
    /// List issues, newest first: number, title, labels and last update.
    #[command(alias = "list")]
    Ls {
        #[arg(long, value_enum, default_value_t = State::Open)]
        state: State,
        /// Only issues with this label.
        #[arg(long, value_name = "NAME")]
        label: Option<String>,
        /// Only issues whose title, body or comments contain this text.
        #[arg(long, value_name = "TEXT")]
        query: Option<String>,
        /// Only the newest N issues.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
    },
    /// Print an issue's state, title, URL and body, and with --comments its comments; with
    /// --section only the sections of the body under those headings, and the text stops at
    /// --max-bytes.
    #[command(alias = "view")]
    Show {
        number: u64,
        #[arg(long)]
        comments: bool,
        #[command(flatten)]
        select: Select,
    },
    /// Add a comment with --body or --body-file's text, or with --edit replace a comment's text.
    Comment(CommentArgs),
    /// Change one place in the body or the whole body, guarded by the content_version kit reads
    /// first.
    Edit(EditArgs),
    /// Close an issue, after a comment with --comment or --body.
    Close {
        number: u64,
        #[command(flatten)]
        comment: CloseComment,
    },
    /// Open an issue.
    #[command(alias = "create")]
    New {
        #[arg(long)]
        title: String,
        #[command(flatten)]
        body: Body,
    },
    /// File a bug found outside the task, unless similar open issues exist.
    File(FileArgs),
}

/// The states `kit pr ls` and `kit issue ls` list.
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum State {
    Open,
    Closed,
    All,
}

impl State {
    pub fn query(self) -> &'static str {
        match self {
            State::Open => "open",
            State::Closed => "closed",
            State::All => "all",
        }
    }
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("text"))]
pub struct FileArgs {
    /// Required, as --body or --body-file is, unless --last without an ID only previews.
    #[arg(long)]
    title: Option<String>,
    /// The body's text, instead of --body-file.
    #[arg(long, value_name = "TEXT", group = "text", allow_hyphen_values = true)]
    body: Option<String>,
    #[arg(long, value_name = "FILE", group = "text")]
    body_file: Option<PathBuf>,
    /// REPO of origin's owner, or OWNER/REPO; by default origin's repository.
    #[arg(long, value_name = "NAME")]
    repo: Option<String>,
    /// Put this label on the new issue when the repository has it.
    #[arg(long, value_name = "NAME", conflicts_with = "to")]
    label: Option<String>,
    /// Comment on this issue instead of opening one.
    #[arg(long, value_name = "N", conflicts_with = "new")]
    to: Option<u64>,
    /// Open the issue even when similar ones are open.
    #[arg(long)]
    new: bool,
    /// Without ID, print the newest kit call that failed in this project on this machine as
    /// it would be filed, with its ID, and file nothing; with ID, add that call.
    #[arg(long, value_name = "ID", num_args = 0..=1)]
    last: Option<Option<String>>,
    /// Seconds to wait while another kit issue file for the same repository runs.
    #[arg(
        long,
        default_value_t = 100,
        value_parser = clap::value_parser!(u64).range(1..),
        conflicts_with = "to"
    )]
    timeout: u64,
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
    /// Replace the one occurrence of the text in this file with the text in --new-file, as
    /// --replace does; the trailing newlines of either file are dropped.
    #[arg(long, value_name = "OLD", group = "change", requires = "new_file")]
    old_file: Option<PathBuf>,
    /// The text that takes the place of the one in --old-file.
    #[arg(long, value_name = "NEW", requires = "old_file")]
    new_file: Option<PathBuf>,
    /// Replace the whole body with this file's text.
    #[arg(long, value_name = "FILE", group = "change")]
    body_file: Option<PathBuf>,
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

/// An issue in `kit issue ls`.
#[derive(Deserialize, Serialize)]
struct Listed {
    number: u64,
    state: String,
    title: String,
    #[serde(default)]
    labels: Vec<Label>,
    user: User,
    updated_at: String,
    html_url: String,
    #[serde(default, skip_serializing)]
    pull_request: Option<Value>,
}

#[derive(Deserialize, Serialize)]
struct Label {
    #[serde(skip_serializing)]
    id: u64,
    name: String,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    // The preview files nothing, so it needs neither a repository nor tea.
    if let Command::File(args) = &command
        && matches!(args.last, Some(None))
    {
        return preview(ctx);
    }
    let repo = match &command {
        Command::File(args) => Repo::named(ctx, args.repo.as_deref())?,
        _ => Repo::find(ctx)?,
    };
    match command {
        Command::Ls { state, label, query, limit } => {
            list(ctx, &repo, state, label.as_deref(), query.as_deref(), limit)
        }
        Command::File(args) => file(ctx, &repo, args),
        Command::Show { number, comments, select } => {
            let comments = comments || crate::output::field_wanted("comments");
            show(ctx, &repo, number, comments, select)
        }
        Command::Comment(args) => {
            comment_command(&repo, args, |repo, number| read(repo, number).map(drop))?
                .print(ctx.json)
        }
        Command::Edit(args) => edit(ctx, &repo, args),
        Command::Close { number, comment: before } => {
            let text = before.text()?;
            let issue = read(&repo, number)?;
            if issue.state != "open" {
                bail!("#{number} is already {}", issue.state);
            }
            let commented = text.map(|text| comment(&repo, number, &text)).transpose()?;
            // A state-only change needs no content_version, which would fail it after an edit
            // of the body made since the read.
            let url = commented.map(|commented| commented.url);
            let issue =
                patch(&repo, number, json!({ "state": "closed" })).map_err(|error| match &url {
                    Some(url) => error.context(format!(
                        "closing #{number} failed and it may still be open (kit issue show \
                         {number}); {url} stays"
                    )),
                    None => error,
                })?;
            done(&issue, "closed", url).print(ctx.json)
        }
        Command::New { title, body } => {
            let body = body.text()?;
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

/// The line before a read of the other kind than the command names: on stderr with --json,
/// which keeps stdout one JSON value.
pub(crate) fn other_kind(ctx: &Ctx, number: u64, what: &str) {
    match ctx.json {
        true => eprintln!("#{number} is {what}:"),
        false => println!("#{number} is {what}:"),
    }
}

fn patch(repo: &Repo, number: u64, change: Value) -> Result<Issue> {
    serde_json::from_value(repo.send("PATCH", &path(number), &change)?).context("reading the issue")
}

fn done(issue: &Issue, action: &'static str, detail: Option<String>) -> Done {
    Done { number: issue.number, action, url: issue.html_url.clone(), detail }
}

fn list(
    ctx: &Ctx,
    repo: &Repo,
    state: State,
    label: Option<&str>,
    query: Option<&str>,
    limit: Option<u64>,
) -> Result<()> {
    if query.is_some_and(|text| text.trim().is_empty()) {
        return Err(usage("--query is empty"));
    }
    let mut endpoint =
        format!("repos/{{owner}}/{{repo}}/issues?state={}&type=issues", state.query());
    if let Some(name) = label {
        // Gitea ignores a label it does not have and lists every issue.
        let Some(label) = find_label(repo, name)? else {
            return Err(usage(format!("{} has no label {name:?}", repo.slug)));
        };
        endpoint
            .push_str(&format!("&labels={}", utf8_percent_encode(&label.name, NON_ALPHANUMERIC)));
    }
    if let Some(text) = query {
        endpoint.push_str(&format!("&q={}", utf8_percent_encode(text, NON_ALPHANUMERIC)));
    }
    // Gitea lists newest first, but a search (--query) ranks its own way.
    let want = limit.filter(|_| query.is_none()).map(|n| n as usize);
    let mut issues: Vec<Listed> =
        repo.pages_up_to(&endpoint, want, |issue: &Listed| issue.pull_request.is_none())?;
    issues.sort_by_key(|issue| Reverse(issue.number));
    issues.truncate(limit.map_or(usize::MAX, |n| n as usize));
    if ctx.json {
        return print_json(&issues);
    }
    for issue in &issues {
        let mut line = format!("#{} {}", issue.number, issue.title);
        if !issue.labels.is_empty() {
            let names: Vec<&str> = issue.labels.iter().map(|label| label.name.as_str()).collect();
            line.push_str(&format!(" [{}]", names.join(", ")));
        }
        line.push_str(&format!("  {}", minute(&issue.updated_at)));
        if issue.state != "open" {
            line.push_str(&format!(" {}", issue.state));
        }
        println!("{line}");
    }
    Ok(())
}

fn show(ctx: &Ctx, repo: &Repo, number: u64, with_comments: bool, select: Select) -> Result<()> {
    let issue: Issue =
        serde_json::from_value(repo.get(&path(number))?).context("reading the issue")?;
    // A read of the other kind prints it, as `kit pr show N --body` does, the body standing
    // for the issue's.
    if issue.pull_request.is_some() {
        other_kind(ctx, number, "a pull request");
        let (comments, body) = (with_comments, true);
        let show = crate::pr::Command::Show { number: Some(number), comments, body, select };
        return crate::pr::run(ctx, show);
    }
    let select = &select;
    let comments = if with_comments { comments(repo, number)? } else { Vec::new() };
    let body = issue.body.trim_end();
    let headings = markdown::outline(body);
    let picks = match select.section.is_empty() {
        true => None,
        false => Some(body::pick(&headings, &select.section, &format!("#{number}"))?),
    };
    if ctx.json {
        let mut value = serde_json::to_value(&issue)?;
        if with_comments {
            value["comments"] = serde_json::to_value(&comments)?;
        }
        if let Some(picks) = &picks {
            value["sections"] = body::json_sections(body, &headings, picks);
        }
        return print_json(&value);
    }
    let first = format!("#{} {} {}  {}", issue.number, issue.state, issue.title, issue.html_url);
    let mut command = format!("kit issue show {number}");
    if with_comments {
        command.push_str(" --comments");
    }
    if let Some(flag) = body::project_flag(ctx) {
        command.push(' ');
        command.push_str(&flag);
    }
    let rendered: Vec<String> = comments.iter().map(Comment::rendered).collect();
    let input = body::Input {
        body: Some(body),
        headings: &headings,
        picks: picks.as_deref(),
        comments: &rendered,
        select,
        command: &command,
        whole: "",
    };
    body::print(&first, &input);
    Ok(())
}

fn edit(ctx: &Ctx, repo: &Repo, args: EditArgs) -> Result<()> {
    let issue = read(repo, args.number)?;
    let files = (args.old_file.as_deref(), args.new_file.as_deref());
    let replaced = replaced(&issue.body, args.replace.as_deref(), files, issue.number)?;
    let (body, action, detail) = if let Some((body, detail)) = replaced {
        (body, "replaced", detail)
    } else if let Some(file) = &args.body_file {
        let body = read_body_file(file)?;
        (body, "rewrote", format!("the body from {}", file.display()))
    } else if let Some(text) = &args.tick {
        let (body, line) = tick(&issue.body, text, issue.number)?;
        (body, "ticked", line)
    } else {
        unreachable!("clap requires a change")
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

/// The body with the one unticked task list item whose line contains `text` ticked, and that
/// line.
fn tick(body: &str, text: &str, number: u64) -> Result<(String, String)> {
    if text.is_empty() {
        return Err(usage("--tick: TEXT is empty"));
    }
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let item = |line: &str, ticked: bool| {
        checkbox(line).is_some_and(|at| (line.as_bytes()[at + 1] != b' ') == ticked)
            && line.contains(text)
    };
    let found: Vec<usize> = (0..lines.len()).filter(|&i| item(lines[i], false)).collect();
    let index = match found.as_slice() {
        [index] => *index,
        [] if lines.iter().any(|line| item(line, true) || item(&untick(line), false)) => {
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
    let at = checkbox(lines[index]).expect("found as an item") + 1;
    let ticked = format!("{}x{}", &lines[index][..at], &lines[index][at + 1..]);
    let line = ticked.trim().to_owned();
    let mut body = String::with_capacity(body.len());
    for (i, original) in lines.iter().enumerate() {
        body.push_str(if i == index { &ticked } else { original });
    }
    Ok((body, line))
}

/// A ticked item's line with its box unticked, so a TEXT that includes `[ ]` finds it.
fn untick(line: &str) -> String {
    match checkbox(line) {
        Some(at) => format!("{} {}", &line[..=at], &line[at + 2..]),
        None => line.to_owned(),
    }
}

/// The byte offset of the `[` of a task list item's box, `[ ]`, `[x]` or `[X]`, after a `-`,
/// `*` or `+` bullet or a `1.` or `1)` number, at any indent.
fn checkbox(line: &str) -> Option<usize> {
    let rest = line.trim_start();
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let rest = match digits {
        0 => rest.strip_prefix(['-', '*', '+'])?,
        1..=9 => rest[digits..].strip_prefix(['.', ')'])?,
        _ => return None,
    };
    let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    let rest = &rest[spaces..];
    let boxed = ["[ ]", "[x]", "[X]"].iter().any(|mark| rest.starts_with(mark));
    // GFM wants white space or the end of the line after the box.
    let after = rest.as_bytes().get(3).is_none_or(u8::is_ascii_whitespace);
    (spaces > 0 && boxed && after).then(|| line.len() - rest.len())
}

/// Words too common to tell two titles apart.
const STOP_WORDS: &[&str] = &[
    "and", "are", "but", "can", "does", "doesn", "for", "from", "has", "have", "into", "its",
    "not", "the", "that", "this", "was", "when", "with",
];

/// An open issue whose title shares words with the one being filed.
#[derive(Deserialize, Serialize)]
struct Candidate {
    number: u64,
    title: String,
    created_at: String,
    html_url: String,
    /// The shared words over the words of the shorter title.
    #[serde(default)]
    overlap: f64,
    #[serde(default, skip_serializing)]
    pull_request: Option<Value>,
}

fn file(ctx: &Ctx, repo: &Repo, args: FileArgs) -> Result<()> {
    let needs = "kit issue file needs --title and --body TEXT or --body-file F; only --last \
                 without an ID previews without them";
    let title = args.title.ok_or_else(|| usage(needs))?;
    // One line with single spaces, for the issue, the search and the bold line of --to alike.
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(usage("--title is empty"));
    }
    let text = optional_text(args.body, args.body_file.as_deref())?;
    let text = text.ok_or_else(|| usage(needs))?;
    if let (true, Some(file)) = (text.trim().is_empty(), &args.body_file) {
        return Err(usage(format!("--body-file {} is empty", file.display())));
    }
    let mut appended = Appended::default();
    if let Some(Some(id)) = &args.last {
        let last = pinned(ctx, id)?;
        appended.markdown.push_str(&last.markdown);
        appended.lines.push(match &last.event {
            Some(event) => format!("the hook event {event} at {} on {}", last.time, last.command),
            None => format!(
                "the failed call {} (exit {} at {}, {} stderr lines)",
                last.command,
                last.exit,
                last.time,
                last.stderr.len()
            ),
        });
        appended.json.insert("last".into(), last.json());
    }
    // An issue about kit names the build, the machine and the project, so its reader need not
    // reproduce the bug to learn which kit hit it.
    if is_toolkit(&repo.slug) {
        context(ctx, &mut appended);
    }
    let body = format!("{}\n\n---\n{}{}\n", text.trim_end(), appended.markdown, footer(ctx));
    if let Some(number) = args.to {
        read(repo, number)?;
        let body = format!("**{}**\n\n{body}", escape(&title));
        return report(comment(repo, number, &body)?, appended, ctx.json);
    }
    let _lock =
        slot::issue_file(&repo.slug, Duration::from_secs(args.timeout)).map_err(|error| {
            if error.is::<slot::Busy>() {
                anyhow!(
                    "another kit issue file for {} is still running after {}s; nothing was filed: \
                 rerun the same command, not with --new",
                    repo.slug,
                    args.timeout
                )
            } else {
                error
            }
        })?;
    if !args.new {
        let similar = similar(repo, &title)?;
        if !similar.is_empty() {
            if ctx.json {
                print_json(&similar)?;
            } else {
                for issue in &similar {
                    let date = issue.created_at.get(..10).unwrap_or(&issue.created_at);
                    println!("#{} {date} {}", issue.number, issue.title);
                }
            }
            bail!(
                "similar open issues in {}: {}; comment on one with --to N, or file anyway with --new",
                repo.slug,
                similar.len()
            );
        }
    }
    let mut new = json!({ "title": title, "body": body });
    let mut warning = None;
    if let Some(name) = &args.label {
        match find_label(repo, name)? {
            Some(label) => new["labels"] = json!([label.id]),
            None => warning = Some(format!("warning: {} has no label {name:?}", repo.slug)),
        }
    }
    let issue = repo.send("POST", "repos/{owner}/{repo}/issues", &new)?;
    let issue: Issue = serde_json::from_value(issue).context("reading the new issue")?;
    report(done(&issue, "created", warning), appended, ctx.json)
}

/// What `kit issue file` adds to the text above the footer, and how it tells the agent.
#[derive(Default)]
struct Appended {
    markdown: String,
    /// The `appended` object of `--json`.
    json: serde_json::Map<String, Value>,
    /// The lines printed after the result.
    lines: Vec<String>,
}

/// What `kit issue file` did, then what it added to the text.
fn report(done: Done, appended: Appended, json: bool) -> Result<()> {
    if json {
        let mut value = serde_json::to_value(&done)?;
        if !appended.json.is_empty() {
            value["appended"] = Value::Object(appended.json);
        }
        return print_json(&value);
    }
    done.print(false)?;
    for line in &appended.lines {
        println!("appended: {line}");
    }
    Ok(())
}

/// kit's own repository in Gitea.
const KIT_REPO: &str = kit_repo!();

/// Whether `slug` is kit's own repository: another owner's `toolkit` gets no host name or
/// project root.
fn is_toolkit(slug: &str) -> bool {
    slug.eq_ignore_ascii_case(KIT_REPO)
}

/// The kit that files, the system and host it runs on, and the project it ran in.
fn context(ctx: &Ctx, appended: &mut Appended) {
    let project = match &ctx.project {
        Some(project) => format!("{} at {}", project.name, project.root.display()),
        None => "none".into(),
    };
    let items = [
        ("kit", crate::VERSION.to_owned()),
        ("system", format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)),
        ("host", crate::checks::machine()),
        ("project", project),
    ];
    let mut line = Vec::new();
    for (name, value) in items {
        appended.markdown.push_str(&format!("- {name}: {value}\n"));
        line.push(format!("{name} {value}"));
        appended.json.insert(name.into(), value.into());
    }
    appended.markdown.push('\n');
    appended.lines.push(line.join("; "));
}

/// A failed kit call as `kit issue file --last` files it.
struct Last {
    /// The Markdown that goes above the context list.
    markdown: String,
    /// The first 8 hex digits of the Markdown's SHA-256, which `--last ID` names, so what is
    /// filed is what the preview showed.
    id: String,
    command: String,
    exit: i32,
    time: String,
    root: Option<PathBuf>,
    stderr: Vec<String>,
    /// The hook's event (`ran`, `again`, `error`) for an entry of `kit hook`.
    event: Option<String>,
}

impl Last {
    /// `entry`, a call in the project named `project`, with its secrets masked again: a line
    /// with the project, the local time and the exit code, and a `text` block with its command
    /// line and last stderr lines.
    fn new(project: &str, entry: journal::Entry) -> Last {
        let mut entry = entry.redacted();
        if let Some(hook) = entry.hook.take() {
            return Last::hook(project, entry, hook);
        }
        let mut command: Vec<String> =
            std::iter::once("kit".into()).chain(entry.args.iter().map(|arg| word(arg))).collect();
        if entry.more > 0 {
            command.push(format!("…{} more", entry.more));
        }
        let command = command.join(" ");
        let time = journal::local_time(entry.time);
        let mut lines = vec![format!("$ {command}")];
        lines.extend(entry.stderr.iter().cloned());
        // A fence longer than any run of backticks inside it.
        let longest = lines.iter().flat_map(|line| line.split(|c| c != '`')).map(str::len).max();
        let fence = "`".repeat(longest.unwrap_or(0).max(2) + 1);
        // A shortened command line cannot be run as it stands.
        let cut = if entry.cut { " The command line is shortened at `…`." } else { "" };
        let markdown = format!(
            "A kit call failed in {project} at {time}, exit {}:{cut}\n\n\
             {fence}text\n{}\n{fence}\n\n",
            entry.exit,
            lines.join("\n")
        );
        Last {
            id: digest_id(&markdown),
            markdown,
            command,
            exit: entry.exit,
            time,
            root: entry.project.map(|place| place.root),
            stderr: entry.stderr,
            event: None,
        }
    }

    /// An event of `kit hook`: a line with the project, the time, the class ids and one fixed
    /// sentence for the event, and a `text` block with the skeleton of the agent's command line.
    fn hook(project: &str, entry: journal::Entry, hook: journal::Hook) -> Last {
        let time = journal::local_time(entry.time);
        let classes = hook.classes.join(" ");
        let error = hook.error.map(|error| error.described(hook.at.as_deref()));
        let what = match (hook.event.as_str(), &error) {
            ("ran", _) => format!(
                "a command of the class [{classes}] ran as it was within 2 minutes of the hook's denial that named the class's kit form"
            ),
            ("again", _) => format!(
                "a command of the class [{classes}] came again after the hook's hint that named the class's kit form"
            ),
            (_, Some(error)) => format!("kit hook failed on a command and let it run ({error})"),
            (event, None) => format!("kit hook: {event}"),
        };
        // The skeleton is one line within 300 characters, so `appended:` stays one line, and it
        // holds no backtick.
        let cut = if entry.cut { " It is cut at `…`." } else { "" };
        let markdown = format!(
            "In {project} at {time}, {what}. The command is shown by its skeleton: operators, \
             keywords, known programs and subcommands, and `…` for everything else.{cut}\
             \n\n```text\n$ {}\n```\n\n",
            hook.skeleton
        );
        Last {
            id: digest_id(&markdown),
            markdown,
            command: hook.skeleton,
            exit: entry.exit,
            time,
            root: entry.project.map(|place| place.root),
            stderr: error.into_iter().collect(),
            event: Some(hook.event),
        }
    }

    /// The `appended.last` object of `--json`.
    fn json(&self) -> Value {
        let mut value = json!({ "id": self.id, "command": self.command, "exit": self.exit,
                "time": self.time, "root": self.root, "stderr": self.stderr });
        if let Some(event) = &self.event {
            value["hook"] = event.as_str().into();
        }
        value
    }
}

/// The first 8 hex digits of `markdown`'s SHA-256.
fn digest_id(markdown: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, markdown.as_bytes());
    digest.as_ref()[..4].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The ID `--last` gives `entry`, a call the journal just wrote in the project named
/// `project`.
pub fn last_id(project: &str, entry: journal::Entry) -> String {
    Last::new(project, entry).id
}

/// The failed calls `kit issue file --last` shows, so a kit bug stays in reach after a check or
/// two that failed since.
const SHOWN: usize = 3;

/// The current project's name and its failed kit calls on this machine, newest first.
fn failures(ctx: &Ctx) -> Result<(&str, impl Iterator<Item = Last>)> {
    let project = ctx.project.as_ref().ok_or_else(|| usage_project("--last: not in a project"))?;
    let entries = journal::failures(project).context("reading kit's journal")?;
    let name = project.name.as_str();
    Ok((name, entries.into_iter().map(move |entry| Last::new(name, entry))))
}

/// `kit issue file --last` without an ID: the newest failed calls as they would be filed, each
/// with its ID. Files nothing, and exits 2 when there is no such call.
fn preview(ctx: &Ctx) -> Result<()> {
    let (project, failures) = failures(ctx)?;
    let shown: Vec<Last> = failures.take(SHOWN).collect();
    if shown.is_empty() {
        return Err(usage(format!(
            "--last: no failed kit call or kit hook event recorded in {project} on this machine"
        )));
    }
    if ctx.json {
        let values: Vec<Value> = shown
            .into_iter()
            .map(|last| {
                let mut value = last.json();
                value["markdown"] = last.markdown.into();
                value
            })
            .collect();
        return print_json(&values);
    }
    for last in &shown {
        println!("{}", last.markdown.trim_end());
        println!("--last {}\n", last.id);
    }
    println!("nothing filed: check the text, then add --last ID of the call to file it");
    Ok(())
}

/// The failed call of the current project whose ID is `id`; exits 2 when none has it.
fn pinned(ctx: &Ctx, id: &str) -> Result<Last> {
    let (project, mut failures) = failures(ctx)?;
    let id = id.to_ascii_lowercase();
    failures.find(|last| last.id == id).ok_or_else(|| {
        usage(format!(
            "--last {id}: no failed kit call or kit hook event in {project} on this machine has \
             this ID; see the newest with kit issue file --last; nothing was filed"
        ))
    })
}

/// Where the bug was found: the current project's slug, or its name without an origin, and
/// its HEAD.
fn footer(ctx: &Ctx) -> String {
    let Some(project) = &ctx.project else {
        return "Filed with kit issue file outside any project.".into();
    };
    let place = project.slug.as_deref().unwrap_or(&project.name);
    match project.git.then(|| git(project.repo_root(), &["rev-parse", "HEAD"]).ok()).flatten() {
        Some(head) => format!("Filed with kit issue file from {place} at {head}."),
        None => format!("Filed with kit issue file from {place}."),
    }
}

/// `text` with Markdown's inline marks escaped, so a title shows as typed inside `**`.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~' | '|' | '&') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// The lowercase words of a title, without short and common ones.
fn title_words(title: &str) -> BTreeSet<String> {
    title
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|word| word.chars().count() >= 3 && !STOP_WORDS.contains(&word.as_str()))
        .collect()
}

/// The open issues whose titles are similar, most similar first. Every open issue is listed:
/// the listing reads the database, while a search would miss issues the indexer has not taken
/// yet. Two titles are similar when they share at least half the words of the shorter one, and
/// at least two words unless it has one.
fn similar(repo: &Repo, title: &str) -> Result<Vec<Candidate>> {
    let words = title_words(title);
    let open: Vec<Candidate> = repo.pages("repos/{owner}/{repo}/issues?state=open&type=issues")?;
    let mut similar: Vec<Candidate> = open
        .into_iter()
        .filter(|issue| issue.pull_request.is_none())
        .filter_map(|mut issue| {
            let theirs = title_words(&issue.title);
            let shared = words.intersection(&theirs).count();
            let shorter = words.len().min(theirs.len());
            if shorter == 0 || shared * 2 < shorter || (shared < 2 && shorter > 1) {
                return None;
            }
            issue.overlap = shared as f64 / shorter as f64;
            Some(issue)
        })
        .collect();
    similar.sort_by(|a, b| b.overlap.total_cmp(&a.overlap).then(b.number.cmp(&a.number)));
    Ok(similar)
}

/// The repository's label named `name`, ignoring case, looked for on every page.
fn find_label(repo: &Repo, name: &str) -> Result<Option<Label>> {
    let name = name.to_lowercase();
    for page in 1.. {
        let list = repo.get(&format!("repos/{{owner}}/{{repo}}/labels?limit=50&page={page}"))?;
        let labels: Vec<Label> = serde_json::from_value(list).context("reading the labels")?;
        if labels.is_empty() {
            break;
        }
        if let Some(label) = labels.into_iter().find(|label| label.name.to_lowercase() == name) {
            return Ok(Some(label));
        }
    }
    Ok(None)
}
