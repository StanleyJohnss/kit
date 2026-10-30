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
/// writes only objects: no ref, index or worktree changes.
pub fn predict(root: &Path, ours: &str, theirs: &str) -> Result<Prediction> {
    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z", ours, theirs];
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|_| missing("git is not on PATH"))?;
    // Exit 1 is a merge with conflicts; anything else that is not 0 is git failing.
    if !matches!(output.status.code(), Some(0 | 1)) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A git older than 2.38 rejects --write-tree with its usage.
        let hint = match stderr.contains("usage:") {
            true => " (merge-tree --write-tree needs git 2.38+)",
            false => "",
        };
        bail!("git {}: {}{hint}", args.join(" "), stderr.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut fields = stdout.split('\0').filter(|field| !field.is_empty());
    let tree = fields.next().ok_or_else(|| anyhow!("git merge-tree printed no tree"))?;
    let conflicts = fields.map(str::to_owned).collect();
    Ok(Prediction { tree: tree.to_owned(), conflicts })
}

/// How many commits `onto` has that `branch` lacks.
pub fn behind(root: &Path, branch: &str, onto: &str) -> Result<u64> {
    let count = git(root, &["rev-list", "--count", &format!("{branch}..{onto}")])?;
    count.parse().map_err(|_| anyhow!("git rev-list --count printed {count:?}"))
}

/// The 1-based first and last lines of each `<<<<<<<` .. `>>>>>>>` block in `file`; none when it
/// cannot be read. A marker is 7 signs or more, as the `conflict-marker-size` attribute sets.
pub fn markers(file: &Path) -> Vec<(usize, usize)> {
    let Ok(bytes) = std::fs::read(file) else { return Vec::new() };
    let text = String::from_utf8_lossy(&bytes);
    let marker = |line: &str, sign: char| {
        let run = line.len() - line.trim_start_matches(sign).len();
        run >= 7 && matches!(line.as_bytes().get(run), None | Some(b' '))
    };
    let mut blocks = Vec::new();
    let mut start = None;
    for (index, line) in text.lines().enumerate() {
        if marker(line, '<') {
            start = Some(index + 1);
        } else if let (true, Some(first)) = (marker(line, '>'), start) {
            blocks.push((first, index + 1));
            start = None;
        }
    }
    blocks
}
