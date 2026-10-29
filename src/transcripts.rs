//! The reader of Claude Code and Codex transcripts behind `kit sessions`. It only reads: no
//! transcript is ever opened for writing.

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::SystemTime;

use anyhow::Result;
use memchr::memmem::{self, Finder};
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use serde::Serialize;
use serde_json::Value;

use crate::project::home;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Claude,
    Codex,
}

pub struct Source {
    pub path: PathBuf,
    pub kind: Kind,
    size: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// What the user typed.
    #[value(name = "prompts")]
    Prompt,
    /// What the agent wrote back.
    #[value(name = "replies")]
    Reply,
    /// A tool call: the shell command, or the text arguments of another tool.
    #[value(name = "commands")]
    Command,
    /// What a tool call returned.
    Output,
}

/// One searchable piece of a transcript line.
pub struct Item {
    /// The line's UTC timestamp, `2026-10-28T21:57:45.864Z`.
    pub time: String,
    pub project: String,
    pub session: String,
    pub role: Role,
    /// The tool of a command.
    pub tool: Option<String>,
    /// Counts the item once across resumed files: the tool call id for commands and output,
    /// the line's or the message's id for the rest.
    pub key: String,
    pub text: String,
    /// A command that is shell: Claude's Bash, Codex's `exec_command`, or the commands of an
    /// `exec` call.
    pub shell: bool,
    /// Output that reports a failure: Claude's `is_error`, or a non-zero exit code in Codex.
    pub error: bool,
    /// The `file_path` of a Claude tool such as Write.
    pub path: Option<String>,
}

/// The transcript files modified at or after `since`: every `*.jsonl` under `projects/` of
/// `~/.claude`, `~/.claude-2` and `CLAUDE_CONFIG_DIR`, and Codex's `.jsonl` and `.jsonl.zst`.
/// A file or folder reached twice through symlinks is listed once.
pub fn sources(since: Option<SystemTime>) -> Result<Vec<Source>> {
    let home = home()?;
    let mut roots = vec![
        (home.join(".claude/projects"), Kind::Claude),
        (home.join(".claude-2/projects"), Kind::Claude),
    ];
    if let Some(dir) = env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        roots.push((PathBuf::from(dir).join("projects"), Kind::Claude));
    }
    roots.push((home.join(".codex/sessions"), Kind::Codex));
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (root, kind) in roots {
        walk(&root, kind, since, &mut seen, &mut found);
    }
    // The largest first, so that no thread is left with a big file at the end.
    found.sort_by_key(|source| std::cmp::Reverse(source.size));
    Ok(found)
}

fn walk(
    dir: &Path,
    kind: Kind,
    since: Option<SystemTime>,
    seen: &mut HashSet<PathBuf>,
    found: &mut Vec<Source>,
) {
    if !fs::canonicalize(dir).is_ok_and(|real| seen.insert(real)) {
        return;
    }
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.is_dir() {
            walk(&path, kind, since, seen, found);
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.ends_with(".jsonl") || kind == Kind::Codex && name.ends_with(".jsonl.zst")) {
            continue;
        }
        if since.is_some_and(|since| meta.modified().is_ok_and(|modified| modified < since)) {
            continue;
        }
        if let Ok(real) = fs::canonicalize(&path)
            && seen.insert(real.clone())
        {
            found.push(Source { path: real, kind, size: meta.len() });
        }
    }
}

/// Reads the sources on every core and returns what `pick` keeps of their items. With a
/// needle, only the lines that hold its longest piece are parsed. A file that cannot be read
/// gets a warning on stderr.
pub fn scan<T: Send>(
    sources: &[Source],
    needle: Option<&str>,
    pick: impl Fn(&Source, Item) -> Option<T> + Sync,
) -> Vec<T> {
    // A transcript stores `"`, `\` and control characters escaped, once or twice (Codex keeps
    // a call's arguments as a JSON string), and the rest as is: lines are filtered by the
    // longest piece of the needle without them.
    let escaped = |c: char| c == '"' || c == '\\' || c.is_control();
    let piece = needle.and_then(|needle| needle.split(escaped).max_by_key(|piece| piece.len()));
    let finder = piece.filter(|piece| !piece.is_empty()).map(Finder::new);
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let threads = thread::available_parallelism().map_or(4, |count| count.get());
    thread::scope(|scope| {
        for _ in 0..threads.min(sources.len()) {
            scope.spawn(|| {
                let mut kept = Vec::new();
                while let Some(source) = sources.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let mut keep = |item| kept.extend(pick(source, item));
                    if let Err(error) = read(source, finder.as_ref(), &home, &mut keep) {
                        eprintln!("kit: {}: {error}", source.path.display());
                    }
                }
                results.lock().unwrap_or_else(|poison| poison.into_inner()).append(&mut kept);
            });
        }
    });
    results.into_inner().unwrap_or_else(|poison| poison.into_inner())
}

