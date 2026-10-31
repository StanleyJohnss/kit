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
    /// group such as `kit pr` only when it has flags of its own.
    fn commands(command: &clap::Command, path: &str, all: &mut BTreeMap<String, Vec<String>>) {
        let flags: Vec<String> = command
            .get_arguments()
            .filter(|arg| !arg.is_hide_set())
            .filter_map(|arg| arg.get_long())
            .filter(|long| !SHARED.contains(long))
            .map(|long| format!("--{long}"))
            .collect();
        if !command.has_subcommands() || !flags.is_empty() {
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

    /// The flags the text documents for each command. A code span that starts with a command
    /// and goes on, such as `kit img slice FILE... --height 2400`, documents that command, and
    /// the line's spans that start with a flag document the commands of such spans in it. A
    /// line without such a span documents its flags for each command it names alone, such as
    /// `` `--clock ISO` on `kit shot` and `kit probe` ``, or as a sibling after one, such as
    /// `` `kit film render`, `stills` and `sound` take `--param` ``.
    fn documented(all: &BTreeMap<String, Vec<String>>) -> BTreeMap<&str, BTreeSet<&'static str>> {
        let mut found: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for line in TEXT.lines() {
            let spans: Vec<&str> = line.split('`').skip(1).step_by(2).collect();
            let mut usage = Vec::new();
            let mut named = Vec::new();
            let mut loose = Vec::new();
            let mut group: Option<&str> = None;
            for span in &spans {
                match path_of(span, all) {
                    Some(path) if path.len() == span.len() => {
                        named.push(path);
                        group = path.rsplit_once(' ').map(|(group, _)| group);
                    }
                    Some(path) => {
                        usage.push(path);
                        found.entry(path).or_default().extend(flags(span));
                    }
                    None if span.starts_with("--") => loose.extend(flags(span)),
                    None => {
                        let sibling = group.map(|group| format!("{group} {span}"));
                        if let Some(path) = sibling.and_then(|path| all.get_key_value(&path)) {
                            named.push(path.0.as_str());
                        }
                    }
                }
            }
            let owners = if usage.is_empty() { named } else { usage };
            for path in owners {
                found.entry(path).or_default().extend(loose.iter().copied());
            }
        }
        found
    }

    #[test]
    fn the_text_names_every_command_and_flag() {
        // The spans are read line by line, so none may wrap.
        let odd = TEXT.lines().find(|line| line.matches('`').count() % 2 == 1);
        assert!(odd.is_none(), "a code span wraps after: {odd:?}");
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
