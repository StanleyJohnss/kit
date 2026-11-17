/// kit's `eprintln!`, which shadows std's in every module declared below: it also keeps the
/// line for the journal of kit's failed calls (journal.rs), and does not panic when stderr is
/// gone.
macro_rules! eprintln {
    () => {
        $crate::journal::eprint(::std::format_args!(""))
    };
    ($($arg:tt)*) => {
        $crate::journal::eprint(::std::format_args!($($arg)*))
    };
}

/// kit's own repository in Gitea, as a literal for `concat!`.
macro_rules! kit_repo {
    () => {
        "owner/toolkit"
    };
}

mod body;
mod browser;
mod capture;
mod checks;
mod code;
mod css;
mod db;
mod deploy;
mod detach;
mod dev;
mod docs;
mod doctor;
mod field;
mod film;
mod gallery;
mod gitea;
mod img;
mod init;
mod issue;
mod journal;
mod json;
mod listen;
mod markdown;
mod merge;
mod origin;
mod output;
mod page;
mod pr;
mod probe;
mod process;
mod project;
mod render;
mod replace;
mod run;
mod serve;
mod sessions;
mod shell;
mod shot;
mod site;
mod skill;
mod slot;
mod slots;
mod soundtrack;
mod ssh;
mod task;
mod test;
mod tools;
mod transcripts;
mod usage;
mod views;
mod wait;
mod webkit;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;
use clap::{CommandFactory, Parser, Subcommand};

use crate::project::{Project, absolute};

/// kit's version and the commit it was built from, marked when the sources differed from it
/// (build.rs).
pub const VERSION: &str = env!("KIT_VERSION");
/// That commit's full SHA, or empty for a build outside git.
pub const COMMIT: &str = env!("KIT_COMMIT");
/// Whether the sources differed from the commit.
pub const DIRTY: bool = !env!("KIT_DIRTY").is_empty();

#[derive(Parser)]
#[command(name = "kit", version = VERSION, about = "Development tools for Claude and Codex agents")]
struct Cli {
    /// Find the project from DIR instead of the current directory, or from the project NAME, a
    /// folder of ~/dev or ~/Documents/Codex; `kit sessions` also takes the name of a project
    /// with no folder.
    #[arg(long, global = true, value_name = "DIR|NAME")]
    project: Option<PathBuf>,
    /// Print the results as JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Print only this field of the JSON as text, a string raw: `body`, `checks[0].name`,
    /// `items[].id` (`[]` for every element); repeat it for `PATH: value` lines. Implies --json.
    #[arg(long, global = true, value_name = "PATH")]
    field: Vec<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant, reason = "parsed once per run")]
