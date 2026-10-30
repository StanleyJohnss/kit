//! `kit ssh put`: copies local files to a host. Each file goes in one ssh call, its content on
//! stdin to a POSIX sh script kit builds, which compares the host's copy with the local hash
//! first and writes nothing when they match; otherwise it writes a temporary file beside the
//! target, checks its hash, gives it the mode and owner, and renames it over the target.

use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::{SUDO, host_name, remote_path, sudo_refused};
use crate::Ctx;
use crate::img::temp_file;
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, End, Stop};
use crate::shell::quote;
use crate::tools;

#[derive(clap::Args)]
pub struct PutArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// The local files: regular files, no directories.
    #[arg(required = true, num_args = 1..)]
    local: Vec<PathBuf>,
    /// The path on the host; ending in /, the directory that takes the files under their own
    /// names. A relative path or one starting with ~/ is in the home directory.
    remote: String,
    /// The files' mode in octal, such as 0644 [default: the replaced file's, else the local
    /// file's].
    #[arg(long, value_name = "MODE", value_parser = parse_mode)]
    mode: Option<u32>,
    /// Write as root through `sudo -n`, which fails rather than ask for a password.
    #[arg(long)]
    sudo: bool,
    /// Seconds before kit stops the ssh of each file.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

fn parse_mode(text: &str) -> Result<u32, String> {
    let octal = (3..=4).contains(&text.len()) && text.bytes().all(|b| (b'0'..=b'7').contains(&b));
    match u32::from_str_radix(text, 8) {
        Ok(mode) if octal => Ok(mode),
        _ => Err("expected an octal mode of 3 or 4 digits, such as 0644".into()),
    }
}

/// What happened to one file, as `--json` prints it.
#[derive(Serialize)]
struct Put {
    host: String,
    local: PathBuf,
    remote: String,
    /// `new`, `written`, `unchanged`, or `mode` for unchanged content given `--mode`.
    result: String,
    bytes: u64,
    /// The size of the file replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    was_bytes: Option<u64>,
    /// What kit could not do, such as keep the owner without `--sudo`.
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    /// The mode `--mode` gave an unchanged file, and the one it had, in octal.
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    was_mode: Option<String>,
    seconds: f64,
}

impl Put {
    /// `web:/etc/nginx/nginx.conf: written, 4 KB (was 3 KB)`.
    fn line(&self) -> String {
        let what = match (self.result.as_str(), self.was_bytes, &self.mode) {
            ("written", Some(was), _) => {
                format!("written, {} (was {})", size(self.bytes), size(was))
            }
            ("mode", _, Some(mode)) => {
                format!("unchanged, mode {mode} (was {})", self.was_mode.as_deref().unwrap_or("?"))
            }
            ("new", ..) => format!("new, {}", size(self.bytes)),
            (result, ..) => result.to_string(),
        };
        match &self.warning {
            Some(warning) => format!("{}:{}: {what}; {warning}", self.host, self.remote),
            None => format!("{}:{}: {what}", self.host, self.remote),
        }
    }
}

/// The script the host runs for a file, with the target as `$1`, the local hash as `$2`,
/// `--mode` as `$3` (empty without it), the local file's mode as `$4`, `1` for `--sudo` as `$5`
/// and `1` for a REMOTE ending in `/` as `$6`. A link is followed, as scp does, but under sudo
/// only a link and a target root owns. It prints `kit:put RESULT [OLD [OWNER]]` when it
/// succeeds, OWNER being the owner it could not keep without sudo, and its errors on stderr.
/// The hash check comes before any write, and the temporary file is checked against the hash
/// before the rename, so a transfer cut short replaces nothing; the temporary file goes on an
/// error and on SIGHUP, SIGINT and SIGTERM, and a closed connection is no SIGPIPE.
const SCRIPT: &str = r#"d=$1 h=$2 m=$3 sudo=$5 into=$6 om= ow= os= lost=
if [ -L "$d" ]; then
  l=$d
  d=$(readlink -f "$l") || exit 1
  if [ -n "$sudo" ]; then
    lo=$(stat -c '%u %U' "$l") || exit 1
    to='0 root'
    if [ -e "$d" ]; then to=$(stat -c '%u %U' "$d") || exit 1; fi
    if [ "${lo%% *}" != 0 ] || [ "${to%% *}" != 0 ]; then
      printf '%s (owner %s) links to %s (owner %s); with --sudo kit follows only a link and a target root owns\n' "$l" "${lo#* }" "$d" "${to#* }" >&2
      exit 1
    fi
  fi
