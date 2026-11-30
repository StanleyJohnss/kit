//! `kit sessions`: searches and counts the transcripts of Claude Code and Codex. It only reads
//! them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::output::{cut, missing, print_json, usage};
use crate::project::{absolute, home};
use crate::transcripts::{self, Item, Only, Role};
use crate::{Ctx, output, shell, ssh, tools};

mod chains;
mod cost;
mod gaps;

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the transcript entries that hold a text, newest first.
    Grep(GrepArgs),
    /// Count shell commands by program and subcommand, with their errors and output size.
    Cmds(CmdsArgs),
    /// Count the scratch scripts agents wrote, by name without digits, and the commands that ran them.
    Scripts(CountArgs),
    /// Show where agents did by hand what kit does, per class, against the window before.
    Gaps(gaps::Args),
    /// Show where the limits went: tokens and weighted units per tool, with main sessions and
    /// subagents, context, tool calls, cold cache and the top sessions and agents.
    Cost(cost::Args),
    /// Rank the pairs and triples of consecutive one-call turns by tool, program and subcommand:
    /// the candidates for one command.
    Chains(chains::Args),
    /// Print one session's entries in order, the last 50 by default, or its subagents.
    Show(ShowArgs),
}

/// `--host`: the machine whose transcripts a query reads.
#[derive(clap::Args)]
pub struct Remote {
    /// Read the transcripts of this host, an alias from ~/.ssh/config, with the kit installed
    /// there.
    #[arg(long, value_name = "ALIAS")]
    host: Option<String>,
    /// Seconds before kit stops ssh, with --host.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..),
        requires = "host")]
    timeout: u64,
}

#[derive(clap::Args)]
pub struct ShowArgs {
    /// A session id or a prefix of it, a subagent's `agent-<id>` or a prefix, or a transcript's
    /// path.
    session: String,
    #[command(flatten)]
    remote: Remote,
    /// How many entries to print: the last ones, or the first ones from --from.
    #[arg(long, visible_alias = "tail", default_value_t = 50,
        value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Start at entry N or at a UTC time (2026-10-29 11:37). Ignored when --entry is set.
    #[arg(long, value_name = "N|TIME", value_parser = start)]
    from: Option<Start>,
    /// Print entry N whole.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..),
        conflicts_with = "limit")]
    entry: Option<u64>,
    /// Print only these parts [default: all].
    #[arg(long = "in", value_enum, value_delimiter = ',', value_name = "PART")]
    parts: Vec<Role>,
    /// List the session's subagents instead of its entries.
    #[arg(long, conflicts_with_all = ["limit", "from", "entry", "parts"])]
    subagents: bool,
    /// With --subagents, print each subagent's last reply under its line.
    #[arg(long = "final", requires = "subagents")]
    last: bool,
    /// Stop each reply of --final at N bytes, at a line end; 0 prints all. --json is never cut.
    #[arg(long, value_name = "N", default_value_t = 2000, requires = "last")]
    max_bytes: u64,
}

/// Where `--from` starts: an entry's number, or a UTC time as entries hold it.
#[derive(Clone)]
enum Start {
    Entry(u64),
    Time(String),
}

/// `--since`: the UTC Unix time it starts at, and the value as given, which `--host` passes on.
#[derive(Clone)]
struct Since {
    start: u64,
    value: String,
}

#[derive(clap::Args)]
pub struct CountArgs {
    /// Only the last N days (14d) or hours (12h), or since a UTC date (2026-10-20).
    #[arg(long, value_name = "WHEN", value_parser = since)]
    since: Option<Since>,
    /// How many rows to print.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    all: bool,
    #[command(flatten)]
    remote: Remote,
}

#[derive(clap::Args)]
pub struct CmdsArgs {
    #[command(flatten)]
    count: CountArgs,
    /// Count only the commands this regular expression finds, per day and project, with three
    /// examples.
    #[arg(long = "match", value_name = "REGEX", value_parser = pattern)]
    matching: Option<Regex>,
}

#[derive(clap::Args)]
pub struct GrepArgs {
    /// The text to find, literal and case-sensitive.
    pattern: String,
    /// Only the last N days (14d) or hours (12h), or since a UTC date (2026-10-20).
    #[arg(long, value_name = "WHEN", value_parser = since)]
    since: Option<Since>,
    /// Search only these parts [default: all].
    #[arg(long = "in", value_enum, value_delimiter = ',', value_name = "PART")]
    parts: Vec<Role>,
    /// How many matches to print.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    all: bool,
    #[command(flatten)]
    remote: Remote,
}

#[derive(Serialize)]
struct Match<'a> {
    time: String,
    project: String,
    session: String,
    /// The subagent whose file holds the entry, `agent-<id>`; None for a session's own file.
    agent: Option<String>,
    /// The entry's number in its file, as `show` numbers it.
    entry: Option<u64>,
    role: Role,
    tool: Option<String>,
    fragment: String,
    file: &'a Path,
    #[serde(skip)]
    key: String,
}

/// Where a copy of an entry stands among the matches: newest first, then by file, part and key,
/// so neither the order nor the copy kept of a repeated entry depends on the threads.
type Order<'a> = (Reverse<String>, &'a Path, Role, String);

/// The first `--limit` matches, and the best copy's time and file of every entry that matched,
/// which is all `grep` keeps while it reads.
struct Kept<'a> {
    best: HashMap<(Role, String), (Reverse<String>, &'a Path)>,
    top: BTreeMap<Order<'a>, Match<'a>>,
}

/// `project` is the global `--project`: a project's name, or a folder whose project kit finds.
/// A folder is named by the rule transcripts are, from the project's root or else the folder.
/// Without it the scope is the project around the current directory, or every project outside
/// one or with `--all`.
pub fn run(ctx: &Ctx, command: Command, project: Option<&Path>) -> Result<()> {
    let all = match &command {
        Command::Grep(args) => args.all,
        Command::Cmds(args) => args.count.all,
        Command::Scripts(args) => args.all,
        Command::Gaps(args) => args.all,
        Command::Cost(args) => args.all,
        Command::Chains(args) => args.all,
        // One session is named by its id, whatever project it is.
        Command::Show(_) => false,
    };
    let named = |root: &Path| -> Result<String> {
        let home = home()?.to_string_lossy().into_owned();
        Ok(transcripts::project(&root.to_string_lossy(), &home))
    };
    let name = match project {
        Some(_) if all => return Err(usage("--all and --project exclude each other")),
        Some(value) if value.is_dir() => Some(match &ctx.project {
            Some(found) => named(found.repo_root())?,
            None => named(&absolute(&env::current_dir()?.join(value)))?,
        }),
        Some(value) => Some(value.to_string_lossy().into_owned()),
        None if all => None,
        None => ctx.project.as_ref().map(|found| named(found.repo_root())).transpose()?,
    };
    let at = match &command {
        Command::Grep(args) => &args.remote,
        Command::Cmds(args) => &args.count.remote,
        Command::Scripts(args) => &args.remote,
        Command::Gaps(args) => &args.remote,
        Command::Cost(args) => &args.remote,
        Command::Chains(args) => &args.remote,
        Command::Show(args) => &args.remote,
    };
    if let Some(host) = &at.host {
        return remote(ctx, host, at.timeout, &command, name.as_deref());
    }
    let scope = Scope(name.map(|project| Only { project, found: AtomicBool::new(false) }));
    match command {
        Command::Grep(args) => grep(ctx, args, &scope),
        Command::Cmds(args) => cmds(ctx, args, &scope),
        Command::Scripts(args) => scripts(ctx, args, &scope),
        Command::Gaps(args) => gaps::run(ctx, args, &scope),
        Command::Cost(args) => cost::run(ctx, args, &scope),
        Command::Chains(args) => chains::run(ctx, args, &scope),
        Command::Show(args) => show(ctx, args),
    }
}

/// `--host`: runs the same query with the kit installed on `host` over ssh, as `kit ssh` runs
/// its reads, for up to `timeout` seconds, and prints all of its output. The scope goes as
/// `--project NAME` or `--all`, since that kit starts in the home folder. A host without kit
/// exits 3.
fn remote(
    ctx: &Ctx,
    host: &str,
    timeout: u64,
    command: &Command,
    project: Option<&str>,
) -> Result<()> {
    if !ssh::host_name(host) {
        return Err(usage(format!("--host {host:?}: not a host")));
    }
    let ssh = tools::on_path("ssh").ok_or_else(|| missing("ssh is not on PATH"))?;
    let words = remote_words(ctx.json, command, project);
    let words = words.iter().map(|word| shell::quote(word)).collect::<Vec<_>>().join(" ");
    // A login over ssh may leave ~/.cargo/bin, where cargo installs kit, off PATH. `sh -c`, as
    // the login shell may be another.
    let script = format!(
        "PATH=\"$PATH:$HOME/.cargo/bin\"; command -v kit >/dev/null 2>&1 || exit 127; \
         exec kit {words}"
    );
    let script = format!("sh -c {}", shell::quote(&script));
    let null = ssh::Input::Null;
    let answer = ssh::call(&ssh, host, host, &script, null, false, true, timeout, "")?;
    // --field narrows the whole JSON of the other kit here, as print_json does a local one,
    // whatever it exited with; a failed kit that printed no JSON passes its output on as is.
    let parsed = match output::has_fields() {
        true => Some(serde_json::from_slice::<Value>(&answer.stdout)),
        false => None,
    };
    let cut =
        matches!(command, Command::Show(args) if args.last && args.max_bytes > 0) && !ctx.json;
    match &parsed {
        Some(Ok(value)) => print_json(value)?,
        _ if cut => io::stdout().write_all(&with_host(&answer.stdout, host))?,
        _ => io::stdout().write_all(&answer.stdout)?,
    }
    for line in String::from_utf8_lossy(&answer.stderr).lines() {
        crate::journal::eprint_foreign(line);
    }
    if answer.code == 0
        && let Some(Err(error)) = parsed
    {
        return Err(error).with_context(|| format!("{host}: kit sessions printed no JSON"));
    }
    match answer.code {
        0 => Ok(()),
        127 => Err(missing(format!("{host}: kit is not installed there"))),
        255 => Err(answer.refusal.error(host).unwrap_or_else(|| {
            anyhow::anyhow!("{host}: ssh exited with 255: no connection or login")
        })),
        2 => Err(usage(format!("{host}: kit sessions exited with 2"))),
        3 => Err(missing(format!("{host}: kit sessions exited with 3"))),
        code => bail!("{host}: kit sessions exited with {code}"),
    }
}

/// The other kit's `--subagents --final` output with `--host HOST` added to each cut line's
/// call (`… 9486 bytes cut: kit sessions show agent-ID --entry 59`), so the call reads the same
/// host. Reply lines are indented two spaces while a real cut hint starts at column 0, so a
/// reply's own line is never rewritten; non-UTF-8 bytes pass through untouched.
fn with_host(stdout: &[u8], host: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(stdout.len());
    let mut current_agent: Option<String> = None;
    for line in stdout.split_inclusive(|&byte| byte == b'\n') {
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        let tail = &line[body.len()..];
        let is_hint = is_cut_hint(body, current_agent.as_deref());
        if is_hint {
            current_agent = None;
        } else if !body.starts_with(b"  ") {
            current_agent = subagent_header_id(body).map(str::to_owned);
        }
        out.extend_from_slice(body);
        if is_hint {
            out.extend_from_slice(b" --host ");
            out.extend_from_slice(host.as_bytes());
        }
        out.extend_from_slice(tail);
    }
    out
}

/// The subagent id on a `{id} {kind} {entries} entries "..."` line, if `body` is one.
fn subagent_header_id(body: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(body).ok()?;
    let (id, rest) = text.split_once(' ')?;
    if id.is_empty() || id == "session" || !rest.contains(" entries \"") {
        return None;
    }
    Some(id)
}

/// Whether `body` is a column-0 cut hint produced by `print_reply` for the current subagent.
fn is_cut_hint(body: &[u8], current_agent: Option<&str>) -> bool {
    let Some(expected) = current_agent else { return false };
    let Ok(text) = std::str::from_utf8(body) else { return false };
    let Some(rest) = text.strip_prefix("… ") else { return false };
    let Some((left, rest)) = rest.split_once(" bytes cut: kit sessions show ") else {
        return false;
    };
    if !left.parse::<u64>().is_ok_and(|n| n > 0) {
        return false;
    }
    let Some((agent, n)) = rest.rsplit_once(" --entry ") else { return false };
    agent == expected && n.parse::<u64>().is_ok_and(|n| n > 0)
}

