//! The journal of kit's failed calls, for `kit issue file --last`: each one's command line, exit
//! code, time, project and last lines of its stderr, in `<state>/journal.jsonl`.
//!
//! kit's `eprintln!` (main.rs) keeps the last lines kit itself wrote to stderr; programs kit
//! runs write to their own stderr, which kit never redirects, so no process kit leaves behind
//! holds a pipe of kit's. Writing the journal never changes kit's output or exit code: a
//! failure leaves the entry out. A call that exits 0 writes nothing and reads nothing.

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::project::{Project, state_dir};
use crate::slot;

mod vocabulary;
use vocabulary::{GAP, KEYWORDS, PROGRAMS, SUBCOMMANDS, SYNTAX, WRAPPERS};

/// The stderr lines an entry keeps, and the characters it keeps of each.
const LINES: usize = 20;
const LINE_CHARS: usize = 400;
/// The characters an entry keeps of each argument, so a long `--body` or `--sql` stays small,
/// and the arguments it keeps, so a call over many paths stays small too.
const ARG_CHARS: usize = 300;
const ARGS: usize = 100;
/// A file of entries, the newest entries it keeps within this many bytes, and how long a write
/// waits for the journal's lock.
struct Log {
    name: &'static str,
    entries: usize,
    bytes: usize,
    wait: Duration,
}

/// kit's failed calls.
const CALLS: Log =
    Log { name: "journal.jsonl", entries: 100, bytes: 256 * 1024, wait: Duration::from_secs(2) };
/// `kit hook`'s events, in a file of their own so they never push failed calls out. The hook
/// runs before every Bash call, so it waits for the lock only briefly.
const HOOK: Log = Log {
    name: "hook-journal.jsonl",
    entries: 50,
    bytes: 64 * 1024,
    wait: Duration::from_millis(200),
};
/// The characters a hook event keeps of the command line's skeleton.
const SKELETON_CHARS: usize = 300;

/// The last lines kit wrote to stderr.
static TAIL: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
/// The call being journaled, from `start` until `finish` writes it.
static CALL: Mutex<Option<Entry>> = Mutex::new(None);

/// One call of kit.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    /// Seconds since the epoch when the call ended.
    pub time: u64,
    /// The arguments after the program's name, secrets masked, each cut to `ARG_CHARS`.
    pub args: Vec<String>,
    /// Whether an argument was cut, or arguments were left out.
    #[serde(default)]
    pub cut: bool,
    /// The arguments left out past the first `ARGS`.
    #[serde(default)]
    pub more: usize,
    pub exit: i32,
    pub project: Option<Place>,
    pub stderr: Vec<String>,
    /// What `kit hook` saw, for an entry of the hook's file; its `args` stay empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<Hook>,
}

/// An event of `kit hook`: its kit form was not used, or the hook failed. It holds no text of
/// the command: its skeleton is made of a closed vocabulary's words. Nor does it hold the kit
/// form: the class ids stand for it.
#[derive(Serialize, Deserialize)]
pub struct Hook {
    /// `ran` (a command of a denied class ran), `again` (a hinted class came again) or `error`.
    pub event: String,
    pub classes: Vec<String>,
    /// The command line's `skeleton`. An entry of an older format, which has none, does not
    /// parse and is never read.
    pub skeleton: String,
    /// The kind of the hook's own failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Failure>,
    /// For a panic, where in kit's source it happened, `src/hook.rs:120`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// The kinds of `kit hook`'s own failure, a closed set: an entry with another fails to parse.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Failure {
    #[serde(rename = "panic")]
    Panic,
    #[serde(rename = "state cannot be opened")]
    StateOpen,
    #[serde(rename = "state cannot be written")]
    StateWrite,
}

