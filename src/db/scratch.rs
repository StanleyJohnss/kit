//! `kit db scratch`: throwaway PostgreSQL bases in docker, each one a name of a worktree, so
//! agents in different worktrees never share one. A base publishes its port on 127.0.0.1 only,
//! trusts local connections and keeps its data on tmpfs. kit marks its containers with the labels
//! `kit.scratch` (the name), `kit.worktree` (the worktree's path), `kit.expires` and a few more,
//! finds them by those labels and removes them by id, never a container by name alone. Labels
//! are fixed when a container is created, so a renewed lifetime goes to a file of kit's state
//! directory named by the container's id, which wins over `kit.expires`.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::signalled;
use crate::doctor::install_hint;
use crate::output::{deadline, missing, print_json, usage};
use crate::process::{self, Stop};
use crate::project::{root_hash, stamp, state_dir};
use crate::slot::{self, now};
use crate::tools;

/// The image without `--image` or `scratch_image` in `[db]`.
pub const DEFAULT_IMAGE: &str = "postgres:18-alpine";

/// The label that marks a container as kit's scratch base; its value is the base's name.
const LABEL: &str = "kit.scratch";

/// The longest `--keep`.
const LONGEST_KEEP: u64 = 7 * 86_400;

/// The size of a base's tmpfs, which docker otherwise sets to half the machine's memory.
const TMPFS_SIZE: &str = "2g";

/// How long a quick docker call (ps, rm, inspect, logs) may take.
const QUICK: Duration = Duration::from_secs(30);

#[derive(clap::Subcommand)]
pub enum Command {
    /// Start an empty PostgreSQL in docker for this worktree, or renew the running one, and
    /// print its URL.
    Start(StartArgs),
    /// Run SQL with full rights in a scratch base, as `psql -v ON_ERROR_STOP=1` does, and save
    /// its output.
    Sql(SqlArgs),
    /// List the machine's scratch bases: name, worktree, URL, age and when each goes.
    Ls,
    /// Remove a scratch base of this worktree, its container and its data.
    Stop(StopArgs),
}

#[derive(clap::Args)]
pub struct StartArgs {
    /// The base's name in this worktree.
    #[arg(default_value = "db")]
    name: String,
    /// The image [default: `scratch_image` in [db], else postgres:18-alpine].
    #[arg(long, value_name = "IMAGE")]
    image: Option<String>,
    /// The superuser role the server creates [default: postgres].
    #[arg(long, value_name = "ROLE")]
    user: Option<String>,
    /// The database the server creates [default: postgres].
    #[arg(long, value_name = "NAME")]
    database: Option<String>,
    /// How long the base lives after its last start: 30m, 4h, 1d, 1h30m (7d at most).
    #[arg(long, value_name = "DURATION", default_value = "4h")]
    keep: String,
    /// Replace a base of this name with an empty one.
    #[arg(long)]
    fresh: bool,
    /// Seconds the start may take, a pull of the image included.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3_600))]
    timeout: u64,
}

#[derive(clap::Args)]
#[command(group = clap::ArgGroup::new("input").required(true).args(["sql", "file"]))]
pub struct SqlArgs {
    /// The base's name in this worktree.
    #[arg(default_value = "db")]
    name: String,
    /// The SQL, psql's commands included.
    #[arg(long, value_name = "SQL")]
    sql: Option<String>,
    /// Read the SQL from this file.
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,
    /// Save the output to this file [default: db/scratch-NAME-TIME.log in kit's output
    /// directory].
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Seconds the run may take.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=86_400))]
    timeout: u64,
    /// Lines of output to print: the first half and the last half.
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u64).range(2..))]
    lines: u64,
}

#[derive(clap::Args)]
pub struct StopArgs {
    /// The base's name in this worktree.
    #[arg(default_value = "db")]
    name: String,
    /// Seconds to wait for another kit db scratch command that holds the base.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3_600))]
    timeout: u64,
}

/// A scratch base as docker lists it.
#[derive(Serialize, Clone, Debug)]
pub struct Base {
    pub name: String,
    /// The container's name.
    pub container: String,
    #[serde(skip)]
    id: String,
    worktree: PathBuf,
    url: String,
    host: &'static str,
    port: u16,
    pub user: String,
    pub database: String,
    image: String,
    /// Seconds from `docker run` until the server took a connection; null in a listing.
    ready_after: Option<f64>,
    /// Whether `start` found the base running and kept it.
    reused: bool,
    running: bool,
    created: u64,
    /// When the base goes, in seconds since the epoch.
    expires: u64,
}

pub fn run(ctx: &Ctx, command: Command) -> Result<()> {
    match command {
        Command::Start(args) => start(ctx, args),
        Command::Sql(args) => sql(ctx, args),
        Command::Ls => ls(ctx),
        Command::Stop(args) => stop(ctx, args),
    }
}

/// docker's file, or exit 3.
fn docker() -> Result<PathBuf> {
    tools::on_path("docker")
        .ok_or_else(|| missing(format!("docker is not on PATH: {}", install_hint("docker"))))
}

/// Runs docker with `args` for at most `limit` and returns its stdout; a failure exits 1 with
/// docker's last lines of stderr.
fn call(docker: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let mut command = Process::new(docker);
    command.args(args);
    let ran = process::run_bounded(&mut command, limit).context("starting docker")?;
    let what = args.first().copied().unwrap_or("");
    let err = String::from_utf8_lossy(&ran.err);
    let said: Vec<&str> = err.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let said = said[said.len().saturating_sub(3)..].join(" ");
    match ran.status {
        Some(status) if status.success() => Ok(String::from_utf8_lossy(&ran.out).into_owned()),
        Some(status) => match status.code() {
            Some(code) => bail!("docker {what} exited with {code}: {said}"),
            None => bail!("docker {what} {}: {said}", signalled(status)),
        },
        None if process::interrupted() != 0 => bail!("interrupted"),
        None => bail!("docker {what} did not answer in {}s", limit.as_secs()),
    }
}

/// The worktree a base belongs to: the project's repository root, else the current directory,
/// with symbolic links resolved.
fn worktree(ctx: &Ctx) -> Result<PathBuf> {
    let root = match &ctx.project {
        Some(project) => project.repo_root().to_path_buf(),
        None => std::env::current_dir().context("reading the current directory")?,
    };
    Ok(fs::canonicalize(&root).unwrap_or(root))
}

