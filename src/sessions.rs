//! `kit sessions`: searches and counts the transcripts of Claude Code and Codex. It only reads
//! them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use crate::output::{cut, print_json, usage};
use crate::project::{absolute, home};
use crate::shell;
use crate::transcripts::{self, Item, Only, Role};
use crate::{Ctx, output};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the transcript entries that hold a text, newest first.
    Grep(GrepArgs),
    /// Count shell commands by program and subcommand, with their errors and output size.
    Cmds(CmdsArgs),
    /// Count the scratch scripts agents wrote, by name without digits, and the commands that ran them.
    Scripts(CountArgs),
    /// Print one session's entries in order, the last 50 by default, or its subagents.
    Show(ShowArgs),
}

#[derive(clap::Args)]
pub struct ShowArgs {
    /// A session id or a prefix of it, a subagent's `agent-<id>` or a prefix, or a transcript's
    /// path.
    session: String,
    /// How many entries to print: the last ones, or the first ones from --from.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    tail: u64,
    /// Start at entry N or at a UTC time (2026-10-29 11:37).
    #[arg(long, value_name = "N|TIME", value_parser = start, conflicts_with = "entry")]
    from: Option<Start>,
    /// Print entry N whole.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..),
        conflicts_with = "tail")]
    entry: Option<u64>,
    /// Print only these parts [default: all].
    #[arg(
        long = "in",
        value_enum,
        value_delimiter = ',',
        value_name = "PART",
        conflicts_with = "entry"
    )]
    parts: Vec<Role>,
    /// List the session's subagents instead of its entries.
    #[arg(long, conflicts_with_all = ["tail", "from", "entry", "parts"])]
    subagents: bool,
}

/// Where `--from` starts: an entry's number, or a UTC time as entries hold it.
#[derive(Clone)]
enum Start {
    Entry(u64),
    Time(String),
}

#[derive(clap::Args)]
pub struct CountArgs {
    /// Only the last N days (14d) or hours (12h), or since a UTC date (2026-10-20).
    #[arg(long, value_name = "WHEN", value_parser = since)]
    since: Option<u64>,
    /// How many rows to print.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    all: bool,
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
    since: Option<u64>,
    /// Search only these parts [default: all].
    #[arg(long = "in", value_enum, value_delimiter = ',', value_name = "PART")]
    parts: Vec<Role>,
    /// How many matches to print.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    all: bool,
}

#[derive(Serialize)]
struct Match<'a> {
    time: String,
    project: String,
    session: String,
    role: Role,
    tool: Option<String>,
    fragment: String,
    file: &'a Path,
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
    let scope = Scope(name.map(|project| Only { project, found: AtomicBool::new(false) }));
    match command {
        Command::Grep(args) => grep(ctx, args, &scope),
        Command::Cmds(args) => cmds(ctx, args, &scope),
        Command::Scripts(args) => scripts(ctx, args, &scope),
        Command::Show(args) => show(ctx, args),
    }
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
    scope.name().is_none_or(|name| name == item.project)
        && since.is_none_or(|since| seconds(&item.time).is_some_and(|time| time >= since))
}

fn sources(since: Option<u64>) -> Result<Vec<transcripts::Source>> {
    transcripts::sources(since.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)))
}

/// A shell call's commands, the commands `--match` finds in one, or a call's output.
enum Piece {
    Call { key: String, programs: Vec<(String, Option<String>)> },
    Found { key: String, found: Found },
    Result { key: String, error: bool, bytes: usize },
}

/// The commands of a shell call that `--match` finds.
struct Found {
    time: String,
    project: String,
    session: String,
    /// Each command's words joined by spaces, and the match in them.
    commands: Vec<(String, Range<usize>)>,
}

#[derive(Serialize)]
struct Day {
    day: String,
    project: String,
    count: u64,
    errors: u64,
}

#[derive(Serialize)]
struct Example {
    time: String,
    project: String,
    session: String,
    command: String,
}

