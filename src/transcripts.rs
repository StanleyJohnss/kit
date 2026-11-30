//! The reader of Claude Code and Codex transcripts and of OpenCode's database behind
//! `kit sessions`. It only reads: no transcript is ever opened for writing, and the database is
//! opened read-only.

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::str::Chars;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use memchr::memmem::{self, Finder};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row};
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::project::home;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Kind {
    Claude,
    Codex,
    OpenCode,
}

/// A transcript file, or one session in OpenCode's database, whose path is the database's
/// followed by the session id.
#[derive(Clone)]
pub struct Source {
    pub path: PathBuf,
    pub kind: Kind,
    size: u64,
    pub session: Option<Session>,
}

/// An OpenCode session, from its row in `session_v2`.
#[derive(Clone)]
pub struct Session {
    pub id: String,
    /// The sessions it descends from, its parent first: a child session is a subagent.
    pub parents: Vec<String>,
    /// Its agent (build, explore, general) and title.
    pub agent: String,
    pub title: String,
    project: String,
    /// Its messages in order, read with the listing.
    messages: Arc<Vec<Message>>,
}

/// A row of `session_message`.
struct Message {
    id: String,
    kind: String,
    created: Option<i64>,
    data: Vec<u8>,
}

impl Session {
    /// The top session, whose id its items carry, as a Claude subagent's lines carry its
    /// parent's.
    pub fn root(&self) -> &str {
        self.parents.last().unwrap_or(&self.id)
    }

    pub fn project(&self) -> &str {
        &self.project
    }

    /// Its messages in order: id, type, creation time in milliseconds and `data`.
    pub fn messages(&self) -> impl Iterator<Item = (&str, &str, Option<i64>, &[u8])> {
        let rows = self.messages.iter();
        rows.map(|row| (row.id.as_str(), row.kind.as_str(), row.created, row.data.as_slice()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, clap::ValueEnum)]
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
    /// Output whose time does not end its call's run: an OpenCode tool part without its own
    /// start or completion time. `cmds` leaves the call untimed.
    pub untimed: bool,
    /// The id of the assistant message that issued a Claude tool call, which its parallel calls
    /// share; empty elsewhere.
    pub turn: String,
}

/// The transcript files modified at or after `since`: every `*.jsonl` under `projects/` of
/// `~/.claude`, `CLAUDE_CONFIG_DIR` and every `~/.claude-*` (one per extra Claude Code account),
/// Codex's `.jsonl` and `.jsonl.zst`, and the OpenCode sessions updated since (see `opencode`).
/// A file or folder reached twice through symlinks is listed once, and copies of the same
/// session id across folders (such as a `~/.claude-backup` copy) keep only the largest file (on
/// a tie, the first root wins).
pub fn sources(since: Option<SystemTime>) -> Result<Vec<Source>> {
    let home = home()?;
    let config_dir =
        env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let mut found = sources_in(&home, config_dir.as_deref(), since);
    found.extend(opencode(since));
    // The largest first, so that no thread is left with a big file at the end.
    found.sort_by_key(|source| std::cmp::Reverse(source.size));
    Ok(found)
}

/// Discovers Claude and Codex transcript files under `home` and an optional `claude_config_dir`,
/// deduplicated by real path and by session id (keeping the largest copy, earliest root on tie).
fn sources_in(
    home: &Path,
    claude_config_dir: Option<&Path>,
    since: Option<SystemTime>,
) -> Vec<Source> {
    let mut roots = vec![(home.join(".claude/projects"), Kind::Claude)];
    if let Some(dir) = claude_config_dir {
        roots.push((dir.join("projects"), Kind::Claude));
    }
    let mut extra: Vec<PathBuf> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with(".claude-")))
        .map(|entry| entry.path().join("projects"))
        .collect();
    extra.sort();
    roots.extend(extra.into_iter().map(|root| (root, Kind::Claude)));
    roots.push((home.join(".codex/sessions"), Kind::Codex));
    let mut seen = HashSet::new();
    let mut raw = Vec::new();
    for (root, kind) in roots {
        walk(&root, kind, since, &mut seen, &mut raw);
    }
    let mut by_id: HashMap<(Kind, Option<String>, String), usize> = HashMap::new();
    let mut found: Vec<Source> = Vec::with_capacity(raw.len());
    for source in raw {
        let Some(key) = source_key(&source.path, source.kind) else {
            found.push(source);
            continue;
        };
        match by_id.get(&key).copied() {
            Some(at) => {
                if source.size > found[at].size {
                    found[at] = source;
                }
            }
            None => {
                by_id.insert(key, found.len());
                found.push(source);
            }
        }
    }
    found
}

/// The deduplication key of a transcript file: its kind, the parent session folder for a Claude
/// subagent under `subagents/`, and its session or agent id. None when the file name carries no
/// id.
fn source_key(path: &Path, kind: Kind) -> Option<(Kind, Option<String>, String)> {
    let id = crate::sessions::session_id(path);
    if id.is_empty() {
        return None;
    }
    let parent = (kind == Kind::Claude)
        .then(|| {
            let mut dirs = path.ancestors().skip(1);
            let subagents = dirs.find(|dir| dir.file_name().is_some_and(|n| n == "subagents"))?;
            let folder = subagents.parent()?.file_name()?;
            Some(folder.to_string_lossy().into_owned())
        })
        .flatten();
    Some((kind, parent, id.to_owned()))
}

