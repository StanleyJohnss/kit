//! The steps of `kit init` on a dev server, from the machine settings' `[init]` (see
//! `crate::machine::Init`). With `remote`, over that ssh alias: a check before the writes that
//! the server's `~/dev/NAME` is missing, empty or a clone of the Gitea repository, and after the
//! push the clone and the `trust` command there. Without `remote`, the `trust` command runs
//! here, as it does on the server itself. kit never writes Claude Code's `.claude.json`: the
//! command sets the trust.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::{Steps, parse_g, same_repo};
use crate::machine::Init;
use crate::output::usage;
use crate::shell::quote;
use crate::{process, ssh, tools};

/// How long ssh may take to reach the server.
const CONNECT: u64 = 10;
/// How long the check may take, and the clone with the trust.
const CHECK: Duration = Duration::from_secs(30);
const CLONE: Duration = Duration::from_secs(900);
/// A repository on the server without commits.
const UNBORN: &str = "a repository without commits, such as a failed clone's";
/// How long the trust command may take here.
const TRUST_HERE: Duration = Duration::from_secs(60);

/// What the server's `$d` holds: `kit:origin URL` for a repository, `kit:unborn` for one without
/// commits, such as the one a failed clone leaves, `kit:absent` for no folder or an empty one,
/// which git clones into, `kit:other` for anything else. For an origin that speaks ssh
/// (scp-like, ssh://, git+ssh://, ssh+git://, in any case) it also prints `kit:g for TARGET`,
/// the `user@host` or `host` it gave `ssh -G`, and that command's `hostname` and `port` lines as
/// `kit:g LINE`: the clone uses the server's ssh config, which an alias of the origin needs.
const CHECK_SCRIPT: &str = r#"if [ -e "$d/.git" ]; then
  if git -C "$d" rev-parse -q --verify HEAD >/dev/null; then
    o=$(git -C "$d" remote get-url origin 2>/dev/null)
    printf 'kit:origin %s\n' "$o"
    l=$(printf '%s' "$o" | tr 'A-Z' 'a-z')
    case $l in
      ssh://*|git+ssh://*|ssh+git://*) a=${o#*://}; a=${a%%/*} ;;
      *://*) a= ;;
      *:*) a=${o%%:*} ;;
      *) a= ;;
    esac
    h=${a##*@}; h=${h%%:*}
    t=$h; case $a in *@*) [ -n "${a%@*}" ] && t=${a%@*}@$h ;; esac
    case $t in
      ''|-*|*[[:space:]]*) ;;
      *)
        printf 'kit:g for %s\n' "$t"
        ssh -G -- "$t" 2>/dev/null | grep -E '^(hostname|port) ' | sed 's/^/kit:g /' ;;
    esac
  else
    echo kit:unborn
  fi
elif [ ! -e "$d" ] || { [ -d "$d" ] && [ -z "$(ls -A -- "$d" 2>/dev/null)" ]; }; then
  echo kit:absent
else
  echo kit:other
fi"#;

/// The clone of `$u` in `$d` unless a repository is there (the check vouched for its origin):
/// `kit:clone created|exists|unborn|failed`. A repository without commits, such as the one a
/// failed clone leaves, is `unborn`.
const CLONE_SCRIPT: &str = r#"if [ -e "$d/.git" ]; then
  if git -C "$d" rev-parse -q --verify HEAD >/dev/null; then
    echo kit:clone exists
  else
    echo kit:clone unborn
    exit 0
  fi
elif mkdir -p -- "$HOME/dev" && GIT_SSH_COMMAND='ssh -o BatchMode=yes' git clone -q -- "$u" "$d"; then
  echo kit:clone created
else
  echo kit:clone failed
  exit 0
fi"#;

/// The trust command `$c` after the clone, given the project as `KIT_INIT_NAME` (`$n`) and
/// `KIT_INIT_DIR` (`$d`): `kit:trust added|exists|failed`, `added` when it printed something.
const TRUST_SCRIPT: &str = r#"if changed=$(KIT_INIT_NAME="$n" KIT_INIT_DIR="$d" sh -c "$c"); then
  if [ -n "$changed" ]; then echo kit:trust added; else echo kit:trust exists; fi
else
  echo kit:trust failed
fi"#;

pub(super) enum Remote {
    /// The machine settings set neither `remote` nor `trust`: no step and no line.
    Off,
    /// No steps, and why.
    Skipped(String),
    /// Over ssh to `host`; `failed` is why the check could not reach it.
    Ssh { ssh: PathBuf, host: String, trust: Option<String>, failed: Option<String> },
    /// The trust command only, here.
    Here(String),
}

