//! `kit ssh diff`: compares the files under a path on a host with a file or directory of the
//! working tree, or with a path of a git commit, by their SHA-256. The host runs `sha256sum`
//! in a POSIX sh script kit builds, which only reads; kit hashes the local side with ring.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::put::sha256;
use super::{UNREADABLE, host_name, remote_path};
use crate::Ctx;
use crate::gitea::{git, git_raw};
use crate::img::temp_file;
use crate::output::{deadline, missing, print_json, usage};
use crate::process::{self, End, Stop};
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
    /// to the project root (HEAD: for the whole tree).
    local: String,
    /// Lines of differences to print.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(1..))]
    lines: u64,
    /// Seconds before kit stops ssh.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

/// The script the host runs with REMOTE as `$1`. It prints `kit:dir` and a `sha256sum` line
/// for each regular file below a directory, `kit:file` and the hash of a file, `kit:unreadable`
/// for a file it may not read, or `kit:missing`. It writes nothing.
const SCRIPT: &str = r#"if [ -n "${LC_ALL-}" ]; then export LC_CTYPE="$LC_ALL"; unset LC_ALL; fi
export LC_MESSAGES=C LANGUAGE=
d=$1
if [ -d "$d" ]; then
  cd -- "$d" || exit 1
  echo kit:dir
  exec find . -type f -exec sha256sum {} +
elif [ -f "$d" ]; then
  if [ -r "$d" ]; then echo kit:file; exec sha256sum < "$d"; fi
  echo kit:unreadable
elif [ -e "$d" ] || [ -L "$d" ]; then
  printf '%s is neither a regular file nor a directory\n' "$1" >&2; exit 1