/// The session id and project of a Codex file, from its `session_meta` line.
#[derive(Default)]
struct Meta {
    session: String,
    project: String,
}

fn read(
    source: &Source,
    finder: Option<&Finder>,
    home: &str,
    emit: &mut impl FnMut(Item),
) -> io::Result<()> {
    let file = File::open(&source.path)?;
    let mut reader: Box<dyn BufRead> = if source.path.extension().is_some_and(|ext| ext == "zst") {
        let zstd = Zstd { source: BufReader::new(file), decoder: FrameDecoder::new() };
        Box::new(BufReader::with_capacity(1 << 20, zstd))
    } else {
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    let mut meta = Meta::default();
    let mut line = Vec::new();
    while {
        line.clear();
        reader.read_until(b'\n', &mut line)? > 0
    } {
        if skipped(&line) {
            continue;
        }
        let wanted = source.kind == Kind::Codex
            && meta.session.is_empty()
            && memmem::find(&line, b"\"type\":\"session_meta\"").is_some();
        if !wanted && finder.is_some_and(|finder| finder.find(&line).is_none()) {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
        match source.kind {
            Kind::Claude => claude(&value, home, emit),
            Kind::Codex => codex(&value, &mut meta, home, emit),
        }
    }
    Ok(())
}

/// A zstd file decoded to its end. ruzstd's `StreamingDecoder` stops after the first frame,
/// and a file may hold several (pzstd writes them, and so does appending); skippable frames
/// are passed over.
struct Zstd {
    source: BufReader<File>,
    decoder: FrameDecoder,
}

impl Zstd {
    /// Starts the next frame; false at the end of the file.
    fn next_frame(&mut self) -> io::Result<bool> {
        while !self.source.fill_buf()?.is_empty() {
            match self.decoder.init(&mut self.source) {
                Ok(()) => return Ok(true),
                Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                    length,
                    ..
                })) => {
                    io::copy(&mut (&mut self.source).take(length.into()), &mut io::sink())?;
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        Ok(false)
    }
}

impl Read for Zstd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            while self.decoder.can_collect() == 0 && !self.decoder.is_finished() {
                let blocks = BlockDecodingStrategy::UptoBlocks(1);
                self.decoder.decode_blocks(&mut self.source, blocks).map_err(io::Error::other)?;
            }
            let read = self.decoder.read(buf)?;
            if read > 0 || buf.is_empty() || !self.next_frame()? {
                return Ok(read);
            }
        }
    }
}

/// Lines Claude starts with a `type` that holds no conversation, such as `api-request-blob`,
/// which repeats the whole request: they are left unparsed.
fn skipped(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"{\"type\":\"") else { return false };
    let kept: [&[u8]; 4] = [b"user\"", b"assistant\"", b"response_item\"", b"session_meta\""];
    !kept.iter().any(|kind| rest.starts_with(kind))
}