/// Whether `a` and `b` are one folder: the same file when both exist, else the same spelling.
fn same_dir(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => a == b,
    }
}

/// A base's name: a letter or digit, then letters, digits, `_`, `.` and `-`, 32 at most, as
/// docker takes in a container's name.
fn checked_name(name: &str) -> Result<&str> {
    let good = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let first = name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
    if !first || name.len() > 32 || !name.chars().all(good) {
        return Err(usage(format!(
            "{name:?}: a scratch db's name is a letter or digit, then letters, digits, _, . or -, \
             32 at most"
        )));
    }
    Ok(name)
}

/// A role or database name that needs no quoting in a URL or in SQL: letters, digits and `_`,
/// not starting with a digit, 63 at most.
fn identifier<'a>(value: &'a str, flag: &str) -> Result<&'a str> {
    let first = value.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let good = value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !first || !good || value.len() > 63 {
        return Err(usage(format!(
            "{flag} {value:?}: letters, digits and _, not starting with a digit, 63 at most"
        )));
    }
    Ok(value)
}

/// `--keep`: whole numbers with `s`, `m`, `h` or `d` after each, such as `4h` or `1h30m`, from a
/// minute to `LONGEST_KEEP`.
fn keep_seconds(text: &str) -> Result<u64> {
    let bad = || usage(format!("--keep {text:?}: give a duration such as 30m, 4h, 1d or 1h30m"));
    let (mut total, mut number) = (0u64, None::<u64>);
    for c in text.chars() {
        if let Some(digit) = c.to_digit(10) {
            let value =
                number.unwrap_or(0).checked_mul(10).and_then(|n| n.checked_add(digit.into()));
            number = Some(value.ok_or_else(bad)?);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            _ => return Err(bad()),
        };
        let part = number.take().ok_or_else(bad)?.checked_mul(unit).ok_or_else(bad)?;
        total = total.checked_add(part).ok_or_else(bad)?;
    }
    if number.is_some() || total == 0 {
        return Err(bad());
    }
    if !(60..=LONGEST_KEEP).contains(&total) {
        return Err(usage(format!("--keep {text}: from 1m to 7d")));
    }
    Ok(total)
}

/// The container of the base `name` of the worktree at `root`.
fn container_name(root: &Path, name: &str) -> String {
    format!("kit-scratch-{}-{name}", &root_hash(root)[..8])
}

/// The labels that mark a base, as `docker run` takes them.
fn labels(
    name: &str,
    root: &Path,
    expires: u64,
    port: u16,
    user: &str,
    database: &str,
    image: &str,
) -> Vec<String> {
    let root = root.to_string_lossy();
    let pairs = [
        (LABEL, name.to_owned()),
        ("kit.worktree", root.into_owned()),
        ("kit.expires", expires.to_string()),
        ("kit.created", now().to_string()),
        ("kit.port", port.to_string()),
        ("kit.user", user.to_owned()),
        ("kit.database", database.to_owned()),
        // docker's `.Image` turns into an id once the tag moves to another image.
        ("kit.image", image.to_owned()),
    ];
    pairs
        .into_iter()
        .flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")])
        .collect()
}

/// The fields `list` asks docker for, tab-separated.
const FORMAT: &str = "{{.ID}}\t{{.Names}}\t{{.Image}}\t{{.State}}\t{{.Label \"kit.scratch\"}}\t\
                      {{.Label \"kit.worktree\"}}\t{{.Label \"kit.expires\"}}\t\
                      {{.Label \"kit.created\"}}\t{{.Label \"kit.port\"}}\t\
                      {{.Label \"kit.user\"}}\t{{.Label \"kit.database\"}}\t\
                      {{.Label \"kit.image\"}}";

/// The machine's containers that kit marked as scratch bases; a container with the label but
/// without the rest of kit's marks is not kit's and is left out.
fn list(docker: &Path) -> Result<Vec<Base>> {
    let filter = format!("label={LABEL}");
    let out =
        call(docker, &["ps", "-a", "--no-trunc", "--filter", &filter, "--format", FORMAT], QUICK)?;
    let bases = out.lines().filter_map(parse);
    #[cfg(test)]
    let bases = bases
        .filter(|base| tests::isolated_root().is_none_or(|root| same_dir(&base.worktree, &root)));
    Ok(bases.collect())
}

/// One line of `list`'s output.
fn parse(line: &str) -> Option<Base> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, container, image, state, name, worktree, expires, created, port, user, database, tag] =
        fields[..]
    else {
        return None;
    };
    if id.is_empty() || name.is_empty() || !worktree.starts_with('/') {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    let label_expires: u64 = expires.parse().ok()?;
    let expires = renewed(id).unwrap_or(label_expires);
    Some(Base {
        name: name.to_owned(),
        container: container.to_owned(),
        id: id.to_owned(),
        worktree: PathBuf::from(worktree),
        url: format!("postgresql://{user}@127.0.0.1:{port}/{database}"),
        host: "127.0.0.1",
        port,
        user: user.to_owned(),
        database: database.to_owned(),
        image: if tag.is_empty() { image } else { tag }.to_owned(),
        ready_after: None,
        reused: false,
        running: state == "running",
        created: created.parse().ok()?,
        expires,
    })
}

/// kit's folder of the bases' locks and renewals: `<state>/scratch`.
fn state() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = tests::isolated_state() {
        return Ok(dir);
    }
    Ok(state_dir()?.join("scratch"))
}

/// The file that holds a base's renewed end: `<state>/scratch/ID`.
fn renewal(id: &str) -> Result<PathBuf> {
    Ok(state()?.join(id))
}

/// The end a renewal set for the container `id`.
fn renewed(id: &str) -> Option<u64> {
    fs::read_to_string(renewal(id).ok()?).ok()?.trim().parse().ok()
}