/// One transcript file named by its path: Codex's when its name starts with `rollout-`, it is
/// compressed or its first line is a `session_meta`, else Claude's. A folder is an error.
pub fn source(path: &Path) -> io::Result<Source> {
    let path = fs::canonicalize(path)?;
    let meta = fs::metadata(&path)?;
    if !meta.is_file() {
        return Err(io::Error::other("not a file"));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    // A file that cannot be opened here fails when it is read.
    let first = || -> Option<Vec<u8>> {
        let mut line = Vec::new();
        BufReader::new(File::open(&path).ok()?.take(1 << 20)).read_until(b'\n', &mut line).ok()?;
        Some(line)
    };
    let codex = name.starts_with("rollout-")
        || name.ends_with(".zst")
        || first().is_some_and(|line| memmem::find(&line, b"\"type\":\"session_meta\"").is_some());
    let kind = if codex { Kind::Codex } else { Kind::Claude };
    Ok(Source { path, kind, size: meta.len(), session: None })
}

/// The transcripts under a folder, such as a Claude session's `subagents/`.
pub fn under(dir: &Path) -> Vec<Source> {
    let mut found = Vec::new();
    walk(dir, Kind::Claude, None, &mut HashSet::new(), &mut found);
    found
}

/// Every item of one transcript in file order; an error when the file cannot be read.
pub fn each(source: &Source, emit: &mut impl FnMut(Item)) -> io::Result<()> {
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    read(source, &[], &home, None, &mut |item| {
        emit(item);
        true
    })
}

/// The items of one transcript in file order until `emit` returns false; the rest of the file
/// is not read.
pub fn until(source: &Source, emit: &mut impl FnMut(Item) -> bool) -> io::Result<()> {
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    read(source, &[], &home, None, emit)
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
            found.push(Source { path: real, kind, size: meta.len(), session: None });
        }
    }
}

/// The project to read, and whether a line of it was read. The reader looks for one only
/// until it is found, so the flag lives here rather than in `pick`.
pub struct Only {
    pub project: String,
    pub found: AtomicBool,
}

/// Reads the sources on every core and returns what `pick` keeps of their items. With a
/// needle, only the lines that hold its longest piece, as is or with `\uXXXX` escapes, are
/// parsed. With `only`, a Codex file of another session project is left at its `session_meta`
/// line, and `found` is set by the first line whose own working directory is the project's,
/// whether or not it holds the needle. A file that cannot be read gets a warning on stderr.
pub fn scan<'a, T: Send>(
    sources: &'a [Source],
    needle: Option<&str>,
    only: Option<&Only>,
    pick: impl Fn(&'a Source, Item) -> Option<T> + Sync,
) -> Vec<T> {
    // A transcript stores `"`, `\` and control characters escaped, once or twice (Codex keeps
    // a call's arguments as a JSON string), and the rest as is: lines are filtered by the
    // longest piece of the needle without them.
    let escaped = |c: char| c == '"' || c == '\\' || c.is_control();
    let piece = needle.and_then(|needle| needle.split(escaped).max_by_key(|piece| piece.len()));
    let mut forms = Vec::from_iter(piece.filter(|piece| !piece.is_empty()).map(str::to_owned));
    // A writer may also escape every character outside ASCII as `\uXXXX`, in either case.
    if let Some(piece) = piece.filter(|piece| !piece.is_ascii()) {
        for upper in [false, true] {
            let mut form = String::new();
            for c in piece.chars() {
                if c.is_ascii() {
                    form.push(c);
                    continue;
                }
                for unit in c.encode_utf16(&mut [0; 2]) {
                    form.push_str(&if upper {
                        format!("\\u{unit:04X}")
                    } else {
                        format!("\\u{unit:04x}")
                    });
                }
            }
            forms.push(form);
        }
        forms.dedup();
    }
    let finders = forms.iter().map(Finder::new).collect::<Vec<_>>();
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    parallel(sources, |source, kept| {
        let mut keep = |item| {
            kept.extend(pick(source, item));
            true
        };
        if let Err(error) = read(source, &finders, &home, only, &mut keep) {
            eprintln!("kit: {}: {error}", source.path.display());
        }
    })
}