/// A part's name as `--in` takes it: `prompts`, `commands`.
fn part_name(role: &Role) -> String {
    let value = clap::ValueEnum::to_possible_value(role);
    value.map(|value| value.get_name().to_owned()).unwrap_or_default()
}

/// The arguments of the other machine's kit: the query as parsed here, with the scope.
fn remote_words(json: bool, command: &Command, project: Option<&str>) -> Vec<String> {
    let mut words = Vec::new();
    if json {
        words.push("--json".to_owned());
    }
    words.push("sessions".to_owned());
    let since = |words: &mut Vec<String>, since: &Option<Since>| {
        words.extend(since.iter().map(|since| format!("--since={}", since.value)));
    };
    let parts = |words: &mut Vec<String>, parts: &[Role]| {
        let names = parts.iter().map(part_name).collect::<Vec<_>>();
        if !names.is_empty() {
            words.push(format!("--in={}", names.join(",")));
        }
    };
    let scope = |words: &mut Vec<String>| match project {
        Some(name) => words.push(format!("--project={name}")),
        None => words.push("--all".to_owned()),
    };
    match command {
        Command::Grep(args) => {
            words.push("grep".to_owned());
            since(&mut words, &args.since);
            parts(&mut words, &args.parts);
            words.push(format!("--limit={}", args.limit));
            scope(&mut words);
            words.extend(["--".to_owned(), args.pattern.clone()]);
        }
        Command::Cmds(args) => {
            words.push("cmds".to_owned());
            since(&mut words, &args.count.since);
            words.push(format!("--limit={}", args.count.limit));
            words.extend(args.matching.iter().map(|regex| format!("--match={}", regex.as_str())));
            scope(&mut words);
        }
        Command::Scripts(args) => {
            words.push("scripts".to_owned());
            since(&mut words, &args.since);
            words.push(format!("--limit={}", args.limit));
            scope(&mut words);
        }
        Command::Gaps(args) => {
            words.push("gaps".to_owned());
            words.push(format!("--since={}", args.since.value));
            words.push(format!("--limit={}", args.limit));
            scope(&mut words);
        }
        Command::Cost(args) => {
            words.push("cost".to_owned());
            words.push(format!("--since={}", args.since.value));
            let by = clap::ValueEnum::to_possible_value(&args.by);
            words.extend(by.map(|by| format!("--by={}", by.get_name())));
            words.push(format!("--limit={}", args.limit));
            scope(&mut words);
        }
        Command::Chains(args) => {
            words.push("chains".to_owned());
            words.push(format!("--since={}", args.since.value));
            let agents = clap::ValueEnum::to_possible_value(&args.agents);
            words.extend(agents.map(|agents| format!("--agents={}", agents.get_name())));
            words.extend(args.matching.iter().map(|regex| format!("--match={}", regex.as_str())));
            words.push(format!("--limit={}", args.limit));
            scope(&mut words);
        }
        Command::Show(args) => {
            words.push("show".to_owned());
            // --limit conflicts with --entry and --subagents, and --entry takes precedence over
            // --from (omitting --from here keeps --host working against an older remote kit too).
            // --limit goes as --tail, which a kit from before --limit takes as well.
            if args.entry.is_none() && !args.subagents {
                words.push(format!("--tail={}", args.limit));
                words.extend(args.from.iter().map(|from| match from {
                    Start::Entry(n) => format!("--from={n}"),
                    Start::Time(time) => format!("--from={time}"),
                }));
            }
            words.extend(args.entry.iter().map(|n| format!("--entry={n}")));
            parts(&mut words, &args.parts);
            if args.subagents {
                words.push("--subagents".to_owned());
            }
            if args.last {
                words.push("--final".to_owned());
                words.push(format!("--max-bytes={}", args.max_bytes));
            }
            words.extend(["--".to_owned(), args.session.clone()]);
        }
    }
    words
}

/// The project whose entries are read, or every project.
struct Scope(Option<Only>);

impl Scope {
    fn only(&self) -> Option<&Only> {
        self.0.as_ref()
    }

    fn name(&self) -> Option<&str> {
        self.only().map(|only| only.project.as_str())
    }

    /// Whether the files read held an entry of the project; None for every project.
    fn seen(&self) -> Option<bool> {
        self.only().map(|only| only.found.load(Ordering::Relaxed))
    }

    /// The end of a summary line: `1390 files read, project toolkit; --all for every project`.
    fn read(&self, files: usize) -> String {
        match self.name() {
            Some(name) => format!("{files} files read, project {name}; --all for every project"),
            None => format!("{files} files read, all projects"),
        }
    }

    /// The line for no results. A project with no entry at all is another machine's, since
    /// each machine keeps only its own transcripts, or a mistyped name.
    fn none(&self, what: &str, files: usize) -> String {
        match self.name() {
            Some(name) if self.seen() == Some(false) => format!(
                "no entries of project {name} in {files} files read on this machine \
                 (transcripts are per machine; check the name)"
            ),
            _ => format!("no {what} in {}", self.read(files)),
        }
    }
}

/// Whether an item belongs to the scope and is not older than `--since`.
fn wanted(item: &Item, scope: &Scope, since: Option<u64>) -> bool {
    in_scope(item, scope) && since_of(item, since)
}

/// Whether an item belongs to the scope's project, or the scope is every project.
fn in_scope(item: &Item, scope: &Scope) -> bool {
    scope.name().is_none_or(|name| name == item.project)
}

/// Whether an item's time is known and not older than `since`, or there is no `since`.
fn since_of(item: &Item, since: Option<u64>) -> bool {
    since.is_none_or(|since| seconds(&item.time).is_some_and(|time| time >= since))
}

fn sources(since: Option<u64>) -> Result<Vec<transcripts::Source>> {
    transcripts::sources(since.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)))
}

/// A shell call's commands, the commands `--match` finds in one, a call that changes files
/// without the shell, or a call's output.
enum Piece<'a> {
    Call { key: String, source: &'a transcripts::Source, call: Call },
    Found { key: String, found: Found<'a> },
    Edit { key: String, file: &'a Path, agent: u64, time: Option<u64> },
    Result { key: String, outcome: Outcome },
}

/// What `cmds` keeps of a call's output.
#[derive(Clone, Copy, Default)]
struct Outcome {
    /// Whether its result says it failed.
    error: bool,
    /// The sheets named by kit's usage pointers that end it (see `hints`).
    hints: u64,
    /// Its size in bytes.
    bytes: usize,
    time: Option<u64>,
}

impl Outcome {
    /// Whether the call failed: its result says so, or kit printed the usage pointer of one of
    /// the call's kit commands.
    fn failed(self, kit: u64) -> bool {
        self.error || self.hints & kit != 0
    }
}

/// The line kit prints after a usage error (exit 2), `output::usage`'s pointer.
const USAGE_HINT: &str = "kit: see kit skill";

/// The bit of any kit command: the bare pointer, and `steps`', which an error about a steps
/// file prints whatever command read it.
const ANY_KIT: u64 = 1 << 63;

const _: () = assert!(crate::skill::COUNT < 63, "a sheet's bit would take ANY_KIT's");

/// The bit of a sheet, by its place among `skill::names`.
fn sheet_bit(sheet: &str) -> u64 {
    crate::skill::index(sheet).map_or(0, |at| 1 << at)
}

/// The sheets named by kit's usage pointers that end a call's output, as bits: a kit command
/// that exited 2, even when a pipe (`kit pr list | head`) hid its exit code. Kit prints the
/// pointer at column 0 as the last line of its output, so only the pointer lines after every
/// other line count, not one quoted inside a line, indented (`kit sessions show`) or followed
/// by other output. The bare and `steps` pointers, which any kit command may print, count only
/// as the very last line.
fn hints(output: &str) -> u64 {
    if !output.contains(USAGE_HINT) {
        return 0;
    }
    let mut lines = output.lines().rev().map(str::trim_end).filter(|line| !line.is_empty());
    let (mut bits, mut last) = (0, true);
    while let Some(rest) = lines.next().and_then(|line| line.strip_prefix(USAGE_HINT)) {
        bits |= match rest.strip_prefix(' ') {
            None if !rest.is_empty() => break,
            None if last => ANY_KIT,
            Some("steps") if last => ANY_KIT,
            None => 0,
            Some(rest) if rest.starts_with("NAME, one of: ") => sheet_bit("skill"),
            Some(sheet) => sheet_bit(sheet),
        };
        last = false;
    }
    bits
}

/// The bits a call's kit commands answer to (see `hints`): each one's sheet, and `ANY_KIT`.
fn kit_bits<'a>(commands: impl IntoIterator<Item = &'a shell::Simple>) -> u64 {
    commands.into_iter().fold(0, |bits, command| {
        let Some(at) = shell::program_at(&command.words) else { return bits };
        if shell::program(&command.words).is_none_or(|(program, _)| program != "kit") {
            return bits;
        }
        let args = command.words[at..].iter().map(OsString::from);
        bits | ANY_KIT | crate::skill::command_of(args).map_or(0, sheet_bit)
    })
}

/// A shell call, for `cmds` without `--match`.
struct Call {
    programs: Vec<(String, Option<String>)>,
    /// The agent that made it (see `agent_of`), the Unix time in milliseconds, and a hash of
    /// the whole call's text.
    agent: u64,
    time: Option<u64>,
    text: u64,
    /// Whether one of its commands changes files.
    edits: bool,
    /// The usage pointers its kit commands answer to (see `kit_bits`).
    kit: u64,
}

/// The commands of a shell call that `--match` finds.
struct Found<'a> {
    time: String,
    millis: Option<u64>,
    project: String,
    /// The item's session; `session_of` gives the one printed.
    session: String,
    source: &'a transcripts::Source,
    /// Each command's text the regex found and the match in it: its words joined by spaces, or
    /// its words from the program's word on.
    commands: Vec<(String, Range<usize>)>,
    /// The usage pointers the call's kit commands answer to (see `kit_bits`).
    kit: u64,
}

/// The time calls took from a call to its result, in milliseconds: the total and, over the
/// calls with a result, the median and the 90th percentile.
#[derive(Default, Serialize)]
struct Times {
    time_ms: u64,
    median_ms: Option<u64>,
    p90_ms: Option<u64>,
    #[serde(skip)]
    all: Vec<u64>,
}

impl Times {
    /// One call's time, counted `count` times: once for each of its commands.
    fn add(&mut self, millis: Option<u64>, count: u64) {
        if let Some(millis) = millis {
            self.time_ms += millis * count;
            self.all.extend((0..count).map(|_| millis));
        }
    }

    fn merge(&mut self, other: Times) {
        self.time_ms += other.time_ms;
        self.all.extend(other.all);
    }

    /// Sets the median and the 90th percentile, by nearest rank.
    fn finish(&mut self) {
        self.all.sort_unstable();
        let rank = |percent: usize| {
            let at = (self.all.len() * percent).div_ceil(100);
            self.all.get(at.saturating_sub(1)).copied()
        };
        (self.median_ms, self.p90_ms) = (rank(50), rank(90));
    }

    /// `2.1h  0.4s  3.0s`, with `-` where no call had a result.
    fn columns(&self) -> String {
        let span = |millis: Option<u64>| millis.map_or_else(|| "-".to_owned(), span);
        let total = if self.all.is_empty() { None } else { Some(self.time_ms) };
        format!("{:>7} {:>7} {:>7}", span(total), span(self.median_ms), span(self.p90_ms))
    }
}

/// A time in milliseconds to one decimal of seconds, minutes or hours.
fn span(millis: u64) -> String {
    let seconds = millis as f64 / 1000.0;
    match seconds {
        _ if seconds < 60.0 => format!("{seconds:.1}s"),
        _ if seconds < 3600.0 => format!("{:.1}m", seconds / 60.0),
        _ => format!("{:.1}h", seconds / 3600.0),
    }
}

#[derive(Serialize)]
struct Day {
    day: String,
    project: String,
    count: u64,
    errors: u64,
    #[serde(flatten)]
    times: Times,
}

#[derive(Serialize)]
struct Example {
    time: String,
    project: String,
    session: String,
    agent: Option<String>,
    entry: Option<u64>,
    command: String,
    #[serde(skip)]
    file: PathBuf,
    #[serde(skip)]
    key: String,
}