impl Failure {
    /// The kind, and after a panic's its place: `panic at src/hook.rs:120`.
    pub fn described(self, at: Option<&str>) -> String {
        let kind = match self {
            Failure::Panic => "panic",
            Failure::StateOpen => "state cannot be opened",
            Failure::StateWrite => "state cannot be written",
        };
        match at {
            Some(at) => format!("{kind} at {at}"),
            None => kind.to_owned(),
        }
    }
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
/// gone, and keeps it for the journal with its secrets masked.
pub fn eprint(args: fmt::Arguments) {
    let text = args.to_string();
    let _ = writeln!(io::stderr().lock(), "{text}");
    keep(&text);
}

/// Keeps text that went to stderr another way, such as a panic's message, for the journal.
pub fn keep(text: &str) {
    let Ok(mut tail) = TAIL.lock() else { return };
    for line in text.lines() {
        if tail.len() == LINES {
            tail.pop_front();
        }
        tail.push_back(cut(&mask(line), LINE_CHARS));
    }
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
        cut: false,
        more: 0,
        exit: 0,
        project: Some(Place {
            name: project.name.clone(),
            root: project.root.clone(),
            slug: project.slug.clone(),
        }),
        stderr: Vec::new(),
        hook: None,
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
    // Masked before the cut, which could otherwise split a secret from what marks it.
    let args = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned());
    let mut args = mask_args(args.collect());
    entry.more = args.len().saturating_sub(ARGS);
    args.truncate(ARGS);
    entry.cut = entry.more > 0 || args.iter().any(|arg| arg.chars().count() > ARG_CHARS);
    entry.args = args.iter().map(|arg| cut(arg, ARG_CHARS)).collect();
    entry.stderr = TAIL.lock().map(|tail| tail.iter().cloned().collect()).unwrap_or_default();
    write(&entry, &CALLS).ok()?;
    let place = entry.project.take()?;
    Some(Written { id: crate::issue::last_id(&place.name, entry), place })
}

/// Writes a `kit hook` event in `project` to the hook's file, `hook.skeleton` set to the
/// skeleton of the command `line`. An `error` event the newest entry already holds for the
/// project is not written again. Returns the entry when it wrote or found one.
pub fn hook_event(project: &Project, mut hook: Hook, line: &str) -> Option<Written> {
    let cut_off;
    (hook.skeleton, cut_off) = skeleton(line);
    let place = Place {
        name: project.name.clone(),
        root: project.root.clone(),
        slug: project.slug.clone(),
    };
    // A failure that repeats, such as state that can never be written, adds no entry.
    if hook.event == "error"
        && let Some(newest) = newest_hook()
        && newest.project.as_ref().is_some_and(|place| place.is(project))
        && newest.hook.as_ref().is_some_and(|old| {
            (&old.event, old.error, &old.at) == (&hook.event, hook.error, &hook.at)
        })
    {
        return Some(Written { id: crate::issue::last_id(&place.name, newest), place });
    }
    let mut entry = Entry {
        time: slot::now(),
        args: Vec::new(),
        cut: cut_off,
        more: 0,
        exit: 0,
        project: Some(place),
        stderr: Vec::new(),
        hook: Some(hook),
    };
    write(&entry, &HOOK).ok()?;
    let place = entry.project.take()?;
    Some(Written { id: crate::issue::last_id(&place.name, entry), place })
}

/// The hook's newest entry, read without the lock.
fn newest_hook() -> Option<Entry> {
    let text = read(&HOOK).ok()?;
    let line = text.lines().rev().find(|line| !line.trim().is_empty())?;
    serde_json::from_str(line).ok()
}

/// A call `finish` or an event `hook_event` wrote.
pub struct Written {
    /// The ID `kit issue file --last ID` takes.
    pub id: String,
    place: Place,
}

impl Written {
    /// The entry's project root when `kit issue file` run from `cwd`, the current directory
    /// without one, would not find the entry: the directory is in another project, or in none
    /// kit can read.
    pub fn elsewhere(&self, cwd: Option<&Path>) -> Option<&Path> {
        let cwd = cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok());
        let here = cwd.and_then(|cwd| Project::find(&cwd));
        let found = here.is_some_and(|here| here.config_error.is_none() && self.place.is(&here));
        (!found).then_some(self.place.root.as_path())
    }
}

fn path(name: &str) -> io::Result<PathBuf> {
    Ok(state_dir().map_err(io::Error::other)?.join(name))
}

