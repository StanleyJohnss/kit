//! `kit hook`: Claude Code's PreToolUse hook on Bash. It reads the hook's JSON on stdin, finds
//! manual work with the classifier of `kit sessions gaps` and answers with the kit form: a
//! denial where that form saves turns or a wrong result, a one-line hint where it only helps. It
//! never allows a call, so the decisions of other hooks stand, and any error lets the call run.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ctx;
use crate::output::print_json;
use crate::project::{Project, state_dir};
use crate::sessions::gaps::Classifier;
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

/// The classes and their default modes.
const CLASSES: [(&str, Mode); 15] = [
    ("sleep", Mode::Deny),
    ("tea", Mode::Deny),
    ("pkill", Mode::Deny),
    ("piped-build", Mode::Deny),
    ("piped-kit", Mode::Deny),
    ("rewrite", Mode::Deny),
    ("docs-range", Mode::Hint),
    ("in-place", Mode::Hint),
    ("worktree", Mode::Hint),
    ("worktree-status", Mode::Hint),
    ("image", Mode::Hint),
    ("ffmpeg", Mode::Hint),
    ("ssh", Mode::Hint),
    ("transcripts", Mode::Hint),
    ("kit-head", Mode::Hint),
];

/// The hint classes of `kit sessions gaps`, by its class names, and their kit forms.
const HINTS: [(&str, &str, &str); 8] = [
    ("sed -n A,Bp on Markdown", "docs-range", ""),
    (
        "sed -i, perl -i",
        "in-place",
        "`kit replace FILE --old TEXT --new TEXT` edits all or nothing and needs no Read (multi-line: `--old-file`, `--new-file`, `--pairs F.toml`)",
    ),
    ("git worktree add|remove", "worktree", ""),
    ("git -C worktrees/ status", "worktree-status", "`kit task ls` reads every task worktree"),
    (
        "convert, magick, sips",
        "image",
        "`kit img convert|crop|zoom|sheet|info FILE...` does this in kit, no ImageMagick",
    ),
    (
        "ffmpeg, ffprobe",
        "ffmpeg",
        "`kit film probe MP4`, `kit film look MP4 --at T` and `kit film web MP4 --profile 16x9` cover probes, frames and encodes",
    ),
    (
        "ssh",
        "ssh",
        "`kit ssh read ALIAS --unit U | --file PATH | --ls PATH | --ps` reads a host, `kit ssh run ALIAS -- PROGRAM ARGS` runs there",
    ),
    (
        "transcript readers",
        "transcripts",
        "`kit sessions grep TEXT` and `kit sessions show SESSION` read transcripts without a parser",
    ),
];

/// A class a command line falls in, its mode and the kit form.
#[derive(Serialize)]
struct Found {
    class: &'static str,
    mode: Mode,
    kit: String,
}

/// `kit hook --check COMMAND`: the classes and the decision, under the project's `[hook]`.
pub fn check(ctx: &Ctx, line: &str) -> Result<()> {
    let config = ctx.project.as_ref().map(|project| &project.config.hook);
    for name in config.into_iter().flat_map(|config| config.keys()) {
        if !CLASSES.iter().any(|(class, _)| class == name) {
            eprintln!("kit: warning: [hook] {name}: no such class");
        }
    }
    let found = with_modes(classify(line, &Classifier::new()), config);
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

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Deny => "deny",
        Mode::Hint => "hint",
        Mode::Off => "off",
    }
}

/// The hook itself: reads the JSON on stdin and prints a denial, a hint or nothing. It exits 0
/// on any error or panic, so the call runs.
pub fn serve() -> ExitCode {
    if std::io::stdin().is_terminal() {
        eprintln!(
            "kit hook reads a PreToolUse hook's JSON on stdin; try kit hook --check 'COMMAND'"
        );
        return ExitCode::from(2);
    }
    let mut input = String::new();
    if std::io::stdin().take(4 << 20).read_to_string(&mut input).is_err() {
        return ExitCode::SUCCESS;
    }
    let Ok(dir) = state_dir() else { return ExitCode::SUCCESS };
    let dir = dir.join("hook");
    if let Ok(Some(answer)) = std::panic::catch_unwind(|| answer(&input, &dir)) {
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{answer}");
    }
    ExitCode::SUCCESS
}

