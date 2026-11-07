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
    /// The last commit's UTC time, `2026-11-07 12:00`.
    committed: Option<String>,
    subject: Option<String>,
    pr: Option<PullRow>,
    /// Gitea was asked for this branch: false for the base branch, a detached HEAD and a
    /// repository without an origin, which have no PR to look for.
    pr_looked_up: bool,
    /// Looked up and found in neither page read: `pr: null` means no recent PR, an older closed
    /// one may exist.
    pr_recent_only: bool,
    /// Looked up, but Gitea could not be read in full, so `pr: null` may be wrong.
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

/// A PR as `GET pulls` lists it.
#[derive(Deserialize)]
struct Pull {
    number: u64,
    state: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    mergeable: bool,
    head: Head,
}

#[derive(Deserialize)]
struct Head {
    #[serde(rename = "ref")]
    name: String,
    #[serde(default)]
    label: Option<String>,
    /// The repository the branch is in; a fork's differs.
    repo: Option<HeadRepo>,
}

#[derive(Deserialize)]
struct HeadRepo {
    full_name: String,
}

impl Pull {
    /// Whether the PR is from `branch`.
    fn is_of(&self, branch: &str) -> bool {
        self.head.name == branch || self.head.label.as_deref() == Some(branch)
    }
}

pub fn run(ctx: &Ctx, project: &Project, all: bool, timeout: u64) -> Result<()> {
    let (root, config) = (project.repo_root(), &project.config.task);
    let deadline = deadline(Duration::from_secs(timeout))?;
    let base = Base::find(root, config)?;
    let listed = worktrees(root)?;
    let main = listed.first().context("git lists no worktrees")?.path.clone();
    let template = config.worktrees.as_deref().unwrap_or(".claude/worktrees");
    let shared = shared_dir(&main, template)?;
    let chosen: Vec<&Worktree> = listed
        .iter()
        .enumerate()
        .filter(|&(at, worktree)| {
            all || (at > 0 && task_name(&main, template, &worktree.path).is_some())
        })
        .map(|(_, worktree)| worktree)
        .collect();
    if chosen.is_empty() {
        if ctx.json {
            return print_json(&Vec::<Row>::new());
        }
        println!("no task worktrees in {}", shared.display());
        return Ok(());
    }
    let against = base_ref(root, &base, config);
    // The base branch has no PR to look for: origin's default branch and the configured base,
    // else main and master.
    let head = git(root, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).ok();
    let default = head.as_deref().and_then(|head| head.strip_prefix("refs/remotes/origin/"));
    let mut skip: Vec<&str> = default.into_iter().chain(config.base.as_deref()).collect();
    if skip.is_empty() {
        skip = vec!["main", "master"];
    }
    let branches: Vec<&str> = match base {
        Base::Origin => chosen
            .iter()
            .filter_map(|worktree| worktree.branch.as_deref())
            .filter(|branch| !skip.contains(branch))
            .collect(),
        Base::Local(_) => Vec::new(),
    };
    let read = pulls(ctx, &branches, deadline);
    let rows: Vec<Row> = chosen
        .iter()
        .map(|worktree| {
            let mut row = row(worktree, &main, template, against.as_deref(), &read.found);
            row.pr_looked_up =
                worktree.branch.as_deref().is_some_and(|branch| branches.contains(&branch));
            // A branch without a PR in what was read: unknown where a request failed or the
            // open page was full, which an open PR may lie beyond.
            let unmatched = row.pr_looked_up && row.pr.is_none();
            row.pr_unknown = unmatched && (!read.complete || read.open_full);
            row.pr_recent_only = unmatched && !row.pr_unknown;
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

/// The ref the commits are counted against, read without the network: origin's default branch
/// as the last fetch left it (`origin/HEAD`, else `[task] base`, `main` or `master` of origin),
/// or the local base branch without an origin. None when the repository has no such ref.
fn base_ref(root: &Path, base: &Base, config: &TaskConfig) -> Option<String> {
    let Base::Origin = base else { return base.fetch(root).ok().map(|(_, reference)| reference) };
    let head = git(root, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).ok();
    if let Some(head) =
        head.filter(|head| git(root, &["rev-parse", "--verify", "-q", head]).is_ok())
    {
        return Some(head);
    }
    let named = config.base.iter().map(String::as_str).chain(["main", "master"]);
    named
        .map(|branch| format!("refs/remotes/origin/{branch}"))
        .find(|reference| git(root, &["rev-parse", "--verify", "-q", reference]).is_ok())
}

/// PRs a request lists, the most Gitea answers with (`limit=50`).
const PAGE: usize = 50;

/// What `pulls` read.
struct Read {
    found: Vec<Pull>,
    /// The open page held as many PRs as asked for, so more may exist.
    open_full: bool,
    /// False when the closed page was needed but a request failed or the deadline passed.
    complete: bool,
}

/// The PRs of this repository that can be the `branches`': the open ones (one page of 50), then,
/// only when a branch has no open PR, the most recently updated closed and merged ones (one page
/// of 50). Nothing is asked when `branches` is empty. A request that fails or finds `deadline`
/// passed (checked before each request) leaves `complete` false, with a warning on stderr.
fn pulls(ctx: &Ctx, branches: &[&str], deadline: Instant) -> Read {
    let mut read = Read { found: Vec::new(), open_full: false, complete: true };
    if branches.is_empty() {
        return read;
    }
    let mut ask = || -> Result<()> {
        let repo = Repo::find(ctx)?;
        for state in ["open", "closed"] {
            if state == "closed" {
                let open = |branch: &&str| read.found.iter().any(|pull| pull.is_of(branch));
                if branches.iter().all(open) {
                    break;
                }
            }
            if Instant::now() >= deadline {
                bail!("--timeout reached; the {state} PRs are left out");
            }
            let query = format!(
                "repos/{{owner}}/{{repo}}/pulls?state={state}&sort=recentupdate&limit=50&page=1"
            );
            let mut list: Vec<Pull> =
                serde_json::from_value(repo.get(&query)?).context("reading the pull requests")?;
            if state == "open" && list.len() >= PAGE {
                read.open_full = true;
                eprintln!("kit: warning: {PAGE} or more open PRs: only the newest {PAGE} read");
            }
            // Only this repository's own branches, as `kit pr` takes them.
            list.retain(|pull| {
                pull.head
                    .repo
                    .as_ref()
                    .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&repo.slug))
            });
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
    main: &Path,
    template: &str,
    against: Option<&str>,
    pulls: &[Pull],
) -> Row {
    let path = &worktree.path;
    let name = task_name(main, template, path)
        .unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let pr = worktree.branch.as_deref().and_then(|branch| {
        let of = |pull: &&Pull| pull.is_of(branch);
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
        row.committed = time.parse().ok().map(utc_minute);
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
            parts.push(format!("#{} {}{detail}", pr.number, pr.state));
        }
        (None, true) => parts.push("no recent PR".to_owned()),
        (None, false) => {}
    }
    parts.join("  ")
}

/// A Unix time as UTC `2026-11-07 12:00`.
fn utc_minute(seconds: i64) -> String {
    let time = seconds as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and gmtime_r writes only into the
    // tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&time, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}
