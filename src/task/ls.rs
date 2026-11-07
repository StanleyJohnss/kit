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
    /// Gitea was not asked, or not all of its PRs were read, so `pr: null` may be wrong.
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
    // The base branch and the main checkout's branch are no task's: they have no PR to look for,
    // and a branch with none makes kit read every page of the closed ones.
    let skip: Vec<&str> = against
        .as_deref()
        .and_then(|reference| reference.strip_prefix("refs/remotes/origin/"))
        .into_iter()
        .chain(listed[0].branch.as_deref())
        .collect();
    let branches: Vec<&str> = chosen
        .iter()
        .filter_map(|worktree| worktree.branch.as_deref())
        .filter(|branch| !skip.contains(branch))
        .collect();
    let (pulls, complete) = match &base {
        Base::Origin => pulls(ctx, &branches, deadline),
        Base::Local(_) => (Vec::new(), true),
    };
    let rows: Vec<Row> = chosen
        .iter()
        .map(|worktree| {
            let mut row = row(worktree, &main, template, against.as_deref(), &pulls);
            let asked = worktree.branch.as_deref().is_some_and(|branch| branches.contains(&branch));
            row.pr_unknown = !complete && asked && row.pr.is_none();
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
        println!("{}", line(row, matches!(base, Base::Origin)));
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

/// The closed pages kit reads when a branch still has no PR: 200 PRs, the most recently updated.
const CLOSED_PAGES: u32 = 4;

/// The PRs of this repository that can be the `branches`': every open one, then, for the
/// branches without one, the closed and merged ones, the most recently updated first, page by
/// page until each branch has one, the repository has no more or [`CLOSED_PAGES`] are read.
/// The flag is false when a branch without a PR may still have one: reading stopped at
/// `deadline` (checked between requests), at the page cap or on an error, each with a warning.
fn pulls(ctx: &Ctx, branches: &[&str], deadline: Instant) -> (Vec<Pull>, bool) {
    let mut found: Vec<Pull> = Vec::new();
    let mut read = || -> Result<()> {
        let repo = Repo::find(ctx)?;
        for (state, pages) in [("open", u32::MAX), ("closed", CLOSED_PAGES)] {
            for page in 1..=pages {
                let has = |branch: &str| found.iter().any(|pull| pull.is_of(branch));
                if branches.iter().all(|branch| has(branch)) {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    bail!("--timeout reached; the older PRs are left out");
                }
                let query = format!(
                    "repos/{{owner}}/{{repo}}/pulls?state={state}&sort=recentupdate&limit=50&page={page}"
                );
                let mut list: Vec<Pull> = serde_json::from_value(repo.get(&query)?)
                    .context("reading the pull requests")?;
                // An empty page ends the list: the server may cap a page below 50.
                if list.is_empty() {
                    break;
                }
                // Only this repository's own branches, as `kit pr` takes them.
                list.retain(|pull| {
                    pull.head
                        .repo
                        .as_ref()
                        .is_some_and(|r| r.full_name.eq_ignore_ascii_case(&repo.slug))
                });
                found.extend(list);
                if page == pages && !branches.iter().all(|b| found.iter().any(|p| p.is_of(b))) {
                    bail!("only the {pages} newest closed pages of PRs were read");
                }
            }
        }
        Ok(())
    };
    let complete = match read() {
        Ok(()) => true,
        Err(error) => {
            eprintln!("kit: warning: PRs not all read: {error:#}");
            false
        }
    };
    (found, complete)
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
fn line(row: &Row, origin: bool) -> String {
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
    match (&row.pr, origin && row.branch.is_some()) {
        (None, true) if row.pr_unknown => parts.push("PR unknown".to_owned()),
        (Some(pr), _) => {
            let detail = match (pr.state, pr.mergeable) {
                ("open", true) => " mergeable",
                ("open", false) => " not mergeable",
                _ => "",
            };
            parts.push(format!("#{} {}{detail}", pr.number, pr.state));
        }
        (None, true) => parts.push("no PR".to_owned()),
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
