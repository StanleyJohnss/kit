//! `kit ssh get`: copies files from a host and writes nothing there, in one ssh call. A POSIX sh
//! script on the host expands the REMOTE words (a glob, a directory) and streams what they
//! name: first a listing of the files with their sizes, then every file as a frame (a header
//! line, the path, exactly the declared number of content bytes, the SHA-256 the host computed
//! after sending). kit writes each file to a temporary file beside its target, checks the hash
//! and renames it into place.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::put::{Unreached, sha256, unreached};
use super::{LOCALE, SUDO, host_name, spawn_ssh, ssh_args, sudo_refused};
use crate::Ctx;
use crate::capture::signalled;
use crate::img::{temp_file, temp_file_mode};
use crate::output::{missing, print_json, size, usage};
use crate::process::{self, End, Stop};
use crate::project::{default_out, words};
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
    /// Seconds the whole run may take, the transfer included; raise it for a large copy.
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

/// An entry of `--json`: a file copied, or a file or run that failed.
#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Got(Got),
    Failed(Failed),
}

/// A failure in `--json`: ssh could not connect or log in (its own lines), or one file could
/// not be copied (the reason).
#[derive(Serialize)]
struct Failed {
    host: String,
    /// Absolute; left out when the failure names no place here.
    #[serde(skip_serializing_if = "Option::is_none")]
    local: Option<PathBuf>,
    remote: String,
    /// `failed`.
    result: &'static str,
    errors: Vec<String>,
}