/// Sets the end of the container `id` to `expires`.
fn renew(id: &str, expires: u64) -> Result<()> {
    let path = renewal(id)?;
    let dir = path.parent().context("a renewal without a folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let (temp, mut file) = crate::img::temp_file(dir)?;
    file.write_all(expires.to_string().as_bytes())?;
    fs::rename(&temp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Removes the container of a listed `base` as `remove_container` does.
fn remove_base(docker: &Path, base: &Base) -> Result<()> {
    remove_container(docker, &base.id, base.port, &base.container)
}

/// The owner of the port lease of the base in the container `container`.
fn owner(container: &str) -> String {
    format!("kit db scratch {container}")
}

/// Removes the container `id` with its anonymous volumes and its renewal, then ends the lease
/// of its `port`, when the lease is still that of `container`.
fn remove_container(docker: &Path, id: &str, port: u16, container: &str) -> Result<()> {
    call(docker, &["rm", "-f", "-v", id], QUICK)?;
    if let Ok(path) = renewal(id) {
        let _ = fs::remove_file(path);
    }
    // A lease that ended, or one another server took since, needs nothing.
    let _ = slot::release_as(port, &owner(container));
    Ok(())
}

/// Lists the machine's bases and removes those whose time is up, each under its lock, a line
/// each on stderr: a base another kit command holds stays, and one docker cannot remove gets a
/// warning. Then the renewals and locks of containers that are gone, none written since the
/// listing. Returns the bases left.
fn sweep(docker: &Path) -> Result<Vec<Base>> {
    let dir = state()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let listed = SystemTime::now();
    let bases = list(docker)?;
    let ids: Vec<String> = bases.iter().map(|base| base.id.clone()).collect();
    let now = now();
    let mut kept = Vec::new();
    for mut base in bases {
        if base.expires > now {
            kept.push(base);
            continue;
        }
        let Ok(Some(_lock)) = try_lock(&dir.join(format!("{}.lock", base.container))) else {
            kept.push(base);
            continue;
        };
        // A start may have renewed it since the listing.
        if let Some(end) = renewed(&base.id).filter(|&end| end > now) {
            base.expires = end;
            kept.push(base);
            continue;
        }
        let (name, worktree) = (&base.name, base.worktree.display());
        match remove_base(docker, &base) {
            Ok(()) => eprintln!("kit: removed expired scratch db {name} of {worktree}"),
            Err(error) => eprintln!(
                "kit: warning: expired scratch db {name} of {worktree} stays: {error:#}; \
                 finish with docker rm -f -v {}",
                base.id
            ),
        }
    }
    let names: Vec<String> = kept.iter().map(|base| format!("{}.lock", base.container)).collect();
    let before = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified());
    let before = |path: &Path| before(path).is_ok_and(|modified| modified < listed);
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        // A renewal's name is a container's id, 64 hex digits.
        let id = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
        if id && !ids.iter().any(|id| *id == name) && before(&path) {
            let _ = fs::remove_file(&path);
        }
        // The lock of a base that is gone, removed only under the lock; a start, stop or land
        // touches it when it takes it.
        if name.starts_with("kit-scratch-")
            && name.ends_with(".lock")
            && !names.contains(&name.to_string())
            && let Ok(Some(_lock)) = try_lock(&path)
            && before(&path)
        {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(kept)
}

/// The base `name` of the worktree at `root` among `bases`.
fn mine(bases: Vec<Base>, root: &Path, name: &str) -> Option<Base> {
    bases.into_iter().find(|base| base.name == name && same_dir(&base.worktree, root))
}

/// The running base `name` of this worktree for `kit db query --scratch`, which reads and so
/// sweeps nothing, as `find_in` gives it.
pub fn find(ctx: &Ctx, name: &str, until: Instant) -> Result<(PathBuf, Base)> {
    find_in(ctx, name, until, list)
}

/// The running base `name` of this worktree for `sql`, after a sweep, as `find_in` gives it.
fn find_swept(ctx: &Ctx, name: &str, until: Instant) -> Result<(PathBuf, Base)> {
    find_in(ctx, name, until, sweep)
}

/// The running base `name` of this worktree among the bases `bases` gives, once its server
/// takes a session (by `until`), with docker's file. A base whose time is up counts as gone;
/// none exits 2.
fn find_in(
    ctx: &Ctx,
    name: &str,
    until: Instant,
    bases: fn(&Path) -> Result<Vec<Base>>,
) -> Result<(PathBuf, Base)> {
    let (name, docker, root) = (checked_name(name)?, docker()?, worktree(ctx)?);
    let base = mine(bases(&docker)?, &root, name).filter(|base| base.expires > now());
    let base = base.ok_or_else(|| {
        usage(format!(
            "no scratch db {name} in {}: start one with kit db scratch start {name}",
            root.display()
        ))
    })?;
    if !base.running {
        return Err(usage(format!(
            "scratch db {name} is not running: kit db scratch start {name} replaces it"
        )));
    }
    wait_ready(&docker, &base, until)?;
    Ok((docker, base))
}

/// How a lock file is opened and locked: `slot::try_lock`, which creates it, or
/// `slot::try_lock_existing`, which does not.
type Open = fn(&Path) -> Result<Option<fs::File>>;

/// The lock at `path`, when nobody holds it, as the file now at that path: a sweep may remove
/// the file between its opening and its lock.
fn try_lock(path: &Path) -> Result<Option<fs::File>> {
    try_open(path, slot::try_lock)
}

/// The lock at `path` as `try_lock` takes it, the file opened with `open`.
fn try_open(path: &Path, open: Open) -> Result<Option<fs::File>> {
    loop {
        match open(path)? {
            Some(lock) if slot::still_at(&lock, path) => return Ok(Some(lock)),
            Some(_) => continue,
            None => return Ok(None),
        }
    }
}

/// The lock at `path`, taken by `until`, or None when another process holds it until then.
fn wait_lock(path: &Path, until: Instant) -> Result<Option<fs::File>> {
    wait_open(path, until, slot::try_lock)
}

/// The lock at `path` as `wait_lock` takes it, the file opened with `open`.
fn wait_open(path: &Path, until: Instant, open: Open) -> Result<Option<fs::File>> {
    loop {
        if let Some(lock) = try_open(path, open)? {
            return Ok(Some(lock));
        }
        if Instant::now() >= until || process::interrupted() != 0 {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Why a base's lock was not taken in time.
const BUSY: &str = "another kit db scratch command holds it";

/// The lock of the base `name` in the container `container`, which a start, a stop and a land
/// hold while they change the base and a sweep tries, taken by `until` and touched, so a sweep
/// listing from before keeps the file.
fn lock(container: &str, name: &str, until: Instant) -> Result<fs::File> {
    let dir = state()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{container}.lock"));
    let lock = wait_lock(&path, until)?.with_context(|| format!("scratch db {name}: {BUSY}"))?;
    lock.set_modified(SystemTime::now()).with_context(|| format!("touching {}", path.display()))?;
    Ok(lock)
}

/// Makes the lock file of the container `container`, or touches the one there, without taking
/// its lock: a start does it under the worktree's mark, so a land that reads the names of the
/// lock files under the mark finds it, and a sweep listing from before keeps it.
fn lock_file(container: &str) -> Result<()> {
    let dir = state()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{container}.lock"));
    fs::File::options()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|file| file.set_modified(SystemTime::now()))
        .with_context(|| format!("making {}", path.display()))
}

/// The mark of the worktree at `root`, `<state>/scratch/worktree-HASH`: a start writes it
/// before it takes a base's lock, and `kit task land` asks docker only when it is there. Only a
/// stop, a land and a start whose worktree went remove it (`forget`); a sweep leaves it.
fn mark_path(root: &Path) -> Result<PathBuf> {
    Ok(state()?.join(format!("worktree-{}", &root_hash(root)[..8])))
}

/// Writes the mark of the worktree at `root` and returns its lock, which a start holds while it
/// makes its base's lock file, `forget` while it checks that the worktree has no base, and a
/// land while it reads the names of the worktree's base locks.
fn mark(root: &Path, until: Instant) -> Result<fs::File> {
    let dir = state()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = mark_path(root)?;
    // Taking the lock creates the file.
    wait_lock(&path, until)?
        .with_context(|| format!("{}: another kit command holds it", path.display()))
}

/// The error of a start whose worktree at `root` is gone.
fn gone(name: &str, root: &Path) -> anyhow::Error {
    anyhow::anyhow!("scratch db {name}: its worktree {} is gone", root.display())
}

/// Removes the mark of the worktree at `root`, under its lock, when no other command holds a
/// lock of the worktree's bases (this one holds those in `held`, file names) and docker then
/// lists none of them, or `listed`, a listing the caller made just before, has none; otherwise
/// the mark stays and costs a later land one listing.
fn forget(docker: &Path, root: &Path, held: &[String], listed: Option<Vec<Base>>) {
    let (Ok(dir), Ok(path)) = (state(), mark_path(root)) else { return };
    // Locked without creating, so a file another command removed stays gone; a lock that fails
    // for any reason keeps the mark.
    let Ok(Some(mark)) = slot::try_lock_existing(&path) else { return };
    if !slot::still_at(&mark, &path) {
        return;
    }
    let prefix = container_name(root, "");
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        if !file.starts_with(&prefix) || !file.ends_with(".lock") || held.contains(&file) {
            continue;
        }
        // A lock file a sweep removed since the listing is free; any other error counts as held.
        let free = match slot::try_lock_existing(&entry.path()) {
            Ok(lock) => lock.is_some(),
            Err(error) => error
                .root_cause()
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound),
        };
        if !free {
            return;
        }
    }
    let bases = listed.map_or_else(|| list(docker), Ok);
    if bases.is_ok_and(|bases| !bases.iter().any(|base| same_dir(&base.worktree, root))) {
        let _ = fs::remove_file(&path);
    }
}

/// When the base goes, local: `16:40` today, else `2026-11-09 16:40`.
fn goes(expires: u64) -> String {
    let (then, today) = (crate::journal::local_time(expires), crate::journal::local_time(now()));
    if then[..10] == today[..10] { then[11..16].to_owned() } else { then[..16].to_owned() }
}

fn start(ctx: &Ctx, args: StartArgs) -> Result<()> {
    let name = checked_name(&args.name)?;
    let keep = keep_seconds(&args.keep)?;
    let user = identifier(args.user.as_deref().unwrap_or("postgres"), "--user")?;
    let database = identifier(args.database.as_deref().unwrap_or("postgres"), "--database")?;
    let config = ctx.project.as_ref().and_then(|project| project.config.db.scratch_image.clone());
    let image = args.image.clone().or(config).unwrap_or(DEFAULT_IMAGE.into());
    if image.is_empty() || image.starts_with('-') || image.contains(char::is_whitespace) {
        return Err(usage(format!("image {image:?}: not an image name")));
    }
    let docker = docker()?;
    let root = worktree(ctx)?;
    let until = deadline(Duration::from_secs(args.timeout))?;
    let _signals = process::Signals::catch();
    if !root.exists() {
        return Err(gone(name, &root));
    }
    // The mark goes before the base's lock, and this start holds the mark's lock only while it
    // makes the base's lock file: a land reads the names of the lock files under the mark's
    // lock, so one that finds no mark finds no lock of this start to wait for, and one that
    // finds the mark finds this start's lock file and waits for it. The wait for the base's
    // lock goes without the mark, so a start a busy base holds up keeps no other start of the
    // worktree waiting, and a land's `forget` can take the mark meanwhile.
    let container = container_name(&root, name);
    let marked = mark(&root, until)?;
    let filed = lock_file(&container);
    drop(marked);
    let made = filed.and_then(|()| lock(&container, name, until)).and_then(|_lock| {
        make(&args, &docker, &root, name, &image, user, database, now() + keep, until)
    });
    // A start that failed once its worktree went, as a land removed it meanwhile (one that held
    // the base's lock past this start's `--timeout` among them), leaves no mark, unless the
    // worktree has another base.
    let base = made.inspect_err(|_| {
        if !root.exists() {
            forget(&docker, &root, &[], None);
        }
    })?;
    if ctx.json {
        return print_json(&base);
    }
    let how = match base.reused {
        true => "running, renewed".to_owned(),
        false => format!("ready after {:.1}s", base.ready_after.unwrap_or(0.0)),
    };
    println!(
        "scratch db: {} {how}, goes at {} (kit db scratch stop {name})",
        base.url,
        goes(base.expires)
    );
    Ok(())
}

/// The base `name` of the worktree at `root` for `start`, which holds its lock: the running one,
/// renewed until `expires`, else a new one.
#[allow(clippy::too_many_arguments, reason = "the settings of one base")]
fn make(
    args: &StartArgs,
    docker: &Path,
    root: &Path,
    name: &str,
    image: &str,
    user: &str,
    database: &str,
    expires: u64,
    until: Instant,
) -> Result<Base> {
    // The sweep passes over this base, whose lock this start holds: one whose time is up goes.
    let found = mine(sweep(docker)?, root, name);
    match found {
        Some(mut base) if base.running && !args.fresh && base.expires > now() => {
            let differs = [
                (args.image.as_deref(), base.image.as_str(), "--image"),
                (args.user.as_deref(), base.user.as_str(), "--user"),
                (args.database.as_deref(), &base.database, "--database"),
            ];
            if let Some((_, had, flag)) =
                differs.iter().find(|(want, had, _)| want.is_some_and(|want| want != *had))
            {
                return Err(usage(format!(
                    "scratch db {name} runs with {flag} {had}: give --fresh to replace it"
                )));
            }
            let begin = Instant::now();
            wait_ready(docker, &base, until)?;
            renew(&base.id, expires)?;
            if let Err(error) = slot::extend(base.port, &owner(&base.container), expires) {
                eprintln!(
                    "kit: warning: scratch db {name}: the port's lease stays as it was: {error:#}"
                );
            }
            base.expires = expires;
            base.reused = true;
            base.ready_after = Some(begin.elapsed().as_secs_f64());
            Ok(base)
        }
        found => {
            if let Some(old) = found {
                remove_base(docker, &old)?;
            }
            create(docker, root, name, image, user, database, expires, until)
        }
    }
}

/// Runs a new base's container on a port leased until `expires`, which a renewal moves, and
/// waits until its server takes connections; one that does not by `until` is removed, after its
/// last log lines on stderr, and so is one a later step fails for, or one whose worktree went
/// meanwhile. A worktree gone before the run gets no container.
#[allow(clippy::too_many_arguments, reason = "the settings of one container")]
fn create(
    docker: &Path,
    root: &Path,
    name: &str,
    image: &str,
    user: &str,
    database: &str,
    expires: u64,
    until: Instant,
) -> Result<Base> {
    let container = container_name(root, name);
    // A land that gave up waiting for this start's lock removed the worktree meanwhile.
    if !root.exists() {
        return Err(gone(name, root));
    }
    let tmpfs = data_dirs(docker, image, until)?;
    let port = slot::lease_as(&owner(&container), expires)?;
    let publish = format!("127.0.0.1:{port}:5432");
    let words = ["run", "-d", "--pull", "never", "--name", &container, "-p", &publish];
    let mut words: Vec<String> = words.into_iter().map(str::to_owned).collect();
    words.extend(labels(name, root, expires, port, user, database, image));
    // A full base fails with `No space left on device` instead of taking the machine's memory.
    for dir in tmpfs {
        words.extend(["--tmpfs".to_owned(), format!("{dir}:size={TMPFS_SIZE}")]);
    }
    let trust = "POSTGRES_HOST_AUTH_METHOD=trust".to_owned();
    for env in [trust, format!("POSTGRES_USER={user}"), format!("POSTGRES_DB={database}")] {
        words.extend(["-e".to_owned(), env]);
    }
    words.push(image.to_owned());
    let begin = Instant::now();
    let left = until.saturating_duration_since(begin).max(Duration::from_secs(1));
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let id = match call(docker, &words, left) {
        Ok(out) => out.trim().to_owned(),
        Err(error) => {
            // A docker run that failed or did not answer may still have made the container.
            let cleanup = match list(docker).map(|bases| mine(bases, root, name)) {
                Ok(Some(base)) => remove_base(docker, &base).err(),
                Ok(None) => None,
                Err(error) => Some(error),
            };
            let _ = slot::release_as(port, &owner(&container));
            return Err(match cleanup {
                None => error,
                Some(cleanup) => anyhow::anyhow!(
                    "{error:#}\nkit: warning: {container} may stay: {cleanup:#}; kit db scratch \
                     stop {name} removes it"
                ),
            });
        }
    };
    let ready = || -> Result<Base> {
        let base = list(docker)?.into_iter().find(|base| base.id == id);
        let mut base = base.with_context(|| format!("docker lists no container {id}"))?;
        if let Err(error) = wait_ready(docker, &base, until) {
            let logs = logs(docker, &id);
            if !logs.is_empty() {
                eprintln!("kit: the last log lines of {container}:");
                for line in logs {
                    eprintln!("  {line}");
                }
            }
            return Err(error);
        }
        if !root.exists() {
            return Err(gone(name, root));
        }
        base.ready_after = Some(begin.elapsed().as_secs_f64());
        Ok(base)
    };
    ready().inspect_err(|_| {
        if let Err(error) = remove_container(docker, &id, port, &container) {
            eprintln!(
                "kit: warning: {container} stays: {error:#}; finish with docker rm -f -v {id}"
            );
        }
    })
}

/// The folders of `image` that go on tmpfs, after a pull of a missing image: its volumes
/// (`/var/lib/postgresql` from PostgreSQL 18 on, `/var/lib/postgresql/data` before), else its
/// `PGDATA`. A tmpfs at exactly a volume's path keeps docker from making an anonymous volume on
/// disk, and PostgreSQL 18's image refuses a mount at the older path.
fn data_dirs(docker: &Path, image: &str, until: Instant) -> Result<Vec<String>> {
    let inspect = |docker: &Path| {
        call(docker, &["image", "inspect", "--format", "{{json .Config}}", "--", image], QUICK)
    };
    let config = match inspect(docker) {
        Ok(config) => config,
        Err(_) => {
            let left = until.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
            call(docker, &["pull", "-q", "--", image], left)?;
            inspect(docker)?
        }
    };
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        volumes: Option<std::collections::BTreeMap<String, serde_json::Value>>,
        env: Option<Vec<String>>,
    }
    let config: Config = serde_json::from_str(config.trim())
        .with_context(|| format!("reading docker's config of {image}"))?;
    let mut dirs: Vec<String> = config.volumes.unwrap_or_default().into_keys().collect();
    if dirs.is_empty() {
        let env = config.env.unwrap_or_default();
        dirs.extend(env.iter().filter_map(|pair| pair.strip_prefix("PGDATA=")).map(str::to_owned));
    }
    Ok(dirs)
}

/// The container's last 20 lines of stdout and of stderr, where the server logs.
fn logs(docker: &Path, id: &str) -> Vec<String> {
    let mut command = Process::new(docker);
    command.args(["logs", "--tail", "20", id]);
    let Ok(ran) = process::run_bounded(&mut command, QUICK) else { return Vec::new() };
    let text = [ran.out, ran.err].map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    text.iter().flat_map(|text| text.lines()).map(str::to_owned).collect()
}

/// What one try to connect found.
enum Answer {
    Ready,
    NotYet,
    /// The server said to wait, as starting up or with too many clients: its message.
    Wait(String),
    /// The server answered with something no wait changes, such as a password request or an
    /// error other than starting up.
    Refused(String),
}

/// Waits until the base's final server takes a connection over TCP on the published port: the
/// image's first-start server listens on its unix socket only, so a session through the port
/// that reaches ReadyForQuery is the final server's. Every second it checks that the container
/// still runs.
fn wait_ready(docker: &Path, base: &Base, until: Instant) -> Result<()> {
    let name = &base.name;
    for attempt in 0u64.. {
        // What the server said to wait for this time, which a timeout reports.
        let said = match connect(base.port, &base.user, &base.database) {
            Answer::Ready => return Ok(()),
            Answer::Refused(why) => {
                bail!("scratch db {name}: the server refused the session: {why}")
            }
            Answer::NotYet => None,
            Answer::Wait(why) => Some(why),
        };
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        if Instant::now() >= until {
            let why = said.map_or(String::new(), |why| format!(": {why}"));
            bail!("scratch db {name}: the server took no connection in time (--timeout){why}");
        }
        if attempt % 10 == 9 {
            let state =
                call(docker, &["inspect", "--format", "{{.State.Status}}", &base.id], QUICK)?;
            if state.trim() != "running" {
                bail!("scratch db {name}: the container is {}", state.trim());
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    unreachable!("the loop returns")
}

/// One PostgreSQL session on 127.0.0.1:`port` as `user` to `database`, ended at ReadyForQuery.
fn connect(port: u16, user: &str, database: &str) -> Answer {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(1)) else {
        return Answer::NotYet;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    // The startup message: protocol 3.0, then key and value pairs, each ending in NUL.
    let mut body = 196_608u32.to_be_bytes().to_vec();
    for part in ["user", user, "database", database] {
        body.extend(part.as_bytes());
        body.push(0);
    }
    body.push(0);
    let mut message = ((body.len() + 4) as u32).to_be_bytes().to_vec();
    message.extend(body);
    if stream.write_all(&message).is_err() {
        return Answer::NotYet;
    }
    loop {
        let mut head = [0u8; 5];
        if stream.read_exact(&mut head).is_err() {
            return Answer::NotYet;
        }
        let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if !(4..=1 << 20).contains(&length) {
            return Answer::NotYet;
        }
        let mut body = vec![0; length - 4];
        if stream.read_exact(&mut body).is_err() {
            return Answer::NotYet;
        }
        match head[0] {
            b'Z' => {
                let _ = stream.write_all(&[b'X', 0, 0, 0, 4]);
                return Answer::Ready;
            }
            // Only `the database system is starting up` (57P03) and `too many clients` (53300)
            // pass with time; any other error, such as a database the SQL dropped, stays.
            b'E' => {
                let field = |kind: u8| {
                    let field = body.split(|&byte| byte == 0).find(|f| f.first() == Some(&kind));
                    field.map(|field| String::from_utf8_lossy(&field[1..]).into_owned())
                };
                let why = field(b'M').unwrap_or_else(|| "an error".into());
                if matches!(field(b'C').as_deref(), Some("57P03" | "53300")) {
                    return Answer::Wait(why);
                }
                return Answer::Refused(why);
            }
            b'R' if body.get(..4) != Some(&[0, 0, 0, 0]) => {
                return Answer::Refused("it asks for a password".into());
            }
            _ => {}
        }
    }
}

fn sql(ctx: &Ctx, args: SqlArgs) -> Result<()> {
    let input = match (&args.sql, &args.file) {
        (Some(sql), _) => {
            // A file of kit's, gone from the folder once open, which psql reads as its stdin.
            let (path, mut file) = crate::img::temp_file(&std::env::temp_dir())?;
            let reader = fs::File::open(&path);
            fs::remove_file(&path)?;
            file.write_all(sql.as_bytes())?;
            reader.with_context(|| format!("reading {}", path.display()))?
        }
        (None, Some(file)) => {
            fs::File::open(file).map_err(|error| usage(format!("{}: {error}", file.display())))?
        }
        (None, None) => unreachable!("clap requires --sql or --file"),
    };
    // One --timeout for the wait for the server and the run.
    let end = deadline(Duration::from_secs(args.timeout))?;
    let signals = process::Signals::catch();
    let name = args.name.as_str();
    let (docker, base) = find_swept(ctx, name, end)?;
    let seconds = super::seconds_left(end).to_string();
    let words = ["docker", "exec", "-i", &base.id, "timeout", "-s", "INT", "-k", "2", &seconds];
    let words = words.into_iter().chain(["psql", "-X", "-w", "-v", "ON_ERROR_STOP=1"]);
    let words = words.chain(["-U", &base.user, "-d", &base.database]);
    let all: Vec<String> = words.map(str::to_owned).collect();
    let psql = super::Psql {
        file: &docker,
        all: &all,
        input: Stdio::from(input),
        out: args.out.as_deref(),
        stem: format!("scratch-{name}-{}", stamp(false)),
        prefix: super::PREFIX,
        stop: Stop::Prompt,
        until: end + Duration::from_secs(super::REMOTE_GRACE),
        end,
        remote: true,
        lines: args.lines,
    };
    let ran = psql.run(ctx, signals)?;
    if ctx.json {
        #[derive(Serialize)]
        struct Sql<'a> {
            name: &'a str,
            container: &'a str,
            url: &'a str,
            #[serde(flatten)]
            ran: &'a super::Ran,
        }
        let (container, url) = (&base.container, &base.url);
        print_json(&Sql { name, container, url, ran: &ran })?;
    } else {
        ran.print(&format!("scratch db {name}"), args.timeout);
    }
    match (ran.status, ran.exit) {
        _ if ran.timed_out => bail!("{name}: psql stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
        (_, Some(code)) => bail!("{name}: psql exited with {code}"),
        (Some(status), None) => bail!("{name}: docker {}", signalled(status)),
        (None, None) => unreachable!("a run without a status timed out"),
    }
}

fn ls(ctx: &Ctx) -> Result<()> {
    // A read: an expired base shows as such and goes at the next start, sql or stop.
    let bases = list(&docker()?)?;
    if ctx.json {
        return print_json(&bases);
    }
    if bases.is_empty() {
        println!("no scratch dbs");
    }
    let now = now();
    for base in &bases {
        let state = if base.running { String::new() } else { " (not running)".into() };
        let goes = match base.expires > now {
            true => format!("goes at {}", goes(base.expires)),
            false => "goes: expired".to_owned(),
        };
        println!(
            "{} {} {} age {}, {goes}{state}",
            base.name,
            base.worktree.display(),
            base.url,
            crate::dev::age(now.saturating_sub(base.created)),
        );
    }
    Ok(())
}

fn stop(ctx: &Ctx, args: StopArgs) -> Result<()> {
    let name = checked_name(&args.name)?;
    let docker = docker()?;
    let root = worktree(ctx)?;
    let until = deadline(Duration::from_secs(args.timeout))?;
    let _signals = process::Signals::catch();
    let container = container_name(&root, name);
    let file = format!("{container}.lock");
    let none = || {
        if ctx.json {
            return print_json(&serde_json::json!({ "name": name, "removed": false }));
        }
        println!("no scratch db {name} in {}", root.display());
        Ok(())
    };
    // A name with no lock file and no container, such as a mistyped one, has no base: this stop
    // says so and makes no lock file. It only reads, so a start that comes after the reads
    // simply begins after this stop; a mark a start left goes, judged by this listing.
    if !state()?.join(&file).exists() {
        let bases = list(&docker)?;
        if !bases.iter().any(|base| base.name == name && same_dir(&base.worktree, &root)) {
            forget(&docker, &root, &[], Some(bases));
            return none();
        }
    }
    let _lock = lock(&container, name, until)?;
    let bases = sweep(&docker)?;
    let found = mine(bases, &root, name);
    if let Some(base) = &found {
        remove_base(&docker, base)?;
    }
    forget(&docker, &root, &[file], None);
    let Some(base) = found else { return none() };
    if ctx.json {
        return print_json(
            &serde_json::json!({ "name": name, "removed": true, "container": base.container }),
        );
    }
    println!("removed scratch db {name}");
    Ok(())
}

/// What `remove_under` did to one base.
pub struct Removal {
    pub name: String,
    /// The container's id, when docker listed it.
    pub id: Option<String>,
    /// Why a base stays: another command holds it, or docker's message.
    pub error: Option<String>,
}

/// How long `kit task land` waits for the starts and stops of the worktree's bases, all of
/// them together.
const LAND_WAIT: Duration = Duration::from_secs(60);

/// How long `kit task land` waits for the worktree's mark, which a start holds only while it
/// makes its base's lock file and `forget` while it lists docker.
const MARK_WAIT: Duration = Duration::from_secs(10);

/// The base locks `remove_under` took, held until it is dropped: `kit task land` drops it once
/// the worktree is gone, so a start that waited for a lock finds no worktree to make a base for.
#[derive(Default)]
pub struct Locks {
    _files: Vec<fs::File>,
}

/// Removes the scratch bases of the worktree at `path`, for `kit task land`, under their locks,
/// all taken within one `LAND_WAIT` after the mark's own `MARK_WAIT`, and returns what it did
/// with the locks it took. docker is asked only when the worktree's mark is there, which a start
/// writes before it takes a base's lock; without docker, or with a daemon that does not answer,
/// there are none.
pub fn remove_under(path: &Path) -> (Vec<Removal>, Locks) {
    let root = fs::canonicalize(path).unwrap_or(path.to_path_buf());
    let (Ok(dir), Ok(mark)) = (state(), mark_path(&root)) else {
        return (Vec::new(), Locks::default());
    };
    if !mark.exists() {
        return (Vec::new(), Locks::default());
    }
    let Some(docker) = tools::on_path("docker") else {
        return (Vec::new(), Locks::default());
    };
    let prefix = container_name(&root, "");
    // Read under the mark's lock, which a start holds while it makes its base's lock file, so
    // the lock file of every start that wrote the mark is here. The mark is opened without
    // creating it, so one a concurrent stop removed stays gone; without it the names are read
    // all the same.
    let marked = wait_open(&mark, Instant::now() + MARK_WAIT, slot::try_lock_existing);
    let names: Vec<String> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_string_lossy().into_owned();
            Some(file.strip_prefix(&prefix)?.strip_suffix(".lock")?.to_owned())
        })
        .collect();
    // `forget` takes the mark's lock.
    drop(marked);
    let until = Instant::now() + LAND_WAIT;
    let file = |name: &str| format!("{prefix}{name}.lock");
    // The locks taken, by file name.
    let mut held: Vec<(String, fs::File)> = Vec::new();
    // Touched as `lock` does, so a sweep listing from before keeps the file.
    let mut take = |name: &str| -> Result<(), String> {
        match wait_lock(&dir.join(file(name)), until) {
            Ok(Some(lock)) => {
                let _ = lock.set_modified(SystemTime::now());
                held.push((file(name), lock));
                Ok(())
            }
            Ok(None) => Err(BUSY.to_owned()),
            Err(error) => Err(format!("{error:#}")),
        }
    };
    let mut busy = Vec::new();
    for name in &names {
        if let Err(error) = take(name) {
            busy.push((name.clone(), error));
        }
    }
    let mut removals = Vec::new();
    if let Ok(bases) = list(&docker) {
        for base in bases.into_iter().filter(|base| same_dir(&base.worktree, &root)) {
            let id = Some(base.id.clone());
            let index = busy.iter().position(|(name, _)| *name == base.name);
            let mut error = index.map(|index| busy.remove(index).1);
            // A sweep removes the lock of a base it does not keep, so one may have none.
            if error.is_none() && !names.contains(&base.name) {
                error = take(&base.name).err();
            }
            if error.is_none() {
                error = remove_base(&docker, &base)
                    .err()
                    .map(|error| format!("{error:#}; finish with docker rm -f -v {}", base.id));
            }
            removals.push(Removal { name: base.name, id, error });
        }
        let files: Vec<String> = held.iter().map(|(file, _)| file.clone()).collect();
        forget(&docker, &root, &files, None);
    }
    // A lock another command holds keeps its base, which docker may not list yet.
    let busy = busy.into_iter().map(|(name, error)| Removal { name, id: None, error: Some(error) });
    removals.extend(busy);
    let files = held.into_iter().map(|(_, lock)| lock).collect();
    (removals, Locks { _files: files })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        /// The state folder and the worktree a test keeps kit's scratch bases to, so it never
        /// sees or sweeps the machine's own.
        static ISOLATED: RefCell<Option<(PathBuf, PathBuf)>> = const { RefCell::new(None) };
    }

    pub(super) fn isolated_state() -> Option<PathBuf> {
        ISOLATED.with(|isolated| isolated.borrow().as_ref().map(|(state, _)| state.clone()))
    }

    pub(super) fn isolated_root() -> Option<PathBuf> {
        ISOLATED.with(|isolated| isolated.borrow().as_ref().map(|(_, root)| root.clone()))
    }

    /// Small images a test creates containers from, when one is here: a test pulls nothing.
    const IMAGES: [&str; 3] = [DEFAULT_IMAGE, "alpine:latest", "busybox:latest"];

    /// docker for a test of the bases of one worktree, with a state folder of the test's own;
    /// the containers it made and the folder go when it is dropped.
    pub(crate) struct Docker {
        pub(crate) file: PathBuf,
        image: String,
        root: PathBuf,
        state: PathBuf,
        made: RefCell<Vec<String>>,
    }

    impl Docker {
        /// For the worktree at `root`, or None, with a line saying the test is skipped.
        pub(crate) fn new(root: &Path) -> Option<Docker> {
            let Some(file) = tools::on_path("docker") else {
                eprintln!("skipped: no docker on PATH");
                return None;
            };
            let here = |image: &&str| call(&file, &["image", "inspect", image], QUICK).is_ok();
            let Some(image) = IMAGES.into_iter().find(here) else {
                eprintln!("skipped: docker does not answer or has none of {}", IMAGES.join(", "));
                return None;
            };
            let hash = &root_hash(root)[..8];
            let state = std::env::temp_dir().join(format!("kit-scratch-state-{hash}"));
            fs::create_dir_all(&state).unwrap();
            let isolated = Some((state.clone(), root.to_path_buf()));
            ISOLATED.with(|cell| *cell.borrow_mut() = isolated);
            let (image, root, made) = (image.to_owned(), root.to_path_buf(), RefCell::default());
            Some(Docker { file, image, root, state, made })
        }

        /// A container created, not started, with `labels`, named `name`.
        pub(crate) fn created(&self, name: &str, labels: &[String]) -> String {
            let mut words = vec!["create", "--name", name];
            words.extend(labels.iter().map(String::as_str));
            words.push(&self.image);
            let id = call(&self.file, &words, QUICK).unwrap().trim().to_owned();
            self.made.borrow_mut().push(id.clone());
            id
        }

        /// A base `name` marked as kit marks one, with the worktree's mark a start leaves, and
        /// no server.
        pub(crate) fn marked(&self, name: &str, expires: u64) -> String {
            let container = container_name(&self.root, name);
            let labels = labels(name, &self.root, expires, 1, "postgres", "postgres", &self.image);
            fs::write(mark_path(&self.root).unwrap(), "").unwrap();
            self.created(&container, &labels)
        }

        pub(crate) fn exists(&self, id: &str) -> bool {
            call(&self.file, &["inspect", "--format", ".", id], QUICK).is_ok()
        }
    }

    impl Drop for Docker {
        fn drop(&mut self) {
            for id in self.made.borrow().iter() {
                let _ = call(&self.file, &["rm", "-f", "-v", id], QUICK);
            }
            ISOLATED.with(|cell| *cell.borrow_mut() = None);
            let _ = fs::remove_dir_all(&self.state);
        }
    }

    /// Stop and expiry remove kit's marked containers, by their labels, and leave a container
    /// with the name kit would give a base that kit did not mark.
    #[test]
    fn stop_and_expiry_remove_only_kits_bases() {
        let dir = std::env::temp_dir().join(format!("kit-scratch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let Some(docker) = Docker::new(&root) else { return };
        let live = docker.marked("live", now() + 3_600);
        let old = docker.marked("old", now() - 1);
        let foreign = docker.created(&container_name(&root, "foreign"), &[]);
        assert!(mine(list(&docker.file).unwrap(), &root, "foreign").is_none());
        let kept = sweep(&docker.file).unwrap();
        assert!(!docker.exists(&old) && docker.exists(&live) && docker.exists(&foreign));
        let base = mine(kept, &root, "live").unwrap();
        remove_base(&docker.file, &base).unwrap();
        assert!(!docker.exists(&live) && docker.exists(&foreign));
        drop(docker);
        let _ = fs::remove_dir_all(&dir);
    }

    /// land keeps the lock of each base it removed until its caller drops the locks, after the
    /// worktree is gone, so a start waiting for the lock cannot make a base in between.
    #[test]
    fn land_holds_the_bases_locks_until_dropped() {
        let dir = std::env::temp_dir().join(format!("kit-scratch-land-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let Some(docker) = Docker::new(&root) else { return };
        let id = docker.marked("db", now() + 3_600);
        let path = state().unwrap().join(format!("{}.lock", container_name(&root, "db")));
        let (removals, locks) = remove_under(&root);
        assert!(removals.iter().all(|removal| removal.error.is_none()) && !docker.exists(&id));
        assert!(try_lock(&path).unwrap().is_none());
        drop(locks);
        assert!(try_lock(&path).unwrap().is_some());
        drop(docker);
        let _ = fs::remove_dir_all(&dir);
    }
}
