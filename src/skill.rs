//! `kit skill`: the text of the `kit` skill for agents, built into the binary, so the skill an
//! agent reads matches the kit it runs.

use anyhow::Result;
use serde::Serialize;

use crate::output::print_json;

/// What kit is, its output and exit codes, the hatch rule, and one line per command.
const TEXT: &str = include_str!("skill.md");

#[derive(Serialize)]
struct Skill {
    text: &'static str,
}

/// Prints the text; it needs no project, so it runs before kit looks for one.
pub fn run(json: bool) -> Result<()> {
    if json {
        return print_json(&Skill { text: TEXT });
    }
    print!("{TEXT}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use clap::CommandFactory;

    use super::TEXT;

    /// Flags the text names once for every command.
    const SHARED: [&str; 6] = ["help", "version", "json", "project", "out", "timeout"];

    /// Every session that loads the skill reads all of it.
    const MOST_BYTES: usize = 16_000;

    /// Each visible command path, `kit pr merge`, with its long flags but the shared ones; a
    /// group such as `kit pr` only when it runs without a subcommand, as `kit deploy` does, or
    /// has flags of its own.
    fn commands(command: &clap::Command, path: &str, all: &mut BTreeMap<String, Vec<String>>) {
        let flags: Vec<String> = command
            .get_arguments()
            .filter(|arg| !arg.is_hide_set())
            .filter_map(|arg| arg.get_long())
            .filter(|long| !SHARED.contains(long))
            .map(|long| format!("--{long}"))
            .collect();
        let runs = !command.has_subcommands() || !command.is_subcommand_required_set();
        if runs || !flags.is_empty() {
            all.insert(path.to_owned(), flags);
        }
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            commands(sub, &format!("{path} {}", sub.get_name()), all);
        }
    }

    /// The command path that `span` starts with, the longest of `all`, followed by a space or
    /// nothing: `kit site check` for `kit site check URL --live https://SITE`.
    fn path_of<'a>(span: &str, all: &'a BTreeMap<String, Vec<String>>) -> Option<&'a str> {
        let starts = |path: &&String| {
            span.strip_prefix(path.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        };
        all.keys().filter(starts).max_by_key(|path| path.len()).map(String::as_str)
    }

    /// The `--flag` words of `span`, without a value after `=` or `[`.
    fn flags(span: &str) -> impl Iterator<Item = &str> {
        span.match_indices("--").filter_map(move |(at, _)| {
            let before = span[..at].chars().next_back();
            if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-') {
                return None;
            }
            let rest = &span[at + 2..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
            let word = &span[at..at + 2 + end.unwrap_or(rest.len())];
            (word.len() > 2).then_some(word)
        })
    }

    /// The code spans of `text`, the odd parts between backticks.
    fn spans(text: &str) -> impl Iterator<Item = &str> {
        text.split('`').skip(1).step_by(2)
    }

    /// The part of `line` before its first colon outside a code span, which names what the rest
    /// of the line describes; the whole line when it has none.
    fn head(line: &str) -> &str {
        let mut at = 0;
        for (index, part) in line.split('`').enumerate() {
            if let Some(colon) = part.find(':').filter(|_| index % 2 == 0) {
                return &line[..at + colon];
            }
            at += part.len() + 1;
        }
        line
    }

    /// The flags the list items of the text document for each command. A code span that
    /// starts with a command and goes on, such as `kit img slice FILE... --height 2400`,
    /// documents that command. An item without such a span documents the flags of its head for
    /// each command the head names, alone, as in `` `--clock ISO` on `kit shot` and `kit probe`: ``, or as a sibling
    /// after a subcommand, as in `` `kit film render`, `stills` and `sound` take `--param` ``.
    fn documented(all: &BTreeMap<String, Vec<String>>) -> BTreeMap<&str, BTreeSet<&'static str>> {
        let mut found: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for line in TEXT.lines() {
            // Only a list item documents, so a mention in prose, as the header's
            // `kit issue file --repo toolkit …`, does not stand in for the command's own item.
            let Some(item) = line.trim_start().strip_prefix("- ") else { continue };
            let mut usage = false;
            for span in spans(item) {
                if let Some(path) = path_of(span, all).filter(|path| path.len() < span.len()) {
                    usage = true;
                    found.entry(path).or_default().extend(flags(span));
                }
            }
            if usage {
                continue;
            }
            let mut named = Vec::new();
            let mut loose = Vec::new();
            let mut group: Option<&str> = None;
            for span in spans(head(item)) {
                if let Some(path) = path_of(span, all) {
                    named.push(path);
                    // `kit` is no group: `test` after `kit shot` is not `kit test`.
                    group = path.rsplit_once(' ').map(|(group, _)| group).filter(|g| *g != "kit");
                } else if span.starts_with("--") {
                    loose.extend(flags(span));
                } else if let Some(group) = group {
                    let sibling = all.get_key_value(&format!("{group} {span}"));
                    named.extend(sibling.map(|(path, _)| path.as_str()));
                }
            }
            for path in named {
                found.entry(path).or_default().extend(loose.iter().copied());
            }
        }
        found
    }

    #[test]
    fn the_text_names_every_command_and_flag() {
        // The spans are read line by line, so none may wrap; a fence, which the text has no use
        // for, reads as wrapping too.
        let odd = TEXT.lines().find(|line| line.matches('`').count() % 2 == 1);
        assert!(odd.is_none(), "a code span wraps, or a fence starts, in: {odd:?}");
        let mut all = BTreeMap::new();
        for top in crate::Cli::command().get_subcommands().filter(|top| !top.is_hide_set()) {
            commands(top, &format!("kit {}", top.get_name()), &mut all);
        }
        let documented = documented(&all);
        let mut missing: Vec<String> = SHARED
            .iter()
            .map(|long| format!("--{long}"))
            .filter(|flag| !flags(TEXT).any(|word| word == flag.as_str()))
            .collect();
        for (path, wanted) in &all {
            let Some(found) = documented.get(path.as_str()) else {
                missing.push(path.clone());
                continue;
            };
            let lacking = wanted.iter().filter(|flag| !found.contains(flag.as_str()));
            missing.extend(lacking.map(|flag| format!("{path} {flag}")));
        }
        assert!(missing.is_empty(), "src/skill.md lacks:\n{}", missing.join("\n"));
        assert!(TEXT.len() < MOST_BYTES, "src/skill.md has {} bytes", TEXT.len());
    }
}
