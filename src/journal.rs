//! The journal of kit's failed calls, for `kit issue file --last`: each one's command line, exit
//! code, time, project and last lines of its stderr, in `<state>/journal.jsonl`.
//!
//! kit's `eprintln!` (main.rs) keeps the last lines kit itself wrote to stderr; programs kit
//! runs write to their own stderr, which kit never redirects, so no process kit leaves behind
//! holds a pipe of kit's. Writing the journal never changes kit's output or exit code: a
//! failure leaves the entry out. A call that exits 0 writes nothing and reads nothing.
//!
//! Sanitization is structural rather than pattern-based:
//! - kit's own argv is kept in full, with values of kit's own secret-bearing flags (`--header`)
//!   and unknown or guessed flags redacted, and URL userinfo and query/assignment-fragment values
//!   redacted.
//! - kit's own error messages stay verbatim (with URL userinfo and query/assignment-fragment
//!   values redacted), so errors such as `--auth FILE: cause` keep their cause.
//! - Everything kit relays from foreign programs (arguments after `--`, `kit run`'s program,
//!   foreign commands after `kit ssh run`'s host or an unrecognized subcommand, and foreign
//!   stderr) is reduced to a skeleton of `&'static str` words from a closed vocabulary plus
//!   counts and lengths, so no secret, multi-line value, positional setter or signed URL from a
//!   foreign program can reach the journal.

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::project::{Project, state_dir};
use crate::slot;

mod vocabulary;
use vocabulary::{GAP, KEYWORDS, PROGRAMS, STDERR_WORDS, SUBCOMMANDS, SYNTAX, WRAPPERS};

/// The stderr lines an entry keeps, and the characters it keeps of each.
const LINES: usize = 20;
const LINE_CHARS: usize = 400;
/// The characters an entry keeps of each argument, so a long `--body` or `--sql` stays small,
/// and the arguments it keeps, so a call over many paths stays small too.
const ARG_CHARS: usize = 300;
const ARGS: usize = 100;
/// The characters a foreign skeleton keeps before its `(… args/chars)` suffix.
const SKELETON_CHARS: usize = 300;
/// Maximum bytes scanned from a foreign script or stderr line when building its skeleton;
/// character and line counts still cover the whole input.
const SCAN_BYTES: usize = 4096;
/// The newest entries the journal keeps, within this many bytes.
const ENTRIES: usize = 100;
const BYTES: usize = 256 * 1024;
/// How long a write waits for the journal's lock: past it the entry is lost, not the call's time.
const LOCK_WAIT: Duration = Duration::from_secs(2);
/// Schema version of entries written with structural sanitization + closed-vocab skeletons.
const VERSION: u8 = 2;

/// The last lines kit wrote to stderr.
static TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The call being journaled, from `start` until `finish` writes it.
static CALL: Mutex<Option<Entry>> = Mutex::new(None);

/// kit's built command tree (with global flags propagated to every subcommand), used to tell
/// kit's own flags and subcommands from unknown flags and foreign commands, and to name kit's
/// subcommands in a foreign skeleton after `kit`.
static KIT: LazyLock<clap::Command> = LazyLock::new(|| {
    use clap::CommandFactory;
    let mut cli = crate::Cli::command();
    cli.build();
    cli
});

/// One call of kit.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since the epoch when the call ended.
    pub time: u64,
    /// kit's own arguments after the program's name, secret-bearing flag values and URL
    /// credentials/query values redacted, each cut to `ARG_CHARS`.
    pub args: Vec<String>,
    /// Closed-vocabulary skeleton plus lengths of the foreign command relayed by this call
    /// (arguments after `--`, `kit run`'s program, or foreign args after an unrecognized
    /// subcommand), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign: Option<String>,
    /// Whether an argument was cut, arguments were left out, or a foreign command was reduced
    /// to a skeleton.
    #[serde(default)]
    pub cut: bool,
    /// The arguments left out past the first `ARGS`.
    #[serde(default)]
    pub more: usize,
    pub exit: i32,
    pub project: Option<Place>,
    pub stderr: Vec<String>,
    /// Sanitization format version: entries at `VERSION` are already sanitized and returned
    /// untouched by `redacted`; older entries (0) are migrated on read.
    #[serde(default)]
    pub version: u8,
}

#[derive(Serialize, Deserialize)]
pub struct Place {
    pub name: String,
    pub root: PathBuf,
    /// origin's `OWNER/REPO`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

impl Place {
    /// Whether this is `project`: the same slug and name, so two repositories' sub-projects
    /// named alike stay apart and a repository's worktrees, named after its main worktree,
    /// share their failures; without a slug on either side, the same root.
    fn is(&self, project: &Project) -> bool {
        match (&self.slug, &project.slug) {
            (Some(ours), Some(theirs)) => {
                ours.eq_ignore_ascii_case(theirs) && self.name == project.name
            }
            _ => self.root == project.root,
        }
    }
}

/// Writes a line to stderr, as std's `eprintln!` does but without panicking when stderr is
/// gone, and keeps it for the journal (kit's own text verbatim with URL redaction; relayed
/// foreign tool stderr tails reduced to a closed-vocabulary skeleton).
pub fn eprint(args: fmt::Arguments) {
    let text = args.to_string();
    let _ = writeln!(io::stderr().lock(), "{text}");
    keep(&text);
}

/// Writes a line relayed from a foreign program verbatim to terminal stderr, and keeps only its
/// closed-vocabulary skeleton plus lengths in the journal.
pub fn eprint_foreign(text: &str) {
    let _ = writeln!(io::stderr().lock(), "{text}");
    push_tail(skeleton_stderr(text));
}

/// Keeps kit's own stderr text for the journal: a foreign-tool stderr tail after
/// `kit: <tool> ...: ` is reduced as a whole (across all lines) to a single skeleton line;
/// otherwise each line stays verbatim with URL userinfo/query values redacted.
pub fn keep(text: &str) {
    if let Some(rest) = text.strip_prefix("kit: ")
        && let Some((prefix, foreign, suffix)) = split_foreign_tool_tail(rest)
    {
        push_tail(format!(
            "kit: {}{}{}",
            redact_urls(prefix),
            skeleton_stderr(foreign),
            redact_urls(suffix)
        ));
        return;
    }
    for line in text.lines() {
        push_tail(sanitize_stderr_line(line));
    }
}

/// Keeps a panic message for the journal verbatim (with only URL redaction).
pub fn keep_panic(text: &str) {
    for line in text.lines() {
        push_tail(redact_urls(line));
    }
}

/// Keeps a clap error for a refused call: guessed flag names stay named (with any inline
/// values redacted), URL userinfo/query values are redacted, and non-flag unexpected arguments
/// or whitespace/`=`-bearing unrecognized subcommands are reduced to a skeleton.
pub fn keep_clap(error: &clap::Error, rendered: &str) {
    let sanitized = sanitize_clap_error(error, rendered);
    for line in sanitized.lines() {
        push_tail(redact_urls(line));
    }
}

/// Keeps an already-sanitized journal line (such as `output::exit`'s formatted error chain).
pub fn keep_raw(text: &str) {
    for line in text.lines() {
        push_tail(line.to_owned());
    }
}

fn push_tail(line: String) {
    let Ok(mut tail) = TAIL.lock() else { return };
    if tail.len() == LINES {
        tail.pop_front();
    }
    tail.push_back(cut(&line, LINE_CHARS));
}

/// `text`'s first `chars` characters, and `…` when it had more.
fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Starts journaling this call in `project`. A call outside a project is left out, since
/// `--last` reads only the current project's calls.
pub fn start(project: Option<&Project>) {
    let Some(project) = project else { return };
    let entry = Entry {
        time: 0,
        args: Vec::new(),
        foreign: None,
        cut: false,
        more: 0,
        exit: 0,
        project: Some(Place {
            name: project.name.clone(),
            root: project.root.clone(),
            slug: project.slug.clone(),
        }),
        stderr: Vec::new(),
        version: VERSION,
    };
    if let Ok(mut call) = CALL.lock() {
        *call = Some(entry);
    }
}

/// Writes the call `start` began when it failed, once; without `start` or with exit 0 it does
/// nothing. A detached run records its exit code here first. Returns the entry when it wrote
/// one.
pub fn finish(code: i32) -> Option<Written> {
    crate::detach::finish(code);
    let mut entry = CALL.lock().ok().and_then(|mut call| call.take())?;
    if code == 0 {
        return None;
    }
    entry.time = slot::now();
    entry.exit = code;
    entry.version = VERSION;
    // Sanitized before cutting, so no cut can split a flag or URL from what marks it.
    let raw: Vec<String> =
        std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let (mut args, foreign) = sanitize_args(raw);
    entry.more = args.len().saturating_sub(ARGS);
    args.truncate(ARGS);
    entry.cut = entry.more > 0
        || foreign.is_some()
        || args.iter().any(|arg| arg.chars().count() > ARG_CHARS);
    entry.args = args.iter().map(|arg| cut(arg, ARG_CHARS)).collect();
    entry.foreign = foreign;
    entry.stderr = TAIL.lock().map(|tail| tail.iter().cloned().collect()).unwrap_or_default();
    write(&entry).ok()?;
    let place = entry.project.take()?;
    Some(Written { id: crate::issue::last_id(&place.name, entry), place })
}

/// A call `finish` wrote.
pub struct Written {
    /// The ID `kit issue file --last ID` takes.
    pub id: String,
    place: Place,
}

impl Written {
    /// The call's project root when `kit issue file` run from the current directory would not
    /// find the call: the directory is in another project, or in none kit can read.
    pub fn elsewhere(&self) -> Option<&Path> {
        let here = std::env::current_dir().ok().and_then(|cwd| Project::find(&cwd));
        let found = here.is_some_and(|here| here.config_error.is_none() && self.place.is(&here));
        (!found).then_some(self.place.root.as_path())
    }
}

fn path() -> io::Result<PathBuf> {
    Ok(state_dir().map_err(io::Error::other)?.join("journal.jsonl"))
}

/// The journal's text, empty when there is none. Bytes that are not UTF-8, such as a write a
/// killed kit cut inside a character, read as U+FFFD, so such a journal stays readable and
/// bounded.
fn read() -> io::Result<String> {
    match fs::read(path()?) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// Appends `entry` under the journal's lock, and drops the oldest entries past the bounds.
fn write(entry: &Entry) -> io::Result<()> {
    let path = path()?;
    let dir = path.parent().expect("a file in the state directory");
    fs::create_dir_all(dir)?;
    let private = || {
        let mut options = File::options();
        options.mode(0o600);
        options
    };
    let lock = private().create(true).append(true).open(dir.join("journal.lock"))?;
    // Another kit holds the lock only while it writes; one that stalls costs this entry, not
    // the call's time.
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20))
            }
            Err(_) => return Err(io::Error::other("the journal stayed locked")),
        }
    }
    let mut line = serde_json::to_string(entry)? + "\n";
    let old = read()?;
    let mut lines: VecDeque<&str> = old.lines().collect();
    let mut bytes = old.len() + line.len();
    if lines.len() < ENTRIES && bytes <= BYTES {
        // The end of a write a killed kit cut short stays a line of its own.
        if !old.is_empty() && !old.ends_with('\n') {
            line.insert(0, '\n');
        }
        return private().create(true).append(true).open(&path)?.write_all(line.as_bytes());
    }
    // Past a bound the journal shrinks to three quarters of it, so it is rewritten once in many
    // calls.
    while !lines.is_empty() && (lines.len() >= ENTRIES * 3 / 4 || bytes > BYTES * 3 / 4) {
        bytes -= lines.pop_front().map_or(0, |dropped| dropped.len() + 1);
    }
    let temp = dir.join("journal.jsonl.tmp");
    let mut file = private().create(true).write(true).truncate(true).open(&temp)?;
    for kept in lines {
        file.write_all(kept.as_bytes())?;
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    fs::rename(&temp, &path)
}

