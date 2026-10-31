//! `kit skill`: the text of the `kit` skill for agents, built into the binary, so the skill an
//! agent reads matches the kit it runs.

use anyhow::Result;
use serde::Serialize;

use crate::Ctx;
use crate::output::print_json;

/// What kit is, its output and exit codes, the hatch rule, and one line per command.
const TEXT: &str = include_str!("skill.md");

#[derive(Serialize)]
struct Skill {
    text: &'static str,
}

pub fn run(ctx: &Ctx) -> Result<()> {
    if ctx.json {
        return print_json(&Skill { text: TEXT });
    }
    print!("{TEXT}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::TEXT;

    /// Flags the text names once for every command.
    const SHARED: [&str; 6] = ["help", "version", "json", "project", "out", "timeout"];

    /// Whether `line` holds `word` with no letter, digit or `-` right after it, so `kit run`
    /// does not match `kit runs` and `--seek` does not match `--seek-to`.
    fn holds(line: &str, word: &str) -> bool {
        line.match_indices(word).any(|(at, _)| {
            let next = line[at + word.len()..].chars().next();
            !next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-')
        })
    }

    /// Each command `kit PATH` must be in the text, and each of its flags in a line of the text
    /// that names its top-level command, `lines`.
    fn walk(command: &clap::Command, path: &str, lines: &[&str], missing: &mut Vec<String>) {
        if !holds(TEXT, path) {
            missing.push(path.to_owned());
        }
        for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
            let Some(long) = arg.get_long().filter(|long| !SHARED.contains(long)) else {
                continue;
            };
            let flag = format!("--{long}");
            if !lines.iter().any(|line| holds(line, &flag)) {
                missing.push(format!("{path} {flag}"));
            }
        }
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            walk(sub, &format!("{path} {}", sub.get_name()), lines, missing);
        }
    }

    #[test]
    fn the_text_names_every_command_and_flag() {
        let cli = crate::Cli::command();
        let mut missing: Vec<String> = SHARED
            .iter()
            .filter(|long| !holds(TEXT, &format!("--{long}")))
            .map(|long| format!("--{long}"))
            .collect();
        for top in cli.get_subcommands().filter(|top| !top.is_hide_set()) {
            let path = format!("kit {}", top.get_name());
            let lines: Vec<&str> = TEXT.lines().filter(|line| holds(line, &path)).collect();
            walk(top, &path, &lines, &mut missing);
        }
        assert!(missing.is_empty(), "src/skill.md lacks:\n{}", missing.join("\n"));
    }
}