#[derive(Default, Serialize)]
struct Stats {
    command: String,
    count: u64,
    /// The units of its commands, and the part of them their outputs kept in context.
    #[serde(serialize_with = "cost::whole")]
    units: f64,
    #[serde(serialize_with = "cost::whole")]
    kept_units: f64,
    /// Some of its calls' transcripts could not be read for their units.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unread: bool,
    errors: u64,
    /// Commands of calls that repeat the agent's previous identical call with no file change
    /// between.
    repeats: u64,
    /// Output bytes of all the calls.
    bytes: u64,
    #[serde(flatten)]
    times: Times,
}

/// The `cmds` row of the calls whose commands name no program, such as a lone assignment.
const NO_PROGRAM: &str = "(no program)";

/// Claude's, Codex's and OpenCode's tools that change files without the shell.
const EDIT_TOOLS: [&str; 8] =
    ["Edit", "MultiEdit", "Write", "NotebookEdit", "apply_patch", "edit", "write", "patch"];

/// git's subcommands that change the working tree.
const GIT_EDITS: [&str; 12] = [
    "checkout",
    "switch",
    "restore",
    "merge",
    "rebase",
    "pull",
    "reset",
    "stash",
    "cherry-pick",
    "revert",
    "apply",
    "am",
];

/// Package runners that start a formatter: `npx prettier`, `pnpm exec prettier`.
const RUNNERS: [&str; 7] = ["npx", "pnpx", "bunx", "npm", "pnpm", "yarn", "bun"];

/// Whether a shell command changes files: a redirection to a file (`>`, `>>`, `&>`, a heredoc's
/// among them; not to `/dev/` or a scratch place, and not a comparison inside `[[ ]]`),
/// `kit replace`, `sed -i`, `perl -i`, `patch`, `cp` or `mv` into a file, `mv` or `rm` of one,
/// `mkdir` or `touch` of one, `tee FILE` (a file is not in `/dev/` or a scratch place), a
/// formatter that writes (`cargo fmt`, `rustfmt`, `ruff format` and `black` without `--check`
/// or `--diff`, `prettier --write` directly or through a package runner, `go fmt`,
/// `gofmt -w`), or a git subcommand that changes the working tree.
fn edits(command: &shell::Simple) -> bool {
    let program = shell::program(&command.words);
    let file = |target: &str| !target.starts_with("/dev/") && !scratch(target);
    let compares = program.as_ref().is_some_and(|(program, _)| program == "[[");
    if !compares && command.targets.iter().any(|target| file(target)) {
        return true;
    }
    let Some((program, sub)) = program else { return false };
    let words = &command.words;
    let has = |flag: &str| words.iter().any(|word| word == flag);
    let mut operands = after(words, &program).filter(|word| !word.starts_with('-'));
    // prettier's word, `prettier`, `prettier@3` or a path to it, directly or after a runner.
    let prettier = (program == "prettier" || RUNNERS.contains(&program.as_str()))
        .then(|| {
            words.iter().position(|word| {
                let name = word.rsplit('/').next().unwrap_or(word);
                name.split('@').next() == Some("prettier")
            })
        })
        .flatten();
    match (program.as_str(), sub.as_deref()) {
        ("kit", Some("replace")) | ("patch", _) | ("go", Some("fmt")) => true,
        // The last operand is the destination, unless `-t DIR` names it.
        ("cp", _) => match cp_target(words) {
            Some(dir) => file(dir),
            None => operands.last().is_some_and(|target| file(target)),
        },
        ("mv" | "rm" | "mkdir" | "touch" | "tee", _) => operands.any(|target| file(target)),
        ("cargo", Some("fmt")) | ("ruff", Some("format")) | ("black", _) => {
            !has("--check") && !has("--diff")
        }
        ("rustfmt", _) => !has("--check"),
        // A runner's own `-w` names a workspace, so only prettier's counts.
        _ if prettier.is_some() => {
            has("--write") || prettier.is_some_and(|at| words[at + 1..].iter().any(|w| w == "-w"))
        }
        ("gofmt", _) => has("-w"),
        ("git", Some(sub)) => GIT_EDITS.contains(&sub),
        ("sed" | "perl", _) => in_place(&program, words),
        _ => false,
    }
}

/// The words after the program's own word, which `shell::program` found after any `sudo`,
/// `env` or assignment.
fn after<'a>(words: &'a [String], program: &str) -> impl Iterator<Item = &'a String> {
    let at = words.iter().position(|word| word.rsplit('/').next() == Some(program));
    words.iter().skip(at.map_or(0, |at| at + 1))
}

/// The folder cp's options name as its destination: `-t DIR`, `-tDIR`, a `t` in a cluster of
/// short options (the rest of the cluster, or the next word when it ends with the `t`), or
/// `--target-directory DIR` and `--target-directory=DIR`.
fn cp_target(words: &[String]) -> Option<&str> {
    let mut words = after(words, "cp");
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if let Some(long) = word.strip_prefix("--target-directory") {
            match long.strip_prefix('=') {
                Some(dir) => return Some(dir),
                None if long.is_empty() => return words.next().map(String::as_str),
                None => continue,
            }
        }
        let Some(cluster) = word.strip_prefix('-').filter(|rest| !rest.starts_with('-')) else {
            continue;
        };
        if let Some((_, dir)) = cluster.split_once('t') {
            return if dir.is_empty() { words.next().map(String::as_str) } else { Some(dir) };
        }
    }
    None
}

/// Whether sed's or perl's options edit in place: `-i`, `-i.bak`, `-pi`, `-ni`, BSD sed's `-I`
/// or `--in-place`. An option that takes a value (sed's `-e` and `-f`, perl's `-e`, `-E` and
/// `-I`) takes the rest of its cluster, or the next word when the cluster ends with it; perl's
/// `-M`, `-m`, `-x`, `-d`, `-D`, `-C` and `-F` take only the rest of their cluster, and its `-l`
/// and `-0` take digits. GNU sed's `-l N` is read as BSD's `-l`, which takes none: a number
/// never looks like an option. Perl's options end at its first word that is not one, the
/// script's name, as sed's do not.
fn in_place(program: &str, words: &[String]) -> bool {
    let (valued, attached, editing) =
        if program == "sed" { ("ef", "", "iI") } else { ("eEI", "MmxdDCF", "i") };
    let mut words = after(words, program);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word.starts_with("--in-place") {
            return true;
        }
        let Some(cluster) = word.strip_prefix('-').filter(|rest| !rest.starts_with('-')) else {
            if program == "perl" {
                break;
            }
            continue;
        };
        let mut chars = cluster.chars();
        while let Some(c) = chars.next() {
            if editing.contains(c) {
                return true;
            }
            if attached.contains(c) {
                break;
            }
            if valued.contains(c) {
                if chars.as_str().is_empty() {
                    words.next();
                }
                break;
            }
            if program == "perl" && matches!(c, 'l' | '0') {
                chars = chars.as_str().trim_start_matches(|c: char| c.is_ascii_digit()).chars();
            }
        }
    }
    false
}

