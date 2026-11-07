//! `kit ssh get`: copies files from a host and writes nothing there. One ssh call runs a POSIX
//! sh script that expands the REMOTE words (a glob, a directory) and lists the files with their
//! sizes; then each file comes in an ssh call of its own over the same connection (ssh's
//! ControlMaster), its content on stdout into a temporary
//! file beside its target, which is checked against the SHA-256 the host computed and renamed
//! into place.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::put::{Failed, Unreached, sha256, unreached};
use super::{PREFIX, SUDO, host_name, spawn_ssh, ssh_args, sudo_refused};
use crate::Ctx;
use crate::capture::signalled;
use crate::img::{temp_file, temp_file_mode};
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, End, Stop};
use crate::project::{default_out, socket_dir, words};
use crate::shell::quote;
use crate::tools;

#[derive(clap::Args)]
pub struct GetArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// What to copy: a file, a quoted glob the host expands, or a directory, which comes whole
    /// with its tree. A relative path or one starting with ~/ is in the home directory.
    #[arg(required = true, num_args = 1..)]
    remote: Vec<String>,
    /// Where the files go: a directory, or the file for a single REMOTE file [default:
    /// ssh/ALIAS/ in kit's output directory]. A directory keeps its name and tree below it.
    #[arg(long, value_name = "DIR|FILE")]
    out: Option<PathBuf>,
    /// Read as root through `sudo -n`, which fails rather than ask for a password.
    #[arg(long)]
    sudo: bool,
    /// Refuse a directory whose files add up to more than this many MB.
    #[arg(long, value_name = "MB", default_value_t = 100)]
    max_mb: u64,
    /// Seconds before kit stops the whole run: the listing and every file.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// What happened to one file, as `--json` prints it.
#[derive(Debug, Serialize)]
struct Got {
    host: String,
    remote: String,
    local: PathBuf,
    /// `new`, `written` or `unchanged`.
    result: &'static str,
    bytes: u64,
    /// The size of the local file replaced.
    #[serde(skip_serializing_if = "Option::is_none")]
    was_bytes: Option<u64>,
    sha256: String,
    seconds: f64,
}

impl Got {
    /// `web:/var/log/app.log -> runtime/kit/ssh/web/app.log: new, 412 KB`.
    fn line(&self) -> String {
        let what = match (self.result, self.was_bytes) {
            ("written", Some(was)) => format!("written, {} (was {})", size(self.bytes), size(was)),
            ("new", _) => format!("new, {}", size(self.bytes)),
            (result, _) => result.to_string(),
        };
        let local = std::env::current_dir()
            .ok()
            .and_then(|cwd| self.local.strip_prefix(cwd).ok().map(Path::to_path_buf))
            .unwrap_or_else(|| self.local.clone());
        format!(
            "{}:{} -> {}: {what}",
            self.host,
            shown(&self.remote),
            shown(&local.to_string_lossy())
        )
    }
}

/// A name as printed: as it is, or quoted with escapes when it holds a newline or another
/// control character, so it stays on its line.
fn shown(name: &str) -> String {
    if name.contains(char::is_control) { format!("{name:?}") } else { name.to_string() }
}