enum Command {
    /// Show the browsers, ffmpeg, tea, git, psql and docker kit finds, the project and the output
    /// directory.
    Doctor,
    /// Print the kit skill for agents: what kit is, its output and exit codes, and one line per
    /// command; with NAME, that command's sheet of subcommands and flags.
    Skill {
        /// A command's name, such as shot or pr, or steps for the grammar of steps files.
        name: Option<String>,
    },
    /// Screenshot a URL or a local HTML file at one or more widths and color schemes.
    Shot(shot::Args),
    /// Measure a page's layout at several widths: overflow, clipped text, wrapping buttons.
    Probe(probe::Args),
    /// Image operations: info, crop, zoom, slice, diff, convert and sheet.
    #[command(subcommand)]
    Img(img::Command),
    /// Put images, SVG or HTML fragments on one page as options to pick from.
    Gallery(gallery::Args),
    /// Render an HTML or SVG template to PNG, JPEG or WebP: link previews, email images, icons.
    Render(render::Args),
    /// Start, stop and list the project's dev servers, one free port per worktree.
    #[command(subcommand)]
    Dev(dev::Command),
    /// Wait until a URL answers, a port accepts connections, a file appears or a process exits.
    Wait(wait::Args),
    /// Show the machine's load and memory, and who holds kit's slots and the project's locks.
    Slots,
    /// Lease a free loopback port to a server kit does not start, and print it.
    Port(slots::PortArgs),
    /// Gitea pull requests: open, update, show and merge.
    #[command(subcommand)]
    Pr(pr::Command),
    /// Video from an HTML scene: render it or take stills; look at, probe and encode an MP4.
    #[command(subcommand)]
    Film(film::Command),
    /// Tasks in worktrees of their own: start one, sync it with origin, land it after its PR
    /// merged.
    #[command(subcommand)]
    Task(task::Command),
    /// Start a project: a folder in ~/dev, a Gitea repository as its origin, a first commit and
    /// its line in the launchers' list.
    Init(init::Args),
    /// Run a script on a host over ssh, read a journal, container log, file, directory or the
    /// disks there, or copy files to it.
    #[command(subcommand)]
    Ssh(ssh::Command),
    /// Run read-only SQL with psql, locally, in a docker container or on a host; throwaway
    /// PostgreSQL bases in docker.
    #[command(subcommand)]
    Db(db::Command),
    /// Site checks: every page's response, errors, sideways overflow and text; a status sweep
    /// over URLs.
    Site(site::Group),
    /// Gitea issues: show, comment, edit, close, open and file.
    #[command(subcommand)]
    Issue(issue::Command),
    /// Run a program, a build or a test suite, save its whole output and print the first and
    /// last lines.
    Run(run::Args),
    /// Run the test stages from kit.toml that a change touches, or all of them.
    Test(test::Args),
    /// Publish HEAD to the host in kit.toml as a new release, or roll back or list releases.
    Deploy(deploy::Args),
    /// Run the shared Chromium until it stands idle; the browser commands start it.
    #[command(name = "browser-keeper", hide = true)]
    BrowserKeeper(browser::KeeperArgs),
    /// Replace text, a regular expression or a Markdown section in files, all or nothing.
    Replace(replace::Args),
    /// Search and count the transcripts of Claude Code and Codex.
    #[command(subcommand)]
    Sessions(sessions::Command),
    /// Print values, the shape or the key differences of JSON and TOML: a file, stdin or
    /// REV:PATH.
    Json(json::Args),
    /// Find and print sections of the project's Markdown docs, by the anchors Gitea gives them.
    #[command(subcommand)]
    Docs(docs::Command),
    /// Print numbered line ranges of source files, at a revision or in another checkout.
    #[command(subcommand)]
    Code(code::Command),
    /// Not a command: steps files run through `kit shot URL --steps FILE`.
    #[command(hide = true, disable_help_flag = true)]
    Steps {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    /// Not a command: steps files run through `kit shot URL --steps FILE`.
    #[command(name = "shot-steps", hide = true, disable_help_flag = true)]
    ShotSteps {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    /// Not a command: the silent stub of the removed `kit hook` (see `old_hook`).
    #[command(hide = true, disable_help_flag = true)]
    Hook {
        #[arg(num_args = 0.., allow_hyphen_values = true, trailing_var_arg = true)]
        rest: Vec<String>,
    },
}

/// What every command gets: the output mode and the project around the starting directory.
pub struct Ctx {
    pub json: bool,
    pub project: Option<Project>,
    /// The directory the project was looked for from: the current one, or what `--project` named.
    pub start: PathBuf,
}

fn main() -> ExitCode {
    detach::adopt();
    quiet_broken_pipe();
    match std::panic::catch_unwind(kit_main) {
        Ok(code) => code,
        Err(_) if STDOUT_GONE.load(Ordering::Relaxed) => {
            // The reader of stdout went away (`kit … | head`): the destructors have run on the
            // way out, so end as grep and cat do, by SIGPIPE, unblocked first in case an
            // inherited mask blocks it. The status is the shell's for that death, should the
            // signal still not end kit.
            unsafe {
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, libc::SIGPIPE);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::raise(libc::SIGPIPE);
            }
            ExitCode::from(141)
        }
        Err(panic) => {
            // A crash is the call most worth filing with `kit issue file --last`.
            if let Some(written) = journal::finish(101) {
                output::report(output::Report::Bug, &written);
            }
            std::panic::resume_unwind(panic)
        }
    }
}

/// `kit hook`, dropped with no replacement. Claude Code sessions started while it was their
/// PreToolUse hook on Bash still call it until they restart, and a hook that exits 2 blocks the
/// call; so it takes any arguments, reads its input, prints and writes nothing and exits 0,
/// right after clap parses the call, before kit looks at the project or kit.toml or starts the
/// journal. Delete it after 2026-12-01 (#384).
fn old_hook() -> ExitCode {
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    ExitCode::SUCCESS
}

/// Set when `println!` panicked because stdout's reader is gone.
static STDOUT_GONE: AtomicBool = AtomicBool::new(false);

/// Rust ignores SIGPIPE, so `println!` into a closed pipe panics with EPIPE. On the main thread
/// that panic unwinds silently instead of printing a backtrace notice, and `main` ends by
/// SIGPIPE; another thread's still prints, since only `main` acts on it. The match is on std's
/// message, the only place the error kind shows.
fn quiet_broken_pipe() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info.payload_as_str().unwrap_or_default();
        let epipe = format!("(os error {})", libc::EPIPE);
        let main = std::thread::current().name() == Some("main");
        if main && message.starts_with("failed printing to stdout") && message.ends_with(&epipe) {
            STDOUT_GONE.store(true, Ordering::Relaxed);
            return;
        }
        journal::keep(&info.to_string());
        // A wait's check that panicked is reported in one line by the wait itself.
        if std::thread::current().name() == Some(dev::CHECKER) {
            return;
        }
        default(info)
    }));
}

