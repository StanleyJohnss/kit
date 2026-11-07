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
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::Ctx;
use crate::capture::{ended, open_out, read_capped, settle, signalled};
use crate::doctor::install_hint;
use crate::output::{deadline, missing, print_json, size, usage};
use crate::process::{self, Stop};
use crate::project::{root_hash, stamp, state_dir};
use crate::run::Program;
use crate::slot::{self, now};
use crate::tools;

/// The image without `--image` or `scratch_image` in `[db]`.
pub const DEFAULT_IMAGE: &str = "postgres:18-alpine";

/// The label that marks a container as kit's scratch base; its value is the base's name.
const LABEL: &str = "kit.scratch";

/// The longest `--keep`.
const LONGEST_KEEP: u64 = 7 * 86_400;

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
                      {{.Label \"kit.user\"}}\t{{.Label \"kit.database\"}}";

/// The machine's containers that kit marked as scratch bases; a container with the label but
/// without the rest of kit's marks is not kit's and is left out.
fn list(docker: &Path) -> Result<Vec<Base>> {
    let filter = format!("label={LABEL}");
    let out =
        call(docker, &["ps", "-a", "--no-trunc", "--filter", &filter, "--format", FORMAT], QUICK)?;
    Ok(out.lines().filter_map(parse).collect())
}

/// One line of `list`'s output.
fn parse(line: &str) -> Option<Base> {
    let fields: Vec<&str> = line.split('\t').collect();
    let [id, container, image, state, name, worktree, expires, created, port, user, database] =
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
        image: image.to_owned(),
        ready_after: None,
        reused: false,
        running: state == "running",
        created: created.parse().ok()?,
        expires,
    })
}

