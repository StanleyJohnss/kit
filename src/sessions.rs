//! `kit sessions`: searches the transcripts of Claude Code and Codex. It only reads them.

use std::collections::HashSet;
use std::env;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::Serialize;
use serde_json::json;

use crate::Ctx;
use crate::output::{print_json, usage};
use crate::project::{absolute, home};
use crate::transcripts::{self, Role};

#[derive(clap::Subcommand)]
pub enum Command {
    /// Print the transcript entries that hold a text, newest first.
    Grep(GrepArgs),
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
}

#[derive(Serialize)]
struct Match {
    time: String,
    project: String,
    session: String,
    role: Role,
    tool: Option<String>,
    fragment: String,
    file: PathBuf,
    #[serde(skip)]
    key: String,
}

/// `project` is the global `--project`: a project's name, or a folder whose project kit finds.
/// A folder is named by the rule transcripts are, from the project's root or else the folder.
pub fn run(ctx: &Ctx, command: Command, project: Option<&Path>) -> Result<()> {
    let project = match project {
        Some(value) if value.is_dir() => {
            let root = match &ctx.project {
                Some(found) => found.root.clone(),
                None => absolute(&env::current_dir()?.join(value)),
            };
            let home = home()?.to_string_lossy().into_owned();
            Some(transcripts::project(&root.to_string_lossy(), &home))
        }
        Some(value) => Some(value.to_string_lossy().into_owned()),
        None => None,
    };
    match command {
        Command::Grep(args) => grep(ctx, args, project),
    }
}

fn grep(ctx: &Ctx, args: GrepArgs, project: Option<String>) -> Result<()> {
    if args.pattern.is_empty() {
        return Err(usage("the pattern is empty"));
    }
    let since = args.since.map(|secs| UNIX_EPOCH + Duration::from_secs(secs));
    let sources = transcripts::sources(since)?;
    let mut matches = transcripts::scan(&sources, Some(&args.pattern), |source, item| {
        if !args.parts.is_empty() && !args.parts.contains(&item.role)
            || project.as_ref().is_some_and(|name| *name != item.project)
            || args.since.is_some_and(|since| seconds(&item.time).is_none_or(|time| time < since))
        {
            return None;
        }
        let at = item.text.find(&args.pattern)?;
        Some(Match {
            fragment: fragment(&item.text, at..at + args.pattern.len()),
            time: item.time,
            project: item.project,
            session: item.session,
            role: item.role,
            tool: item.tool,
            file: source.path.clone(),
            key: item.key,
        })
    });
    matches.sort_by(|a, b| b.time.cmp(&a.time));
    let mut seen = HashSet::new();
    matches.retain(|found| seen.insert((found.role, found.key.clone())));
    let limit = usize::try_from(args.limit).unwrap_or(usize::MAX);
    let rest = matches.len().saturating_sub(limit);
    matches.truncate(limit);
    if ctx.json {
        return print_json(&json!({ "matches": matches, "rest": rest }));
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
    match (matches.is_empty(), rest) {
        (true, _) => println!("no matches in {} files", sources.len()),
        (false, 0) => {}
        (false, rest) => {
            println!("{rest} more: narrow with --since, --project or --in, or raise --limit")
        }
    }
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

/// About 160 characters of `text` around the match, whitespace folded into single spaces.
fn fragment(text: &str, found: Range<usize>) -> String {
    let start = text[..found.start].char_indices().rev().nth(59).map_or(0, |(at, _)| at);
    let end = text[start..].char_indices().nth(160).map_or(text.len(), |(at, _)| start + at);
    let end = end.max(found.end);
    let mut line = text[start..end].split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        line.insert(0, '…');
    }
    if end < text.len() {
        line.push('…');
    }
    line
}

/// `--since`: the UTC Unix time it starts at.
fn since(value: &str) -> Result<u64, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let ago = |count: &str, unit: u64| Some(now.saturating_sub(count.parse::<u64>().ok()? * unit));
    let start = match (value.strip_suffix('d'), value.strip_suffix('h')) {
        (Some(days), _) => ago(days, 86_400),
        (_, Some(hours)) => ago(hours, 3_600),
        _ => seconds(&format!("{value}T00:00:00")).filter(|_| value.len() == 10),
    };
    start.ok_or_else(|| format!("expected 14d, 12h or a date such as 2026-10-20, got {value}"))
}

/// The Unix time of a UTC timestamp such as `2026-10-28T21:57:45.864Z`.
fn seconds(time: &str) -> Option<u64> {
    let number = |range: Range<usize>| time.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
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