/// A call clap refused that is in a form agents type for another, parsed again in that form:
/// `kit docs REF…` as `kit docs show REF…`, and `kit replace FILE OLD NEW` or `OLD NEW PATH…`
/// with --old and --new (see `replace::positional`), and `kit probe --scheme TARGET` or
/// `--contrast TARGET` as `--scheme=dark TARGET` or `--contrast=body TARGET`; or the usage
/// error that gives the command to type. Clap's error stands when the call is in neither form, and the rewritten call's
/// error when clap refuses that too.
fn reform(error: clap::Error) -> Result<Cli, Refused> {
    match rewrite(&error) {
        None => Err(Refused::Clap(error)),
        Some(Err(problem)) => Err(Refused::Usage(problem)),
        Some(Ok(args)) => Cli::try_parse_from(args).map_err(Refused::Clap),
    }
}

/// Why `reform` leaves a call refused: clap's error, or kit's usage error.
enum Refused {
    Clap(clap::Error),
    Usage(anyhow::Error),
}

/// kit's arguments rewritten into the form `reform` parses, or the usage error that gives the
/// command to type; None when the call is in no form it knows.
fn rewrite(error: &clap::Error) -> Option<anyhow::Result<Vec<String>>> {
    use clap::error::ErrorKind;
    let args = std::env::args_os().map(|arg| arg.into_string().ok());
    let mut args = args.collect::<Option<Vec<String>>>()?;
    let (at, sheet) = skill::command_at(args.iter().map(OsString::from))?;
    match (sheet, error.kind()) {
        ("docs", ErrorKind::InvalidSubcommand) => {
            let word = args.get(at + 1)?;
            let reference = word.contains(['#', '/', ':']) || word.ends_with(".md");
            if !reference {
                return None;
            }
            args.insert(at + 1, "show".to_owned());
        }
        // A bare --scheme or --contrast took the target for its value.
        ("probe", ErrorKind::InvalidValue | ErrorKind::MissingRequiredArgument) => {
            let (flag, explicit) = match error.kind() {
                ErrorKind::InvalidValue => ("--scheme", "--scheme=dark"),
                _ => ("--contrast", "--contrast=body"),
            };
            let tail = &mut args[at + 1..];
            let end = tail.iter().position(|word| word == "--").unwrap_or(tail.len());
            let bare = (0..end.saturating_sub(1))
                .filter(|&i| tail[i] == flag && page::looks_like_target(&tail[i + 1]))
                .collect::<Vec<_>>();
            if bare.is_empty() {
                return None;
            }
            for i in bare {
                tail[i] = explicit.to_owned();
            }
        }
        ("replace", ErrorKind::MissingRequiredArgument) => {
            let tail = match replace::positional(&subcommand(sheet)?, &args[at + 1..])? {
                Ok(tail) => tail,
                Err(problem) => return Some(Err(problem)),
            };
            args.truncate(at + 1);
            args.extend(tail);
        }
        ("test", ErrorKind::MissingRequiredArgument | ErrorKind::UnknownArgument) => {
            use clap::error::{ContextKind, ContextValue};
            let invalid = match error.get(ContextKind::InvalidArg) {
                Some(ContextValue::String(invalid)) => Some(invalid.as_str()),
                _ => None,
            };
            let unknown = error.kind() == ErrorKind::UnknownArgument;
            if unknown && invalid.is_none_or(|invalid| invalid.starts_with('-')) {
                return None;
            }
            let tail = match test::mistake(&subcommand(sheet)?, args.get(at + 1..)?, unknown)? {
                Ok(tail) => tail,
                Err(problem) => return Some(Err(problem)),
            };
            // Only a command that parses is worth suggesting; else clap's error stands.
            let mut call = args[..=at].to_vec();
            call.extend(tail.iter().cloned());
            Cli::try_parse_from(call).ok()?;
            let tail = tail.iter().map(|arg| shell::word(arg)).collect::<Vec<_>>();
            let tail = tail.join(" ");
            return Some(Err(output::usage(format!(
                "kit test takes stages after --stage: kit test {tail}"
            ))));
        }
        ("wait", ErrorKind::UnknownArgument) => {
            let forms = wait::ready_form(&subcommand(sheet)?, args.get(at + 1..)?)?;
            let mut lines = Vec::new();
            for (command, what) in &forms {
                let mut call = args[..=at].to_vec();
                call.extend(command.iter().cloned());
                if Cli::try_parse_from(call).is_err() {
                    continue;
                }
                let words = args[1..=at].iter().chain(command).map(|arg| shell::word(arg));
                let words = words.collect::<Vec<_>>().join(" ");
                lines.push((format!("kit {words}"), *what));
            }
            // Each command stands alone on its line, so it copies whole.
            let lines = match lines.as_slice() {
                [] => return None,
                [(one, _)] => format!(" {one}"),
                _ => lines.iter().map(|(line, what)| format!("\n  {what}:\n  {line}")).collect(),
            };
            return Some(Err(output::usage(format!(
                "kit wait takes what it waits for as a flag:{lines}"
            ))));
        }
        _ => return None,
    }
    Some(Ok(args))
}