/// The journal's text, empty when there is none. Bytes that are not UTF-8, such as a write a
/// killed kit cut inside a character, read as U+FFFD, so such a journal stays readable and
/// bounded.
fn read(log: &Log) -> io::Result<String> {
    match fs::read(path(log.name)?) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// Appends `entry` under the journal's lock, and drops the oldest entries past the bounds.
fn write(entry: &Entry, log: &Log) -> io::Result<()> {
    let path = path(log.name)?;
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
    let deadline = Instant::now() + log.wait;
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
    let old = read(log)?;
    let mut lines: VecDeque<&str> = old.lines().collect();
    let mut bytes = old.len() + line.len();
    if lines.len() < log.entries && bytes <= log.bytes {
        // The end of a write a killed kit cut short stays a line of its own.
        if !old.is_empty() && !old.ends_with('\n') {
            line.insert(0, '\n');
        }
        return private().create(true).append(true).open(&path)?.write_all(line.as_bytes());
    }
    // Past a bound the journal shrinks to three quarters of it, so it is rewritten once in many
    // calls.
    while !lines.is_empty() && (lines.len() >= log.entries * 3 / 4 || bytes > log.bytes * 3 / 4) {
        bytes -= lines.pop_front().map_or(0, |dropped| dropped.len() + 1);
    }
    let temp = dir.join(format!("{}.tmp", log.name));
    let mut file = private().create(true).write(true).truncate(true).open(&temp)?;
    for kept in lines {
        file.write_all(kept.as_bytes())?;
        file.write_all(b"\n")?;
    }
    file.write_all(line.as_bytes())?;
    fs::rename(&temp, &path)
}

/// The calls in `project` that exited with a code other than 0 and the hook's events there,
/// newest first. A hook journal that cannot be read leaves only the calls.
pub fn failures(project: &Project) -> io::Result<Vec<Entry>> {
    let (calls, hook) = (read(&CALLS)?, read(&HOOK).unwrap_or_default());
    // A line cut short by a write in progress fails to parse and is skipped.
    let mut entries: Vec<Entry> = calls
        .lines()
        .chain(hook.lines())
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|entry| {
            (entry.exit != 0 || entry.hook.is_some())
                && entry.project.as_ref().is_some_and(|place| place.is(project))
        })
        .collect();
    // Reversed, then sorted stably by time, so of two entries of one second the hook's event
    // comes before the failed call, and of two in one file the one written later comes first.
    entries.reverse();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
    Ok(entries)
}

impl Entry {
    /// The entry with its secrets masked again, for one an older kit recorded unmasked.
    pub fn redacted(mut self) -> Entry {
        self.args = mask_args(self.args);
        for line in &mut self.stderr {
            *line = mask(line);
        }
        self
    }
}

/// The words in a name that make its value a secret.
const SECRET: &str = r"(?:token|secret|passw(?:or)?d|pwd|api[_-]?key|access[_-]?key|auth)";

/// A URL's user info: from `scheme://` to the last `@` before white space or a quote, so a
/// password with `/`, `?` or `#` is masked whole, at the cost of a path's `@` now and then.
static URL_USER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z][A-Za-z0-9+.-]*://)[^\s"'`]*@"#).expect("the pattern compiles")
});
/// A header that carries a credential, and its value to the end of the line or a quote. `token`
/// and `auth` count only joined to another word by `-` or `_`, so a message such as `reading
/// the tea token: …` or `authentication: …` keeps its cause.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    let strong = r"(?:secret|passw(?:or)?d|pwd|api[_-]?key|access[_-]?key)";
    let weak = r"(?:token|auth)";
    let name = format!(
        r"(?:proxy-)?authorization|(?:set-)?cookie|[a-z0-9_-]*{strong}[a-z0-9_-]*|[a-z0-9]*[_-][a-z0-9_-]*{weak}[a-z0-9_-]*|[a-z0-9_-]*{weak}[a-z0-9]*[_-][a-z0-9_-]*"
    );
    Regex::new(&format!(r#"(?i)\b({name})([ \t]*:[ \t]*)[^\s"'][^\r\n"']*"#))
        .expect("the pattern compiles")
});
/// `NAME=value` with a secret's name: an option, an environment word or a URL's query. The value
/// runs to white space or a quote, so a URL's later query parameters are masked with it.
static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
    let name = format!(r"[A-Za-z0-9_.-]*{SECRET}[A-Za-z0-9_.-]*");
    Regex::new(&format!(r#"(?i)({name}=)[^\s"']+"#)).expect("the pattern compiles")
});
/// An option whose value is a secret, given as the next argument.
static SECRET_FLAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)^--?[a-z0-9_-]*{SECRET}[a-z0-9_-]*$")).expect("the pattern compiles")
});

/// `text` with URL user info, credential headers and secret `NAME=value` pairs masked.
pub fn mask(text: &str) -> String {
    let text = URL_USER.replace_all(text, "${1}***@");
    let text = HEADER.replace_all(&text, "${1}${2}***");
    ASSIGN.replace_all(&text, "${1}***").into_owned()
}

/// `args` with their secrets masked: what `mask` finds, the value of each `-H` or `--header`
/// (its name kept) and the argument after an option named as a secret (`--password X`).
fn mask_args(mut args: Vec<String>) -> Vec<String> {
    let mut previous = String::new();
    for arg in &mut args {
        let masked = if previous == "-H" || previous == "--header" {
            mask_header(arg)
        } else if SECRET_FLAG.is_match(&previous) {
            "***".into()
        } else if let Some(value) = arg.strip_prefix("--header=") {
            format!("--header={}", mask_header(value))
        } else {
            mask(arg)
        };
        previous = std::mem::replace(arg, masked);
    }
    args
}