/// The hook's answer to its input, None to stay silent.
fn answer(input: &str, dir: &Path) -> Option<Value> {
    let input: Value = serde_json::from_str(input).ok()?;
    if input["hook_event_name"] != "PreToolUse" || input["tool_name"] != "Bash" {
        return None;
    }
    let line = input["tool_input"]["command"].as_str()?;
    let found = classify(line, &Classifier::new());
    if found.is_empty() {
        return None;
    }
    let project = input["cwd"].as_str().and_then(|cwd| Project::find(Path::new(cwd)));
    let found = with_modes(found, project.as_ref().map(|project| &project.config.hook));
    let state = State::open(dir, input["session_id"].as_str()?, input["agent_id"].as_str())?;
    let denied = found.iter().filter(|found| found.mode == Mode::Deny);
    let reasons = denied.map(|found| found.kit.as_str()).collect::<Vec<_>>();
    let mut output = json!({ "hookEventName": "PreToolUse" });
    if !reasons.is_empty() {
        // The same command again after a denial runs: a computed edit or a wrong class costs
        // one turn.
        let mark = format!("deny {:016x}", hashed(line.trim()));
        if !state.add(&mark) {
            return None;
        }
        let reason = format!(
            "kit hook: {} Repeat the command unchanged to run it anyway.",
            reasons.join(" ")
        );
        output["permissionDecision"] = json!("deny");
        output["permissionDecisionReason"] = json!(reason);
    } else {
        // A hint once per class and session.
        let hints = found.iter().filter(|found| state.add(&format!("hint {}", found.class)));
        let hints = hints.map(|found| found.kit.as_str()).collect::<Vec<_>>();
        if hints.is_empty() {
            return None;
        }
        output["additionalContext"] = json!(format!("kit hook: {}", hints.join(" ")));
    }
    Some(json!({ "hookSpecificOutput": output }))
}

/// The modes `[hook]` sets, the classes it turns off left out.
fn with_modes(found: Vec<Found>, config: Option<&HookConfig>) -> Vec<Found> {
    let mut found = found;
    for found in &mut found {
        if let Some(mode) = config.and_then(|config| config.get(found.class)) {
            found.mode = *mode;
        }
    }
    found.retain(|found| found.mode != Mode::Off);
    found
}