/// The subcommand `name` of kit's CLI, with the global flags it takes.
fn subcommand(name: &str) -> Option<clap::Command> {
    let mut cli = Cli::command();
    cli.build();
    cli.find_subcommand(name).cloned()
}

/// The places in `tail`, the words after a command's name, of the plain words: neither a flag
/// nor a flag's value by `command`'s arguments, up to a `--`.
fn plain_words(command: &clap::Command, tail: &[String]) -> Vec<usize> {
    let valued = |flag: &str| {
        let short = flag.chars().nth(1).filter(|_| flag.len() == 2 && !flag.starts_with("--"));
        let long = flag.strip_prefix("--").filter(|long| !long.contains('='));
        command.get_arguments().any(|arg| {
            let named = long.is_some_and(|long| arg.get_long() == Some(long))
                || short.is_some_and(|short| arg.get_short() == Some(short));
            named && arg.get_action().takes_values()
        })
    };
    let mut plain = Vec::new();
    let mut words = tail.iter().enumerate();
    while let Some((at, word)) = words.next() {
        if word == "--" {
            break;
        }
        if !word.starts_with('-') {
            plain.push(at);
        } else if valued(word) {
            words.next();
        }
    }
    plain
}

/// Ends a call clap refused. One that names a subcommand or argument kit does not have, which
/// may be a gap in kit, goes into the journal with clap's error and ends with the command that
/// files it, unless clap suggests a similar name, the likelier typo; `kit issue file` itself
/// and a call kit cannot place in a project stay out.
fn refused(error: clap::Error, sheet: Option<&str>) -> ExitCode {
    use clap::error::{ContextKind, ErrorKind};
    let guessed = matches!(error.kind(), ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument);
    let rendered = error.render().to_string();
    let suggested = error.get(ContextKind::SuggestedArg).is_some()
        || error.get(ContextKind::SuggestedSubcommand).is_some()
        || rendered.contains("tip: a similar");
    let args: Vec<OsString> = std::env::args_os().collect();
    let filing = skill::command_at(args.iter().cloned())
        .is_some_and(|(at, name)| name == "issue" && args.get(at + 1).is_some_and(|w| w == "file"));
    if guessed && !filing {
        journal::start(refused_project(&args).as_ref());
        journal::keep(&rendered);
    }
    let code = error.exit_code();
    let exit = output::clap_exit(error, sheet);
    if let Some(written) = (guessed && !filing).then(|| journal::finish(code)).flatten()
        && !suggested
    {
        output::report(output::Report::Lacking, &written);
    }
    exit
}

