//! Merges without touching a worktree: `git merge-tree` predictions, how far a branch is behind,
//! and where a conflicted file's markers are.

use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow, bail};

use crate::gitea::git;
use crate::output::missing;

/// What merging two commits would give: the merged tree, conflicts written in, and the files
/// that conflict.
pub struct Prediction {
    #[allow(dead_code, reason = "kit task candidate checks the tree out")]
    pub tree: String,
    pub conflicts: Vec<String>,
}

/// The merge of `ours` and `theirs` through `git merge-tree --write-tree` (git 2.38+), which
/// writes only objects: no ref, index or worktree changes. The inner error is git refusing this
/// merge (unrelated histories), in git's one line; the outer one a git that cannot run it.
pub fn predict(
    root: &Path,
    ours: &str,
    theirs: &str,
) -> Result<std::result::Result<Prediction, String>> {
    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", ours, theirs];
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    match output.status.code() {
        // 1 is a merge with conflicts.
        Some(0 | 1) => {}
        // A git older than 2.38 rejects --write-tree with its usage, exit 129.
        Some(129) => bail!("git {}: merge-tree --write-tree needs git 2.38+", args.join(" ")),
        _ => {
            let mut lines = stderr.lines().map(str::trim).filter(|line| !line.is_empty());
            let first = lines.clone().next().unwrap_or("git merge-tree failed");
            let line = lines.find_map(|line| {
                line.strip_prefix("fatal: ").or_else(|| line.strip_prefix("error: "))
            });
            return Ok(Err(line.unwrap_or(first).to_owned()));
        }
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut fields = stdout.split('\0').filter(|field| !field.is_empty());
    let tree = fields.next().ok_or_else(|| anyhow!("git merge-tree printed no tree"))?;
    let conflicts = fields.map(str::to_owned).collect();
    Ok(Ok(Prediction { tree: tree.to_owned(), conflicts }))
}

/// How many commits `onto` has that `branch` lacks.
pub fn behind(root: &Path, branch: &str, onto: &str) -> Result<u64> {
    let count = git(root, &["rev-list", "--count", &format!("{branch}..{onto}")])?;
    count.parse().map_err(|_| anyhow!("git rev-list --count printed {count:?}"))
}

/// The 1-based first and last lines of each `<<<<<<<` .. `>>>>>>>` block in `path` of the
/// worktree at `root`; none when it cannot be read. A marker is exactly as long as the file's
/// `conflict-marker-size` attribute, 7 by default, and ends the line or a space follows it.
pub fn markers(root: &Path, path: &str) -> Vec<(usize, usize)> {
    let Ok(bytes) = std::fs::read(root.join(path)) else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    // `PATH: conflict-marker-size: 9`, or `unspecified`.
    let attribute = git(root, &["check-attr", "conflict-marker-size", "--", path]);
    let size = attribute.ok().and_then(|line| line.rsplit(": ").next()?.parse().ok());
    let size = size.filter(|&size| size > 0).unwrap_or(7);
    let marker = |line: &str, sign: &str| {
        let rest = line.strip_prefix(sign.repeat(size).as_str());
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    let mut blocks = Vec::new();
    let mut start = None;
    for (index, line) in text.lines().enumerate() {
        if start.is_none() && marker(line, "<") {
            start = Some(index + 1);
        } else if let (true, Some(first)) = (marker(line, ">"), start) {
            blocks.push((first, index + 1));
            start = None;
        }
    }
    blocks
}
