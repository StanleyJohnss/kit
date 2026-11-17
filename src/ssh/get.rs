//! `kit ssh get`: copies files from a host and writes nothing there, in one ssh call (a second
//! fetches a file whose local copy changed while the host compared it). A POSIX sh
//! script on the host expands the REMOTE words (a glob, a directory) and lists the files they
//! name with their sizes; kit answers on stdin with the files it wants and the hashes of its
//! copies, and the host sends each file it does not have as a frame (a header line, the path,
//! exactly the declared number of content bytes, the host's SHA-256). kit writes each file to a
//! temporary file near its target inside the output directory, checks the hash and renames it
//! into place.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::put::{Failed, Unreached, failure, hex, sha256};
use super::{LOCALE, Refusal, SUDO, host_name, spawn_ssh, ssh_args};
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

/// The sh script the host runs, with the ssh user's home as `$1` and the REMOTE words as the
/// rest, after `LOCALE`. It writes nothing on the host. It expands the words (a word that
/// names an existing path is that path, `F`; any other is a glob, expanded without field
/// splitting, so a name with spaces comes through whole, `G`) and prints a listing of
/// NUL-terminated fields: `F PATH` or `G PATH` for a file, `D PATH PHYSICAL` for a directory
/// followed by `f SIZE RELATIVE` for each regular file below it (links are left out), `W LINE`
/// for a match or file that vanished meanwhile, then `E`. A path found nowhere, a directory the
/// user cannot search (or, below a glob, read), a socket or a failure of find stops it with a
/// message on stderr and exit 1.
///
/// kit then writes on stdin the files it wants, each once, as NUL-terminated `HASH PATH`: HASH
/// is the SHA-256 of kit's copy, or `-` when kit has none. `SEND`, run by `xargs`, prints one
/// frame per file: the line `f PATHLEN SIZE MODE`, the PATHLEN bytes of the path, exactly SIZE
/// bytes of content (padded with zeros or cut when the file changed size meanwhile, so the
/// framing never slips), and a line with the file's SHA-256, or, when it cannot be read, `gone`
/// once it is gone and `unread` while it is there (an I/O error, a security module).
/// The hash is taken before sending when kit gave one, and a match sends `u PATHLEN 0 0` and
/// the path instead of the content; without one it is taken after. `x`, `n` and `e` with
/// `PATHLEN 0 0` and the path say the file is gone, is no regular file now, or cannot be read
/// by the ssh user; `r` that it is there and its size cannot be read.
/// `z 0 0 0` ends the stream. kit hashes what it received, so a file that changed while sent
/// fails there. `LC_ALL=C` makes `${#}` count bytes.
///
/// A host without `sha256sum` or `shasum`, or without `xargs` or its `-0`, stops the script
/// first: `lacks` prints `LACKS_LINE` and the tool and exits `LACKS`, which `script` puts in
/// for `@LACKS_LINE@` and `@LACKS@`. `stat` is GNU and BusyBox's `-c` or macOS's `-f`; on a host
/// with neither the size comes from `wc -c`, in the listing too, and the mode is 644; a file
/// `wc` cannot read is listed with size 0, so its `r` frame fails it alone.
const SCRIPT: &str = r#"h=$1; shift
lacks() { printf '@LACKS_LINE@%s\n' "$1" >&2; exit @LACKS@; }
if command -v sha256sum >/dev/null 2>&1; then SHA=sha256sum
elif command -v shasum >/dev/null 2>&1; then SHA='shasum -a 256'
else lacks 'the host has neither sha256sum nor shasum'; fi
command -v xargs >/dev/null 2>&1 || lacks 'the host has no xargs'
xargs -0 sh -c : </dev/null >/dev/null 2>&1 || lacks "the host's xargs takes no -0"
export SHA
SEND='rec() { printf "%s %s 0 0\n" "$1" "${#2}"; printf %s "$2"; }
for a; do
  kh=${a%% *}; kf=${a#* }
  [ -e "$kf" ] || { rec x "$kf"; continue; }
  [ -f "$kf" ] || { rec n "$kf"; continue; }
  [ -r "$kf" ] || { rec e "$kf"; continue; }
  st=$(stat -L -c "%s %a" -- "$kf" 2>/dev/null || stat -L -f "%z %Lp" -- "$kf" 2>/dev/null ||
    { ks=$(wc -c 2>/dev/null <"$kf") && echo "$((ks)) 644"; }) ||
    { if [ -e "$kf" ]; then rec r "$kf"; else rec x "$kf"; fi; continue; }
  ks=${st% *}; ko=
  if [ "$kh" != - ]; then
    ko=$($SHA < "$kf" 2>/dev/null) && ko=${ko%% *} || { [ -e "$kf" ] && ko=unread || ko=gone; }
    [ "$ko" != "$kh" ] || { rec u "$kf"; continue; }
  fi
  printf "f %s %s %s\n" "${#kf}" "$ks" "${st#* }"
  printf %s "$kf"
  { head -c "$ks" "$kf" 2>/dev/null; head -c "$ks" /dev/zero; } | head -c "$ks"
  [ -n "$ko" ] || { ko=$($SHA < "$kf" 2>/dev/null) && ko=${ko%% *} || { [ -e "$kf" ] && ko=unread || ko=gone; }; }
  printf "%s\n" "$ko"
done'
list() {
  { err=$(
    if find . -maxdepth 0 -printf '' 2>/dev/null; then
      find -H "$1" -type f -printf 'f\0%s\0%P\0'
    else
      find -H "$1" -type f -exec sh -c 'd=${1%/}; shift; for p; do if s=$(stat -c %s -- "$p" 2>/dev/null || stat -f %z -- "$p" 2>/dev/null || { s=$(wc -c 2>/dev/null <"$p") && echo "$((s))"; }); then printf "f\0%s\0%s\0" "$s" "${p#"$d"/}"; elif [ -e "$p" ]; then printf "f\0%s\0%s\0" 0 "${p#"$d"/}"; else echo "find: $p: No such file or directory" >&2; fi; done' sh "$1" {} +
    fi 2>&1 >&3 3>&-
  ); st=$?; } 3>&1
  printf '%s\n' "$err" | grep 'No such file or directory$' | while IFS= read -r l; do printf 'W\0%s\0' "$l"; done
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
      r=${1#"${d%/}"/}
      case ${r%%/*} in
        *[][*?]*) [ -r "$d" ] || { printf '%s: Permission denied\n' "$1" >&2; exit 1; } ;;
      esac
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
    printf '%s\0%s\0' "$2" "$1"
  else
    printf '%s is neither a regular file nor a directory\n' "$1" >&2; exit 1
  fi
}
ifs=$IFS
for p; do
  case $p in "~") p=$h ;; "~/"*) p=$h/${p#"~/"} ;; /*) ;; *) p=./$p ;; esac
  while :; do case $p in ?*/) p=${p%/} ;; *) break ;; esac; done
  if [ -e "$p" ]; then emit "$p" F; continue; fi
  IFS=
  for m in $p; do
    IFS=$ifs
    if [ -e "$m" ]; then
      emit "$m" G
    elif [ "$m" = "$p" ]; then
      missing "$m"
    else
      printf 'W\0%s: No such file or directory\0' "$m"
    fi
    IFS=
  done
  IFS=$ifs
done
printf 'E\0'
LC_ALL=C xargs -0 sh -c "$SEND" sh || exit 1
printf 'z 0 0 0\n'
"#;

/// The exit code and the stderr prefix of `lacks` in `SCRIPT`: the host lacks a tool it needs.
const LACKS: i32 = 97;
const LACKS_LINE: &str = "kit ssh get lacks: ";

/// `SCRIPT` with `LACKS_LINE` and `LACKS` in place, so the script and kit agree on them.
fn script() -> String {
    SCRIPT.replace("@LACKS_LINE@", LACKS_LINE).replace("@LACKS@", &LACKS.to_string())
}

/// One file to copy.
#[derive(Clone)]
struct Item {
    /// The path on the host as the script names it: absolute, or `./` and a relative path.
    path: String,
    dest: PathBuf,
    /// A file that is gone or changes while it is copied is skipped with a warning: a glob or a
    /// directory found it, the agent did not name it.
    skip: bool,
    /// The local file `dest` replaces, hashed before the transfer.
    was: Option<Was>,
}

/// A local file as kit hashed it.
#[derive(Clone)]
struct Was {
    hash: String,
    bytes: u64,
    modified: Option<std::time::SystemTime>,
}

impl Was {
    /// Whether the file `meta` describes still has the size and mtime it had when hashed.
    fn same(&self, meta: &fs::Metadata) -> bool {
        meta.is_file() && meta.len() == self.bytes && meta.modified().ok() == self.modified
    }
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
/// means a directory. Also returns the directory the files go into: `--out`, its parent for a
/// file, or `ssh/ALIAS/`.
fn destinations(ctx: &Ctx, args: &GetArgs, found: &[Found]) -> Result<(Vec<Item>, PathBuf)> {
    // Absolute, so `local` in `--json` is; the printed line shows it relative to the cwd.
    let into =
        args.out.as_ref().is_some_and(|out| out.as_os_str().as_encoded_bytes().ends_with(b"/"));
    let out = args.out.as_deref().map(std::path::absolute).transpose().context("--out")?;
    let single = match (found, args.remote.as_slice(), &out) {
        ([Found::File { path, glob }], [word], Some(out))
            if !into && !word.contains(['*', '?', '[']) && !out.is_dir() =>
        {
            Some(Item { path: path.clone(), dest: out.clone(), skip: *glob, was: None })
        }
        _ => None,
    };
    if let Some(item) = single {
        // Absolute, so a file has a parent.
        let root = item.dest.parent().unwrap_or(Path::new("/")).to_path_buf();
        return Ok((vec![item], root));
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
                let dest = root.join(name);
                items.push(Item { path: path.clone(), dest, skip: *glob, was: None });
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
                        was: None,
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
    Ok((unique, root))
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
    if args.remote.iter().any(String::is_empty) {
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

/// What the calls of one run collected.
#[derive(Default)]
struct Tally {
    /// The directory the files go into; temporary files stay inside it.
    root: PathBuf,
    entries: Vec<Entry>,
    /// Files that failed; the run goes on with the others and fails at the end.
    failures: Vec<anyhow::Error>,
    /// Every file the first call planned.
    planned: Vec<Item>,
    /// The destinations done with: landed, failed, or skipped with a warning.
    settled: HashSet<PathBuf>,
    /// The files the host called unchanged after their local copy changed: a second call
    /// fetches them.
    refetch: Vec<Item>,
}

/// The ssh call, and a second one for the files whose local copy changed between kit's hash
/// and the host's `u`, which must come whole after all; then `settle`, the one way out.
fn transfer(ctx: &Ctx, args: &GetArgs, ssh: &Path, entries: &mut Vec<Entry>) -> Result<()> {
    let mut tally = Tally::default();
    let result = calls(ctx, args, ssh, &mut tally);
    settle(args, tally, result, entries)
}

/// The calls, after the sweep of an ssh a killed kit left.
fn calls(ctx: &Ctx, args: &GetArgs, ssh: &Path, tally: &mut Tally) -> Result<()> {
    super::sweep()?;
    let deadline = Instant::now() + Duration::from_secs(args.timeout);
    round(ctx, args, ssh, tally, None, deadline)?;
    if tally.refetch.is_empty() {
        return Ok(());
    }
    if Instant::now() >= deadline {
        let files: HashSet<&str> = tally.refetch.iter().map(|item| item.path.as_str()).collect();
        let files = match files.len() {
            1 => "1 file".to_string(),
            n => format!("{n} files"),
        };
        bail!(
            "{}:{}: --timeout {}s passed before the second call for {files} changed here \
             meanwhile; raise --timeout for a large copy",
            args.alias,
            args.remote.join(" "),
            args.timeout,
        );
    }
    let again = tally.refetch.clone();
    round(ctx, args, ssh, tally, Some(again), deadline)
}

/// The end of every run: the files that landed or failed go into `entries`, a planned file
/// that was not written becomes a failure with the reason it has or the calls' error, every
/// failure of a file prints on stderr, and the calls' error, else the first failure, is the
/// run's.
fn settle(
    args: &GetArgs,
    tally: Tally,
    result: Result<()>,
    entries: &mut Vec<Entry>,
) -> Result<()> {
    let Tally { entries: done, mut failures, planned, settled, refetch, .. } = tally;
    entries.extend(done);
    for item in planned.iter().filter(|item| !settled.contains(&item.dest)) {
        let at = label(&args.alias, &item.path);
        let reason = if refetch.iter().any(|again| again.dest == item.dest) {
            format!(
                "{at}: {} changed here meanwhile and was not fetched again",
                item.dest.display()
            )
        } else if let Err(error) = &result {
            format!("{error:#}")
        } else {
            format!("{at}: not copied")
        };
        entries.push(Entry::Failed(Failed {
            host: args.alias.clone(),
            local: Some(item.dest.clone()),
            remote: plain(&item.path).to_string(),
            result: "failed",
            errors: vec![reason.clone()],
        }));
        if result.is_ok() {
            failures.push(anyhow::anyhow!(reason));
        }
    }
    let error = result.err();
    let mut failures = failures.into_iter();
    let first = if error.is_none() { failures.next() } else { None };
    for failure in failures {
        eprintln!("kit: {failure:#}");
    }
    error.or(first).map_or(Ok(()), Err)
}

/// One ssh call with a pidfile, as the other reads have: for the REMOTE words, or with none
/// for the files `again` names. A receiver thread takes the stream and lands the files; this
/// thread waits for it until `deadline` and for signals, and stops ssh's whole group on a
/// timeout, a signal or an error of the receiver. What it lands, fails and plans goes into
/// `tally`, also when it fails. A connection that failed before the script started is tried
/// once more after a short pause, when `deadline` leaves room.
fn round(
    ctx: &Ctx,
    args: &GetArgs,
    ssh: &Path,
    tally: &mut Tally,
    again: Option<Vec<Item>>,
    deadline: Instant,
) -> Result<()> {
    let at = format!("{}:{}", args.alias, args.remote.join(" "));
    let (result, refusal) = super::retry_refused(true, deadline, |_| {
        match round_once(ctx, args, ssh, tally, again.clone(), deadline) {
            Err(error) if error.is::<Early>() => Ok((Err(error), true)),
            result => Ok((result, false)),
        }
    })?;
    match result.map_err(|error| error.downcast::<Early>()) {
        Err(Ok(Early(lines))) => {
            let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
            Err(failure(&args.alias, args.sudo, &at, 255, &lines, refusal, |_| ""))
        }
        Err(Err(error)) => Err(error),
        Ok(()) => Ok(()),
    }
}

/// What `round_once` returns for a connection that failed before the script started: ssh's
/// lines.
#[derive(Debug)]
struct Early(Vec<String>);

impl std::fmt::Display for Early {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "ssh failed before the script started")
    }
}

impl std::error::Error for Early {}

/// One try of `round`.
fn round_once(
    ctx: &Ctx,
    args: &GetArgs,
    ssh: &Path,
    tally: &mut Tally,
    again: Option<Vec<Item>>,
    deadline: Instant,
) -> Result<()> {
    let at = format!("{}:{}", args.alias, args.remote.join(" "));
    let sudo = if args.sudo { SUDO } else { "" };
    let patterns: Vec<String> = match &again {
        Some(_) => Vec::new(),
        None => args.remote.iter().map(|word| quote(word)).collect(),
    };
    // The login shell expands "$HOME" and splits the words; the script gets them whole.
    let command = format!(
        "{sudo}sh -c {} kit \"$HOME\" {}",
        quote(&format!("{LOCALE}{}", script())),
        patterns.join(" ")
    );
    let (path, errors) = temp_file(&std::env::temp_dir())?;
    let reader = File::open(&path);
    fs::remove_file(&path)?;
    let mut reader = reader.with_context(|| format!("reading {}", path.display()))?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let begin = Instant::now();
    let mut ssh = Process::new(ssh);
    ssh.args(ssh_args(&[], &args.alias, &command))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors);
    let (mut child, key) = spawn_ssh(&mut ssh, true, &path, || {})?;
    let pid = child.id() as libc::pid_t;
    let counts = |tally: &Tally| {
        let Tally { entries, failures, planned, settled, refetch, .. } = tally;
        [entries.len(), failures.len(), planned.len(), settled.len(), refetch.len()]
    };
    let before = counts(tally);
    let stdout = child.stdout.take().context("ssh without stdout")?;
    let stdin = child.stdin.take().context("ssh without stdin")?;
    let (waited, rx, result, finished, forgotten) = std::thread::scope(|scope| {
        let mut rx =
            Receiver { ctx, args, tally: std::mem::take(tally), unmade: Vec::new(), again };
        let (sender, receiver) = mpsc::channel();
        let mut handle = Some(scope.spawn(move || {
            let result = rx.receive(BufReader::with_capacity(1 << 18, stdout), stdin);
            let _ = sender.send(());
            (rx, result)
        }));
        // The receiver's end wakes this wait at once; a signal ends it within `POLL`.
        let waited = loop {
            if process::interrupted() != 0 {
                break Waited::Interrupted;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Waited::TimedOut;
            }
            match receiver.recv_timeout(left.min(crate::wait::POLL)) {
                Err(RecvTimeoutError::Timeout) => {}
                _ => break Waited::Finished,
            }
        };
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
    *tally = rx.tally;
    let (end, status, _) = finished?;
    forgotten?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let mut stderr = Vec::new();
    (&mut reader).take(1 << 20).read_to_end(&mut stderr)?;
    let stderr = String::from_utf8_lossy(&stderr);
    let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    // The receiver's own error (a refusal, a usage error, a local write error) made kit stop ssh:
    // that is the error to report, not the timeout of the stop nor ssh's exit.
    let receiver_error = matches!(&result, Err(error) if error.downcast_ref::<Ended>().is_none());
    // ssh exited 255 on its own (kit stops it with a signal): the connection broke, and what
    // the receiver made of the stream's end matters less than ssh's own lines.
    if status.code() == Some(255) && !receiver_error {
        // Nothing came from the host: the call left the tally as it was.
        let early = super::refused(255, stderr.as_bytes()) && counts(tally) == before;
        if early {
            return Err(Early(lines.iter().map(|line| line.to_string()).collect()).into());
        }
        return Err(failure(&args.alias, args.sudo, &at, 255, &lines, Refusal::No, |_| ""));
    }
    if waited == Waited::TimedOut || (matches!(end, End::TimedOut) && !receiver_error) {
        bail!(
            "{at}: ssh stopped at --timeout {}s after {} files; raise --timeout for a large copy",
            args.timeout,
            tally.entries.iter().filter(|entry| matches!(entry, Entry::Got(_))).count()
        );
    }
    if receiver_error {
        return result;
    }
    // The script's own line and exit code say the host lacks a tool; any other exit fails.
    let lacks = lines.iter().find_map(|line| line.strip_prefix(LACKS_LINE));
    if let (Some(LACKS), Some(error)) = (status.code(), lacks) {
        return Err(missing(format!("{at}: {error}")));
    }
    match status.code() {
        Some(0) => {}
        Some(code) => {
            return Err(failure(&args.alias, args.sudo, &at, code, &lines, Refusal::No, |error| {
                if !args.sudo && error.ends_with("Permission denied") {
                    "; use --sudo to read it as root"
                } else {
                    ""
                }
            }));
        }
        None => bail!("{at}: ssh {}", signalled(status)),
    }
    result.map_err(|ended| anyhow::anyhow!("{at}: {ended:#}"))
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
    /// The run's tally, taken for this call and given back after it.
    tally: Tally,
    /// Directories kit could not make, with the reason, so it does not try again for each file.
    unmade: Vec<(PathBuf, String)>,
    /// The files a second call fetches, planned by the first; None in the first.
    again: Option<Vec<Item>>,
}

impl Receiver<'_> {
    /// Reads the listing, plans the files (or takes `again`), writes the files it wants on
    /// `stdin`, then lands each frame. Ok once the stream's end came; `Ended` if it stopped
    /// before.
    fn receive(&mut self, mut input: impl BufRead, stdin: ChildStdin) -> Result<()> {
        let host = self.args.alias.as_str();
        let at = format!("{host}:{}", self.args.remote.join(" "));
        let found = parse(&at, host, &mut input)?;
        let items = match self.again.take() {
            Some(items) => items,
            None => self.plan(&found)?,
        };
        self.frames(input, stdin, items)
    }

    /// Refuses what is too large, plans the destinations and hashes the local copies.
    fn plan(&mut self, found: &[Found]) -> Result<Vec<Item>> {
        let host = self.args.alias.as_str();
        let limit = self.args.max_mb.saturating_mul(1 << 20);
        let mut notes = Vec::new();
        for found in found {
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
        let (mut items, root) = destinations(self.ctx, self.args, found)?;
        self.tally.root = root;
        for item in &mut items {
            let dest = &item.dest;
            // A copy kit cannot read gets no hash: the host sends the file, and `install` fails
            // that file alone when it cannot read the copy either.
            match fs::metadata(dest) {
                Ok(meta) if !meta.is_file() => bail!(
                    "{}: exists and is not a regular file; kit replaces files only",
                    dest.display()
                ),
                Ok(meta) => {
                    let hashed = File::open(dest).and_then(|mut file| sha256(&mut file));
                    item.was = hashed.ok().map(|(hash, bytes)| Was {
                        hash,
                        bytes,
                        modified: meta.modified().ok(),
                    });
                }
                Err(_) => {}
            }
        }
        if !self.ctx.json {
            for note in &notes {
                println!("{note}");
            }
        }
        self.tally.planned = items.clone();
        Ok(items)
    }

    /// Writes the files `items` wants on `stdin` and lands each frame.
    fn frames(
        &mut self,
        mut input: impl BufRead,
        stdin: ChildStdin,
        items: Vec<Item>,
    ) -> Result<()> {
        let host = self.args.alias.as_str();
        let at = format!("{host}:{}", self.args.remote.join(" "));
        // A host path can have several items: the same file named for different places. The
        // host gets each path once, with kit's hash when every place has that same content.
        let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut wanted = Vec::new();
        for (at, item) in items.iter().enumerate() {
            let places = index.entry(item.path.as_str()).or_insert_with(|| {
                wanted.push(item.path.as_str());
                Vec::new()
            });
            places.push(at);
        }
        let mut request = Vec::new();
        for path in wanted {
            let mut hashes =
                index[path].iter().map(|&i| items[i].was.as_ref().map(|was| &was.hash));
            let first = hashes.next().flatten();
            let hash = match first {
                Some(first) if hashes.all(|hash| hash == Some(first)) => first.as_str(),
                _ => "-",
            };
            request.extend_from_slice(format!("{hash} {path}\0").as_bytes());
        }
        // On a thread of its own: the host sends frames while it reads, and a long list would
        // fill both pipes. An ssh that ended takes the rest with it.
        let mut stdin = stdin;
        std::thread::spawn(move || {
            let _ = stdin.write_all(&request);
        });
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
                    self.missed(item, "it vanished", "No such file or directory");
                }
                return Ok(());
            }
            let begin = Instant::now();
            let number = |text: &str| -> Result<u64> {
                text.parse().map_err(|_| anyhow::anyhow!("{at}: the host sent {header:?}"))
            };
            let length = number(length)?;
            if length > 1 << 16 || !matches!(kind, "f" | "u" | "x" | "n" | "e" | "r") {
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
                "u" => {
                    for item in targets {
                        let Some(was) = &item.was else {
                            bail!("{at}: the host called {} unchanged", shown(&path));
                        };
                        // The copy changed since kit hashed it: the next call fetches the file.
                        if !fs::metadata(&item.dest).is_ok_and(|meta| was.same(&meta)) {
                            self.tally.refetch.push(Item { was: None, ..item.clone() });
                            continue;
                        }
                        let (hash, bytes) = (&was.hash, was.bytes);
                        let got = self.got(item, "unchanged", hash, bytes, Some(bytes), begin);
                        self.landed(got);
                    }
                }
                "x" => targets
                    .iter()
                    .for_each(|item| self.missed(item, "it vanished", "No such file or directory")),
                "n" => targets.iter().for_each(|item| {
                    self.missed(item, "it is no regular file now", "not a regular file now")
                }),
                "r" => targets.into_iter().for_each(|item| self.unread(item)),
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

    /// Reads one file's content and trailer once into one temporary file, and lands it at each
    /// of `items`, the places kit wants it (none: the content is dropped).
    fn file(
        &mut self,
        input: &mut impl BufRead,
        items: &[&Item],
        path: &str,
        bytes: u64,
        mode: &str,
        begin: Instant,
    ) -> Result<()> {
        // The temporary file goes beside the first place that can have one; a place that cannot
        // fails alone, once the trailer says the file was still there.
        let mut temp = None;
        let mut places = Vec::new();
        let mut unplaced = Vec::new();
        for &item in items {
            if temp.is_none() {
                match self.temp_beside(item) {
                    Ok(made) => temp = Some(made),
                    Err(error) => {
                        unplaced.push((item, error));
                        continue;
                    }
                }
            }
            places.push(item);
        }
        let received = content(input, bytes, temp.as_mut().map(|(_, file)| file), path)
            .and_then(|hash| Ok((hash, text(input, b'\n', "a trailer")?)));
        let (hash, trailer) = match received {
            Ok(received) => received,
            Err(error) => {
                for (item, error) in unplaced {
                    self.fail(item, error);
                }
                return Err(error);
            }
        };
        for (item, error) in unplaced {
            if trailer == "unread" {
                self.unread(item);
            } else if trailer == "gone" && item.skip {
                self.missed(item, "it vanished", "No such file or directory");
            } else {
                self.fail(item, error);
            }
        }
        let Some((temp, file)) = temp else { return Ok(()) };
        drop(file);
        let mut landing = Vec::new();
        for item in places {
            if trailer == "unread" {
                self.unread(item);
            } else if trailer == "gone" {
                self.missed(item, "it vanished", "No such file or directory");
            } else if trailer != hash {
                let at = label(&self.args.alias, &item.path);
                if item.skip {
                    eprintln!("warning: {}: skipped, it changed while copied", shown(&at));
                    self.tally.settled.insert(item.dest.clone());
                } else {
                    let error = anyhow::anyhow!(
                        "{at}: changed while copied; {} is as it was",
                        item.dest.display()
                    );
                    self.fail(item, error);
                }
            } else {
                landing.push(item);
            }
        }
        // The last place takes the temporary file, the others a copy of it.
        if let Some((&last, others)) = landing.split_last() {
            for &item in others {
                let landed = self
                    .copy_beside(item, &temp.0)
                    .and_then(|mine| self.install(item, mine, &hash, bytes, mode, begin));
                self.report(item, landed);
            }
            let landed = self.install(last, temp, &hash, bytes, mode, begin);
            self.report(last, landed);
        }
        Ok(())
    }

    fn report(&mut self, item: &Item, landed: Result<Got>) {
        match landed {
            Ok(got) => self.landed(got),
            Err(error) => self.fail(item, error),
        }
    }

    /// A new temporary file in the nearest directory of `item.dest` that exists inside the
    /// root, which is made when none is, so a file that is not installed leaves no new
    /// directories below it and no temporary file lands outside it.
    fn temp_beside(&mut self, item: &Item) -> Result<(Temp, File)> {
        let dir = item
            .dest
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(&self.tally.root))
            .find(|dir| dir.is_dir())
            .map(Path::to_path_buf);
        let dir = match dir {
            Some(dir) => dir,
            None => {
                let root = self.tally.root.clone();
                self.make_dir(&root)?;
                root
            }
        };
        let (name, file) = temp_file_mode(&dir, 0o600)?;
        Ok((Temp(name), file))
    }

    /// A copy of the temporary file `source` beside `item.dest`.
    fn copy_beside(&mut self, item: &Item, source: &Path) -> Result<Temp> {
        let (temp, file) = self.temp_beside(item)?;
        drop(file);
        fs::copy(source, &temp.0).with_context(|| format!("writing {}", temp.0.display()))?;
        Ok(temp)
    }

    /// `create_dir_all`, failing at once with the first error for a directory below one kit
    /// could not make.
    fn make_dir(&mut self, dir: &Path) -> Result<()> {
        if let Some((unmade, error)) =
            self.unmade.iter().find(|(unmade, _)| dir.starts_with(unmade))
        {
            bail!("creating {}: {error}", unmade.display());
        }
        fs::create_dir_all(dir).map_err(|error| {
            self.unmade.push((dir.to_path_buf(), error.to_string()));
            anyhow::Error::from(error).context(format!("creating {}", dir.display()))
        })
    }

    /// A file that is not the host's regular file any more: a warning for a glob's or
    /// directory's file, the error for one the agent named.
    fn missed(&mut self, item: &Item, warning: &str, error: &str) {
        let at = label(&self.args.alias, &item.path);
        if item.skip {
            eprintln!("warning: {}: skipped, {warning}", shown(&at));
            self.tally.settled.insert(item.dest.clone());
        } else {
            self.fail(item, anyhow::anyhow!("{at}: {error}"));
        }
    }

    /// A file the host has and could not read, as an I/O error or a security module refuses it:
    /// a failure, also below a directory.
    fn unread(&mut self, item: &Item) {
        let at = label(&self.args.alias, &item.path);
        self.fail(item, anyhow::anyhow!("{at}: the host has it and could not read it"));
    }

    fn fail(&mut self, item: &Item, error: anyhow::Error) {
        self.tally.entries.push(Entry::Failed(Failed {
            host: self.args.alias.clone(),
            local: Some(item.dest.clone()),
            remote: plain(&item.path).to_string(),
            result: "failed",
            errors: vec![format!("{error:#}")],
        }));
        self.tally.settled.insert(item.dest.clone());
        self.tally.failures.push(error);
    }

    fn landed(&mut self, got: Got) {
        if !self.ctx.json {
            println!("{}", got.line());
        }
        self.tally.settled.insert(got.local.clone());
        self.tally.entries.push(Entry::Got(got));
    }

    fn got(
        &self,
        item: &Item,
        result: &'static str,
        hash: &str,
        bytes: u64,
        was_bytes: Option<u64>,
        begin: Instant,
    ) -> Got {
        Got {
            host: self.args.alias.clone(),
            remote: plain(&item.path).to_string(),
            local: item.dest.clone(),
            result,
            bytes,
            was_bytes,
            sha256: hash.to_string(),
            seconds: begin.elapsed().as_secs_f64(),
        }
    }

    /// Renames the temporary file, whose hash is the host's, over `item.dest`, unless the file
    /// there has the same content.
    fn install(
        &mut self,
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
        // Hashed before the transfer, unless the file appeared or changed since.
        let was = match (&previous, &item.was) {
            (Some(meta), Some(was)) if was.same(meta) => Some((was.hash.clone(), was.bytes)),
            (Some(_), _) => {
                let mut file =
                    File::open(dest).with_context(|| format!("reading {}", dest.display()))?;
                Some(sha256(&mut file).with_context(|| format!("reading {}", dest.display()))?)
            }
            (None, _) => None,
        };
        let was_bytes = was.as_ref().map(|(_, bytes)| *bytes);
        if was.as_ref().is_some_and(|(was, _)| was == hash) {
            return Ok(self.got(item, "unchanged", hash, bytes, was_bytes, begin));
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
        if let Some(dir) = dest.parent() {
            self.make_dir(dir)?;
        }
        // A temporary file shared by several places can sit on another file system than this
        // one: a copy beside the target takes its place.
        let temp = match fs::rename(&temp.0, dest) {
            Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
                let copy = self.copy_beside(item, &temp.0)?;
                fs::set_permissions(&copy.0, fs::Permissions::from_mode(mode))?;
                fs::rename(&copy.0, dest)
                    .with_context(|| format!("replacing {}", dest.display()))?;
                copy
            }
            renamed => {
                renamed.with_context(|| format!("replacing {}", dest.display()))?;
                temp
            }
        };
        temp.keep();
        let result = if previous.is_some() { "written" } else { "new" };
        Ok(self.got(item, result, hash, bytes, was_bytes, begin))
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

/// Copies `bytes` bytes of the stream into `sink` (or drops them) and returns their SHA-256.
fn content(
    input: &mut impl Read,
    bytes: u64,
    mut sink: Option<&mut File>,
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
        if let Some(file) = sink.as_mut() {
            file.write_all(&buffer[..read]).context("writing the temporary file")?;
        }
        left -= read as u64;
    }
    Ok(hex(context.finish()))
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
            assert_eq!(same.unwrap().0.len(), 2);
        }
        assert_eq!(destinations(&ctx, &args, &[dir(&["README", "notes"])]).unwrap().0.len(), 2);
    }

    /// A transfer cut short replaces nothing: the file that was there stays as it was and no
    /// temporary file stays beside it. A stub ssh runs the remote command locally and, while a
    /// `cut` file exists, passes on only the stream's first bytes, up to the middle of the
    /// file's content, and exits 0, as a connection closed early would (through `dd bs=1`,
    /// which holds back nothing, unlike `head -c`'s buffered output: the host waits for kit's
    /// answer to the listing); the same call without the cut replaces the file and keeps its
    /// mode, and a third finds it unchanged.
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
            "#!/bin/sh\nfor a; do last=$a; done\nif [ -e '{0}/cut' ]; then sh -c \"$last\" | dd bs=1 count=\"$(cat '{0}/cut')\" 2>/dev/null; else exec sh -c \"$last\"; fi\n",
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

    /// A file below a directory that the host has and cannot read fails the run; it was skipped
    /// as vanished with exit 0. The stub ssh runs the script locally with `stat` and `wc` that
    /// fail, as on a host without `stat` whose `wc` meets an I/O error. The first call is
    /// refused before the script starts, as ssh says, and kit tries once more.
    #[test]
    fn unreadable_file_fails_after_a_refused_connection() {
        let mut check = Process::new("sh");
        check.args(["-c", "sha256sum </dev/null && find . -maxdepth 0 -printf ''"]);
        if !check.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success() {
            eprintln!("skipped: needs sha256sum and find -printf");
            return;
        }
        let dir = std::env::temp_dir().join(format!("kit-get-unread-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "local", "remote"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let script = |path: &Path, text: &str| {
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        for program in ["stat", "wc"] {
            script(&dir.join("bin").join(program), "#!/bin/sh\nexit 1\n");
        }
        let (bin, tried) = (dir.join("bin"), dir.join("tried"));
        let stub = format!(
            "#!/bin/sh\nfor a; do last=$a; done\nif [ ! -e '{}' ]; then : > '{0}'; echo 'kex_exchange_identification: read: Connection reset by peer' >&2; echo 'Connection reset by 10.0.0.1 port 22' >&2; exit 255; fi\nPATH='{}':$PATH exec sh -c \"$last\"\n",
            tried.display(),
            bin.display()
        );
        script(&dir.join("ssh"), &stub);
        fs::write(dir.join("remote/broken"), "x\n").unwrap();
        let ctx = Ctx { json: false, project: None, start: PathBuf::from(".") };
        let args = GetArgs {
            alias: "stub".into(),
            remote: vec![dir.join("remote").to_str().unwrap().to_string()],
            out: Some(dir.join("local")),
            sudo: false,
            max_mb: 100,
            timeout: 20,
        };

        let mut entries = Vec::new();
        let error = transfer(&ctx, &args, &dir.join("ssh"), &mut entries).unwrap_err();
        assert!(tried.exists());
        assert!(format!("{error:#}").contains("could not read it"), "{error:#}");
        assert!(matches!(&entries[..], [Entry::Failed(_)]));
        fs::remove_dir_all(&dir).unwrap();
    }
}