/// The project of a call clap refused: around `--project DIR` or the current directory, with a
/// kit.toml kit can read. A `--project` that names no directory places the call nowhere.
fn refused_project(args: &[OsString]) -> Option<Project> {
    let mut words = args.iter().skip(1).take_while(|word| *word != "--");
    let mut named = None;
    while let Some(word) = words.next() {
        if word == "--project" {
            named = Some(PathBuf::from(words.next()?));
        } else if let Some(dir) = word.to_str().and_then(|word| word.strip_prefix("--project=")) {
            named = Some(PathBuf::from(dir));
        }
    }
    let cwd = std::env::current_dir().ok()?;
    let start = match named {
        Some(dir) if !cwd.join(&dir).is_dir() => return None,
        Some(dir) => absolute(&cwd.join(dir)),
        None => cwd,
    };
    Project::find(&start).filter(|project| project.config_error.is_none())
}

fn kit_main() -> ExitCode {
    // A usage error about the arguments, clap's or a command's, ends with a pointer to the
    // command's sheet; one about the project or kit.toml does not.
    let sheet = skill::command_of(std::env::args_os());
    let mut cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => match reform(error) {
            Ok(cli) => cli,
            Err(Refused::Usage(problem)) => return output::exit(Err(problem), sheet),
            Err(Refused::Clap(error)) => return refused(error, sheet),
        },
    };
    if let Command::Hook { .. } = cli.command {
        return old_hook();
    }
    // --field picks from the JSON, so the command prints JSON and print_json narrows it.
    if !cli.field.is_empty() {
        if let Err(error) = output::set_fields(&cli.field) {
            return output::exit(Err(error), sheet);
        }
        cli.json = true;
    }
    // The steps hint and the steps sheet need no project, and a broken kit.toml around the
    // directory must not stop them; they leave no journal entry either.
    if let Some(result) = steps_help(&cli) {
        return output::exit(result, sheet);
    }
    let ctx = Ctx::new(&cli);
    // The journal feeds kit issue file --last, so that call stays out of it; the keepers are not
    // calls of an agent's.
    if !matches!(
        cli.command,
        Command::Issue(issue::Command::File(_))
            | Command::BrowserKeeper(_)
            | Command::Dev(dev::Command::Keep(_))
    ) {
        journal::start(ctx.as_ref().ok().and_then(|ctx| ctx.project.as_ref()));
    }
    let result = ctx.and_then(|ctx| match cli.command {
        Command::Doctor => doctor::run(&ctx),
        Command::Skill { name } => skill::run(ctx.json, name.as_deref()),
        Command::Shot(args) => shot::run(&ctx, args),
        Command::Probe(args) => probe::run(&ctx, args),
        Command::Img(command) => img::run(&ctx, command),
        Command::Gallery(args) => gallery::run(&ctx, args),
        Command::Render(args) => render::run(&ctx, args),
        Command::Dev(command) => dev::run(&ctx, command),
        Command::Wait(args) => wait::run(&ctx, args),
        Command::Slots => slots::run(&ctx),
        Command::Port(args) => slots::port(&ctx, args),
        Command::Pr(command) => pr::run(&ctx, command),
        Command::Film(command) => film::run(&ctx, command),
        Command::Task(command) => task::run(&ctx, command),
        Command::Init(args) => init::run(&ctx, args),
        Command::Ssh(command) => ssh::run(&ctx, command),
        Command::Db(command) => db::run(&ctx, command),
        Command::Site(command) => site::run(&ctx, command),
        Command::Issue(command) => issue::run(&ctx, command),
        Command::Run(args) => run::run(&ctx, args),
        Command::Test(args) => test::run(&ctx, args),
        Command::Deploy(args) => deploy::run(&ctx, args),
        Command::BrowserKeeper(args) => browser::keep(args),
        Command::Replace(args) => replace::run(&ctx, args),
        Command::Sessions(command) => sessions::run(&ctx, command, cli.project.as_deref()),
        Command::Docs(command) => docs::run(&ctx, command),
        Command::Code(command) => code::run(&ctx, command),
        Command::Json(args) => json::run(&ctx, args),
        Command::Steps { .. } | Command::ShotSteps { .. } | Command::Hook { .. } => {
            unreachable!("answered above")
        }
    });
    output::exit(output::check_fields(result), sheet)
}

