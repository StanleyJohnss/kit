//! `kit sessions`: searches and counts the transcripts of Claude Code and Codex. It only reads
//! them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use regex::Regex;
use serde::Serialize;
use serde_json::json;

use crate::Ctx;
use crate::output::{print_json, usage};
use crate::project::{absolute, home};
use crate::shell;
use crate::transcripts::{self, Item, Role};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the transcript entries that hold a text, newest first.
    Grep(GrepArgs),
    /// Count shell commands by program and subcommand, with their errors and output size.
    Cmds(CmdsArgs),
    /// Count the scratch scripts agents wrote, by name without digits, and the commands that ran them.
    Scripts(CountArgs),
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
    };
    let home = home()?.to_string_lossy().into_owned();
    let name = match project {
        Some(_) if all => return Err(usage("--all and --project exclude each other")),
        Some(value) if value.is_dir() => {
            let root = match &ctx.project {
                Some(found) => found.root.clone(),
                None => absolute(&env::current_dir()?.join(value)),
            };
            Some(transcripts::project(&root.to_string_lossy(), &home))
        }
        Some(value) => Some(value.to_string_lossy().into_owned()),
        None if all => None,
        None => ctx
            .project
            .as_ref()
            .map(|found| transcripts::project(&found.root.to_string_lossy(), &home)),
    };
    let scope = Scope { name, seen: AtomicBool::new(false) };
    match command {
        Command::Grep(args) => grep(ctx, args, &scope),
        Command::Cmds(args) => cmds(ctx, args, &scope),
        Command::Scripts(args) => scripts(ctx, args, &scope),
    }
}

/// The project read, or every project, and whether any entry of the project was read.
struct Scope {
    name: Option<String>,
    seen: AtomicBool,
}

impl Scope {
    /// The end of a summary line: `1390 files read, project toolkit; --all for every project`.
    fn read(&self, files: usize) -> String {
        match &self.name {
            Some(name) => format!("{files} files read, project {name}; --all for every project"),
            None => format!("{files} files read, all projects"),
        }
    }

    /// The line for no results. A project with no entry at all is most likely another
    /// machine's, since each machine keeps only its own transcripts.
    fn none(&self, what: &str, files: usize) -> String {
        match &self.name {
            Some(name) if !self.seen.load(Ordering::Relaxed) => {
                format!(
                    "no entries of project {name} in {files} files read: transcripts are per machine"
                )
            }
            _ => format!("no {what} in {}", self.read(files)),
        }
    }
}

/// Whether an item belongs to the scope and is not older than `--since`.
fn wanted(item: &Item, scope: &Scope, since: Option<u64>) -> bool {
    if let Some(name) = &scope.name {
        if *name != item.project {
            return false;
        }
        // Read first: a store from every thread on every item would contend for the line.
        if !scope.seen.load(Ordering::Relaxed) {
            scope.seen.store(true, Ordering::Relaxed);
        }
    }
    since.is_none_or(|since| seconds(&item.time).is_some_and(|time| time >= since))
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
    let pieces = transcripts::scan(&sources, None, |_, item| {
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
            "project": scope.name, "read": sources.len()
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
            "project": scope.name, "read": files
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
    let found = transcripts::scan(&sources, None, |source, item| {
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
            "project": scope.name, "read": sources.len()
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
    transcripts::scan(&sources, Some(&args.pattern), |source, item| {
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
            "matches": matches, "rest": rest, "project": scope.name, "read": sources.len()
        }));
    }
    if let Some(name) =
        scope.name.as_deref().filter(|_| matches.is_empty() && !scope.seen.load(Ordering::Relaxed))
    {
        // The search parsed only the lines that hold the pattern; the project's lines hold its
        // name, in Claude's working directory and Codex's environment context.
        transcripts::scan(&sources, Some(name), |_, item| {
            wanted(&item, scope, None);
            None::<()>
        });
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
    Regex::new(value).map_err(|error| error.to_string())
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
