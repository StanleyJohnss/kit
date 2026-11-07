//! `kit task ls`: the task worktrees at a glance, so no loop of `git -C` calls is needed.

use super::*;
use crate::project::Project;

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
}

pub fn run(ctx: &Ctx, project: &Project, all: bool) -> Result<()> {
    let (root, config) = (project.repo_root(), &project.config.task);
    let base = Base::find(root, config)?;
    let listed = worktrees(root)?;
    let main = listed.first().context("git lists no worktrees")?.path.clone();
    let template = config.worktrees.as_deref().unwrap_or(".claude/worktrees");
    let shared = shared_dir(&main, template)?;
    let shared_real = resolved(&shared);
    let chosen: Vec<&Worktree> = listed
        .iter()
        .enumerate()
        .filter(|&(at, worktree)| {
            (all || at > 0) && (all || resolved(&worktree.path).starts_with(&shared_real))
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
    let against = base_ref(root, &base);
    let pulls = match &base {
        Base::Origin => pulls(ctx),
        Base::Local(_) => Vec::new(),
    };
    let rows: Vec<Row> = chosen
        .iter()
        .map(|worktree| row(worktree, &main, &shared_real, against.as_deref(), &pulls))
        .collect();
    if ctx.json {
        return print_json(&rows);
    }
    for row in &rows {
        println!("{}", line(row, matches!(base, Base::Origin)));
    }
    Ok(())
}

/// The ref the commits are counted against: origin's default branch, fetched; when that fails
/// the last fetched one, with a warning. None when the repository has no such ref.
fn base_ref(root: &Path, base: &Base) -> Option<String> {
    match base.fetch(root) {
        Ok((_, reference)) => Some(reference),
        Err(error) => {
            eprintln!("kit: warning: {error:#}; commits are counted from the last fetch");
            let head = git(root, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"]).ok()?;
            Some(head)
        }
    }
}

/// The most recently updated PRs of the repository, in one request; none, with a warning, when
/// Gitea cannot be asked.
fn pulls(ctx: &Ctx) -> Vec<Pull> {
    let read = || -> Result<Vec<Pull>> {
        let repo = Repo::find(ctx)?;
        let listed = repo.get("repos/{owner}/{repo}/pulls?state=all&sort=recentupdate&limit=50")?;
        Ok(serde_json::from_value(listed)?)
    };
    read().unwrap_or_else(|error| {
        eprintln!("kit: warning: PRs not read: {error:#}");
        Vec::new()
    })
}

fn row(
    worktree: &Worktree,
    main: &Path,
    shared: &Path,
    against: Option<&str>,
    pulls: &[Pull],
) -> Row {
    let path = &worktree.path;
    let real = resolved(path);
    let under = real.strip_prefix(shared).ok();
    let name = under.and_then(|rest| rest.components().next()).map(|part| part.as_os_str());
    let name = name.or(path.file_name()).unwrap_or_default().to_string_lossy().into_owned();
    let pr = worktree.branch.as_deref().and_then(|branch| {
        let of =
            |pull: &&Pull| pull.head.name == branch || pull.head.label.as_deref() == Some(branch);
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