/// The answer to `kit steps`, `kit shot-steps` and `--help-steps` on `shot` and `site`, if the
/// call is one of them.
fn steps_help(cli: &Cli) -> Option<anyhow::Result<()>> {
    match &cli.command {
        Command::Steps { .. } | Command::ShotSteps { .. } => Some(Err(shot::not_a_steps_command())),
        Command::Shot(args) if args.help.help_steps => Some(skill::run(cli.json, Some("steps"))),
        Command::Site(group) => match group.wants_steps_help() {
            Ok(true) => Some(skill::run(cli.json, Some("steps"))),
            Ok(false) => None,
            Err(error) => Some(Err(error)),
        },
        _ => None,
    }
}

impl Ctx {
    fn new(cli: &Cli) -> anyhow::Result<Ctx> {
        // The keepers and the skill text need no project, and a broken kit.toml around the
        // directory, or a --project that names none, must not stop them.
        let keeper =
            matches!(cli.command, Command::BrowserKeeper(_) | Command::Dev(dev::Command::Keep(_)));
        if keeper || matches!(cli.command, Command::Skill { .. }) {
            return Ok(Ctx { json: cli.json, project: None, start: PathBuf::new() });
        }
        let cwd = std::env::current_dir().context("reading the current directory")?;
        let start = match &cli.project {
            // kit sessions also takes a project's name.
            Some(dir) if !dir.is_dir() && matches!(cli.command, Command::Sessions(_)) => cwd,
            // Another command takes a name too: a folder of ~/dev or ~/Documents/Codex.
            Some(dir) if !dir.is_dir() => match dir.to_str() {
                Some(name) => project::named_dir(name)?,
                None => {
                    return Err(output::usage_project(format!(
                        "--project {}: not a directory",
                        dir.display()
                    )));
                }
            },
            Some(dir) => absolute(&cwd.join(dir)),
            None => cwd,
        };
        // The static server needs no project either, and a broken kit.toml must not stop it.
        if matches!(cli.command, Command::Dev(dev::Command::Serve(_))) {
            return Ok(Ctx { json: cli.json, project: None, start });
        }
        let project = Project::find(&start);
        // Doctor reports a broken kit.toml itself, and kit sessions does not read it. The other
        // commands that never read it warn, so a stray kit.toml in a folder does not stop them;
        // those that read it stop on it.
        if let Some((path, error)) = project.as_ref().and_then(|project| {
            Some((project.config_path.as_ref()?, project.config_error.as_ref()?))
        }) {
            match cli.command {
                Command::Doctor | Command::Sessions(_) => {}
                Command::Pr(_)
                | Command::Issue(_)
                | Command::Init(_)
                | Command::Replace(_)
                | Command::Json(_)
                | Command::Img(_)
                | Command::Gallery(_)
                | Command::Run(_)
                | Command::Ssh(_)
                | Command::Wait(_)
                | Command::Dev(dev::Command::Stop { .. } | dev::Command::Ls { .. })
                | Command::Film(_) => {
                    eprintln!("kit: warning: {}: {error}; not read here", path.display());
                }
                _ => return Err(output::usage_project(format!("{}: {error}", path.display()))),
            }
        }
        Ok(Ctx { json: cli.json, project, start })
    }
}
