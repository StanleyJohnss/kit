mod doctor;
mod output;
mod project;
mod tools;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::project::Project;

#[derive(Parser)]
#[command(name = "kit", version, about = "Development tools for Claude and Codex agents")]
struct Cli {
    /// Find the project from DIR instead of the current directory.
    #[arg(long, global = true, value_name = "DIR")]
    project: Option<PathBuf>,
    /// Print the results as JSON.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show the browser, ffmpeg, tea and git kit finds, the project and the output directory.
    Doctor,
}

/// What every command gets: the output mode and the project around the starting directory.
pub struct Ctx {
    pub json: bool,
    pub project: Option<Project>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = Ctx::new(&cli).and_then(|ctx| match cli.command {
        Command::Doctor => doctor::run(&ctx),
    });
    output::exit(result)
}

impl Ctx {
    fn new(cli: &Cli) -> anyhow::Result<Ctx> {
        let start = match &cli.project {
            Some(dir) if !dir.is_dir() => {
                return Err(output::usage(format!("--project {}: not a directory", dir.display())));
            }
            Some(dir) => dir.clone(),
            None => std::env::current_dir()?,
        };
        // An absolute start keeps the root absolute and lets the kit.toml walk pass `..`.
        let start = std::fs::canonicalize(&start)?;
        Ok(Ctx { json: cli.json, project: Project::find(&start)? })
    }
}
