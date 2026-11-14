//! The turns of Claude Code, Codex and OpenCode transcripts with their token usage, behind
//! `kit sessions cost`. A turn is one request to the model: its tokens, its model, the tool
//! calls it issued and the size of what they returned. Like `transcripts`, it only reads.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::ptr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

use crate::sessions::{agent_meta, agent_name, session_id};
use crate::transcripts::{self, Kind, Source, project};

/// The tokens of a turn, or of a sum of turns.
#[derive(Clone, Copy, Default, Serialize)]
pub struct Tokens {
    /// Input read past the cache.
    pub input: u64,
    /// Input written to the cache for 5 minutes and for an hour.
    pub write_5m: u64,
    pub write_1h: u64,
    /// Input read from the cache.
    pub read: u64,
    pub output: u64,
}

impl Tokens {
    /// The context the request sent: its whole input.
    pub fn context(&self) -> u64 {
        self.input + self.write_5m + self.write_1h + self.read
    }

    pub fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.write_5m += other.write_5m;
        self.write_1h += other.write_1h;
        self.read += other.read;
        self.output += other.output;
    }
}

/// A tool call a turn issued.
pub struct Call {
    /// The key `transcripts` gives its command item, so `show` finds its entry.
    pub id: String,
    pub tool: String,
    /// The bytes of its result's text, as `transcripts::output` reads it; 0 without one. An
    /// image in a result counts 0.
    pub output: u64,
    /// A shell call's command line, the commands of a Codex `exec` call one per line: what
    /// `transcripts` marks `shell`. None for other tools.
    pub command: Option<String>,
}

pub struct Turn {
    /// Counts the turn once across the files that hold a copy of it: Claude's message id, an
    /// OpenCode message id, or a Codex request's time and running total.
    pub key: String,
    /// Its UTC timestamp, `2026-10-28T21:57:45.864Z`.
    pub time: String,
    pub project: String,
    pub model: String,
    pub tokens: Tokens,
    /// Claude's fast mode, which costs twice the price.
    pub fast: bool,
    pub calls: Vec<Call>,
    /// The first turn after a compaction in its file, whose context starts anew.
    pub compacted: bool,
}

/// Dollars per million tokens: input, 5-minute and 1-hour cache writes, cache reads, output.
/// Anthropic's public prices of 2026-11-14 (platform.claude.com/docs/en/about-claude/pricing).
/// A model id takes the longest prefix it starts with.
const PRICES: [(&str, [f64; 5]); 18] = [
    ("claude-fable-5-2", [8.0, 10.0, 16.0, 0.2, 40.0]),
    ("claude-mythos-5-2", [8.0, 10.0, 16.0, 0.2, 40.0]),
    ("claude-fable-5-1", [10.0, 12.5, 20.0, 0.25, 50.0]),
    ("claude-mythos-5-1", [10.0, 12.5, 20.0, 0.25, 50.0]),
    ("claude-fable-5", [10.0, 12.5, 20.0, 1.0, 50.0]),
    ("claude-mythos-5", [10.0, 12.5, 20.0, 1.0, 50.0]),
    ("claude-opus-5-5", [4.0, 5.0, 8.0, 0.2, 20.0]),
    ("claude-opus-5", [5.0, 6.25, 10.0, 0.5, 25.0]),
    ("claude-opus-4-8", [5.0, 6.25, 10.0, 0.5, 25.0]),
    ("claude-opus-4-7", [5.0, 6.25, 10.0, 0.5, 25.0]),
    ("claude-opus-4-6", [5.0, 6.25, 10.0, 0.5, 25.0]),
    ("claude-opus-4-5", [5.0, 6.25, 10.0, 0.5, 25.0]),
    // Opus 4 and 4.1.
    ("claude-opus-4", [15.0, 18.75, 30.0, 1.5, 75.0]),
    ("claude-sonnet-5-5", [2.0, 2.5, 4.0, 0.1, 10.0]),
    ("claude-sonnet-5", [2.0, 2.5, 4.0, 0.2, 10.0]),
    ("claude-sonnet-4", [3.0, 3.75, 6.0, 0.3, 15.0]),
    ("claude-haiku-5-5", [0.1, 0.125, 0.2, 0.01, 0.5]),
    ("claude-haiku-4", [1.0, 1.25, 2.0, 0.1, 5.0]),
];