/// The calls in `project` that exited with a code other than 0, newest first.
pub fn failures(project: &Project) -> io::Result<Vec<Entry>> {
    let text = read()?;
    // One file, appended in order, so its lines reversed are newest first.
    // A line cut short by a write in progress fails to parse and is skipped.
    Ok(text
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|entry| {
            entry.exit != 0 && entry.project.as_ref().is_some_and(|place| place.is(project))
        })
        .collect())
}

impl Entry {
    /// Returns the entry sanitized under the current rules. Entries written at `VERSION` are
    /// already sanitized (so counts/lengths are never double-skeletonized); older entries are
    /// migrated on read.
    pub fn redacted(mut self) -> Entry {
        if self.version >= VERSION {
            return self;
        }
        let (args, foreign) = sanitize_args(self.args);
        self.cut |= foreign.is_some();
        self.args = args;
        if self.foreign.is_none() {
            self.foreign = foreign;
        }
        for line in &mut self.stderr {
            *line = sanitize_legacy_stderr_line(line);
        }
        self.version = VERSION;
        self
    }
}

/// Sanitizes kit's own error text (not foreign stderr): redacts URL userinfo and query or
/// assignment-fragment values, keeping kit's own words verbatim.
pub fn sanitize_kit_text(text: &str) -> String {
    redact_urls(text)
}

/// Sanitizes one cause string from an `anyhow::Error` chain for the journal: checks for a
/// foreign-tool stderr tail across the whole (possibly multi-line) cause first, reducing it to
/// a closed-vocabulary skeleton; otherwise redacts only URL userinfo/query values.
pub fn sanitize_error_cause(cause: &str) -> String {
    if let Some((prefix, foreign, suffix)) = split_foreign_tool_tail(cause) {
        return format!(
            "{}{}{}",
            redact_urls(prefix),
            skeleton_stderr(foreign),
            redact_urls(suffix)
        );
    }
    redact_urls(cause)
}

/// Sanitizes a clap error message before journaling.
fn sanitize_clap_error(error: &clap::Error, rendered: &str) -> String {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    match error.kind() {
        ErrorKind::InvalidSubcommand => {
            if let Some(ContextValue::String(sub)) = error.get(ContextKind::InvalidSubcommand)
                && is_opaque_subcommand(sub)
            {
                let replacement = skeleton_stderr(sub);
                return replace_clap_token(rendered, sub, &replacement);
            }
        }
        ErrorKind::UnknownArgument => {
            if let Some(ContextValue::String(invalid)) = error.get(ContextKind::InvalidArg) {
                let replacement = sanitize_clap_invalid_arg(invalid);
                if replacement != *invalid {
                    return replace_clap_token(rendered, invalid, &replacement);
                }
            }
        }
        _ => {}
    }
    rendered.to_owned()
}

/// Whether an unrecognized subcommand looks like a pasted shell command or assignment rather
/// than a plain guessed command name or URL.
fn is_opaque_subcommand(sub: &str) -> bool {
    sub.chars().any(char::is_whitespace) || (sub.contains('=') && !sub.contains("://"))
}

/// Sanitizes a clap `InvalidArg` token: guessed flag names stay named (with inline/attached
/// values or whitespace redacted as in `emit_unknown_flag`), while any non-flag unexpected
/// positional argument on any command is reduced to a closed-vocabulary skeleton.
fn sanitize_clap_invalid_arg(invalid: &str) -> String {
    if let Some(rest) = invalid.strip_prefix("--") {
        if let Some((name, _)) = rest.split_once('=') {
            return if !name.is_empty() && !name.chars().any(char::is_whitespace) {
                format!("--{name}=***")
            } else {
                "***".to_owned()
            };
        }
        return if invalid.chars().any(char::is_whitespace) {
            "***".to_owned()
        } else {
            invalid.to_owned()
        };
    }
    if let Some(rest) = invalid.strip_prefix('-')
        && !rest.is_empty()
    {
        let mut chars = rest.chars();
        let first = chars.next().expect("non-empty");
        if first.is_whitespace() {
            return "***".to_owned();
        }
        return if chars.as_str().is_empty() {
            format!("-{first}")
        } else {
            format!("-{first}***")
        };
    }
    skeleton_stderr(invalid)
}

/// Replaces clap's quoted occurrences of `raw` (in both `error:` and `tip: to pass '...' as a
/// value, use '-- ...'`) with `replacement`.
fn replace_clap_token(rendered: &str, raw: &str, replacement: &str) -> String {
    let rendered = rendered.replace(&format!("'-- {raw}'"), &format!("'-- {replacement}'"));
    rendered.replace(&format!("'{raw}'"), &format!("'{replacement}'"))
}

/// Sanitizes a stderr line recorded via `eprint` / `keep`: kit's own lines stay verbatim (URL
/// userinfo and query/assignment-fragment values redacted), while foreign-tool stderr tails
/// formatted after `kit: <tool> ...: ` are reduced to a closed-vocabulary skeleton.
fn sanitize_stderr_line(line: &str) -> String {
    if let Some(rest) = line.strip_prefix("kit: ")
        && let Some((prefix, foreign, suffix)) = split_foreign_tool_tail(rest)
    {
        return format!(
            "kit: {}{}{}",
            redact_urls(prefix),
            skeleton_stderr(foreign),
            redact_urls(suffix)
        );
    }
    redact_urls(line)
}

/// Sanitizes a stderr line read from an older (`version < VERSION`) journal entry: lines that
/// do not look like kit's own or clap's are reduced to a foreign stderr skeleton.
fn sanitize_legacy_stderr_line(line: &str) -> String {
    if line.starts_with("kit: ") {
        return sanitize_stderr_line(line);
    }
    let own = line.starts_with("error: ")
        || line.starts_with("Usage: ")
        || line.starts_with("For more information")
        || line.starts_with("  tip: ")
        || line.starts_with("warning: ")
        || line.starts_with("thread '")
        || line.starts_with("panicked at ")
        || line.is_empty();
    if own { redact_urls(line) } else { skeleton_stderr(line) }
}