fn hashed(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// The agent behind an item, hashed: a Claude subagent's file (in `subagents/` or a
/// workflow's folder under it) or an OpenCode session, else the session's file by its id. A
/// resumed or forked session's file holds the lines it copied from the session it continues,
/// so its calls follow those and not what another resume or fork of that session did later.
fn agent_of(source: &transcripts::Source) -> u64 {
    if own_agent(source) {
        return hashed(&source.path);
    }
    hashed(session_id(&source.path))
}

/// Whether a source is one agent's alone: a Claude subagent's file or an OpenCode session,
/// whose items carry their top session's id.
fn own_agent(source: &transcripts::Source) -> bool {
    source.session.is_some() || source.path.components().any(|part| part.as_os_str() == "subagents")
}

/// A call of an agent's for `repeats`, one per file that holds a copy of it: its place (see
/// `order`), its key, a shell call's text when it has a time, and whether it changes files.
struct Step {
    agent: u64,
    place: (u64, i32),
    key: String,
    text: Option<u64>,
    edits: bool,
}

/// The calls that repeat the same agent's previous identical shell call with no file change
/// between: no call of an edit tool and no shell call that changes files. Each agent's calls go
/// by their place (see `order`), then by key, and a Codex `exec`'s patches (`{call}:patch{n}`,
/// of the same time) before the exec's commands; a call two copies of one file hold counts
/// once. A shell call without a time is left out unless it changes files.
fn repeats(steps: &[Step]) -> HashSet<&str> {
    // The length of the key of the call a patch belongs to.
    let call = |key: &str| match key.rsplit_once(":patch") {
        Some((call, n)) if n.bytes().all(|c| c.is_ascii_digit()) => call.len(),
        _ => key.len(),
    };
    let mut agents: HashMap<u64, Vec<&Step>> = HashMap::new();
    for step in steps {
        agents.entry(step.agent).or_default().push(step);
    }
    let mut repeated = HashSet::new();
    for steps in agents.values_mut() {
        steps.sort_unstable_by_key(|&step| {
            let key = step.key.as_str();
            (step.place, &key[..call(key)], step.text.is_some(), key)
        });
        let (mut change, mut last, mut seen) = (None, HashMap::new(), HashSet::new());
        let steps = steps.iter().filter(|step| seen.insert(step.key.as_str()));
        for (at, step) in steps.enumerate() {
            if let Some(text) = step.text
                && last
                    .insert(text, at)
                    .is_some_and(|before| change.is_none_or(|change| before > change))
            {
                repeated.insert(step.key.as_str());
            }
            if step.edits {
                change = Some(at);
            }
        }
    }
    repeated
}

/// Where an agent's call goes among its calls: its own time, or for a call without one the
/// time of the agent's last call before it in the same file with a place after it (1, 2, …),
/// since a file's items come in order and another file's clock says nothing of this one's. A
/// call without a time before the file's first timed call takes that call's time and a place
/// before it (…, -2, -1; the timed call is 0), as the file's other times are all we know of it.
/// A timed call with the time of calls without one before it goes after them.
/// `clocks` holds each agent's and file's last time and the count of calls without a time since;
/// a file's start is set by `lead`.
fn order<'a>(
    clocks: &mut HashMap<(u64, &'a Path), (u64, i32)>,
    at: (u64, &'a Path),
    time: Option<u64>,
) -> (u64, i32) {
    let clock = clocks.entry(at).or_default();
    *clock = match time {
        Some(time) if time == clock.0 && clock.1 > 0 => (time, clock.1 + 1),
        Some(time) => (time, 0),
        None => (clock.0, clock.1 + 1),
    };
    *clock
}

/// The start of a file's clock for `order`: the first timed time of the agent's calls in it and
/// minus the count of calls without a time before it, plus one. A file with no timed call starts
/// at zero.
fn lead<'a>(pieces: &[Piece<'a>]) -> HashMap<(u64, &'a Path), (u64, i32)> {
    // The first time, and how many calls came before it.
    let mut first: HashMap<(u64, &'a Path), (Option<u64>, i32)> = HashMap::new();
    for piece in pieces {
        let (at, time) = match piece {
            Piece::Call { source, call, .. } => ((call.agent, source.path.as_path()), call.time),
            Piece::Edit { file, agent, time, .. } => ((*agent, *file), *time),
            _ => continue,
        };
        let seen = first.entry(at).or_default();
        if seen.0.is_none() {
            match time {
                Some(_) => seen.0 = time,
                None => seen.1 += 1,
            }
        }
    }
    let starts =
        first.into_iter().filter_map(|(at, (time, before))| Some((at, (time?, -before - 1))));
    starts.collect()
}

/// A call's error, output size and time count for every command of the call, and so does a
/// repeat. A call that runs kit fails also when kit printed the usage pointer of one of its
/// kit commands. A program is split by subcommand when at least two in three of its commands
/// have one. With `--match` it counts the commands the regex finds instead, per day and project.
fn cmds(ctx: &Ctx, args: CmdsArgs, scope: &Scope) -> Result<()> {
    let CmdsArgs { count: args, matching } = args;
    let since = args.since.as_ref().map(|since| since.start);
    let sources = sources(since)?;
    let pieces = transcripts::scan(&sources, None, scope.only(), |source, item| {
        // Under `--since` a call without a time is not counted, as it may be older, but a change
        // it makes still ends the agent's repeats, as it does without `--since`.
        let unsure = since.is_some() && seconds(&item.time).is_none() && in_scope(&item, scope);
        if !unsure && !wanted(&item, scope, since) {
            return None;
        }
        let agent = agent_of(source);
        let change = |item: Item| {
            let (key, file, time) = (item.key, &source.path, millis(&item.time));
            Some(Piece::Edit { key, file, agent, time })
        };
        match item.role {
            Role::Command if item.shell && unsure => {
                let edits = shell::split(&item.text).iter().any(edits);
                if edits && matching.is_none() { change(item) } else { None }
            }
            Role::Command if item.shell => {
                let commands = shell::split(&item.text);
                if let Some(regex) = &matching {
                    // The raw words first, so `^VAR=` still finds them, then the words from the
                    // program's word on, the command `cmds` counts, so `^uv run` finds
                    // `timeout 60 uv run` and `.venv/bin/uv run` as the `uv run` row does.
                    let matches = commands.iter().filter_map(|command| {
                        let (_, from) = gaps::from_program(command)?;
                        let text = command.words.join(" ");
                        if let Some(at) = regex.find(&text).map(|found| found.range()) {
                            return Some((text, at));
                        }
                        let at = regex.find(&from)?.range();
                        Some((from, at))
                    });
                    let matches = matches.collect::<Vec<_>>();
                    return (!matches.is_empty()).then(|| Piece::Found {
                        key: item.key,
                        found: Found {
                            millis: millis(&item.time),
                            time: item.time,
                            project: item.project,
                            session: item.session,
                            source,
                            commands: matches,
                            kit: kit_bits(&commands),
                        },
                    });
                }
                let programs = commands.iter().filter_map(|command| shell::program(&command.words));
                let call = Call {
                    programs: programs.collect(),
                    agent,
                    time: millis(&item.time),
                    text: hashed(item.text.trim()),
                    edits: commands.iter().any(edits),
                    kit: kit_bits(&commands),
                };
                Some(Piece::Call { key: item.key, source, call })
            }
            Role::Command
                if item.tool.as_deref().is_some_and(|tool| EDIT_TOOLS.contains(&tool)) =>
            {
                change(item)
            }
            _ if unsure => None,
            Role::Output => Some(Piece::Result {
                key: item.key,
                outcome: Outcome {
                    error: item.error,
                    hints: hints(&item.text),
                    bytes: item.text.len(),
                    time: if item.untimed { None } else { millis(&item.time) },
                },
            }),
            _ => None,
        }
    });
    let (mut calls, mut results, mut found) = (HashMap::new(), HashMap::new(), HashMap::new());
    let mut steps = Vec::new();
    // The transcript each call was kept from, for its units.
    let mut held: HashMap<String, &transcripts::Source> = HashMap::new();
    let mut clocks = lead(&pieces);
    for piece in pieces {
        match piece {
            Piece::Call { key, source, call } => {
                let place = order(&mut clocks, (call.agent, &source.path), call.time);
                held.insert(key.clone(), source);
                if call.time.is_some() || call.edits {
                    let (agent, text, edits) =
                        (call.agent, call.time.map(|_| call.text), call.edits);
                    steps.push(Step { agent, place, key: key.clone(), text, edits });
                }
                calls.insert(key, call);
            }
            Piece::Found { key, found: call } => {
                let newer = |kept: &Found| {
                    newer_copy((&call.time, &call.source.path), (&kept.time, &kept.source.path))
                };
                if found.get(&key).is_none_or(newer) {
                    found.insert(key, call);
                }
            }
            Piece::Edit { key, file, agent, time } => {
                let place = order(&mut clocks, (agent, file), time);
                steps.push(Step { agent, place, key, text: None, edits: true });
            }
            Piece::Result { key, outcome } => {
                results.insert(key, outcome);
            }
        }
    }
    if matching.is_some() {
        return matched(ctx, &sources, &found, &results, args.limit, scope);
    }
    let repeated = repeats(&steps);
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    // Only the transcripts that held a counted call are read again for the units.
    let mut used = held.values().copied().collect::<Vec<_>>();
    used.sort_by_key(|source| std::ptr::from_ref(*source) as usize);
    used.dedup_by(|a, b| std::ptr::eq(*a, *b));
    let spent = crate::usage::spent(&used, &home);
    spent.warn();
    // A call whose commands name no program still counts, in a row of its own.
    let none = vec![(NO_PROGRAM.to_owned(), None)];
    let mut programs: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut stats: HashMap<(&str, Option<&str>), Stats> = HashMap::new();
    for (key, call) in &calls {
        let outcome = results.get(key).copied().unwrap_or_default();
        let (bytes, done, error) = (outcome.bytes, outcome.time, outcome.failed(call.kit));
        let took = done.zip(call.time).map(|(done, time)| done.saturating_sub(time));
        let repeat = repeated.contains(key.as_str());
        // A call's units are split evenly among its commands.
        let units = spent.of([key.as_str()], held[key]);
        let commands = if call.programs.is_empty() { &none } else { &call.programs };
        let units = (units, 1.0 / commands.len() as f64);
        for (program, sub) in commands {
            tally(programs.entry(program).or_default(), sub.is_some());
            let entry = stats.entry((program, sub.as_deref())).or_default();
            entry.count += 1;
            entry.errors += u64::from(error);
            entry.repeats += u64::from(repeat);
            entry.bytes += bytes as u64;
            entry.units += units.0.total() * units.1;
            entry.kept_units += units.0.kept * units.1;
            entry.unread |= units.0.unread;
            entry.times.add(took, 1);
        }
    }
    let mut rows: HashMap<String, Stats> = HashMap::new();
    for ((program, sub), found) in stats {
        let command = command_name(program, sub, programs[program]);
        let row = rows.entry(command.clone()).or_default();
        row.command = command;
        row.count += found.count;
        row.errors += found.errors;
        row.repeats += found.repeats;
        row.bytes += found.bytes;
        row.units += found.units;
        row.kept_units += found.kept_units;
        row.unread |= found.unread;
        row.times.merge(found.times);
    }
    let mut rows = rows.into_values().collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        let rank = |row: &Stats| (row.units.round() as u64, row.count);
        rank(b).cmp(&rank(a)).then_with(|| a.command.cmp(&b.command))
    });
    let total = rows.iter().map(|row| row.count).sum::<u64>();
    let (mut rows, rest) = limit(rows, args.limit);
    rows.iter_mut().for_each(|row| row.times.finish());
    if ctx.json {
        return print_json(&json!({
            "commands": rows, "calls": calls.len(), "total": total, "rest": rest,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    if rows.is_empty() {
        println!("{}", scope.none("shell commands", sources.len()));
        return Ok(());
    }
    println!(
        "{:>7} {:>8} {:>7} {:>7} {:>10} {:>7} {:>7} {:>7}  command",
        "units", "count", "errors", "repeats", "avg bytes", "time", "median", "p90"
    );
    for row in &rows {
        let share = |part: u64| part as f64 * 100.0 / row.count as f64;
        let (errors, repeats) = (share(row.errors), share(row.repeats));
        println!(
            "{:>7} {:>8} {errors:>6.1}% {repeats:>6.1}% {:>10} {}  {}",
            cost::short(row.units) + if row.unread { "?" } else { "" },
            row.count,
            row.bytes / row.count,
            row.times.columns(),
            row.command
        );
    }
    let more = if rest > 0 { format!("; {rest} more rows, raise --limit") } else { String::new() };
    println!("{total} commands in {} calls, {}{more}", calls.len(), scope.read(sources.len()));
    Ok(())
}

/// `cmds --match`: the commands found per day and project, newest day first, and the newest
/// three different commands as examples. A call's error and time count for every command of
/// the call.
fn matched(
    ctx: &Ctx,
    sources: &[transcripts::Source],
    found: &HashMap<String, Found<'_>>,
    results: &HashMap<String, Outcome>,
    rows: u64,
    scope: &Scope,
) -> Result<()> {
    let files = sources.len();
    let mut days: HashMap<(&str, &str), Day> = HashMap::new();
    for (key, call) in found {
        let outcome = results.get(key).copied().unwrap_or_default();
        let (error, done) = (outcome.failed(call.kit), outcome.time);
        let day = call.time.get(..10).unwrap_or(&call.time);
        let row = days.entry((day, &call.project)).or_insert_with(|| Day {
            day: day.to_owned(),
            project: call.project.clone(),
            count: 0,
            errors: 0,
            times: Times::default(),
        });
        let count = call.commands.len() as u64;
        row.count += count;
        row.errors += if error { count } else { 0 };
        row.times.add(done.zip(call.millis).map(|(done, time)| done.saturating_sub(time)), count);
    }
    let mut days = days.into_values().collect::<Vec<_>>();
    days.sort_by(|a, b| {
        (&b.day, b.count).cmp(&(&a.day, a.count)).then_with(|| a.project.cmp(&b.project))
    });
    let total = days.iter().map(|row| row.count).sum::<u64>();
    let mut calls = found.iter().collect::<Vec<_>>();
    calls.sort_by(|(a_key, a), (b_key, b)| (&b.time, b_key).cmp(&(&a.time, a_key)));
    let mut seen = HashSet::new();
    let commands = calls
        .iter()
        .flat_map(|(key, call)| call.commands.iter().map(move |at| (key.as_str(), call, at)));
    let examples = commands.filter(|(_, _, (text, _))| seen.insert(text.as_str())).take(3);
    let examples = examples.map(|(key, call, (text, at))| Example {
        time: call.time.clone(),
        project: call.project.clone(),
        session: session_of(call.source, call.session.clone()),
        agent: agent_name(call.source),
        entry: None,
        command: fragment(text, at.clone()),
        file: call.source.path.clone(),
        key: key.to_owned(),
    });
    let mut examples = examples.collect::<Vec<_>>();
    let wanted = examples.iter().map(|example| (&example.file, Role::Command, &example.key));
    let numbers = numbers(sources, wanted);
    for example in &mut examples {
        let id = (example.file.clone(), Role::Command, example.key.clone());
        example.entry = numbers.get(&id).copied();
    }
    let (mut days, rest) = limit(days, rows);
    days.iter_mut().for_each(|day| day.times.finish());
    if ctx.json {
        return print_json(&json!({
            "days": days, "examples": examples, "calls": found.len(), "total": total, "rest": rest,
            "project": scope.name(), "seen": scope.seen(), "read": files
        }));
    }
    if days.is_empty() {
        println!("{}", scope.none("matching commands", files));
        return Ok(());
    }
    println!(
        "{:<10} {:>7} {:>7} {:>7} {:>7} {:>7}  project",
        "day", "count", "errors", "time", "median", "p90"
    );
    for row in &days {
        let errors = row.errors as f64 * 100.0 / row.count as f64;
        let times = row.times.columns();
        println!("{} {:>7} {errors:>6.1}% {times}  {}", row.day, row.count, row.project);
    }
    for example in &examples {
        let time = example.time.get(..16).unwrap_or(&example.time).replacen('T', " ", 1);
        let at = place(&example.session, example.agent.as_deref(), example.entry);
        println!("{time} {} {at}: {}", example.project, example.command);
    }
    let more = if rest > 0 { format!("; {rest} more rows, raise --limit") } else { String::new() };
    println!("{total} commands in {} calls, {}{more}", found.len(), scope.read(files));
    Ok(())
}

/// Whether an item's copy goes before another's: of an item's copies in several files (a resumed
/// session's file copies the lines before it) the newest is kept, then the first by path. `grep`
/// orders its matches by the same rule.
fn newer_copy(copy: (&str, &Path), kept: (&str, &Path)) -> bool {
    (Reverse(copy.0), copy.1) < (Reverse(kept.0), kept.1)
}

/// Counts a command in its program's share, `(count, with_sub)`: `cmds` and `chains` count
/// every command of every shell call of the scope and time, whichever agents they print.
fn tally(share: &mut (u64, u64), sub: bool) {
    share.0 += 1;
    share.1 += u64::from(sub);
}

/// A command's row in `cmds` and its step in `chains`: `git diff` when two thirds of the
/// program's commands (`count`, `with_sub`, as `tally` counts them) have a subcommand, else
/// `git`.
fn command_name(program: &str, sub: Option<&str>, (count, with_sub): (u64, u64)) -> String {
    match sub {
        Some(sub) if with_sub * 3 >= count * 2 => format!("{program} {sub}"),
        _ => program.to_owned(),
    }
}

/// The first `limit` rows and the count of the rest.
fn limit<T>(mut rows: Vec<T>, limit: u64) -> (Vec<T>, usize) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let rest = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    (rows, rest)
}

/// A command that wrote scratch scripts, or a shell command that may run them.
struct Scratch<'a> {
    /// The agent: a subagent's file, else the session.
    scope: String,
    key: String,
    time: String,
    writes: Vec<String>,
    /// The file names of every script it writes or patches, in any folder.
    wrote: Vec<String>,
    text: Option<String>,
    /// Where it is and what it does, when it writes a script into a scratch folder.
    origin: Option<Origin<'a>>,
    /// What each of `writes` does, in the same order.
    contents: Vec<gaps::Content>,
}

/// Where a call is: its transcript, project and (for a subagent) parent session.
#[derive(Clone)]
struct Origin<'a> {
    source: &'a transcripts::Source,
    project: String,
    session: String,
}