#[derive(Default, Serialize)]
struct Stats {
    command: String,
    count: u64,
    errors: u64,
    /// Output bytes of all the calls.
    bytes: u64,
}

/// A call's error and output size count for every command of the call. A program is split by
/// subcommand when at least two in three of its commands have one. With `--match` it counts
/// the commands the regex finds instead, per day and project.
fn cmds(ctx: &Ctx, args: CmdsArgs, scope: &Scope) -> Result<()> {
    let CmdsArgs { count: args, matching } = args;
    let sources = sources(args.since)?;
    let pieces = transcripts::scan(&sources, None, scope.only(), |_, item| {
        if !wanted(&item, scope, args.since) {
            return None;
        }
        match item.role {
            Role::Command if item.shell => {
                let commands = shell::split(&item.text);
                if let Some(regex) = &matching {
                    let counted =
                        commands.iter().filter(|command| shell::program(&command.words).is_some());
                    let commands = counted.filter_map(|command| {
                        let text = command.words.join(" ");
                        let at = regex.find(&text)?.range();
                        Some((text, at))
                    });
                    let commands = commands.collect::<Vec<_>>();
                    return (!commands.is_empty()).then_some(Piece::Found {
                        key: item.key,
                        found: Found {
                            time: item.time,
                            project: item.project,
                            session: item.session,
                            commands,
                        },
                    });
                }
                let programs = commands.iter().filter_map(|command| shell::program(&command.words));
                Some(Piece::Call { key: item.key, programs: programs.collect() })
            }
            Role::Output => {
                Some(Piece::Result { key: item.key, error: item.error, bytes: item.text.len() })
            }
            _ => None,
        }
    });
    let (mut calls, mut results, mut found) = (HashMap::new(), HashMap::new(), HashMap::new());
    for piece in pieces {
        match piece {
            Piece::Call { key, programs } => {
                calls.insert(key, programs);
            }
            Piece::Found { key, found: call } => {
                found.insert(key, call);
            }
            Piece::Result { key, error, bytes } => {
                results.insert(key, (error, bytes));
            }
        }
    }
    if matching.is_some() {
        return matched(ctx, &found, &results, args.limit, sources.len(), scope);
    }
    let mut programs: HashMap<&str, (u64, u64)> = HashMap::new();
    let mut stats: HashMap<(&str, Option<&str>), Stats> = HashMap::new();
    for (key, commands) in &calls {
        let (error, bytes) = results.get(key).copied().unwrap_or_default();
        for (program, sub) in commands {
            let share = programs.entry(program).or_default();
            share.0 += 1;
            share.1 += u64::from(sub.is_some());
            let entry = stats.entry((program, sub.as_deref())).or_default();
            entry.count += 1;
            entry.errors += u64::from(error);
            entry.bytes += bytes as u64;
        }
    }
    let mut rows: HashMap<String, Stats> = HashMap::new();
    for ((program, sub), found) in stats {
        let (count, with_sub) = programs[program];
        let command = match sub {
            Some(sub) if with_sub * 3 >= count * 2 => format!("{program} {sub}"),
            _ => program.to_owned(),
        };
        let row = rows.entry(command.clone()).or_default();
        row.command = command;
        row.count += found.count;
        row.errors += found.errors;
        row.bytes += found.bytes;
    }
    let mut rows = rows.into_values().collect::<Vec<_>>();
    rows.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.command.cmp(&b.command)));
    let total = rows.iter().map(|row| row.count).sum::<u64>();
    let (rows, rest) = limit(rows, args.limit);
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
    println!("{:>8} {:>7} {:>10}  command", "count", "errors", "avg bytes");
    for row in &rows {
        let errors = row.errors as f64 * 100.0 / row.count as f64;
        println!("{:>8} {errors:>6.1}% {:>10}  {}", row.count, row.bytes / row.count, row.command);
    }
    let more = if rest > 0 { format!("; {rest} more rows, raise --limit") } else { String::new() };
    println!("{total} commands in {} calls, {}{more}", calls.len(), scope.read(sources.len()));
    Ok(())
}