/// The sh script the host runs, with the ssh user's home as `$1` and the REMOTE words as the
/// rest, after `LOCALE`. It writes nothing on the host. Two passes expand the words (a word
/// that names an existing path is that path, `F`; any other is a glob, expanded without field
/// splitting, so a name with spaces comes through whole, `G`).
///
/// The `list` pass prints NUL-terminated fields: `F PATH` or `G PATH` for a file, `D PATH
/// PHYSICAL` for a directory followed by `f SIZE RELATIVE` for each regular file below it
/// (links are left out), `W LINE` for a match or file that vanished meanwhile, then `E`. A path
/// found nowhere, a directory the user cannot search, a socket or a failure of find stops it
/// with a message on stderr and exit 1.
///
/// The `send` pass then prints one frame per file: the line `f PATHLEN SIZE MODE`, the PATHLEN
/// bytes of the path, exactly SIZE bytes of content (padded with zeros or cut when the file
/// changed size meanwhile, so the framing never slips), and a line with the SHA-256 of the file
/// as it is after sending, or `gone` when it cannot be read. `x PATHLEN 0 0` and the path say
/// the file is gone, `e PATHLEN 0 0` and the path that it cannot be read. `z 0 0 0` ends the
/// stream. kit hashes what it received, so a file that changed while sent fails there.
///
/// A host with neither `sha256sum` nor `shasum` stops the script first, with exit 3.
///
/// `SEND` holds the functions the pass needs, so that `find -exec sh -c` can define them too.
/// It has no single quote. `sz`, `md` and `sha` use GNU, BusyBox and macOS tools in turn.
const SCRIPT: &str = r#"h=$1; shift
command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || {
  echo "the host has neither sha256sum nor shasum" >&2; exit 3
}
SEND='sz() { stat -c %s -- "$1" 2>/dev/null || stat -f %z -- "$1" 2>/dev/null || wc -c < "$1" 2>/dev/null; }
md() { stat -c %a -- "$1" 2>/dev/null || stat -f %Lp -- "$1" 2>/dev/null || echo 644; }
sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }
rec() { kn=$(printf %s "$2" | wc -c); kn=$((kn)); printf "%s %s 0 0\n" "$1" "$kn"; printf %s "$2"; }
send() {
  kf=$1
  [ -e "$kf" ] || { rec x "$kf"; return; }
  [ -r "$kf" ] || { rec e "$kf"; return; }
  ks=$(sz "$kf") || { rec x "$kf"; return; }
  ks=$((ks)); km=$(md "$kf")
  kn=$(printf %s "$kf" | wc -c); kn=$((kn))
  printf "f %s %s %s\n" "$kn" "$ks" "$km"
  printf %s "$kf"
  { head -c "$ks" "$kf" 2>/dev/null; head -c "$ks" /dev/zero; } | head -c "$ks"
  ko=$(sha 2>/dev/null < "$kf") && ko=${ko%% *} || ko=
  printf "%s\n" "${ko:-gone}"
}'
eval "$SEND"
list() {
  { err=$(
    if find . -maxdepth 0 -printf '' 2>/dev/null; then
      find -H "$1" -type f -printf 'f\0%s\0%P\0'
    else
      find -H "$1" -type f -exec sh -c 'd=${1%/}; shift; st=0; for p; do if s=$(stat -c %s -- "$p" 2>/dev/null || stat -f %z -- "$p" 2>/dev/null); then printf "f\0%s\0%s\0" "$s" "${p#"$d"/}"; elif [ -e "$p" ]; then echo "stat: $p: cannot be read" >&2; st=1; else echo "find: $p: No such file or directory" >&2; fi; done; exit "$st"' sh "$1" {} +
    fi 2>&1 >&3 3>&-
  ); st=$?; } 3>&1
  printf '%s\n' "$err" | grep 'No such file or directory$' | while IFS= read -r l; do printf 'W\0%s\0' "$l"; done
  bad=$(printf '%s\n' "$err" | grep -v 'No such file or directory$')
  if [ -n "$bad" ]; then printf '%s\n' "$bad" >&2; exit 1; fi
  [ "$st" = 0 ] || [ -n "$err" ] || { printf '%s: not every file could be listed\n' "$1" >&2; exit 1; }
}
sendall() {
  find -H "$1" -type f -exec sh -c "$SEND
for f; do send \"\$f\"; done" sh {} + 2>/dev/null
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
    if [ "$pass" = list ]; then
      printf 'D\0%s\0%s\0' "$1" "$(CDPATH= cd -P -- "$1" && pwd -P)"
      list "$1"
    else
      sendall "$1"
    fi
  elif [ -f "$1" ]; then
    if [ "$pass" = list ]; then printf '%s\0%s\0' "$2" "$1"; else send "$1"; fi
  elif [ "$pass" = list ]; then
    printf '%s is neither a regular file nor a directory\n' "$1" >&2; exit 1
  else
    rec x "$1"
  fi
}
ifs=$IFS
for pass in list send; do
  for p; do
    case $p in "~") p=$h ;; "~/"*) p=$h/${p#"~/"} ;; /*) ;; *) p=./$p ;; esac
    while :; do case $p in ?*/) p=${p%/} ;; *) break ;; esac; done
    if [ -e "$p" ]; then emit "$p" F; continue; fi
    IFS=
    for m in $p; do
      IFS=$ifs
      if [ -e "$m" ]; then
        emit "$m" G
      elif [ "$pass" = send ]; then
        rec x "$m"
      elif [ "$m" = "$p" ]; then
        missing "$m"
      else
        printf 'W\0%s: No such file or directory\0' "$m"
      fi
      IFS=
    done
    IFS=$ifs
  done
  if [ "$pass" = list ]; then printf 'E\0'; fi
done
printf 'z 0 0 0\n'
"#;

/// One file to copy.
struct Item {
    /// The path on the host as the script names it: absolute, or `./` and a relative path.
    path: String,
    dest: PathBuf,
    /// A file that is gone or changes while it is copied is skipped with a warning: a glob or a
    /// directory found it, the agent did not name it.
    skip: bool,
}

/// What the listing found for one REMOTE match.
enum Found {
    File { path: String, glob: bool },
    Dir { path: String, physical: String, files: Vec<(String, u64)> },
}

/// A path on the host as shown: without the `./` kit gives a relative one.
fn plain(path: &str) -> &str {
    path.strip_prefix("./").unwrap_or(path)
}

