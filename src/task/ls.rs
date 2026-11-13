//! `kit task ls`: the task worktrees at a glance, so no loop of `git -C` calls is needed.

use super::*;
use crate::output::deadline;
use crate::project::Project;
use std::time::{Duration, Instant};

/// One worktree of `kit task ls`.
#[derive(Serialize)]
struct Row {
    /// The task's name, else the folder's.
    name: String,
    path: PathBuf,
    /// The branch checked out; none on a detached HEAD.
    branch: Option<String>,
    /// The main checkout of the repository.
    main: bool,
    /// git lists the worktree but its folder is gone.
    stale: bool,
    /// Commits on HEAD that the base branch lacks.
    ahead: Option<u64>,
    /// Commits on the base branch that HEAD lacks.
    behind: Option<u64>,
    /// Files `git status` lists: modified, staged or untracked.
    uncommitted: Option<u64>,
    /// The last commit's local time, `2026-11-07 12:00`.
    committed: Option<String>,
    subject: Option<String>,
    pr: Option<PullRow>,
    /// Gitea was asked for this branch: false for the base branch, a detached HEAD and a
    /// repository without an origin, which have no PR to look for.
    pr_looked_up: bool,
    /// Looked up and found in neither page read: `pr: null` means no recent PR, an older closed
    /// one may exist.
    pr_recent_only: bool,
    /// Looked up and no open PR found, but Gitea could not be read in full (a request failed or
    /// the deadline passed) or had 50 or more open PRs: `pr`, null or a closed one, may be wrong.
    pr_unknown: bool,
}

/// The branch's PR: the open one, else the most recently updated.
#[derive(Serialize)]
struct PullRow {
    number: u64,
    /// `open`, `closed` or `merged`.
    state: &'static str,
    /// Whether Gitea can merge it as it is; only an open PR has a meaning for it.
    mergeable: bool,
}

pub fn run(ctx: &Ctx, project: &Project, all: bool, timeout: u64) -> Result<()> {
    let (root, config) = (project.repo_root(), &project.config.task);
    let deadline = deadline(Duration::from_secs(timeout))?;
    let base = Base::find(root, config)?;
    let listed = worktrees(root)?;
    let main = listed.first().context("git lists no worktrees")?.path.clone();
    let template = config.worktrees.as_deref().unwrap_or(".claude/worktrees");
    let shared = shared_dir(&main, template)?;
    // Each worktree with its task name, worked out once.
    let chosen: Vec<(&Worktree, Option<String>)> = listed
        .iter()
        .enumerate()
        .map(|(at, worktree)| (at, worktree, task_name(&main, template, &worktree.path)))
        .filter(|(at, _, name)| all || (*at > 0 && name.is_some()))
        .map(|(_, worktree, name)| (worktree, name))
        .collect();
    if chosen.is_empty() {
        if ctx.json {
            return print_json(&Vec::<Row>::new());
        }
        println!("no task worktrees in {}", shared.display());
        return Ok(());
    }
    let default = origin_default(root);
    let against = base_ref(root, &base, config, default.as_deref());
    // The base branch has no PR to look for: origin's default branch, the configured base, main
    // and master.
    let skip: Vec<&str> = default
        .as_deref()
        .into_iter()
        .chain(config.base.as_deref())
        .chain(["main", "master"])
        .collect();
    let branches: Vec<&str> = match base {
        Base::Origin => chosen
            .iter()
            .filter_map(|(worktree, _)| worktree.branch.as_deref())
            .filter(|branch| !skip.contains(branch))
            .collect(),
        Base::Local(_) => Vec::new(),
    };
    let read = pulls(ctx, &branches, deadline);
    let rows: Vec<Row> = chosen
        .into_iter()
        .map(|(worktree, name)| {
            let mut row = row(worktree, name, &main, against.as_deref(), &read.found);
            row.pr_looked_up =
                worktree.branch.as_deref().is_some_and(|branch| branches.contains(&branch));
            // A branch without an open PR in what was read: unknown where a request failed or
            // the open PRs were not all read, since an open PR may lie beyond.
            let unopened = row.pr_looked_up && row.pr.as_ref().is_none_or(|pr| pr.state != "open");
            row.pr_unknown = unopened && (!read.complete || read.open_full);
            row.pr_recent_only = row.pr_looked_up && row.pr.is_none() && !row.pr_unknown;
            row
        })
        .collect();
    if ctx.json {
        return print_json(&rows);
    }
    if against.is_none() {
        let why = match base {
            Base::Origin => "origin's default branch was never fetched",
            Base::Local(_) => "no main or master branch",
        };
        println!("no base to count commits against ({why}): ahead and behind are left out");
    }
    for row in &rows {
        println!("{}", line(row));
    }
    Ok(())
}

/// Origin's default branch as the last fetch left it: the branch `origin/HEAD` names, when that
/// ref exists.
fn origin_default(root: &Path) -> Option<String> {
    let head = git(root, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).ok()?;
    git(root, &["rev-parse", "--verify", "-q", &head]).ok()?;
    head.strip_prefix("refs/remotes/origin/").map(str::to_owned)
}

/// The ref the commits are counted against, read without the network: origin's `default` branch
/// (else `[task] base`, `main` or `master` of origin), or the local base branch without an
/// origin. None when the repository has no such ref.
fn base_ref(
    root: &Path,
    base: &Base,
    config: &TaskConfig,
    default: Option<&str>,
) -> Option<String> {
    let Base::Origin = base else { return base.fetch(root).ok().map(|(_, reference)| reference) };
    if let Some(default) = default {
        return Some(format!("refs/remotes/origin/{default}"));
    }
    let named = config.base.iter().map(String::as_str).chain(["main", "master"]);
    named
        .map(|branch| format!("refs/remotes/origin/{branch}"))
        .find(|reference| git(root, &["rev-parse", "--verify", "-q", reference]).is_ok())
}