#[derive(Default, Serialize)]
struct Group {
    name: String,
    files: u64,
    runs: u64,
    /// The newest file of the group.
    example: String,
    #[serde(skip)]
    time: String,
}

/// A scratch script one agent wrote, with the number of commands that ran it.
struct Script<'a> {
    /// Its group (see `name`).
    name: String,
    path: String,
    runs: u64,
    /// The keys of the calls that ran it, counted in `runs`.
    ran: Vec<String>,
    /// The writing call's time and key.
    time: String,
    key: String,
    origin: Option<Origin<'a>>,
    content: gaps::Content,
}

const SCRIPTS: [&str; 11] =
    [".py", ".js", ".mjs", ".cjs", ".ts", ".mts", ".sh", ".bash", ".zsh", ".rb", ".pl"];

/// What a call writes or runs of scratch scripts. `classify` tells what a script does from its
/// own text (the heredoc body, the Write content or the patch's added lines) and its path; it
/// runs only for a script the call writes into a scratch folder. The item's text and ids are
/// taken.
fn scratch_of<'a>(
    source: &'a transcripts::Source,
    item: &mut Item,
    classify: &dyn Fn(&str, &str) -> gaps::Content,
) -> Option<Scratch<'a>> {
    // The files the call writes, each with its text.
    let mut writes: Vec<(String, String)> = Vec::new();
    if let (Some(tool), Some(path)) = (item.tool.as_deref(), &item.path)
        && matches!(tool, "Write" | "write")
    {
        // The item's text is the tool's string arguments: the content and the path.
        let mut body = String::new();
        for line in item.text.lines().filter(|line| line != path) {
            body.push_str(line);
            body.push('\n');
        }
        writes.push((path.clone(), body));
    }
    let commands = if item.shell { shell::split(&item.text) } else { Vec::new() };
    // The heredoc that feeds the command, itself or through a pipe.
    let mut fed: Option<&str> = None;
    for command in &commands {
        fed = if command.heredoc { Some(&command.body) } else { fed.filter(|_| command.piped) };
        let Some(body) = fed else { continue };
        let tee = command.words.iter().skip_while(|word| *word != "tee").skip(1);
        let tee = tee.filter(|word| !word.starts_with('-'));
        let targets = command.targets.iter().filter(|_| command.heredoc);
        writes.extend(tee.chain(targets).map(|path| (path.clone(), body.to_owned())));
    }
    let mut patched = Vec::new();
    if item.shell || matches!(item.tool.as_deref(), Some("apply_patch" | "patch")) {
        // The lines of an added file, up to the next `***` header.
        let mut added: Option<usize> = None;
        for line in item.text.lines() {
            if let Some(path) = line.strip_prefix("*** Add File: ") {
                writes.push((path.trim().to_owned(), String::new()));
                added = Some(writes.len() - 1);
            } else if let Some(path) = line.strip_prefix("*** Update File: ") {
                patched.push(path.trim().to_owned());
                added = None;
            } else if line.starts_with("*** ") {
                added = None;
            } else if let Some(at) = added {
                let body = &mut writes[at].1;
                body.push_str(line.strip_prefix('+').unwrap_or(line));
                body.push('\n');
            }
        }
    }
    writes.retain(|(path, _)| SCRIPTS.iter().any(|ext| path.ends_with(ext)));
    patched.retain(|path| SCRIPTS.iter().any(|ext| path.ends_with(ext)));
    let wrote = writes.iter().map(|(path, _)| path).chain(&patched);
    let wrote = wrote.map(|path| file_name(path).to_owned()).collect();
    writes.retain(|(path, _)| scratch(path));
    let runs = item.shell && SCRIPTS.iter().any(|ext| item.text.contains(ext));
    if !runs && writes.is_empty() {
        return None;
    }
    let origin = (!writes.is_empty()).then(|| Origin {
        source,
        project: item.project.clone(),
        session: item.session.clone(),
    });
    let contents = writes.iter().map(|(path, body)| classify(body, path)).collect();
    let writes = writes.into_iter().map(|(path, _)| path).collect();
    // Claude's subagents share their session's id and have a file each, in `subagents/` or a
    // workflow's folder under it; OpenCode's child sessions carry their top one's.
    let scope = if own_agent(source) {
        source.path.to_string_lossy().into()
    } else {
        std::mem::take(&mut item.session)
    };
    Some(Scratch {
        scope,
        key: std::mem::take(&mut item.key),
        time: std::mem::take(&mut item.time),
        writes,
        wrote,
        text: runs.then(|| std::mem::take(&mut item.text)),
        origin,
        contents,
    })
}

/// The scratch scripts of the calls, once each: a file counts once per agent; its runs are the
/// agent's shell commands that name its file name, one that writes or patches a script of that
/// name only when it names it twice, and two folders' files of one name share their commands.
fn script_files(found: Vec<Scratch>) -> Vec<Script> {
    let found = one_scope(found);
    let mut commands: HashMap<&str, Vec<&Scratch>> = HashMap::new();
    let mut files: HashMap<(&str, &str), (&Scratch, usize)> = HashMap::new();
    for scratch in &found {
        if scratch.text.is_some() {
            commands.entry(&scratch.scope).or_default().push(scratch);
        }
        for (at, path) in scratch.writes.iter().enumerate() {
            let first = files.entry((&scratch.scope, path)).or_insert((scratch, at));
            if (&scratch.time, &scratch.key) < (&first.0.time, &first.0.key) {
                *first = (scratch, at);
            }
        }
    }
    let mut files = files.into_iter().collect::<Vec<_>>();
    files.sort_unstable_by_key(|(id, _)| *id);
    // The commands that ran each file name of an agent, counted once for two folders.
    let mut ran: HashMap<(&str, &str), HashSet<&str>> = HashMap::new();
    for ((scope, path), _) in &files {
        let file = file_name(path);
        let ran = ran.entry((scope, file)).or_default();
        for command in commands.get(scope).into_iter().flatten() {
            let named = mentions(command.text.as_deref().unwrap_or_default(), file);
            if named > usize::from(command.wrote.iter().any(|wrote| wrote == file)) {
                ran.insert(&command.key);
            }
        }
    }
    let mut credited = HashSet::new();
    let scripts = files.into_iter().map(|((scope, path), (writer, at))| {
        let file = file_name(path);
        let ran = if credited.insert((scope, file)) {
            ran[&(scope, file)].iter().map(|key| (*key).to_owned()).collect()
        } else {
            Vec::new()
        };
        Script {
            name: name(file),
            path: path.to_owned(),
            runs: ran.len() as u64,
            ran,
            time: writer.time.clone(),
            key: writer.key.clone(),
            origin: writer.origin.clone(),
            content: writer.contents[at].clone(),
        }
    });
    scripts.collect()
}