fn claude(line: &Value, home: &str, emit: &mut impl FnMut(Item)) {
    let user = match line["type"].as_str() {
        Some("user") => true,
        Some("assistant") => false,
        _ => return,
    };
    if line["isMeta"] == true || line["isCompactSummary"] == true {
        return;
    }
    let uuid = text(&line["uuid"]);
    let item = |role, key: String, tool: Option<&str>, text: String| Item {
        time: self::text(&line["timestamp"]).to_owned(),
        project: project(self::text(&line["cwd"]), home),
        session: self::text(&line["sessionId"]).to_owned(),
        role,
        tool: tool.map(str::to_owned),
        key,
        text,
        shell: false,
        error: false,
        path: None,
    };
    let content = &line["message"]["content"];
    if let Some(prompt) = content.as_str() {
        return emit(item(Role::Prompt, uuid.to_owned(), None, prompt.to_owned()));
    }
    for (index, block) in content.as_array().into_iter().flatten().enumerate() {
        match block["type"].as_str() {
            Some("text") => {
                let role = if user { Role::Prompt } else { Role::Reply };
                emit(item(role, format!("{uuid}:{index}"), None, text(&block["text"]).to_owned()));
            }
            Some("tool_use") => {
                let name = text(&block["name"]);
                let command = arguments(&block["input"], "command");
                let mut call =
                    item(Role::Command, text(&block["id"]).to_owned(), Some(name), command);
                call.shell = name == "Bash";
                call.path = block["input"]["file_path"].as_str().map(str::to_owned);
                emit(call);
            }
            Some("tool_result") => {
                let output = output(&block["content"]);
                let mut result =
                    item(Role::Output, text(&block["tool_use_id"]).to_owned(), None, output);
                result.error = block["is_error"] == true;
                emit(result);
            }
            _ => {}
        }
    }
}

fn codex(line: &Value, meta: &mut Meta, home: &str, emit: &mut impl FnMut(Item)) {
    let payload = &line["payload"];
    match line["type"].as_str() {
        // A forked session repeats its parent's meta line after its own.
        Some("session_meta") if meta.session.is_empty() => {
            meta.session = text(&payload["id"]).to_owned();
            meta.project = project(text(&payload["cwd"]), home);
            return;
        }
        Some("response_item") => {}
        _ => return,
    }
    let time = text(&line["timestamp"]);
    let call = text(&payload["call_id"]).to_owned();
    let mut shell = false;
    let (role, key, tool, text) = match payload["type"].as_str() {
        Some("message") => {
            let role = match payload["role"].as_str() {
                Some("user") => Role::Prompt,
                Some("assistant") => Role::Reply,
                _ => return,
            };
            let message = output(&payload["content"]);
            // Codex hands the model AGENTS.md and the environment as user messages.
            if ["# AGENTS.md instructions", "<environment_context>", "<user_instructions>"]
                .iter()
                .any(|injected| message.starts_with(injected))
            {
                return;
            }
            let key = match payload["id"].as_str() {
                Some(id) => id.to_owned(),
                None => format!("{}:{time}", meta.session),
            };
            (role, key, None, message)
        }
        Some("function_call") => {
            let arguments = serde_json::from_str(text(&payload["arguments"])).unwrap_or_default();
            shell = payload["name"] == "exec_command";
            (Role::Command, call, Some(&payload["name"]), self::arguments(&arguments, "cmd"))
        }
        Some("custom_tool_call") => {
            let input = self::text(&payload["input"]);
            // An `exec` call's patches are apply_patch calls of their own, so their files count
            // as written.
            let patches = if payload["name"] == "exec" { patches(input) } else { Vec::new() };
            for (n, patch) in patches.into_iter().enumerate() {
                emit(Item {
                    time: time.to_owned(),
                    project: meta.project.clone(),
                    session: meta.session.clone(),
                    role: Role::Command,
                    tool: Some("apply_patch".to_owned()),
                    error: false,
                    key: format!("{call}:patch{n}"),
                    text: patch,
                    shell: false,
                    path: None,
                });
            }
            let commands = (payload["name"] == "exec").then(|| commands(input)).flatten();
            shell = commands.is_some();
            let input = commands.unwrap_or_else(|| input.to_owned());
            (Role::Command, call, Some(&payload["name"]), input)
        }
        Some("function_call_output" | "custom_tool_call_output") => {
            (Role::Output, call, None, output(&payload["output"]))
        }
        _ => return,
    };
    emit(Item {
        time: time.to_owned(),
        project: meta.project.clone(),
        session: meta.session.clone(),
        role,
        tool: tool.map(|name| self::text(name).to_owned()),
        error: role == Role::Output && failed(&text),
        key,
        text,
        shell,
        path: None,
    });
}