/// Detects errors where kit formats a foreign tool's stderr after a `<tool> ...: ` prefix
/// (such as `git`, `tea api`, `docker`, `ffmpeg`, `ffprobe`, `lsof`, or `[deploy] paths: git
/// archive`). Returns `(prefix, foreign, suffix)` so kit's own text stays verbatim while the
/// entire foreign stderr slice (including any trailing lines) becomes a skeleton.
fn split_foreign_tool_tail(rest: &str) -> Option<(&str, &str, &str)> {
    // `kit.toml: [deploy] paths: git archive refuses them: <git stderr>`
    const DEPLOY_ARCHIVE: &str = "kit.toml: [deploy] paths: git archive refuses them: ";
    if let Some(tail) = rest.strip_prefix(DEPLOY_ARCHIVE)
        && !tail.is_empty()
    {
        return Some((&rest[..DEPLOY_ARCHIVE.len()], tail, ""));
    }
    // `tea api METHOD ENDPOINT: EXIT: <tea stderr>`
    if let Some(after) = rest.strip_prefix("tea api ") {
        let first = after.find(": ")?;
        let after_first = &after[first + 2..];
        let second = after_first.find(": ")?;
        let split = "tea api ".len() + first + 2 + second + 2;
        let tail = &rest[split..];
        return (!tail.is_empty()).then_some((&rest[..split], tail, ""));
    }
    // `lsof: STATUS: <lsof stderr>`
    if let Some(after) = rest.strip_prefix("lsof: ") {
        let second = after.find(": ")?;
        let split = "lsof: ".len() + second + 2;
        let tail = &rest[split..];
        return (!tail.is_empty()).then_some((&rest[..split], tail, ""));
    }
    // `git <subcmd...>: <git stderr>`, `git <subcmd...>: exit status N: <git stderr>`, and
    // `git <subcmd...>: no answer in Ns (<stderr>), stopped`.
    if let Some(after) = rest.strip_prefix("git ") {
        let split = after.find(": ")?;
        let first_word = after[..split].split_whitespace().next()?;
        let is_git_sub = first_word.starts_with('-')
            || SUBCOMMANDS
                .iter()
                .find(|(name, _)| *name == "git")
                .is_some_and(|(_, subs)| subs.contains(&first_word));
        let base = "git ".len() + split + 2;
        let tail = &rest[base..];
        if is_git_sub && !tail.is_empty() {
            if tail.starts_with("no answer in ") {
                if let (Some(open), Some(close)) = (tail.find(" ("), tail.rfind("), stopped"))
                    && open + 2 < close
                {
                    return Some((
                        &rest[..base + open + 2],
                        &tail[open + 2..close],
                        &tail[close..],
                    ));
                }
                return None;
            }
            if tail.starts_with("exit status ")
                && let Some(second) = tail.find(": ")
            {
                let start = base + second + 2;
                let foreign = &rest[start..];
                if !foreign.is_empty() {
                    return Some((&rest[..start], foreign, ""));
                }
            }
            return Some((&rest[..base], tail, ""));
        }
    }
    // `docker <subcmd> ...: <docker stderr>`
    if let Some(after) = rest.strip_prefix("docker ") {
        let split = after.find(": ")?;
        let first_word = after[..split].split_whitespace().next()?;
        let is_docker_sub = SUBCOMMANDS
            .iter()
            .find(|(name, _)| *name == "docker")
            .is_some_and(|(_, subs)| subs.contains(&first_word));
        let base = "docker ".len() + split + 2;
        let tail = &rest[base..];
        if is_docker_sub && !tail.is_empty() {
            return Some((&rest[..base], tail, ""));
        }
    }
    // `ffmpeg ...: <ffmpeg stderr>` / `ffprobe ...: <ffprobe stderr>`
    for tool in ["ffmpeg ", "ffprobe "] {
        if let Some(after) = rest.strip_prefix(tool) {
            let split = after.find(": ")?;
            let base = tool.len() + split + 2;
            let tail = &rest[base..];
            if !tail.is_empty() {
                return Some((&rest[..base], tail, ""));
            }
        }
    }
    None
}

/// Splits raw argv (after argv[0]) into kit's own sanitized argv and an optional
/// closed-vocabulary skeleton of any foreign command relayed by this call.
pub(crate) fn sanitize_args(raw: Vec<String>) -> (Vec<String>, Option<String>) {
    let mut out = Vec::with_capacity(raw.len());
    let mut foreign: Option<String> = None;
    let mut cmd: &clap::Command = &KIT;
    let mut path: Vec<&'static str> = Vec::new();
    let mut positionals: usize = 0;
    let mut saw_until = false;
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if arg == "--" {
            out.push("--".to_owned());
            if i + 1 < raw.len() {
                foreign = Some(skeleton_command(&raw[i + 1..]));
            }
            break;
        }
        // `kit run` takes its foreign program with `trailing_var_arg + allow_hyphen_values`,
        // so the first word that is not a known flag of `kit run` starts the foreign command.
        if path.as_slice() == ["run"] {
            if let Some(matched) = find_flag(cmd, arg) {
                i = emit_known_flag(&mut out, &raw, i, matched);
                continue;
            }
            foreign = Some(skeleton_command(&raw[i..]));
            break;
        }
        // `kit wait --until` without `--`: any positional or unknown flag after `--until` is
        // the foreign program the agent forgot to put after `--`.
        if path.as_slice() == ["wait"] && saw_until && find_flag(cmd, arg).is_none() {
            foreign = Some(skeleton_command(&raw[i..]));
            break;
        }
        // `kit ssh run`: positional 0 is ALIAS; after ALIAS, a quoted command string (with
        // whitespace/newlines), an unknown flag, or multiple positional args without `--` is a
        // foreign command the agent forgot to put after `--`.
        if path.as_slice() == ["ssh", "run"] && positionals >= 1 {
            if let Some(matched) = find_flag(cmd, arg) {
                i = emit_known_flag(&mut out, &raw, i, matched);
                continue;
            }
            let is_quoted_command = arg.chars().any(char::is_whitespace);
            let is_unknown_flag = arg.starts_with('-') && arg != "-";
            let has_extra_non_flag = has_extra_ssh_run_arg(cmd, &raw[i + 1..]);
            if is_quoted_command || is_unknown_flag || has_extra_non_flag {
                foreign = Some(skeleton_command(&raw[i..]));
                break;
            }
            out.push(redact_urls(arg));
            positionals += 1;
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            if let Some(matched) = find_flag(cmd, arg) {
                if path.as_slice() == ["wait"] && matched.arg.is_some_and(|a| a.get_id() == "until")
                {
                    saw_until = true;
                }
                i = emit_known_flag(&mut out, &raw, i, matched);
            } else {
                i = emit_unknown_flag(&mut out, &raw, i);
            }
            continue;
        }
        if cmd.has_subcommands() {
            if let Some(sub) = find_subcommand(cmd, arg) {
                out.push(arg.clone());
                path.push(sub.get_name());
                cmd = sub;
                positionals = 0;
                i += 1;
                continue;
            }
            // Unrecognized subcommand: keep the guessed name (with URL redaction unless it
            // holds whitespace/newlines or `=` outside a URL), and reduce anything after it to a
            // foreign skeleton.
            if is_opaque_subcommand(arg) {
                foreign = Some(skeleton_command(&raw[i..]));
            } else {
                out.push(redact_urls(arg));
                if i + 1 < raw.len() {
                    foreign = Some(skeleton_command(&raw[i + 1..]));
                }
            }
            break;
        }
        if max_positionals(cmd).is_some_and(|limit| positionals >= limit) {
            foreign = Some(skeleton_command(&raw[i..]));
            break;
        }
        out.push(redact_urls(arg));
        positionals += 1;
        i += 1;
    }
    (out, foreign)
}

/// Maximum number of positional arguments `cmd` accepts before `--`, or `None` if unbounded.
fn max_positionals(cmd: &clap::Command) -> Option<usize> {
    let mut total: usize = 0;
    for arg in cmd.get_positionals() {
        if arg.is_last_set() {
            continue;
        }
        if matches!(arg.get_action(), clap::ArgAction::Append) {
            return None;
        }
        let max = arg.get_num_args().map_or(1, |r| r.max_values());
        if max == usize::MAX {
            return None;
        }
        total = total.checked_add(max)?;
    }
    Some(total)
}

/// Whether `rest` (after the first positional past `ALIAS` in `kit ssh run`) contains any
/// argument before `--` that is not a known flag of `kit ssh run` (meaning the caller passed
/// multiple words of a command without `--`).
fn has_extra_ssh_run_arg(cmd: &clap::Command, rest: &[String]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--" {
            return false;
        }
        if let Some(matched) = find_flag(cmd, arg) {
            i = advance_known_flag(rest, i, matched);
            continue;
        }
        return true;
    }
    false
}

/// A matched flag of a clap command, with any inline value (`--flag=val` or `-xval`).
struct MatchedFlag<'a> {
    arg: Option<&'a clap::Arg>,
    /// The flag spelling before any inline value (e.g. `"--header"` or `"-F"`).
    prefix: &'a str,
    /// Inline value attached via `=` (`--flag=val`) or directly after a short flag (`-xval`).
    inline: Option<(&'static str, &'a str)>,
}

/// Looks up `token` among `cmd`'s known flags (long names, aliases, short names, `--help`/`-h`,
/// `--version`/`-V`).
fn find_flag<'a>(cmd: &'a clap::Command, token: &'a str) -> Option<MatchedFlag<'a>> {
    if let Some(rest) = token.strip_prefix("--") {
        let (name, value) = match rest.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (rest, None),
        };
        if matches!(name, "help" | "version") && value.is_none() {
            return Some(MatchedFlag { arg: None, prefix: token, inline: None });
        }
        let arg = cmd.get_arguments().find(|arg| {
            arg.get_long() == Some(name)
                || arg.get_all_aliases().into_iter().flatten().any(|alias| alias == name)
        })?;
        // A boolean flag given `=VALUE` (such as `--until="curl -u a:b ..."`) is rejected by
        // clap; return None so its value is redacted/skeletonized instead of stored verbatim.
        if value.is_some() && !arg.get_action().takes_values() {
            return None;
        }
        let prefix = &token[..2 + name.len()];
        return Some(MatchedFlag { arg: Some(arg), prefix, inline: value.map(|val| ("=", val)) });
    }
    let rest = token.strip_prefix('-')?;
    let mut chars = rest.chars();
    let first = chars.next()?;
    let after_first = chars.as_str();
    if matches!(first, 'h' | 'V') && after_first.is_empty() {
        return Some(MatchedFlag { arg: None, prefix: token, inline: None });
    }
    let find_short = |ch: char| {
        cmd.get_arguments().find(|arg| {
            arg.get_short() == Some(ch)
                || arg.get_all_short_aliases().into_iter().flatten().any(|alias| alias == ch)
        })
    };
    let arg = find_short(first)?;
    if after_first.is_empty() {
        return Some(MatchedFlag { arg: Some(arg), prefix: token, inline: None });
    }
    if arg.get_action().takes_values() {
        let prefix = &token[..1 + first.len_utf8()];
        let (sep, val) = match after_first.strip_prefix('=') {
            Some(val) => ("=", val),
            None => ("", after_first),
        };
        return Some(MatchedFlag { arg: Some(arg), prefix, inline: Some((sep, val)) });
    }
    // Bundled boolean short flags (e.g. `-Fi` on `kit code find`).
    if after_first
        .chars()
        .all(|ch| find_short(ch).is_some_and(|flag| !flag.get_action().takes_values()))
    {
        return Some(MatchedFlag { arg: Some(arg), prefix: token, inline: None });
    }
    None
}

