//! Names the commit kit is built from, so `kit --version`, `kit doctor` and the issues kit files
//! tell one build from another: `KIT_COMMIT` is the full SHA or empty outside git, `KIT_DIRTY`
//! is `1` when the sources differ from it, and `KIT_VERSION` joins them for clap.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What the binary is built from; `dirty` reads only these, as do the reruns.
const SOURCES: &[&str] = &["src", "vendor", "build.rs", "Cargo.toml", "Cargo.lock"];

fn main() {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    for source in SOURCES {
        println!("cargo::rerun-if-changed={source}");
    }
    let commit = commit(&dir);
    if commit.is_some() {
        // HEAD moves a checkout or a reset, its reflog every move, the branch's ref and
        // packed-refs a commit. A linked worktree keeps HEAD and its log apart from the shared
        // refs, which --git-path finds. The index stays unwatched: `git status` refreshes it and
        // `git add` rewrites it, which would rebuild kit with the same version; an edit shows in
        // the sources' own times. A path that is missing is left out: cargo would rerun the
        // script on every build. A reftable repository keeps every ref and its log in reftable/.
        let mut paths = ["HEAD", "logs/HEAD", "packed-refs", "reftable"].map(String::from).to_vec();
        if let Some(branch) = git(&dir, &["symbolic-ref", "-q", "HEAD"]) {
            paths.push(branch);
        }
        for path in paths {
            if let Some(found) = git(&dir, &["rev-parse", "--git-path", &path]) {
                let found = dir.join(found);
                if found.exists() {
                    println!("cargo::rerun-if-changed={}", found.display());
                }
            }
        }
    }
    let dirty = commit.is_some() && {
        // Untracked files count: a new module under src builds into kit as well. Ignored ones,
        // editor leftovers and those outside SOURCES, such as a cargo checkout's .cargo-ok,
        // do not; .gitignore decides what is ignored.
        println!("cargo::rerun-if-changed=.gitignore");
        let mut args = vec!["status", "--porcelain", "--untracked-files=all", "--"];
        args.extend(SOURCES);
        match git(&dir, &args) {
            Some(status) => status.lines().any(|line| !leftover(line)),
            // An unreadable status counts as dirty: the build may not be the commit. A missing
            // path makes cargo rerun the script on the next build, so the stamp does not stay.
            None => {
                println!(
                    "cargo::rerun-if-changed={}",
                    dir.join("target/.kit-status-failed").display()
                );
                true
            }
        }
    };
    let version = env!("CARGO_PKG_VERSION");
    let build = match (&commit, dirty) {
        (Some(sha), true) => format!("{version} (commit {sha}, dirty)"),
        (Some(sha), false) => format!("{version} (commit {sha})"),
        (None, _) => format!("{version} (commit unknown)"),
    };
    println!("cargo::rustc-env=KIT_COMMIT={}", commit.unwrap_or_default());
    println!("cargo::rustc-env=KIT_DIRTY={}", if dirty { "1" } else { "" });
    println!("cargo::rustc-env=KIT_VERSION={build}");
}

/// HEAD's SHA when the package is the top of a git checkout: a source tree unpacked inside
/// another repository is not that repository's commit.
fn commit(dir: &Path) -> Option<String> {
    let top = git(dir, &["rev-parse", "--show-toplevel"])?;
    let same = |a: &Path, b: &Path| a.canonicalize().ok() == b.canonicalize().ok();
    if !same(Path::new(&top), dir) {
        return None;
    }
    git(dir, &["rev-parse", "--verify", "-q", "HEAD"])
}

/// Whether a `git status --porcelain` line is an untracked editor or merge leftover, which
/// does not build into kit.
fn leftover(line: &str) -> bool {
    let Some(path) = line.strip_prefix("?? ") else { return false };
    let name = path.trim_matches('"').rsplit('/').next().unwrap_or_default();
    let ends = [".swp", ".swo", ".orig", ".rej", ".bak", "~"];
    name == ".DS_Store" || name.starts_with(".#") || ends.iter().any(|end| name.ends_with(end))
}

/// git's trimmed output in `dir`, or None when it fails. GIT_OPTIONAL_LOCKS=0 keeps
/// `git status` from rewriting the index. The variables `git rev-parse --local-env-vars`
/// lists (GIT_DIR, GIT_INDEX_FILE, GIT_COMMON_DIR…), which a git hook that runs cargo
/// inherits, would point git at another repository than `dir`'s.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    static LOCAL: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let local = LOCAL.get_or_init(|| {
        let output = Command::new("git").args(["rev-parse", "--local-env-vars"]).output();
        let text = output.ok().and_then(|output| String::from_utf8(output.stdout).ok());
        let mut names: Vec<String> = text.unwrap_or_default().lines().map(String::from).collect();
        // The list itself may be empty when git fails; these three are always local.
        names.extend(["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"].map(String::from));
        names
    });
    let mut command = Command::new("git");
    command.args(args).current_dir(dir).env("GIT_OPTIONAL_LOCKS", "0");
    for name in local {
        command.env_remove(name);
    }
    let output = command.output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}
