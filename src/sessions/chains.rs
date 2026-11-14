//! `kit sessions chains`: the pairs and triples of consecutive turns of one agent that each
//! issued one tool call, keyed by tool, program and subcommand and ranked by the units they
//! spent. A frequent chain is a candidate for one command.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use anyhow::Result;
use regex::Regex;
use serde::Serialize;
use serde_json::json;

use super::cost::{count, first_copy, label, short, tool, whole};
use super::{Remote, Scope, Since, command_name, gaps, limit, numbers, pattern, place, seconds};
use crate::Ctx;
use crate::output::print_json;
use crate::project::home;
use crate::transcripts::{self, Kind, Role, Source};
use crate::usage::{self, Agent, Call, Turn};
use crate::{sessions, shell};

/// The examples a chain keeps, the dearest of different agents.
const EXAMPLES: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Agents {
    All,
    Main,
    Sub,
}

#[derive(clap::Args)]
pub struct Args {
    /// The last N days (14d) or hours (12h), or since a UTC date (2026-10-20).
    #[arg(long, value_name = "WHEN", value_parser = sessions::since, default_value = "14d")]
    pub(super) since: Since,
    /// Whose turns: main sessions', subagents' or both.
    #[arg(long, value_enum, default_value_t = Agents::All)]
    pub(super) agents: Agents,
    /// Keep only the chains with a step this regular expression finds: in a shell step's main
    /// command as `cmds --match` reads it, or in another step's tool name.
    #[arg(long = "match", value_name = "REGEX", value_parser = pattern)]
    pub(super) matching: Option<Regex>,
    /// How many pairs and how many triples to print.
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..))]
    pub(super) limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    pub(super) all: bool,
    #[command(flatten)]
    pub(super) remote: Remote,
}

/// A step before the subcommand rule: a shell call's program and subcommand, else its tool.
enum Raw {
    Shell(String, Option<String>),
    Tool(String),
}

/// A step, its units, whether `--match` found it and its turn, before the labels are known.
type Pending = (Raw, f64, bool, usize);

/// A turn with one call, as a chain counts it.
struct Step {
    label: u32,
    units: f64,
    /// Whether `--match` found it, true without `--match`.
    matched: bool,
    turn: usize,
}

#[derive(Default)]
struct Chain {
    count: u64,
    units: f64,
    /// The units, agent and first turn of the dearest instances.
    examples: Vec<(f64, usize, usize)>,
}

impl Chain {
    fn add(&mut self, units: f64, agent: usize, turn: usize) {
        self.count += 1;
        self.units += units;
        match self.examples.iter_mut().find(|example| example.1 == agent) {
            Some(same) if units > same.0 => *same = (units, agent, turn),
            Some(_) => {}
            None => self.examples.push((units, agent, turn)),
        }
        self.examples.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));
        self.examples.truncate(EXAMPLES);
    }
}

#[derive(Serialize)]
struct Row {
    steps: Vec<String>,
    count: u64,
    #[serde(serialize_with = "whole")]
    units: f64,
    examples: Vec<Example>,
}

#[derive(Serialize)]
struct Example {
    session: String,
    agent: Option<String>,
    /// The entry of the chain's first call in the agent's file, as `show` numbers it.
    entry: Option<u64>,
    #[serde(serialize_with = "whole")]
    units: f64,
    /// The command that opens that entry.
    show: String,
}