/// Looks up a non-hidden subcommand of `cmd` by name or alias.
fn find_subcommand<'a>(cmd: &'a clap::Command, name: &str) -> Option<&'a clap::Command> {
    cmd.get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .find(|sub| sub.get_name() == name || sub.get_all_aliases().any(|alias| alias == name))
}

/// Whether `arg` is one of kit's own secret-bearing flags (`--header` in `src/origin.rs`).
fn is_secret_header_flag(arg: Option<&clap::Arg>) -> bool {
    arg.is_some_and(|arg| arg.get_id() == "header")
}

/// Whether `arg` is `--http-auth`, whose normal value is a file path but might accidentally carry
/// inline `user:password` credentials if misused.
fn is_http_auth_flag(arg: Option<&clap::Arg>) -> bool {
    arg.is_some_and(|arg| arg.get_id() == "http_auth")
}

/// Sanitizes `--http-auth`'s value: keeps normal file paths intact (like `--auth`), while
/// redacting inline `user:password` values (containing `:` with no `/` before the first `:`,
/// so passwords with `/` or `:` are still redacted).
fn sanitize_http_auth_arg(val: &str) -> String {
    if val.split_once(':').is_some_and(|(before, _)| !before.contains('/')) {
        "***".into()
    } else {
        redact_urls(val)
    }
}

/// Emits a known kit flag and any following values it consumes, returning the next index in `raw`.
fn emit_known_flag(
    out: &mut Vec<String>,
    raw: &[String],
    i: usize,
    matched: MatchedFlag<'_>,
) -> usize {
    let sanitize_val = |val: &str| {
        if is_secret_header_flag(matched.arg) {
            redact_header(val)
        } else if is_http_auth_flag(matched.arg) {
            sanitize_http_auth_arg(val)
        } else {
            redact_urls(val)
        }
    };
    if let Some((sep, val)) = matched.inline {
        let sanitized = sanitize_val(val);
        out.push(format!("{}{sep}{sanitized}", matched.prefix));
        return i + 1;
    }
    out.push(raw[i].clone());
    let Some(arg) = matched.arg else {
        return i + 1;
    };
    let takes_values = arg.get_action().takes_values();
    if !takes_values || arg.is_require_equals_set() {
        return i + 1;
    }
    let range = arg.get_num_args();
    let min = range.map_or(1, |r| r.min_values());
    let max = range.map_or(1, |r| r.max_values());
    let allow_hyphen = arg.is_allow_hyphen_values_set();
    let mut next = i + 1;
    let count = if min > 0 { min } else { usize::from(max > 0) };
    for taken in 0..count {
        let Some(val) = raw.get(next) else { break };
        if val == "--" && !allow_hyphen {
            break;
        }
        // Optional-value flags (min == 0, e.g. `--scheme`, `--last`) only consume a non-flag.
        if taken >= min && val.starts_with('-') {
            break;
        }
        out.push(sanitize_val(val));
        next += 1;
    }
    next
}

/// Advances past a known kit flag and its values in `raw` without emitting anything.
fn advance_known_flag(raw: &[String], i: usize, matched: MatchedFlag<'_>) -> usize {
    if matched.inline.is_some() {
        return i + 1;
    }
    let Some(arg) = matched.arg else {
        return i + 1;
    };
    if !arg.get_action().takes_values() || arg.is_require_equals_set() {
        return i + 1;
    }
    let range = arg.get_num_args();
    let min = range.map_or(1, |r| r.min_values());
    let max = range.map_or(1, |r| r.max_values());
    let allow_hyphen = arg.is_allow_hyphen_values_set();
    let mut next = i + 1;
    let count = if min > 0 { min } else { usize::from(max > 0) };
    for taken in 0..count {
        let Some(val) = raw.get(next) else { break };
        if val == "--" && !allow_hyphen {
            break;
        }
        if taken >= min && val.starts_with('-') {
            break;
        }
        next += 1;
    }
    next
}

/// Emits an unknown (guessed) flag with its value redacted so an unrecognized `--token`,
/// `--pw=…`, `-p…`, `-H …`, etc. cannot leak its value.
fn emit_unknown_flag(out: &mut Vec<String>, raw: &[String], i: usize) -> usize {
    let arg = &raw[i];
    if let Some(rest) = arg.strip_prefix("--") {
        if let Some((name, _)) = rest.split_once('=') {
            if !name.is_empty() && !name.chars().any(char::is_whitespace) {
                out.push(format!("--{name}=***"));
            } else {
                out.push("***".to_owned());
            }
            return i + 1;
        }
        if arg.chars().any(char::is_whitespace) {
            out.push("***".to_owned());
        } else {
            out.push(arg.clone());
        }
        if let Some(next) = raw.get(i + 1)
            && !next.starts_with('-')
        {
            out.push("***".to_owned());
            return i + 2;
        }
        return i + 1;
    }
    // Single-dash unknown flag: `-pSecret` becomes `-p***`, `-H value` becomes `-H ***`.
    let mut chars = arg.chars();
    let dash = chars.next();
    let short = chars.next();
    let rest = chars.as_str();
    if dash == Some('-')
        && let Some(ch) = short
        && !ch.is_whitespace()
    {
        if !rest.is_empty() {
            out.push(format!("-{ch}***"));
            return i + 1;
        }
        out.push(format!("-{ch}"));
        if let Some(next) = raw.get(i + 1)
            && !next.starts_with('-')
        {
            out.push("***".to_owned());
            return i + 2;
        }
        return i + 1;
    }
    out.push("***".to_owned());
    i + 1
}

/// A header's value as `***`, keeping a valid single-line HTTP header name and dropping the
/// whole value (including any newlines) otherwise.
fn redact_header(header: &str) -> String {
    if let Some((name, _)) = header.split_once(':') {
        let name = name.trim();
        if !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return format!("{name}: ***");
        }
    }
    "***".into()
}

/// Redacts URL userinfo (`scheme://user:pass@host` -> `scheme://***@host`), URL query
/// parameter values (`?a=1&sig=x` -> `?a=***&sig=***`), and assignment-bearing URL fragments
/// (`#access_token=x` -> `#access_token=***`) in `text`, leaving everything else verbatim.
pub(crate) fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(rel) = text[cursor..].find("://") {
        let sep = cursor + rel;
        let scheme_start = find_scheme_start(text, cursor, sep);
        let Some(start) = scheme_start else {
            out.push_str(&text[cursor..sep + 3]);
            cursor = sep + 3;
            continue;
        };
        let rest_start = sep + 3;
        let end = find_url_end(text, rest_start);
        out.push_str(&text[cursor..start]);
        out.push_str(&text[start..rest_start]);
        out.push_str(&redact_url_rest(&text[rest_start..end]));
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Finds the start byte of a URL scheme immediately before `://` at `sep`, not before `limit`.
fn find_scheme_start(text: &str, limit: usize, sep: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut start = sep;
    while start > limit {
        let b = bytes[start - 1];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
            start -= 1;
        } else {
            break;
        }
    }
    (start < sep && bytes[start].is_ascii_alphabetic()).then_some(start)
}

/// Finds the end byte of a URL starting after `://` at `from`: stops before whitespace, quotes,
/// angle brackets, or unmatched trailing prose punctuation.
fn find_url_end(text: &str, from: usize) -> usize {
    let tail = &text[from..];
    let mut end = tail
        .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | '<' | '>'))
        .map_or(text.len(), |offset| from + offset);
    while end > from {
        let last = text.as_bytes()[end - 1];
        let trim = match last {
            b',' | b';' => true,
            b')' => !text[from..end - 1].contains('('),
            b']' => !text[from..end - 1].contains('['),
            _ => false,
        };
        if trim {
            end -= 1;
        } else {
            break;
        }
    }
    end
}

/// Redacts userinfo, query values and assignment-bearing fragment values in the part of a URL
/// after `scheme://`.
fn redact_url_rest(rest: &str) -> String {
    let mut out = String::with_capacity(rest.len());
    let first_delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority_end = match rest[..first_delim].rfind('@') {
        Some(at) => Some(at),
        None => {
            // A password containing `/`, `?` or `#` puts `@` after `first_delim`, while the
            // prefix before `first_delim` starts with `user:pass` (not `host:numeric-port` or an
            // IPv6 literal `[::1]:8080`).
            let prefix = &rest[..first_delim];
            let has_non_port_colon = !prefix.starts_with('[')
                && prefix.split_once(':').is_some_and(|(_, after)| {
                    after.is_empty() || !after.bytes().all(|b| b.is_ascii_digit())
                });
            if has_non_port_colon { rest.rfind('@') } else { None }
        }
    };
    let after_auth = match authority_end {
        Some(at) => {
            out.push_str("***@");
            &rest[at + 1..]
        }
        None => rest,
    };
    let (before_frag, frag) = match after_auth.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (after_auth, None),
    };
    match before_frag.split_once('?') {
        Some((path, query)) => {
            out.push_str(path);
            out.push('?');
            out.push_str(&redact_params(query));
        }
        None => out.push_str(before_frag),
    }
    if let Some(frag) = frag {
        out.push('#');
        if frag.contains('=') {
            out.push_str(&redact_params(frag));
        } else {
            out.push_str(frag);
        }
    }
    out
}

