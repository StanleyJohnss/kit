//! `kit sessions cost`: where the limits went. The turns of each tool (Claude Code, Codex,
//! OpenCode, whose limits differ) in a section of their own, by project, session, agent, model
//! or day, with the split by main sessions and subagents, largest context, tool calls per turn,
//! turns that rewrote a cold cache, and the top sessions and agents.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;

use anyhow::Result;
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Remote, Scope, Since, Times, folded, limit, millis, place, seconds, since, sources, span,
};
use crate::Ctx;
use crate::output::{cut, print_json};
use crate::project::home;
use crate::transcripts::{Kind, Source};
use crate::usage::{self, Agent, Tokens, Turn};

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum By {
    Project,
    Session,
    Agent,
    Model,
    Day,
}

#[derive(clap::Args)]
pub struct Args {
    /// The last N days (14d) or hours (12h), or since a UTC date (2026-10-20).
    #[arg(long, value_name = "WHEN", value_parser = since, default_value = "14d")]
    pub(super) since: Since,
    /// What a row of the table sums.
    #[arg(long, value_enum, default_value_t = By::Project)]
    pub(super) by: By,
    /// How many rows to print, in the table and in each top list.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..))]
    pub(super) limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    pub(super) all: bool,
    #[command(flatten)]
    pub(super) remote: Remote,
}

/// A sum of turns.
#[derive(Clone, Default, Serialize)]
struct Sum {
    turns: u64,
    #[serde(flatten)]
    tokens: Tokens,
    #[serde(serialize_with = "whole")]
    units: f64,
    max_context: u64,
}

/// Units in JSON as a whole number.
pub(super) fn whole<S: serde::Serializer>(units: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(units.round() as u64)
}

impl Sum {
    fn add(&mut self, kept: &Kept) {
        self.turns += 1;
        self.tokens.add(&kept.turn.tokens);
        self.units += kept.units;
        self.max_context = self.max_context.max(kept.turn.tokens.context());
    }
}

/// A turn counted once, with what its file says around it.
struct Kept<'a> {
    agent: &'a Agent,
    turn: &'a Turn,
    units: f64,
    /// The first turn of its file, whose cache is cold by nature.
    first: bool,
    /// Milliseconds since the turn before it in its file.
    pause: Option<u64>,
}

/// A row of the table or of a top list.
#[derive(Clone, Serialize)]
struct Row {
    /// What the row sums, as printed: a project, model or day, or a session's or agent's place.
    key: String,
    /// The full ids of a session's or an agent's row.
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    /// A session's or an agent's project and title.
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(flatten)]
    sum: Sum,
}

/// A share of the section's units, with the turns and agents it counts.
#[derive(Serialize)]
struct Part {
    name: &'static str,
    /// The agents of a split by agent; None for the turns by tool calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    agents: Option<usize>,
    #[serde(flatten)]
    sum: Sum,
}

#[derive(Serialize)]
struct Cold {
    #[serde(flatten)]
    sum: Sum,
    /// The context those turns did not read from the cache: Claude's cache writes, Codex's
    /// input past the cache, which it writes without reporting it.
    uncached: u64,
    pause_median_ms: Option<u64>,
    pause_p90_ms: Option<u64>,
}

#[derive(Serialize)]
struct Section {
    tool: &'static str,
    #[serde(flatten)]
    total: Sum,
    agents: usize,
    rows: Vec<Row>,
    rest: usize,
    main: Part,
    subagents: Part,
    /// The agents by the largest context of their turns: under 100K, 100–200K, 200–400K, more.
    context: Vec<Part>,
    /// The turns with 0, 1 and 2 or more tool calls.
    calls: Vec<Part>,
    cold: Cold,
    top_sessions: Vec<Row>,
    top_agents: Vec<Row>,
    /// Models no price names, with the id whose price they took and their turns.
    estimated: Vec<Value>,
}