/// `cmds --match`: the commands found per day and project, newest day first, and the newest
/// three different commands as examples. A call's error counts for every command of the call.
fn matched(
    ctx: &Ctx,
    found: &HashMap<String, Found>,
    results: &HashMap<String, (bool, usize)>,
    rows: u64,
    files: usize,
    scope: &Scope,
) -> Result<()> {
    let mut days: HashMap<(&str, &str), Day> = HashMap::new();
    for (key, call) in found {
        let error = results.get(key).is_some_and(|&(error, _)| error);
        let day = call.time.get(..10).unwrap_or(&call.time);
        let row = days.entry((day, &call.project)).or_insert_with(|| Day {
            day: day.to_owned(),
            project: call.project.clone(),
            count: 0,
            errors: 0,
        });
        let count = call.commands.len() as u64;
        row.count += count;
        row.errors += if error { count } else { 0 };
    }
    let mut days = days.into_values().collect::<Vec<_>>();
    days.sort_by(|a, b| {
        (&b.day, b.count).cmp(&(&a.day, a.count)).then_with(|| a.project.cmp(&b.project))
    });
    let total = days.iter().map(|row| row.count).sum::<u64>();
    let mut calls = found.iter().collect::<Vec<_>>();
    calls.sort_by(|(a_key, a), (b_key, b)| (&b.time, b_key).cmp(&(&a.time, a_key)));
    let mut seen = HashSet::new();
    let commands =
        calls.iter().flat_map(|(_, call)| call.commands.iter().map(move |at| (call, at)));
    let examples = commands.filter(|(_, (text, _))| seen.insert(text.as_str())).take(3);
    let examples = examples.map(|(call, (text, at))| Example {
        time: call.time.clone(),
        project: call.project.clone(),
        session: call.session.clone(),
        command: fragment(text, at.clone()),
    });
    let examples = examples.collect::<Vec<_>>();
    let (days, rest) = limit(days, rows);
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
    println!("{:<10} {:>7} {:>7}  project", "day", "count", "errors");
    for row in &days {
        let errors = row.errors as f64 * 100.0 / row.count as f64;
        println!("{} {:>7} {errors:>6.1}%  {}", row.day, row.count, row.project);
    }
    for example in &examples {
        let time = example.time.get(..16).unwrap_or(&example.time).replacen('T', " ", 1);
        let session = example.session.get(..8).unwrap_or(&example.session);
        println!("{time} {} {session}: {}", example.project, example.command);
    }
    let more = if rest > 0 { format!("; {rest} more rows, raise --limit") } else { String::new() };
    println!("{total} commands in {} calls, {}{more}", found.len(), scope.read(files));
    Ok(())
}

/// The first `limit` rows and the count of the rest.
fn limit<T>(mut rows: Vec<T>, limit: u64) -> (Vec<T>, usize) {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let rest = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    (rows, rest)
}