/// Redacts every parameter value in an `&`-separated query or fragment string while keeping
/// plain parameter names (`a=1&sig=xyz` -> `a=***&sig=***`, `raw` -> `***`).
fn redact_params(params: &str) -> String {
    if params.is_empty() {
        return String::new();
    }
    params
        .split('&')
        .map(|part| match part.split_once('=') {
            Some((key, _))
                if !key.is_empty()
                    && key.len() <= 64
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) =>
            {
                format!("{key}=***")
            }
            Some(_) | None if part.is_empty() => String::new(),
            _ => "***".to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Builds a closed-vocabulary skeleton plus counts/lengths of a foreign command's arguments.
/// Every word outside the numeric `(N args, M chars[, +L lines])` suffix is a `&'static str`
/// from `vocabulary.rs` or kit's non-hidden subcommands, so no input text can leak through.
pub fn skeleton_command(words: &[String]) -> String {
    let count = words.len();
    let chars: usize = words.iter().map(|word| word.chars().count()).sum();
    let extra_lines: usize = words.iter().map(|word| count_line_breaks(word)).sum();
    let bones = if words.len() == 1 && words[0].chars().any(char::is_whitespace) {
        let (first, _) = first_line(&words[0]);
        bones_shell(capped_prefix(first, SCAN_BYTES))
    } else {
        bones_argv(words)
    };
    let suffix = format_counts(Some(count), chars, extra_lines);
    format_skeleton(bones, &suffix)
}

/// Builds a closed-vocabulary skeleton plus lengths of foreign stderr or log text. Every word
/// outside the numeric `(M chars[, +L lines])` suffix is a `&'static str` from `vocabulary.rs`,
/// so no foreign output can leak through.
pub fn skeleton_stderr(text: &str) -> String {
    let chars = text.chars().count();
    let extra_lines = count_line_breaks(text);
    let first = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
    let bones = stderr_bones(capped_prefix(first, SCAN_BYTES));
    let suffix = format_counts(None, chars, extra_lines);
    format_skeleton(bones, &suffix)
}

/// Formats `bones` (all `&'static str`) and `suffix` within `SKELETON_CHARS`, truncating
/// between words while keeping `suffix` intact.
fn format_skeleton(mut words: Vec<&'static str>, suffix: &str) -> String {
    if words.is_empty() {
        words.push(GAP);
    }
    let suffix_chars = suffix.chars().count();
    let room = SKELETON_CHARS.saturating_sub(suffix_chars + 1);
    let ends: Vec<usize> = words
        .iter()
        .scan(0, |end, word| {
            *end += usize::from(*end > 0) + word.chars().count();
            Some(*end)
        })
        .collect();
    if ends.last().is_some_and(|&end| end > room) {
        words.truncate(ends.iter().take_while(|&&end| end + 2 <= room).count());
        if words.last() != Some(&GAP) {
            words.push(GAP);
        }
    }
    format!("{} {suffix}", words.join(" "))
}

fn format_counts(args: Option<usize>, chars: usize, extra_lines: usize) -> String {
    let mut parts = Vec::new();
    if let Some(n) = args {
        parts.push(format!("{n} {}", if n == 1 { "arg" } else { "args" }));
    }
    parts.push(format!("{chars} {}", if chars == 1 { "char" } else { "chars" }));
    if extra_lines > 0 {
        parts.push(format!("+{extra_lines} {}", if extra_lines == 1 { "line" } else { "lines" }));
    }
    format!("({})", parts.join(", "))
}

/// Counts line breaks (`\n`, `\r\n`, or bare `\r`) inside `text`.
fn count_line_breaks(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut breaks = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            breaks += 1;
            i += usize::from(bytes.get(i + 1) == Some(&b'\n')) + 1;
        } else if bytes[i] == b'\n' {
            breaks += 1;
            i += 1;
        } else {
            i += 1;
        }
    }
    breaks
}

/// Prefix of `text` up to at most `max_bytes`, on a UTF-8 char boundary.
fn capped_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Closed-vocabulary words for one line of foreign stderr: strictly `&'static str` from
/// `STDERR_WORDS`, `PROGRAMS` and `GAP`.
fn stderr_bones(line: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    let push = |out: &mut Vec<&'static str>, word: &'static str| {
        if word != GAP || out.last() != Some(&GAP) {
            out.push(word);
        }
    };
    for token in line.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(c, ':' | ',' | '.' | ';' | '(' | ')' | '[' | ']' | '!' | '?')
        });
        let matched = if trimmed.is_empty() {
            None
        } else {
            STDERR_WORDS
                .iter()
                .chain(PROGRAMS.iter())
                .find(|word| word.eq_ignore_ascii_case(trimmed))
                .copied()
        };
        push(&mut out, matched.unwrap_or(GAP));
    }
    out
}

/// Closed-vocabulary words for a foreign command's already-split argv words. Every returned
/// word is a `&'static str` from `vocabulary.rs` or kit's command tree.
fn bones_argv(words: &[String]) -> Vec<&'static str> {
    let mut bones = Bones {
        out: Vec::new(),
        stage: Stage::Lead { wrapped: false },
        target: false,
        until: None,
    };
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        let bare = !word.is_empty()
            && !word.contains("://")
            && !word.chars().any(|c| c.is_whitespace() || c.is_control());
        let was_lead = matches!(bones.stage, Stage::Lead { .. });
        bones.word(word, bare);
        // For `sh -c SCRIPT` / `bash -lc SCRIPT` / `zsh -c SCRIPT`, also skeletonize the first
        // line of `SCRIPT` using the closed-vocabulary shell lexer.
        if was_lead
            && matches!(bones.out.last().copied(), Some("sh" | "bash" | "zsh"))
            && let Some(flag) = words.get(i + 1)
            && is_shell_c_flag(flag)
            && let Some(script) = words.get(i + 2)
        {
            bones.push(GAP);
            let (first, _) = first_line(script);
            for shell_word in bones_shell(capped_prefix(first, SCAN_BYTES)) {
                bones.push(shell_word);
            }
            if i + 3 < words.len() {
                bones.push(GAP);
            }
            break;
        }
        i += 1;
    }
    bones.out
}

/// Whether `flag` is a shell `-c` flag (such as `-c`, `-lc`, `-ec`).
fn is_shell_c_flag(flag: &str) -> bool {
    let Some(rest) = flag.strip_prefix('-') else { return false };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphabetic()) && rest.ends_with('c')
}

/// The skeleton's words for one shell line (`sh -c …`). Each is a `&'static str` of the
/// vocabulary or of kit's command tree, and the signature lets no slice of `line` through: a
/// misread can at worst show a vocabulary word in the wrong place.
fn bones_shell(line: &str) -> Vec<&'static str> {
    let s = line.as_bytes();
    let mut bones = Bones {
        out: Vec::new(),
        stage: Stage::Lead { wrapped: false },
        target: false,
        until: None,
    };
    // The word being read: where it starts, and whether it is bare, with no quote, escape,
    // expansion or substitution, so it may be a vocabulary word.
    let mut word: Option<(usize, bool)> = None;
    let mut at = 0;
    while at < s.len() {
        let c = s[at];
        let opaque =
            move |word: &mut Option<(usize, bool)>| *word = Some((word.map_or(at, |w| w.0), false));
        match c {
            b' ' | b'\t' | b'\r' => {
                bones.end(line, word.take(), at);
                at += 1;
            }
            b'#' if word.is_none() => break,
            b'\'' => {
                opaque(&mut word);
                at = quote_end(s, at + 1);
            }
            b'"' | b'`' => {
                opaque(&mut word);
                at = skip(s, at + 1, c);
            }
            b'\\' => {
                opaque(&mut word);
                at += 2;
            }
            b'$' => {
                opaque(&mut word);
                at = match s.get(at + 1) {
                    Some(b'(') => skip(s, at + 2, b')'),
                    Some(b'{') => skip(s, at + 2, b'}'),
                    Some(b'"') => skip(s, at + 2, b'"'),
                    Some(b'\'') => ansi_end(s, at + 2),
                    _ => at + 1,
                };
            }
            // Inside a word, an extglob or an array's list; at a word's start, `((`.
            b'(' if word.is_some() || s.get(at + 1) == Some(&b'(') => {
                opaque(&mut word);
                at = skip(s, at + 1, b')');
            }
            b'<' | b'>' if s.get(at + 1) == Some(&b'(') => {
                opaque(&mut word);
                at = skip(s, at + 2, b')');
            }
            // A subshell or a group.
            b'(' | b')' => {
                bones.end(line, word.take(), at);
                bones.group();
                at += 1;
            }
            b'|' | b'&' | b';' | b'<' | b'>' => {
                // A descriptor's digits before a redirection belong to it.
                let fd = word.is_some_and(|(start, bare)| {
                    bare && matches!(c, b'<' | b'>') && s[start..at].iter().all(u8::is_ascii_digit)
                });
                if fd {
                    word = None;
                } else {
                    bones.end(line, word.take(), at);
                }
                let rest = &s[at..];
                let found =
                    SYNTAX.iter().find(|(written, ..)| rest.starts_with(written.as_bytes()));
                if let Some(&(_, shown, redirect)) = found {
                    bones.operator(shown, redirect);
                }
                at += found.map_or(1, |(written, ..)| written.len());
            }
            _ => {
                word.get_or_insert((at, true));
                at += 1;
            }
        }
    }
    bones.end(line, word, s.len());
    bones.out
}