/// Runs `work` on every core, each thread taking the next of `sources` in turn, and returns
/// what it put in its list, in no order across sources: one source's in the order it was put.
pub fn parallel<'a, S: Sync, T: Send>(
    sources: &'a [S],
    work: impl Fn(&'a S, &mut Vec<T>) + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    let threads = thread::available_parallelism().map_or(4, |count| count.get());
    thread::scope(|scope| {
        for _ in 0..threads.min(sources.len()) {
            scope.spawn(|| {
                let mut kept = Vec::new();
                while let Some(source) = sources.get(next.fetch_add(1, Ordering::Relaxed)) {
                    work(source, &mut kept);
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

/// A Claude line's top-level working directory, read without building the rest.
#[derive(Deserialize)]
struct Cwd {
    cwd: Option<String>,
}

fn read(
    source: &Source,
    finders: &[Finder],
    home: &str,
    only: Option<&Only>,
    emit: &mut impl FnMut(Item) -> bool,
) -> io::Result<()> {
    if let Some(session) = &source.session {
        opened(session, finders, only, emit);
        return Ok(());
    }
    let mut reader = lines(&source.path)?;
    let is_codex = source.kind == Kind::Codex;
    // A Claude line of the project holds its name in its `cwd`; other lines are left unparsed.
    let named = only.filter(|_| !is_codex).map(|only| Finder::new(only.project.as_bytes()));
    let mut meta = Meta::default();
    let mut line = Vec::new();
    while {
        line.clear();
        reader.read_until(b'\n', &mut line)? > 0
    } {
        if skipped(&line, &CONVERSATION)
            || (!is_codex
                && line.starts_with(b"{\"type\":\"attachment\"")
                && memmem::find(&line, b"queued_command").is_none())
            || named.as_ref().is_some_and(|name| name.find(&line).is_none())
        {
            continue;
        }
        // A Claude session moves between folders, so each line counts by its own one.
        if let Some(only) = only.filter(|only| !is_codex && !only.found.load(Ordering::Relaxed)) {
            let cwd = serde_json::from_slice::<Cwd>(&line).ok().and_then(|line| line.cwd);
            if cwd.is_some_and(|cwd| !cwd.is_empty() && project(&cwd, home) == only.project) {
                only.found.store(true, Ordering::Relaxed);
            }
        }
        let wanted = is_codex
            && meta.session.is_empty()
            && memmem::find(&line, b"\"type\":\"session_meta\"").is_some();
        let found = finders.is_empty() || finders.iter().any(|finder| finder.find(&line).is_some());
        if !wanted && !found {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
        let mut go = true;
        let mut keep = |item| go = go && emit(item);
        if !is_codex {
            claude(&value, home, &mut keep);
            if !go {
                return Ok(());
            }
            continue;
        }
        let first = meta.session.is_empty() && value["type"] == "session_meta";
        codex(&value, &mut meta, home, &mut keep);
        if !go {
            return Ok(());
        }
        // A Codex session keeps its working directory; one without is no project's.
        if let Some(only) = only.filter(|_| first) {
            if only.project != meta.project {
                return Ok(());
            }
            only.found.store(true, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// A transcript file's lines, a `.zst` one decoded.
pub(crate) fn lines(path: &Path) -> io::Result<Box<dyn BufRead>> {
    let file = File::open(path)?;
    Ok(if path.extension().is_some_and(|ext| ext == "zst") {
        let zstd = Zstd { source: BufReader::new(file), decoder: FrameDecoder::new() };
        Box::new(BufReader::with_capacity(1 << 20, zstd))
    } else {
        Box::new(BufReader::with_capacity(1 << 20, file))
    })
}

/// OpenCode's database: `$XDG_DATA_HOME/opencode/opencode.db`, else under `~/.local/share`.
fn database() -> Option<PathBuf> {
    let data = match env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home().ok()?.join(".local/share"),
    };
    fs::canonicalize(data.join("opencode/opencode.db")).ok()
}

/// The sessions in OpenCode's database updated at or after `since`, each a source whose path
/// is `<database>/<session id>`. A machine without the database has none, silently; a database
/// without a table or column kit reads, or locked for longer than the timeout, gets one note
/// on stderr and gives none.
pub fn opencode(since: Option<SystemTime>) -> Vec<Source> {
    let Some(db) = database().filter(|db| db.is_file()) else { return Vec::new() };
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    match sessions(&db, since, &home) {
        Ok(found) => found,
        Err(error) => {
            eprintln!("kit: {}: {error}; OpenCode's sessions skipped", db.display());
            Vec::new()
        }
    }
}

/// Opens the database read-only. OpenCode's service keeps writing to it in WAL mode, where a
/// reader does not wait for the writer; the short timeout covers a checkpoint's lock, and a
/// longer lock fails the read in `sessions` once. When OpenCode is not running, SQLite may
/// leave empty `-wal` and `-shm` files next to the database, which do no harm.
fn open(db: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(db, flags)?;
    connection.busy_timeout(Duration::from_secs(2))?;
    Ok(connection)
}

/// The sessions and the messages of those updated since, read in one transaction, so that
/// both come from one snapshot of the database.
fn sessions(db: &Path, since: Option<SystemTime>, home: &str) -> rusqlite::Result<Vec<Source>> {
    let mut connection = open(db)?;
    let read = connection.transaction()?;
    let query = "SELECT id, parent_id, directory, title, agent, time_updated FROM session_v2";
    let mut statement = read.prepare(query)?;
    let mut rows = statement.query([])?;
    let mut all = Vec::new();
    while let Some(row) = rows.next()? {
        let texts = [string(row, 0)?, string(row, 1)?, string(row, 2)?];
        all.push((texts, string(row, 3)?, string(row, 4)?, number(row, 5)?));
    }
    let since = since.map(|since| since.duration_since(UNIX_EPOCH).unwrap_or_default());
    let since = since.map(|since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX));
    let recent = |updated: &Option<i64>| {
        !since.zip(*updated).is_some_and(|(since, updated)| updated < since)
    };
    let wanted = all.iter().filter(|(.., updated)| recent(updated));
    let wanted = wanted.map(|([id, ..], ..)| id.as_str()).collect::<Vec<_>>();
    // The messages of every session read, in one query: a session's are consecutive.
    let mut messages = HashMap::<String, Vec<Message>>::new();
    let query = "SELECT session_id, id, type, time_created, data FROM session_message \
                 WHERE session_id IN (SELECT value FROM json_each(?1)) \
                 ORDER BY session_id, seq, id";
    let mut statement = read.prepare(query)?;
    let ids = serde_json::to_string(&wanted).unwrap_or_default();
    let mut rows = statement.query([ids])?;
    while let Some(row) = rows.next()? {
        let data = match row.get_ref(4)? {
            ValueRef::Text(data) | ValueRef::Blob(data) => data.to_vec(),
            _ => Vec::new(),
        };
        let (id, kind, created) = (string(row, 1)?, string(row, 2)?, number(row, 3)?);
        let message = Message { id, kind, created, data };
        messages.entry(string(row, 0)?).or_default().push(message);
    }
    let parents = all.iter().filter(|([_, parent, _], ..)| !parent.is_empty());
    let parents = parents.map(|([id, parent, _], ..)| (id.as_str(), parent.as_str()));
    let parents = parents.collect::<HashMap<_, _>>();
    let mut found = Vec::new();
    for ([id, _, directory], title, agent, updated) in &all {
        if !recent(updated) {
            continue;
        }
        let mut line = Vec::<String>::new();
        let mut at = id.as_str();
        // A loop of parents ends where it closes.
        while let Some(&parent) = parents.get(at) {
            if parent == id || line.iter().any(|seen| seen == parent) {
                break;
            }
            line.push(parent.to_owned());
            at = parent;
        }
        let messages = messages.remove(id).unwrap_or_default();
        let size = messages.iter().map(|message| message.data.len() as u64).sum();
        let session = Session {
            id: id.clone(),
            parents: line,
            agent: agent.clone(),
            title: title.clone(),
            project: project(directory, home),
            messages: Arc::new(messages),
        };
        let path = db.join(id);
        found.push(Source { path, kind: Kind::OpenCode, size, session: Some(session) });
    }
    Ok(found)
}

/// A column's text: empty for NULL, a number written out.
fn string(row: &Row, column: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(column)? {
        ValueRef::Text(text) | ValueRef::Blob(text) => String::from_utf8_lossy(text).into_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Null => String::new(),
    })
}

fn number(row: &Row, column: usize) -> rusqlite::Result<Option<i64>> {
    Ok(match row.get_ref(column)? {
        ValueRef::Integer(number) => Some(number),
        ValueRef::Real(number) => Some(number as i64),
        ValueRef::Text(text) => std::str::from_utf8(text).ok().and_then(|text| text.parse().ok()),
        _ => None,
    })
}

/// One OpenCode session's items in order, as `read` gives a file's.
fn opened(
    session: &Session,
    finders: &[Finder],
    only: Option<&Only>,
    emit: &mut impl FnMut(Item) -> bool,
) {
    if let Some(only) = only {
        if only.project != session.project {
            return;
        }
        only.found.store(true, Ordering::Relaxed);
    }
    for row in session.messages.iter() {
        // The data is JSON, escaped as a transcript line is.
        let data = &row.data;
        if !finders.is_empty() && finders.iter().all(|finder| finder.find(data).is_none()) {
            continue;
        }
        let Ok(data) = serde_json::from_slice::<Value>(data) else { continue };
        if !message(session, &row.id, &row.kind, row.created, &data, emit) {
            break;
        }
    }
}

/// The items of one OpenCode message: a user message's text, and an assistant's text items,
/// tool calls and their results. The other types (idle, synthetic, system, compaction, …) hold
/// none. False when `emit` wants no more.
fn message(
    session: &Session,
    id: &str,
    kind: &str,
    created: Option<i64>,
    data: &Value,
    emit: &mut impl FnMut(Item) -> bool,
) -> bool {
    let millis = |value: &Value| value.as_i64().or_else(|| value.as_f64().map(|n| n as i64));
    let time = millis(&data["time"]["created"]).or(created).map(utc).unwrap_or_default();
    let item = |time: &str, role, key, tool, text| {
        let line = Line { time, project: session.project.clone(), session: session.root() };
        line.item(role, key, tool, text)
    };
    match kind {
        "user" => {
            let prompt = text(&data["text"]);
            return prompt.is_empty()
                || emit(item(&time, Role::Prompt, id.to_owned(), None, prompt.to_owned()));
        }
        "assistant" => {}
        _ => return true,
    }
    for (index, part) in data["content"].as_array().into_iter().flatten().enumerate() {
        let key = part_key(id, index);
        match part["type"].as_str() {
            Some("text") => {
                let reply = text(&part["text"]).to_owned();
                if !emit(item(&time, Role::Reply, key, None, reply)) {
                    return false;
                }
            }
            Some("tool") => {
                let (name, state) = (text(&part["name"]), &part["state"]);
                let input = &state["input"];
                let started = millis(&part["time"]["created"]).or(millis(&part["time"]["ran"]));
                let called = started.map_or_else(|| time.clone(), utc);
                let command = arguments(input, "command");
                let tool = Some(name.to_owned());
                let mut call = item(&called, Role::Command, key.clone(), tool, command);
                call.shell = name == "shell";
                let path =
                    ["filePath", "file_path", "path"].iter().find_map(|at| input[at].as_str());
                call.path = path.map(str::to_owned);
                if !emit(call) {
                    return false;
                }
                let status = text(&state["status"]);
                // A call still pending or running has no result yet.
                if state["content"].is_null() && status != "error" {
                    continue;
                }
                // The message's completion orders a result without its own, but the call's
                // duration comes only from the part's own times.
                let completed = millis(&part["time"]["completed"]);
                let done = completed.or(millis(&data["time"]["completed"]));
                let done = done.map_or_else(|| called.clone(), utc);
                let mut result = output(&state["content"]);
                if result.is_empty() {
                    result = text(&state["error"]).to_owned();
                }
                let mut result = item(&done, Role::Output, key, None, result);
                let exit = state["metadata"]["exit"].as_i64();
                result.error = status == "error" || exit.is_some_and(|code| code != 0);
                result.untimed = started.is_none() || completed.is_none();
                if !emit(result) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// A Unix time in milliseconds as a UTC timestamp, `2026-10-28T21:57:45.864Z`.
pub fn utc(millis: i64) -> String {
    let (days, rest) = (millis.div_euclid(86_400_000), millis.rem_euclid(86_400_000));
    let (year, month, day) = civil(days);
    let (hour, minute) = (rest / 3_600_000, rest / 60_000 % 60);
    let (second, milli) = (rest / 1000 % 60, rest % 1000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milli:03}Z")
}

/// The civil date, year, month and day, of a day since 1970-01-01, after Howard Hinnant's
/// civil_from_days. `sessions::seconds` checks a date by it.
pub fn civil(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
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

/// The line types `read` keeps: the conversation's, plus `attachment` for `queued_command`
/// prompts.
const CONVERSATION: [&[u8]; 5] =
    [b"user\"", b"assistant\"", b"attachment\"", b"response_item\"", b"session_meta\""];

/// Lines Claude starts with a `type` other than those `kept` (each with its closing quote),
/// such as `api-request-blob`, which repeats the whole request: they are left unparsed.
pub(crate) fn skipped(line: &[u8], kept: &[&[u8]]) -> bool {
    let Some(rest) = line.strip_prefix(b"{\"type\":\"") else { return false };
    !kept.iter().any(|kind| rest.starts_with(kind))
}

/// A Claude line's items: `user` prompts and tool results, `assistant` replies and tool calls,
/// and `attachment` entries whose `attachment.type` is `"queued_command"` (messages the user
/// typed while the agent was busy).
fn claude(line: &Value, home: &str, emit: &mut impl FnMut(Item)) {
    let kind = line["type"].as_str();
    let queued =
        kind == Some("attachment") && line["attachment"]["type"].as_str() == Some("queued_command");
    let user = match kind {
        Some("user") => true,
        Some("assistant") => false,
        Some("attachment") if queued => true,
        _ => return,
    };
    if line["isMeta"] == true || line["isCompactSummary"] == true {
        return;
    }
    // A line with no working directory is no project's.
    let cwd = text(&line["cwd"]);
    if cwd.is_empty() {
        return;
    }
    let uuid = match text(&line["uuid"]) {
        "" if queued => text(&line["attachment"]["source_uuid"]),
        uuid => uuid,
    };
    let at = Line {
        time: text(&line["timestamp"]),
        project: project(cwd, home),
        session: text(&line["sessionId"]),
    };
    let item =
        |role, key, tool: Option<&str>, text| at.item(role, key, tool.map(str::to_owned), text);
    let content = if queued { &line["attachment"]["prompt"] } else { &line["message"]["content"] };
    if let Some(prompt) = content.as_str() {
        if !queued || !prompt.is_empty() {
            emit(item(Role::Prompt, uuid.to_owned(), None, prompt.to_owned()));
        }
        return;
    }
    for (index, block) in content.as_array().into_iter().flatten().enumerate() {
        match block["type"].as_str() {
            Some("text") => {
                let role = if user { Role::Prompt } else { Role::Reply };
                emit(item(role, format!("{uuid}:{index}"), None, text(&block["text"]).to_owned()));
            }
            Some("tool_use") if !queued => {
                let name = text(&block["name"]);
                let command = arguments(&block["input"], "command");
                let mut call =
                    item(Role::Command, text(&block["id"]).to_owned(), Some(name), command);
                call.shell = name == "Bash";
                call.path = block["input"]["file_path"].as_str().map(str::to_owned);
                call.turn = text(&line["message"]["id"]).to_owned();
                emit(call);
            }
            Some("tool_result") if !queued => {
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

/// How the user messages start that Codex hands the model AGENTS.md and the environment in.
pub(crate) const INJECTED: [&str; 3] =
    ["# AGENTS.md instructions", "<environment_context>", "<user_instructions>"];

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
    let mut patches = Vec::new();
    let (role, key, tool, text) = match payload["type"].as_str() {
        Some("message") => {
            let role = match payload["role"].as_str() {
                Some("user") => Role::Prompt,
                Some("assistant") => Role::Reply,
                _ => return,
            };
            let message = output(&payload["content"]);
            if INJECTED.iter().any(|injected| message.starts_with(injected)) {
                return;
            }
            let key = match payload["id"].as_str() {
                Some(id) => id.to_owned(),
                None => format!("{}:{time}", meta.session),
            };
            (role, key, None, message)
        }
        Some("function_call") => {
            shell = payload["name"] == "exec_command";
            let command = function_call(text(&payload["arguments"]));
            (Role::Command, call, Some(&payload["name"]), command)
        }
        Some("custom_tool_call") => {
            let input = self::text(&payload["input"]);
            if payload["name"] == "exec" {
                let exec = exec(input);
                shell = exec.commands.is_some();
                patches = exec.patches;
                (Role::Command, call, Some(&payload["name"]), exec.commands.unwrap_or(exec.rest))
            } else {
                (Role::Command, call, Some(&payload["name"]), input.to_owned())
            }
        }
        Some("function_call_output" | "custom_tool_call_output") => {
            (Role::Output, call, None, output(&payload["output"]))
        }
        _ => return,
    };
    let at = Line { time, project: meta.project.clone(), session: &meta.session };
    // An `exec` call's patches are apply_patch calls of their own, so their files count as
    // written.
    for (n, patch) in patches.into_iter().enumerate() {
        let tool = Some("apply_patch".to_owned());
        emit(at.item(Role::Command, format!("{key}{PATCH}{n}"), tool, patch));
    }
    let error = role == Role::Output && failed(&text);
    let tool = tool.map(|name| self::text(name).to_owned());
    emit(Item { shell, error, ..at.item(role, key, tool, text) });
}

/// An OpenCode part's key: its message's id and its index among the message's parts. `usage`
/// keys a tool part's call the same way, so that its command finds its units.
pub fn part_key(message: &str, index: usize) -> String {
    format!("{message}:{index}")
}

/// What joins a Codex `exec` call's id and a patch's number in the patch's key.
const PATCH: &str = ":patch";

/// The tool call an item's key belongs to: a Codex patch's `{call}:patch{n}` is part of its
/// `exec` call, any other key is its own.
pub fn call_of(key: &str) -> &str {
    match key.rsplit_once(PATCH) {
        Some((call, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => call,
        _ => key,
    }
}

/// What the items of one transcript line share.
struct Line<'a> {
    time: &'a str,
    project: String,
    session: &'a str,
}

impl Line<'_> {
    fn item(&self, role: Role, key: String, tool: Option<String>, text: String) -> Item {
        Item {
            time: self.time.to_owned(),
            project: self.project.clone(),
            session: self.session.to_owned(),
            role,
            tool,
            key,
            text,
            shell: false,
            error: false,
            path: None,
            untimed: false,
            turn: String::new(),
        }
    }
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

/// A Codex `function_call`'s text from its arguments, a JSON object in a string: an
/// `exec_command`'s `cmd`, else the text arguments one per line.
pub(crate) fn function_call(arguments: &str) -> String {
    self::arguments(&serde_json::from_str(arguments).unwrap_or_default(), "cmd")
}

/// A shell call's command, or the text arguments of any other tool, one per line.
fn arguments(input: &Value, command: &str) -> String {
    if let Some(command) = input[command].as_str() {
        return command.to_owned();
    }
    let values = input.as_object().into_iter().flat_map(|map| map.values());
    values.filter_map(Value::as_str).collect::<Vec<_>>().join("\n")
}

/// What a Codex `exec` call runs. Its input is JavaScript that calls
/// `tools.exec_command({cmd:"..."})` and `tools.apply_patch("...")`.
struct Exec {
    /// The `cmd` string literals, unescaped, one per line. None when there is none, or when a
    /// `cmd` value is built some other way (`"cat "+p`, a template literal, a variable): then
    /// the caller searches `rest`.
    commands: Option<String>,
    /// The string literals that start with `*** Begin Patch`, unescaped, whether they are
    /// passed to `tools.apply_patch` directly or through a variable.
    patches: Vec<String>,
    /// The input with its patches cut out, so a patch is found once.
    rest: String,
}

/// The shell commands of a Codex `exec` call, one per line, as `cmds` reads them.
pub(crate) fn exec_commands(input: &str) -> Option<String> {
    exec(input).commands
}

/// Reads an `exec` call's input literal by literal, past `//` and `/* */` comments and regular
/// expressions, so `cmd` inside a string or a comment is never a key.
fn exec(input: &str) -> Exec {
    let mut commands = Vec::new();
    let mut built = false;
    let mut patches = Vec::new();
    let mut rest = String::new();
    // The code since the last literal without its comments, and whether that literal was the
    // quoted key `"cmd"`.
    let mut code = String::new();
    let mut quoted_key = false;
    let mut at = 0;
    while let Some(next) = input[at..].find(['"', '\'', '`', '/']).map(|next| at + next) {
        code.push_str(&input[at..next]);
        rest.push_str(&input[at..next]);
        let tail = &input[next..];
        let comment = if tail.starts_with("//") {
            Some(tail.find('\n').unwrap_or(tail.len()))
        } else if tail.starts_with("/*") {
            Some(tail.find("*/").map_or(tail.len(), |end| end + 2))
        } else if tail.starts_with('/') {
            // A regular expression, whose quotes are no literals, stands for a value.
            let regex = regex(tail).filter(|_| starts_value(&input[..next]));
            code.push(if regex.is_some() { '0' } else { '/' });
            Some(regex.unwrap_or(1))
        } else {
            None
        };
        if let Some(len) = comment {
            rest.push_str(&tail[..len]);
            at = next + len;
            continue;
        }
        let Some(len) = literal(tail) else {
            at = next;
            break;
        };
        let (raw, after) = tail.split_at(len);
        let template = raw.starts_with('`');
        // A `cmd` key in the code before this literal whose value is not this literal.
        let (keys, value) = cmd_keys(&code, quoted_key);
        built |= keys > usize::from(value);
        quoted_key = !template && !value && &raw[1..len - 1] == "cmd";
        code.clear();
        if value {
            // The literal must be the whole value, followed by the next key or the object's end.
            built |= template || !after.trim_start().starts_with([',', '}']);
            commands.push(unescape(raw));
            rest.push_str(raw);
        } else if patch(raw, after) {
            patches.push(unescape(raw));
            rest.push_str("\"\"");
        } else {
            rest.push_str(raw);
        }
        at = next + len;
    }
    code.push_str(&input[at..]);
    rest.push_str(&input[at..]);
    let (keys, _) = cmd_keys(&code, quoted_key);
    built |= keys > 0;
    let commands = (!built && !commands.is_empty()).then(|| commands.join("\n"));
    Exec { commands, patches, rest }
}

/// Whether a literal is a whole patch: it starts with `*** Begin Patch`, is not a template with
/// `${...}` in it, and is not the first part of a concatenation.
fn patch(raw: &str, after: &str) -> bool {
    raw[1..].starts_with("*** Begin Patch")
        && !(raw.starts_with('`') && raw.contains("${"))
        && !after.trim_start().starts_with('+')
}

/// The `cmd` keys in the code between two literals, and whether the last one's value is the
/// literal that follows: `cmd:` (or `:` after the quoted key `"cmd"`) and nothing after the
/// colon.
fn cmd_keys(code: &str, quoted_key: bool) -> (usize, bool) {
    let mut colons = Vec::new();
    if quoted_key && code.trim_start().starts_with(':') {
        colons.push(code.find(':').unwrap_or_default());
    }
    for (at, _) in code.match_indices("cmd") {
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let after = &code[at + 3..];
        if !code[..at].ends_with(word) && after.trim_start().starts_with(':') {
            colons.push(at + 3 + after.find(':').unwrap_or_default());
        }
    }
    let value = colons.last().is_some_and(|&colon| code[colon + 1..].trim().is_empty());
    (colons.len(), value)
}

/// Whether a `/` after `code` starts a regular expression rather than a division: nothing, an
/// operator, a bracket, a comma or a keyword such as `return` comes before it. A postfix `++` or
/// `--` ends a value, so a `/` after it divides.
fn starts_value(code: &str) -> bool {
    let code = code.trim_end();
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let last = code.rsplit(|c: char| !word(c)).next().unwrap_or_default();
    if code.ends_with("++") || code.ends_with("--") {
        return false;
    }
    code.is_empty()
        || code.ends_with([
            '(', '[', '{', '}', ',', ';', ':', '=', '!', '&', '|', '?', '+', '-', '*', '%', '<',
            '>', '~', '^',
        ])
        || ["return", "typeof", "case", "in", "of", "void", "delete", "throw", "new"]
            .contains(&last)
}

/// The length of the regular expression literal at the start of `code`, with its slashes and
/// flags; None when it does not end on its line.
fn regex(code: &str) -> Option<usize> {
    let mut class = false;
    let mut chars = code.char_indices().skip(1);
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\n' => return None,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                let flags = code[at + 1..].find(|c: char| !c.is_ascii_alphabetic());
                return Some(flags.map_or(code.len(), |flags| at + 1 + flags));
            }
            _ => {}
        }
    }
    None
}

/// The length of the JavaScript string or template literal at the start of `code`, with its
/// quotes; None when it is not closed.
fn literal(code: &str) -> Option<usize> {
    let quote = code.chars().next()?;
    let mut chars = code.char_indices().skip(1);
    while let Some((at, c)) = chars.next() {
        if c == quote {
            return Some(at + 1);
        }
        if c == '\\' {
            chars.next();
        }
    }
    None
}

/// The text of a literal, quotes included, with JavaScript's escapes decoded. An escape that
/// does not parse stays as its letter and what follows it.
fn unescape(literal: &str) -> String {
    let mut text = String::new();
    let mut chars = literal[1..literal.len() - 1].chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            text.push(c);
            continue;
        }
        let Some(c) = chars.next() else { break };
        match c {
            'n' => text.push('\n'),
            't' => text.push('\t'),
            'r' => text.push('\r'),
            'b' => text.push('\u{8}'),
            'f' => text.push('\u{c}'),
            'v' => text.push('\u{b}'),
            // `\0`, or a legacy octal escape of up to three digits.
            '0'..='7' => {
                let mut code = c.to_digit(8).unwrap_or_default();
                for _ in 0..2 {
                    match chars.peek().and_then(|c| c.to_digit(8)) {
                        Some(digit) if code * 8 + digit <= 0o377 => {
                            code = code * 8 + digit;
                            chars.next();
                        }
                        _ => break,
                    }
                }
                text.extend(char::from_u32(code));
            }
            // A line continuation.
            '\n' | '\u{2028}' | '\u{2029}' => {}
            '\r' => {
                chars.next_if_eq(&'\n');
            }
            'x' => match hex(&mut chars, 2) {
                Some(code) => text.extend(char::from_u32(code)),
                None => text.push('x'),
            },
            'u' => match unicode(&mut chars) {
                Some(c) => text.push(c),
                None => text.push('u'),
            },
            c => text.push(c),
        }
    }
    text
}

/// The character of a `\u` escape after its `u`: `{1F600}`, `HHHH`, or a surrogate pair. A
/// lone surrogate is U+FFFD.
fn unicode(chars: &mut Peekable<Chars>) -> Option<char> {
    if chars.peek() == Some(&'{') {
        let mut ahead = chars.clone();
        ahead.next();
        let mut digits = String::new();
        loop {
            match ahead.next()? {
                '}' => break,
                c if c.is_ascii_hexdigit() && digits.len() < 6 => digits.push(c),
                _ => return None,
            }
        }
        let c = char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?;
        *chars = ahead;
        return Some(c);
    }
    let unit = hex(chars, 4)?;
    if (0xd800..0xdc00).contains(&unit) {
        let mut ahead = chars.clone();
        if ahead.next() == Some('\\')
            && ahead.next() == Some('u')
            && let Some(low) = hex(&mut ahead, 4)
            && (0xdc00..0xe000).contains(&low)
        {
            *chars = ahead;
            return char::from_u32(0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00));
        }
    }
    Some(char::from_u32(unit).unwrap_or('\u{fffd}'))
}

/// The number in the next `digits` hex digits, taken only when they all are hex digits.
fn hex(chars: &mut Peekable<Chars>, digits: usize) -> Option<u32> {
    let mut ahead = chars.clone();
    let hex = ahead.by_ref().take(digits).collect::<String>();
    if hex.len() != digits || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    *chars = ahead;
    u32::from_str_radix(&hex, 16).ok()
}

/// A tool's output or a message: a string, or the text of its blocks.
pub(crate) fn output(content: &Value) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "kit-transcripts-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn queued_command_attachments_parse_as_prompt_entries() {
        let dir = temp_dir("queued");
        let file = dir.join("11111111-1111-1111-1111-111111111111.jsonl");
        let jsonl = [
            r#"{"parentUuid":null,"type":"user","uuid":"u1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:00:00.000Z","message":{"role":"user","content":"first prompt"}}"#,
            r#"{"parentUuid":"u1","type":"assistant","uuid":"a1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:01:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"working on it"}]}}"#,
            r#"{"parentUuid":"a1","type":"attachment","uuid":"q1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:02:00.000Z","attachment":{"type":"queued_command","commandMode":"prompt","prompt":"mid-turn steering note"}}"#,
            r#"{"type":"attachment","uuid":"q2","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:03:00.000Z","attachment":{"type":"queued_command","prompt":[{"type":"image","source":{}},{"type":"text","text":"second queued block"}]}}"#,
            r#"{"type":"attachment","uuid":"other1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:04:00.000Z","attachment":{"type":"file","content":"ignored file body"}}"#,
            r#"{"type":"attachment","isMeta":true,"uuid":"meta1","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:05:00.000Z","attachment":{"type":"queued_command","prompt":"ignored meta"}}"#,
            r#"{"parentUuid":"q2","type":"attachment","uuid":"","sessionId":"11111111-1111-1111-1111-111111111111","cwd":"/Users/me/dev/acme","timestamp":"2026-11-17T11:06:00.000Z","attachment":{"type":"queued_command","source_uuid":"src-q3","prompt":"fallback key prompt"}}"#,
        ]
        .join("\n");
        fs::write(&file, format!("{jsonl}\n")).unwrap();

        let src = source(&file).unwrap();
        let mut items = Vec::new();
        read(&src, &[], "/Users/me", None, &mut |item| {
            items.push(item);
            true
        })
        .unwrap();

        assert_eq!(items.len(), 5);
        assert_eq!(
            (items[0].role, items[0].key.as_str(), items[0].text.as_str()),
            (Role::Prompt, "u1", "first prompt")
        );
        assert_eq!((items[1].role, items[1].text.as_str()), (Role::Reply, "working on it"));
        assert_eq!(
            (items[2].role, items[2].key.as_str(), items[2].time.as_str(), items[2].text.as_str()),
            (Role::Prompt, "q1", "2026-11-17T11:02:00.000Z", "mid-turn steering note")
        );
        assert_eq!(
            (items[3].role, items[3].key.as_str(), items[3].time.as_str(), items[3].text.as_str()),
            (Role::Prompt, "q2:1", "2026-11-17T11:03:00.000Z", "second queued block")
        );
        assert_eq!(
            (items[4].role, items[4].key.as_str(), items[4].text.as_str()),
            (Role::Prompt, "src-q3", "fallback key prompt")
        );
        assert_eq!(items[2].project, "acme");

        // Needle-filtered scan (as `sessions grep --in prompts` uses) finds queued prompts too.
        let hits = scan(&[src], Some("steering note"), None, |_, item| {
            (item.role == Role::Prompt).then_some((item.key, item.text))
        });
        assert_eq!(hits, vec![("q1".to_owned(), "mid-turn steering note".to_owned())]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sources_deduplicates_sessions_across_claude_backup_dirs() {
        let home = temp_dir("dedup");
        let main_proj = home.join(".claude/projects/-Users-me-dev-acme");
        let backup_proj = home.join(".claude-backup/projects/-Users-me-dev-acme");
        let work_proj = home.join(".claude-work/projects/-Users-me-dev-acme");
        fs::create_dir_all(main_proj.join("11111111-1111-1111-1111-111111111111/subagents"))
            .unwrap();
        fs::create_dir_all(backup_proj.join("11111111-1111-1111-1111-111111111111/subagents"))
            .unwrap();
        fs::create_dir_all(&work_proj).unwrap();

        // Identical copy of session 11111111 in ~/.claude and ~/.claude-backup: ~/.claude wins.
        let main_s1 = main_proj.join("11111111-1111-1111-1111-111111111111.jsonl");
        let backup_s1 = backup_proj.join("11111111-1111-1111-1111-111111111111.jsonl");
        fs::write(&main_s1, "{\"a\":1}\n").unwrap();
        fs::write(&backup_s1, "{\"a\":1}\n").unwrap();

        // Identical subagent copy in both folders: counted once.
        let main_sub =
            main_proj.join("11111111-1111-1111-1111-111111111111/subagents/agent-aaaa1111.jsonl");
        let backup_sub =
            backup_proj.join("11111111-1111-1111-1111-111111111111/subagents/agent-aaaa1111.jsonl");
        fs::write(&main_sub, "{\"sub\":1}\n").unwrap();
        fs::write(&backup_sub, "{\"sub\":1}\n").unwrap();

        // Session 22222222 is stale in ~/.claude-backup (which sorts before ~/.claude-work) and
        // larger in ~/.claude-work: the larger live copy in ~/.claude-work must win.
        let backup_s2 = backup_proj.join("22222222-2222-2222-2222-222222222222.jsonl");
        let work_s2 = work_proj.join("22222222-2222-2222-2222-222222222222.jsonl");
        fs::write(&backup_s2, "{\"old\":1}\n").unwrap();
        fs::write(&work_s2, "{\"old\":1}\n{\"new\":2,\"extra\":\"continued\"}\n").unwrap();

        let found = sources_in(&home, None, None);
        let paths: Vec<PathBuf> = found.into_iter().map(|s| s.path).collect();
        assert_eq!(paths.len(), 3, "got: {paths:?}");
        assert!(paths.contains(&fs::canonicalize(&main_s1).unwrap()));
        assert!(paths.contains(&fs::canonicalize(&main_sub).unwrap()));
        assert!(paths.contains(&fs::canonicalize(&work_s2).unwrap()));

        let _ = fs::remove_dir_all(&home);
    }
}
