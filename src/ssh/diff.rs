//! `kit ssh diff`: compares the files under a path on a host with a file or directory of the
//! working tree, or with a path of a git commit as `git archive` ships it, by their SHA-256.
//! The host runs `sha256sum` in a POSIX sh script kit builds, which only reads; kit hashes the
//! local side with ring.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::put::sha256;
use super::{LOCALE, call, host_name, remote_path};
use crate::Ctx;
use crate::gitea::git;
use crate::output::{deadline, missing, print_json, usage};
use crate::shell::quote;
use crate::tools;

#[derive(clap::Args)]
pub struct DiffArgs {
    /// The host: an alias from ~/.ssh/config, or USER@HOST.
    alias: String,
    /// The file or directory on the host; a relative path or one starting with ~/ is in the
    /// home directory.
    remote: String,
    /// A file or directory of the working tree, or REF:PATH for a path of a commit, relative
    /// to the repository root (HEAD: for the whole tree).
    local: String,
    /// Lines of differences to print.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(1..))]
    lines: u64,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// The script the host runs with REMOTE as `$1` and `WALK` as `$2`. It writes nothing and
/// prints NUL-ended records: first `kit:dir`, `kit:file` and the file's hash, `kit:missing`,
/// or `kit:unreadable` for a REMOTE the ssh user may not read or reach; for a directory then
/// WALK's records and `kit:end`. A REMOTE that is not there is missing when the nearest
/// directory above it that the user reaches is searchable, else unreadable.
const SCRIPT: &str = r#"d=$1
command -v sha256sum >/dev/null || { echo 'sha256sum not found' >&2; exit 3; }
if [ -d "$d" ]; then
  [ -r "$d" ] && [ -x "$d" ] || { printf 'kit:unreadable\0'; exit 0; }
  cd -- "$d" || exit 1
  printf 'kit:dir\0'
  find . -name .git -prune -o \( -type d -o -type f \) -exec sh -c "$2" sh {} + 2>/dev/null
  printf 'kit:end\0'
elif [ -f "$d" ]; then
  [ -r "$d" ] || { printf 'kit:unreadable\0'; exit 0; }
  o=$(sha256sum < "$d") || exit 1
  printf 'kit:file\0%s\0' "${o%% *}"
elif [ -e "$d" ] || [ -L "$d" ]; then
  printf '%s is neither a regular file nor a directory\n' "$1" >&2; exit 1
else
  a=$d
  while :; do
    case $a in */*) a=${a%/*}; a=${a:-/} ;; *) a=. ;; esac
    if [ -d "$a" ] || [ "$a" = / ] || [ "$a" = . ]; then break; fi
  done
  if [ -d "$a" ] && [ -x "$a" ]; then printf 'kit:missing\0'; else printf 'kit:unreadable\0'; fi
fi
"#;

/// The script find runs on a batch of paths below REMOTE, each `./PATH`. It prints
/// `kit:unreadable PATH` for a directory the user may not list or search and a file it may not
/// read, and `HASH  PATH` for every other file. One `sha256sum` hashes the batch, its lines in
/// the order of the names; a name with a newline, which BusyBox would split over two lines, and
/// every file of a batch that sha256sum failed on, such as one removed meanwhile, get one call
/// each. GNU starts a line with `\` when it escaped the name.
const WALK: &str = r#"nl='
'
one() {
  if o=$(sha256sum < "$1" 2>/dev/null); then printf '%s  %s\0' "${o%% *}" "${1#./}"
  else printf 'kit:unreadable %s\0' "${1#./}"; fi
}
n=$#
while [ "$n" -gt 0 ]; do
  p=$1; shift; n=$((n - 1))
  if [ -d "$p" ]; then
    [ "$p" = . ] || { [ -r "$p" ] && [ -x "$p" ]; } || printf 'kit:unreadable %s\0' "${p#./}"
  elif [ ! -r "$p" ]; then printf 'kit:unreadable %s\0' "${p#./}"
  else
    case $p in *"$nl"*) one "$p" ;; *) set -- "$@" "$p" ;; esac
  fi
done
[ $# = 0 ] && exit 0
if out=$(sha256sum "$@" 2>/dev/null); then
  printf '%s\n' "$out" | { for p; do IFS= read -r l; l=${l#\\}; printf '%s  %s\0' "${l%% *}" "${p#./}"; done; }
else
  for p; do one "$p"; done
fi
"#;

/// A file's state on the host against the local side.
#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Status {
    Same,
    Differs,
    /// The local file is not on the host.
    Missing,
    OnlyOnHost,
    /// The host's file, or a directory above it, is there but the ssh user may not read it.
    Unreadable,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Status::Same => "same",
            Status::Differs => "differs",
            Status::Missing => "missing on host",
            Status::OnlyOnHost => "only on host",
            Status::Unreadable => "unreadable on host",
        }
    }
}

#[derive(Serialize)]
struct Entry {
    /// The path below the directories, or REMOTE for a file; in `--json` with any bytes that
    /// are not UTF-8 replaced.
    #[serde(serialize_with = "lossy")]
    path: Vec<u8>,
    status: Status,
}

fn lossy<S: serde::Serializer>(path: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&String::from_utf8_lossy(path))
}

/// A path as printed: as it is, or quoted with escapes when it is not UTF-8 or holds a
/// newline or another control character, so it stays on its line.
fn shown(path: &[u8]) -> String {
    match std::str::from_utf8(path) {
        Ok(text) if !text.contains(char::is_control) => text.to_string(),
        _ => format!("\"{}\"", path.escape_ascii()),
    }
}

#[derive(Serialize)]
struct Report {
    host: String,
    remote: String,
    local: String,
    same: usize,
    differ: usize,
    missing: usize,
    only_on_host: usize,
    unreadable: usize,
    seconds: f64,
    files: Vec<Entry>,
}

/// The local side: a file's hash, or the hash of each file below a directory by its path.
enum Side {
    File(String),
    Dir(BTreeMap<Vec<u8>, String>),
}

pub fn run(ctx: &Ctx, args: DiffArgs) -> Result<()> {
    if !host_name(&args.alias) {
        return Err(usage(format!("{:?}: not a host", args.alias)));
    }
    if args.remote.is_empty() {
        return Err(usage("REMOTE: empty"));
    }
    deadline(Duration::from_secs(args.timeout))?;
    // A path that exists is the working tree's, even with a `:` in its name.
    let local = if Path::new(&args.local).symlink_metadata().is_ok() {
        local_side(Path::new(&args.local))?
    } else if let Some((reference, path)) = args.local.split_once(':')
        && !reference.is_empty()
    {
        let project = ctx.project.as_ref().filter(|project| project.git);
        let project =
            project.ok_or_else(|| usage(format!("{}: needs a git repository", args.local)))?;
        commit_side(project.repo_root(), reference, path)?
    } else {
        return Err(usage(format!("{}: No such file or directory", args.local)));
    };
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let at = format!("{}:{}", args.alias, args.remote);
    // A relative path gets `./`, so the word does not start with `-`.
    let word = if args.remote.starts_with(['/', '~']) {
        remote_path(&args.remote)
    } else {
        remote_path(&format!("./{}", args.remote))
    };
    let script = format!("{LOCALE}{SCRIPT}");
    let command = format!("sh -c {} kit {word} {}", quote(&script), quote(WALK));
    let answer =
        call(&ssh, &args.alias, &at, &command, Stdio::null(), false, true, args.timeout, "")?;
    let stderr = String::from_utf8_lossy(&answer.stderr);
    let errors: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    match answer.code {
        0 => {}
        255 => {
            for line in errors.iter().take(20) {
                let _ = writeln!(std::io::stderr(), "{line}");
            }
            bail!("{at}: ssh exited with 255: no connection or login");
        }
        code => match errors.last() {
            Some(error) => bail!("{at}: {error}"),
            None => bail!("{at}: the host's script exited with {code}"),
        },
    }
    let mut records = answer.stdout.split(|&byte| byte == 0);
    let kind = records.next().unwrap_or_default();
    let remote = args.remote.as_bytes();
    let mut entries: Vec<Entry> = Vec::new();
    let mut push = |path: &[u8], status| entries.push(Entry { path: path.to_vec(), status });
    match (kind, &local) {
        (b"kit:missing" | b"kit:unreadable", Side::File(_)) => {
            let missing = kind == b"kit:missing";
            push(remote, if missing { Status::Missing } else { Status::Unreadable })
        }
        (b"kit:missing" | b"kit:unreadable", Side::Dir(files)) => {
            let status = if kind == b"kit:missing" { Status::Missing } else { Status::Unreadable };
            files.keys().for_each(|path| push(path, status));
            if files.is_empty() {
                push(remote, status);
            }
        }
        (b"kit:file", Side::File(hash)) => {
            let same = records.next() == Some(hash.as_bytes());
            push(remote, if same { Status::Same } else { Status::Differs })
        }
        (b"kit:dir", Side::Dir(files)) => {
            let mut host = BTreeMap::new();
            // Directories and files below REMOTE that the user may not read.
            let mut unreadable = Vec::new();
            let mut ended = false;
            for record in records.filter(|record| !record.is_empty()) {
                if record == b"kit:end" {
                    ended = true;
                    break;
                }
                if let Some(path) = record.strip_prefix(b"kit:unreadable ") {
                    unreadable.push(path.to_vec());
                    continue;
                }
                let hash = record.get(..64).filter(|hash| hash.iter().all(u8::is_ascii_hexdigit));
                let path = record.get(64..).and_then(|rest| rest.strip_prefix(b"  "));
                let (Some(hash), Some(path)) = (hash, path) else {
                    bail!("{at}: the host answered {}", shown(record));
                };
                host.insert(path.to_vec(), String::from_utf8_lossy(hash).to_ascii_lowercase());
            }
            if !ended {
                bail!("{at}: the host's answer ended early");
            }
            let mut paths: Vec<&Vec<u8>> = files.keys().chain(host.keys()).collect();
            paths.sort();
            paths.dedup();
            for path in paths {
                let status = match (files.get(path), host.get(path)) {
                    (Some(ours), Some(theirs)) if ours == theirs => Status::Same,
                    (Some(_), Some(_)) => Status::Differs,
                    (Some(_), None) if below(path, &unreadable) => Status::Unreadable,
                    (Some(_), None) => Status::Missing,
                    (None, _) => Status::OnlyOnHost,
                };
                push(path, status);
            }
            // An unreadable entry with no local file at or below it.
            for path in &unreadable {
                if !files.keys().any(|key| below(key, std::slice::from_ref(path))) {
                    push(path, Status::Unreadable);
                }
            }
        }
        (b"kit:dir", Side::File(_)) => bail!("{at} is a directory and {} a file", args.local),
        (b"kit:file", Side::Dir(_)) => bail!("{at} is a file and {} a directory", args.local),
        _ => bail!("{at}: the host answered {}", shown(kind)),
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let count = |status| entries.iter().filter(|entry| entry.status == status).count();
    let report = Report {
        host: args.alias.clone(),
        remote: args.remote.clone(),
        local: args.local.clone(),
        same: count(Status::Same),
        differ: count(Status::Differs),
        missing: count(Status::Missing),
        only_on_host: count(Status::OnlyOnHost),
        unreadable: count(Status::Unreadable),
        seconds: answer.seconds,
        files: entries,
    };
    let changed = report.files.len() - report.same;
    if ctx.json {
        print_json(&report)?;
    } else {
        let different = report.files.iter().filter(|entry| entry.status != Status::Same);
        for entry in different.take(args.lines as usize) {
            println!("{} {}", entry.status.label(), shown(&entry.path));
        }
        if changed as u64 > args.lines {
            println!("({} more; the first {} shown)", changed as u64 - args.lines, args.lines);
        }
        let unreadable = match report.unreadable {
            0 => String::new(),
            n => format!(", {n} unreadable"),
        };
        println!(
            "{at} vs {}: {} same, {} differ, {} missing, {} only on host{unreadable}",
            args.local, report.same, report.differ, report.missing, report.only_on_host
        );
    }
    if changed > 0 {
        bail!("{at}: {changed} of {} files not the same as {}", report.files.len(), args.local);
    }
    Ok(())
}

/// Whether `path` is one of `dirs` or below one.
fn below(path: &[u8], dirs: &[Vec<u8>]) -> bool {
    dirs.iter()
        .any(|dir| path.starts_with(dir) && (path.len() == dir.len() || path[dir.len()] == b'/'))
}

/// A working tree file, or the regular files below a directory with `.git` left out; links
/// are left out as find's `-type f` leaves them out on the host.
fn local_side(path: &Path) -> Result<Side> {
    let bad = |error: std::io::Error| usage(format!("{}: {error}", path.display()));
    let meta = fs::metadata(path).map_err(bad)?;
    if meta.is_file() {
        let mut file = File::open(path).map_err(bad)?;
        return Ok(Side::File(sha256(&mut file).map_err(bad)?.0));
    }
    if !meta.is_dir() {
        return Err(usage(format!("{}: neither a file nor a directory", path.display())));
    }
    let mut files = BTreeMap::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        let full = path.join(&dir);
        let read = fs::read_dir(&full).with_context(|| format!("reading {}", full.display()))?;
        for entry in read {
            let entry = entry.with_context(|| format!("reading {}", full.display()))?;
            if entry.file_name() == ".git" {
                continue;
            }
            let relative = dir.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                stack.push(relative);
            } else if kind.is_file() {
                let name = path.join(&relative);
                let mut file =
                    File::open(&name).with_context(|| format!("reading {}", name.display()))?;
                let (hash, _) =
                    sha256(&mut file).with_context(|| format!("reading {}", name.display()))?;
                files.insert(relative.as_os_str().as_bytes().to_vec(), hash);
            }
        }
    }
    Ok(Side::Dir(files))
}

/// PATH of the commit REF, relative to the repository root `root`, as `git archive` ships it,
/// with export-ignore, export-subst and the eol attributes applied: a file, or the regular
/// files below a directory, without links and submodules.
fn commit_side(root: &Path, reference: &str, path: &str) -> Result<Side> {
    if git(root, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{tree}}")]).is_err() {
        return Err(usage(format!("{reference}: not a commit or tree in {}", root.display())));
    }
    let mut parts = Vec::new();
    for part in path.split('/').filter(|part| !part.is_empty() && *part != ".") {
        if part == ".." {
            return Err(usage(format!("{reference}:{path}: a path with ..")));
        }
        parts.push(part);
    }
    let path = parts.join("/");
    let kind = git(root, &["cat-file", "-t", &format!("{reference}:{path}")])
        .map_err(|_| usage(format!("{reference}:{path}: not in {reference}")))?;
    if kind != "blob" && kind != "tree" {
        return Err(usage(format!("{reference}:{path}: a {kind}, not a file or directory")));
    }
    let mut archive = Process::new("git");
    archive.args(["--literal-pathspecs", "archive", "--format=tar", reference]);
    if !path.is_empty() {
        archive.args(["--", &path]);
    }
    let mut child = archive
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| missing("git is not on PATH"))?;
    let read = tar_files(child.stdout.take().context("git archive without stdout")?);
    if !child.wait()?.success() {
        bail!("git archive {reference} {path} failed");
    }
    let mut files = read.context("reading git archive's tar")?;
    if kind == "blob" {
        let hash = files.remove(path.as_bytes());
        let hash = hash.ok_or_else(|| {
            usage(format!("{reference}:{path}: git archive leaves it out (export-ignore)"))
        })?;
        return Ok(Side::File(hash));
    }
    let prefix = if path.is_empty() { String::new() } else { format!("{path}/") };
    let files = files
        .into_iter()
        .filter_map(|(name, hash)| Some((name.strip_prefix(prefix.as_bytes())?.to_vec(), hash)));
    Ok(Side::Dir(files.collect()))
}

/// The regular files of a tar stream, ustar with pax and GNU long names, by name with their
/// SHA-256.
fn tar_files(mut tar: impl Read) -> Result<BTreeMap<Vec<u8>, String>> {
    let mut files = BTreeMap::new();
    let mut long: Option<Vec<u8>> = None;
    let mut header = [0u8; 512];
    loop {
        tar.read_exact(&mut header)?;
        if header.iter().all(|&byte| byte == 0) {
            break;
        }
        let field = |range: std::ops::Range<usize>| {
            let bytes = &header[range];
            &bytes[..bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len())]
        };
        let size = if header[124] & 0x80 != 0 {
            // Base-256 for a size past 8 GiB.
            header[125..136].iter().fold(0u64, |size, &byte| (size << 8) | u64::from(byte))
        } else {
            let text = String::from_utf8_lossy(field(124..136)).trim().to_string();
            u64::from_str_radix(&text, 8).with_context(|| format!("a tar size {text:?}"))?
        };
        let padding = (512 - size % 512) % 512;
        match header[156] {
            b'x' | b'L' => {
                let mut data = Vec::new();
                (&mut tar).take(size).read_to_end(&mut data)?;
                long = if header[156] == b'L' {
                    Some(data.split(|&byte| byte == 0).next().unwrap_or_default().to_vec())
                } else {
                    pax_path(&data).or(long)
                };
            }
            b'0' | 0 => {
                let name = long.take().unwrap_or_else(|| {
                    let (name, prefix) = (field(0..100), field(345..500));
                    match &header[257..262] == b"ustar" && !prefix.is_empty() {
                        true => [prefix, b"/", name].concat(),
                        false => name.to_vec(),
                    }
                });
                let (hash, read) = sha256(&mut (&mut tar).take(size))?;
                if read != size {
                    bail!("cut short");
                }
                files.insert(name, hash);
            }
            kind => {
                // A directory, a link, or a global pax header; a long name names the next one.
                if kind != b'g' {
                    long = None;
                }
                std::io::copy(&mut (&mut tar).take(size), &mut std::io::sink())?;
            }
        }
        std::io::copy(&mut (&mut tar).take(padding), &mut std::io::sink())?;
    }
    // git archive writes on until its end; reading it whole lets it exit.
    std::io::copy(&mut tar, &mut std::io::sink())?;
    Ok(files)
}

/// The `path` of a pax extended header, whose records are `LENGTH key=value\n`.
fn pax_path(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut path = None;
    while let Some(space) = data.iter().position(|&byte| byte == b' ') {
        let length: usize = std::str::from_utf8(&data[..space]).ok()?.parse().ok()?;
        let record = data.get(space + 1..length)?.strip_suffix(b"\n")?;
        if let Some(value) = record.strip_prefix(b"path=") {
            path = Some(value.to_vec());
        }
        data = &data[length..];
    }
    path
}