/// A command that wrote scratch scripts, or a shell command that may run them.
struct Scratch {
    /// The agent: a subagent's file, else the session.
    scope: String,
    key: String,
    time: String,
    writes: Vec<String>,
    /// The file names of every script it writes or patches, in any folder.
    wrote: Vec<String>,
    text: Option<String>,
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

const SCRIPTS: [&str; 11] =
    [".py", ".js", ".mjs", ".cjs", ".ts", ".mts", ".sh", ".bash", ".zsh", ".rb", ".pl"];

/// Scripts written with Write, a heredoc (`cat > F <<EOF`, `tee F <<EOF`, `cat <<EOF | tee F`)
/// or apply_patch's
/// `*** Add File:` into a scratch folder. A file counts once per agent; its runs are the
/// agent's shell commands that name its file name, one that writes or patches a script of
/// that name only when it names it twice.
fn scripts(ctx: &Ctx, args: CountArgs, scope: &Scope) -> Result<()> {
    let sources = sources(args.since)?;
    let found = transcripts::scan(&sources, None, scope.only(), |source, item| {
        if !wanted(&item, scope, args.since) || item.role != Role::Command {
            return None;
        }
        let mut writes = Vec::new();
        if item.tool.as_deref() == Some("Write") {
            writes.extend(item.path.clone());
        }
        let commands = if item.shell { shell::split(&item.text) } else { Vec::new() };
        // Whether a heredoc feeds the command, itself or through a pipe.
        let mut fed = false;
        for command in commands {
            fed = command.heredoc || fed && command.piped;
            if !fed {
                continue;
            }
            let tee = command.words.iter().skip_while(|word| *word != "tee").skip(1);
            writes.extend(tee.filter(|word| !word.starts_with('-')).cloned());
            if command.heredoc {
                writes.extend(command.targets);
            }
        }
        let mut patched = Vec::new();
        if item.shell || item.tool.as_deref() == Some("apply_patch") {
            for line in item.text.lines() {
                if let Some(path) = line.strip_prefix("*** Add File: ") {
                    writes.push(path.trim().to_owned());
                } else if let Some(path) = line.strip_prefix("*** Update File: ") {
                    patched.push(path.trim().to_owned());
                }
            }
        }
        writes.retain(|path| SCRIPTS.iter().any(|ext| path.ends_with(ext)));
        patched.retain(|path| SCRIPTS.iter().any(|ext| path.ends_with(ext)));
        let wrote = writes.iter().chain(&patched).map(|path| file_name(path).to_owned()).collect();
        writes.retain(|path| scratch(path));
        let runs = item.shell && SCRIPTS.iter().any(|ext| item.text.contains(ext));
        // Claude's subagents share their session's id and have a file each, in `subagents/`
        // or a workflow's folder under it.
        let subagent = source.path.components().any(|part| part.as_os_str() == "subagents");
        (runs || !writes.is_empty()).then(|| Scratch {
            scope: if subagent { source.path.to_string_lossy().into() } else { item.session },
            key: item.key,
            time: item.time,
            writes,
            wrote,
            text: runs.then_some(item.text),
        })
    });
    let found = one_scope(found);
    let mut commands: HashMap<&str, Vec<&Scratch>> = HashMap::new();
    let mut files: HashMap<(&str, &str), &Scratch> = HashMap::new();
    for scratch in &found {
        if scratch.text.is_some() {
            commands.entry(&scratch.scope).or_default().push(scratch);
        }
        for path in &scratch.writes {
            let first = files.entry((&scratch.scope, path)).or_insert(scratch);
            if (&scratch.time, &scratch.key) < (&first.time, &first.key) {
                *first = scratch;
            }
        }
    }
    let mut groups: HashMap<String, Group> = HashMap::new();
    // The commands that ran each file name of an agent, counted once for two folders.
    let mut runs: HashMap<(&str, &str), HashSet<&str>> = HashMap::new();
    for ((scope, path), writer) in files {
        let file = file_name(path);
        let ran = runs.entry((scope, file)).or_default();
        for command in commands.get(scope).into_iter().flatten() {
            let named = mentions(command.text.as_deref().unwrap_or_default(), file);
            if named > usize::from(command.wrote.iter().any(|wrote| wrote == file)) {
                ran.insert(&command.key);
            }
        }
        let group = groups.entry(name(file)).or_default();
        group.files += 1;
        if (writer.time.as_str(), path) > (group.time.as_str(), group.example.as_str()) {
            group.time.clone_from(&writer.time);
            group.example = path.to_owned();
        }
    }
    for ((_, file), ran) in runs {
        groups.entry(name(file)).or_default().runs += ran.len() as u64;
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
    let sources = sources(args.since)?;
    let limit = usize::try_from(args.limit).unwrap_or(usize::MAX);
    let found = Mutex::new(Kept { best: HashMap::new(), top: BTreeMap::new() });
    transcripts::scan(&sources, Some(&args.pattern), scope.only(), |source, item| {
        if !args.parts.is_empty() && !args.parts.contains(&item.role)
            || !wanted(&item, scope, args.since)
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
            session: item.session,
            role: item.role,
            tool: item.tool,
            file: copy.1,
        };
        top.insert(order, found);
        if top.len() > limit {
            top.pop_last();
        }
        None
    });
    let Kept { best, top } = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    let rest = best.len() - top.len();
    let matches = top.into_values().collect::<Vec<_>>();
    if ctx.json {
        return print_json(&json!({
            "matches": matches, "rest": rest,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    for found in &matches {
        let time = found.time.get(..16).unwrap_or(&found.time).replacen('T', " ", 1);
        let session = found.session.get(..8).unwrap_or(&found.session);
        let role = match &found.tool {
            Some(tool) => format!("{}/{tool}", role_name(found.role)),
            None => role_name(found.role).to_owned(),
        };
        println!("{time} {} {session} {role}: {}", found.project, found.fragment);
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
}

/// One transcript's entries in file order, numbered from 1: the last `--tail`, `--tail` from
/// `--from`, or `--entry` whole. With `--subagents`, a Claude session's subagent files instead.
fn show(ctx: &Ctx, args: ShowArgs) -> Result<()> {
    let source = find(&args.session)?;
    let id = session_id(&source.path);
    // A subagent's lines hold its parent's session id.
    let agent = id.starts_with("agent-").then_some(id);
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
    // An empty file: a subagent's session is the folder that holds its `subagents/`.
    if session.is_empty() {
        let dirs = source.path.ancestors().skip(1);
        let parent = dirs.skip_while(|dir| agent.is_none() || !dir.ends_with("subagents")).nth(1);
        let name = parent.and_then(Path::file_name).map(|name| name.to_string_lossy());
        session = name.map_or_else(|| id.to_owned(), |name| name.into_owned());
    }
    let file = source.path.display();
    let header = match agent {
        Some(agent) => {
            format!("session {session}, {agent}, project {project}, {total} entries: {file}")
        }
        None => format!("session {session}, project {project}, {total} entries: {file}"),
    };
    if args.subagents {
        let subagents = subagents(&source);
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
        }
        println!("{} subagents", subagents.len());
        return Ok(());
    }
    let picked =
        entries.iter().filter(|entry| args.parts.is_empty() || args.parts.contains(&entry.role));
    let picked = picked.collect::<Vec<_>>();
    let tail = usize::try_from(args.tail).unwrap_or(usize::MAX);
    let (start, end) = match &args.from {
        None => (picked.len().saturating_sub(tail), picked.len()),
        Some(from) => {
            let start = picked.iter().position(|entry| match from {
                Start::Entry(n) => entry.n >= *n,
                Start::Time(time) => entry.time.as_str() >= time.as_str(),
            });
            let start = start.unwrap_or(picked.len());
            (start, start.saturating_add(tail).min(picked.len()))
        }
    };
    let shown = match args.entry {
        Some(n) => {
            let at = usize::try_from(n - 1).unwrap_or(usize::MAX);
            let entry = entries
                .get(at)
                .ok_or_else(|| usage(format!("--entry {n}: the session has {total} entries")))?;
            vec![entry]
        }
        None => picked[start..end].to_vec(),
    };
    let (earlier, later) = match args.entry {
        Some(_) => (0, 0),
        None => (start, picked.len() - end),
    };
    if ctx.json {
        return print_json(&json!({
            "session": session, "agent": agent, "project": project, "file": source.path,
            "total": total, "entries": shown, "earlier": earlier, "later": later
        }));
    }
    println!("{header}");
    for entry in &shown {
        print_entry(entry, args.entry.is_some());
    }
    if earlier > 0 {
        println!("{earlier} earlier entries: --from {}", picked[start.saturating_sub(tail)].n);
    }
    if later > 0 {
        println!("{later} later entries: --from {}", picked[end].n);
    }
    Ok(())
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

/// The transcript SESSION names: its path, or the one file whose id starts with it.
fn find(session: &str) -> Result<transcripts::Source> {
    if session.is_empty() {
        return Err(usage("the session is empty"));
    }
    if session.contains('/') || session.ends_with(".jsonl") || session.ends_with(".jsonl.zst") {
        let source = transcripts::source(Path::new(session));
        return source.map_err(|error| usage(format!("{session}: {error}")));
    }
    let sources = transcripts::sources(None)?;
    let found = sources.into_iter().filter(|source| session_id(&source.path).starts_with(session));
    let mut found = found.collect::<Vec<_>>();
    // A whole id wins over the longer ids it starts.
    if found.iter().any(|source| session_id(&source.path) == session) {
        found.retain(|source| session_id(&source.path) == session);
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
    found.into_iter().next().ok_or_else(|| {
        usage(format!(
            "no transcript of session {session} on this machine (transcripts are per machine)"
        ))
    })
}

/// A transcript's id: a Claude file's name without `.jsonl` (the session id, or a subagent's
/// `agent-<id>`), or the uuid at the end of Codex's `rollout-<time>-<uuid>`.
fn session_id(path: &Path) -> &str {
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
/// `agent-<id>.meta.json`. Codex sessions have none.
fn subagents(source: &transcripts::Source) -> Vec<Subagent> {
    if source.kind == transcripts::Kind::Codex {
        return Vec::new();
    }
    let files = transcripts::under(&source.path.with_extension("").join("subagents"));
    let mut agents: HashMap<&Path, (u64, String, Option<String>)> =
        files.iter().map(|file| (file.path.as_path(), Default::default())).collect();
    let items = transcripts::scan(&files, None, None, |file, item| {
        Some((file.path.as_path(), item.time, (item.role == Role::Prompt).then_some(item.text)))
    });
    // Each file is read by one thread, so its items come in file order.
    for (path, time, prompt) in items {
        let (entries, first, text) = agents.entry(path).or_default();
        *entries += 1;
        if first.is_empty() {
            *first = time;
        }
        if text.is_none() {
            *text = prompt;
        }
    }
    let list = agents.into_iter().map(|(path, (entries, time, prompt))| {
        let id = session_id(path).to_owned();
        let meta = fs::read(path.with_file_name(format!("{id}.meta.json"))).ok();
        let meta = meta.and_then(|meta| serde_json::from_slice::<Value>(&meta).ok());
        let meta = meta.unwrap_or_default();
        let field = |name: &str| folded(meta[name].as_str().unwrap_or_default(), 100);
        let agent = Subagent {
            kind: field("agentType"),
            description: field("description"),
            entries,
            prompt: folded(&prompt.unwrap_or_default(), 100),
            file: path.to_owned(),
            id,
        };
        (time, agent)
    });
    let mut list = list.collect::<Vec<_>>();
    list.sort_by(|(a_time, a), (b_time, b)| (a_time, &a.id).cmp(&(b_time, &b.id)));
    list.into_iter().map(|(_, agent)| agent).collect()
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
fn since(value: &str) -> Result<u64, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let ago = |count: &str, unit: u64| {
        Some(now.saturating_sub(count.parse::<u64>().ok()?.checked_mul(unit)?))
    };
    let start = match (value.strip_suffix('d'), value.strip_suffix('h')) {
        (Some(days), _) => ago(days, 86_400),
        (_, Some(hours)) => ago(hours, 3_600),
        _ => date(value),
    };
    start.ok_or_else(|| format!("expected 14d, 12h or a date such as 2026-10-20, got {value}"))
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
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=12).contains(&month) || !(1..=days).contains(&day) {
        return None;
    }
    // Days since 1970-01-01 of a civil date, after Howard Hinnant's days_from_civil.
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    let clock = number(11..13)? * 3_600 + number(14..16)? * 60 + number(17..19)?;
    u64::try_from(days * 86_400 + clock).ok()
}