/// The script the host runs to list what the REMOTE words name, with the ssh user's home as `$1`
/// and the words as the rest. It writes nothing and prints NUL-separated records: `F PATH`
/// for a file, `D PATH PHYSICAL` for a directory followed by `f SIZE RELATIVE` for each regular
/// file below it (links are left out), PHYSICAL being the directory's real path. A word that is
/// no existing path is a glob: it expands without field splitting, so a name with spaces comes
/// through whole. A path found nowhere (or under a directory the user cannot search, which is
/// `Permission denied`), a socket or a failure of find stops it with a message on stderr; a file
/// that vanished while find walked is reported as `kit:skipped LINE` and left out.
const LIST: &str = r#"h=$1; shift
list() {
  { err=$(
    if find . -maxdepth 0 -printf '' 2>/dev/null; then
      find -H "$1" -type f -printf 'f\0%s\0%P\0'
    else
      find -H "$1" -type f -exec sh -c 'd=${1%/}; shift; st=0; for p; do if s=$(stat -c %s -- "$p" 2>/dev/null); then printf "f\0%s\0%s\0" "$s" "${p#"$d"/}"; elif [ -e "$p" ]; then echo "stat: $p: cannot be read" >&2; st=1; else echo "find: $p: No such file or directory" >&2; fi; done; exit "$st"' sh "$1" {} +
    fi 2>&1 >&3 3>&-
  ); st=$?; } 3>&1
  printf '%s\n' "$err" | grep 'No such file or directory$' | while IFS= read -r l; do printf 'kit:skipped %s\n' "$l" >&2; done
  bad=$(printf '%s\n' "$err" | grep -v 'No such file or directory$')
  if [ -n "$bad" ]; then printf '%s\n' "$bad" >&2; exit 1; fi
  [ "$st" = 0 ] || [ -n "$err" ] || { printf '%s: not every file could be listed\n' "$1" >&2; exit 1; }
}
missing() {
  d=$1
  while :; do
    case $d in */*) d=${d%/*}; [ -n "$d" ] || d=/ ;; *) d=. ;; esac
    if [ -d "$d" ]; then
      [ -x "$d" ] || { printf '%s: Permission denied\n' "$1" >&2; exit 1; }
      break
    fi
  done
  printf '%s: No such file or directory\n' "$1" >&2; exit 1
}
emit() {
  if [ -d "$1" ]; then
    printf 'D\0%s\0%s\0' "$1" "$(CDPATH= cd -P -- "$1" && pwd -P)"
    list "$1"
  elif [ -f "$1" ]; then
    printf 'F\0%s\0' "$1"
  else
    printf '%s is neither a regular file nor a directory\n' "$1" >&2; exit 1
  fi
}
ifs=$IFS
for p; do
  case $p in "~") p=$h ;; "~/"*) p=$h/${p#"~/"} ;; /*) ;; *) p=./$p ;; esac
  while :; do case $p in ?*/) p=${p%/} ;; *) break ;; esac; done
  if [ -e "$p" ]; then emit "$p"; continue; fi
  IFS=
  for m in $p; do
    [ -e "$m" ] || missing "$m"
    IFS=$ifs
    emit "$m"
    IFS=
  done
  IFS=$ifs
done
"#;

/// The script the host runs for a file, with its path as `$1` and the hash of the local copy
/// as `$2` (empty when there is none). It prints `kit:get RESULT HASH MODE` on stderr, `unchanged`
/// without sending anything when the hashes match, else `sent` and then the content on stdout.
/// The hash comes before the content, so a file that changes in between arrives with the wrong
/// hash and replaces nothing. A file that is gone prints `kit:get gone` and exits 0.
const FETCH: &str = r#"f=$1 l=$2
[ -e "$f" ] || [ -L "$f" ] || { echo "kit:get gone" >&2; exit 0; }
[ -f "$f" ] || { printf '%s is not a regular file\n' "$f" >&2; exit 1; }
o=$(sha256sum < "$f") || exit 1
h=${o%% *}
m=$(stat -c %a -- "$f") || exit 1
if [ "$h" = "$l" ]; then echo "kit:get unchanged $h $m" >&2; exit 0; fi
echo "kit:get sent $h $m" >&2
cat < "$f"
"#;

/// One file to copy.
struct Item {
    /// The path on the host as the scripts take it: absolute, or `./` and a relative path.
    path: String,
    dest: PathBuf,
}

/// What the listing found for one REMOTE match.
enum Found {
    File { path: String },
    Dir { path: String, physical: String, files: Vec<(String, u64)> },
}

pub fn run(ctx: &Ctx, args: GetArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    if args.remote.iter().any(|remote| remote.is_empty() || remote.contains('\0')) {
        return Err(usage("REMOTE: empty"));
    }
    let end = deadline(Duration::from_secs(args.timeout))?;
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    // One connection serves the whole run: the listing starts a master that the files use and
    // that `close` ends, or that ends by itself 30 seconds after the last. The socket is this
    // run's own.
    let control = socket_dir().ok().map(|dir| dir.join(format!("%C-{}", std::process::id())));
    let source = Source {
        ssh: &ssh,
        host: &args.alias,
        sudo: args.sudo,
        timeout: args.timeout,
        end,
        control,
    };
    let result = copy(ctx, &args, &source);
    source.close();
    result
}

