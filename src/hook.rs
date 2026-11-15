//! `kit hook`: Claude Code's PreToolUse hook on Bash. It reads the hook's JSON on stdin, finds
//! manual work with the classifier of `kit sessions gaps` and answers with the kit form: a
//! denial where that form saves turns or a wrong result, a one-line hint where it only helps. It
//! never allows a call, so the decisions of other hooks stand, and any error lets the call run.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions, TryLockError};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ctx;
use crate::journal::Failure;
use crate::output::print_json;
use crate::project::{Project, state_dir};
use crate::sessions::gaps::{Classifier, Rewrite, id};
use crate::shell::{self, Simple, word};

#[derive(clap::Args)]
pub struct Args {
    /// Print the classes and the decision for COMMAND, a shell command line, instead of
    /// answering a hook's JSON on stdin.
    #[arg(long, value_name = "COMMAND")]
    pub check: Option<String>,
}

/// What the hook does with a class: deny the call, let it run with a hint, or nothing.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Deny,
    Hint,
    Off,
}

/// `[hook]` in kit.toml: a class's mode by its name, `sleep = "hint"`.
pub type HookConfig = BTreeMap<String, Mode>;

/// The classes and their default modes. `kit sessions gaps` judges the call after a denial
/// by the cover pattern of the class's row there.
const CLASSES: [(&str, Mode); 17] = [
    ("sleep", Mode::Deny),
    ("tea", Mode::Deny),
    ("pkill", Mode::Deny),
    ("piped-build", Mode::Deny),
    ("piped-kit", Mode::Deny),
    ("rewrite", Mode::Hint),
    ("rewrite-many", Mode::Hint),
    ("docs-range", Mode::Hint),
    ("rev-range", Mode::Hint),
    ("in-place", Mode::Hint),
    ("worktree", Mode::Hint),
    ("worktree-status", Mode::Hint),
    ("image", Mode::Hint),
    ("ffmpeg", Mode::Hint),
    ("ssh", Mode::Hint),
    ("transcripts", Mode::Hint),
    ("kit-head", Mode::Hint),
];

/// How a denial ends: the hook blocks the whole Bash call, and a command of a denied class runs
/// within `WINDOW` of the denial.
const AGAIN: &str = "Nothing in this command ran: resend all of it with that part changed. Sent again within 2 minutes, a command of this class runs as it is.";

/// How long after a denial for a class the agent's commands of that class run, in seconds.
const WINDOW: u64 = 120;

/// How Claude Code's tool result of a denial starts, before the hook's own text.
const DENIED: &str = "PreToolUse:Bash hook error: ";

/// A class's mode under the project's `[hook]`; None for no class of the hook.
pub(crate) fn mode(class: &str, project: Option<&Project>) -> Option<Mode> {
    let default = CLASSES.iter().find(|(name, _)| *name == class)?.1;
    let config = project.and_then(|project| project.config.hook.get(class));
    Some(config.copied().unwrap_or(default))
}

/// The hook's text with its classes, `kit hook [sleep tea]: …`.
fn message(found: &[&Found], texts: &str) -> String {
    let ids = found.iter().map(|found| found.class).collect::<Vec<_>>();
    format!("kit hook [{}]: {texts}", ids.join(" "))
}

/// The hook's text in a transcript item after `kit hook`: a denial (the tool's error), a hint,
/// or a line about its kit form whose brackets end in a word of `RESERVED` (`[sleep ran]`,
/// `[error]`); None for any other text. `--in hooks` of `kit sessions` shows all of them.
pub(crate) fn own(text: &str, denied: bool) -> Option<&str> {
    let text = if denied { text.strip_prefix(DENIED)? } else { text };
    let rest = text.strip_prefix("kit hook")?;
    (rest.starts_with(": ") || rest.starts_with(" [")).then_some(rest)
}

/// `own` for a denial or a hint, the events `kit sessions gaps` counts; None for a line about
/// the kit form: the call such a line rides on is one gaps already sees as a call of the class.
pub(crate) fn counted(text: &str, denied: bool) -> Option<&str> {
    let rest = own(text, denied)?;
    let ids = rest.strip_prefix(" [").and_then(|rest| rest.split_once("]: "));
    let reserved = ids.is_some_and(|(ids, _)| ids.split(' ').any(|id| RESERVED.contains(&id)));
    (!reserved).then_some(rest)
}

/// The classes a denial or a hint of the hook names for the command line it answered; None for
/// a text not of the hook and for a line about its kit form (see `counted`). A text of the
/// first format (`kit hook: …`, with no ids) gets the classes the current classifier finds in
/// the line with the event's default mode.
pub(crate) fn told(
    classifier: &Classifier,
    line: &str,
    text: &str,
    denied: bool,
) -> Option<Vec<&'static str>> {
    let rest = counted(text, denied)?;
    let Some((ids, _)) = rest.strip_prefix(" [").and_then(|rest| rest.split_once("]: ")) else {
        let wanted = if denied { Mode::Deny } else { Mode::Hint };
        // The event keeps no cwd; it changes only the refs of a `rev-range` hint, not its class.
        let found = classify(line, Path::new("/"), Some(classifier)).into_iter();
        return Some(found.filter(|found| found.mode == wanted).map(|found| found.class).collect());
    };
    let names = ids.split(' ').filter_map(|id| CLASSES.iter().find(|(name, _)| *name == id));
    Some(names.map(|(name, _)| *name).collect())
}

/// Whether a command line falls in a class of the hook, whatever its mode: after a denial for
/// the class, `kit sessions gaps` counts such a next call as a repeat.
pub(crate) fn falls_in(classifier: &Classifier, line: &str, class: &str) -> bool {
    // As in `told`, no cwd: it changes only the refs of a `rev-range` hint.
    classify(line, Path::new("/"), Some(classifier)).iter().any(|found| found.class == class)
}

/// The kit commands of a command line by the words the `piped-kit` form names (`pr show`,
/// `test --changed`), each with whether `tail`, `head` or `grep` reads its output: after a
/// hint of a pipe class, `kit sessions gaps` looks for the same kit command run without one.
pub(crate) fn kit_commands(line: &str) -> Vec<(String, bool)> {
    let commands = shell::split(line);
    let mut found = Vec::new();
    for (at, command) in commands.iter().enumerate() {
        let (Some(start), Some((program, _))) =
            (shell::program_at(&command.words), shell::program(&command.words))
        else {
            continue;
        };
        if program.rsplit('/').next() != Some("kit") {
            continue;
        }
        let piped = commands[at + 1..].iter().take_while(|next| next.piped);
        let mut piped = piped.filter_map(|next| shell::program(&next.words));
        let piped = piped.any(|(p, _)| matches!(p.as_str(), "tail" | "head" | "grep"));
        found.push((kit_name(&kit_args(&command.words[start + 1..])), piped));
    }
    found
}

/// The words that name a kit command in the `piped-kit` form: two at most, before `--`.
fn kit_name(args: &[&str]) -> String {
    let words = args.iter().take(2).take_while(|w| **w != "--");
    words.copied().collect::<Vec<_>>().join(" ")
}

/// The hint classes of `kit sessions gaps`, by their ids there, and their kit forms.
const HINTS: [(&str, &str, &str); 8] = [
    (id::DOCS_RANGE, "docs-range", ""),
    (
        id::IN_PLACE,
        "in-place",
        "`kit replace FILE --old TEXT --new TEXT` edits all or nothing and needs no Read (multi-line: `--old-file`, `--new-file`, `--pairs F.toml`)",
    ),
    (id::WORKTREE, "worktree", ""),
    (id::WORKTREE_STATUS, "worktree-status", "`kit task ls` reads every task worktree"),
    (
        id::IMAGE,
        "image",
        "`kit img convert|crop|zoom|sheet|info FILE...` does this in kit, no ImageMagick",
    ),
    (
        id::FFMPEG,
        "ffmpeg",
        "`kit film probe MP4`, `kit film look MP4 --at T` and `kit film web MP4 --profile 16x9` cover probes, frames and encodes",
    ),
    (
        id::SSH,
        "ssh",
        "`kit ssh read ALIAS --unit U | --file PATH | --ls PATH | --ps` reads a host, `kit ssh run ALIAS -- PROGRAM ARGS` runs there",
    ),
    (
        id::TRANSCRIPTS,
        "transcripts",
        "`kit sessions grep TEXT` and `kit sessions show SESSION` read transcripts without a parser",
    ),
];