/// The price of one unit: an Opus 5.5 input token.
const UNIT: f64 = 4.0;

/// The prices of a model and the id they belong to; `exact` is false for an id no prefix
/// names, which takes its family's current model (Fable 5.2 for `mythos` too), else Opus 5.5:
/// `<synthetic>`, Codex's and OpenCode's models.
pub struct Price {
    pub of: &'static str,
    pub exact: bool,
    per: [f64; 5],
}

pub fn price(model: &str) -> Price {
    let named = PRICES.iter().filter(|(id, _)| starts(model, id)).max_by_key(|(id, _)| id.len());
    if let Some((of, per)) = named {
        return Price { of, exact: true, per: *per };
    }
    let families = [
        ("fable", "claude-fable-5-2"),
        ("mythos", "claude-fable-5-2"),
        ("opus", "claude-opus-5-5"),
        ("sonnet", "claude-sonnet-5-5"),
        ("haiku", "claude-haiku-5-5"),
    ];
    let family = families.iter().find(|(name, _)| model.contains(name));
    let current = family.map_or("claude-opus-5-5", |(_, id)| id);
    let (of, per) = PRICES.iter().find(|(id, _)| *id == current).copied().unwrap_or(PRICES[6]);
    Price { of, exact: false, per }
}

/// Whether `model` is `id` or a longer id of it: `claude-opus-4` takes `claude-opus-4-1` and
/// `claude-opus-4-20250514`, and no `claude-opus-45`.
fn starts(model: &str, id: &str) -> bool {
    model.strip_prefix(id).is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
}

impl Turn {
    /// The turn's weighted units: each kind of token at its model's price over an Opus 5.5
    /// input token's, twice that in fast mode, five times for Haiku 5.5 past 100K of context.
    pub fn units(&self) -> f64 {
        let t = &self.tokens;
        let counts = [t.input, t.write_5m, t.write_1h, t.read, t.output];
        counts.iter().zip(self.weights()).map(|(n, weight)| *n as f64 * weight).sum()
    }

    /// The units of one token of each kind in this turn: input, 5-minute and 1-hour cache
    /// writes, cache reads, output.
    fn weights(&self) -> [f64; 5] {
        let price = price(&self.model);
        let fast = if self.fast { 2.0 } else { 1.0 };
        let long = price.of == "claude-haiku-5-5" && self.tokens.context() > 100_000;
        let long = if long { 5.0 } else { 1.0 };
        price.per.map(|per| per / UNIT * fast * long)
    }
}

/// What a tool call cost, in units: its share of the turn that issued it, and its output kept
/// in the agent's context by the turns after that. `unread` marks a sum that misses a call
/// whose transcript could not be read for its units.
#[derive(Clone, Copy, Default)]
pub struct Spent {
    pub turn: f64,
    pub kept: f64,
    pub unread: bool,
}

impl Spent {
    pub fn total(&self) -> f64 {
        self.turn + self.kept
    }

    pub fn add(&mut self, other: Spent, share: f64) {
        self.turn += other.turn * share;
        self.kept += other.kept * share;
        self.unread |= other.unread;
    }
}

/// The tokens an output of so many bytes takes in the context, about four bytes a token.
const BYTES_PER_TOKEN: f64 = 4.0;

