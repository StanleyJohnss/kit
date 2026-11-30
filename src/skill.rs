//! `kit skill`: the text of the `kit` skill for agents, built into the binary, so the skill an
//! agent reads matches the kit it runs. The core says what kit is and names each command; a
//! sheet per command holds its subcommands, flags and the mistakes agents make.

use std::ffi::OsString;

use anyhow::Result;
use serde::Serialize;

use crate::output::{print_json, usage};

/// What kit is, its output and exit codes, the hatch rule, and one line per command.
const CORE: &str = include_str!("skill.md");

/// The sheets, by the top-level command's name as typed, and `steps` for the grammar of
/// `kit shot --steps` files.
const SHEETS: &[(&str, &str)] = &[
    ("code", include_str!("skill/code.md")),
    ("db", include_str!("skill/db.md")),
    ("deploy", include_str!("skill/deploy.md")),
    ("dev", include_str!("skill/dev.md")),
    ("docs", include_str!("skill/docs.md")),
    ("doctor", include_str!("skill/doctor.md")),
    ("film", include_str!("skill/film.md")),
    ("gallery", include_str!("skill/gallery.md")),
    ("img", include_str!("skill/img.md")),
    ("init", include_str!("skill/init.md")),
    ("issue", include_str!("skill/issue.md")),
    ("json", include_str!("skill/json.md")),
    ("port", include_str!("skill/port.md")),
    ("pr", include_str!("skill/pr.md")),
    ("probe", include_str!("skill/probe.md")),
    ("render", include_str!("skill/render.md")),
    ("replace", include_str!("skill/replace.md")),
    ("run", include_str!("skill/run.md")),
    ("sessions", include_str!("skill/sessions.md")),
    ("shot", include_str!("skill/shot.md")),
    ("site", include_str!("skill/site.md")),
    ("skill", include_str!("skill/skill.md")),
    ("slots", include_str!("skill/slots.md")),
    ("ssh", include_str!("skill/ssh.md")),
    ("steps", include_str!("skill/steps.md")),
    ("task", include_str!("skill/task.md")),
    ("test", include_str!("skill/test.md")),
    ("wait", include_str!("skill/wait.md")),
];

#[derive(Serialize)]
struct Core {
    text: String,
}

/// The core's line that says where to file what a hatch covered, with `--repo REPORTS`.
const FILING: &str = "File what it covered with `kit issue file --repo REPORTS ";

/// The core as printed: the filing line names the machine settings' `[reports] repo`, and
/// without one it is left out, so kit names no tracker of its own.
fn core() -> String {
    let repo = crate::machine::reports_repo();
    let mut text = String::with_capacity(CORE.len());
    for line in CORE.split_inclusive('\n') {
        match (line.starts_with(FILING), repo) {
            (false, _) => text.push_str(line),
            (true, Some(repo)) => text.push_str(&line.replacen("REPORTS", repo, 1)),
            (true, None) => {}
        }
    }
    text
}

#[derive(Serialize)]
struct Sheet<'a> {
    name: &'a str,
    text: &'static str,
}

/// The name and text of the sheet called `name`: a top-level command, or `steps`.
fn entry(name: &str) -> Option<(&'static str, &'static str)> {
    SHEETS.iter().find(|(sheet, _)| *sheet == name).copied()
}

/// The sheet called `name`: a top-level command, or `steps`.
pub fn sheet(name: &str) -> Option<&'static str> {
    entry(name).map(|(_, text)| text)
}

/// How many sheets there are.
pub const COUNT: usize = SHEETS.len();

/// The place of the sheet called `name` among `names`.
pub fn index(name: &str) -> Option<usize> {
    SHEETS.iter().position(|(sheet, _)| *sheet == name)
}

/// The names of the sheets.
pub fn names() -> Vec<&'static str> {
    SHEETS.iter().map(|(name, _)| *name).collect()
}

/// The sheet of the top-level command in kit's arguments, the first word that is neither a
/// flag nor the value of `--project`; None when that word names no sheet or there is none.
pub fn command_of(args: impl IntoIterator<Item = OsString>) -> Option<&'static str> {
    command_at(args).map(|(_, name)| name)
}

/// That word's place among the arguments, and its sheet, as `command_of` finds them.
pub fn command_at(args: impl IntoIterator<Item = OsString>) -> Option<(usize, &'static str)> {
    let mut args = args.into_iter().enumerate().skip(1);
    while let Some((at, arg)) = args.next() {
        let arg = arg.to_str()?;
        if arg == "--project" {
            args.next();
        } else if !arg.starts_with('-') {
            return entry(arg).map(|(name, _)| (at, name));
        }
    }
    None
}