fi
if [ -d "$d" ]; then
  if [ -n "$into" ]; then printf '%s is a directory\n' "$1" >&2
  else printf '%s is a directory; end REMOTE with / to put the file in it\n' "$1" >&2; fi
  exit 1
fi
if [ -e "$d" ] && [ ! -f "$d" ]; then printf '%s is not a regular file\n' "$1" >&2; exit 1; fi
if [ -f "$d" ]; then
  s=$(stat -c '%a %u:%g %s' "$d") || exit 1
  om=${s%% *} s=${s#* }
  ow=${s%% *} os=${s#* }
  o=$(sha256sum < "$d") || exit 1
  if [ "${o%% *}" = "$h" ]; then
    if [ -n "$m" ] && [ "$m" != "$om" ]; then chmod "$m" "$d" || exit 1; echo "kit:put mode $om"
    else echo 'kit:put unchanged'; fi
    exit 0
  fi
fi
trap '' PIPE
t=$(mktemp "${d%/*}/.${d##*/}.kit-XXXXXX") || exit 1
trap 'rm -f "$t"' EXIT
trap 'exit 1' HUP INT TERM
cat > "$t" || exit 1
c=$(sha256sum < "$t") || exit 1
if [ "${c%% *}" != "$h" ]; then echo 'the file arrived changed or cut short; nothing replaced' >&2; exit 1; fi
if [ -n "$ow" ] && [ "$(stat -c %u:%g "$t")" != "$ow" ]; then
  if [ -n "$sudo" ]; then chown "$ow" "$t" || exit 1
  elif ! chown "$ow" "$t" 2>/dev/null; then lost=" $ow"; fi
fi
chmod "${m:-${om:-$4}}" "$t" || exit 1
if [ -n "$sudo" ] && [ -n "$os" ] && [ -e /sys/fs/selinux/enforce ] && command -v chcon >/dev/null; then
  chcon --reference="$d" "$t" || exit 1
fi
mv -f "$t" "$d" || exit 1
trap - EXIT
if [ -n "$os" ]; then echo "kit:put written $os$lost"; else echo 'kit:put new'; fi
"#;

pub fn run(ctx: &Ctx, args: PutArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    if args.remote.is_empty() {
        return Err(usage("REMOTE: empty"));
    }
    let into = args.remote.ends_with('/');
    if args.local.len() > 1 && !into {
        return Err(usage(format!("{}: several files need a REMOTE ending in /", args.remote)));
    }
    // Every file is checked before the first one goes.
    let mut files = Vec::new();
    for local in &args.local {
        let bad = |problem: &str| usage(format!("{}: {problem}", local.display()));
        let meta = fs::metadata(local).map_err(|error| bad(&error.to_string()))?;
        if meta.is_dir() {
            return Err(bad("a directory; kit ssh put copies files, kit deploy publishes a tree"));
        }
        if !meta.is_file() {
            return Err(bad("not a regular file"));
        }
        let remote = if into {
            let name = local.file_name().and_then(|name| name.to_str());
            format!("{}{}", args.remote, name.ok_or_else(|| bad("a name that is not UTF-8"))?)
        } else {
            args.remote.clone()
        };
        if files.iter().any(|(_, other, _)| *other == remote) {
            return Err(bad(&format!("a second file for {remote}")));
        }
        files.push((local, remote, meta.permissions().mode() & 0o777));
    }
    deadline(Duration::from_secs(args.timeout))?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let target = Target {
        ssh: &ssh,
        host: &args.alias,
        sudo: args.sudo,
        into,
        mode: args.mode,
        timeout: args.timeout,
    };
    let mut done = Vec::new();
    for (local, remote, local_mode) in files {
        match target.put(local, &remote, local_mode) {
            Ok(put) => {
                if !ctx.json {
                    println!("{}", put.line());
                }
                done.push(put);
            }
            Err(error) => {
                if ctx.json {
                    print_json(&done)?;
                }
                return Err(error);
            }
        }
    }
    if ctx.json {
        print_json(&done)?;
    }
    Ok(())
}

/// Where and how the files go.
struct Target<'a> {
    ssh: &'a Path,
    host: &'a str,
    sudo: bool,
    /// REMOTE ends in `/`.
    into: bool,
    mode: Option<u32>,
    timeout: u64,
}

impl Target<'_> {
    /// Puts `local` at `remote` on the host with one ssh call.
    fn put(&self, local: &Path, remote: &str, local_mode: u32) -> Result<Put> {
        let at = format!("{}:{remote}", self.host);
        let mut file = File::open(local).with_context(|| format!("reading {}", local.display()))?;
        let (hash, bytes) =
            sha256(&mut file).with_context(|| format!("reading {}", local.display()))?;
        file.rewind()?;
        // A relative path gets `./`, so no word the script passes on starts with `-`.
        let word = if remote.starts_with(['/', '~']) {
            remote_path(remote)
        } else {
            remote_path(&format!("./{remote}"))
        };
        let mode = self.mode.map_or("''".to_string(), |mode| format!("{mode:o}"));
        let flag = |on: bool| if on { "1" } else { "''" };
        let (sudo, into) = (flag(self.sudo), flag(self.into));
        let prefix = if self.sudo { SUDO } else { "" };
        // ssh hands the command to the login shell on the host, which splits it into words.
        let command = format!(
            "{prefix}sh -c {} kit {word} {hash} {mode} {local_mode:o} {sudo} {into}",
            quote(SCRIPT)
        );
        let (code, output, seconds) = self.call(&at, &command, file)?;
        let lines: Vec<&str> = output.lines().filter(|line| !line.trim().is_empty()).collect();
        let errors: Vec<&str> =
            lines.iter().copied().filter(|line| !line.starts_with("kit:put ")).collect();
        match code {
            0 => {}
            255 => {
                // ssh's own errors, as `ssh run` shows them.
                for line in errors.iter().take(20) {
                    let _ = writeln!(std::io::stderr(), "{line}");
                }
                bail!("{at}: ssh exited with 255: no connection or login")
            }
            code if self.sudo && sudo_refused(code, errors.last().copied()) => {
                bail!("{}: sudo needs a password (sudo -n)", self.host)
            }
            code => match errors.last() {
                Some(error) => bail!("{at}: {error}"),
                None => bail!("{at}: the host's script exited with {code}"),
            },
        }
        let answer = lines.iter().find_map(|line| line.strip_prefix("kit:put "));
        let mut words = answer.unwrap_or_default().split(' ');
        let (result, old, owner) = (words.next().unwrap_or_default(), words.next(), words.next());
        let mut put = Put {
            host: self.host.to_string(),
            local: local.to_path_buf(),
            remote: remote.to_string(),
            result: result.to_string(),
            bytes,
            was_bytes: None,
            warning: owner
                .map(|owner| format!("owner not kept (was {owner}); use --sudo to keep it")),
            mode: None,
            was_mode: None,
            seconds,
        };
        match (result, old) {
            ("new" | "unchanged" | "mode", _) if owner.is_some() => {
                bail!("{at}: the host answered {:?}", answer.unwrap_or_default())
            }
            ("new" | "unchanged", None) => {}
            ("written", Some(old)) => put.was_bytes = old.parse().ok(),
            ("mode", Some(old)) => {
                put.mode = self.mode.map(|mode| format!("{mode:o}"));
                put.was_mode = Some(old.to_string());
            }
            _ => bail!("{at}: the host answered {:?}", answer.unwrap_or_default()),
        }
        Ok(put)
    }

    /// Runs `command` on the host over ssh with `input` on its stdin, and returns ssh's exit
    /// code, its stdout and stderr together, and the seconds it took.
    fn call(&self, at: &str, command: &str, input: File) -> Result<(i32, String, f64)> {
        let timeout = Duration::from_secs(self.timeout);
        // A file rather than a pipe: a ControlMaster that ssh starts keeps its stderr open.
        let (path, out) = temp_file(&std::env::temp_dir())?;
        let reader = File::open(&path);
        fs::remove_file(&path)?;
        let reader = reader.with_context(|| format!("reading {}", path.display()))?;
        let signals = process::Signals::catch();
        let start = Instant::now();
        let deadline = deadline(timeout)?;
        let mut ssh = Process::new(self.ssh);
        ssh.args(["-o", "BatchMode=yes", "-T", "--", self.host, command])
            .stdin(Stdio::from(input))
            .stdout(out.try_clone()?)
            .stderr(out.try_clone()?);
        // ssh runs in a group of its own, which kit kills with a ProxyCommand on a timeout or
        // a signal.
        let mut child = process::own_group(&mut ssh).spawn().context("starting ssh")?;
        let finished = process::finish(&mut child, start, deadline, Stop::Kill);
        drop(signals);
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let (end, status, seconds) = finished?;
        if matches!(end, End::TimedOut) {
            bail!(
                "{at}: ssh stopped after {}s; the file is replaced only if the host got it whole",
                self.timeout
            );
        }
        let mut output = Vec::new();
        reader.take(1 << 20).read_to_end(&mut output)?;
        let Some(code) = status.code() else {
            bail!("{at}: ssh {}", crate::capture::signalled(status));
        };
        Ok((code, String::from_utf8_lossy(&output).into_owned(), seconds))
    }
}