impl Agent {
    /// Each tool call's units, by call id. A turn's units go to the calls it issued, split
    /// evenly. A call's output, its bytes over four in tokens, is a cache write in the next turn
    /// (plain input when that turn wrote no cache, as Codex's turns do) and a cache read in each
    /// one after it, at those turns' prices, up to the end of the file or the next compaction.
    pub fn spent(&self) -> Vec<(&str, Spent)> {
        let turns = &self.turns;
        let same = |at: usize| turns.get(at).is_some_and(|turn| !turn.compacted);
        // What a token in the context costs from turn `at` to the end of its stretch.
        let mut reads = vec![0.0; turns.len() + 1];
        for at in (0..turns.len()).rev() {
            let rest = if same(at + 1) { reads[at + 1] } else { 0.0 };
            reads[at] = turns[at].weights()[3] + rest;
        }
        let mut spent = Vec::new();
        for (at, turn) in turns.iter().enumerate() {
            if turn.calls.is_empty() {
                continue;
            }
            let share = turn.units() / turn.calls.len() as f64;
            let kept = if same(at + 1) {
                let next = &turns[at + 1];
                let weights = next.weights();
                let tokens = &next.tokens;
                let write = match (tokens.write_5m, tokens.write_1h) {
                    (0, 0) => weights[0],
                    (minutes, hour) if hour > minutes => weights[2],
                    _ => weights[1],
                };
                write + if same(at + 2) { reads[at + 2] } else { 0.0 }
            } else {
                0.0
            };
            for call in &turn.calls {
                let tokens = call.output as f64 / BYTES_PER_TOKEN;
                spent.push((
                    call.id.as_str(),
                    Spent { turn: share, kept: tokens * kept, unread: false },
                ));
            }
        }
        spent
    }
}

/// Every source's turns, read on every core, and the sources that could not be read with the
/// error. The agents come in one order, the most turns first, then by session and agent, so
/// that a turn or a call copied into several files counts in the first file that holds it (a
/// resumed session's newest, which keeps an output in its context longest), whatever the
/// threads did. The shell calls' command lines come with them when `commands` asks.
pub fn read_all<'a>(
    sources: &[&'a Source],
    home: &str,
    commands: bool,
) -> (Vec<Agent>, Vec<(&'a Source, io::Error)>) {
    let read = transcripts::parallel(sources, |source, read| {
        read.push((*source, self::read(source, home, commands)));
    });
    let (mut agents, mut failed) = (Vec::new(), Vec::new());
    for (source, result) in read {
        match result {
            Ok(agent) => agents.push(agent),
            Err(error) => failed.push((source, error)),
        }
    }
    agents.sort_by(|a, b| {
        let (a_turns, b_turns) =
            (std::cmp::Reverse(a.turns.len()), std::cmp::Reverse(b.turns.len()));
        (a_turns, &a.session, &a.agent, &a.path).cmp(&(b_turns, &b.session, &b.agent, &b.path))
    });
    (agents, failed)
}

/// The units of the tool calls in some transcripts, by call id, and the transcripts that could
/// not be read for them.
pub struct Units<'a> {
    calls: HashMap<String, Spent>,
    unread: Vec<&'a Source>,
}

/// The units of every tool call in the sources, each call counted in the first agent of
/// `read_all` that holds it.
pub fn spent<'a>(sources: &[&'a Source], home: &str) -> Units<'a> {
    let (agents, failed) = read_all(sources, home, false);
    let mut calls = HashMap::new();
    for agent in &agents {
        for (id, spent) in agent.spent() {
            calls.entry(id.to_owned()).or_insert(spent);
        }
    }
    Units { calls, unread: failed.into_iter().map(|(source, _)| source).collect() }
}

impl Units<'_> {
    /// What the calls of these item keys cost, each call once (a Codex patch is part of its
    /// `exec` call); a key found in `source` without units is marked unread when that
    /// transcript could not be read.
    pub fn of<'k>(&self, keys: impl IntoIterator<Item = &'k str>, source: &Source) -> Spent {
        let mut calls = HashSet::new();
        let mut sum = Spent::default();
        for key in keys {
            let call = transcripts::call_of(key);
            if !calls.insert(call) {
                continue;
            }
            match self.calls.get(call) {
                Some(spent) => sum.add(*spent, 1.0),
                None => sum.unread |= self.unread.iter().any(|unread| ptr::eq(*unread, source)),
            }
        }
        sum
    }

    /// Warns once when transcripts could not be read for the units, which `sessions` has read
    /// before and warned about when it failed then.
    pub fn warn(&self) {
        if !self.unread.is_empty() {
            let count = self.unread.len();
            eprintln!("kit: {count} transcripts could not be read for units; their rows show `?`");
        }
    }
}