/// Scripts written with Write, a heredoc (`cat > F <<EOF`, `tee F <<EOF`, `cat <<EOF | tee F`)
/// or apply_patch's
/// `*** Add File:` into a scratch folder. A file counts once per agent; its runs are the
/// agent's shell commands that name its file name, one that writes or patches a script of
/// that name only when it names it twice.
fn scripts(ctx: &Ctx, args: CountArgs, scope: &Scope) -> Result<()> {
    let since = args.since.as_ref().map(|since| since.start);
    let sources = sources(since)?;
    let found = transcripts::scan(&sources, None, scope.only(), |source, mut item| {
        if !wanted(&item, scope, since) || item.role != Role::Command {
            return None;
        }
        scratch_of(source, &mut item, &|_, _| gaps::Content::default())
    });
    let mut groups: HashMap<String, Group> = HashMap::new();
    for script in script_files(found) {
        let group = groups.entry(script.name).or_default();
        group.files += 1;
        group.runs += script.runs;
        if (script.time.as_str(), script.path.as_str())
            > (group.time.as_str(), group.example.as_str())
        {
            group.time = script.time;
            group.example = script.path;
        }
    }
    let mut rows =
        groups.into_iter().map(|(name, group)| Group { name, ..group }).collect::<Vec<_>>();
    rows.sort_by(|a, b| {
        (b.files, b.runs).cmp(&(a.files, a.runs)).then_with(|| a.name.cmp(&b.name))
    });
    let (files, runs) =
        rows.iter().fold((0, 0), |(files, runs), row| (files + row.files, runs + row.runs));
    let (rows, rest) = limit(rows, args.limit);
    if ctx.json {
        return print_json(&json!({
            "scripts": rows, "files": files, "runs": runs, "rest": rest,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    if rows.is_empty() {
        println!("{}", scope.none("scratch scripts", sources.len()));
        return Ok(());
    }
    println!("{:>6} {:>6}  name  newest", "files", "runs");
    for row in &rows {
        println!("{:>6} {:>6}  {}  {}", row.files, row.runs, row.name, row.example);
    }
    let more = if rest > 0 { format!("; {rest} more names, raise --limit") } else { String::new() };
    println!("{files} scripts run {runs} times, {}{more}", scope.read(sources.len()));
    Ok(())
}

/// The calls once each, under one scope per agent. A resumed or forked session repeats earlier
/// calls under its own id, and a subagent's file can sit in two folders, so scopes that share a
/// call are one agent.
fn one_scope(found: Vec<Scratch>) -> Vec<Scratch> {
    let mut scopes: HashMap<String, usize> = HashMap::new();
    let mut parents: Vec<usize> = Vec::new();
    let mut calls: HashMap<String, (usize, Scratch)> = HashMap::new();
    fn root(parents: &mut [usize], mut at: usize) -> usize {
        while parents[at] != at {
            parents[at] = parents[parents[at]];
            at = parents[at];
        }
        at
    }
    for scratch in found {
        let next = scopes.len();
        let scope = *scopes.entry(scratch.scope.clone()).or_insert(next);
        if scope == next {
            parents.push(next);
        }
        match calls.get(&scratch.key) {
            Some(&(other, _)) => {
                let (a, b) = (root(&mut parents, scope), root(&mut parents, other));
                parents[a.max(b)] = a.min(b);
            }
            None => {
                calls.insert(scratch.key.clone(), (scope, scratch));
            }
        }
    }
    let mut names = vec![String::new(); scopes.len()];
    for (name, at) in scopes {
        names[at] = name;
    }
    let calls = calls.into_values().map(|(scope, scratch)| {
        let root = root(&mut parents, scope);
        Scratch { scope: names[root].clone(), ..scratch }
    });
    calls.collect()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether a path is in a scratch folder: `/tmp`, the Mac's temporary folders, a scratchpad,
/// a project's or worktree's `runtime/`, or a Claude job folder.
fn scratch(path: &str) -> bool {
    let mut path = path;
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let under = |marker: &str, parent: &dyn Fn(&str) -> bool| {
        path.match_indices(marker).any(|(at, _)| parent(&path[..at]))
    };
    let temporary = ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/folders/"];
    let variables = ["$TMPDIR/", "${TMPDIR}/", "$CLAUDE_JOB_DIR/", "${CLAUDE_JOB_DIR}/"];
    temporary.iter().chain(&variables).any(|start| path.starts_with(start))
        || path.starts_with("runtime/")
        || path.contains("/scratchpad/")
        || under("/runtime/", &|before| {
            let parent = before.rsplit_once('/').map_or("", |(parent, _)| parent);
            parent.ends_with("/dev") || parent.ends_with("/.claude/worktrees")
        })
        || under("/jobs/", &|before| {
            before.rsplit('/').next().is_some_and(|dir| dir.starts_with(".claude"))
        })
}

/// How many times a command names a file: not as the tail of a longer name.
fn mentions(text: &str, file: &str) -> usize {
    let part = |c: char| c.is_alphanumeric() || "_-.".contains(c);
    let matches = text.match_indices(file).filter(|&(at, _)| {
        !text[..at].ends_with(part)
            && !text[at + file.len()..].starts_with(|c: char| c.is_alphanumeric())
    });
    matches.count()
}

/// A script's group: its file name without the extension and digits, `shot-390.mjs` → `shot`.
fn name(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let name = stem.chars().filter(|c| !c.is_ascii_digit()).collect::<String>();
    let name = name.trim_matches(|c: char| "-_. ".contains(c));
    if name.is_empty() { stem.to_owned() } else { name.to_owned() }
}

fn grep(ctx: &Ctx, args: GrepArgs, scope: &Scope) -> Result<()> {
    if args.pattern.is_empty() {
        return Err(usage("the pattern is empty"));
    }
    let since = args.since.as_ref().map(|since| since.start);
    let sources = sources(since)?;
    let limit = usize::try_from(args.limit).unwrap_or(usize::MAX);
    let found = Mutex::new(Kept { best: HashMap::new(), top: BTreeMap::new() });
    let needle = Some(args.pattern.as_str());
    transcripts::scan(&sources, needle, scope.only(), |source, item| {
        if !args.parts.is_empty() && !args.parts.contains(&item.role)
            || !wanted(&item, scope, since)
        {
            return None::<()>;
        }
        let at = item.text.find(&args.pattern)?;
        let copy = (Reverse(item.time.clone()), source.path.as_path());
        let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
        let Kept { best, top } = &mut *found;
        let id = (item.role, item.key);
        match best.get_mut(&id) {
            Some(best) if *best <= copy => return None,
            Some(best) => {
                top.remove(&(best.0.clone(), best.1, id.0, id.1.clone()));
                *best = copy.clone();
            }
            None => {
                best.insert(id.clone(), copy.clone());
            }
        }
        let order = (copy.0, copy.1, id.0, id.1);
        if top.len() >= limit && top.last_key_value().is_some_and(|(last, _)| *last < order) {
            return None;
        }
        let found = Match {
            fragment: fragment(&item.text, at..at + args.pattern.len()),
            time: item.time,
            project: item.project,
            session: session_of(source, item.session),
            agent: agent_name(source),
            entry: None,
            role: item.role,
            tool: item.tool,
            file: copy.1,
            key: order.3.clone(),
        };
        top.insert(order, found);
        if top.len() > limit {
            top.pop_last();
        }
        None
    });
    let Kept { best, top } = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    let rest = best.len() - top.len();
    let mut matches = top.into_values().collect::<Vec<_>>();
    let numbers =
        numbers(&sources, matches.iter().map(|found| (found.file, found.role, &found.key)));
    for found in &mut matches {
        let id = (found.file.to_owned(), found.role, found.key.clone());
        found.entry = numbers.get(&id).copied();
    }
    if ctx.json {
        return print_json(&json!({
            "matches": matches, "rest": rest,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    for found in &matches {
        let time = found.time.get(..16).unwrap_or(&found.time).replacen('T', " ", 1);
        let at = place(&found.session, found.agent.as_deref(), found.entry);
        let role = match &found.tool {
            Some(tool) => format!("{}/{tool}", role_name(found.role)),
            None => role_name(found.role).to_owned(),
        };
        println!("{time} {} {at} {role}: {}", found.project, found.fragment);
    }
    if matches.is_empty() {
        println!("{}", scope.none("matches", sources.len()));
        return Ok(());
    }
    let more = match rest {
        0 => String::new(),
        rest => format!("; {rest} more: narrow with --since, --project or --in, or raise --limit"),
    };
    println!("{} matches in {}{more}", matches.len(), scope.read(sources.len()));
    Ok(())
}

#[derive(Serialize)]
struct Entry {
    n: u64,
    time: String,
    role: Role,
    tool: Option<String>,
    key: String,
    error: bool,
    text: String,
}

#[derive(Serialize)]
struct Subagent {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    description: String,
    entries: u64,
    prompt: String,
    file: PathBuf,
    /// With `--final`, the last reply's number and whole text; None without one.
    #[serde(rename = "final", skip_serializing_if = "Option::is_none")]
    last: Option<Option<Reply>>,
}

/// A subagent's last reply: its entry number and text.
#[derive(Serialize)]
struct Reply {
    n: u64,
    text: String,
}

/// One transcript's entries in file order, numbered from 1: the last `--limit`, `--limit` from
/// `--from`, or `--entry` whole. With `--subagents`, a Claude session's subagent files or an
/// OpenCode session's child sessions instead.
fn show(ctx: &Ctx, args: ShowArgs) -> Result<()> {
    let (source, opencode) = find(&args.session)?;
    let id = session_id(&source.path);
    // A subagent's lines hold its parent's session id.
    let agent = agent_name(&source);
    let (mut session, mut project) = (String::new(), String::new());
    let mut entries = Vec::new();
    let mut total = 0;
    let read = transcripts::each(&source, &mut |item| {
        total += 1;
        if total == 1 {
            (session, project) = (item.session.clone(), item.project.clone());
        }
        // The subagents' list needs only the count.
        if !args.subagents {
            entries.push(Entry {
                n: total,
                time: item.time,
                role: item.role,
                tool: item.tool,
                key: item.key,
                error: item.error,
                text: item.text,
            });
        }
    });
    read.with_context(|| format!("reading {}", source.path.display()))?;
    if let Some(own) = source.session.as_ref().filter(|_| session.is_empty()) {
        session = own.root().to_owned();
    }
    // An empty file: a subagent's session is the folder that holds its `subagents/`.
    if session.is_empty() {
        let dirs = source.path.ancestors().skip(1);
        let parent = dirs.skip_while(|dir| agent.is_none() || !dir.ends_with("subagents")).nth(1);
        let name = parent.and_then(Path::file_name).map(|name| name.to_string_lossy());
        session = name.map_or_else(|| id.to_owned(), |name| name.into_owned());
    }
    let file = source.path.display();
    let header = match &agent {
        Some(agent) => {
            format!("session {session}, {agent}, project {project}, {total} entries: {file}")
        }
        None => format!("session {session}, project {project}, {total} entries: {file}"),
    };
    if args.subagents {
        let subagents = subagents(&source, opencode, args.last);
        if ctx.json {
            return print_json(&json!({
                "session": session, "agent": agent, "project": project, "file": source.path,
                "total": total, "subagents": subagents
            }));
        }
        println!("{header}");
        for agent in &subagents {
            let (id, kind, entries) = (&agent.id, &agent.kind, agent.entries);
            let prompt = if agent.prompt.is_empty() { "" } else { ": " };
            let line = format!("{id} {kind} {entries} entries \"{}\"", agent.description);
            println!("{line}{prompt}{}", agent.prompt);
            match &agent.last {
                Some(Some(reply)) => print_reply(id, reply, args.max_bytes),
                Some(None) => println!("  (no reply)"),
                None => {}
            }
        }
        println!("{} subagents", subagents.len());
        return Ok(());
    }
    // `--entry N` picks one entry, which `--in` keeps or leaves out, naming the part it is of.
    if let Some(n) = args.entry {
        let at = usize::try_from(n - 1).unwrap_or(usize::MAX);
        let entry = entries
            .get(at)
            .ok_or_else(|| usage(format!("--entry {n}: the session has {total} entries")))?;
        let kept = args.parts.is_empty() || args.parts.contains(&entry.role);
        let shown = if kept { vec![entry] } else { vec![] };
        let filtered = (!kept).then(|| part_name(&entry.role));
        if ctx.json {
            return print_json(&json!({
                "session": session, "agent": agent, "project": project, "file": source.path,
                "total": total, "entries": shown, "earlier": 0, "later": 0,
                "filtered": filtered
            }));
        }
        println!("{header}");
        match filtered {
            Some(part) => {
                let names = args.parts.iter().map(part_name).collect::<Vec<_>>();
                println!("entry {n} is of part {part}, not of --in {}", names.join(","));
            }
            None => print_entry(entry, true),
        }
        return Ok(());
    }
    let picked =
        entries.iter().filter(|entry| args.parts.is_empty() || args.parts.contains(&entry.role));
    let picked = picked.collect::<Vec<_>>();
    let limit = usize::try_from(args.limit).unwrap_or(usize::MAX);
    let (start, end) = match &args.from {
        None => (picked.len().saturating_sub(limit), picked.len()),
        Some(from) => {
            let start = picked.iter().position(|entry| match from {
                Start::Entry(n) => entry.n >= *n,
                Start::Time(time) => entry.time.as_str() >= time.as_str(),
            });
            let start = start.unwrap_or(picked.len());
            (start, start.saturating_add(limit).min(picked.len()))
        }
    };
    let shown = &picked[start..end];
    let (earlier, later) = (start, picked.len() - end);
    if ctx.json {
        return print_json(&json!({
            "session": session, "agent": agent, "project": project, "file": source.path,
            "total": total, "entries": shown, "earlier": earlier, "later": later
        }));
    }
    // What the limit left out comes first, so a reader that takes the top lines sees it.
    let (not_shown, earlier_hint, later_hint) =
        paging_hints(&args.parts, &picked, start, end, limit);
    if let Some(line) = not_shown {
        println!("{line}");
    }
    println!("{header}");
    for entry in shown {
        print_entry(entry, false);
    }
    if let Some(line) = earlier_hint {
        println!("{line}");
    }
    if let Some(line) = later_hint {
        println!("{line}");
    }
    Ok(())
}

/// The paging hint lines for `show` (top `not shown`, bottom `earlier`, bottom `later`),
/// carrying `--in PARTS` whenever `--in` narrowed the view.
fn paging_hints(
    parts: &[Role],
    picked: &[&Entry],
    start: usize,
    end: usize,
    limit: usize,
) -> (Option<String>, Option<String>, Option<String>) {
    let earlier = start;
    let later = picked.len().saturating_sub(end);
    let names = parts.iter().map(part_name).collect::<Vec<_>>();
    let of = if names.is_empty() { String::new() } else { format!(" {}", names.join(",")) };
    let filter =
        if names.is_empty() { String::new() } else { format!(" --in {}", names.join(",")) };
    let not_shown = (earlier + later > 0).then(|| {
        let (left, all, first) = (earlier + later, picked.len(), picked[0].n);
        format!("{left} of {all}{of} entries not shown: --from {first} --limit {all}{filter}")
    });
    let earlier_hint = (earlier > 0).then(|| {
        format!(
            "{earlier} earlier entries: --from {}{filter}",
            picked[start.saturating_sub(limit)].n
        )
    });
    let later_hint =
        (later > 0).then(|| format!("{later} later entries: --from {}{filter}", picked[end].n));
    (not_shown, earlier_hint, later_hint)
}

/// A subagent's last reply indented two spaces, without control characters but newline and
/// tab, up to `max_bytes` (0 for all) at a line end, the first line at least in part, then a
/// column-0 line with the bytes left and the call that prints the entry whole.
fn print_reply(agent: &str, reply: &Reply, max_bytes: u64) {
    let text = reply.text.chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t');
    let text = text.collect::<String>();
    let text = text.trim_end();
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let end = match limit {
        0 => text.len(),
        _ if text.len() <= limit => text.len(),
        _ => {
            let limit = (0..=limit).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0);
            text[..limit].rfind('\n').filter(|&at| at > 0).unwrap_or(limit)
        }
    };
    text[..end].lines().for_each(|line| println!("  {line}"));
    if end < text.len() {
        let (left, n) = (text.len() - end, reply.n);
        println!("… {left} bytes cut: kit sessions show {agent} --entry {n}");
    }
}

/// An entry's header, `#57 2026-10-29 11:37:02 command/Bash`, and its text indented two spaces
/// without control characters but newline and tab. Unless whole, an output keeps its first and
/// last 10 lines and any other entry its first 40, each line its first 300 characters.
fn print_entry(entry: &Entry, whole: bool) {
    let time = entry.time.get(..19).unwrap_or(&entry.time).replacen('T', " ", 1);
    let role = if entry.error { "error" } else { role_name(entry.role) };
    match &entry.tool {
        Some(tool) => println!("#{} {time} {role}/{tool}", entry.n),
        None => println!("#{} {time} {role}", entry.n),
    }
    let text = entry.text.chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t');
    let text = text.collect::<String>();
    let lines = text.lines().collect::<Vec<_>>();
    let (head, tail) = match entry.role {
        _ if whole => (lines.len(), 0),
        Role::Output => (10, 10),
        _ => (40, 0),
    };
    let mut shortened = false;
    let mut print = |line: &&str| {
        if whole {
            return println!("  {line}");
        }
        let short = cut(line, 300);
        shortened |= short.len() != line.len();
        println!("  {short}");
    };
    if lines.len() <= head + tail {
        lines.iter().for_each(&mut print);
    } else {
        lines[..head].iter().for_each(&mut print);
        println!("  … {} lines cut: --entry {}", lines.len() - head - tail, entry.n);
        lines[lines.len() - tail..].iter().for_each(&mut print);
        return;
    }
    if shortened {
        println!("  … lines cut at 300 characters: --entry {}", entry.n);
    }
}

/// The transcript SESSION names: its path (an OpenCode session's is its database's and its id),
/// or the one file or OpenCode session whose id starts with it; and the OpenCode sessions read
/// on the way, which `subagents` takes rather than read the database again (none when SESSION
/// is a file's path).
fn find(session: &str) -> Result<(transcripts::Source, Vec<transcripts::Source>)> {
    if session.is_empty() {
        return Err(usage("the session is empty"));
    }
    let path = Path::new(session);
    if let Some(db) = path.parent().filter(|db| db.is_file()) {
        let path = fs::canonicalize(db)?.join(path.file_name().unwrap_or_default());
        let opencode = transcripts::opencode(None);
        let found = opencode.iter().find(|source| source.path == path).cloned();
        let found = found.ok_or_else(|| usage(format!("{session}: no such OpenCode session")))?;
        return Ok((found, opencode));
    }
    // A subagent as `grep` places it, `9216e145/agent-a8893bec`, unless a file has that path.
    let placed = session.split_once('/').filter(|(parent, agent)| {
        !parent.is_empty() && agent.starts_with("agent-") && !agent.contains('/') && !path.exists()
    });
    if placed.is_none()
        && (session.contains('/') || session.ends_with(".jsonl") || session.ends_with(".jsonl.zst"))
    {
        let source = transcripts::source(Path::new(session));
        return Ok((source.map_err(|error| usage(format!("{session}: {error}")))?, Vec::new()));
    }
    let (parent, id) = placed.unwrap_or(("", session));
    let sources = transcripts::sources(None)?;
    // A subagent's file lies under its session's folder, `<session>/subagents/…`.
    let under = |source: &&transcripts::Source| {
        let mut dirs = source.path.ancestors();
        let subagents = dirs.find(|dir| dir.file_name().is_some_and(|name| name == "subagents"));
        let folder = subagents.and_then(Path::parent).and_then(Path::file_name);
        parent.is_empty() || folder.is_some_and(|name| name.to_string_lossy().starts_with(parent))
    };
    let found = sources.iter().filter(|source| session_id(&source.path).starts_with(id));
    let found = found.filter(under);
    let mut found = found.cloned().collect::<Vec<_>>();
    // A whole id wins over the longer ids it starts.
    if found.iter().any(|source| session_id(&source.path) == id) {
        found.retain(|source| session_id(&source.path) == id);
    }
    if found.len() > 1 {
        let mut paths =
            found.iter().map(|source| source.path.display().to_string()).collect::<Vec<_>>();
        paths.sort();
        let more =
            if paths.len() > 5 { format!(" and {} more", paths.len() - 5) } else { String::new() };
        paths.truncate(5);
        return Err(usage(format!(
            "{session} names {} transcripts, give more of the id: {}{more}",
            found.len(),
            paths.join(", ")
        )));
    }
    let found = found.into_iter().next().ok_or_else(|| {
        usage(format!(
            "no transcript of session {session} on this machine (transcripts are per machine)"
        ))
    })?;
    let opencode = sources.into_iter().filter(|source| source.kind == transcripts::Kind::OpenCode);
    Ok((found, opencode.collect()))
}

/// The numbers `show` gives the wanted entries, each named by its file, part and key: its place
/// among all the entries of its file, in file order. Only the files of the wanted entries are
/// read again, on every core, each up to its last wanted entry; the first of two entries with
/// the same part and key in a file counts.
fn numbers<'a, P: AsRef<Path>>(
    sources: &[transcripts::Source],
    wanted: impl IntoIterator<Item = (P, Role, &'a String)>,
) -> HashMap<(PathBuf, Role, String), u64> {
    let mut keys: HashMap<PathBuf, HashSet<(Role, String)>> = HashMap::new();
    for (file, role, key) in wanted {
        keys.entry(file.as_ref().to_owned()).or_default().insert((role, key.clone()));
    }
    let files = sources.iter().filter(|source| keys.contains_key(&source.path));
    let files = files.collect::<Vec<_>>();
    let numbers = transcripts::parallel(&files, |source, found| {
        let mut left = keys[&source.path].clone();
        let mut n = 0;
        let read = transcripts::until(source, &mut |item| {
            n += 1;
            let id = (item.role, item.key);
            if left.remove(&id) {
                found.push(((source.path.clone(), id.0, id.1), n));
            }
            !left.is_empty()
        });
        if let Err(error) = read {
            eprintln!("kit: {}: {error}", source.path.display());
        }
    });
    numbers.into_iter().collect()
}

/// The session of an entry, as `show` opens it with the entry's number: its file's own id, which
/// a resumed session's copied lines do not hold, or for a subagent the parent session its
/// lines hold.
fn session_of(source: &transcripts::Source, session: String) -> String {
    match agent_name(source) {
        Some(_) => session,
        None => session_id(&source.path).to_owned(),
    }
}

/// The subagent whose transcript a source is: a Claude file's `agent-<id>`, or an OpenCode
/// child session's id; None for a session's own transcript.
pub(crate) fn agent_name(source: &transcripts::Source) -> Option<String> {
    let id = session_id(&source.path);
    let child = source.session.as_ref().is_some_and(|session| !session.parents.is_empty());
    (child || id.starts_with("agent-")).then(|| id.to_owned())
}

/// Where an entry is, as `grep` prints it: `9216e145`, a subagent's `9216e145/agent-a8893bec`,
/// then its number, `#146`. An OpenCode id keeps 20 characters, `ses_` and the 12 hex digits of
/// its time and counter among them, as sessions of the same minutes share a shorter start.
fn place(session: &str, agent: Option<&str>, entry: Option<u64>) -> String {
    let short = |id: &str, chars: usize| {
        let chars = if id.starts_with("ses_") { 20 } else { chars };
        id.get(..chars).unwrap_or(id).to_owned()
    };
    let mut place = short(session, 8);
    if let Some(agent) = agent {
        place = format!("{place}/{}", short(agent, 14));
    }
    if let Some(n) = entry {
        place = format!("{place} #{n}");
    }
    place
}

/// The Unix time in milliseconds of a UTC timestamp such as `2026-10-28T21:57:45.864Z`.
fn millis(time: &str) -> Option<u64> {
    let fraction = time.get(19..).and_then(|rest| rest.strip_prefix('.')).unwrap_or_default();
    let digits = fraction.chars().take_while(char::is_ascii_digit).take(3).collect::<String>();
    let millis = format!("{digits:0<3}").parse::<u64>().unwrap_or_default();
    Some(seconds(time)? * 1000 + millis)
}

/// A transcript's id: a Claude file's name without `.jsonl` (the session id, or a subagent's
/// `agent-<id>`), or the uuid at the end of Codex's `rollout-<time>-<uuid>`.
pub(crate) fn session_id(path: &Path) -> &str {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let stem = name.strip_suffix(".jsonl.zst").or_else(|| name.strip_suffix(".jsonl"));
    let stem = stem.unwrap_or(name);
    match stem.strip_prefix("rollout-") {
        Some(rest) => rest.get(rest.len().saturating_sub(36)..).unwrap_or(rest),
        None => stem,
    }
}

/// A Claude session's subagent files under `<session>/subagents/`, workflows' folders
/// included, in the order they started, with `agentType` and `description` from each one's
/// `agent-<id>.meta.json`; or an OpenCode session's child sessions and theirs, with their agent
/// and title, from `opencode`, the database's sessions. Codex sessions have none.
/// With `last`, each one's last reply too.
fn subagents(
    source: &transcripts::Source,
    opencode: Vec<transcripts::Source>,
    last: bool,
) -> Vec<Subagent> {
    if source.kind == transcripts::Kind::Codex {
        return Vec::new();
    }
    let files = match &source.session {
        Some(own) => {
            let children = opencode.into_iter().filter(|child| {
                child.session.as_ref().is_some_and(|child| child.parents.contains(&own.id))
            });
            children.collect()
        }
        None => transcripts::under(&source.path.with_extension("").join("subagents")),
    };
    let sessions =
        files.iter().filter_map(|file| Some((file.path.as_path(), file.session.as_ref()?)));
    let sessions = sessions.collect::<HashMap<_, _>>();
    // The last reply, and whether it is a StructuredOutput answer, which a later text reply
    // (a closing "Done.") does not replace.
    type Seen = (u64, String, Option<String>, Option<(Reply, bool)>);
    let mut agents: HashMap<&Path, Seen> =
        files.iter().map(|file| (file.path.as_path(), Default::default())).collect();
    let items = transcripts::scan(&files, None, None, |file, item| {
        // A workflow's subagent returns its answer as a StructuredOutput call, which counts as
        // its last reply.
        let answer = item.role == Role::Command && item.tool.as_deref() == Some("StructuredOutput");
        let role = if answer { Role::Reply } else { item.role };
        let kept = role == Role::Prompt || (last && role == Role::Reply);
        Some((file.path.as_path(), item.time, role, answer, kept.then_some(item.text)))
    });
    // Each file is read by one thread, so its items come in file order.
    for (path, time, role, answer, text) in items {
        let (entries, first, prompt, reply) = agents.entry(path).or_default();
        *entries += 1;
        if first.is_empty() {
            *first = time;
        }
        match (role, text) {
            (Role::Prompt, text) => {
                if prompt.is_none() {
                    *prompt = text;
                }
                // A later prompt resumes the subagent, so an earlier StructuredOutput answer does
                // not block replies from the resumed turn.
                if let Some((_, sticky)) = reply {
                    *sticky = false;
                }
            }
            (Role::Reply, Some(text)) if answer || !reply.as_ref().is_some_and(|(_, a)| *a) => {
                *reply = Some((Reply { n: *entries, text }, answer));
            }
            _ => {}
        }
    }
    let list = agents.into_iter().map(|(path, (entries, time, prompt, reply))| {
        let id = session_id(path).to_owned();
        let (kind, description) = match sessions.get(path) {
            Some(session) => (folded(&session.agent, 100), folded(&session.title, 100)),
            None => {
                let (kind, description) = agent_meta(path).unwrap_or_default();
                (folded(&kind, 100), folded(&description, 100))
            }
        };
        let agent = Subagent {
            kind,
            description,
            entries,
            prompt: folded(&prompt.unwrap_or_default(), 100),
            file: path.to_owned(),
            id,
            last: last.then_some(reply.map(|(reply, _)| reply)),
        };
        (time, agent)
    });
    let mut list = list.collect::<Vec<_>>();
    list.sort_by(|(a_time, a), (b_time, b)| (a_time, &a.id).cmp(&(b_time, &b.id)));
    list.into_iter().map(|(_, agent)| agent).collect()
}

/// A Claude subagent's `agentType` and `description`, from the `agent-<id>.meta.json` beside
/// its file; None without one.
pub(crate) fn agent_meta(file: &Path) -> Option<(String, String)> {
    let meta = fs::read(file.with_file_name(format!("{}.meta.json", session_id(file)))).ok()?;
    let meta = serde_json::from_slice::<Value>(&meta).ok()?;
    let field = |name: &str| meta[name].as_str().unwrap_or_default().to_owned();
    Some((field("agentType"), field("description")))
}

/// The first `chars` characters of a text on one line, whitespace and control characters
/// folded into single spaces.
fn folded(text: &str, chars: usize) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    cut(&words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" "), chars)
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Prompt => "prompt",
        Role::Reply => "reply",
        Role::Command => "command",
        Role::Output => "output",
    }
}

/// About 160 characters of `text` around the match, whitespace and control characters (an
/// escape sequence's ESC among them) folded into single spaces, so none reaches the terminal.
fn fragment(text: &str, found: Range<usize>) -> String {
    let start = text[..found.start].char_indices().rev().nth(59).map_or(0, |(at, _)| at);
    let end = text[start..].char_indices().nth(160).map_or(text.len(), |(at, _)| start + at);
    let end = end.max(found.end);
    let words = text[start..end].split(|c: char| c.is_whitespace() || c.is_control());
    let mut line = words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ");
    if start > 0 {
        line.insert(0, '…');
    }
    if end < text.len() {
        line.push('…');
    }
    line
}

/// `--match`: a regular expression.
fn pattern(value: &str) -> Result<Regex, String> {
    Regex::new(value).map_err(output::regex_error)
}

/// `--since`: the UTC Unix time it starts at.
fn since(value: &str) -> Result<Since, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let ago = |count: &str, unit: u64| {
        Some(now.saturating_sub(count.parse::<u64>().ok()?.checked_mul(unit)?))
    };
    let start = match (value.strip_suffix('d'), value.strip_suffix('h')) {
        (Some(days), _) => ago(days, 86_400),
        (_, Some(hours)) => ago(hours, 3_600),
        _ => date(value),
    };
    let start = start
        .ok_or_else(|| format!("expected 14d, 12h or a date such as 2026-10-20, got {value}"))?;
    Ok(Since { start, value: value.to_owned() })
}

/// `--from`: an entry's number, or a UTC date and time to the hour, minute or second, with a
/// space or `T` between (`2026-10-29 11:37`).
fn start(value: &str) -> Result<Start, String> {
    if let Ok(n) = value.parse::<u64>() {
        return if n > 0 { Ok(Start::Entry(n)) } else { Err("entries count from 1".into()) };
    }
    let time = value.replacen(' ', "T", 1);
    let shape = "0000-00-00T00:00:00";
    let full = format!("{time}{}", shape.get(time.len()..).unwrap_or_default());
    let shaped = full.len() == shape.len()
        && full
            .bytes()
            .zip(shape.bytes())
            .all(|(c, s)| if s == b'0' { c.is_ascii_digit() } else { c == s });
    let clock = |range: Range<usize>, max: u8| full[range].parse::<u8>().is_ok_and(|n| n <= max);
    if [10, 13, 16, 19].contains(&time.len())
        && shaped
        && clock(11..13, 23)
        && clock(14..16, 59)
        && clock(17..19, 59)
        && seconds(&full).is_some()
    {
        return Ok(Start::Time(time));
    }
    Err(format!("expected an entry number or a UTC time such as 2026-10-29 11:37, got {value}"))
}

/// Whether a value has the shape of a date, `YYYY-MM-DD`, a real date or not.
pub(crate) fn date_like(value: &str) -> bool {
    let digit =
        |(at, c): (usize, u8)| if at == 4 || at == 7 { c == b'-' } else { c.is_ascii_digit() };
    value.len() == 10 && value.bytes().enumerate().all(digit)
}

/// The Unix time of the UTC midnight that starts a real date such as `2026-10-20`, from 1970 on.
pub(crate) fn date(value: &str) -> Option<u64> {
    date_like(value).then(|| seconds(&format!("{value}T00:00:00"))).flatten()
}

/// The Unix time of a UTC timestamp such as `2026-10-28T21:57:45.864Z`.
pub(crate) fn seconds(time: &str) -> Option<u64> {
    let number = |range: Range<usize>| time.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970-01-01 of a civil date, after Howard Hinnant's days_from_civil.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let of_era = shifted - era * 400;
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    // A day past its month's end, such as 02-30, lands in the next month.
    if transcripts::civil(days) != (year, month, day) {
        return None;
    }
    let clock = number(11..13)? * 3_600 + number(14..16)? * 60 + number(17..19)?;
    u64::try_from(days * 86_400 + clock).ok()
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "kit-sessions-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn show_accepts_from_with_entry_and_remote_words_omits_from() {
        let cli = crate::Cli::try_parse_from([
            "kit", "sessions", "show", "11111111", "--from", "10", "--entry", "12",
        ])
        .expect("--from with --entry should parse");
        let crate::Command::Sessions(cmd) = cli.command else { panic!("expected sessions") };
        let words = remote_words(false, &cmd, None);
        assert!(words.contains(&"--entry=12".to_owned()), "words={words:?}");
        assert!(!words.iter().any(|w| w.starts_with("--from=")), "words={words:?}");
        assert!(!words.iter().any(|w| w.starts_with("--tail=")), "words={words:?}");

        // Timestamp --from with --entry also parses cleanly.
        assert!(
            crate::Cli::try_parse_from([
                "kit",
                "sessions",
                "show",
                "11111111",
                "--from",
                "2026-11-17 11:00",
                "--entry",
                "5",
            ])
            .is_ok()
        );

        // --entry with --limit still conflicts.
        assert!(
            crate::Cli::try_parse_from([
                "kit", "sessions", "show", "11111111", "--limit", "5", "--entry", "3",
            ])
            .is_err()
        );
    }

    #[test]
    fn paging_hints_include_in_parts_on_earlier_and_later() {
        let entry = |n: u64, role: Role| Entry {
            n,
            time: "2026-11-17T11:00:00Z".into(),
            role,
            tool: None,
            key: format!("k{n}"),
            error: false,
            text: format!("text {n}"),
        };
        let entries = [
            entry(2, Role::Prompt),
            entry(5, Role::Reply),
            entry(9, Role::Prompt),
            entry(12, Role::Reply),
            entry(17, Role::Prompt),
        ];
        let picked: Vec<&Entry> = entries.iter().collect();

        let (top, earlier, later) = paging_hints(&[Role::Prompt, Role::Reply], &picked, 2, 3, 1);
        assert_eq!(
            top.as_deref(),
            Some(
                "4 of 5 prompts,replies entries not shown: --from 2 --limit 5 --in prompts,replies"
            )
        );
        assert_eq!(earlier.as_deref(), Some("2 earlier entries: --from 5 --in prompts,replies"));
        assert_eq!(later.as_deref(), Some("2 later entries: --from 12 --in prompts,replies"));

        // Without --in, no --in suffix is added.
        let (top, earlier, later) = paging_hints(&[], &picked, 2, 3, 1);
        assert_eq!(top.as_deref(), Some("4 of 5 entries not shown: --from 2 --limit 5"));
        assert_eq!(earlier.as_deref(), Some("2 earlier entries: --from 5"));
        assert_eq!(later.as_deref(), Some("2 later entries: --from 12"));
    }

    #[test]
    fn subagents_structured_output_keeps_same_turn_and_yields_to_resumed_reply() {
        let dir = temp_dir("subagents");
        let parent = dir.join("11111111-1111-1111-1111-111111111111.jsonl");
        let sub_dir = dir.join("11111111-1111-1111-1111-111111111111/subagents");
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(
            &parent,
            concat!(
                r#"{"type":"user","uuid":"p0","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:00:00Z","message":{"role":"user","content":"start"}}"#,
                "\n"
            ),
        )
        .unwrap();

        // Agent 1: StructuredOutput followed by closing "Done." in the same turn -> StructuredOutput wins.
        let agent1 = sub_dir.join("agent-aaaa1111.jsonl");
        let a1 = [
            r#"{"type":"user","uuid":"u1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:01:00Z","message":{"role":"user","content":"review task"}}"#,
            r#"{"type":"assistant","uuid":"a1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:02:00Z","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"StructuredOutput","input":{"verdict":"clean"}}]}}"#,
            r#"{"type":"user","uuid":"u2","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:02:01Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:02:02Z","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"Done."}]}}"#,
        ]
        .join("\n");
        fs::write(&agent1, format!("{a1}\n")).unwrap();

        // Agent 2: StructuredOutput, then resumed with a new Prompt, then a text reply -> later reply wins.
        let agent2 = sub_dir.join("agent-bbbb2222.jsonl");
        let a2 = [
            r#"{"type":"user","uuid":"u1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:03:00Z","message":{"role":"user","content":"initial review"}}"#,
            r#"{"type":"assistant","uuid":"a1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:04:00Z","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"StructuredOutput","input":{"verdict":"first pass"}}]}}"#,
            r#"{"type":"assistant","uuid":"a2","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:04:01Z","message":{"id":"m2","role":"assistant","content":[{"type":"text","text":"Done."}]}}"#,
            r#"{"type":"user","uuid":"u2","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:05:00Z","message":{"role":"user","content":"now check edge cases too"}}"#,
            r#"{"type":"assistant","uuid":"a3","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T10:06:00Z","message":{"id":"m3","role":"assistant","content":[{"type":"text","text":"Resumed final answer."}]}}"#,
        ]
        .join("\n");
        fs::write(&agent2, format!("{a2}\n")).unwrap();

        let source = transcripts::source(&parent).unwrap();
        let list = subagents(&source, Vec::new(), true);
        assert_eq!(list.len(), 2);

        let first = list.iter().find(|a| a.id == "agent-aaaa1111").unwrap();
        let first_reply = first.last.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(first_reply.n, 2);
        assert_eq!(first_reply.text, "clean");

        let second = list.iter().find(|a| a.id == "agent-bbbb2222").unwrap();
        let second_reply = second.last.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(second_reply.n, 5);
        assert_eq!(second_reply.text, "Resumed final answer.");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_host_preserves_bytes_and_ignores_reply_cut_hint_lookalike() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"session 11111111, project acme, 10 entries: /Users/me/.claude/projects/acme/11111111.jsonl\n",
        );
        // Subagent 1: real cut hint at column 0 gets `--host remote`, non-UTF-8 bytes survive verbatim.
        raw.extend_from_slice(b"agent-aaaa1111 general 59 entries \"work\": do work\n");
        raw.extend_from_slice(b"  binary byte: \xff\xfe ok\n");
        raw.extend_from_slice(
            "… 9486 bytes cut: kit sessions show agent-aaaa1111 --entry 59\n".as_bytes(),
        );
        // Subagent 2: reply's own last line looks like a cut hint (indented two spaces) -> untouched.
        raw.extend_from_slice(b"agent-bbbb2222 general 12 entries \"quote\": quote hint\n");
        raw.extend_from_slice(b"  Quoted output:\n");
        raw.extend_from_slice(
            "  … 9486 bytes cut: kit sessions show agent-bbbb2222 --entry 12\n".as_bytes(),
        );
        raw.extend_from_slice(b"2 subagents\n");

        let got = with_host(&raw, "devbox");

        let mut expected = Vec::new();
        expected.extend_from_slice(
            b"session 11111111, project acme, 10 entries: /Users/me/.claude/projects/acme/11111111.jsonl\n",
        );
        expected.extend_from_slice(b"agent-aaaa1111 general 59 entries \"work\": do work\n");
        expected.extend_from_slice(b"  binary byte: \xff\xfe ok\n");
        expected.extend_from_slice(
            "… 9486 bytes cut: kit sessions show agent-aaaa1111 --entry 59 --host devbox\n"
                .as_bytes(),
        );
        expected.extend_from_slice(b"agent-bbbb2222 general 12 entries \"quote\": quote hint\n");
        expected.extend_from_slice(b"  Quoted output:\n");
        expected.extend_from_slice(
            "  … 9486 bytes cut: kit sessions show agent-bbbb2222 --entry 12\n".as_bytes(),
        );
        expected.extend_from_slice(b"2 subagents\n");

        assert_eq!(got, expected);
    }

    #[test]
    fn show_handles_queued_command_and_from_with_entry() {
        let dir = temp_dir("show-queued");
        let file = dir.join("11111111-1111-1111-1111-111111111111.jsonl");
        let jsonl = [
            r#"{"parentUuid":null,"type":"user","uuid":"u1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:00:00Z","message":{"role":"user","content":"first prompt"}}"#,
            r#"{"parentUuid":"u1","type":"assistant","uuid":"a1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":"reply text"}]}}"#,
            r#"{"parentUuid":"a1","type":"attachment","uuid":"q1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:02:00Z","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"queued prompt text"}}"#,
        ]
        .join("\n");
        fs::write(&file, format!("{jsonl}\n")).unwrap();

        let src = transcripts::source(&file).unwrap();
        let mut entries = Vec::new();
        let mut total = 0;
        transcripts::each(&src, &mut |item| {
            total += 1;
            entries.push(Entry {
                n: total,
                time: item.time,
                role: item.role,
                tool: item.tool,
                key: item.key,
                error: item.error,
                text: item.text,
            });
        })
        .unwrap();

        let prompts: Vec<&Entry> = entries.iter().filter(|e| e.role == Role::Prompt).collect();
        assert_eq!(prompts.len(), 2);
        assert_eq!((prompts[0].n, prompts[0].text.as_str()), (1, "first prompt"));
        assert_eq!(
            (prompts[1].n, prompts[1].time.as_str(), prompts[1].text.as_str()),
            (3, "2026-11-17T11:02:00Z", "queued prompt text")
        );

        // `show` succeeds when `--from` is combined with `--entry` pointing at the queued prompt.
        let ctx = Ctx { json: false, project: None, start: dir.clone() };
        let args = ShowArgs {
            session: file.to_string_lossy().into_owned(),
            remote: Remote { host: None, timeout: 600 },
            limit: 50,
            from: Some(Start::Entry(1)),
            entry: Some(3),
            parts: vec![Role::Prompt],
            subagents: false,
            last: false,
            max_bytes: 2000,
        };
        assert!(show(&ctx, args).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