/// `HOST:PATH`, for a message or a line.
fn label(host: &str, path: &str) -> String {
    format!("{host}:{}", plain(path))
}

/// The path of the file `rel` below the directory `dir`, as the host's find prints it.
fn below(dir: &str, rel: &str) -> String {
    if dir == "/" { format!("/{rel}") } else { format!("{dir}/{rel}") }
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
        ([Found::File { path, glob }], [word], Some(out))
            if !into && !word.contains(['*', '?', '[']) && !out.is_dir() =>
        {
            Some(Item { path: path.clone(), dest: out.clone(), skip: *glob })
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
            Found::File { path, glob } => {
                let name = base(path).ok_or_else(|| usage(format!("{path}: no file name")))?;
                items.push(Item { path: path.clone(), dest: root.join(name), skip: *glob });
            }
            Found::Dir { path, physical, files } => {
                let name = base(path).or_else(|| base(physical)).unwrap_or("root");
                for (rel, _) in files {
                    // The host names these: nothing may point out of the directory.
                    if rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
                        bail!("{path}: {rel:?}: not a path below the directory");
                    }
                    items.push(Item {
                        path: below(path, rel),
                        dest: root.join(name).join(rel),
                        skip: true,
                    });
                }
            }
        }
    }
    // The same file named twice is copied once, and it fails if any of its names is explicit;
    // two files for one place are an error. Places are compared without case on a Mac, whose
    // file system does, so `README` and `readme` cannot overwrite each other there.
    let mut taken: HashMap<String, usize> = HashMap::new();
    let mut unique: Vec<Item> = Vec::new();
    for item in items {
        match taken.get(&folded(&item.dest)) {
            Some(&at) if unique[at].path == item.path => unique[at].skip &= item.skip,
            Some(&at) => {
                let (dest, path) = (&unique[at].dest, &unique[at].path);
                let case = if *dest == item.dest { "" } else { " (the names differ only in case)" };
                return Err(usage(format!(
                    "{} and {}: both would be {}{case}; name one of them, or use --out",
                    plain(path),
                    plain(&item.path),
                    item.dest.display()
                )));
            }
            None => {
                taken.insert(folded(&item.dest), unique.len());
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

/// A place as the local file system tells places apart: without regard to case on a Mac.
fn folded(path: &Path) -> String {
    let place = path.to_string_lossy();
    if cfg!(target_os = "macos") { place.to_lowercase() } else { place.into_owned() }
}
pub fn run(ctx: &Ctx, args: GetArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    if args.remote.iter().any(|remote| remote.is_empty() || remote.contains('\0')) {
        return Err(usage("REMOTE: empty"));
    }
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let signals = process::Signals::catch();
    let mut entries = Vec::new();
    let result = transfer(ctx, &args, &ssh, &mut entries);
    // Dropped before the last look at `interrupted`: a signal until then is seen, one after it
    // meets the default action and ends kit.
    drop(signals);
    if let Err(error) = &result
        && let Some(unreached) = error.downcast_ref::<Unreached>()
    {
        let local = args.out.as_deref().and_then(|out| std::path::absolute(out).ok());
        entries.push(Entry::Failed(Failed {
            host: args.alias.clone(),
            local,
            remote: args.remote.join(" "),
            result: "failed",
            errors: unreached.lines.clone(),
        }));
    }
    if ctx.json {
        print_json(&entries)?;
    }
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    result
}

/// Why the stream stopped before its end: ssh closed it, or the connection broke.
#[derive(Debug)]
struct Ended(String);

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "the stream was cut short in {}", self.0)
    }
}

impl std::error::Error for Ended {}

/// How the wait for the receiver ended.
#[derive(PartialEq)]
enum Waited {
    Finished,
    Interrupted,
    TimedOut,
}