/// Whether a Codex call's output reports a failure: `exec_command`'s "Process exited with code
/// N" or an `exec` script's "Script failed", "Script error" or `"exit_code":N` of a command.
fn failed(output: &str) -> bool {
    let code = |text: &str, marker: &str| {
        text.match_indices(marker).any(|(at, _)| {
            let digits = text[at + marker.len()..].split(|c: char| !c.is_ascii_digit()).next();
            // A command's own output inside an `exec` result is escaped: `\"exit_code\":`.
            !text[..at].ends_with('\\')
                && digits.is_some_and(|code| !code.is_empty() && code != "0")
        })
    };
    let head = output.lines().take(4).collect::<Vec<_>>().join("\n");
    output.starts_with("Script failed")
        || output.starts_with("Script error")
        || code(&head, "Process exited with code ")
        || code(output, "\"exit_code\":")
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// A shell call's command, or the text arguments of any other tool, one per line.
fn arguments(input: &Value, command: &str) -> String {
    if let Some(command) = input[command].as_str() {
        return command.to_owned();
    }
    let values = input.as_object().into_iter().flat_map(|map| map.values());
    values.filter_map(Value::as_str).collect::<Vec<_>>().join("\n")
}

/// The shell commands of a Codex `exec` call, one per line. Its input is JavaScript that calls
/// `tools.exec_command({cmd:"..."})`, so each `cmd` string literal is unescaped. None when the
/// input holds no such literal, or when a `cmd` value is built some other way (`"cat "+p`, a
/// template literal, a variable): then the caller searches the raw input.
fn commands(input: &str) -> Option<String> {
    let mut commands = Vec::new();
    let mut rest = input;
    while let Some(at) = rest.find("cmd") {
        rest = &rest[at + 3..];
        let Some(value) = rest.strip_prefix('"').unwrap_or(rest).trim_start().strip_prefix(':')
        else {
            continue;
        };
        let (command, after) = literal(value.trim_start())?;
        rest = after;
        // The literal must be the whole value, followed by the next key or the object's end.
        if !rest.trim_start().starts_with([',', '}']) {
            return None;
        }
        commands.push(command);
    }
    (!commands.is_empty()).then(|| commands.join("\n"))
}

/// The patches of a Codex `exec` call's `tools.apply_patch("...")`, unescaped. A patch passed
/// another way (a variable, a template literal) is left in the raw input.
fn patches(input: &str) -> Vec<String> {
    let mut patches = Vec::new();
    let mut rest = input;
    while let Some(at) = rest.find("apply_patch(") {
        rest = &rest[at + "apply_patch(".len()..];
        if let Some((patch, after)) = literal(rest.trim_start())
            && after.trim_start().starts_with(')')
        {
            patches.push(patch);
            rest = after;
        }
    }
    patches
}

/// The double-quoted JavaScript string literal at the start of `code`, unescaped, and the code
/// after it; None when `code` does not start with one or it is not closed.
fn literal(code: &str) -> Option<(String, &str)> {
    let literal = code.strip_prefix('"')?;
    let mut text = String::new();
    let mut chars = literal.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((text, &literal[at + 1..])),
            '\\' => match chars.next().map(|(_, c)| c) {
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('r') => text.push('\r'),
                Some('u') => {
                    let hex = chars.by_ref().take(4).map(|(_, c)| c).collect::<String>();
                    text.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                }
                Some(c) => text.push(c),
                None => {}
            },
            c => text.push(c),
        }
    }
    None
}

/// A tool's output or a message: a string, or the text of its blocks.
fn output(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let texts = blocks.iter().filter_map(|block| block["text"].as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// The project of a working directory: the folder under `~/dev`, else the last folder, with
/// a worktree under `.claude/worktrees/` counted to its repository.
pub fn project(cwd: &str, home: &str) -> String {
    let root = cwd.split("/.claude/worktrees/").next().unwrap_or_default();
    let name = match root.strip_prefix(home).and_then(|rest| rest.strip_prefix("/dev/")) {
        Some(rest) => rest.split('/').next(),
        None => root.rsplit('/').next(),
    };
    name.unwrap_or_default().to_owned()
}