/// The programs some class needs (the interpreters for `rewrite`): a line that runs none of them
/// and names no transcript folder falls in no class, and the classifier is not built for it.
const PROGRAMS: [&str; 26] = [
    "sleep", "tea", "pkill", "cargo", "uv", "python", "python2", "python3", "pytest", "pnpm",
    "npm", "node", "nodejs", "bun", "deno", "ruby", "perl", "kit", "sed", "git", "convert",
    "magick", "sips", "ffmpeg", "ffprobe", "ssh",
];

/// What a transcript reader's path holds (see the class in gaps).
const TRANSCRIPT_PATHS: [&str; 3] = [".claude", ".codex/sessions", "opencode.db"];

/// A class a command line falls in, its mode and the kit form.
#[derive(Serialize)]
struct Found {
    class: &'static str,
    mode: Mode,
    kit: String,
    /// The repository a `tea` call names (`--repo`, the endpoint's OWNER/REPO); None for the
    /// current one.
    #[serde(skip)]
    repo: Option<String>,
}

/// `kit hook --check COMMAND`: the classes and the decision, under the project's `[hook]`.
pub fn check(ctx: &Ctx, line: &str) -> Result<()> {
    let config = ctx.project.as_ref().map(|project| &project.config.hook);
    for name in config.into_iter().flat_map(|config| config.keys()) {
        if !CLASSES.iter().any(|(class, _)| class == name) {
            eprintln!("kit: warning: [hook] {name}: no such class");
        }
    }
    let found = with_modes(classify(line, &std::env::current_dir()?, None), ctx.project.as_ref());
    let deny = found.iter().any(|found| found.mode == Mode::Deny);
    if ctx.json {
        let decision = if deny {
            "deny"
        } else if found.is_empty() {
            "none"
        } else {
            "hint"
        };
        print_json(&json!({ "classes": found, "decision": decision }))?;
    } else if found.is_empty() {
        println!("no class: the command runs");
    }
    if !ctx.json {
        for found in &found {
            println!("{} {}: {}", found.class, mode_name(found.mode), found.kit);
        }
    }
    if deny {
        anyhow::bail!("the hook denies this command");
    }
    Ok(())
}

pub(crate) fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Deny => "deny",
        Mode::Hint => "hint",
        Mode::Off => "off",
    }
}

/// The hook itself: reads the JSON on stdin and prints a denial, a hint or nothing. It exits 0
/// on any error or panic, so the call runs; exit 2 would block it.
pub fn serve() -> ExitCode {
    if std::io::stdin().is_terminal() {
        return ExitCode::SUCCESS;
    }
    let mut input = String::new();
    if std::io::stdin().take(4 << 20).read_to_string(&mut input).is_err() {
        return ExitCode::SUCCESS;
    }
    let Ok(dir) = state_dir() else { return ExitCode::SUCCESS };
    let dir = dir.join("hook");
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    // A panic's place in kit's source, never its message, which may quote the command.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let (Some(location), Ok(mut at)) = (info.location(), PANICKED_AT.lock()) {
            at.get_or_insert_with(|| source_place(location.file(), location.line()));
        }
        previous(info)
    }));
    let answer = match std::panic::catch_unwind(|| answer(&input, &dir, now)) {
        Ok(answer) => answer,
        Err(_) => {
            let at = PANICKED_AT.lock().ok().and_then(|mut at| at.take());
            let failure = (Failure::Panic, at);
            std::panic::catch_unwind(|| panicked(&input, &dir, &failure)).ok().flatten()
        }
    };
    if let Some(answer) = answer {
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{answer}");
    }
    ExitCode::SUCCESS
}

/// Where the first panic of a hook call happened, set by the panic hook `serve` installs.
static PANICKED_AT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// A panic's source file and line as an entry keeps them: a path of kit's own source as it is,
/// a dependency's or std's absolute path from its crate's folder on, so no home folder shows.
fn source_place(file: &str, line: u32) -> String {
    let file = match file.strip_prefix('/') {
        None => file,
        Some(_) => match file.rfind("/src/") {
            Some(src) => {
                let crate_dir = file[..src].rfind('/').map_or(0, |slash| slash + 1);
                &file[crate_dir..]
            }
            None => file.rsplit('/').next().unwrap_or(file),
        },
    };
    format!("{file}:{line}")
}

/// A failure of the hook itself, and for a panic where it happened.
type Failed = (Failure, Option<String>);

/// The words the brackets of a line about the hook's own kit form hold after the classes:
/// `kit sessions gaps` counts no such line as a denial or a hint.
const RESERVED: [&str; 3] = ["ran", "again", "error"];

/// What the hook answers, the command line and where it runs.
struct Call<'a> {
    line: &'a str,
    cwd: Option<PathBuf>,
    project: Option<Project>,
}

impl Call<'_> {
    /// Writes the event `event` (a word of `RESERVED`) of `found` to the hook's journal and
    /// returns the command that files it; None outside a project or when it cannot be written.
    /// The journal keeps the command line's skeleton and the class ids, not the kit form.
    fn filed(&self, event: &str, found: &[&Found], failed: Option<&Failed>) -> Option<String> {
        let hook = crate::journal::Hook {
            event: event.into(),
            classes: found.iter().map(|found| found.class.to_owned()).collect(),
            skeleton: String::new(),
            error: failed.map(|(failure, _)| *failure),
            at: failed.and_then(|(_, at)| at.clone()),
        };
        let written = crate::journal::hook_event(self.project.as_ref()?, hook, self.line)?;
        Some(crate::output::file_command(&written, self.cwd.as_deref()))
    }

    /// The hook's own failure: an entry, and once per agent a line with the command that files
    /// it when `state` can record that it said so.
    fn failed(&self, state: Option<&State>, failed: &Failed) -> Option<Value> {
        let command = self.filed("error", &[], Some(failed))?;
        if !state?.add("error") {
            return None;
        }
        let error = failed.0.described(failed.1.as_deref());
        let text = format!(
            "kit hook [error]: kit hook failed on this command and let it run ({error}). File it: {command}"
        );
        Some(context(text))
    }
}

/// The agent's `cwd` as its real path, so an entry's root is the one `kit issue file` finds
/// from the agent's shell, whose directory is real.
fn real(cwd: Option<PathBuf>) -> Option<PathBuf> {
    cwd.map(|cwd| cwd.canonicalize().unwrap_or(cwd))
}

/// A line of `additionalContext`, with no decision: the call runs.
fn context(text: String) -> Value {
    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "additionalContext": text } })
}

/// After a panic in `answer`: the input read again and, for a Bash command, the failure filed.
fn panicked(input: &str, dir: &Path, failed: &Failed) -> Option<Value> {
    let input: Value = serde_json::from_str(input).ok()?;
    if input["hook_event_name"] != "PreToolUse" || input["tool_name"] != "Bash" {
        return None;
    }
    let line = input["tool_input"]["command"].as_str()?;
    let cwd = real(input["cwd"].as_str().map(PathBuf::from));
    let project = cwd.as_deref().and_then(Project::find);
    let call = Call { line, cwd, project };
    let state = State::open(dir, input["session_id"].as_str()?, input["agent_id"].as_str());
    call.failed(state.as_ref(), failed)
}