/// The one ssh call: it starts with the sweep of an ssh a killed kit left and a pidfile for this
/// one, as the other reads do. A receiver thread takes the stream and lands the files; this
/// thread waits for it under `--timeout` and for signals, and stops ssh's whole group on a
/// timeout, a signal or an error of the receiver. The files that landed stay and are reported.
fn transfer(ctx: &Ctx, args: &GetArgs, ssh: &Path, entries: &mut Vec<Entry>) -> Result<()> {
    let at = format!("{}:{}", args.alias, args.remote.join(" "));
    let sudo = if args.sudo { SUDO } else { "" };
    let patterns: Vec<String> = args.remote.iter().map(|word| quote(word)).collect();
    // The login shell expands "$HOME" and splits the words; the script gets them whole.
    let command = format!(
        "{sudo}sh -c {} kit \"$HOME\" {}",
        quote(&format!("{LOCALE}{SCRIPT}")),
        patterns.join(" ")
    );
    let (path, errors) = temp_file(&std::env::temp_dir())?;
    let reader = File::open(&path);
    fs::remove_file(&path)?;
    let mut reader = reader.with_context(|| format!("reading {}", path.display()))?;
    super::sweep()?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let begin = Instant::now();
    let deadline = begin + Duration::from_secs(args.timeout);
    let mut ssh = Process::new(ssh);
    ssh.args(ssh_args(&[], &args.alias, &command))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(errors);
    let (mut child, key) = spawn_ssh(&mut ssh, true, &path, || {})?;
    let pid = child.id() as libc::pid_t;
    let stdout = child.stdout.take().context("ssh without stdout")?;
    let (waited, rx, result, finished, forgotten) = std::thread::scope(|scope| {
        let mut rx = Receiver { ctx, args, entries: Vec::new(), failures: Vec::new() };
        let mut handle = Some(scope.spawn(move || {
            let result = rx.receive(BufReader::with_capacity(1 << 18, stdout));
            (rx, result)
        }));
        let mut waited = Waited::Finished;
        while handle.as_ref().is_some_and(|handle| !handle.is_finished()) {
            if process::interrupted() != 0 {
                waited = Waited::Interrupted;
                break;
            }
            if Instant::now() >= deadline {
                waited = Waited::TimedOut;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut done = None;
        // The receiver failed on its own: ssh has no more to say that we want.
        let mut stop = waited != Waited::Finished;
        if !stop {
            let (rx, result) = handle.take().unwrap().join().expect("the receiver panicked");
            stop = matches!(&result, Err(error) if error.downcast_ref::<Ended>().is_none());
            done = Some((rx, result));
        }
        let limit = if stop { Instant::now() } else { deadline };
        let finished = process::finish(&mut child, begin, limit, Stop::Kill);
        let forgotten = key.map_or(Ok(()), |key| process::forget(&key, pid));
        let (rx, result) = match done {
            Some(done) => done,
            None => handle.take().unwrap().join().expect("the receiver panicked"),
        };
        (waited, rx, result, finished, forgotten)
    });
    let Receiver { entries: landed, failures, .. } = rx;
    entries.extend(landed);
    let (end, status, _) = finished?;
    forgotten?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    // The receiver's own error (a refusal, a usage error, a local write error) made kit stop ssh:
    // that is the error to report, not the timeout of the stop.
    let receiver_error = matches!(&result, Err(error) if error.downcast_ref::<Ended>().is_none());
    if waited == Waited::TimedOut || (matches!(end, End::TimedOut) && !receiver_error) {
        bail!(
            "{at}: ssh stopped at --timeout {}s after {} files; raise --timeout for a large copy",
            args.timeout,
            entries.iter().filter(|entry| matches!(entry, Entry::Got(_))).count()
        );
    }
    if receiver_error {
        return result;
    }
    if status.code() != Some(0) {
        let Some(code) = status.code() else { bail!("{at}: ssh {}", signalled(status)) };
        let mut stderr = Vec::new();
        (&mut reader).take(1 << 20).read_to_end(&mut stderr)?;
        let stderr = String::from_utf8_lossy(&stderr);
        let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
        check(&args.alias, args.sudo, &at, code, &lines)?;
    }
    result.map_err(|ended| anyhow::anyhow!("{at}: {ended:#}"))?;
    let mut failures = failures.into_iter();
    if let Some(first) = failures.next() {
        for error in failures {
            eprintln!("kit: {error:#}");
        }
        return Err(first);
    }
    Ok(())
}

/// Fails with the host's error for an ssh that exited `code`, other than 0.
fn check(host: &str, sudo: bool, at: &str, code: i32, errors: &[&str]) -> Result<()> {
    match code {
        0 => Ok(()),
        255 => Err(unreached(at.to_string(), errors)),
        3 if errors.last().is_some_and(|error| error.contains("neither sha256sum")) => {
            Err(missing(format!("{at}: {}", errors.last().unwrap())))
        }
        code if sudo && sudo_refused(code, errors.last().copied()) => {
            bail!("{host}: sudo needs a password (sudo -n)")
        }
        code => match errors.last() {
            Some(error) if !sudo && error.ends_with("Permission denied") => {
                bail!("{at}: {error}; use --sudo to read it as root")
            }
            Some(error) => bail!("{at}: {error}"),
            None => bail!("{at}: the host's script exited with {code}"),
        },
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

/// Takes the stream apart and lands the files as they come.
struct Receiver<'a> {
    ctx: &'a Ctx,
    args: &'a GetArgs,
    entries: Vec<Entry>,
    /// Files that failed; the run goes on with the others and fails at the end.
    failures: Vec<anyhow::Error>,
}

impl Receiver<'_> {
    /// Reads the listing, refuses what is too large, plans the destinations, then lands each
    /// frame. Ok once the stream's end came; `Ended` if it stopped before.
    fn receive(&mut self, mut input: impl BufRead) -> Result<()> {
        let host = self.args.alias.as_str();
        let at = format!("{host}:{}", self.args.remote.join(" "));
        let found = parse(&at, host, &mut input)?;
        let limit = self.args.max_mb.saturating_mul(1 << 20);
        let mut notes = Vec::new();
        for found in &found {
            if let Found::Dir { path, files, .. } = found {
                let total: u64 = files.iter().map(|(_, size)| size).sum();
                let name = shown(&label(host, path));
                if total > limit {
                    return Err(usage(format!(
                        "{name}: {} files, {}; above --max-mb {}; raise --max-mb to copy the \
                         tree, and --timeout for a large copy",
                        files.len(),
                        size(total),
                        self.args.max_mb
                    )));
                }
                notes.push(format!("{name}: directory, {} files, {}", files.len(), size(total)));
            }
        }
        let items = destinations(self.ctx, self.args, &found)?;
        for item in &items {
            match fs::metadata(&item.dest) {
                Ok(meta) if !meta.is_file() => bail!(
                    "{}: exists and is not a regular file; kit replaces files only",
                    item.dest.display()
                ),
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("reading {}", item.dest.display()));
                }
                _ => {}
            }
        }
        if !self.ctx.json {
            for note in &notes {
                println!("{note}");
            }
        }
        // A host path can have several items: the same file named for different places.
        let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
        for (at, item) in items.iter().enumerate() {
            index.entry(item.path.as_str()).or_default().push(at);
        }
        let mut done = vec![false; items.len()];
        loop {
            let header = text(&mut input, b'\n', "a frame header")?;
            let words: Vec<&str> = header.split(' ').collect();
            let [kind, length, bytes, mode] = words[..] else {
                bail!("{at}: the host sent {header:?}");
            };
            if kind == "z" {
                // A planned file the host sent no frame for is gone, as if it had said so.
                for (item, _) in items.iter().zip(&done).filter(|(_, done)| !**done) {
                    self.vanished(item);
                }
                return Ok(());
            }
            let begin = Instant::now();
            let number = |text: &str| -> Result<u64> {
                text.parse().map_err(|_| anyhow::anyhow!("{at}: the host sent {header:?}"))
            };
            let length = number(length)?;
            if length > 1 << 16 || !matches!(kind, "f" | "x" | "e") {
                bail!("{at}: the host sent {header:?}");
            }
            let mut path = vec![0; length as usize];
            exact(&mut input, &mut path, "a path")?;
            let path = String::from_utf8_lossy(&path).into_owned();
            let mut targets = Vec::new();
            for &i in index.get(path.as_str()).map_or(&[][..], Vec::as_slice) {
                if !done[i] {
                    done[i] = true;
                    targets.push(&items[i]);
                }
            }
            match kind {
                "f" => self.file(&mut input, &targets, &path, number(bytes)?, mode, begin)?,
                "x" => targets.iter().for_each(|item| self.vanished(item)),
                _ => {
                    for item in targets {
                        let at = label(host, &item.path);
                        let sudo = self.args.sudo;
                        let hint = if sudo { "" } else { "; use --sudo to read it as root" };
                        self.fail(item, anyhow::anyhow!("{at}: Permission denied{hint}"));
                    }
                }
            }
        }
    }

    /// Reads one file's content and trailer once, and lands it at each of `items`, the places
    /// kit wants it (none: the content is dropped).
    fn file(
        &mut self,
        input: &mut impl BufRead,
        items: &[&Item],
        path: &str,
        bytes: u64,
        mode: &str,
        begin: Instant,
    ) -> Result<()> {
        // Each temporary file is in the nearest directory that exists, so a file that is not
        // installed leaves no new directories; install makes them just before the rename.
        let mut temps = Vec::new();
        for item in items {
            let dir = item.dest.ancestors().skip(1).find(|dir| dir.is_dir());
            let (name, file) = temp_file_mode(dir.unwrap_or(Path::new(".")), 0o600)?;
            temps.push((Temp(name), file));
        }
        let mut sinks: Vec<&mut File> = temps.iter_mut().map(|(_, file)| file).collect();
        let hash = content(input, bytes, &mut sinks, path)?;
        let trailer = text(input, b'\n', "a trailer")?;
        for (item, (temp, file)) in items.iter().zip(temps) {
            drop(file);
            if trailer == "gone" {
                self.vanished(item);
            } else if trailer != hash {
                let at = label(&self.args.alias, &item.path);
                if item.skip {
                    eprintln!("warning: {}: skipped, it changed while copied", shown(&at));
                } else {
                    let error = anyhow::anyhow!(
                        "{at}: changed while copied; {} is as it was",
                        item.dest.display()
                    );
                    self.fail(item, error);
                }
            } else {
                match self.install(item, temp, &hash, bytes, mode, begin) {
                    Ok(got) => {
                        if !self.ctx.json {
                            println!("{}", got.line());
                        }
                        self.entries.push(Entry::Got(got));
                    }
                    Err(error) => self.fail(item, error),
                }
            }
        }
        Ok(())
    }

    /// The host no longer has `item`: a warning for a glob's or directory's file, a failure for
    /// one the agent named.
    fn vanished(&mut self, item: &Item) {
        let at = label(&self.args.alias, &item.path);
        if item.skip {
            eprintln!("warning: {}: skipped, it vanished", shown(&at));
        } else {
            self.fail(item, anyhow::anyhow!("{at}: No such file or directory"));
        }
    }

    fn fail(&mut self, item: &Item, error: anyhow::Error) {
        self.entries.push(Entry::Failed(Failed {
            host: self.args.alias.clone(),
            local: Some(item.dest.clone()),
            remote: plain(&item.path).to_string(),
            result: "failed",
            errors: vec![format!("{error:#}")],
        }));
        self.failures.push(error);
    }

    /// Renames the temporary file, whose hash is the host's, over `item.dest`, unless the file
    /// there has the same content.
    fn install(
        &self,
        item: &Item,
        temp: Temp,
        hash: &str,
        bytes: u64,
        mode: &str,
        begin: Instant,
    ) -> Result<Got> {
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
        let was = match &previous {
            Some(_) => {
                let mut file =
                    File::open(dest).with_context(|| format!("reading {}", dest.display()))?;
                Some(sha256(&mut file).with_context(|| format!("reading {}", dest.display()))?)
            }
            None => None,
        };
        let was_bytes = was.as_ref().map(|(_, bytes)| *bytes);
        let got = |result, bytes| Got {
            host: self.args.alias.clone(),
            remote: plain(&item.path).to_string(),
            local: dest.clone(),
            result,
            bytes,
            was_bytes,
            sha256: hash.to_string(),
            seconds: begin.elapsed().as_secs_f64(),
        };
        if was.as_ref().is_some_and(|(was, _)| was == hash) {
            return Ok(got("unchanged", bytes));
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
        if let Some(dir) = dest.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::rename(&temp.0, dest).with_context(|| format!("replacing {}", dest.display()))?;
        temp.keep();
        Ok(got(if previous.is_some() { "written" } else { "new" }, bytes))
    }
}

/// Reads up to `until` (not returned) from the stream; `Ended` when it stops first.
fn field(input: &mut impl BufRead, until: u8, what: &str) -> Result<Vec<u8>> {
    let mut buffer = Vec::new();
    // A name is far shorter; a stream without the byte is not a stream of ours.
    input.by_ref().take(1 << 20).read_until(until, &mut buffer).context("reading from ssh")?;
    if buffer.pop() != Some(until) {
        if buffer.len() >= 1 << 20 {
            bail!("the host sent {what} without an end");
        }
        return Err(Ended(what.to_string()).into());
    }
    Ok(buffer)
}

/// `field` as UTF-8 text.
fn text(input: &mut impl BufRead, until: u8, what: &str) -> Result<String> {
    let field = field(input, until, what)?;
    String::from_utf8(field).map_err(|error| {
        anyhow::anyhow!(
            "a name that is not UTF-8: {:?}",
            error.as_bytes().escape_ascii().to_string()
        )
    })
}

/// Fills `buffer` from the stream; `Ended` when it stops first.
fn exact(input: &mut impl Read, buffer: &mut [u8], what: &str) -> Result<()> {
    input.read_exact(buffer).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            Ended(what.to_string()).into()
        } else {
            anyhow::Error::from(error).context("reading from ssh")
        }
    })
}