fn copy(ctx: &Ctx, args: &GetArgs, source: &Source) -> Result<()> {
    let found = source.list(&args.remote)?;

    // Everything is checked before the first file comes.
    let mut notes = Vec::new();
    let limit = args.max_mb.saturating_mul(1 << 20);
    for found in &found {
        if let Found::Dir { path, files, .. } = found {
            let total: u64 = files.iter().map(|(_, size)| size).sum();
            let at = shown(&source.label(path));
            if total > limit {
                return Err(usage(format!(
                    "{at}: {} files, {}; above --max-mb {}; raise it to copy the tree",
                    files.len(),
                    size(total),
                    args.max_mb
                )));
            }
            notes.push(format!("{at}: directory, {} files, {}", files.len(), size(total)));
        }
    }
    let items = destinations(ctx, args, &found)?;
    if !ctx.json {
        for note in &notes {
            println!("{note}");
        }
    }
    let mut done: Vec<Entry> = Vec::new();
    for item in items {
        match source.fetch(&item) {
            Ok(Some(got)) => {
                if !ctx.json {
                    println!("{}", got.line());
                }
                done.push(Entry::Got(got));
            }
            Ok(None) => {}
            Err(error) => {
                if ctx.json {
                    if let Some(unreached) = error.downcast_ref::<Unreached>() {
                        done.push(Entry::Failed(Failed {
                            host: args.alias.clone(),
                            local: item.dest.clone(),
                            remote: plain(&item.path).to_string(),
                            result: "failed",
                            errors: unreached.lines.clone(),
                        }));
                    }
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

/// An entry of `--json`: a file copied, or the file whose ssh could not connect or log in.
#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Got(Got),
    Failed(Failed),
}

/// A path on the host as shown: without the `./` kit gives a relative one.
fn plain(path: &str) -> &str {
    path.strip_prefix("./").unwrap_or(path)
}

/// The last component of a path on the host, or None for `/`, `.` and `..`.
fn base(path: &str) -> Option<&str> {
    path.rsplit('/').next().filter(|name| !matches!(*name, "" | "." | ".."))
}

/// Where each file goes: below `--out` or `ssh/ALIAS/` in kit's output directory, a file
/// under its own name, a directory under its name with its tree. `--out` names the file itself
/// for a single REMOTE word that has no glob characters and names a single file; a glob always
/// means a directory.
fn destinations(ctx: &Ctx, args: &GetArgs, found: &[Found]) -> Result<Vec<Item>> {
    // Absolute, so `local` in `--json` is; the printed line shows it relative to the cwd.
    let into =
        args.out.as_ref().is_some_and(|out| out.as_os_str().as_encoded_bytes().ends_with(b"/"));
    let out = args.out.as_deref().map(std::path::absolute).transpose().context("--out")?;
    let single = match (found, args.remote.as_slice(), &out) {
        ([Found::File { path }], [word], Some(out))
            if !into && !word.contains(['*', '?', '[']) && !out.is_dir() =>
        {
            Some(Item { path: path.clone(), dest: out.clone() })
        }
        _ => None,
    };
    if let Some(item) = single {
        return Ok(vec![item]);
    }
    let root = match out {
        Some(out) => {
            if out.exists() && !out.is_dir() {
                return Err(usage(format!(
                    "--out {}: a file; a glob, several files or a directory need a directory",
                    out.display()
                )));
            }
            out
        }
        None => crate::project::absolute(&default_out(ctx.project.as_ref(), "ssh")?)
            .join(words(&args.alias)),
    };
    let mut items = Vec::new();
    for found in found {
        match found {
            Found::File { path } => {
                let name = base(path).ok_or_else(|| usage(format!("{path}: no file name")))?;
                items.push(Item { path: path.clone(), dest: root.join(name) });
            }
            Found::Dir { path, physical, files } => {
                let name = base(path).or_else(|| base(physical)).unwrap_or("root");
                for (rel, _) in files {
                    // The host names these: nothing may point out of the directory.
                    if rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
                        bail!("{path}: {rel:?}: not a path below the directory");
                    }
                    items.push(Item {
                        path: format!("{path}/{rel}"),
                        dest: root.join(name).join(rel),
                    });
                }
            }
        }
    }
    // The same file named twice is copied once; two files for one place are an error. Places
    // are compared without case, as a Mac's file system does, so `README` and `readme` cannot
    // overwrite each other there.
    let mut taken: HashMap<String, (PathBuf, String)> = HashMap::new();
    let mut unique = Vec::new();
    for item in items {
        match taken.get(&folded(&item.dest)) {
            Some((_, path)) if *path == item.path => {}
            Some((dest, path)) => {
                let case = if *dest == item.dest { "" } else { " (the names differ only in case)" };
                return Err(usage(format!(
                    "{} and {}: both would be {}{case}; name one of them, or use --out",
                    plain(path),
                    plain(&item.path),
                    item.dest.display()
                )));
            }
            None => {
                taken.insert(folded(&item.dest), (item.dest.clone(), item.path.clone()));
                unique.push(item);
            }
        }
    }
    for item in &unique {
        if item.dest.ancestors().skip(1).any(|ancestor| taken.contains_key(&folded(ancestor))) {
            return Err(usage(format!(
                "{}: a file and a directory both want {}",
                plain(&item.path),
                item.dest.display()
            )));
        }
    }
    Ok(unique)
}

/// A place without regard to case.
fn folded(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The host and how to reach it.
struct Source<'a> {
    ssh: &'a Path,
    host: &'a str,
    sudo: bool,
    timeout: u64,
    /// When the run must be over.
    end: Instant,
    /// ssh's ControlPath, None without a directory for it.
    control: Option<PathBuf>,
}

/// The longest `ssh -O exit` may take to end the master.
const CLOSE: Duration = Duration::from_secs(5);

impl Source<'_> {
    /// The options of every ssh call: the control socket, when kit has a directory for it.
    fn options(&self) -> Vec<String> {
        let Some(path) = &self.control else { return Vec::new() };
        ["ControlMaster=auto", &format!("ControlPath={}", path.display()), "ControlPersist=30"]
            .iter()
            .flat_map(|option| ["-o".to_string(), option.to_string()])
            .collect()
    }

    /// Ends the master connection the run started, if one runs, in a group of its own that
    /// kit kills after CLOSE.
    fn close(&self) {
        let Some(path) = &self.control else { return };
        let mut command = Process::new(self.ssh);
        command
            .args(["-o", &format!("ControlPath={}", path.display()), "-O", "exit", "--"])
            .arg(self.host)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = process::own_group(&mut command).spawn() else { return };
        // Not `process::finish`, which gives up at once after a signal kit caught, when this
        // is most needed.
        let end = Instant::now() + CLOSE;
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() >= end {
                // SAFETY: the child leads a group of its own.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The time left of `--timeout`; fails when it is up.
    fn left(&self) -> Result<Duration> {
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("{}: --timeout {}s is up", self.host, self.timeout);
        }
        Ok(left)
    }

    /// `HOST:PATH`, for a message or a line.
    fn label(&self, path: &str) -> String {
        format!("{}:{}", self.host, plain(path))
    }

    fn sudo(&self) -> &'static str {
        if self.sudo { SUDO } else { "" }
    }

    /// Lists what the REMOTE words name, in one ssh call.
    fn list(&self, remote: &[String]) -> Result<Vec<Found>> {
        let at = format!("{}:{}", self.host, remote.join(" "));
        let patterns: Vec<String> = remote.iter().map(|word| quote(word)).collect();
        // The login shell expands "$HOME" and splits the words; the script gets them whole.
        let command =
            format!("{}sh -c {} kit \"$HOME\" {}", self.sudo(), quote(LIST), patterns.join(" "));
        let answer = super::exchange(
            self.ssh,
            self.host,
            &self.options(),
            &command,
            Stdio::null(),
            false,
            true,
            self.left()?,
            Stop::Leader,
        )?
        .ok_or_else(|| {
            anyhow::anyhow!("{at}: ssh stopped after {}s; nothing was copied", self.timeout)
        })?;
        if answer.status.code().is_none() {
            bail!("{at}: ssh {}", signalled(answer.status));
        }
        let stderr = String::from_utf8_lossy(&answer.stderr);
        let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
        let errors: Vec<&str> =
            lines.iter().copied().filter(|line| !line.starts_with("kit:skipped ")).collect();
        self.check(&at, answer.code, &errors)?;
        for line in lines.iter().filter_map(|line| line.strip_prefix("kit:skipped ")) {
            eprintln!("warning: {}: skipped, it vanished: {}", self.host, shown(line));
        }
        parse(&at, &answer.stdout)
    }

    /// Fails with the host's error unless ssh exited 0.
    fn check(&self, at: &str, code: i32, errors: &[&str]) -> Result<()> {
        match code {
            0 => Ok(()),
            255 => Err(unreached(at.to_string(), errors)),
            code if self.sudo && sudo_refused(code, errors.last().copied()) => {
                bail!("{}: sudo needs a password (sudo -n)", self.host)
            }
            code => match errors.last() {
                Some(error) if !self.sudo && error.ends_with("Permission denied") => {
                    bail!("{at}: {error}; use --sudo to read it as root")
                }
                Some(error) => bail!("{at}: {error}"),
                None => bail!("{at}: the host's script exited with {code}"),
            },
        }
    }

    /// Copies one file: its content goes to a temporary file beside `dest`, and only a file
    /// whose hash is the host's replaces `dest`. None, with a warning, for a file the host no
    /// longer has. A signal is caught until the file is in place, and ends the copy between
    /// its steps with the temporary file removed.
    fn fetch(&self, item: &Item) -> Result<Option<Got>> {
        let _signals = process::Signals::catch();
        let at = self.label(&item.path);
        let dest = &item.dest;
        let previous = match fs::metadata(dest) {
            Ok(meta) if meta.is_file() => Some(meta),
            Ok(_) => bail!(
                "{}: exists and is not a regular file; kit replaces files only",
                dest.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("reading {}", dest.display())),
        };
        let (local_hash, was_bytes) = match &previous {
            Some(_) => {
                let mut file =
                    File::open(dest).with_context(|| format!("reading {}", dest.display()))?;
                let (hash, bytes) =
                    sha256(&mut file).with_context(|| format!("reading {}", dest.display()))?;
                (hash, Some(bytes))
            }
            None => (String::new(), None),
        };
        let dir = dest.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let (temp, file) = temp_file_mode(dir, 0o600)?;
        let temp = Temp(temp);
        let command = format!(
            "{}sh -c {} kit {} '{local_hash}'",
            self.sudo(),
            quote(FETCH),
            quote(&item.path)
        );
        let (code, stderr, seconds) = self.call(&at, &command, file, &temp.0)?;
        let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
        let errors: Vec<&str> =
            lines.iter().copied().filter(|line| !line.starts_with("kit:get ")).collect();
        self.check(&at, code, &errors)?;
        let answer = lines.iter().find_map(|line| line.strip_prefix("kit:get "));
        if answer == Some("gone") {
            eprintln!("warning: {}: skipped, it vanished", shown(&at));
            return Ok(None);
        }
        let words: Vec<&str> = answer.unwrap_or_default().split(' ').collect();
        let [result, hash, mode] = words[..] else {
            bail!("{at}: the host answered {:?}", answer.unwrap_or_default());
        };
        let got = |result, bytes| Got {
            host: self.host.to_string(),
            remote: at.strip_prefix(&format!("{}:", self.host)).unwrap_or(&at).to_string(),
            local: dest.clone(),
            result,
            bytes,
            was_bytes,
            sha256: hash.to_string(),
            seconds,
        };
        if result == "unchanged" && hash == local_hash {
            return Ok(Some(got("unchanged", was_bytes.unwrap_or_default())));
        }
        if result != "sent" {
            bail!("{at}: the host answered {:?}", answer.unwrap_or_default());
        }
        let mut copy =
            File::open(&temp.0).with_context(|| format!("reading {}", temp.0.display()))?;
        let (copy_hash, bytes) = sha256(&mut copy)?;
        if copy_hash != hash {
            bail!("{at}: the file arrived changed or cut short; {} is as it was", dest.display());
        }
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        // A replaced file keeps its permissions; a new one gets the host's without setuid and
        // setgid, and always readable and writable by its owner, so a host file of mode 000 can
        // be read here and fetched again.
        let mode = match &previous {
            Some(meta) => meta.permissions().mode() & 0o7777,
            None => (u32::from_str_radix(mode, 8).unwrap_or(0o600) & 0o777) | 0o600,
        };
        fs::set_permissions(&temp.0, fs::Permissions::from_mode(mode))?;
        fs::rename(&temp.0, dest).with_context(|| format!("replacing {}", dest.display()))?;
        temp.keep();
        Ok(Some(got(if previous.is_some() { "written" } else { "new" }, bytes)))
    }

    /// Runs `command` on the host over ssh with its stdout in `stdout`, and returns ssh's exit
    /// code, its stderr (the first MiB) and the seconds it took. A timeout or a signal kills
    /// ssh; `log` names the pidfile's file.
    fn call(
        &self,
        at: &str,
        command: &str,
        stdout: File,
        log: &Path,
    ) -> Result<(i32, String, f64)> {
        let (path, errors) = temp_file(&std::env::temp_dir())?;
        let reader = File::open(&path);
        fs::remove_file(&path)?;
        let mut reader = reader.with_context(|| format!("reading {}", path.display()))?;
        process::stop_orphan_leaders(PREFIX)?;
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let begin = Instant::now();
        let limit = begin + self.left()?;
        let mut ssh = Process::new(self.ssh);
        ssh.args(ssh_args(&self.options(), self.host, command))
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(errors);
        let (mut child, key) = spawn_ssh(&mut ssh, true, log, || {})?;
        let pid = child.id() as libc::pid_t;
        // Stop::Leader: a ControlMaster this ssh started, and its ProxyCommand, stay for the
        // next file.
        let finished = process::finish(&mut child, begin, limit, Stop::Leader);
        let forgotten = key.map_or(Ok(()), |key| process::forget(&key, pid));
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        let (end, status, seconds) = finished?;
        forgotten?;
        if matches!(end, End::TimedOut) {
            bail!("{at}: ssh stopped at --timeout {}s; the file is not replaced", self.timeout);
        }
        let Some(code) = status.code() else {
            bail!("{at}: ssh {}", signalled(status));
        };
        let mut stderr = Vec::new();
        (&mut reader).take(1 << 20).read_to_end(&mut stderr)?;
        Ok((code, String::from_utf8_lossy(&stderr).into_owned(), seconds))
    }
}

/// The temporary file beside a target, removed unless `keep` says it was renamed.
struct Temp(PathBuf);

impl Temp {
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The records of `LIST`.
fn parse(at: &str, stdout: &[u8]) -> Result<Vec<Found>> {
    let mut fields = stdout.split(|&byte| byte == 0);
    let mut text = |what: &str| -> Result<String> {
        let field = fields.next().with_context(|| format!("{at}: the listing ended in {what}"))?;
        String::from_utf8(field.to_vec()).map_err(|_| {
            anyhow::anyhow!(
                "{at}: a name that is not UTF-8: {:?}",
                field.escape_ascii().to_string()
            )
        })
    };
    let number = |text: String| -> Result<u64> {
        text.parse().map_err(|_| anyhow::anyhow!("{at}: the host listed the size {text:?}"))
    };
    let mut found = Vec::new();
    loop {
        match text("a record")?.as_str() {
            "" => break,
            "F" => {
                found.push(Found::File { path: text("a file")? });
            }
            "D" => {
                let path = text("a directory")?;
                let physical = text("a directory")?;
                found.push(Found::Dir { path, physical, files: Vec::new() });
            }
            "f" => {
                let size = number(text("a file")?)?;
                let rel = text("a file")?;
                match found.last_mut() {
                    Some(Found::Dir { files, .. }) => files.push((rel, size)),
                    _ => bail!("{at}: the host listed a file outside a directory"),
                }
            }
            other => bail!("{at}: the host listed {other:?}"),
        }
    }
    for found in &mut found {
        if let Found::Dir { files, .. } = found {
            files.sort();
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `README` and `readme` of one host directory would be one file on a case-insensitive file
    /// system, the second overwriting the first: the run is refused before any copy.
    #[test]
    fn names_that_differ_only_in_case_are_refused() {
        let ctx = Ctx { json: false, project: None, start: PathBuf::from(".") };
        let args = GetArgs {
            alias: "stub".into(),
            remote: vec!["/srv/docs".into()],
            out: Some(PathBuf::from("/tmp/kit-get-case-never-made")),
            sudo: false,
            max_mb: 100,
            timeout: 10,
        };
        let dir = |names: &[&str]| Found::Dir {
            path: "/srv/docs".into(),
            physical: "/srv/docs".into(),
            files: names.iter().map(|name| (name.to_string(), 1)).collect(),
        };
        let error = destinations(&ctx, &args, &[dir(&["README", "readme"])]).err().unwrap();
        assert!(error.to_string().contains("differ only in case"), "{error}");
        assert_eq!(destinations(&ctx, &args, &[dir(&["README", "notes"])]).unwrap().len(), 2);
    }

    /// A transfer cut short replaces nothing: the file that was there stays as it was and no
    /// temporary file stays beside it. A stub ssh runs the remote command locally, with a `cat`
    /// that sends half the content and exits 0, as a connection closed early would; the same
    /// call with the real `cat` replaces the file and keeps its mode.
    #[test]
    fn cut_short_keeps_the_local_file() {
        let mut check = Process::new("sh");
        check.args(["-c", "stat -c %a / && sha256sum </dev/null"]);
        if !check.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success() {
            eprintln!("skipped: needs stat -c and sha256sum");
            return;
        }
        let dir = std::env::temp_dir().join(format!("kit-get-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("local")).unwrap();
        let script = |path: &Path, text: &str| {
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(&dir.join("bin/cat"), "#!/bin/sh\nhead -c 5\n");
        let ssh = dir.join("ssh");
        let stub = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nif [ -e '{0}/cut' ]; then PATH='{0}/bin':$PATH; fi\nexec sh -c \"$last\"\n",
            dir.display()
        );
        script(&ssh, &stub);
        let (remote, dest) = (dir.join("remote"), dir.join("local/copy"));
        fs::write(&remote, "listen 81;\n").unwrap();
        fs::write(&dest, "listen 80;\n").unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o640)).unwrap();
        let source = Source {
            ssh: &ssh,
            host: "stub",
            sudo: false,
            timeout: 10,
            end: Instant::now() + Duration::from_secs(10),
            control: None,
        };
        let item = Item { path: remote.to_str().unwrap().to_string(), dest: dest.clone() };

        fs::write(dir.join("cut"), "").unwrap();
        let error = source.fetch(&item).unwrap_err().to_string();
        assert!(error.contains("changed or cut short"), "{error}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "listen 80;\n");
        let names: Vec<_> = fs::read_dir(dir.join("local")).unwrap().collect();
        assert_eq!(names.len(), 1, "{names:?}");

        fs::remove_file(dir.join("cut")).unwrap();
        let got = source.fetch(&item).unwrap().unwrap();
        assert_eq!((got.result, got.bytes, got.was_bytes), ("written", 11, Some(11)));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "listen 81;\n");
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(source.fetch(&item).unwrap().unwrap().result, "unchanged");
        fs::remove_dir_all(&dir).unwrap();
    }
}