/// The hook's answer to its input at `now` (Unix seconds), None to stay silent.
fn answer(input: &str, dir: &Path, now: u64) -> Option<Value> {
    let input: Value = serde_json::from_str(input).ok()?;
    if input["hook_event_name"] != "PreToolUse" || input["tool_name"] != "Bash" {
        return None;
    }
    let line = input["tool_input"]["command"].as_str()?;
    let cwd = input["cwd"].as_str().map(PathBuf::from);
    let found = classify(line, &cwd.clone().or_else(|| std::env::current_dir().ok())?, None);
    if found.is_empty() {
        return None;
    }
    let cwd = real(cwd);
    let project = cwd.as_deref().and_then(Project::find);
    let found = with_modes(found, project.as_ref());
    if found.is_empty() {
        return None;
    }
    let session = input["session_id"].as_str()?;
    let call = Call { line, cwd, project };
    let Some(state) = State::open(dir, session, input["agent_id"].as_str()) else {
        return call.failed(None, &(Failure::StateOpen, None));
    };
    let denied = found.iter().filter(|found| found.mode == Mode::Deny).collect::<Vec<_>>();
    let mut output = json!({ "hookEventName": "PreToolUse" });
    if !denied.is_empty() {
        // Within `WINDOW` of a denial for a class, the agent's commands of that class run,
        // whatever their text, and nothing consumes the window, so a parallel call of the class
        // leaves the retry its run: a computed edit or a wrong class costs one turn.
        let armed = denied.iter().filter(|found| !state.live(found.class, now));
        let armed = armed.copied().collect::<Vec<_>>();
        if armed.is_empty() {
            // The first command of a class after each of its denials hears how to file what
            // the kit form lacked. The mark goes in after the entry, under the state's lock, so
            // parallel commands hear it once and a failed entry leaves a later one its turn.
            call.project.as_ref()?;
            let mut locked = state.lock()?;
            let marks = denied.iter().map(|found| {
                let time = state.denial(found.class).unwrap_or_default();
                (*found, format!("ran {} {time}", found.class))
            });
            let (ran, marks): (Vec<_>, Vec<_>) =
                marks.filter(|(_, mark)| !locked.has(mark)).unzip();
            if ran.is_empty() {
                return None;
            }
            let command = call.filed("ran", &ran, None)?;
            for mark in &marks {
                locked.push(mark);
            }
            return Some(context(tagged(
                &ran,
                "ran",
                &format!(
                    "this command ran as it is. If the kit form could not do it, file what it lacked: {command}"
                ),
            )));
        }
        // State that cannot be kept lets the call run.
        if !armed.iter().all(|found| state.push(&format!("denied {} {now}", found.class))) {
            return call.failed(Some(&state), &(Failure::StateWrite, None));
        }
        let reasons = armed.iter().map(|found| found.kit.as_str()).collect::<Vec<_>>();
        let reason = message(&armed, &format!("{} {AGAIN}", reasons.join(" ")));
        output["permissionDecision"] = json!("deny");
        output["permissionDecisionReason"] = json!(reason);
    } else {
        // A hint once per class and session.
        let mut locked = state.lock()?;
        let hints = found.iter().filter(|found| locked.add(&format!("hint {}", found.class)));
        let hints = hints.collect::<Vec<_>>();
        if hints.is_empty() {
            // The next command of a hinted class, once per class: the kit form again and how
            // to file why it did not fit, its mark written after the entry.
            call.project.as_ref()?;
            let again = found.iter().filter(|found| !locked.has(&format!("again {}", found.class)));
            let again = again.collect::<Vec<_>>();
            if again.is_empty() {
                return None;
            }
            let command = call.filed("again", &again, None)?;
            for found in &again {
                locked.push(&format!("again {}", found.class));
            }
            let texts = again.iter().map(|found| found.kit.as_str()).collect::<Vec<_>>();
            let text = format!("{} If it does not fit here, file why: {command}", texts.join(" "));
            return Some(context(tagged(&again, "again", &text)));
        }
        let texts = hints.iter().map(|found| found.kit.as_str()).collect::<Vec<_>>();
        output["additionalContext"] = json!(message(&hints, &texts.join(" ")));
    }
    Some(json!({ "hookSpecificOutput": output }))
}

/// The text of a line about the hook's kit form, `kit hook [sleep ran]: …`.
fn tagged(found: &[&Found], word: &str, text: &str) -> String {
    let ids = found.iter().map(|found| found.class).collect::<Vec<_>>();
    format!("kit hook [{} {word}]: {text}", ids.join(" "))
}

/// The modes the project's `[hook]` sets, the classes it turns off left out, and so is a `tea`
/// call on a repository other than origin's.
fn with_modes(found: Vec<Found>, project: Option<&Project>) -> Vec<Found> {
    let config = project.map(|project| &project.config.hook);
    let origin = project.and_then(|project| project.slug.as_deref());
    let mut found = found;
    for found in &mut found {
        if let Some(mode) = config.and_then(|config| config.get(found.class)) {
            found.mode = *mode;
        }
    }
    found.retain(|found| {
        found.mode != Mode::Off && found.repo.as_deref().is_none_or(|repo| origin_is(repo, origin))
    });
    found
}

/// Whether tea's `--repo NAME` or `OWNER/REPO` names origin's repository.
fn origin_is(name: &str, origin: Option<&str>) -> bool {
    let Some(origin) = origin else { return false };
    let repo = origin.split_once('/').map_or(origin, |(_, repo)| repo);
    let name = name.trim_end_matches('/');
    name.eq_ignore_ascii_case(origin) || !name.contains('/') && name.eq_ignore_ascii_case(repo)
}

fn hashed(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// What the hook told one agent of a session: a line per denial of a class with its time
/// (`denied CLASS UNIXSECS`) and per hinted class (`hint CLASS`), in `hook/` of kit's state
/// directory. Files a few days old go when a new session starts.
struct State {
    path: PathBuf,
    lines: String,
}

impl State {
    fn open(dir: &Path, session: &str, agent: Option<&str>) -> Option<State> {
        let key = match agent {
            Some(agent) => format!("{session}-{agent}"),
            None => session.to_owned(),
        };
        let plain = key.len() <= 160 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let name = if plain { key } else { format!("{:016x}", hashed(&key)) };
        let path = dir.join(name);
        let lines = match fs::read_to_string(&path) {
            Ok(lines) => lines,
            Err(_) => {
                fs::create_dir_all(dir).ok()?;
                prune(dir);
                String::new()
            }
        };
        Some(State { path, lines })
    }

    /// Records `mark`; false when it was there already or cannot be kept.
    fn add(&self, mark: &str) -> bool {
        self.lock().is_some_and(|mut locked| locked.add(mark))
    }

    /// The state file under an exclusive lock, its lines read again, so a test and an append
    /// of parallel hooks do not interleave; None when it cannot be taken within `LOCK_WAIT`.
    fn lock(&self) -> Option<Locked> {
        let options = OpenOptions::new().create(true).read(true).append(true).open(&self.path);
        let mut file = options.ok()?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(_) => return None,
            }
        }
        let mut lines = String::new();
        file.read_to_string(&mut lines).ok()?;
        Some(Locked { file, lines })
    }

    /// Appends `mark`; false when it cannot be kept.
    fn push(&self, mark: &str) -> bool {
        let file = OpenOptions::new().create(true).append(true).open(&self.path);
        file.and_then(|mut file| writeln!(file, "{mark}")).is_ok()
    }

    /// Whether the class's newest denial is at most `WINDOW` old at `now`: its commands run. A
    /// denial time in the future is not live. Lines of older formats (`deny HASH`,
    /// `denied CLASS` with no time, `ran CLASS`) are ignored.
    fn live(&self, class: &str, now: u64) -> bool {
        self.denial(class).is_some_and(|time| time <= now && now - time <= WINDOW)
    }

    /// The time of the class's newest denial.
    fn denial(&self, class: &str) -> Option<u64> {
        let mut times = self.lines.lines().filter_map(|line| {
            let mut words = line.split(' ');
            let mark = (words.next()?, words.next()?, words.next()?, words.next());
            let ("denied", name, time, None) = mark else { return None };
            (name == class).then(|| time.parse::<u64>().ok()).flatten()
        });
        times.next_back()
    }
}

/// How long a hook waits for another's lock on the agent's state.
const LOCK_WAIT: Duration = Duration::from_millis(200);

/// An agent's state under its lock, released when dropped.
struct Locked {
    file: fs::File,
    lines: String,
}

impl Locked {
    fn has(&self, mark: &str) -> bool {
        self.lines.lines().any(|line| line == mark)
    }

    /// Appends `mark`; false when it cannot be kept.
    fn push(&mut self, mark: &str) -> bool {
        let written = writeln!(self.file, "{mark}").is_ok();
        if written {
            self.lines.push_str(mark);
            self.lines.push('\n');
        }
        written
    }

    /// Records `mark`; false when it was there already or cannot be kept.
    fn add(&mut self, mark: &str) -> bool {
        !self.has(mark) && self.push(mark)
    }
}