impl Remote {
    /// The steps `init` asks for: none with `--no-remote` (`skip`) or for a folder other than
    /// ~/dev/NAME (`in_dev`), and none over ssh without ssh. A server ssh cannot reach is the
    /// check's to report.
    pub(super) fn plan(init: &Init, skip: bool, in_dev: bool, name: &str, dir: &Path) -> Remote {
        let shown = dir.display();
        match (&init.remote, &init.trust) {
            (None, None) => return Remote::Off,
            (Some(host), _) if skip => return Remote::Skipped(format!("{host}: --no-remote")),
            (Some(host), _) if !in_dev => {
                return Remote::Skipped(format!(
                    "{host}: {host} keeps a project as ~/dev/{name}, not {shown}"
                ));
            }
            (None, Some(_)) if skip => {
                return Remote::Skipped(format!("Claude Code trust of {name}: --no-remote"));
            }
            (None, Some(_)) if !in_dev => {
                return Remote::Skipped(format!(
                    "Claude Code trust of {name}: [init] trust runs for ~/dev/{name}, not {shown}"
                ));
            }
            _ => {}
        }
        let (Some(host), trust) = (&init.remote, &init.trust) else {
            return Remote::Here(init.trust.clone().unwrap_or_default());
        };
        let Some(ssh) = tools::on_path("ssh") else {
            return Remote::Skipped(format!("{host}: no ssh on PATH"));
        };
        Remote::Ssh { ssh, host: host.clone(), trust: trust.clone(), failed: None }
    }

    /// Where a failed step ran, for the closing error.
    pub(super) fn place(&self) -> String {
        match self {
            Remote::Ssh { host, .. } => host.clone(),
            _ => "this machine".to_owned(),
        }
    }

    /// Exits 2 when the server's ~/dev/NAME holds something other than a clone of Gitea's
    /// `slug` (`remote`; while Gitea has no such repository, no clone can be its). A server this
    /// cannot reach is noted, and the steps say so.
    pub(super) fn check(&mut self, name: &str, slug: &str, remote: Option<&Value>) -> Result<()> {
        let Remote::Ssh { ssh, host, failed, .. } = self else { return Ok(()) };
        // These ssh calls write no pidfile, so the ssh a killed kit left is stopped here, once.
        ssh::sweep()?;
        // The check only reads: a refused connection is tried once more.
        let script = format!("{}\n{CHECK_SCRIPT}", folder(name));
        let lines = match call(ssh, host, &script, ssh::OnRefusal::Retry, CHECK)? {
            Ok(lines) => lines,
            Err(why) => {
                *failed = Some(why);
                return Ok(());
            }
        };
        let shown = format!("{host}:~/dev/{name}");
        let found = marker(&lines, "");
        if found == Some("absent") {
            return Ok(());
        }
        if found == Some("other") {
            return Err(usage(format!(
                "{shown} holds files but no git repository: move them away, or pass --no-remote"
            )));
        }
        if found == Some("unborn") {
            return Err(usage(format!(
                "{shown} holds {UNBORN}: move it away, or pass --no-remote"
            )));
        }
        let Some(origin) = found.and_then(|found| found.strip_prefix("origin")) else {
            *failed = Some(format!("{host} answered {}", said(&lines)));
            return Ok(());
        };
        let origin = origin.trim();
        // The clone's origin is read by the server's ssh config, so an alias is resolved there.
        let config: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("kit:g ")).collect();
        let answer = config.iter().find_map(|line| line.strip_prefix("for "));
        let parsed = parse_g(&config.join("\n"));
        // The server's answer counts only for the origin's host, whatever user it was asked with.
        let resolve = |_: Option<&str>, host: &str| {
            let asked = answer.map(|target| target.rsplit_once('@').map_or(target, |(_, h)| h));
            asked.filter(|asked| asked.eq_ignore_ascii_case(host)).and(parsed.clone())
        };
        if remote.is_some_and(|remote| same_repo(origin, slug, remote, resolve)) {
            return Ok(());
        }
        let what = match origin {
            "" => "a repository without origin".to_owned(),
            origin => format!("a clone of {origin}"),
        };
        let whose = match remote {
            Some(_) => format!("not of Gitea's {slug}"),
            None => format!("and Gitea has no {slug}"),
        };
        Err(usage(format!("{shown} holds {what}, {whose}: move it away, or pass --no-remote")))
    }

    /// The steps after the push: over ssh the clone of `url` and the trust command there, else
    /// the trust command here, for the project folder `dir`. A step that fails is a `failed` line.
    pub(super) fn run(
        self,
        steps: &mut Steps,
        home: &Path,
        name: &str,
        dir: &Path,
        url: &str,
    ) -> Result<()> {
        let (ssh, host, trust) = match self {
            Remote::Off => return Ok(()),
            Remote::Skipped(why) => {
                steps.add("skipped", why);
                return Ok(());
            }
            Remote::Here(trust) => {
                trust_here(steps, home, name, dir, &trust);
                return Ok(());
            }
            Remote::Ssh { host, failed: Some(why), .. } => {
                steps.add("failed", format!("{host}: {why}"));
                return Ok(());
            }
            Remote::Ssh { ssh, host, trust, failed: None } => (ssh, host, trust),
        };
        let shown = format!("{host}:~/dev/{name}");
        let mut script = format!("{}\nu={}\n{CLONE_SCRIPT}", folder(name), quote(url));
        if let Some(trust) = &trust {
            script.push_str(&format!("\nn={}\nc={}\n{TRUST_SCRIPT}", quote(name), quote(trust)));
        }
        // The steps clone and edit files there: they run once, also after a refused connection.
        let lines = match call(&ssh, &host, &script, ssh::OnRefusal::Report, CLONE)? {
            Ok(lines) => lines,
            Err(why) => {
                steps.add("failed", format!("{shown}: {why}"));
                return Ok(());
            }
        };
        match marker(&lines, "clone ") {
            Some("created") => steps.add("created", format!("{shown}, a clone of {url}")),
            Some("exists") => steps.add("exists", &shown),
            Some("unborn") => {
                steps.add("failed", format!("{shown}: {UNBORN}; move it away"));
                return Ok(());
            }
            _ => {
                steps.add("failed", format!("{shown}: {}", said(&lines)));
                return Ok(());
            }
        }
        if trust.is_none() {
            return Ok(());
        }
        // The command says only whether it changed something.
        let trust = format!("Claude Code trust of the projects in {host}:~/dev");
        match marker(&lines, "trust ") {
            Some("added") => steps.add("added", trust),
            Some("exists") => steps.add("exists", trust),
            _ => steps.add("failed", format!("{trust}: {}", said(&lines))),
        }
        Ok(())
    }
}