/// The SHA-256 of the rest of `file` in hex, and its bytes.
fn sha256(file: &mut File) -> std::io::Result<(String, u64)> {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    let mut bytes = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
        bytes += read as u64;
    }
    let hex = context.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
    Ok((hex, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file whose content the host already has is reported unchanged before the script
    /// writes anything: no mktemp, no mv. A stub ssh runs the remote command locally, with
    /// mktemp and mv that record their call and fail; a changed file proves they are reached.
    #[test]
    fn unchanged_writes_nothing() {
        let mut check = Process::new("sh");
        check.args(["-c", "stat -c %a / && sha256sum </dev/null"]);
        if !check.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success() {
            eprintln!("skipped: needs stat -c and sha256sum");
            return;
        }
        let dir = std::env::temp_dir().join(format!("kit-put-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        let script = |path: &Path, text: &str| {
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let called = dir.join("called");
        for program in ["mktemp", "mv"] {
            let stub = format!("#!/bin/sh\necho {program} >> '{}'\nexit 1\n", called.display());
            script(&dir.join("bin").join(program), &stub);
        }
        let ssh = dir.join("ssh");
        let stub = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nPATH='{}':$PATH exec sh -c \"$last\"\n",
            dir.join("bin").display()
        );
        script(&ssh, &stub);
        let (local, remote) = (dir.join("local"), dir.join("remote"));
        fs::write(&local, "listen 80;\n").unwrap();
        fs::write(&remote, "listen 80;\n").unwrap();
        let target =
            Target { ssh: &ssh, host: "stub", sudo: false, into: false, mode: None, timeout: 10 };
        let remote_word = remote.to_str().unwrap();

        let put = target.put(&local, remote_word, 0o644).unwrap();
        assert_eq!(put.result, "unchanged");
        assert!(!called.exists(), "{:?}", fs::read_to_string(&called));
        assert_eq!(fs::read_to_string(&remote).unwrap(), "listen 80;\n");

        fs::write(&local, "listen 81;\n").unwrap();
        assert!(target.put(&local, remote_word, 0o644).is_err());
        assert_eq!(fs::read_to_string(&called).unwrap(), "mktemp\n");
        assert_eq!(fs::read_to_string(&remote).unwrap(), "listen 80;\n");
        fs::remove_dir_all(&dir).unwrap();
    }
}