/// Removes the state of sessions untouched for three days.
fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let old = SystemTime::now() - Duration::from_secs(3 * 86_400);
    for entry in entries.flatten() {
        let modified = entry.metadata().and_then(|meta| meta.modified());
        if modified.is_ok_and(|time| time < old) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The classes of a command line run in `cwd`, each once, with their default modes; without
/// `classifier`, one is built when the line may fall in a class.
fn classify(line: &str, cwd: &Path, classifier: Option<&Classifier>) -> Vec<Found> {
    let commands = shell::split(line);
    let programs = commands.iter().filter_map(|c| shell::program(&c.words));
    let mut programs = programs.map(|(p, _)| p.rsplit('/').next().unwrap_or_default().to_owned());
    if !programs.any(|p| PROGRAMS.contains(&p.as_str()))
        && !TRANSCRIPT_PATHS.iter().any(|path| line.contains(path))
    {
        return Vec::new();
    }
    let built;
    let classifier = match classifier {
        Some(classifier) => classifier,
        None => {
            built = Classifier::new();
            &built
        }
    };
    let mut found: Vec<Found> = Vec::new();
    // The repository the first tea call names.
    let mut tea_repo = None;
    let mut add = |class: &'static str, kit: String| {
        if found.iter().all(|found| found.class != class) {
            let mode = CLASSES.iter().find(|(name, _)| *name == class).map_or(Mode::Off, |c| c.1);
            found.push(Found { class, mode, kit, repo: None });
        }
    };
    let loops = loops(&commands);
    // The `kit code show` refs of the `git show REV:FILE | sed -n` reads on the line.
    let mut rev_refs: Vec<String> = Vec::new();
    let mut fed: Option<&str> = None;
    for (at, command) in commands.iter().enumerate() {
        fed = if command.heredoc { Some(&command.body) } else { fed.filter(|_| command.piped) };
        match classifier.rewrite(command, fed) {
            Some(Rewrite::One) => add(
                "rewrite",
                "`kit replace FILE --old TEXT --new TEXT` reads, replaces and writes back all or nothing, with no Read first (multi-line text: `--old-file F`, `--new-file F` or `--pairs F.toml`).".to_owned(),
            ),
            Some(Rewrite::Many) => add(
                "rewrite-many",
                "`kit replace FILE... --pairs F.toml` makes several replacements all or nothing (`[[pair]]` tables of `old` and `new`, `regex = true` for a regex), and `--from TEXT --until TEXT` or `--through TEXT` with `--new TEXT` replaces a span.".to_owned(),
            ),
            None => {}
        }
        let (Some(start), Some((program, sub))) =
            (shell::program_at(&command.words), shell::program(&command.words))
        else {
            continue;
        };
        let args = &command.words[start + 1..];
        let piped = commands[at + 1..].iter().take_while(|next| next.piped);
        let piped = piped.filter_map(|next| shell::program(&next.words)).map(|(p, _)| p);
        let piped = piped.collect::<Vec<_>>();
        let into = |names: &[&str]| piped.iter().any(|p| names.contains(&p.as_str()));
        let classes = classifier.classes(command);
        let has = |id: &str| classes.contains(&id);
        let poll = polling(&commands, &loops, at);
        if has(id::SLEEP) && (poll.is_some() || seconds(args) > 2.0) {
            add("sleep", sleep_form(&commands, at, poll));
        }
        if (has(id::TEA_API) || has(id::TEA))
            && let Some((kit, repo)) = tea(sub.as_deref(), args)
        {
            tea_repo.get_or_insert(repo);
            add("tea", format!("kit has this Gitea operation: `{kit}`."));
        }
        if has(id::PKILL) && full(args) {
            add(
                "pkill",
                "`pkill -f` matches its own shell's command line and has killed agents' shells: stop a dev server with `kit dev stop [NAME]`, or what listens on a port with `kit dev stop --port N`.".to_owned(),
            );
        }
        if build(&program, args) && into(&["tail", "head"]) {
            let words = command.words[start..].iter().map(|w| word(w)).collect::<Vec<_>>();
            add(
                "piped-build",
                format!(
                    "a pipe into `tail` or `head` hides the exit code and drops the rest of the log: `kit run -- {}` keeps the whole log and prints its first and last lines, or `kit test --stage NAME` runs a kit.toml stage.",
                    words.join(" ")
                ),
            );
        }
        if program == "kit" {
            let args = kit_args(args);
            // A help lookup is short and has no result to hide; words after `--` are a
            // program's under `kit run`.
            let mut words = args.iter().take_while(|w| **w != "--");
            let help = matches!(args.first(), Some(&("skill" | "help")))
                || words.any(|w| matches!(*w, "--help" | "-h"));
            if !help && exit_coded(&args) && into(&["tail", "head", "grep"]) {
                add(
                    "piped-kit",
                    format!(
                        "the output of `kit {}` is already short, and the pipe hides its exit code: run it without the pipe.",
                        kit_name(&args)
                    ),
                );
            } else if !help && !exit_coded(&args) && into(&["tail", "head"]) {
                add(
                    "kit-head",
                    "kit's output is already short: the `| head` is not needed.".into(),
                );
            }
        }
        for (gaps, class, text) in HINTS {
            if has(gaps) {
                add(class, hint(class, text, sub.as_deref(), args));
            }
        }
        let next = commands.get(at + 1).filter(|next| next.piped);
        if has(id::REV_RANGE)
            && let Some(lines) = next.and_then(|next| ranges(&next.words))
        {
            let refs = lines.and_then(|lines| rev_range(args, &lines, cwd));
            let refs = refs.unwrap_or_else(|| vec!["REV:FILE:A-B".to_owned()]);
            for found in refs {
                if !rev_refs.contains(&found) {
                    rev_refs.push(found);
                }
            }
        }
    }
    if !rev_refs.is_empty() {
        add(
            "rev-range",
            format!(
                "`kit code show {}` prints those lines numbered, several ranges and files in one call (`--at REV` for every REF).",
                rev_refs.join(" ")
            ),
        );
    }
    if let Some(tea) = found.iter_mut().find(|found| found.class == "tea") {
        tea.repo = tea_repo.flatten();
    }
    found
}

/// The word that opens a command after `do`, `then`, `else`, `elif` and `{`, with its index.
fn opener(command: &Simple) -> Option<(usize, &str)> {
    let lead = |w: &String| matches!(w.as_str(), "do" | "then" | "else" | "elif" | "{");
    let at = command.words.iter().position(|w| !lead(w))?;
    Some((at, command.words[at].as_str()))
}

/// For each command, the index of the `while`, `until` or `for` command of the innermost loop
/// around it, from that loop's opening to its `done`.
fn loops(commands: &[Simple]) -> Vec<Option<usize>> {
    let mut open = Vec::new();
    let mut around = Vec::new();
    for (at, command) in commands.iter().enumerate() {
        around.push(open.last().copied());
        match opener(command).map(|(_, word)| word) {
            Some("while" | "until" | "for") => open.push(at),
            Some("done") => {
                open.pop();
            }
            _ => {}
        }
    }
    around
}

/// The loop around command `at` that polls, the innermost first: a `while` or `until`, or a
/// `for` whose body breaks out of it (`break`, `exit`, `return`). A `while` or `until` command
/// is inside its own loop: its condition runs on every pass.
fn polling(commands: &[Simple], loops: &[Option<usize>], at: usize) -> Option<usize> {
    if opener(&commands[at]).is_some_and(|(_, word)| matches!(word, "while" | "until")) {
        return Some(at);
    }
    let mut start = loops[at];
    while let Some(loop_at) = start {
        let polls = match opener(&commands[loop_at]) {
            Some((_, "for")) => commands.iter().zip(loops).any(|(command, around)| {
                let program = shell::program(&command.words);
                *around == Some(loop_at)
                    && program
                        .is_some_and(|(p, _)| matches!(p.as_str(), "break" | "exit" | "return"))
            }),
            _ => true,
        };
        if polls {
            return Some(loop_at);
        }
        start = loops[loop_at];
    }
    None
}

/// A hint's text, with the command's own values where the form takes them.
fn hint(class: &str, text: &str, sub: Option<&str>, args: &[String]) -> String {
    match class {
        "docs-range" => {
            let range = args.get(1).map(|r| r.trim_end_matches('p').replace(',', "-"));
            let range = range.filter(|r| !r.contains('$')).unwrap_or_else(|| "A-B".into());
            let file = args.get(2).map_or("FILE.md", String::as_str);
            format!("`kit docs show {}:{range}` prints that range, or a section by heading.", word(file))
        }
        "worktree" if sub == Some("remove") => {
            "`kit task land NAME` removes a task's worktree and branches after its merge (`--drop` without one).".into()
        }
        "worktree" => {
            "`kit task start NAME` makes the worktree and branch from origin and runs the [task] bootstrap.".into()
        }
        _ => format!("{text}."),
    }
}

