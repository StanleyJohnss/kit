//! The turns of Claude Code, Codex and OpenCode transcripts with their token usage, behind
//! `kit sessions cost`. A turn is one request to the model: its tokens, its model, the tool
//! calls it issued and the size of what they returned. Like `transcripts`, it only reads.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;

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
    /// The bytes of its result as the transcript stores it, JSON escapes included; 0 without one.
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
        let price = price(&self.model);
        let t = &self.tokens;
        let counts = [t.input, t.write_5m, t.write_1h, t.read, t.output];
        let dollars: f64 = counts.iter().zip(price.per).map(|(n, per)| *n as f64 * per).sum();
        let fast = if self.fast { 2.0 } else { 1.0 };
        let long = if price.of == "claude-haiku-5-5" && t.context() > 100_000 { 5.0 } else { 1.0 };
        dollars / UNIT * fast * long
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
    };
    match source.kind {
        Kind::Claude => claude(source, home, &mut agent)?,
        Kind::Codex => codex(source, home, &mut agent)?,
        Kind::OpenCode => opencode(source, &mut agent),
    }
    if !commands {
        let calls = agent.turns.iter_mut().flat_map(|turn| &mut turn.calls);
        calls.for_each(|call| call.command = None);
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
fn claude(source: &Source, home: &str, agent: &mut Agent) -> io::Result<()> {
    let mut reader = transcripts::lines(&source.path)?;
    let mut turns: HashMap<String, usize> = HashMap::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let (mut ai_title, mut custom_title, mut prompt) = (None, None, None);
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
                        let input = block.input.filter(|_| tool == "Bash");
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
                        let bytes = block.content.map_or(0, |content| content.get().len());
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

/// A Codex file: each `token_count` event whose running total grew is a turn, with the calls
/// made since the one before. The model comes from `turn_context`. A session whose
/// `thread_source` is other than `user` is a subagent, of the session its
/// `source.subagent.thread_spawn.parent_thread_id` names.
fn codex(source: &Source, home: &str, agent: &mut Agent) -> io::Result<()> {
    let mut reader = transcripts::lines(&source.path)?;
    let (mut model, mut cwd, mut total) = (String::new(), String::new(), None);
    let mut pending: Vec<Call> = Vec::new();
    let mut calls: HashMap<String, (usize, usize)> = HashMap::new();
    let mut started = false;
    let mut line = Vec::new();
    while {
        line.clear();
        io::BufRead::read_until(&mut reader, b'\n', &mut line)? > 0
    } {
        let Ok(parsed) = serde_json::from_slice::<CodexLine>(&line) else { continue };
        let (Some(kind), Some(payload)) = (parsed.kind.as_deref(), parsed.payload) else {
            continue;
        };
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
                // The shell calls `transcripts` reads: `exec_command`, an `exec` call's commands.
                let command = match (call, tool.as_str()) {
                    ("function_call", "exec_command") => {
                        let arguments = value(payload.arguments);
                        let arguments =
                            serde_json::from_str::<Value>(arguments.as_str().unwrap_or_default());
                        arguments.ok().and_then(|value| value["cmd"].as_str().map(str::to_owned))
                    }
                    ("custom_tool_call", "exec") => transcripts::exec_commands(
                        value(payload.input).as_str().unwrap_or_default(),
                    ),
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
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// An OpenCode session: each assistant message with `tokens` is a turn, its `tool` parts its
/// calls. A child session is a subagent.
fn opencode(source: &Source, agent: &mut Agent) {
    let Some(session) = &source.session else { return };
    agent.session = session.root().to_owned();
    agent.agent = (!session.parents.is_empty()).then(|| session.id.clone());
    agent.title = session.title.clone();
    for (id, kind, created, data) in session.messages() {
        let Ok(data) = serde_json::from_slice::<Value>(data) else { continue };
        if kind == "user" && agent.title.is_empty() {
            agent.title = data["text"].as_str().unwrap_or_default().to_owned();
        }
        let tokens = &data["tokens"];
        if kind != "assistant" || !tokens.is_object() {
            continue;
        }
        let count = |value: &Value| value.as_u64().unwrap_or_default();
        let model = data["modelID"].as_str().or(data["model"]["modelID"].as_str());
        let millis = data["time"]["created"].as_i64().or(created);
        let parts = data["content"].as_array().into_iter().flatten().enumerate();
        let calls = parts.filter(|(_, part)| part["type"] == "tool").map(|(index, part)| {
            let tool = part["name"].as_str().unwrap_or_default().to_owned();
            let command = part["state"]["input"]["command"].as_str().filter(|_| tool == "shell");
            Call {
                // The key `transcripts` gives the part.
                id: format!("{id}:{index}"),
                tool,
                output: transcripts::output(&part["state"]["content"]).len() as u64,
                command: command.map(str::to_owned),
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
        });
    }
}