/// `d=` the server's ~/dev/NAME, the first line of each script.
fn folder(name: &str) -> String {
    format!("d=\"$HOME\"/dev/{}", quote(name))
}

/// Runs `script` on `host`: Ok with the lines it printed, or Err with why it did not end: what
/// ssh said when it could not connect or log in (exit 255), the deadline, a signal or another
/// exit code. `refusal`: what a refused connection gets (`ssh::sh`).
fn call(
    ssh: &Path,
    host: &str,
    script: &str,
    refusal: ssh::OnRefusal,
    limit: Duration,
) -> Result<Result<Vec<String>, String>> {
    let options = ["-o".to_owned(), format!("ConnectTimeout={CONNECT}")];
    Ok(match ssh::sh(ssh, host, &options, script.as_bytes(), ssh::Pidfile::Skip, refusal, limit)? {
        None => Err(format!("no answer from {host} in {}s", limit.as_secs())),
        Some(Err(killed)) => Err(killed),
        Some(Ok((0, output))) => Ok(output.lines().map(str::to_owned).collect()),
        Some(Ok((code, output))) => {
            let lines: Vec<String> = output.lines().map(str::to_owned).collect();
            Err(format!("{} (ssh exit {code})", said(&lines)))
        }
    })
}

/// The rest of the first `kit:KEY` line.
fn marker<'a>(lines: &'a [String], key: &str) -> Option<&'a str> {
    lines.iter().find_map(|line| line.strip_prefix("kit:")?.strip_prefix(key))
}

/// The last line other than kit's markers, which names the error: git's, ssh's or the script's.
fn said(lines: &[String]) -> String {
    let line = lines
        .iter()
        .rev()
        .map(|line| line.trim())
        .find(|line| !line.is_empty() && !line.starts_with("kit:"));
    line.unwrap_or("nothing").to_owned()
}

/// The trust command here, run by `sh -c` in the home directory with the project as
/// `KIT_INIT_NAME` and `KIT_INIT_DIR`.
fn trust_here(steps: &mut Steps, home: &Path, name: &str, dir: &Path, trust_command: &str) {
    let trust = "Claude Code trust of the projects in ~/dev".to_owned();
    let mut command = Command::new("sh");
    command.arg("-c").arg(trust_command).current_dir(home);
    command.env("KIT_INIT_NAME", name).env("KIT_INIT_DIR", dir);
    match process::run_bounded(&mut command, TRUST_HERE) {
        Err(error) => steps.add("failed", format!("{trust}: sh: {error}")),
        Ok(run) => match run.status {
            Some(status) if status.success() => {
                let changed = !String::from_utf8_lossy(&run.out).trim().is_empty();
                steps.add(if changed { "added" } else { "exists" }, trust);
            }
            Some(status) => {
                let why = run.said().unwrap_or_else(|| status.to_string());
                steps.add("failed", format!("{trust}: {why}"));
            }
            None => {
                let seconds = TRUST_HERE.as_secs();
                steps.add("failed", format!("{trust}: no answer in {seconds}s"));
            }
        },
    }
}