/// Prints the core, or the sheet `name`; it needs no project, so it runs before kit looks for
/// one.
pub fn run(json: bool, name: Option<&str>) -> Result<()> {
    let Some(name) = name else {
        let text = core();
        if json {
            return print_json(&Core { text });
        }
        print!("{text}");
        return Ok(());
    };
    // The usage error's pointer lists the sheets.
    let Some(text) = sheet(name) else {
        return Err(usage(format!("no sheet {name}")));
    };
    if json {
        return print_json(&Sheet { name, text });
    }
    print!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use clap::CommandFactory;

    use super::{CORE, SHEETS};

    /// Flags the text names once for every command.
    const SHARED: [&str; 7] = ["help", "version", "json", "field", "project", "out", "timeout"];

    // Every session that loads the skill reads all of the core, and the sheets of the commands
    // it uses. The caps sit a little above the sizes, so that growth is a choice made here.

    /// The cap on the core's bytes.
    const CORE_BYTES: usize = 6_000;
    /// The cap on a command sheet's bytes.
    const SHEET_BYTES: usize = 7_000;
    /// The cap on the steps sheet's bytes.
    const STEPS_BYTES: usize = 8_500;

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

    /// The flags the list items of `text` document for each command. A code span that
    /// starts with a command and goes on, such as `kit img slice FILE... --height 2400`,
    /// documents that command. An item without such a span documents the flags of its head for
    /// each command the head names, alone, as in `` `--clock ISO` on `kit shot` and `kit probe`: ``, or as a sibling
    /// after a subcommand, as in `` `kit film render`, `stills` and `sound` take `--param` ``.
    fn documented<'a, 't>(
        text: &'t str,
        all: &'a BTreeMap<String, Vec<String>>,
    ) -> BTreeMap<&'a str, BTreeSet<&'t str>> {
        let mut found: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for line in text.lines() {
            // Only a list item documents, so a mention in prose, as the header's
            // `kit issue file --repo REPORTS …`, does not stand in for the command's own item.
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

    /// The flags whose item is copied into the sheet of each command its head names. Other
    /// items that name several commands, as `--jobs` and `--auth` do, differ on purpose.
    const COPIED: [&str; 3] = ["--wait-for", "--clock", "--engine"];

    /// The item of a `COPIED` flag stands word for word in the sheet of each command its head
    /// names, `kit shot`, `kit probe` and `kit site check` for `--clock`.
    #[test]
    fn copied_items_stay_equal() {
        let mut wrong = Vec::new();
        let mut seen = BTreeSet::new();
        for (name, text) in SHEETS {
            for line in text.lines() {
                let line = line.trim_start();
                let Some(item) = line.strip_prefix("- ") else { continue };
                let first = spans(item).next().and_then(|span| flags(span).next());
                let Some(flag) = first.filter(|flag| COPIED.contains(flag)) else { continue };
                seen.insert(flag);
                let tops = spans(head(item)).filter_map(|span| span.strip_prefix("kit "));
                for top in tops.filter_map(|rest| rest.split(' ').next()) {
                    let sheet = super::sheet(top).unwrap_or_default();
                    if !sheet.lines().any(|other| other.trim_start() == line) {
                        wrong.push(format!("src/skill/{top}.md lacks {name}.md's {flag} item"));
                    }
                }
            }
        }
        assert_eq!(seen.len(), COPIED.len(), "an item of {COPIED:?} is gone");
        assert!(wrong.is_empty(), "copies differ:\n{}", wrong.join("\n"));
    }

    #[test]
    fn the_core_and_sheets_name_every_command_and_flag() {
        let mut missing = Vec::new();
        let texts = SHEETS.iter().map(|(name, text)| (format!("src/skill/{name}.md"), *text));
        for (file, text) in [("src/skill.md".to_owned(), CORE)].into_iter().chain(texts) {
            // The spans are read line by line, so none may wrap; a fence, which the text has
            // no use for, reads as wrapping too.
            let odd = text.lines().find(|line| line.matches('`').count() % 2 == 1);
            assert!(odd.is_none(), "{file}: a code span wraps, or a fence starts, in: {odd:?}");
            let most = match file.as_str() {
                "src/skill.md" => CORE_BYTES,
                "src/skill/steps.md" => STEPS_BYTES,
                _ => SHEET_BYTES,
            };
            assert!(text.len() < most, "{file} has {} bytes of at most {most}", text.len());
        }
        for long in SHARED {
            let flag = format!("--{long}");
            if !flags(CORE).any(|word| word == flag) {
                missing.push(format!("{flag} in src/skill.md"));
            }
        }
        let cli = crate::Cli::command();
        let tops: Vec<&clap::Command> =
            cli.get_subcommands().filter(|top| !top.is_hide_set()).collect();
        for (name, _) in SHEETS.iter().filter(|(name, _)| *name != "steps") {
            if !tops.iter().any(|top| top.get_name() == *name) {
                missing.push(format!("a visible command for src/skill/{name}.md"));
            }
        }
        for top in tops {
            let name = top.get_name();
            let Some(sheet) = super::sheet(name) else {
                missing.push(format!("src/skill/{name}.md"));
                continue;
            };
            let mut all = BTreeMap::new();
            commands(top, &format!("kit {name}"), &mut all);
            // The core's line is a summary: the sheet names every subcommand and flag itself.
            let documented = documented(sheet, &all);
            for (path, wanted) in &all {
                let Some(found) = documented.get(path.as_str()) else {
                    missing.push(format!("{path} in src/skill/{name}.md"));
                    continue;
                };
                let lacking = wanted.iter().filter(|flag| !found.contains(flag.as_str()));
                missing.extend(lacking.map(|flag| format!("{path} {flag} in src/skill/{name}.md")));
            }
        }
        assert!(missing.is_empty(), "the skill text lacks:\n{}", missing.join("\n"));
    }
}
