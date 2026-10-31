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
        // packed-refs a commit, the index an add. A linked worktree keeps HEAD, its log and the
        // index apart from the shared refs, which --git-path finds. A path that is missing is
        // left out: cargo would rerun the script on every build.
        let mut paths = vec!["HEAD".to_owned(), "logs/HEAD".into(), "packed-refs".into()];
        paths.push("index".into());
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
        let mut args = vec!["status", "--porcelain", "--untracked-files=no", "--"];
        args.extend(SOURCES);
        // An unreadable status counts as dirty: the build may not be the commit.
        git(&dir, &args).is_none_or(|status| !status.is_empty())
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

/// git's trimmed output in `dir`, or None when it fails. GIT_OPTIONAL_LOCKS=0 keeps
/// `git status` from rewriting the index, which would make the next build rerun this script.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output.status.success().then(|| text.trim().to_owned())
}