/// Copies `bytes` bytes of the stream into each of `sinks` (or drops them) and returns their SHA-256.
fn content(
    input: &mut impl Read,
    bytes: u64,
    sinks: &mut [&mut File],
    path: &str,
) -> Result<String> {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    let mut left = bytes;
    while left > 0 {
        let want = left.min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..want]).context("reading from ssh")?;
        if read == 0 {
            return Err(Ended(format!("the content of {}", shown(path))).into());
        }
        context.update(&buffer[..read]);
        for file in sinks.iter_mut() {
            file.write_all(&buffer[..read]).context("writing the temporary file")?;
        }
        left -= read as u64;
    }
    Ok(context.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The listing at the start of the stream (see `SCRIPT`), up to its `E`. Warnings print at once.
fn parse(at: &str, host: &str, input: &mut impl BufRead) -> Result<Vec<Found>> {
    let number = |text: String| -> Result<u64> {
        text.parse().map_err(|_| anyhow::anyhow!("{at}: the host listed the size {text:?}"))
    };
    let mut found = Vec::new();
    loop {
        match text(input, 0, "the listing")?.as_str() {
            "E" => break,
            kind @ ("F" | "G") => {
                found.push(Found::File { path: text(input, 0, "the listing")?, glob: kind == "G" });
            }
            "D" => {
                let path = text(input, 0, "the listing")?;
                let physical = text(input, 0, "the listing")?;
                found.push(Found::Dir { path, physical, files: Vec::new() });
            }
            "f" => {
                let size = number(text(input, 0, "the listing")?)?;
                let rel = text(input, 0, "the listing")?;
                match found.last_mut() {
                    Some(Found::Dir { files, .. }) => files.push((rel, size)),
                    _ => bail!("{at}: the host listed a file outside a directory"),
                }
            }
            "W" => eprintln!(
                "warning: {host}: skipped, it vanished: {}",
                shown(&text(input, 0, "the listing")?)
            ),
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

    /// `README` and `readme` of one host directory would be one file on a Mac's case-insensitive
    /// file system, the second overwriting the first: the run is refused there before any copy;
    /// elsewhere they are two files.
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
        let same = destinations(&ctx, &args, &[dir(&["README", "readme"])]);
        if cfg!(target_os = "macos") {
            assert!(same.err().unwrap().to_string().contains("differ only in case"));
        } else {
            assert_eq!(same.unwrap().len(), 2);
        }
        assert_eq!(destinations(&ctx, &args, &[dir(&["README", "notes"])]).unwrap().len(), 2);
    }

    /// A transfer cut short replaces nothing: the file that was there stays as it was and no
    /// temporary file stays beside it. A stub ssh runs the remote command locally and, while a
    /// `cut` file exists, passes on only the stream's first bytes, up to the middle of the
    /// file's content, and exits 0, as a connection closed early would; the same call without
    /// the cut replaces the file and keeps its mode, and a third finds it unchanged.
    #[test]
    fn cut_short_keeps_the_local_file() {
        let mut check = Process::new("sh");
        check.args(["-c", "stat -c %a / && sha256sum </dev/null && head -c 0 </dev/null"]);
        if !check.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success() {
            eprintln!("skipped: needs stat -c, sha256sum and head -c");
            return;
        }
        let dir = std::env::temp_dir().join(format!("kit-get-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("local")).unwrap();
        let ssh = dir.join("ssh");
        let stub = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nif [ -e '{0}/cut' ]; then sh -c \"$last\" | head -c \"$(cat '{0}/cut')\"; else exec sh -c \"$last\"; fi\n",
            dir.display()
        );
        fs::write(&ssh, stub).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let (remote, dest) = (dir.join("remote"), dir.join("local/copy"));
        let remote_path = remote.to_str().unwrap().to_string();
        fs::write(&remote, "listen 81;\n").unwrap();
        fs::set_permissions(&remote, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&dest, "listen 80;\n").unwrap();
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o640)).unwrap();
        let ctx = Ctx { json: false, project: None, start: PathBuf::from(".") };
        let args = GetArgs {
            alias: "stub".into(),
            remote: vec![remote_path.clone()],
            out: Some(dest.clone()),
            sudo: false,
            max_mb: 100,
            timeout: 20,
        };

        let listing = format!("F\0{remote_path}\0E\0").len();
        let header = format!("f {} 11 644\n", remote_path.len()).len();
        let cut = listing + header + remote_path.len() + 5;
        fs::write(dir.join("cut"), cut.to_string()).unwrap();
        let mut entries = Vec::new();
        let error = transfer(&ctx, &args, &ssh, &mut entries).unwrap_err().to_string();
        assert!(error.contains("cut short"), "{error}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "listen 80;\n");
        let names: Vec<_> = fs::read_dir(dir.join("local")).unwrap().collect();
        assert_eq!(names.len(), 1, "{names:?}");

        fs::remove_file(dir.join("cut")).unwrap();
        let mut entries = Vec::new();
        transfer(&ctx, &args, &ssh, &mut entries).unwrap();
        let [Entry::Got(got)] = &entries[..] else { panic!("one file") };
        assert_eq!((got.result, got.bytes, got.was_bytes), ("written", 11, Some(11)));
        assert_eq!(fs::read_to_string(&dest).unwrap(), "listen 81;\n");
        assert_eq!(fs::metadata(&dest).unwrap().permissions().mode() & 0o777, 0o640);
        let mut entries = Vec::new();
        transfer(&ctx, &args, &ssh, &mut entries).unwrap();
        let [Entry::Got(got)] = &entries[..] else { panic!("one file") };
        assert_eq!(got.result, "unchanged");
        fs::remove_dir_all(&dir).unwrap();
    }
}
