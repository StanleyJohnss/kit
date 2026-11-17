//! The steps of `kit init` on box. On the Mac, over the ssh alias `box`: a check before the
//! writes that box's `~/dev/NAME` is missing, empty or a clone of the Gitea repository, and
//! after the push the clone and Claude Code's trust of the folder. On box itself only the
//! trust, run there; box never needs the Mac. The trust is box's to set: its
//! `setup/trust_projects.py` trusts every project in `~/dev` for every account (box
//! docs/contracts.md, The server), so kit never writes `.claude.json` itself.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::{Steps, parse_g, same_repo, ssh_target};
use crate::output::usage;
use crate::shell::quote;
use crate::{process, ssh, tools};

/// box's ssh alias on the Mac.
const HOST: &str = "box";
/// box's trust script and the `lib` it imports, from the home directory.
const TRUST: &str = "dev/box/setup/trust_projects.py";
const LIB: &str = "dev/box/lib";
/// How long ssh may take to reach box.
const CONNECT: u64 = 10;
/// How long the check may take, and the clone with the trust; box's handoff gives a clone 900s.
const CHECK: Duration = Duration::from_secs(30);
const CLONE: Duration = Duration::from_secs(900);
/// A repository on box without commits.
const UNBORN: &str = "a repository without commits, such as a failed handoff's";
/// How long the trust may take on box: the script waits up to 10s for each account's lock.
const TRUST_HERE: Duration = Duration::from_secs(60);

/// What box's `$d` holds: `kit:origin URL` for a repository, `kit:unborn` for one without
/// commits, such as the one a failed handoff leaves, `kit:absent` for no folder or an empty one,
/// which git clones into, `kit:other` for anything else. For an origin that speaks ssh
/// (scp-like, ssh://, git+ssh://, ssh+git://, in any case) it also prints `kit:g for TARGET`,
/// the `user@host` or `host` it gave `ssh -G`, and that command's `hostname` and `port` lines as
/// `kit:g LINE`: the clone uses box's ssh config, which an alias of the origin needs.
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

/// The clone of `$u` in `$d` unless a repository is there (the check vouched for its origin),
/// then the trust: `kit:clone created|exists|unborn|failed` and
/// `kit:trust added|exists|failed|missing`. A repository without commits, such as the one a
/// failed handoff leaves, is `unborn`. The trust script prints a line for each file it changed
/// and exits 1 on a problem.
const STEPS_SCRIPT: &str = r#"if [ -e "$d/.git" ]; then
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
fi
t="$HOME/dev/box/setup/trust_projects.py"
if [ ! -f "$t" ]; then
  echo kit:trust missing
elif changed=$(python3 "$t" "$HOME/dev/box/lib"); then
  if [ -n "$changed" ]; then echo kit:trust added; else echo kit:trust exists; fi
else
  echo kit:trust failed
fi"#;

pub(super) enum OnBox {
    /// No steps on box, and why.
    Skipped(String),
    /// On the Mac, with ssh; `failed` is why the check could not reach box.
    Mac { ssh: PathBuf, failed: Option<String> },
    /// On box: the trust only, here.
    Here,
}

impl OnBox {
    /// The steps this machine does: none with `--no-box`, for a folder other than ~/dev/NAME
    /// (`in_dev`) or without the alias; the trust on Linux, which is box.
    pub(super) fn plan(no_box: bool, in_dev: bool, name: &str, dir: &Path) -> OnBox {
        if no_box {
            return OnBox::Skipped("box: --no-box".into());
        }
        if !in_dev {
            let dir = dir.display();
            return OnBox::Skipped(format!("box: box keeps a project as ~/dev/{name}, not {dir}"));
        }
        if !tools::MAC {
            return OnBox::Here;
        }
        let Some(ssh) = tools::on_path("ssh") else {
            return OnBox::Skipped("box: no ssh on PATH".into());
        };
        // Without a Host entry `ssh -G` names the host itself.
        if !ssh_target(HOST).is_some_and(|(name, _)| name != HOST) {
            return OnBox::Skipped(format!("box: no ssh alias {HOST}"));
        }
        OnBox::Mac { ssh, failed: None }
    }