/// The seconds `sleep`'s arguments add up to; a word it cannot read counts as long.
fn seconds(args: &[String]) -> f64 {
    let one = |arg: &str| {
        let (number, unit) = match arg.char_indices().last() {
            Some((at, c)) if c.is_ascii_alphabetic() => (&arg[..at], c),
            _ => (arg, 's'),
        };
        let scale = match unit {
            's' => 1.0,
            'm' => 60.0,
            'h' => 3600.0,
            'd' => 86_400.0,
            _ => f64::INFINITY,
        };
        number.parse::<f64>().map_or(f64::INFINITY, |n| n * scale)
    };
    args.iter().filter(|arg| !arg.starts_with('-')).map(|arg| one(arg)).sum()
}

/// The `kit wait` form for a sleep: by the condition of the loop it polls in (`poll`), or by
/// what runs after the sleep.
fn sleep_form(commands: &[Simple], at: usize, poll: Option<usize>) -> String {
    let blind = "a blind `sleep` costs turns and the harness may block it;";
    if poll.is_some_and(|start| background(commands, start)) {
        return format!(
            "{blind} this loop waits for a background run: start it with `kit run --detach -- PROGRAM ARGS` or `kit test --detach` and wait with `kit wait --run`, which prints the run's result and exits with its code, each wait under 4 minutes."
        );
    }
    let lead = format!("{blind} wait for the condition:");
    let looped = poll.is_some();
    // The check: the loop's condition with its pipe (a `for` loop has none), or the command
    // after the sleep.
    let first = match poll {
        Some(start) => {
            Some(start).filter(|at| opener(&commands[*at]).is_some_and(|o| o.1 != "for"))
        }
        None => Some(at + 1),
    };
    let check = match first.filter(|first| *first < commands.len()) {
        Some(first) => {
            let pipe = commands[first + 1..].iter().take_while(|c| c.piped).count();
            &commands[first..=first + pipe]
        }
        None => &[],
    };
    let ends_true = check.first().is_none_or(|c| {
        let Some((at, word)) = opener(c) else { return true };
        let negated = c.words.get(at + 1).is_some_and(|w| w == "!");
        !looped || ((word == "until") != negated)
    });
    // A sleep in the loop's own condition leaves no check to name.
    let own = first.is_some_and(|first| (first..first + check.len()).contains(&at));
    let check = if own { &[] } else { check };
    let named = check.first().filter(|_| check.len() == 1 || !looped);
    let form = named.and_then(|c| wait_for(&c.words, ends_true)).or_else(|| {
        // A loop's condition kit cannot name: `--until` runs it as it is.
        let (program, _) = shell::program(&check.first()?.words)?;
        if !looped || matches!(program.as_str(), "true" | "false" | ":") {
            return None;
        }
        let plain =
            |w: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || "_./:=@%+,-[]!{}".contains(c));
        let mut parts = Vec::new();
        for command in check {
            let start = shell::program_at(&command.words)?;
            // The words have lost their quotes, so a `$` could be the shell's or the text's;
            // a form built from them could wait for the wrong thing, so name none.
            if command.words[start..].iter().any(|w| w.contains('$')) {
                return None;
            }
            let words = command.words[start..].iter();
            let words = words.map(|w| if plain(w) { w.clone() } else { arg(w) });
            parts.push(words.collect::<Vec<_>>().join(" "));
        }
        let text = parts.join(" | ");
        let text = if ends_true { text } else { format!("! {text}") };
        Some(format!("kit wait --until --timeout 60 -- sh -c {}", shell::quote(&text)))
    });
    match form {
        Some(form) => format!("{lead} `{form}`."),
        None => format!(
            "{lead} `kit wait --file F --contains TEXT`, `--url URL`, `--pid N`, `--gone REGEX` or `--until -- PROGRAM ARGS`, with `--timeout S`."
        ),
    }
}

/// Whether the loop that opens at `start` waits for a background run: it greps for `EXIT` or
/// names a Claude Code task's output (`…/tasks/ID.output`), or a `tail` or `cat` after its
/// `done` reads the log of what it waited for: the file it grepped, or the output of a process
/// the line started with `&` before the loop and the loop polls (`kill -0`, `pgrep`).
fn background(commands: &[Simple], start: usize) -> bool {
    let around = loops(commands);
    let done = |at: &usize| {
        around[*at] == Some(start) && opener(&commands[*at]).is_some_and(|(_, w)| w == "done")
    };
    let Some(end) = (start + 1..commands.len()).find(done) else { return false };
    let program = |c: &Simple| shell::program(&c.words).map(|(program, _)| program);
    let body = &commands[start..end];
    let words = body.iter().flat_map(|command| &command.words);
    if words.into_iter().any(|w| w.contains("/tasks/") && w.ends_with(".output")) {
        return true;
    }
    let greps = body.iter().filter(|c| program(c).as_deref() == Some("grep"));
    let greps = greps.collect::<Vec<_>>();
    if greps.iter().any(|c| c.words.iter().any(|w| w.contains("EXIT"))) {
        return true;
    }
    let after = commands[end + 1..].iter();
    let after = after.filter(|c| matches!(program(c).as_deref(), Some("tail" | "cat")));
    // The file a command reads: its last word that is no option (`tail -20` reads none).
    fn file(c: &Simple) -> Option<&String> {
        c.words.iter().skip(1).rfind(|w| !w.starts_with('-'))
    }
    let logs = after.filter_map(file).collect::<Vec<_>>();
    let started = commands[..start].iter().any(|c| c.background);
    let polled = started
        && body.iter().any(|c| match program(c).as_deref() {
            Some("kill") => c.words.iter().any(|w| w == "-0"),
            Some("pgrep") => true,
            _ => false,
        });
    let grepped = greps.iter().any(|c| file(c).is_some_and(|f| logs.contains(&f)));
    !logs.is_empty() && (polled || grepped)
}

/// The `kit wait` that waits for a check to pass (`ends_true`) or to fail.
fn wait_for(words: &[String], ends_true: bool) -> Option<String> {
    let start = shell::program_at(words)?;
    let (program, _) = shell::program(words)?;
    let args = &words[start + 1..];
    let plain = args.iter().filter(|w| !w.starts_with('-')).collect::<Vec<_>>();
    let flag = |name: &str| args.iter().any(|w| w == name);
    // `[ ! -f F ]` waits for the file as `until [ -f F ]` does.
    let test = matches!(program.as_str(), "test" | "[" | "[[");
    let ends_true = if test && flag("!") { !ends_true } else { ends_true };
    let plain = plain.into_iter().filter(|w| !matches!(w.as_str(), "!" | "]" | "]]"));
    let plain = plain.collect::<Vec<_>>();
    let kit = match (program.as_str(), ends_true) {
        ("curl" | "wget", true) => {
            let url = args.iter().find(|w| w.contains("://") || w.starts_with("localhost"))?;
            let url = if url.contains("://") { url.clone() } else { format!("http://{url}") };
            format!("kit wait --url {} --timeout 60", arg(&url))
        }
        ("grep", true) => {
            let (pattern, file) = fixed_grep(args)?;
            format!("kit wait --file {} --contains {} --timeout 60", arg(file), arg(pattern))
        }
        ("cat" | "tail", true) => {
            format!("kit wait --file {} --quiet 5 --timeout 60", arg(plain.last()?))
        }
        ("test" | "[" | "[[", true) if flag("-f") || flag("-e") || flag("-s") => {
            let nonempty = if flag("-s") { " --nonempty" } else { "" };
            format!("kit wait --file {}{nonempty} --timeout 60", arg(plain.first()?))
        }
        ("pgrep", false) => format!("kit wait --gone {} --timeout 60", arg(plain.last()?)),
        ("kill", false) if flag("-0") => {
            format!("kit wait --pid {} --timeout 60", arg(plain.last()?))
        }
        _ => return None,
    };
    Some(kit)
}