/// The file that holds a base's renewed end: `<state>/scratch/ID`.
fn renewal(id: &str) -> Result<PathBuf> {
    Ok(state_dir()?.join("scratch").join(id))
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

/// Removes `base`'s container, by its id, with its anonymous volumes, and its renewal.
fn remove(docker: &Path, base: &Base) -> Result<()> {
    call(docker, &["rm", "-f", "-v", &base.id], QUICK)?;
    if let Ok(path) = renewal(&base.id) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

/// Removes the bases whose time is up, a line each on stderr, and the renewals of containers
/// that are gone; returns the rest.
fn sweep(docker: &Path, bases: Vec<Base>) -> Result<Vec<Base>> {
    let now = now();
    let mut kept = Vec::new();
    for base in bases {
        if base.expires > now {
            kept.push(base);
            continue;
        }
        remove(docker, &base)?;
        eprintln!("kit: removed expired scratch db {} of {}", base.name, base.worktree.display());
    }
    if let Ok(dir) = state_dir().map(|dir| dir.join("scratch")) {
        let ids: Vec<&str> = kept.iter().map(|base| base.id.as_str()).collect();
        let names: Vec<String> =
            kept.iter().map(|base| format!("{}.lock", base.container)).collect();
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            // A renewal's name is a container's id, 64 hex digits.
            let id = name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
            if id && !ids.contains(&name.as_ref()) {
                let _ = fs::remove_file(&path);
            }
            // The lock of a base that is gone, removed only under the lock, which no start holds.
            if name.starts_with("kit-scratch-")
                && name.ends_with(".lock")
                && !names.contains(&name.to_string())
                && let Ok(Some(lock)) = slot::try_lock(&path)
                && slot::still_at(&lock, &path)
            {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(kept)
}

/// The base `name` of the worktree at `root` among `bases`.
fn mine(bases: Vec<Base>, root: &Path, name: &str) -> Option<Base> {
    bases.into_iter().find(|base| base.name == name && same_dir(&base.worktree, root))
}

/// The base `name` of this worktree for `kit db query --scratch` and `sql`, after the sweep of
/// expired ones, or exit 2.
pub fn find(ctx: &Ctx, name: &str) -> Result<Base> {
    let docker = docker()?;
    let root = worktree(ctx)?;
    let name = checked_name(name)?;
    let base = mine(sweep(&docker, list(&docker)?)?, &root, name);
    let base = base.ok_or_else(|| {
        usage(format!(
            "no scratch db {name} in {}: start one with kit db scratch start {name}",
            root.display()
        ))
    })?;
    if !base.running {
        return Err(usage(format!(
            "scratch db {name} is not running: kit db scratch start --fresh {name}"
        )));
    }
    Ok(base)
}

/// The lock that keeps two starts of one base from racing, taken until `until`.
fn lock(root: &Path, name: &str, until: Instant) -> Result<fs::File> {
    let dir = state_dir()?.join("scratch");
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{}.lock", container_name(root, name)));
    loop {
        // A sweep may remove the file between its opening and its lock: then it takes another.
        match slot::try_lock(&path)? {
            Some(lock) if slot::still_at(&lock, &path) => return Ok(lock),
            Some(_) => continue,
            None => {}
        }
        if Instant::now() >= until || process::interrupted() != 0 {
            bail!("scratch db {name}: another kit db scratch start holds it");
        }
        thread::sleep(Duration::from_millis(100));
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
    let _lock = lock(&root, name, until)?;
    let expires = now() + keep;
    let found = mine(sweep(&docker, list(&docker)?)?, &root, name);
    let base = match found {
        Some(mut base) if base.running && !args.fresh => {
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
            wait_ready(&docker, &base, until)?;
            renew(&base.id, expires)?;
            base.expires = expires;
            base.reused = true;
            base.ready_after = Some(begin.elapsed().as_secs_f64());
            base
        }
        found => {
            if let Some(old) = found {
                remove(&docker, &old)?;
            }
            create(&docker, &root, name, &image, user, database, expires, until)?
        }
    };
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

/// Runs a new base's container and waits until its server takes connections; one that does not
/// by `until` is removed, after its last log lines on stderr.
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
    let tmpfs = data_dirs(docker, image, until)?;
    // The port's lock is held until docker publishes it, after which no free-port check passes.
    let (port, _slot) = slot::port()?;
    let container = container_name(root, name);
    let publish = format!("127.0.0.1:{port}:5432");
    let words = ["run", "-d", "--pull", "never", "--name", &container, "-p", &publish];
    let mut words: Vec<String> = words.into_iter().map(str::to_owned).collect();
    words.extend(labels(name, root, expires, port, user, database));
    for dir in tmpfs {
        words.extend(["--tmpfs".to_owned(), dir]);
    }
    let trust = "POSTGRES_HOST_AUTH_METHOD=trust".to_owned();
    for env in [trust, format!("POSTGRES_USER={user}"), format!("POSTGRES_DB={database}")] {
        words.extend(["-e".to_owned(), env]);
    }
    words.push(image.to_owned());
    let begin = Instant::now();
    let left = until.saturating_duration_since(begin).max(Duration::from_secs(1));
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let ran = call(docker, &words, left);
    // A docker run that failed or did not answer may still have made the container.
    let base = mine(list(docker)?, root, name);
    let mut base = match (ran, base) {
        (Ok(_), Some(base)) => base,
        (ran, base) => {
            if let Some(base) = base {
                remove(docker, &base)?;
            }
            ran?;
            bail!("docker run made no container {container}");
        }
    };
    if let Err(error) = wait_ready(docker, &base, until) {
        let logs = logs(docker, &base.id);
        if !logs.is_empty() {
            eprintln!("kit: the last log lines of {container}:");
            for line in logs {
                eprintln!("  {line}");
            }
        }
        remove(docker, &base)?;
        return Err(error);
    }
    base.ready_after = Some(begin.elapsed().as_secs_f64());
    Ok(base)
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
    /// The server answered with something no wait changes, such as a password request.
    Refused(String),
}

/// Waits until the base's final server takes a connection over TCP on the published port: the
/// image's first-start server listens on its unix socket only, so a session through the port
/// that reaches ReadyForQuery is the final server's. Every second it checks that the container
/// still runs.
fn wait_ready(docker: &Path, base: &Base, until: Instant) -> Result<()> {
    let name = &base.name;
    for attempt in 0u64.. {
        match connect(base.port, &base.user, &base.database) {
            Answer::Ready => return Ok(()),
            Answer::Refused(why) => bail!("scratch db {name}: the server refused kit: {why}"),
            Answer::NotYet => {}
        }
        if process::interrupted() != 0 {
            bail!("interrupted");
        }
        if Instant::now() >= until {
            bail!("scratch db {name}: the server took no connection in time (--timeout)");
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
            // An error, such as `the database system is starting up`.
            b'E' => return Answer::NotYet,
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
    let docker = docker()?;
    let name = checked_name(&args.name)?;
    let base = find(ctx, name)?;
    let stop_at = deadline(Duration::from_secs(args.timeout + super::REMOTE_GRACE))?;
    let seconds = args.timeout.to_string();
    let words = ["docker", "exec", "-i", &base.id, "timeout", "-s", "INT", "-k", "2", &seconds];
    let words = words.into_iter().chain(["psql", "-X", "-w", "-v", "ON_ERROR_STOP=1"]);
    let words = words.chain(["-U", &base.user, "-d", &base.database]);
    let all: Vec<String> = words.map(str::to_owned).collect();
    let cwd = std::env::current_dir().context("reading the current directory")?;
    let signals = process::Signals::catch();
    let stem = format!("scratch-{name}-{}", stamp(false));
    let (path, log, unstarted) = open_out(ctx.project.as_ref(), args.out.as_deref(), "db", &stem)?;
    process::stop_orphans(super::PREFIX)?;
    if process::interrupted() != 0 {
        bail!("interrupted");
    }
    let mut command = Process::new(&docker);
    command.args(&all[1..]).stdin(Stdio::from(input)).stdout(log.try_clone()?).stderr(log);
    let runner =
        Program { file: &docker, words: &all, cwd: &cwd, log: &path, prefix: super::PREFIX };
    let mut child = runner.start(&mut command)?;
    unstarted.keep();
    let (finished, forgotten) = runner.watch(&mut child, stop_at, Stop::Prompt)?;
    let (status, took) = settle(&path, signals, finished)?;
    forgotten?;
    let capped = read_capped(&path, args.lines, None, false)?;
    let exit = status.and_then(|status| status.code());
    // `timeout` in the container exits 124, busybox's passes psql's exit on: a failure at the
    // limit counts.
    let at_limit = took >= args.timeout as f64;
    let timed_out = status.is_none() || exit == Some(124) || (exit != Some(0) && at_limit);
    let bytes = fs::metadata(&path).map_or(0, |meta| meta.len());
    if ctx.json {
        print_json(&serde_json::json!({
            "name": name,
            "container": base.container,
            "url": base.url,
            "exit": exit,
            "timed_out": timed_out,
            "seconds": took,
            "output": path,
            "lines": capped.lines,
            "bytes": bytes,
            "shown": capped.shown(),
        }))?;
    } else {
        for line in capped.shown() {
            println!("{line}");
        }
        let ended = if timed_out {
            format!("stopped after {}s", args.timeout)
        } else {
            ended(status, took, args.timeout)
        };
        println!(
            "scratch db {name} {ended}: {} lines, {} in {}",
            capped.lines,
            size(bytes),
            path.display()
        );
    }
    match (status, exit) {
        _ if timed_out => bail!("{name}: psql stopped after {}s", args.timeout),
        (_, Some(0)) => Ok(()),
        (_, Some(code)) => bail!("{name}: psql exited with {code}"),
        (Some(status), None) => bail!("{name}: docker {}", signalled(status)),
        (None, None) => unreachable!("a run without a status timed out"),
    }
}

fn ls(ctx: &Ctx) -> Result<()> {
    let docker = docker()?;
    let bases = sweep(&docker, list(&docker)?)?;
    if ctx.json {
        return print_json(&bases);
    }
    if bases.is_empty() {
        println!("no scratch dbs");
    }
    let now = now();
    for base in &bases {
        let state = if base.running { String::new() } else { " (not running)".into() };
        println!(
            "{} {} {} age {}, goes at {}{state}",
            base.name,
            base.worktree.display(),
            base.url,
            crate::dev::age(now.saturating_sub(base.created)),
            goes(base.expires)
        );
    }
    Ok(())
}

fn stop(ctx: &Ctx, args: StopArgs) -> Result<()> {
    let name = checked_name(&args.name)?;
    let docker = docker()?;
    let root = worktree(ctx)?;
    let bases = sweep(&docker, list(&docker)?)?;
    let Some(base) = mine(bases, &root, name) else {
        if ctx.json {
            return print_json(&serde_json::json!({ "name": name, "removed": false }));
        }
        println!("no scratch db {name} in {}", root.display());
        return Ok(());
    };
    remove(&docker, &base)?;
    if ctx.json {
        return print_json(
            &serde_json::json!({ "name": name, "removed": true, "container": base.container }),
        );
    }
    println!("removed scratch db {name}");
    Ok(())
}

/// Removes the scratch bases of the worktree at `path`, for `kit task land`: each base's name and
/// whether it went. Without docker, or with a daemon that does not answer, there are none.
pub fn remove_under(path: &Path) -> Vec<(String, Result<(), String>)> {
    let Some(docker) = tools::on_path("docker") else { return Vec::new() };
    let Ok(bases) = list(&docker) else { return Vec::new() };
    let bases = bases.into_iter().filter(|base| same_dir(&base.worktree, path));
    bases
        .map(|base| (base.name.clone(), remove(&docker, &base).map_err(|error| error.to_string())))
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// docker and a local image to create containers from, or None, with a line saying the test
    /// is skipped.
    fn docker_and_image() -> Option<(PathBuf, String)> {
        let Some(docker) = tools::on_path("docker") else {
            eprintln!("skipped: no docker on PATH");
            return None;
        };
        let images = call(&docker, &["image", "ls", "--format", "{{.ID}}"], QUICK);
        let Some(image) = images.ok().and_then(|out| out.lines().next().map(str::to_owned)) else {
            eprintln!("skipped: docker does not answer or has no image");
            return None;
        };
        Some((docker, image))
    }

    /// A container created, not started, with `labels`, named `name`.
    pub(crate) fn created(docker: &Path, image: &str, name: &str, labels: &[String]) -> String {
        let mut words = vec!["create", "--name", name];
        words.extend(labels.iter().map(String::as_str));
        words.push(image);
        call(docker, &words, QUICK).unwrap().trim().to_owned()
    }

    pub(crate) fn exists(docker: &Path, id: &str) -> bool {
        call(docker, &["inspect", "--format", ".", id], QUICK).is_ok()
    }

    /// A base marked as kit marks one, created from a local image, without a server.
    pub(crate) fn marked(
        root: &Path,
        name: &str,
        expires: u64,
    ) -> Option<(PathBuf, String, String)> {
        let (docker, image) = docker_and_image()?;
        let labels = labels(name, root, expires, 1, "postgres", "postgres");
        let id = created(&docker, &image, &container_name(root, name), &labels);
        Some((docker, image, id))
    }

    /// Stop and expiry remove kit's marked containers, by their labels, and leave a container
    /// with the name kit would give a base that kit did not mark.
    #[test]
    fn stop_and_expiry_remove_only_kits_bases() {
        let dir = std::env::temp_dir().join(format!("kit-scratch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let root = fs::canonicalize(&dir).unwrap();
        let Some((docker, image, live)) = marked(&root, "live", now() + 3_600) else { return };
        let (_, _, old) = marked(&root, "old", now() - 1).unwrap();
        let foreign = created(&docker, &image, &container_name(&root, "foreign"), &[]);
        let bases = list(&docker).unwrap();
        assert!(mine(bases.clone(), &root, "foreign").is_none());
        let kept = sweep(&docker, bases).unwrap();
        assert!(!exists(&docker, &old) && exists(&docker, &live) && exists(&docker, &foreign));
        let base = mine(kept, &root, "live").unwrap();
        remove(&docker, &base).unwrap();
        assert!(!exists(&docker, &live) && exists(&docker, &foreign));
        call(&docker, &["rm", "-f", "-v", &foreign], QUICK).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