    /// Exits 2 when box's ~/dev/NAME holds something other than a clone of Gitea's `slug`
    /// (`remote`; while Gitea has no such repository, no clone can be its). A box this cannot
    /// reach is noted, and the steps say so.
    pub(super) fn check(&mut self, name: &str, slug: &str, remote: Option<&Value>) -> Result<()> {
        let OnBox::Mac { ssh, failed } = self else { return Ok(()) };
        // These ssh calls write no pidfile, so the ssh a killed kit left is stopped here, once.
        ssh::sweep()?;
        // The check only reads: a refused connection is tried once more.
        let script = format!("{}\n{CHECK_SCRIPT}", folder(name));
        let lines = match call(ssh, &script, ssh::OnRefusal::Retry, CHECK)? {
            Ok(lines) => lines,
            Err(why) => {
                *failed = Some(why);
                return Ok(());
            }
        };
        let shown = format!("box:~/dev/{name}");
        let found = marker(&lines, "");
        if found == Some("absent") {
            return Ok(());
        }
        if found == Some("other") {
            return Err(usage(format!(
                "{shown} holds files but no git repository: move them away, or pass --no-box"
            )));
        }
        if found == Some("unborn") {
            return Err(usage(format!("{shown} holds {UNBORN}: move it away, or pass --no-box")));
        }
        let Some(origin) = found.and_then(|found| found.strip_prefix("origin")) else {
            *failed = Some(format!("box answered {}", said(&lines)));
            return Ok(());
        };
        let origin = origin.trim();
        // The clone's origin is read by box's ssh config, so an alias is resolved there.
        let config: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("kit:g ")).collect();
        let answer = config.iter().find_map(|line| line.strip_prefix("for "));
        let parsed = parse_g(&config.join("\n"));
        // Box's answer counts only for the origin's host, whatever user it was asked with.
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
        Err(usage(format!("{shown} holds {what}, {whose}: move it away, or pass --no-box")))
    }

    /// The steps after the push: on the Mac the clone of `url` and the trust, on box the trust.
    /// A step that fails is a `failed` line.
    pub(super) fn run(self, steps: &mut Steps, home: &Path, name: &str, url: &str) -> Result<()> {
        let ssh = match self {
            OnBox::Skipped(why) => {
                steps.add("skipped", why);
                return Ok(());
            }
            OnBox::Here => {
                trust_here(steps, home);
                return Ok(());
            }
            OnBox::Mac { failed: Some(why), .. } => {
                steps.add("failed", format!("box: {why}"));
                return Ok(());
            }
            OnBox::Mac { ssh, failed: None } => ssh,
        };
        let shown = format!("box:~/dev/{name}");
        let script = format!("{}\nu={}\n{STEPS_SCRIPT}", folder(name), quote(url));
        // The steps clone and edit files on box: they run once, also after a refused connection.
        let lines = match call(&ssh, &script, ssh::OnRefusal::Report, CLONE)? {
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
        // The script trusts every project in ~/dev, and says only whether it changed a file.
        let trust = "Claude Code trust of the projects in box:~/dev".to_owned();
        match marker(&lines, "trust ") {
            Some("added") => steps.add("added", trust),
            Some("exists") => steps.add("exists", trust),
            Some("missing") => steps.add("failed", format!("{trust}: box has no ~/{TRUST}")),
            _ => steps.add("failed", format!("{trust}: {}", said(&lines))),
        }
        Ok(())
    }
}

/// `d=` box's ~/dev/NAME, the first line of each script.
fn folder(name: &str) -> String {
    format!("d=\"$HOME\"/dev/{}", quote(name))
}

/// Runs `script` on box: Ok with the lines it printed, or Err with why it did not end: what ssh
/// said when it could not connect or log in (exit 255), the deadline, a signal or another exit
/// code. `refusal`: what a refused connection gets (`ssh::sh`).
fn call(
    ssh: &Path,
    script: &str,
    refusal: ssh::OnRefusal,
    limit: Duration,
) -> Result<Result<Vec<String>, String>> {
    let options = ["-o".to_owned(), format!("ConnectTimeout={CONNECT}")];
    Ok(match ssh::sh(ssh, HOST, &options, script.as_bytes(), ssh::Pidfile::Skip, refusal, limit)? {
        None => Err(format!("no answer from {HOST} in {}s", limit.as_secs())),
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

/// The trust on box, by the script in this home directory.
fn trust_here(steps: &mut Steps, home: &Path) {
    let trust = "Claude Code trust of the projects in ~/dev".to_owned();
    let script = home.join(TRUST);
    if !script.is_file() {
        steps.add("failed", format!("{trust}: no {}", script.display()));
        return;
    }
    let mut command = Command::new("python3");
    command.arg(&script).arg(home.join(LIB));
    match process::run_bounded(&mut command, TRUST_HERE) {
        Err(error) => steps.add("failed", format!("{trust}: python3: {error}")),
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