/// kit's command tree, whose command names a skeleton shows after `kit`.
static KIT: LazyLock<clap::Command> = LazyLock::new(|| {
    use clap::CommandFactory;
    crate::Cli::command()
});

/// What a hook event keeps of a command line: of its first line, the words of the closed
/// vocabulary (`vocabulary.rs`: operators, redirections without descriptor or target, keywords,
/// programs, their subcommands) and kit's command names, with `…` for every run of anything
/// else. More lines add ` … (+N lines)`. The text stays within `SKELETON_CHARS`, cut between
/// words; the flag says whether it was cut.
pub fn skeleton(line: &str) -> (String, bool) {
    let (first, more) = first_line(line);
    let mut words = bones(first);
    let suffix = if more > 0 { format!(" {GAP} (+{more} lines)") } else { String::new() };
    let room = SKELETON_CHARS - suffix.chars().count();
    // Each word's end in the joined text.
    let ends: Vec<usize> = words
        .iter()
        .scan(0, |end, word| {
            *end += usize::from(*end > 0) + word.chars().count();
            Some(*end)
        })
        .collect();
    let cut = ends.last().is_some_and(|&end| end > room);
    if cut {
        // The words that leave room for ` …`.
        words.truncate(ends.iter().take_while(|&&end| end + 2 <= room).count());
        if words.last() != Some(&GAP) {
            words.push(GAP);
        }
    }
    ((words.join(" ") + &suffix).trim_start().to_owned(), cut)
}

/// The skeleton's words for `line`. Each is a `&'static str` of the vocabulary or of kit's
/// command tree, and the signature lets no slice of `line` through: a misread can at worst show
/// a vocabulary word in the wrong place. The line is only compared with the vocabulary.
fn bones(line: &str) -> Vec<&'static str> {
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
    /// `WRAPPERS`, whose options and values pass over.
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
        if word != GAP || self.out.last() != Some(&GAP) {
            self.out.push(word);
        }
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
        let passed = wrapped && text.starts_with(|c: char| c == '-' || c.is_ascii_digit());
        if passed || assignment(text) {
            return self.push(GAP);
        }
        let base = text.rsplit('/').next().unwrap_or_default();
        let Some(&program) = PROGRAMS.iter().find(|program| bare && **program == base) else {
            self.stage = Stage::Args;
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

/// A header's value as `***`, its name kept.
fn mask_header(header: &str) -> String {
    match header.split_once(':') {
        Some((name, _)) => format!("{name}: ***"),
        None => "***".into(),
    }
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
    use super::*;

    #[test]
    fn redaction_masks_credentials_in_arguments_and_stderr() {
        let pairs = [
            ("https://u:p@h.example/x", "https://***@h.example/x"),
            ("https://deploy:s/3?c#t@h.example/x", "https://***@h.example/x"),
            ("--header", "--header"),
            ("Authorization: Bearer t", "Authorization: ***"),
            ("-H", "-H"),
            ("X-Custom: v", "X-Custom: ***"),
            ("--header=X-Key: k", "--header=X-Key: ***"),
            ("--password", "--password"),
            ("hunter2", "***"),
            ("--api-key=abc", "--api-key=***"),
            ("GITHUB_TOKEN=abc", "GITHUB_TOKEN=***"),
            ("https://h.example/x?a=1&token=abc&b=2", "https://h.example/x?a=1&token=***"),
            ("DB_PASSWORD=ab#cd;ef", "DB_PASSWORD=***"),
            ("cookie: s=1", "cookie: ***"),
            ("--title", "--title"),
            ("plain X-Custom: v", "plain X-Custom: v"),
        ];
        let (args, expected): (Vec<_>, Vec<_>) =
            pairs.iter().map(|(arg, masked)| (arg.to_string(), *masked)).unzip();
        assert_eq!(mask_args(args), expected);
        assert_eq!(
            mask("kit: GET http://u@h:80/ failed; Proxy-Authorization: Basic eA== was refused"),
            "kit: GET http://***@h:80/ failed; Proxy-Authorization: ***"
        );
        let cause = "kit: reading the tea token: No such file; Api-Key: k";
        assert_eq!(mask(cause), "kit: reading the tea token: No such file; Api-Key: ***");
    }
}