else
  echo kit:missing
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
    path: String,
    status: Status,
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
        let root = ctx.project.as_ref().filter(|project| project.git).map(|project| &project.root);
        let root = root.ok_or_else(|| usage(format!("{}: needs a git repository", args.local)))?;
        commit_side(root, reference, path)?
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
    let command = format!("sh -c {} kit {word}", quote(SCRIPT));
    let (code, stdout, stderr, seconds) = call(&ssh, &args.alias, &at, &command, args.timeout)?;
    let errors: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    if code == 255 {
        for line in errors.iter().take(20) {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
        bail!("{at}: ssh exited with 255: no connection or login");
    }
    // Paths below REMOTE that find or sha256sum could not read, and their other errors; ssh's
    // own lines, such as a new host key's warning, count as neither.
    let mut unreadable = Vec::new();
    let mut other = None;
    for line in &errors {
        match unreadable_path(line) {
            Some(path) => unreadable.push(path),
            None if line.starts_with("find: ") || line.starts_with("sha256sum: ") => {
                other = Some(*line)
            }
            None => {}
        }
    }
    let mut lines = stdout.split(|&byte| byte == b'\n');
    let kind = lines.next().unwrap_or_default();
    match (code, other) {
        (0, _) => {}
        // find exits 1 after an error, which the unreadable entries explain.
        (1, None) if kind == b"kit:dir" && !unreadable.is_empty() => {}
        (code, error) => match error.or(errors.last().copied()) {
            Some(error) => bail!("{at}: {error}"),
            None => bail!("{at}: the host's script exited with {code}"),
        },
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut push = |path: &[u8], status| {
        entries.push(Entry { path: String::from_utf8_lossy(path).into_owned(), status })
    };
    match (kind, &local) {
        (b"kit:missing", Side::File(_)) => push(args.remote.as_bytes(), Status::Missing),
        (b"kit:missing", Side::Dir(files)) => {
            files.keys().for_each(|path| push(path, Status::Missing))
        }
        (b"kit:unreadable", Side::File(_)) => push(args.remote.as_bytes(), Status::Unreadable),
        (b"kit:file", Side::File(hash)) => {
            let host = lines.next().and_then(|line| line.split(|&b| b == b' ').next());
            let status = if host == Some(hash.as_bytes()) { Status::Same } else { Status::Differs };
            push(args.remote.as_bytes(), status)
        }
        (b"kit:dir", Side::Dir(files)) => {
            let mut host = BTreeMap::new();
            for line in lines.filter(|line| !line.is_empty()) {
                let (path, hash) = hashed(line).with_context(|| {
                    format!("{at}: the host answered {:?}", String::from_utf8_lossy(line))
                })?;
                host.insert(path, hash);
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
        (b"kit:file" | b"kit:unreadable", Side::Dir(_)) => {
            bail!("{at} is a file and {} a directory", args.local)
        }
        _ => bail!("{at}: the host answered {:?}", String::from_utf8_lossy(kind)),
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
        seconds,
        files: entries,
    };
    let changed = report.files.len() - report.same;
    if ctx.json {
        print_json(&report)?;
    } else {
        let shown = report.files.iter().filter(|entry| entry.status != Status::Same);
        for entry in shown.take(args.lines as usize) {
            // A name with a newline or another control character is quoted, so it stays on
            // its line.
            match entry.path.contains(char::is_control) {
                true => println!("{} {:?}", entry.status.label(), entry.path),
                false => println!("{} {}", entry.status.label(), entry.path),
            }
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

/// The path and hash of a `sha256sum` line, `HASH  ./PATH`. GNU sha256sum starts the line with
/// `\` when it escaped a `\`, a newline or a carriage return in the name.
fn hashed(line: &[u8]) -> Option<(Vec<u8>, String)> {
    let (escaped, line) = match line.strip_prefix(b"\\") {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let hash = line.get(..64).filter(|hash| hash.iter().all(u8::is_ascii_hexdigit))?;
    let name = line.get(64..)?.strip_prefix(b"  ./")?;
    let mut path = Vec::with_capacity(name.len());
    let mut bytes = name.iter();
    while let Some(&byte) = bytes.next() {
        match (escaped, byte) {
            (true, b'\\') => path.push(match bytes.next()? {
                b'n' => b'\n',
                b'r' => b'\r',
                &other => other,
            }),
            _ => path.push(byte),
        }
    }
    Some((path, String::from_utf8_lossy(hash).to_ascii_lowercase()))
}

/// The path below REMOTE in an error of find or sha256sum about an entry it may not read:
/// GNU's `find: './x': Permission denied` and `sha256sum: ./x: Permission denied`, BusyBox's
/// `sha256sum: can't open './x': Permission denied`.
fn unreadable_path(line: &str) -> Option<Vec<u8>> {
    let rest = line.strip_prefix("find: ").or_else(|| line.strip_prefix("sha256sum: "))?;
    let rest = rest.strip_prefix("can't open ").unwrap_or(rest);
    let path = UNREADABLE.iter().find_map(|error| rest.strip_suffix(&format!(": {error}")))?;
    let path = ["'", "\u{2018}"]
        .iter()
        .zip(["'", "\u{2019}"])
        .find_map(|(open, close)| path.strip_prefix(open)?.strip_suffix(close))
        .unwrap_or(path);
    Some(path.strip_prefix("./")?.as_bytes().to_vec())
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

/// PATH of the commit REF, relative to the project root `root`: a blob, or the regular files
/// of a tree, links and submodules left out.
fn commit_side(root: &Path, reference: &str, path: &str) -> Result<Side> {
    if git(root, &["rev-parse", "--verify", "--quiet", &format!("{reference}^{{tree}}")]).is_err() {
        return Err(usage(format!("{reference}: not a commit or tree in {}", root.display())));
    }
    let object = format!("{reference}:./{path}");
    let kind = git(root, &["cat-file", "-t", &object])
        .map_err(|_| usage(format!("{reference}:{path}: not in {reference}")))?;
    let oid = git(root, &["rev-parse", &object])?;
    match kind.as_str() {
        "blob" => {
            let hashes = blob_hashes(root, &[oid.as_str()])?;
            Ok(Side::File(hashes.get(&oid).cloned().unwrap_or_default()))
        }
        "tree" => {
            // --full-tree: paths below the tree, whatever directory git runs in.
            let listing = git_raw(root, &["ls-tree", "-r", "-z", "--full-tree", &oid])?;
            let mut blobs = Vec::new();
            for record in listing.split('\0').filter(|record| !record.is_empty()) {
                let (meta, name) = record.split_once('\t').context("git ls-tree: a bad line")?;
                if let [mode, "blob", oid] = meta.split(' ').collect::<Vec<_>>()[..]
                    && mode != "120000"
                {
                    blobs.push((name.as_bytes().to_vec(), oid.to_string()));
                }
            }
            let oids: Vec<&str> = blobs.iter().map(|(_, oid)| oid.as_str()).collect();
            let hashes = blob_hashes(root, &oids)?;
            let files = blobs.into_iter().map(|(name, oid)| (name, hashes[&oid].clone())).collect();
            Ok(Side::Dir(files))
        }
        other => Err(usage(format!("{reference}:{path}: a {other}, not a file or directory"))),
    }
}

/// The SHA-256 of each blob in `oids`, read with one `git cat-file --batch`.
fn blob_hashes(root: &Path, oids: &[&str]) -> Result<HashMap<String, String>> {
    let mut unique: Vec<&str> = oids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let mut child = Process::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| missing("git is not on PATH"))?;
    let mut stdin = child.stdin.take().context("git without stdin")?;
    let input: String = unique.iter().map(|oid| format!("{oid}\n")).collect();
    // git answers as it reads, so a large list would fill both pipes.
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut reader = BufReader::new(child.stdout.take().context("git without stdout")?);
    let mut hashes = HashMap::new();
    for oid in unique {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        let bytes: u64 = match header.split_whitespace().collect::<Vec<_>>()[..] {
            [_, "blob", bytes] => bytes.parse()?,
            _ => bail!("git cat-file {oid}: {}", header.trim()),
        };
        let (hash, read) = sha256(&mut (&mut reader).take(bytes))?;
        if read != bytes {
            bail!("git cat-file {oid}: cut short");
        }
        reader.read_exact(&mut [0])?;
        hashes.insert(oid.to_string(), hash);
    }
    writer.join().map_err(|_| anyhow::anyhow!("git cat-file: writer failed"))??;
    if !child.wait()?.success() {
        bail!("git cat-file --batch failed");
    }
    Ok(hashes)
}

/// Runs `command` on `host` over ssh with no stdin, and returns ssh's exit code, its stdout and
/// stderr, and the seconds it took.
fn call(
    ssh: &Path,
    host: &str,
    at: &str,
    command: &str,
    timeout: u64,
) -> Result<(i32, Vec<u8>, String, f64)> {
    // Files rather than pipes: a ControlMaster that ssh starts keeps its stderr open.
    let dir = std::env::temp_dir();
    let mut streams = Vec::new();
    for _ in 0..2 {
        let (path, file) = temp_file(&dir)?;
        let reader = File::open(&path);
        fs::remove_file(&path)?;
        streams.push((reader.with_context(|| format!("reading {}", path.display()))?, file));
    }
    let (mut err_reader, err) = streams.pop().context("no stderr")?;
    let (mut out_reader, out) = streams.pop().context("no stdout")?;
    let signals = process::Signals::catch();
    let start = Instant::now();
    let deadline = deadline(Duration::from_secs(timeout))?;
    let mut ssh = Process::new(ssh);
    ssh.args(["-o", "BatchMode=yes", "-T", "--", host, command])
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    // ssh runs in a group of its own, which kit kills with a ProxyCommand on a timeout or a
    // signal.
    let mut child = process::own_group(&mut ssh).spawn().context("starting ssh")?;
    let finished = process::finish(&mut child, start, deadline, Stop::Kill);
    drop(signals);
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let (end, status, seconds) = finished?;
    if matches!(end, End::TimedOut) {
        bail!("{at}: ssh stopped after {timeout}s");
    }
    let mut stdout = Vec::new();
    out_reader.read_to_end(&mut stdout)?;
    let mut stderr = Vec::new();
    (&mut err_reader).take(1 << 20).read_to_end(&mut stderr)?;
    let Some(code) = status.code() else {
        bail!("{at}: ssh {}", crate::capture::signalled(status));
    };
    Ok((code, stdout, String::from_utf8_lossy(&stderr).into_owned(), seconds))
}