/// The skeleton being built, and where the next word stands.
struct Bones {
    out: Vec<&'static str>,
    stage: Stage,
    /// Whether the next word is a redirection's target.
    target: bool,
    /// Inside `case … esac` or `[[ … ]]`, the word that ends it: until it, all is `…`.
    until: Option<&'static str>,
}

/// Where a word stands in a simple command.
enum Stage {
    /// Where a program may come, after keywords and assignments; `wrapped` after a program of
    /// `WRAPPERS`, whose options and values pass over until a known program appears.
    Lead { wrapped: bool },
    /// After a program of `SUBCOMMANDS`, its subcommands.
    Sub(&'static [&'static str]),
    /// After `kit` or one of its command groups, the commands under it.
    Kit(&'static clap::Command),
    /// Among the arguments, or after `for`.
    Args,
}

impl Bones {
    fn push(&mut self, word: &'static str) {
        if (word == GAP && self.out.last() == Some(&GAP))
            || (word == ";" && self.out.last() == Some(&";"))
        {
            return;
        }
        self.out.push(word);
    }

    /// An operator between commands, which starts the next one, or a redirection.
    fn operator(&mut self, shown: &'static str, redirect: bool) {
        if self.until.is_some() {
            return self.push(GAP);
        }
        self.push(shown);
        self.target = redirect;
        if !redirect {
            self.stage = Stage::Lead { wrapped: false };
        }
    }

    /// A parenthesis of a subshell: a command starts after it.
    fn group(&mut self) {
        if self.until.is_none() {
            self.stage = Stage::Lead { wrapped: false };
            self.target = false;
        }
    }

    /// Ends the word `word` of `line`, which runs to `end`.
    fn end(&mut self, line: &str, word: Option<(usize, bool)>, end: usize) {
        if let Some((start, bare)) = word {
            match line.get(start..end) {
                Some(text) => self.word(text, bare),
                None => self.word("", false),
            }
        }
    }

    /// The skeleton's word for the line's word `text`, `bare` when it may be a vocabulary word.
    fn word(&mut self, text: &str, bare: bool) {
        if std::mem::take(&mut self.target) {
            return self.push(GAP);
        }
        if let Some(until) = self.until {
            if bare && text == until {
                self.until = None;
                self.stage = Stage::Args;
            }
            return self.push(GAP);
        }
        match self.stage {
            Stage::Lead { wrapped } => self.lead(text, bare, wrapped),
            Stage::Sub(_) | Stage::Kit(_) if text.starts_with('-') => self.push(GAP),
            Stage::Sub(subs) => {
                self.stage = Stage::Args;
                let sub = subs.iter().find(|sub| bare && **sub == text);
                self.push(sub.copied().unwrap_or(GAP));
            }
            Stage::Kit(group) => {
                self.stage = Stage::Args;
                let mut subs = group.get_subcommands().filter(|sub| !sub.is_hide_set());
                match subs.find(|sub| bare && sub.get_name() == text) {
                    Some(sub) => {
                        if sub.has_subcommands() {
                            self.stage = Stage::Kit(sub);
                        }
                        self.push(sub.get_name());
                    }
                    None => self.push(GAP),
                }
            }
            Stage::Args => self.push(GAP),
        }
    }

    /// A word where a program may come.
    fn lead(&mut self, text: &str, bare: bool, wrapped: bool) {
        if bare {
            if let Some(&keyword) = KEYWORDS.iter().find(|keyword| **keyword == text) {
                if keyword == "for" {
                    self.stage = Stage::Args;
                }
                return self.push(keyword);
            }
            match text {
                "{" | "}" => return,
                "elif" => return self.push(GAP),
                "case" | "[[" => {
                    self.until = Some(if text == "case" { "esac" } else { "]]" });
                    return self.push(GAP);
                }
                _ => {}
            }
        }
        if assignment(text) {
            return self.push(GAP);
        }
        let base =
            if text.contains("://") { "" } else { text.rsplit('/').next().unwrap_or_default() };
        let Some(&program) = PROGRAMS.iter().find(|program| bare && **program == base) else {
            // After a wrapper (`sudo -u root git push`, `xargs -I {} cargo test`), keep looking
            // for the wrapped program while eliding the wrapper's options and values.
            if !wrapped {
                self.stage = Stage::Args;
            }
            return self.push(GAP);
        };
        self.stage = match SUBCOMMANDS.iter().find(|(name, _)| *name == program) {
            _ if WRAPPERS.contains(&program) => Stage::Lead { wrapped: true },
            _ if program == "kit" => Stage::Kit(&KIT),
            Some((_, subs)) => Stage::Sub(subs),
            None => Stage::Args,
        };
        self.push(program);
    }
}

/// Whether `word` is an assignment: `NAME=`, `NAME+=`, `NAME[…]=` or `NAME[…]+=` and a value.
fn assignment(word: &str) -> bool {
    let rest = word.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && (rest.starts_with('=')
            || rest.starts_with("+=")
            || rest.starts_with('[') && (rest.contains("]=") || rest.contains("]+=")))
}

/// The index past the `'` that closes a quoted string whose text starts at `at`.
fn quote_end(s: &[u8], at: usize) -> usize {
    let text = s.get(at..).unwrap_or_default();
    text.iter().position(|&c| c == b'\'').map_or(s.len(), |end| at + end + 1)
}

/// The index past the `'` that closes a `$'…'` string whose text starts at `at`; a backslash
/// escapes the next character.
fn ansi_end(s: &[u8], mut at: usize) -> usize {
    while let Some(&c) = s.get(at) {
        at += 1;
        match c {
            b'\\' => at += 1,
            b'\'' => return at,
            _ => {}
        }
    }
    s.len()
}

/// The index past the `close` that ends what an opener just before `at` began (`"`, a
/// backtick, the `)` of `$(` or `(`, the `}` of `${`), past the quotes and substitutions
/// nested in it; the line's end when it stays open. A stack, not recursion, so no nesting
/// overflows it.
fn skip(s: &[u8], mut at: usize, close: u8) -> usize {
    let mut open = vec![close];
    while let Some(&inner) = open.last() {
        let Some(&c) = s.get(at) else { return s.len() };
        at += 1;
        let quoted = inner == b'"' || inner == b'`';
        match c {
            b'\\' => at += 1,
            _ if c == inner => {
                open.pop();
            }
            b'$' if s.get(at) == Some(&b'(') => {
                at += 1;
                open.push(b')');
            }
            b'$' if s.get(at) == Some(&b'{') => {
                at += 1;
                open.push(b'}');
            }
            b'`' => open.push(b'`'),
            _ if quoted => {}
            b'"' => open.push(b'"'),
            b'\'' => at = quote_end(s, at),
            b'$' if s.get(at) == Some(&b'\'') => at = ansi_end(s, at + 1),
            b'(' if inner == b')' => open.push(b')'),
            b'{' if inner == b'}' => open.push(b'}'),
            _ => {}
        }
    }
    at.min(s.len())
}

/// The text up to the first line break, and the number of lines after it.
fn first_line(text: &str) -> (&str, usize) {
    let Some(end) = text.find(['\n', '\r']) else { return (text, 0) };
    let rest = &text[end..];
    let rest = rest.strip_prefix("\r\n").unwrap_or(&rest[1..]);
    (&text[..end], rest.lines().count())
}

