//! `kit shot --pages --serve --compare REF`: the pages of the current worktree and of commit REF,
//! checked out in a temporary worktree with a dev server of its own, shot into two folders and
//! compared as `kit img diff DIR_A DIR_B` compares them.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::Ctx;
use crate::gitea::git;
use crate::output::{Fail, usage, usage_project};
use crate::project::{absolute, folder, out_dir, words};
use crate::{dev, img, process, task};

/// The commit to compare with and the folders of a comparison: OUT/current, OUT/<ref> and the
/// pictures of the difference in OUT/diff.
pub struct Compare {
    reference: String,
    commit: String,
    pub current: PathBuf,
    pub other: PathBuf,
    diff: PathBuf,
}

/// The dev server in the temporary worktree of REF. The fields drop in order: the server stops
/// before its worktree goes.
pub struct Other {
    pub url: String,
    _server: dev::Served,
    _worktree: task::Temporary,
}

/// Resolves REF to a commit and names the folders, creating none, or exits 2 outside git, for a
/// REF that is not a commit and when kit's state directory lies inside the worktree.
pub fn prepare(ctx: &Ctx, reference: &str, out: Option<&Path>) -> Result<Compare> {
    let project = ctx.project.as_ref().filter(|project| project.git);
    let project = project.ok_or_else(|| usage_project("--compare runs in a git worktree"))?;
    task::temporary_path(project.repo_root())?;
    let commit = Some(reference)
        .filter(|reference| !reference.starts_with('-'))
        .and_then(|reference| {
            let spec = format!("{reference}^{{commit}}");
            git(project.repo_root(), &["rev-parse", "--verify", "-q", &spec]).ok()
        })
        .ok_or_else(|| usage(format!("--compare {reference}: not a commit")))?;
    // A ref such as main~3 names its folder main-3; one that leaves no name, or the name of
    // another folder, takes the commit's.
    let label = Some(words(reference)).filter(|label| !["", "current", "diff"].contains(&&**label));
    let label = label.unwrap_or_else(|| commit.chars().take(12).collect());
    let out = match out {
        Some(out) => absolute(&std::env::current_dir()?.join(out)),
        None => out_dir(Some(project), "shot").join(format!("compare-{label}")),
    };
    Ok(Compare {
        reference: reference.to_owned(),
        current: out.join("current"),
        other: out.join(&label),
        diff: out.join("diff"),
        commit,
    })
}

impl Compare {
    /// Removes the PNG and JPEG files an earlier run left in the two folders and in the diff
    /// folder, so the comparison holds only this run's captures and pictures.
    pub fn clear(&self) -> Result<()> {
        for dir in [&self.current, &self.other, &self.diff] {
            let Ok(entries) = fs::read_dir(dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let extension = path.extension().unwrap_or_default().to_string_lossy();
                let image = ["png", "jpg", "jpeg"].contains(&&*extension.to_lowercase());
                if image && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    fs::remove_file(&path)
                        .with_context(|| format!("removing {}", path.display()))?;
                }
            }
        }
        Ok(())
    }

    /// Adds the temporary worktree of the commit and starts server `name` in it.
    pub fn start(&self, ctx: &Ctx, name: &str) -> Result<Other> {
        let project = ctx.project.as_ref().context("--compare without a project")?;
        // A signal ends the bootstrap and the waits, and kit removes the worktree before it exits.
        process::catch_signals();
        let (root, dir, config) = (project.repo_root(), &project.dir, &project.config.task);
        let worktree = task::temporary(root, dir, &self.commit, &self.reference, config)?;
        let at = Some(self.reference.as_str());
        // A sub-project serves from its own folder of the worktree.
        let server = dev::serve_in(project, &folder(&worktree.path, &project.dir), name, "/", at);
        let server = server.map_err(|error| self.not_served(error, config.bootstrap()))?;
        Ok(Other { url: server.url.clone(), _server: server, _worktree: worktree })
    }

    /// The error of a server that did not start in REF's worktree, which names the bootstrap
    /// that prepared the worktree, or says that none did: such a worktree has no dependencies,
    /// the usual reason. A usage error or an interruption stays as it is.
    fn not_served(&self, error: anyhow::Error, bootstrap: &[String]) -> anyhow::Error {
        if error.is::<Fail>() || process::interrupted() != 0 {
            return error;
        }
        let reference = &self.reference;
        let cause = match bootstrap {
            [] => format!(
                "kit.toml has no [task] bootstrap, so the worktree of {reference} has no \
                 dependencies: set the commands that install them, such as \
                 [task] bootstrap = [\"pnpm install\"]"
            ),
            commands => {
                let commands: Vec<_> =
                    commands.iter().map(|command| format!("`{command}`")).collect();
                format!(
                    "kit ran [task] bootstrap {} in the worktree of {reference}",
                    commands.join(", ")
                )
            }
        };
        error.context(format!("--compare {reference}: the dev server did not start ({cause})"))
    }

    /// Compares the two folders: a line per pair, the sheet of the pages that differ, exit 1
    /// when they do.
    pub fn diff(&self, ctx: &Ctx) -> Result<()> {
        img::diff_dirs(ctx, &self.current, &self.other, &self.diff)
    }
}