pub(super) fn run(ctx: &Ctx, args: Args, scope: &Scope) -> Result<()> {
    let sources = sources(Some(args.since.start))?;
    let (agents, counts) = counted(&sources, scope, args.since.start, false);
    let mut kept = Vec::new();
    for (agent, counts) in agents.iter().zip(&counts) {
        for (at, turn) in agent.turns.iter().enumerate() {
            if !counts[at] {
                continue;
            }
            let pause = at.checked_sub(1).and_then(|before| {
                Some(millis(&turn.time)?.saturating_sub(millis(&agent.turns[before].time)?))
            });
            kept.push(Kept { agent, turn, units: turn.units(), first: at == 0, pause });
        }
    }
    let sections: Vec<Section> = [Kind::Claude, Kind::Codex, Kind::OpenCode]
        .into_iter()
        .filter_map(|kind| {
            let turns: Vec<&Kept> = kept.iter().filter(|kept| kept.agent.kind == kind).collect();
            (!turns.is_empty()).then(|| section(kind, &turns, &agents, args.by, args.limit))
        })
        .collect();
    if ctx.json {
        return print_json(&json!({
            "sections": sections, "since": args.since.value,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    if sections.is_empty() {
        println!("{}", scope.none("turns", sources.len()));
        return Ok(());
    }
    for section in &sections {
        print(section, args.by);
    }
    println!("since {}, {}", args.since.value, scope.read(sources.len()));
    Ok(())
}

/// Every source's agents in `usage::read_all`'s order, the shell calls' command lines with
/// them when `commands` asks, and for each agent whether each of its turns counts: its first
/// copy among all the agents, of the scope, since `since`. `cost` and `chains` count the same
/// turns, so a split by agents adds up to the whole.
pub(super) fn counted(
    sources: &[Source],
    scope: &Scope,
    since: u64,
    commands: bool,
) -> (Vec<Agent>, Vec<Vec<bool>>) {
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    let (agents, failed) = usage::read_all(&sources.iter().collect::<Vec<_>>(), &home, commands);
    for (source, error) in failed {
        eprintln!("kit: {}: {error}", source.path.display());
    }
    let mut seen = HashSet::new();
    let counts = agents
        .iter()
        .map(|agent| {
            let counts = agent.turns.iter().map(|turn| {
                if !seen.insert((tool(agent.kind), turn.key.as_str())) {
                    return false;
                }
                if let Some(only) = scope.only() {
                    if only.project != turn.project {
                        return false;
                    }
                    only.found.store(true, Ordering::Relaxed);
                }
                seconds(&turn.time).is_some_and(|time| time >= since)
            });
            counts.collect()
        })
        .collect();
    (agents, counts)
}

pub(super) fn tool(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Claude Code",
        Kind::Codex => "Codex",
        Kind::OpenCode => "OpenCode",
    }
}

/// A session's or an agent's place as `grep` prints it, `9216e145/agent-a8893bec`. A Codex
/// id keeps 13 characters, as its first 8 are the time to about a minute, which sessions
/// started together share.
pub(super) fn label(kind: Kind, session: &str, agent: Option<&str>) -> String {
    let codex = |id: &str| id.get(..13).unwrap_or(id).to_owned();
    match (kind, agent) {
        (Kind::Codex, Some(agent)) => format!("{}/{}", codex(session), codex(agent)),
        (Kind::Codex, None) => codex(session),
        _ => place(session, agent, None),
    }
}

fn section(kind: Kind, turns: &[&Kept], agents: &[Agent], by: By, most: u64) -> Section {
    let mut total = Sum::default();
    let mut rows: HashMap<String, Sum> = HashMap::new();
    let mut sessions: HashMap<&str, Sum> = HashMap::new();
    let mut per_agent: HashMap<(&str, Option<&str>), (&Agent, Sum)> = HashMap::new();
    let mut calls: [Sum; 3] = Default::default();
    let (mut cold, mut uncached, mut pauses) = (Sum::default(), 0, Times::default());
    let mut estimated: BTreeMap<&str, (&str, u64)> = BTreeMap::new();
    for kept in turns {
        let (turn, agent) = (kept.turn, kept.agent);
        total.add(kept);
        let key = match by {
            By::Project | By::Session | By::Agent => &turn.project,
            By::Model => &turn.model,
            By::Day => turn.time.get(..10).unwrap_or_default(),
        };
        rows.entry(key.to_owned()).or_default().add(kept);
        sessions.entry(&agent.session).or_default().add(kept);
        let id = (agent.session.as_str(), agent.agent.as_deref());
        per_agent.entry(id).or_insert_with(|| (agent, Sum::default())).1.add(kept);
        calls[turn.calls.len().min(2)].add(kept);
        let tokens = &turn.tokens;
        let missed = tokens.context() - tokens.read;
        if !kept.first && missed > tokens.read {
            cold.add(kept);
            uncached += missed;
            pauses.add(kept.pause, 1);
        }
        let price = usage::price(&turn.model);
        if !price.exact {
            estimated.entry(&turn.model).or_insert((price.of, 0)).1 += 1;
        }
    }
    pauses.finish();
    // The titles and projects of sessions, from their own files; agents of other tools keep
    // their own.
    let mut titles: HashMap<&str, (&str, &str)> = HashMap::new();
    for agent in agents.iter().filter(|agent| agent.kind == kind && agent.agent.is_none()) {
        let project = agent.turns.first().map_or("", |turn| turn.project.as_str());
        titles.entry(&agent.session).or_insert((project, &agent.title));
    }
    let labeled = |session: &str, agent: Option<&str>, sum: Sum, project: &str, title: &str| Row {
        key: label(kind, session, agent),
        session: Some(session.to_owned()),
        agent: agent.map(str::to_owned),
        project: Some(project.to_owned()),
        title: Some(folded(title, 80)),
        sum,
    };
    let by_units = |a: &Row, b: &Row| {
        let ids = |row: &Row| (row.key.clone(), row.session.clone(), row.agent.clone());
        b.sum.units.total_cmp(&a.sum.units).then_with(|| ids(a).cmp(&ids(b)))
    };
    let mut parts = [("main sessions", 0, Sum::default()), ("subagents", 0, Sum::default())];
    let mut context =
        ["<100K", "100-200K", "200-400K", ">400K"].map(|name| (name, 0, Sum::default()));
    let mut top_agents = Vec::new();
    let agent_count = per_agent.len();
    for (agent, sum) in per_agent.into_values() {
        let part = &mut parts[usize::from(agent.agent.is_some())];
        let bucket = match sum.max_context {
            ..100_000 => 0,
            100_000..200_000 => 1,
            200_000..400_000 => 2,
            _ => 3,
        };
        for (_, agents, total) in [part, &mut context[bucket]] {
            *agents += 1;
            merge(total, &sum);
        }
        let project = agent.turns.first().map_or("", |turn| turn.project.as_str());
        let (session, id) = (&agent.session, agent.agent.as_deref());
        top_agents.push(labeled(session, id, sum, project, &agent.title));
    }
    top_agents.sort_by(by_units);
    let top_sessions = sessions.into_iter().map(|(session, sum)| {
        let (project, title) = titles.get(session).copied().unwrap_or_default();
        labeled(session, None, sum, project, title)
    });
    let mut top_sessions: Vec<Row> = top_sessions.collect();
    top_sessions.sort_by(by_units);
    let mut table: Vec<Row> = match by {
        By::Session => top_sessions.clone(),
        By::Agent => top_agents.clone(),
        _ => rows
            .into_iter()
            .map(|(key, sum)| Row {
                key,
                session: None,
                agent: None,
                project: None,
                title: None,
                sum,
            })
            .collect(),
    };
    // Past --limit, the newest days stay, printed in order.
    if by == By::Day {
        table.sort_by(|a, b| b.key.cmp(&a.key));
    } else {
        table.sort_by(by_units);
    }
    let (mut table, rest) = limit(table, most);
    if by == By::Day {
        table.reverse();
    }
    let part = |(name, agents, sum)| Part { name, agents: Some(agents), sum };
    let [main, subagents] = parts.map(part);
    let calls = ["0", "1", "2+"].into_iter().zip(calls);
    let calls = calls.map(|(name, sum)| Part { name, agents: None, sum });
    Section {
        tool: tool(kind),
        total,
        agents: agent_count,
        rows: table,
        rest,
        main,
        subagents,
        context: context.into_iter().map(part).collect(),
        calls: calls.collect(),
        cold: Cold {
            sum: cold,
            uncached,
            pause_median_ms: pauses.median_ms,
            pause_p90_ms: pauses.p90_ms,
        },
        top_sessions: limit(top_sessions, most).0,
        top_agents: limit(top_agents, most).0,
        estimated: estimated
            .into_iter()
            .map(|(model, (of, turns))| json!({"model": model, "priced_as": of, "turns": turns}))
            .collect(),
    }
}

fn merge(total: &mut Sum, sum: &Sum) {
    total.turns += sum.turns;
    total.tokens.add(&sum.tokens);
    total.units += sum.units;
    total.max_context = total.max_context.max(sum.max_context);
}

fn print(section: &Section, by: By) {
    let total = &section.total;
    let (turns, agents, units) =
        (count(total.turns), count(section.agents as u64), short(total.units));
    println!("{}: {turns} turns, {agents} agents, {units} units", section.tool);
    let name = match by {
        By::Project => "project",
        By::Session => "session",
        By::Agent => "agent",
        By::Model => "model",
        By::Day => "day",
    };
    // The key column fits the longest key up to 48 characters, so the places of a session's
    // OpenCode children, 41 characters, stay whole and apart.
    let keys = section.rows.iter().map(|row| row.key.chars().count());
    let width = keys.max().unwrap_or_default().clamp(24, 48);
    println!(
        "{name:<width$} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>6}",
        "turns", "input", "write5m", "write1h", "read", "output", "units", "context"
    );
    for row in &section.rows {
        let title = row.title.as_deref().filter(|title| !title.is_empty());
        let title = title.map(|title| format!("  {}", cut(title, 60))).unwrap_or_default();
        println!("{}{title}", columns(&cut(&row.key, width), width, &row.sum));
    }
    if section.rest > 0 {
        println!("{} more: raise --limit", section.rest);
    }
    let share = |units: f64| {
        if total.units > 0.0 { format!("{:.0}%", units * 100.0 / total.units) } else { "-".into() }
    };
    for part in [&section.main, &section.subagents] {
        let what = if part.name == "subagents" { "agents" } else { "sessions" };
        println!(
            "{}: {} turns in {} {what}, {} units ({})",
            part.name,
            count(part.sum.turns),
            count(part.agents.unwrap_or_default() as u64),
            short(part.sum.units),
            share(part.sum.units)
        );
    }
    let list = |parts: &[Part], what: &str| {
        let each = parts.iter().map(|part| {
            let n = part.agents.map_or(part.sum.turns, |agents| agents as u64);
            let units = short(part.sum.units);
            format!("{} {} {what} {units} ({})", part.name, count(n), share(part.sum.units))
        });
        each.collect::<Vec<_>>().join("; ")
    };
    println!("largest context: {}", list(&section.context, "agents"));
    println!("tool calls per turn: {}", list(&section.calls, "turns"));
    let cold = &section.cold;
    let pause = |millis: Option<u64>| millis.map_or_else(|| "-".to_owned(), span);
    println!(
        "cold cache: {} turns after their file's first read most of their context past the \
         cache: {} tokens, {} units ({}); pause before median {}, p90 {}",
        count(cold.sum.turns),
        short(cold.uncached as f64),
        short(cold.sum.units),
        share(cold.sum.units),
        pause(cold.pause_median_ms),
        pause(cold.pause_p90_ms)
    );
    for (name, rows) in
        [("top sessions", &section.top_sessions), ("top agents", &section.top_agents)]
    {
        println!("{name}:");
        for row in rows {
            let project = row.project.as_deref().unwrap_or_default();
            let title = folded(row.title.as_deref().unwrap_or_default(), 70);
            let (units, turns) = (short(row.sum.units), count(row.sum.turns));
            println!("  {} {project} {units} units, {turns} turns: {title}", row.key);
        }
    }
    if !section.estimated.is_empty() {
        let each = section.estimated.iter().map(|model| {
            let id = model["model"].as_str().filter(|id| !id.is_empty()).unwrap_or("(none)");
            format!(
                "{id} as {} ({} turns)",
                model["priced_as"].as_str().unwrap_or(""),
                model["turns"]
            )
        });
        println!("~ priced as the nearest family: {}", each.collect::<Vec<_>>().join(", "));
    }
}

/// A row's numbers in the table's columns.
fn columns(key: &str, width: usize, sum: &Sum) -> String {
    let t = &sum.tokens;
    let n = |value: u64| short(value as f64);
    format!(
        "{key:<width$} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>7} {:>6}",
        count(sum.turns),
        n(t.input),
        n(t.write_5m),
        n(t.write_1h),
        n(t.read),
        n(t.output),
        short(sum.units),
        n(sum.max_context)
    )
}

/// A count with thousands separated: `69,965`.
pub(super) fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (at, c) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A token count or units, short: `986`, `612K`, `45.6M`, `1,397M`. The tier is the one the
/// rounded number fits, so 999.6 is `1K` and 999,600 is `1.0M`.
pub(super) fn short(n: f64) -> String {
    let (thousands, tenths) = ((n / 1_000.0).round(), (n / 100_000.0).round());
    match n {
        _ if n.round() < 1_000.0 => format!("{n:.0}"),
        _ if thousands < 1_000.0 => format!("{thousands:.0}K"),
        _ if tenths < 1_000.0 => format!("{:.1}M", tenths / 10.0),
        _ => format!("{}M", count((n / 1_000_000.0).round() as u64)),
    }
}