/// `secs` since the epoch as local `YYYY-MM-DD HH:MM:SS +HHMM`.
pub fn local_time(secs: u64) -> String {
    let time = secs as libc::time_t;
    // SAFETY: tm is plain data, so all zeros is a valid value, and localtime_r writes only into
    // the tm it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    };
    let offset = tm.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {sign}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        offset.abs() / 60,
        offset.abs() % 60
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn kit_subcommands(cmd: &'static clap::Command, out: &mut BTreeSet<&'static str>) {
        for sub in cmd.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            out.insert(sub.get_name());
            kit_subcommands(sub, out);
        }
    }

    fn command_vocab() -> BTreeSet<&'static str> {
        let mut vocab = BTreeSet::new();
        vocab.insert(GAP);
        for &(_, shown, _) in &SYNTAX {
            vocab.insert(shown);
        }
        vocab.extend(KEYWORDS);
        vocab.extend(PROGRAMS.iter().copied());
        for &(_, subs) in SUBCOMMANDS {
            vocab.extend(subs.iter().copied());
        }
        kit_subcommands(&KIT, &mut vocab);
        vocab
    }

    fn stderr_vocab() -> BTreeSet<&'static str> {
        let mut vocab = BTreeSet::new();
        vocab.insert(GAP);
        vocab.extend(STDERR_WORDS.iter().copied());
        vocab.extend(PROGRAMS.iter().copied());
        vocab
    }

    /// Strips the trailing ` (…)` count/length suffix from a skeleton and returns its words.
    fn skeleton_words(skeleton: &str) -> Vec<&str> {
        let head = skeleton.rsplit_once(" (").map_or(skeleton, |(head, _)| head);
        head.split_whitespace().collect()
    }

    #[test]
    fn kit_own_argv_redacts_headers_urls_and_unknown_flags_without_pattern_masking() {
        let (args, foreign) = sanitize_args(vec_s(&[
            "site",
            "status",
            "--header",
            "Authorization: Bearer s3cret",
            "--header=X-Key: top\nsecret",
            "--header",
            "not-a-header-s3cret",
            "https://deploy:s/3?c#t@h.example/x?a=1&X-Amz-Signature=deadbeef#access_token=tok",
            "https://h.example/docs#usage",
        ]));
        assert_eq!(foreign, None);
        assert_eq!(
            args,
            vec_s(&[
                "site",
                "status",
                "--header",
                "Authorization: ***",
                "--header=X-Key: ***",
                "--header",
                "***",
                "https://***@h.example/x?a=***&X-Amz-Signature=***#access_token=***",
                "https://h.example/docs#usage",
            ])
        );

        // Kit's own non-secret flags (`--auth FILE`, `--http-auth FILE`, `--title`, etc.) stay
        // intact, while accidental inline `user:pass` on `--http-auth` is redacted.
        let (args, foreign) = sanitize_args(vec_s(&[
            "shot",
            "--auth",
            "runtime/auth.json",
            "--http-auth",
            "runtime/http-auth.txt",
            "--width",
            "1440",
            "http://localhost:4321/?scenario=main",
        ]));
        assert_eq!(foreign, None);
        assert_eq!(
            args,
            vec_s(&[
                "shot",
                "--auth",
                "runtime/auth.json",
                "--http-auth",
                "runtime/http-auth.txt",
                "--width",
                "1440",
                "http://localhost:4321/?scenario=***",
            ])
        );
        let (args, foreign) = sanitize_args(vec_s(&[
            "shot",
            "--http-auth",
            "alice:s3cr3t/with/slash",
            "--http-auth=bob:hunter2:more",
            "https://acme.example/",
        ]));
        assert_eq!(foreign, None);
        assert_eq!(
            args,
            vec_s(&["shot", "--http-auth", "***", "--http-auth=***", "https://acme.example/",])
        );

        // Unknown/guessed flags redact values (including multi-line and short-attached values).
        let (args, foreign) = sanitize_args(vec_s(&[
            "shot",
            "--no-such-flag",
            "--token",
            "s3cret",
            "--secret=line1\nline2",
            "-pHunter2",
            "https://u:pw@h.example/",
        ]));
        assert_eq!(foreign, None);
        assert_eq!(
            args,
            vec_s(&[
                "shot",
                "--no-such-flag",
                "--token",
                "***",
                "--secret=***",
                "-p***",
                "https://***@h.example/",
            ])
        );

        // Boolean flags passed with `=VALUE` must NOT store VALUE verbatim.
        let (args, foreign) =
            sanitize_args(vec_s(&["wait", "--until=curl -u admin:hunter2 https://h.example/"]));
        assert_eq!(foreign, None);
        assert_eq!(args, vec_s(&["wait", "--until=***"]));

        let (args, foreign) = sanitize_args(vec_s(&["--json=hunter2", "slots"]));
        assert_eq!(foreign, None);
        assert_eq!(args, vec_s(&["--json=***", "slots"]));

        let (args, foreign) =
            sanitize_args(vec_s(&["ssh", "run", "--sudo=hunter2", "web", "a.sh"]));
        assert_eq!(foreign, None);
        assert_eq!(args, vec_s(&["ssh", "run", "--sudo=***", "web", "a.sh"]));

        let (args, foreign) = sanitize_args(vec_s(&["ssh", "run", "web", "--sudo=hunter2"]));
        assert_eq!(args, vec_s(&["ssh", "run", "web"]));
        assert!(foreign.as_deref().is_some_and(|s| !s.contains("hunter2")));

        // Optional-value boolean flags (`--full=false`, `--reduced-motion=true`) still match.
        let (args, foreign) = sanitize_args(vec_s(&[
            "shot",
            "--full=false",
            "--reduced-motion=true",
            "https://h.example/",
        ]));
        assert_eq!(foreign, None);
        assert_eq!(
            args,
            vec_s(&["shot", "--full=false", "--reduced-motion=true", "https://h.example/"])
        );

        // Unrecognized subcommand with whitespace or `=` outside a URL is skeletonized.
        let (args, foreign) = sanitize_args(vec_s(&["SSHPASS=hunter2 curl https://h.example/"]));
        assert!(args.is_empty());
        assert!(foreign.as_deref().is_some_and(|s| !s.contains("hunter2") && s.contains("curl")));

        let (args, foreign) = sanitize_args(vec_s(&["SSHPASS=hunter2"]));
        assert!(args.is_empty());
        assert!(foreign.as_deref().is_some_and(|s| !s.contains("hunter2")));
    }

    #[test]
    fn kit_own_error_messages_stay_verbatim_while_foreign_stderr_is_skeletonized() {
        // Kit's own messages (including `--auth FILE: cause` and `reading the tea token: ...`)
        // stay verbatim; only URL userinfo/query values are redacted.
        assert_eq!(
            sanitize_stderr_line("kit: --auth runtime/auth.json: No such file or directory"),
            "kit: --auth runtime/auth.json: No such file or directory"
        );
        assert_eq!(
            sanitize_stderr_line("kit: reading the tea token: No such file"),
            "kit: reading the tea token: No such file"
        );
        assert_eq!(
            sanitize_stderr_line(
                "kit: GET http://u:p@h.example:80/x?X-Amz-Signature=deadbeef failed"
            ),
            "kit: GET http://***@h.example:80/x?X-Amz-Signature=*** failed"
        );

        // Foreign tool stderr tails after `kit: <tool> ...: ` become closed-vocab skeletons.
        let git_err = sanitize_stderr_line(
            "kit: git fetch origin: fatal: could not read Username for 'https://u:pw@gitea.example.com': terminal prompts disabled",
        );
        assert!(git_err.starts_with("kit: git fetch origin: fatal "), "{git_err}");
        assert!(!git_err.contains("pw@") && !git_err.contains("gitea.example.com"), "{git_err}");

        let tea_err = sanitize_stderr_line(
            "kit: tea api GET repos/owner/toolkit: exit status 1: unauthorized: invalid token eyJsecret",
        );
        assert!(tea_err.starts_with("kit: tea api GET repos/owner/toolkit: exit status 1: "));
        assert!(!tea_err.contains("eyJsecret"), "{tea_err}");
        assert!(tea_err.contains("unauthorized"), "{tea_err}");

        // Kit's own missing-tool message stays verbatim (no `: ` tail).
        assert_eq!(sanitize_stderr_line("kit: git is not on PATH"), "kit: git is not on PATH");

        // `git ...: no answer in Ns (<stderr>), stopped` keeps kit's timeout wording and
        // skeletonizes git's parenthesized stderr.
        let git_timeout = sanitize_stderr_line(
            "kit: git fetch origin: no answer in 30s (fatal: connect to secret.example failed), stopped",
        );
        assert!(git_timeout.starts_with("kit: git fetch origin: no answer in 30s (fatal "));
        assert!(git_timeout.ends_with("), stopped"), "{git_timeout}");
        assert!(!git_timeout.contains("secret.example"), "{git_timeout}");

        // IPv6 host literal with `@` in path is not misread as userinfo.
        assert_eq!(
            redact_urls("http://[::1]:8080/users/alice@example.com?sig=secret"),
            "http://[::1]:8080/users/alice@example.com?sig=***"
        );
        assert_eq!(redact_urls("http://u:pw@[::1]:8080/path"), "http://***@[::1]:8080/path");

        // Multi-line foreign tool stderr and deploy/checks prefixes reduce all lines at once.
        let multi_git = sanitize_error_cause(
            "git fetch origin: fatal: authentication failed\nTOKEN=hunter2 on line 2",
        );
        assert!(multi_git.starts_with("git fetch origin: fatal "), "{multi_git}");
        assert!(!multi_git.contains("hunter2") && !multi_git.contains("line 2"), "{multi_git}");
        assert!(multi_git.contains("+1 line"), "{multi_git}");

        let checks_git = sanitize_error_cause(
            "git write-tree: exit status 128: fatal: bad index for secretpath\nSECRET=s3cret",
        );
        assert!(checks_git.starts_with("git write-tree: exit status 128: fatal "), "{checks_git}");
        assert!(!checks_git.contains("secretpath") && !checks_git.contains("s3cret"));

        let deploy_git = sanitize_error_cause(
            "kit.toml: [deploy] paths: git archive refuses them: fatal: pathspec 'secret' did not match",
        );
        assert!(
            deploy_git.starts_with("kit.toml: [deploy] paths: git archive refuses them: fatal "),
            "{deploy_git}"
        );
        assert!(!deploy_git.contains("secret"), "{deploy_git}");
    }

    #[test]
    fn clap_error_sanitization_redacts_opaque_subcommands_and_unexpected_args() {
        use clap::Parser;

        let check = |argv: &[&str]| {
            let err = crate::Cli::try_parse_from(argv).err().expect("clap refuses");
            let rendered = err.render().to_string();
            redact_urls(&sanitize_clap_error(&err, &rendered))
        };

        let pasted = check(&["kit", "SSHPASS=hunter2 curl https://h.example/"]);
        assert!(!pasted.contains("hunter2") && !pasted.contains("SSHPASS"), "{pasted}");
        assert!(pasted.contains("unrecognized subcommand '"), "{pasted}");

        let assign_sub = check(&["kit", "SSHPASS=hunter2"]);
        assert!(!assign_sub.contains("hunter2") && !assign_sub.contains("SSHPASS"), "{assign_sub}");

        let url_sub = check(&["kit", "https://u:pw@h.example/?sig=deadbeef"]);
        assert!(url_sub.contains("unrecognized subcommand 'https://***@h.example/?sig=***'"));

        let plain_sub = check(&["kit", "nosuchcommand"]);
        assert!(plain_sub.contains("unrecognized subcommand 'nosuchcommand'"), "{plain_sub}");

        let extra_pos = check(&["kit", "probe", "https://h.example/", "DB_PASSWORD=hunter2"]);
        assert!(
            !extra_pos.contains("hunter2") && !extra_pos.contains("DB_PASSWORD"),
            "{extra_pos}"
        );

        let bare_secret_pos = check(&["kit", "probe", "https://h.example/", "hunter2"]);
        assert!(!bare_secret_pos.contains("hunter2"), "{bare_secret_pos}");

        let known_flag_guess = check(&["kit", "shot", "--no-such-flag"]);
        assert!(known_flag_guess.contains("unexpected argument '--no-such-flag'"));

        assert_eq!(sanitize_clap_invalid_arg("--pw=hunter2"), "--pw=***");
        assert_eq!(sanitize_clap_invalid_arg("-pHunter2"), "-p***");
        assert_eq!(sanitize_clap_invalid_arg("-p"), "-p");
        assert_eq!(sanitize_clap_invalid_arg("--no-such-flag"), "--no-such-flag");
    }

    #[test]
    fn foreign_commands_are_reduced_to_closed_vocab_skeleton_and_lengths() {
        // After `--` on `kit ssh run`: positional setters, secrets, signed URLs, multi-line args.
        let (args, foreign) = sanitize_args(vec_s(&[
            "ssh",
            "run",
            "web",
            "--dir",
            "/srv/app",
            "--sudo",
            "--",
            "git",
            "config",
            "user.password",
            "hunter2",
        ]));
        assert_eq!(args, vec_s(&["ssh", "run", "web", "--dir", "/srv/app", "--sudo", "--"]));
        let foreign = foreign.unwrap();
        assert_eq!(foreign, "git config … (4 args, 29 chars)");
        assert!(!foreign.contains("hunter2") && !foreign.contains("user.password"));

        // `kit run` WITHOUT `--`: foreign command still reduced to skeleton.
        let (args, foreign) = sanitize_args(vec_s(&[
            "run",
            "--timeout",
            "60",
            "curl",
            "-H",
            "Authorization: Bearer s3cret",
            "https://cdn.example.com/file?X-Amz-Signature=deadbeef",
        ]));
        assert_eq!(args, vec_s(&["run", "--timeout", "60"]));
        let foreign = foreign.unwrap();
        assert!(foreign.starts_with("curl … (4 args, "), "{foreign}");
        assert!(!foreign.contains("s3cret") && !foreign.contains("deadbeef"));

        // Multi-line secret argument after `--`.
        let (args, foreign) =
            sanitize_args(vec_s(&["run", "--", "python3", "-c", "SECRET='line1\nline2\nline3'"]));
        assert_eq!(args, vec_s(&["run", "--"]));
        let foreign = foreign.unwrap();
        assert_eq!(foreign, "python3 … (3 args, 35 chars, +2 lines)");
        assert!(!foreign.contains("SECRET") && !foreign.contains("line1"));

        // `sh -c` shell pipeline with env secret and positional setter.
        let (_, foreign) = sanitize_args(vec_s(&[
            "run",
            "--",
            "sh",
            "-c",
            "SSHPASS=hunter2 sshpass -e ssh host && git config user.password s3cret",
        ]));
        let foreign = foreign.unwrap();
        assert!(!foreign.contains("hunter2") && !foreign.contains("s3cret"));
        assert!(foreign.contains("git config"), "{foreign}");

        // `kit ssh run` without `--` (quoted command or forgotten `--`).
        let (args, foreign) = sanitize_args(vec_s(&[
            "ssh",
            "run",
            "web",
            "curl -u admin:hunter2 https://h.example/",
        ]));
        assert_eq!(args, vec_s(&["ssh", "run", "web"]));
        let foreign = foreign.unwrap();
        assert!(foreign.starts_with("curl … (1 arg, "), "{foreign}");
        assert!(!foreign.contains("hunter2") && !foreign.contains("h.example"));

        // `kit ssh run` with a normal script file path keeps the script path intact.
        let (args, foreign) =
            sanitize_args(vec_s(&["ssh", "run", "web", "check-nginx.sh", "--sudo"]));
        assert_eq!(args, vec_s(&["ssh", "run", "web", "check-nginx.sh", "--sudo"]));
        assert_eq!(foreign, None);

        // `kit wait --until` without `--` still skeletonizes foreign args.
        let (args, foreign) = sanitize_args(vec_s(&[
            "wait",
            "--until",
            "curl",
            "-u",
            "admin:hunter2",
            "https://h.example/health",
        ]));
        assert_eq!(args, vec_s(&["wait", "--until"]));
        let foreign = foreign.unwrap();
        assert!(foreign.starts_with("curl … (4 args, "), "{foreign}");
        assert!(!foreign.contains("hunter2"));

        // Wrappers (`sudo -u root git push`, `env FOO=secret cargo test`) preserve wrapped tools.
        assert_eq!(
            skeleton_command(&vec_s(&["sudo", "-u", "root", "git", "push", "origin", "main"])),
            "sudo … git push … (7 args, 27 chars)"
        );
        assert_eq!(
            skeleton_command(&vec_s(&["env", "API_KEY=s3cret", "cargo", "test"])),
            "env … cargo test (4 args, 26 chars)"
        );
        // Remote `kit` invocation after `--` preserves kit subcommands only.
        assert_eq!(
            skeleton_command(&vec_s(&[
                "kit",
                "issue",
                "file",
                "--repo",
                "owner/toolkit",
                "--last",
                "1a2b3c4d"
            ])),
            "kit issue file … (7 args, 45 chars)"
        );
    }

    #[test]
    fn skeletons_are_strictly_closed_over_compiled_vocabulary() {
        let cmd_vocab = command_vocab();
        let err_vocab = stderr_vocab();
        let secrets = [
            "hunter2",
            "s3cret",
            "deadbeef",
            "eyJhbGciOiJIUzI1NiJ9",
            "SSHPASS",
            "PRIVATE_KEY",
            "sa.json",
            "aws_secret_access_key",
            "user%pass",
            "gitea.example.com",
            "my-private-tool",
        ];
        let adversarial_commands: Vec<Vec<String>> = vec![
            vec_s(&["aws", "configure", "set", "aws_secret_access_key", "s3cret"]),
            vec_s(&["git", "config", "user.password", "hunter2"]),
            vec_s(&["ldapsearch", "-w", "hunter2", "-D", "cn=admin"]),
            vec_s(&["sqlcmd", "-P", "hunter2", "-S", "gitea.example.com"]),
            vec_s(&["zip", "-P", "hunter2", "archive.zip", "sa.json"]),
            vec_s(&["smbclient", "-U", "user%pass", "//gitea.example.com/share"]),
            vec_s(&["./my-private-tool", "--secret=line1\ns3cret\nline3"]),
            vec_s(&[
                "sh",
                "-c",
                "SSHPASS=hunter2 curl https://gitea.example.com/t/eyJhbGciOiJIUzI1NiJ9?sig=deadbeef",
            ]),
            vec_s(&["bash", "-lc", "{ echo hunter2; } && git push; # comment s3cret"]),
            vec_s(&["https://u:hunter2@gitea.example.com/git", "push"]),
        ];
        for argv in &adversarial_commands {
            let skel = skeleton_command(argv);
            for secret in secrets {
                assert!(!skel.contains(secret), "leaked {secret:?} in {skel:?} for {argv:?}");
            }
            for word in skeleton_words(&skel) {
                assert!(cmd_vocab.contains(word), "word {word:?} outside vocab in {skel:?}");
            }
        }

        let adversarial_stderr = [
            "fatal: could not read Username for 'https://u:hunter2@gitea.example.com': terminal prompts disabled",
            "DB_PASSWORD=hunter2 Connection refused",
            "{\"error\":\"invalid_client\",\"client_secret\":\"s3cret\"}",
            "-----BEGIN PRIVATE KEY-----\neyJhbGciOiJIUzI1NiJ9\n-----END PRIVATE KEY-----",
            "Permission denied (publickey).",
            "Error opening sa.json: No such file or directory",
            "SSHPASS=hunter2 aws_secret_access_key=s3cret",
        ];
        for text in adversarial_stderr {
            let skel = skeleton_stderr(text);
            for secret in secrets {
                assert!(!skel.contains(secret), "leaked {secret:?} in {skel:?} for {text:?}");
            }
            for word in skeleton_words(&skel) {
                assert!(err_vocab.contains(word), "word {word:?} outside vocab in {skel:?}");
            }
        }
    }

    #[test]
    fn redacted_is_idempotent_for_v2_and_migrates_legacy_entries() {
        let legacy = Entry {
            time: 1_700_000_000,
            args: vec_s(&["ssh", "run", "web", "--", "git", "config", "user.password", "hunter2"]),
            foreign: None,
            cut: false,
            more: 0,
            exit: 1,
            project: None,
            stderr: vec_s(&[
                "kit: --auth runtime/auth.json: No such file",
                "  FATAL: password auth failed for secretuser",
            ]),
            version: 0,
        };
        let once = legacy.redacted();
        assert_eq!(once.version, VERSION);
        assert_eq!(once.args, vec_s(&["ssh", "run", "web", "--"]));
        assert_eq!(once.foreign.as_deref(), Some("git config … (4 args, 29 chars)"));
        assert!(once.cut);
        assert_eq!(once.stderr[0], "kit: --auth runtime/auth.json: No such file");
        assert!(!once.stderr[1].contains("secretuser"), "{:?}", once.stderr);
        assert!(once.stderr[1].contains("fatal") && once.stderr[1].contains("failed"));

        let twice = once.redacted();
        assert_eq!(twice.args, vec_s(&["ssh", "run", "web", "--"]));
        assert_eq!(twice.foreign.as_deref(), Some("git config … (4 args, 29 chars)"));
        assert_eq!(twice.stderr[0], "kit: --auth runtime/auth.json: No such file");
    }
}