pub(super) fn run(ctx: &Ctx, args: Args, scope: &Scope) -> Result<()> {
    let sources = sessions::sources(Some(args.since.start))?;
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    let mut agents: Vec<(&Source, Agent)> =
        transcripts::parallel(&sources, |source, read| match usage::read(source, &home, true) {
            Ok(agent) => read.push((source, agent)),
            Err(error) => eprintln!("kit: {}: {error}", source.path.display()),
        });
    // A turn copied into several files counts once, in the file `cost` counts it in.
    agents.sort_by(|a, b| first_copy(&a.1, &b.1));
    let mut seen = HashSet::new();
    let (mut turns, mut single, mut units, mut counted) = (0u64, 0u64, 0.0, 0usize);
    let mut programs: HashMap<String, (u64, u64)> = HashMap::new();
    let mut runs: Vec<(usize, Vec<Option<Pending>>)> = Vec::new();
    for (at, (_, agent)) in agents.iter().enumerate() {
        let wanted = match args.agents {
            Agents::All => true,
            Agents::Main => agent.agent.is_none(),
            Agents::Sub => agent.agent.is_some(),
        };
        if !wanted {
            continue;
        }
        let (mut steps, before) = (Vec::with_capacity(agent.turns.len()), turns);
        for (index, turn) in agent.turns.iter().enumerate() {
            if !kept(&mut seen, agent.kind, turn, scope, args.since.start) {
                steps.push(None);
                continue;
            }
            let spent = turn.units();
            (turns, units) = (turns + 1, units + spent);
            let [call] = turn.calls.as_slice() else {
                steps.push(None);
                continue;
            };
            single += 1;
            let (raw, matched) = raw(call, args.matching.as_ref());
            if let Raw::Shell(program, sub) = &raw {
                let share = programs.entry(program.clone()).or_default();
                (share.0, share.1) = (share.0 + 1, share.1 + u64::from(sub.is_some()));
            }
            steps.push(Some((raw, spent, matched, index)));
        }
        counted += usize::from(turns > before);
        runs.push((at, steps));
    }
    // The labels, each once: `grep`, `git show`, `Read`.
    let mut labels: Vec<String> = Vec::new();
    let mut ids: HashMap<String, u32> = HashMap::new();
    let mut chains: HashMap<Vec<u32>, Chain> = HashMap::new();
    for (at, steps) in runs {
        let steps: Vec<Option<Step>> = steps
            .into_iter()
            .map(|step| {
                let (raw, units, matched, turn) = step?;
                let name = match raw {
                    Raw::Shell(program, sub) => {
                        command_name(&program, sub.as_deref(), programs[&program])
                    }
                    Raw::Tool(tool) => tool,
                };
                let label = *ids.entry(name).or_insert_with_key(|name| {
                    labels.push(name.clone());
                    (labels.len() - 1) as u32
                });
                Some(Step { label, units, matched, turn })
            })
            .collect();
        for n in [2, 3] {
            for window in steps.windows(n) {
                let Some(window) = window.iter().map(Option::as_ref).collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                if !window.iter().any(|step| step.matched) {
                    continue;
                }
                let key = window.iter().map(|step| step.label).collect();
                let spent = window.iter().map(|step| step.units).sum();
                chains.entry(key).or_default().add(spent, at, window[0].turn);
            }
        }
    }
    let mut ranked: Vec<(Vec<u32>, Chain)> = chains.into_iter().collect();
    ranked.sort_by(|(a_key, a), (b_key, b)| {
        let names = |key: &[u32]| key.iter().map(|id| &labels[*id as usize]).collect::<Vec<_>>();
        (b.units.total_cmp(&a.units))
            .then(b.count.cmp(&a.count))
            .then_with(|| names(a_key).cmp(&names(b_key)))
    });
    let (pairs, triples): (Vec<_>, Vec<_>) =
        ranked.into_iter().partition(|(key, _)| key.len() == 2);
    let (pairs, rest_pairs) = limit(pairs, args.limit);
    let (triples, rest_triples) = limit(triples, args.limit);
    // The entry numbers of the examples printed, from their files read again.
    let first = |agent: usize, turn: usize| -> (&Source, &Call) {
        let (source, agent) = &agents[agent];
        (source, &agent.turns[turn].calls[0])
    };
    let wanted = pairs.iter().chain(&triples).flat_map(|(_, chain)| &chain.examples);
    let wanted = wanted.map(|&(_, agent, turn)| {
        let (source, call) = first(agent, turn);
        (&source.path, Role::Command, &call.id)
    });
    let entries = numbers(&sources, wanted);
    let row = |(key, chain): (Vec<u32>, Chain)| Row {
        steps: key.iter().map(|id| labels[*id as usize].clone()).collect(),
        count: chain.count,
        units: chain.units,
        examples: chain
            .examples
            .iter()
            .map(|&(units, at, turn)| {
                let (source, call) = first(at, turn);
                let agent = &agents[at].1;
                let entry = entries.get(&(source.path.clone(), Role::Command, call.id.clone()));
                Example {
                    session: agent.session.clone(),
                    agent: agent.agent.clone(),
                    entry: entry.copied(),
                    units,
                    show: opens(agent, entry.copied()),
                }
            })
            .collect(),
    };
    let pairs: Vec<Row> = pairs.into_iter().map(row).collect();
    let triples: Vec<Row> = triples.into_iter().map(row).collect();
    let who = match args.agents {
        Agents::All => "main sessions and subagents",
        Agents::Main => "main sessions",
        Agents::Sub => "subagents",
    };
    if ctx.json {
        return print_json(&json!({
            "pairs": pairs, "triples": triples, "rest_pairs": rest_pairs,
            "rest_triples": rest_triples, "turns": turns, "single": single, "agents": counted,
            "units": units.round() as u64, "of": who, "since": args.since.value,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    if pairs.is_empty() {
        println!("{}", scope.none("chains", sources.len()));
        return Ok(());
    }
    let share = (single * 100).checked_div(turns).unwrap_or_default();
    println!(
        "{who}: {} turns in {} agents, {} units; {} turns ({share}%) with one call",
        count(turns),
        count(counted as u64),
        short(units),
        count(single)
    );
    for (name, rows) in [("pairs", &pairs), ("triples", &triples)] {
        println!("{:>14} {:>7}  {name}", "units", "count");
        for row in rows {
            println!("{:>14} {:>7}  {}", short(row.units), count(row.count), row.steps.join(" → "));
            for example in &row.examples {
                println!("{:24}{}", "", example.show);
            }
        }
    }
    if rest_pairs + rest_triples > 0 {
        println!("{rest_pairs} more pairs, {rest_triples} more triples: raise --limit");
    }
    println!("since {}, {}", args.since.value, scope.read(sources.len()));
    Ok(())
}

/// Whether a turn counts, as `cost` counts it: its first copy, of the scope, since `--since`.
fn kept<'a>(
    seen: &mut HashSet<(&'static str, &'a str)>,
    kind: Kind,
    turn: &'a Turn,
    scope: &Scope,
    since: u64,
) -> bool {
    if !seen.insert((tool(kind), turn.key.as_str())) {
        return false;
    }
    if let Some(only) = scope.only() {
        if only.project != turn.project {
            return false;
        }
        only.found.store(true, Ordering::Relaxed);
    }
    seconds(&turn.time).is_some_and(|time| time >= since)
}

/// A call's step and whether `--match` finds it. A shell call is its main command: the first
/// with a program that no pipe feeds, so `cd dir && grep x f | head` is `grep`.
fn raw(call: &Call, matching: Option<&Regex>) -> (Raw, bool) {
    let commands = call.command.as_deref().map(shell::split).unwrap_or_default();
    let mut main = commands.iter().filter(|command| !command.piped);
    let main = main.find_map(|command| Some((command, shell::program(&command.words)?)));
    let Some((command, (program, sub))) = main else {
        let matched = matching.is_none_or(|regex| regex.is_match(&call.tool));
        return (Raw::Tool(call.tool.clone()), matched);
    };
    // The raw words, then the words from the program's on, as `cmds --match` reads them.
    let matched = matching.is_none_or(|regex| {
        regex.is_match(&command.words.join(" "))
            || gaps::from_program(command).is_some_and(|(_, from)| regex.is_match(&from))
    });
    (Raw::Shell(program, sub), matched)
}

/// The `kit sessions show` command that opens an example: a Claude subagent as
/// `9216e145/agent-a8893bec`, a session by its id, a Codex or OpenCode subagent by its own.
fn opens(agent: &Agent, entry: Option<u64>) -> String {
    let at = match (agent.kind, agent.agent.as_deref()) {
        (Kind::Claude, id) => place(&agent.session, id, None),
        (kind, id) => label(kind, id.unwrap_or(&agent.session), None),
    };
    match entry {
        Some(n) => format!("kit sessions show {at} --entry {n}"),
        None => format!("kit sessions show {at}"),
    }
}