/// One agent's transcript: a session's own file, a Claude subagent's, a Codex session or an
/// OpenCode session.
pub struct Agent {
    pub kind: Kind,
    /// The top session's id.
    pub session: String,
    /// A subagent's id (`agent-<id>`, a child `ses_…`); None for a main session.
    pub agent: Option<String>,
    /// Its title, else its first prompt.
    pub title: String,
    /// Its turns in file order.
    pub turns: Vec<Turn>,
    /// Its source's path: an OpenCode session's is the database's joined with the session id,
    /// so each agent has its own.
    pub path: PathBuf,
}

/// One transcript's turns, with the shell calls' command lines when `commands` asks for them;
/// an error when the file cannot be read.
pub fn read(source: &Source, home: &str, commands: bool) -> io::Result<Agent> {
    let mut agent = Agent {
        kind: source.kind,
        session: session_id(&source.path).to_owned(),
        agent: agent_name(source),
        title: String::new(),
        turns: Vec::new(),
        path: source.path.clone(),
    };
    match source.kind {
        Kind::Claude => claude(source, home, commands, &mut agent)?,
        Kind::Codex => codex(source, home, commands, &mut agent)?,
        Kind::OpenCode => opencode(source, commands, &mut agent),
    }
    Ok(agent)
}

#[derive(Deserialize)]
struct ClaudeLine<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    timestamp: Option<String>,
    cwd: Option<String>,
    #[serde(rename = "sessionId")]
    session: Option<String>,
    #[serde(rename = "isMeta")]
    meta: Option<bool>,
    #[serde(rename = "isCompactSummary")]
    compact: Option<bool>,
    #[serde(rename = "requestId")]
    request: Option<String>,
    #[serde(borrow)]
    message: Option<ClaudeMessage<'a>>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    id: Option<String>,
    model: Option<String>,
    usage: Option<ClaudeUsage>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation: Option<Creation>,
    speed: Option<String>,
}

#[derive(Deserialize)]
struct Creation {
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type", borrow)]
    kind: Cow<'a, str>,
    id: Option<String>,
    name: Option<String>,
    tool_use_id: Option<String>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    text: Option<String>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
}