fn hashed(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// What the hook told one agent of a session: a line per denied command and per hinted class,
/// in `hook/` of kit's state directory. Files a few days old go when a new session starts.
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
        if self.lines.lines().any(|line| line == mark) {
            return false;
        }
        let file = OpenOptions::new().create(true).append(true).open(&self.path);
        file.and_then(|mut file| writeln!(file, "{mark}")).is_ok()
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

/// The classes of a command line, each once, with their default modes.
fn classify(line: &str, classifier: &Classifier) -> Vec<Found> {
    let commands = shell::split(line);
    let mut found: Vec<Found> = Vec::new();
    let mut add = |class: &'static str, kit: String| {
        if found.iter().all(|found| found.class != class) {
            let mode = CLASSES.iter().find(|(name, _)| *name == class).map_or(Mode::Off, |c| c.1);
            found.push(Found { class, mode, kit });
        }
    };
    let looped = commands.iter().any(|c| keyword(c, &["while", "until", "for"]));
    let mut fed: Option<&str> = None;
    for (at, command) in commands.iter().enumerate() {
        fed = if command.heredoc { Some(&command.body) } else { fed.filter(|_| command.piped) };
        if classifier.rewrites(command, fed) {
            add(
                "rewrite",
                "`kit replace FILE --old TEXT --new TEXT` reads, replaces and writes back all or nothing, with no Read first (multi-line text: `--old-file F`, `--new-file F` or `--pairs F.toml`).".to_owned(),
            );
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
        let has = |name: &str| classes.contains(&name);
        if has("sleep") && (looped || seconds(args) > 2.0) {
            add("sleep", sleep_form(&commands, at, looped));
        }
        if (has("tea api") || has("tea pulls|pr|issues|issue|comment"))
            && let Some(kit) = tea(sub.as_deref(), args)
        {
            add("tea", format!("kit has this Gitea operation: `{kit}`."));
        }
        if has("pkill") && full(args) {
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
            if exit_coded(&args) && into(&["tail", "head", "grep"]) {
                add(
                    "piped-kit",
                    format!(
                        "the output of `kit {}` is already short, and the pipe hides its exit code: run it without the pipe.",
                        args.iter().take(2).copied().collect::<Vec<_>>().join(" ")
                    ),
                );
            } else if !exit_coded(&args) && into(&["tail", "head"]) {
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
    }
    found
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

/// Whether a command starts with one of `words`, the shell's keywords.
fn keyword(command: &Simple, words: &[&str]) -> bool {
    command.words.first().is_some_and(|first| words.contains(&first.as_str()))
}

/// The `kit wait` form for a sleep: by the loop's condition, or by what runs after the sleep.
fn sleep_form(commands: &[Simple], at: usize, looped: bool) -> String {
    let lead = "a blind `sleep` costs turns and the harness may block it; wait for the condition:";
    // The check: the loop's condition with its pipe, or the command after the sleep.
    let first = if looped {
        commands.iter().position(|c| keyword(c, &["while", "until"]))
    } else {
        Some(at + 1)
    };
    let check = match first.filter(|first| *first < commands.len()) {
        Some(first) => {
            let pipe = commands[first + 1..].iter().take_while(|c| c.piped).count();
            &commands[first..=first + pipe]
        }
        None => &[],
    };
    let ends_true = check.first().is_none_or(|c| {
        let negated = c.words.get(1).is_some_and(|w| w == "!");
        !looped || (c.words.first().is_some_and(|w| w == "until") != negated)
    });
    let named = check.first().filter(|_| check.len() == 1 || !looped);
    let form = named.and_then(|c| wait_for(&c.words, ends_true)).or_else(|| {
        // A loop's condition kit cannot name: `--until` runs it as it is.
        let (program, _) = shell::program(&check.first()?.words)?;
        if !looped || matches!(program.as_str(), "true" | "false" | ":") {
            return None;
        }
        let plain = |w: &str| {
            w.chars().all(|c| c.is_ascii_alphanumeric() || "_./:=@%+,-[]!{}$".contains(c))
        };
        let mut parts = Vec::new();
        for command in check {
            let start = shell::program_at(&command.words)?;
            let words = command.words[start..].iter();
            let words = words.map(|w| if plain(w) { w.clone() } else { word(w) });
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
            format!("kit wait --url {} --timeout 60", word(url))
        }
        ("grep", true) if plain.len() >= 2 => format!(
            "kit wait --file {} --contains {} --timeout 60",
            word(plain[plain.len() - 1]),
            word(plain[0])
        ),
        ("cat" | "tail" | "grep", true) => {
            format!("kit wait --file {} --quiet 5 --timeout 60", word(plain.last()?))
        }
        ("test" | "[" | "[[", true) if flag("-f") || flag("-e") || flag("-s") => {
            let nonempty = if flag("-s") { " --nonempty" } else { "" };
            format!("kit wait --file {}{nonempty} --timeout 60", word(plain.first()?))
        }
        ("pgrep", false) => format!("kit wait --gone {} --timeout 60", word(plain.last()?)),
        ("kill", false) if flag("-0") => {
            format!("kit wait --pid {} --timeout 60", word(plain.last()?))
        }
        _ => return None,
    };
    Some(kit)
}

/// The kit form of a tea call, None for one kit has no operation for (releases, reviews).
fn tea(sub: Option<&str>, args: &[String]) -> Option<String> {
    let op = args.get(1).map(String::as_str).filter(|w| !w.starts_with('-'));
    let number = |w: &str| w.trim_start_matches('#').parse::<u64>().is_ok();
    let n = args.iter().skip(2).find(|w| number(w)).map_or("N", String::as_str);
    let pr = matches!(sub?, "pulls" | "pr");
    let kit = match (sub?, op) {
        ("api", _) => return api(&args[1..]),
        ("comment", _) => format!("kit issue comment {} --body-file F", op.unwrap_or("N")),
        (_, None | Some("ls" | "list")) if pr => "kit pr ls --state open".into(),
        (_, Some(w)) if pr && number(w) => format!("kit pr show {w} --comments"),
        (_, Some("create" | "c")) if pr => "kit pr open --body-file F --title T".into(),
        (_, Some("edit" | "e")) if pr => format!("kit pr update {n} --body-file F"),
        (_, Some("close")) if pr => format!("kit pr close {n}"),
        (_, Some("merge" | "m")) if pr => format!("kit pr merge {n} --head FULLSHA"),
        ("issues" | "issue", None | Some("ls" | "list")) => "kit issue ls".into(),
        ("issues" | "issue", Some(w)) if number(w) => format!("kit issue show {w} --comments"),
        ("issues" | "issue", Some("create" | "c")) => {
            "kit issue new --title T --body-file F".into()
        }
        ("issues" | "issue", Some("edit" | "e")) => format!("kit issue edit {n} --body-file F"),
        ("issues" | "issue", Some("close")) => format!("kit issue close {n}"),
        _ => return None,
    };
    Some(kit)
}

/// The kit form of `tea api`'s endpoint and method, for the pulls and issues kit covers.
fn api(args: &[String]) -> Option<String> {
    let (mut method, mut body, mut path) = (None, false, None);
    let mut words = args.iter();
    while let Some(w) = words.next() {
        match w.as_str() {
            "-X" | "--method" => method = words.next().map(|m| m.to_uppercase()),
            "-f" | "-F" | "-d" | "--field" | "--Field" | "--data" => {
                body = true;
                words.next();
            }
            "-H" | "--header" | "-o" | "--output" | "-r" | "--repo" | "-l" | "--login" => {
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
    let at = parts.iter().position(|part| matches!(*part, "pulls" | "issues"))?;
    let pr = parts[at] == "pulls";
    let noun = if pr { "pr" } else { "issue" };
    let kit = match (method.as_str(), &parts[at + 1..]) {
        ("GET", []) => format!("kit {noun} ls"),
        ("POST", []) if pr => "kit pr open --body-file F --title T".into(),
        ("POST", []) => "kit issue new --title T --body-file F".into(),
        ("GET", [n]) => format!("kit {noun} show {n}"),
        ("PATCH", [n]) if pr => format!("kit pr update {n} --body-file F` or `kit pr close {n}"),
        ("PATCH", [n]) => format!("kit issue edit {n} --body-file F` or `kit issue close {n}"),
        ("GET", [n, "comments"]) => format!("kit {noun} show {n} --comments"),
        ("POST", [n, "comments"]) => format!("kit {noun} comment {n} --body-file F"),
        ("PATCH", ["comments", id]) => format!("kit issue comment N --edit {id} --body-file F"),
        ("POST", [n, "merge"]) if pr => format!("kit pr merge {n} --head FULLSHA"),
        _ => return None,
    };
    Some(kit)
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

/// Whether a kit command's exit code carries its result.
fn exit_coded(args: &[&str]) -> bool {
    match (args.first().copied(), args.get(1).copied()) {
        (Some("task" | "dev"), Some("ls" | "list")) => false,
        (Some("test" | "replace" | "deploy" | "task" | "dev"), _) => true,
        (Some("pr"), Some("open" | "update" | "merge")) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(line: &str) -> Option<(&'static str, Mode)> {
        let found = classify(line, &Classifier::new());
        found.first().map(|found| (found.class, found.mode))
    }

    #[test]
    fn each_denied_class_is_denied() {
        let denied = [
            ("sleep 30", "sleep"),
            ("until curl -fs localhost:4321; do sleep 1; done", "sleep"),
            ("tea api repos/o/r/pulls/5", "tea"),
            ("tea pulls create --title x", "tea"),
            ("pkill -f 'vite dev'", "pkill"),
            ("cargo test 2>&1 | tail -20", "piped-build"),
            ("kit test --changed | tail -5", "piped-kit"),
            (
                "python3 -c \"p='a.md';s=open(p).read();open(p,'w').write(s.replace('a','b'))\"",
                "rewrite",
            ),
        ];
        for (line, class) in denied {
            assert_eq!(mode(line), Some((class, Mode::Deny)), "{line}");
        }
        // What kit does not cover runs.
        for line in ["sleep 2", "tea releases ls", "tea api repos/o/r/releases", "pkill vite"] {
            assert_eq!(mode(line), None, "{line}");
        }
    }

    #[test]
    fn a_repeat_after_a_denial_runs() {
        let dir = std::env::temp_dir().join(format!("kit-hook-{}", std::process::id()));
        let input = json!({
            "session_id": "s1", "hook_event_name": "PreToolUse", "tool_name": "Bash",
            "tool_input": { "command": "sleep 30" }
        })
        .to_string();
        let first = answer(&input, &dir).expect("a denial");
        assert_eq!(first["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(answer(&input, &dir), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_input_passes() {
        let dir = std::env::temp_dir();
        assert_eq!(answer("not json", &dir), None);
        assert_eq!(answer(r#"{"tool_name":"Bash","tool_input":{}}"#, &dir), None);
    }
}