/// A word for the shell: one with a `$` expansion or a backtick substitution in double quotes,
/// so it still expands, any other as `shell::word` writes it.
fn arg(w: &str) -> String {
    if !w.contains(['$', '`']) {
        return word(w);
    }
    if w.contains("$(") || w.contains('`') {
        // A substitution keeps its own quotes inside double quotes.
        return format!("\"{w}\"");
    }
    format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The pattern and the file of a `grep` that looks for fixed text in one file: options only
/// `-q`, `-s` and `-F` (in a cluster too, or long) and `-e PATTERN`, and a pattern with no
/// regex character unless `-F`.
fn fixed_grep(args: &[String]) -> Option<(&str, &str)> {
    let (mut fixed, mut pattern, mut rest, mut options) = (false, None, Vec::new(), true);
    let mut words = args.iter();
    while let Some(w) = words.next() {
        let w = w.as_str();
        match w {
            "--" if options => options = false,
            "-e" | "--regexp" if options && pattern.is_none() => {
                pattern = Some(words.next()?.as_str());
            }
            "--quiet" | "--silent" if options => {}
            "--fixed-strings" if options => fixed = true,
            _ if options && w.starts_with('-') && w.len() > 1 => {
                let letters = w.strip_prefix('-')?;
                if !letters.chars().all(|c| matches!(c, 'q' | 's' | 'F')) {
                    return None;
                }
                fixed |= letters.contains('F');
            }
            _ => rest.push(w),
        }
    }
    let (pattern, file) = match (pattern, rest.as_slice()) {
        (Some(pattern), [file]) => (pattern, *file),
        (None, [pattern, file]) => (*pattern, *file),
        _ => return None,
    };
    let regex = pattern.contains(['.', '[', ']', '*', '^', '$', '\\']);
    (!pattern.is_empty() && (fixed || !regex)).then_some((pattern, file))
}

/// The kit form of a tea call and the repository it names (None for the current one); None for
/// a call kit has no operation for (releases, reviews, labels, another `--login`).
fn tea(sub: Option<&str>, args: &[String]) -> Option<(String, Option<String>)> {
    // An option's value, `--repo R` or `--repo=R`.
    let value = |short: &str, long: &str| {
        args.iter().enumerate().find_map(|(at, w)| match w.strip_prefix(long) {
            Some(rest) if rest.starts_with('=') => Some(rest[1..].to_owned()),
            _ if w == short || w == long => args.get(at + 1).cloned(),
            _ => None,
        })
    };
    if value("-l", "--login").is_some() {
        return None;
    }
    let repo = value("-r", "--repo");
    let op = args.get(1).map(String::as_str).filter(|w| !w.starts_with('-'));
    let number = |w: &str| w.trim_start_matches('#').parse::<u64>().is_ok();
    let n = args.iter().skip(2).find(|w| number(w)).map_or("N", String::as_str);
    // The options the call gives besides the repository's; kit has only its own.
    let options = args.iter().skip(2).filter(|w| w.starts_with('-'));
    let options = options.map(|w| w.split('=').next().unwrap_or_default());
    let options = options.filter(|w| !matches!(*w, "-r" | "--repo" | "-o" | "--output"));
    let options = options.collect::<Vec<_>>();
    let only = |kit: &[&str]| options.iter().all(|option| kit.contains(option));
    let title = options.iter().any(|option| matches!(*option, "-t" | "--title"));
    let pr = matches!(sub?, "pulls" | "pr");
    let kit = match (sub?, op) {
        ("api", _) => return api(&args[1..], repo),
        ("comment", _) => format!("kit issue comment {} --body-file F", op.unwrap_or("N")),
        (_, None | Some("ls" | "list")) if pr => "kit pr ls --state open".into(),
        (_, Some(w)) if pr && number(w) => format!("kit pr show {w} --comments"),
        (_, Some("create" | "c"))
            if pr && only(&["-t", "--title", "-d", "--description", "-b", "--base"]) =>
        {
            "kit pr open --body-file F --title T".into()
        }
        (_, Some("edit" | "e"))
            if pr && !options.is_empty() && only(&["-t", "--title", "-d", "--description"]) =>
        {
            let what = if options.len() == 1 && title { "--title T" } else { "--body-file F" };
            format!("kit pr update {n} {what}")
        }
        (_, Some("close")) if pr && only(&[]) => format!("kit pr close {n}"),
        (_, Some("merge" | "m")) if pr && only(&[]) => format!("kit pr merge {n} --head FULLSHA"),
        ("issues" | "issue", None | Some("ls" | "list")) => "kit issue ls".into(),
        ("issues" | "issue", Some(w)) if number(w) => format!("kit issue show {w} --comments"),
        ("issues" | "issue", Some("create" | "c"))
            if only(&["-t", "--title", "-d", "--description"]) =>
        {
            "kit issue new --title T --body-file F".into()
        }
        ("issues" | "issue", Some("edit" | "e"))
            if !options.is_empty() && only(&["-d", "--description"]) =>
        {
            format!("kit issue edit {n} --body-file F")
        }
        ("issues" | "issue", Some("close")) if only(&[]) => format!("kit issue close {n}"),
        _ => return None,
    };
    Some((kit, repo))
}

/// The kit form of `tea api`'s endpoint, method and fields, for the pulls and issues kit
/// covers, and the repository it names (`{owner}/{repo}` is `repo`, tea's `--repo`).
fn api(args: &[String], repo: Option<String>) -> Option<(String, Option<String>)> {
    let (mut method, mut body, mut path) = (None, false, None);
    // The body's fields; None when a `--data` holds what the hook cannot read (`@FILE`).
    let mut fields = Some(Vec::new());
    let mut words = args.iter();
    while let Some(w) = words.next() {
        match w.as_str() {
            "-X" | "--method" => method = words.next().map(|m| m.to_uppercase()),
            "-f" | "-F" | "--field" | "--Field" => {
                body = true;
                let field = words.next().map(|f| f.split_once('=').unwrap_or((f, "")));
                if let (Some(list), Some((key, value))) = (fields.as_mut(), field) {
                    list.push((key.to_owned(), value.to_owned()));
                }
            }
            "-d" | "--data" => {
                body = true;
                let data = words.next().and_then(|d| serde_json::from_str::<Value>(d).ok());
                let data = data.as_ref().and_then(Value::as_object);
                fields = fields.zip(data).map(|(mut list, data)| {
                    for (key, value) in data {
                        list.push((key.clone(), value.as_str().unwrap_or_default().to_owned()));
                    }
                    list
                });
            }
            "-H" | "--header" | "-o" | "--output" | "-r" | "--repo" => {
                words.next();
            }
            w if w.starts_with("-X") => method = Some(w[2..].to_uppercase()),
            w if w.starts_with("--method=") => method = Some(w[9..].to_uppercase()),
            w if !w.starts_with('-') && path.is_none() => path = Some(w),
            _ => {}
        }
    }
    let method = method.unwrap_or_else(|| if body { "POST" } else { "GET" }.into());
    let path = path?.split('?').next()?;
    let parts = path.split('/').filter(|part| !part.is_empty()).collect::<Vec<_>>();
    let parts = parts.strip_prefix(&["api", "v1"][..]).unwrap_or(&parts[..]);
    let ["repos", owner, name, kind @ ("pulls" | "issues"), rest @ ..] = parts else {
        return None;
    };
    let named = if owner.starts_with('{') || name.starts_with('{') {
        repo
    } else {
        Some(format!("{owner}/{name}"))
    };
    let pr = *kind == "pulls";
    let noun = if pr { "pr" } else { "issue" };
    let number = |w: &str| w.parse::<u64>().is_ok();
    // Whether the body sets only `kit`'s fields; an unread `--data` counts as kit's.
    let only = |kit: &[&str]| {
        fields.as_ref().is_none_or(|list| list.iter().all(|(key, _)| kit.contains(&key.as_str())))
    };
    let state = fields.iter().flatten().find(|(key, _)| key == "state");
    let state = state.map(|(_, value)| value.as_str());
    let (edit, edits): (_, &[&str]) =
        if pr { ("pr update", &["body", "title", "base"]) } else { ("issue edit", &["body"]) };
    let kit = match (method.as_str(), rest) {
        ("GET", []) => format!("kit {noun} ls"),
        ("POST", []) if pr && only(&["title", "body", "base", "head"]) => {
            "kit pr open --body-file F --title T".into()
        }
        ("POST", []) if !pr && only(&["title", "body"]) => {
            "kit issue new --title T --body-file F".into()
        }
        ("GET", [n]) if number(n) => format!("kit {noun} show {n}"),
        ("PATCH", [n]) if number(n) && fields.is_none() => {
            format!("kit {edit} {n} --body-file F` or `kit {noun} close {n}")
        }
        ("PATCH", [n]) if number(n) && state == Some("closed") && only(&["state"]) => {
            format!("kit {noun} close {n}")
        }
        ("PATCH", [n]) if number(n) && state.is_none() && !only(&[]) && only(edits) => {
            let what = if only(&["title"]) { "--title T" } else { "--body-file F" };
            format!("kit {edit} {n} {what}")
        }
        ("GET", [n, "comments"]) if number(n) => format!("kit {noun} show {n} --comments"),
        ("POST", [n, "comments"]) if number(n) && only(&["body"]) => {
            format!("kit {noun} comment {n} --body-file F")
        }
        ("PATCH", ["comments", id]) if number(id) && only(&["body"]) => {
            format!("kit issue comment N --edit {id} --body-file F")
        }
        ("POST", [n, "merge"]) if pr && number(n) => format!("kit pr merge {n} --head FULLSHA"),
        _ => return None,
    };
    Some((kit, named))
}

/// Whether `pkill` matches full command lines: `-f`, in a cluster too, or `--full`.
fn full(args: &[String]) -> bool {
    args.iter().any(|w| {
        w == "--full" || w.strip_prefix('-').is_some_and(|l| !l.starts_with('-') && l.contains('f'))
    })
}

/// Whether a command is a long build or test run.
fn build(program: &str, args: &[String]) -> bool {
    let has = |name: &str| args.iter().any(|w| w == name);
    let module =
        args.windows(2).any(|w| w[0] == "-m" && matches!(w[1].as_str(), "pytest" | "unittest"));
    let read = [
        "ls",
        "list",
        "view",
        "info",
        "why",
        "outdated",
        "config",
        "bin",
        "root",
        "-v",
        "--version",
        "help",
        "whoami",
    ];
    match program {
        "cargo" => matches!(args.first().map(String::as_str), Some("build" | "test" | "clippy")),
        "uv" => args.first().is_some_and(|w| w == "run") && (has("pytest") || module),
        "python" | "python3" => module,
        "pytest" => true,
        "pnpm" | "npm" => args.first().is_some_and(|w| !read.contains(&w.as_str())),
        "node" => has("--test"),
        _ => false,
    }
}

/// kit's words after its global flags (`--json`, `--project DIR`).
fn kit_args(args: &[String]) -> Vec<&str> {
    let mut words = args.iter().map(String::as_str);
    let mut kept = Vec::new();
    while let Some(w) = words.next() {
        match w {
            "--json" => {}
            "--project" => {
                words.next();
            }
            w if w.starts_with("--project=") => {}
            w => kept.push(w),
        }
    }
    kept
}

/// The lines a `sed -n` or `head` that reads a pipe prints: None for another command, Some(None)
/// for a script kit cannot read; `sed -n 'A,Bp;Cp'`, `head -N`, `head -n N`, `--lines=N`.
fn ranges(words: &[String]) -> Option<Option<Vec<(usize, usize)>>> {
    let start = shell::program_at(words)?;
    let (program, _) = shell::program(words)?;
    let args = &words[start + 1..];
    let number = |w: &str| w.parse::<usize>().ok().filter(|n| *n > 0);
    match program.as_str() {
        "sed" if args.iter().any(|w| w == "-n") => {
            let scripts = args.iter().filter(|w| *w != "-n").collect::<Vec<_>>();
            let [script] = scripts[..] else { return Some(None) };
            // GNU sed: `A,+N` prints A to A+N, and `A,B` with B before A prints A alone.
            let one = |part: &str| {
                let part = part.trim().strip_suffix('p')?;
                fn digits(w: &str) -> Option<&str> {
                    w.bytes().all(|b| b.is_ascii_digit()).then_some(w)
                }
                match part.split_once(',') {
                    Some((from, to)) => {
                        let from = number(digits(from)?)?;
                        let to = match to.strip_prefix('+') {
                            Some(count) => from.checked_add(digits(count)?.parse().ok()?)?,
                            None => number(digits(to)?)?.max(from),
                        };
                        Some((from, to))
                    }
                    None => number(digits(part)?).map(|line| (line, line)),
                }
            };
            Some(script.split(';').filter(|p| !p.trim().is_empty()).map(one).collect())
        }
        "head" => {
            let count = match args {
                [] => Some(10),
                [n] if n.starts_with("--lines=") => number(&n["--lines=".len()..]),
                [n] if n.starts_with("-n") => number(&n[2..]),
                [n] => n.strip_prefix('-').and_then(number),
                [flag, n] if flag == "-n" => number(n),
                _ => None,
            };
            Some(count.map(|n| vec![(1, n)]))
        }
        _ => None,
    }
}

/// The `kit code show` refs of `git [-C DIR] show REV:FILE` (`args` after `git`) for `lines`:
/// `REV:DIR/FILE:A-B`, a relative DIR from `cwd`, where the call runs; None when the call
/// names no one REV:FILE or a word has a `$`.
fn rev_range(args: &[String], lines: &[(usize, usize)], cwd: &Path) -> Option<Vec<String>> {
    let mut dir = None;
    let mut words = args.iter();
    while let Some(w) = words.next() {
        match w.as_str() {
            "-C" => dir = Some(words.next()?.as_str()),
            "-c" => {
                words.next();
            }
            "show" => break,
            _ => return None,
        }
    }
    let specs = words.filter(|w| !w.starts_with('-')).collect::<Vec<_>>();
    let [spec] = specs[..] else { return None };
    let (rev, file) =
        spec.split_once(':').filter(|(rev, file)| !rev.is_empty() && !file.is_empty())?;
    if [rev, file, dir.unwrap_or_default()].iter().any(|w| w.contains(['$', '`'])) {
        return None;
    }
    // git reads REV:FILE from the toplevel and REV:./FILE from the directory it runs in, as
    // kit code show does; under `-C DIR` those are DIR's toplevel and DIR.
    let relative = |path: &str| [".", ".."].contains(&path) || path.starts_with("./");
    let relative = |path: &str| relative(path) || path.starts_with("../");
    let file = match dir {
        Some(dir) if relative(file) => {
            let dir = dir.trim_end_matches('/');
            let anchored = relative(dir) || dir.starts_with('/') || dir.starts_with("~/");
            let dir = if anchored { dir.to_owned() } else { format!("./{dir}") };
            format!("{dir}/{}", file.strip_prefix("./").unwrap_or(file))
        }
        Some(dir) => {
            let dir = match (dir.strip_prefix("~/"), crate::project::home()) {
                (Some(rest), Ok(home)) => home.join(rest),
                _ => cwd.join(dir),
            };
            let top = crate::project::git(&dir, &["rev-parse", "--show-toplevel"])?;
            format!("{}/{file}", crate::docs::from_home(Path::new(&top)))
        }
        None => file.to_owned(),
    };
    Some(lines.iter().map(|(from, to)| word(&format!("{rev}:{file}:{from}-{to}"))).collect())
}

/// Whether a kit command's exit code carries its result.
fn exit_coded(args: &[&str]) -> bool {
    match (args.first().copied(), args.get(1).copied()) {
        (Some("task" | "dev"), Some("ls" | "list")) => false,
        (Some("test" | "run" | "replace" | "deploy" | "task" | "dev"), _) => true,
        (Some("pr"), Some("open" | "update" | "merge")) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(line: &str) -> Option<(&'static str, Mode)> {
        let found = classify(line, Path::new("/"), None);
        found.first().map(|found| (found.class, found.mode))
    }

    #[test]
    fn each_denied_class_is_denied() {
        let denied = [
            ("sleep 30", "sleep"),
            ("until curl -fs localhost:4321; do sleep 1; done", "sleep"),
            ("while sleep 1; do curl -sf http://x && break; done", "sleep"),
            ("until sleep 1 && curl -sf x; do :; done", "sleep"),
            ("tea api repos/o/r/pulls/5", "tea"),
            ("tea pulls create --title x", "tea"),
            ("pkill -f 'vite dev'", "pkill"),
            ("cargo test 2>&1 | tail -20", "piped-build"),
            ("kit test --changed | tail -5", "piped-kit"),
            ("kit run -- cargo test | tail -5", "piped-kit"),
        ];
        for (line, class) in denied {
            assert_eq!(mode(line), Some((class, Mode::Deny)), "{line}");
        }
        // A loop polling a run started in the background, in a subshell too, gets `kit run`.
        for line in [
            "cargo build > /tmp/b.log 2>&1 & while kill -0 $! 2>/dev/null; do sleep 5; done; tail -5 /tmp/b.log",
            "(cargo build > /tmp/b.log 2>&1) & while kill -0 $! 2>/dev/null; do sleep 5; done; tail -5 /tmp/b.log",
        ] {
            let found = classify(line, Path::new("/"), None);
            assert!(found[0].kit.contains("kit run --detach"), "{line}: {}", found[0].kit);
        }
        // What kit does not cover runs.
        for line in ["sleep 2", "tea releases ls", "tea api repos/o/r/releases", "pkill vite"] {
            assert_eq!(mode(line), None, "{line}");
        }
        // A help lookup piped anywhere passes.
        for line in ["kit replace --help 2>&1 | head -20", "kit test --help | grep -i fresh"] {
            assert_eq!(mode(line), None, "{line}");
        }
        // A script that writes another file than it reads has no `kit replace` form.
        let generate = "python3 -I - <<EOF\ns=open(\"index.html\").read()\nopen(\"picker.html\",\"w\").write(s.replace(\"<!--rows-->\",rows))\nEOF";
        assert_eq!(mode(generate), None);
        // One replacement written back is a `kit replace --old --new` hint, two are one
        // `kit replace --pairs` hint.
        let one = "python3 -c \"p='a.md';s=open(p).read();open(p,'w').write(s.replace('a','b'))\"";
        assert_eq!(mode(one), Some(("rewrite", Mode::Hint)));
        let pairs = "python3 -c \"p='a.md';s=open(p).read().replace('a','b');open(p,'w').write(s.replace('c','d'))\"";
        assert_eq!(mode(pairs), Some(("rewrite-many", Mode::Hint)));
        // Every class of gaps the hook keys on keeps its id there.
        let ids = [id::SLEEP, id::TEA_API, id::TEA, id::PKILL, id::REV_RANGE];
        for id in ids.into_iter().chain(HINTS.map(|(id, ..)| id)) {
            assert!(crate::sessions::gaps::has_id(id), "{id}");
        }
    }

    fn python(script: &str) -> String {
        format!("python3 -c {}", shell::quote(script))
    }

    #[test]
    fn a_write_back_is_rewrite_only_where_proven() {
        // The written path resolves to a read one or is written as the same expression.
        for script in [
            "import io; s = io.open('a.md', encoding='utf-8').read(); io.open('a.md', 'w').write(s.replace('x', 'y'))",
            "import codecs; s = codecs.open('a.md','r','utf-8').read(); codecs.open('a.md','w','utf-8').write(s.replace('x','y'))",
            "import sys; from pathlib import Path; src = Path(sys.argv[1]); s = src.read_text(); Path(sys.argv[1]).write_text(s.replace('x','y'))",
            "p = 'a.md'; s = open(p).read(); q = p; open(q,'w').write(s.replace('x','y'))",
        ] {
            assert_eq!(mode(&python(script)), Some(("rewrite", Mode::Hint)), "{script}");
        }
        // A write through a path kit cannot resolve that matches no read may be a write back.
        for script in [
            "import sys; t = open('tpl.html').read(); open(sys.argv[2],'w').write(t.replace('{{title}}', 'Home'))",
            "import os; t = open('tpl.html').read(); open(os.path.join('out','index.html'),'w').write(t.replace('{{title}}', 'Home'))",
            "import os; p = 'a.md'; s = open(p).read(); open(p + '.tmp','w').write(s.replace('x','y')); os.replace(p + '.tmp', p)",
        ] {
            assert_eq!(mode(&python(script)), Some(("rewrite-many", Mode::Hint)), "{script}");
        }
    }

    #[test]
    fn the_replaced_text_holds_no_signal_of_several_edits() {
        for script in [
            "p='a.md';s=open(p).read();open(p,'w').write(s.replace('while','until'))",
            "p='a.md';s=open(p).read();open(p,'w').write(s.replace('a','b'));print('done for x')",
            "p='a.md'; d=open(p,'rb').read(); open(p,'wb').write(d.replace(b'abc', b'xyz'))",
            "p='a.md'; s=open(p).read(); open(p,'wb').write(s.replace('abc','xyz').encode())",
            "import os; os.environ['LC_ALL'] = 'C'; p='a.md'; s=open(p).read(); open(p,'w').write(s.replace('a','b'))",
        ] {
            assert_eq!(mode(&python(script)), Some(("rewrite", Mode::Hint)), "{script}");
        }
        let node = "const fs=require('fs');const p='a.md';const s=fs.readFileSync(p,'utf8');fs.writeFileSync(p,s.replace('it\\'s','it is'))";
        let node = format!("node -e {}", shell::quote(node));
        assert_eq!(mode(&node), Some(("rewrite", Mode::Hint)), "{node}");
    }

    #[test]
    fn an_edit_with_no_old_new_form_is_hinted() {
        let node = "const fs=require('fs');const p='a.md';const re=/a/g;const s=fs.readFileSync(p,'utf8');fs.writeFileSync(p,s.replace(re,'b'))";
        let lines = [
            python(
                "import re; rx = re.compile('a+'); p='a.md'; s=open(p).read(); s = rx.sub('b', s); open(p,'w').write(s.replace('c','d'))",
            ),
            python(
                "p='a.md'; lines=open(p).readlines(); lines[3] = lines[3].replace('a','b'); open(p,'w').writelines(lines)",
            ),
            python(
                "p='a.md'; s=open(p).read(); open(p,'w').write(s.replace('a','b').rstrip() + '\\nnew line\\n')",
            ),
            python("p='a.md'; s=open(p).read(); open(p,'a').write(s.replace('a','b'))"),
            format!("node -e {}", shell::quote(node)),
        ];
        for line in lines {
            assert_eq!(mode(&line), Some(("rewrite-many", Mode::Hint)), "{line}");
        }
    }

    #[test]
    fn a_denied_class_runs_within_the_window() {
        let dir = std::env::temp_dir().join(format!("kit-hook-{}", std::process::id()));
        let input = |command: &str| {
            json!({
                "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Bash",
                "tool_input": { "command": command }
            })
            .to_string()
        };
        let denied = |command: &str, now: u64| {
            let answer = answer(&input(command), &dir, now);
            answer
                .is_some_and(|answer| answer["hookSpecificOutput"]["permissionDecision"] == "deny")
        };
        // Deny; inside the window an edited command of the class and the retry both run, and
        // a command of another class is still denied; after the window the class is denied.
        assert!(denied("sleep 30", 1000));
        assert!(!denied("sleep 40; ls", 1010));
        assert!(!denied("sleep 30", 1100));
        assert!(denied("pkill -f vite", 1100));
        assert!(denied("sleep 60", 1000 + WINDOW + 1));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The hook's lines of each kind, each with whether it is the tool's error.
    fn lines() -> [(String, bool); 5] {
        [
            ("kit hook [docs-range]: `kit docs show a.md:1-5` prints that range.".into(), false),
            (format!("{DENIED}kit hook [sleep]: `kit wait --port 4321` waits. {AGAIN}"), true),
            ("kit hook [sleep ran]: this command ran as it is. If the kit form …".into(), false),
            ("kit hook [docs-range again]: `kit docs show a.md:6-9` …".into(), false),
            (
                "kit hook [error]: kit hook failed on this command and let it run (panic …".into(),
                false,
            ),
        ]
    }

    #[test]
    fn every_line_of_the_hook_is_its_own() {
        for (text, denied) in lines() {
            assert!(own(&text, denied).is_some(), "{text}");
        }
        for text in ["other hook: kit hook [sleep]: x", "kit hooks [sleep]: x", "kit hookx"] {
            assert_eq!(own(text, false), None, "{text}");
        }
        assert_eq!(own("kit hook [sleep]: x", true), None);
    }

    #[test]
    fn only_denials_and_hints_count() {
        let counted = lines().map(|(text, denied)| counted(&text, denied).is_some());
        assert_eq!(counted, [true, true, false, false, false]);
    }

    #[test]
    fn a_panic_is_placed_without_a_home_folder() {
        assert_eq!(source_place("src/hook.rs", 12), "src/hook.rs:12");
        let registry = "/Users/someone/.cargo/registry/src/index-1/serde_json-1.0.1/src/de.rs";
        assert_eq!(source_place(registry, 3), "serde_json-1.0.1/src/de.rs:3");
        assert_eq!(
            source_place("/rustc/abc/library/core/src/str/mod.rs", 4),
            "core/src/str/mod.rs:4"
        );
        assert_eq!(source_place("/opt/x/build.rs", 5), "build.rs:5");
    }

    #[test]
    fn unreadable_input_passes() {
        // A directory of its own: making the state prunes old files in it.
        let dir = std::env::temp_dir().join(format!("kit-hook-input-{}", std::process::id()));
        assert_eq!(answer("not json", &dir, 0), None);
        assert_eq!(answer(r#"{"tool_name":"Bash","tool_input":{}}"#, &dir, 0), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