/// A Claude file: an assistant message is several lines, one per content block, each with the
/// usage so far, so a turn takes the largest of each count. Titles come from `ai-title` and
/// `custom-title` lines, the latest of each, a custom one first.
fn claude(source: &Source, home: &str, commands: bool, agent: &mut Agent) -> io::Result<()> {
    let mut reader = transcripts::lines(&source.path)?;
    let mut turns: HashMap<String, usize> = HashMap::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let (mut ai_title, mut custom_title, mut prompt) = (None, None, None);
    let mut compacted = false;
    let mut line = Vec::new();
    while {
        line.clear();
        io::BufRead::read_until(&mut reader, b'\n', &mut line)? > 0
    } {
        // Lines such as `api-request-blob` hold no turn.
        let kept: [&[u8]; 4] = [b"user\"", b"assistant\"", b"ai-title\"", b"custom-title\""];
        if transcripts::skipped(&line, &kept) {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<ClaudeLine>(&line) else { continue };
        match parsed.kind.as_deref() {
            Some("ai-title") => ai_title = parsed.ai_title.or(ai_title),
            Some("custom-title") => custom_title = parsed.custom_title.or(custom_title),
            Some("assistant") => {
                let Some(message) = parsed.message else { continue };
                let Some(usage) = message.usage else { continue };
                let model = message.model.unwrap_or_default();
                let write = usage.cache_creation_input_tokens.unwrap_or_default();
                let (input, read) = (usage.input_tokens, usage.cache_read_input_tokens);
                let (input, read) = (input.unwrap_or_default(), read.unwrap_or_default());
                // Without an id, the lines of one message share its session, model and input
                // counts, which differ between its requests as the context grows.
                let key = message.id.or(parsed.request).unwrap_or_else(|| {
                    let session = parsed.session.as_deref().unwrap_or_default();
                    format!("{session}:{model}:{input}:{write}:{read}")
                });
                // A subagent's lines hold its session's id; a resumed session's file keeps its
                // own, which the lines it copied do not hold.
                if let Some(session) = parsed.session.filter(|_| agent.agent.is_some()) {
                    agent.session = session;
                }
                let hour =
                    usage.cache_creation.and_then(|created| created.ephemeral_1h_input_tokens);
                let hour = hour.unwrap_or_default().min(write);
                let tokens = Tokens {
                    input,
                    write_5m: write - hour,
                    write_1h: hour,
                    read,
                    output: usage.output_tokens.unwrap_or_default(),
                };
                let at = *turns.entry(key.clone()).or_insert_with(|| {
                    agent.turns.push(Turn {
                        key,
                        time: parsed.timestamp.unwrap_or_default(),
                        project: project(parsed.cwd.as_deref().unwrap_or_default(), home),
                        model,
                        tokens: Tokens::default(),
                        fast: false,
                        calls: Vec::new(),
                        compacted: std::mem::take(&mut compacted),
                    });
                    agent.turns.len() - 1
                });
                let turn = &mut agent.turns[at];
                let most = |a: &mut u64, b: u64| *a = (*a).max(b);
                most(&mut turn.tokens.input, tokens.input);
                most(&mut turn.tokens.write_5m, tokens.write_5m);
                most(&mut turn.tokens.write_1h, tokens.write_1h);
                most(&mut turn.tokens.read, tokens.read);
                most(&mut turn.tokens.output, tokens.output);
                turn.fast |= usage.speed.as_deref() == Some("fast");
                for block in blocks(message.content) {
                    if block.kind == "tool_use"
                        && let Some(id) = block.id
                    {
                        calls.insert(id.clone(), (at, turn.calls.len()));
                        let tool = block.name.unwrap_or_default();
                        let input = block.input.filter(|_| commands && tool == "Bash");
                        let command = value(input)["command"].as_str().map(str::to_owned);
                        turn.calls.push(Call { id, tool, output: 0, command });
                    }
                }
            }
            Some("user") => {
                let Some(message) = parsed.message else { continue };
                let Some(content) = message.content else { continue };
                // Injected lines and the summary that continues a compacted session.
                let typed = parsed.meta != Some(true) && parsed.compact != Some(true);
                compacted |= parsed.compact == Some(true);
                if typed && prompt.is_none() {
                    prompt = serde_json::from_str::<String>(content.get()).ok();
                }
                for block in blocks(Some(content)) {
                    if block.kind == "text" && typed && prompt.is_none() {
                        prompt = block.text;
                        continue;
                    }
                    let id = block.tool_use_id.filter(|_| block.kind == "tool_result");
                    if let Some(&(turn, call)) = id.and_then(|id| calls.get(&id)) {
                        let bytes = transcripts::output(&value(block.content)).len();
                        agent.turns[turn].calls[call].output = bytes as u64;
                    }
                }
            }
            _ => {}
        }
    }
    let meta = agent.agent.as_ref().and_then(|_| agent_meta(&source.path));
    let meta = meta.map(|(kind, description)| format!("{kind}: {description}"));
    agent.title = custom_title.or(ai_title).or(meta).or(prompt).unwrap_or_default();
    Ok(())
}

/// A message's content blocks; none for a string or what does not parse.
fn blocks(content: Option<&RawValue>) -> Vec<Block<'_>> {
    let content = content.map(RawValue::get).filter(|raw| raw.starts_with('['));
    content.and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default()
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    timestamp: Option<String>,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

/// The fields of the payloads `codex` reads; the rest are skipped unbuilt.
#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(rename = "type", borrow)]
    kind: Option<Cow<'a, str>>,
    id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    #[serde(borrow)]
    thread_source: Option<Cow<'a, str>>,
    #[serde(borrow)]
    source: Option<&'a RawValue>,
    call_id: Option<String>,
    name: Option<String>,
    /// A `function_call`'s arguments as a JSON string, a `custom_tool_call`'s input.
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    #[serde(borrow)]
    role: Option<Cow<'a, str>>,
    #[serde(borrow)]
    output: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    info: Option<CodexInfo>,
}