/// What `pulls` read.
struct Read {
    found: Vec<pr::Pull>,
    /// Gitea had `pr::RECENT` or more open PRs, so an open one may lie beyond those read.
    open_full: bool,
    /// False when a request it needed failed or found the deadline passed.
    complete: bool,
}

/// The PRs of this repository that can be the `branches`': the open ones (the newest 50), then,
/// only when a branch has no open PR, the most recently updated closed and merged ones (50).
/// Nothing is asked when `branches` is empty. `deadline` is checked before each state and ends
/// each request; a request that fails or finds it passed leaves `complete` false, with a warning
/// on stderr.
fn pulls(ctx: &Ctx, branches: &[&str], deadline: Instant) -> Read {
    let mut read = Read { found: Vec::new(), open_full: false, complete: true };
    if branches.is_empty() {
        return read;
    }
    let mut ask = || -> Result<()> {
        let repo = Repo::find(ctx)?.until(deadline);
        for state in ["open", "closed"] {
            if state == "closed" {
                let open = |branch: &&str| read.found.iter().any(|pull| pull.is_from(branch));
                if branches.iter().all(open) {
                    break;
                }
            }
            if Instant::now() >= deadline {
                bail!("--timeout reached; the {state} PRs are left out");
            }
            let (list, full) = pr::recent(&repo, state)?;
            if state == "open" && full {
                read.open_full = true;
                let n = pr::RECENT;
                eprintln!("kit: warning: {n} or more open PRs: only the newest {n} read");
            }
            read.found.extend(list);
        }
        Ok(())
    };
    if let Err(error) = ask() {
        eprintln!("kit: warning: PRs not all read: {error:#}");
        read.complete = false;
    }
    read
}

fn row(
    worktree: &Worktree,
    name: Option<String>,
    main: &Path,
    against: Option<&str>,
    pulls: &[pr::Pull],
) -> Row {
    let path = &worktree.path;
    let name =
        name.unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let pr = worktree.branch.as_deref().and_then(|branch| {
        let of = |pull: &&pr::Pull| pull.is_from(branch);
        let open = pulls.iter().filter(of).find(|pull| pull.state == "open");
        open.or_else(|| pulls.iter().find(of)).map(|pull| PullRow {
            number: pull.number,
            state: match (pull.merged, pull.state.as_str()) {
                (true, _) => "merged",
                (_, "open") => "open",
                _ => "closed",
            },
            mergeable: pull.mergeable,
        })
    });
    let mut row = Row {
        name,
        path: path.clone(),
        branch: worktree.branch.clone(),
        main: same(path, main) || path == main,
        stale: !path.is_dir(),
        ahead: None,
        behind: None,
        uncommitted: None,
        committed: None,
        subject: None,
        pr,
        pr_looked_up: false,
        pr_recent_only: false,
        pr_unknown: false,
    };
    if row.stale {
        return row;
    }
    if let Some(reference) = against {
        let range = format!("{reference}...HEAD");
        let counts = git(path, &["rev-list", "--left-right", "--count", &range]).ok();
        let mut numbers = counts.iter().flat_map(|text| text.split_whitespace());
        row.behind = numbers.next().and_then(|n| n.parse().ok());
        row.ahead = numbers.next().and_then(|n| n.parse().ok());
    }
    let status = git(path, &["--no-optional-locks", "status", "--porcelain"]).ok();
    row.uncommitted = status.map(|text| text.lines().count() as u64);
    let last = git(path, &["log", "-1", "--format=%ct\t%s"]).ok();
    if let Some((time, subject)) = last.as_deref().and_then(|text| text.split_once('\t')) {
        // Local time to the minute with its UTC offset: `YYYY-MM-DD HH:MM +HHMM`.
        let minute = |time: String| format!("{}{}", &time[..16], &time[19..]);
        row.committed = time.parse().ok().map(|secs| minute(crate::journal::local_time(secs)));
        row.subject = Some(subject.to_owned());
    }
    row
}

/// A row as a line: `NAME  BRANCH  +AHEAD -BEHIND  N uncommitted  TIME SUBJECT  PR`.
fn line(row: &Row) -> String {
    let mut parts = vec![match row.main {
        true => format!("{} (main checkout)", row.name),
        false => row.name.clone(),
    }];
    parts.push(row.branch.clone().unwrap_or_else(|| "(detached)".to_owned()));
    if row.stale {
        parts.push("stale: the folder is gone".to_owned());
    } else {
        if let (Some(ahead), Some(behind)) = (row.ahead, row.behind) {
            parts.push(format!("+{ahead} -{behind}"));
        }
        match row.uncommitted {
            Some(0) => parts.push("clean".to_owned()),
            Some(files) => parts.push(format!("{files} uncommitted")),
            None => {}
        }
        if let (Some(time), Some(subject)) = (&row.committed, &row.subject) {
            parts.push(format!("{time} {}", crate::output::cut(subject, 72)));
        }
    }
    match (&row.pr, row.pr_looked_up) {
        (None, true) if row.pr_unknown => parts.push("PR unknown".to_owned()),
        (Some(pr), _) => {
            let detail = match (pr.state, pr.mergeable) {
                ("open", true) => " mergeable",
                ("open", false) => " not mergeable",
                _ => "",
            };
            // A closed PR may hide an open one beyond what was read.
            let unsure = if row.pr_unknown { " (open PR unknown)" } else { "" };
            parts.push(format!("#{} {}{detail}{unsure}", pr.number, pr.state));
        }
        (None, true) => parts.push("no recent PR".to_owned()),
        (None, false) => {}
    }
    parts.join("  ")
}