#[derive(Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexUsage>,
    last_token_usage: Option<CodexUsage>,
}

#[derive(Deserialize)]
struct CodexUsage {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

/// A raw JSON value built, Null when absent or invalid.
fn value(raw: Option<&RawValue>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok()).unwrap_or_default()
}

/// A raw JSON string's text; empty for anything else.
fn string(raw: Option<&RawValue>) -> String {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok()).unwrap_or_default()
}

/// A Codex file: each `token_count` event whose running total grew is a turn, with the calls
/// made since the one before. The model comes from `turn_context`. A session whose
/// `thread_source` is other than `user` is a subagent, of the session its
/// `source.subagent.thread_spawn.parent_thread_id` names.
fn codex(source: &Source, home: &str, commands: bool, agent: &mut Agent) -> io::Result<()> {
    let mut reader = transcripts::lines(&source.path)?;
    let (mut model, mut cwd, mut total) = (String::new(), String::new(), None);
    let mut pending: Vec<Call> = Vec::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let (mut started, mut compacted) = (false, false);
    let mut line = Vec::new();
    while {
        line.clear();
        io::BufRead::read_until(&mut reader, b'\n', &mut line)? > 0
    } {
        let Ok(parsed) = serde_json::from_slice::<CodexLine>(&line) else { continue };
        let (Some(kind), Some(payload)) = (parsed.kind.as_deref(), parsed.payload) else {
            continue;
        };
        if kind == "compacted" {
            compacted = true;
            continue;
        }
        if !matches!(kind, "session_meta" | "turn_context" | "response_item" | "event_msg") {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<CodexPayload>(payload.get()) else { continue };
        match (kind, payload.kind.as_deref()) {
            // A forked session repeats its parent's meta line after its own.
            ("session_meta", _) if !started => {
                started = true;
                if let Some(id) = payload.id {
                    agent.session = id;
                }
                cwd = payload.cwd.unwrap_or_default();
                if payload.thread_source.as_deref().unwrap_or("user") != "user" {
                    agent.agent = Some(agent.session.clone());
                    let spawn = value(payload.source);
                    let parent = spawn.pointer("/subagent/thread_spawn/parent_thread_id");
                    if let Some(parent) = parent.and_then(Value::as_str) {
                        agent.session = parent.to_owned();
                    }
                }
            }
            ("turn_context", _) => {
                model = payload.model.unwrap_or_default();
                if let Some(dir) = payload.cwd {
                    cwd = dir;
                }
            }
            ("response_item", Some(call @ ("function_call" | "custom_tool_call"))) => {
                let tool = payload.name.unwrap_or_default();
                // The shell calls `transcripts` marks, read as it reads them: `exec_command`, an
                // `exec` call's commands.
                let command = match (commands, call, tool.as_str()) {
                    (true, "function_call", "exec_command") => {
                        Some(transcripts::function_call(&string(payload.arguments)))
                    }
                    (true, "custom_tool_call", "exec") => {
                        transcripts::exec_commands(&string(payload.input))
                    }
                    _ => None,
                };
                let id = payload.call_id.unwrap_or_default();
                pending.push(Call { id, tool, output: 0, command });
            }
            ("response_item", Some("function_call_output" | "custom_tool_call_output")) => {
                let call = payload.call_id.as_deref().and_then(|id| calls.get(id));
                if let Some(&(turn, call)) = call {
                    let bytes = transcripts::output(&value(payload.output)).len() as u64;
                    agent.turns[turn].calls[call].output = bytes;
                }
            }
            ("response_item", Some("message"))
                if agent.title.is_empty() && payload.role.as_deref() == Some("user") =>
            {
                let message = transcripts::output(&value(payload.content));
                if !transcripts::INJECTED.iter().any(|lead| message.starts_with(lead)) {
                    agent.title = message;
                }
            }
            ("event_msg", Some("token_count")) => {
                let Some(info) = payload.info else { continue };
                let running = info.total_token_usage.and_then(|usage| usage.total_tokens);
                let Some(last) = info.last_token_usage else { continue };
                if running.is_none() || running == total {
                    continue;
                }
                total = running;
                let (read, write) = (last.cached_input_tokens, last.cache_write_input_tokens);
                let (read, write) = (read.unwrap_or_default(), write.unwrap_or_default());
                let tokens = Tokens {
                    input: last.input_tokens.unwrap_or_default().saturating_sub(read + write),
                    write_5m: write,
                    write_1h: 0,
                    read,
                    output: last.output_tokens.unwrap_or_default(),
                };
                let at = agent.turns.len();
                for (n, call) in pending.iter().enumerate() {
                    calls.insert(call.id.clone(), (at, n));
                }
                let time = parsed.timestamp.unwrap_or_default();
                agent.turns.push(Turn {
                    key: format!("{time}:{}", running.unwrap_or_default()),
                    time,
                    project: project(&cwd, home),
                    model: model.clone(),
                    tokens,
                    fast: false,
                    calls: std::mem::take(&mut pending),
                    compacted: std::mem::take(&mut compacted),
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// An OpenCode session: each assistant message with `tokens` is a turn, its `tool` parts its
/// calls. A child session is a subagent.
fn opencode(source: &Source, commands: bool, agent: &mut Agent) {
    let Some(session) = &source.session else { return };
    agent.session = session.root().to_owned();
    agent.agent = (!session.parents.is_empty()).then(|| session.id.clone());
    agent.title = session.title.clone();
    let mut compacted = false;
    for (id, kind, created, data) in session.messages() {
        let Ok(data) = serde_json::from_slice::<Value>(data) else { continue };
        if kind == "user" && agent.title.is_empty() {
            agent.title = data["text"].as_str().unwrap_or_default().to_owned();
        }
        compacted |= kind == "compaction";
        let tokens = &data["tokens"];
        if kind != "assistant" || !tokens.is_object() {
            continue;
        }
        let count = |value: &Value| value.as_u64().unwrap_or_default();
        let model = data["modelID"].as_str().or(data["model"]["modelID"].as_str());
        let millis = data["time"]["created"].as_i64().or(created);
        // A call's id is the one `transcripts` gives its command.
        let parts = data["content"].as_array().into_iter().flatten().enumerate();
        let calls = parts.filter(|(_, part)| part["type"] == "tool").map(|(at, part)| {
            let tool = part["name"].as_str().unwrap_or_default().to_owned();
            let command = part["state"]["input"]["command"].as_str();
            let command = command.filter(|_| commands && tool == "shell").map(str::to_owned);
            Call {
                id: transcripts::part_key(id, at),
                tool,
                output: transcripts::output(&part["state"]["content"]).len() as u64,
                command,
            }
        });
        agent.turns.push(Turn {
            key: id.to_owned(),
            time: millis.map(transcripts::utc).unwrap_or_default(),
            project: session.project().to_owned(),
            model: model.unwrap_or_default().to_owned(),
            tokens: Tokens {
                input: count(&tokens["input"]),
                write_5m: count(&tokens["cache"]["write"]),
                write_1h: 0,
                read: count(&tokens["cache"]["read"]),
                output: count(&tokens["output"]) + count(&tokens["reasoning"]),
            },
            fast: false,
            calls: calls.collect(),
            compacted: std::mem::take(&mut compacted),
        });
    }
}
