//! `kit docs check`: keeps the docs addressable. It reports relative links whose file or
//! heading is missing, `[[docs.rule]]`s that name no section or match no file, and, when
//! `[docs]` sets them, files and sections' own text over their size limits.

use std::sync::LazyLock;

use anyhow::{Result, anyhow};
use percent_encoding::percent_decode_str;
use regex::Regex;
use serde::Serialize;

use super::refs::{self, Library};
use super::{Common, Doc, Docs, LIMIT, Loc, MaxFile, Place, closest, is_markdown, size};
use crate::Ctx;
use crate::markdown;
use crate::output::{print_json, usage};

#[derive(clap::Args)]
pub struct CheckArgs {
    /// Check the docs as they are in this commit, such as origin/main.
    #[arg(long, value_name = "REF")]
    at: Option<String>,
}

#[derive(Serialize)]
struct Problem {
    /// `PATH:LINE`.
    at: String,
    problem: String,
}

#[derive(Serialize)]
struct CheckReport {
    files: usize,
    links: usize,
    problems: Vec<Problem>,
}

/// A link target that leaves the repository: a scheme such as `https:` or `mailto:`, or `//`.
static EXTERNAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[A-Za-z][A-Za-z0-9+.-]*:|//)").expect("valid regex"));

pub fn run(ctx: &Ctx, args: CheckArgs) -> Result<()> {
    let docs = Docs::new(ctx, &Common { at: args.at, max_bytes: LIMIT })?;
    let mut library = Library::default();
    let files = library.everything(&docs)?;
    let mut problems: Vec<Problem> = Vec::new();
    let mut links = 0;
    for &file in &files {
        for (offset, target) in markdown::links(&library.docs[file].text) {
            if EXTERNAL.is_match(&target) {
                continue;
            }
            links += 1;
            let at =
                format!("{}:{}", library.docs[file].path, line_of(&library.docs[file], offset));
            if let Some(problem) = link(&docs, &mut library, file, &target)? {
                problems.push(Problem { at, problem });
            }
        }
    }
    if let Some(project) = &ctx.project {
        let config = &project.config.docs;
        let toml = project.config_path.as_ref().and_then(|path| std::fs::read_to_string(path).ok());
        let toml = toml.unwrap_or_default();
        let place = |needle: &str, after: usize| {
            let quoted = [format!("\"{needle}\""), format!("'{needle}'")];
            let found = toml
                .lines()
                .enumerate()
                .skip(after)
                .find(|(_, line)| quoted.iter().any(|quoted| line.contains(quoted.as_str())));
            found.map_or(after.max(1), |(index, _)| index + 1)
        };
        let repo = docs.all_files()?;
        for rule in &config.rule {
            let line = place(&rule.section, 0);
            if let Err(error) = refs::resolve(&docs, &mut library, &rule.section) {
                let problem = format!("[[docs.rule]] section {error:#}");
                problems.push(Problem { at: format!("kit.toml:{line}"), problem });
            }
            for mask in &rule.paths {
                let at = format!("kit.toml:{}", place(mask, line - 1));
                match crate::test::glob_set(std::slice::from_ref(mask)) {
                    Ok(set) if repo.iter().any(|file| set.is_match(file)) => {}
                    Ok(_) => {
                        let problem = format!("[[docs.rule]] paths '{mask}' matches no file");
                        problems.push(Problem { at, problem });
                    }
                    Err(error) => {
                        let problem = format!("[[docs.rule]] paths '{mask}': {error}");
                        problems.push(Problem { at, problem });
                    }
                }
            }
        }
        for &file in &files {
            let doc = &library.docs[file];
            if let Some(max) = max_file(config.max_file.as_ref(), &doc.path)?
                && doc.text.len() as u64 > max
            {
                let problem = format!("{}, over [docs] max_file {max}", size(doc.text.len()));
                problems.push(Problem { at: format!("{}:1", doc.path), problem });
            }
            let Some(max) = config.max_section else { continue };
            for heading in &doc.headings {
                let own = heading.own_end - heading.start;
                if own as u64 > max {
                    let problem = format!(
                        "{} {} of own text before any subheading, over [docs] max_section {max}",
                        Doc::name(heading),
                        size(own)
                    );
                    problems
                        .push(Problem { at: format!("{}:{}", doc.path, heading.line), problem });
                }
            }
        }
    }
    let count = problems.len();
    if !ctx.json {
        for problem in &problems {
            println!("{}: {}", problem.at, problem.problem);
        }
    }
    let plural = |n: usize, one: &str, many: &str| {
        if n == 1 { format!("{n} {one}") } else { format!("{n} {many}") }
    };
    let summary = format!(
        "{} in {} and {}",
        plural(count, "problem", "problems"),
        plural(files.len(), "file", "files"),
        plural(links, "relative link", "relative links")
    );
    if ctx.json {
        print_json(&CheckReport { files: files.len(), links, problems })?;
    } else {
        println!("{summary}");
    }
    match count {
        0 => Ok(()),
        _ => Err(anyhow!("the docs have problems")),
    }
}

/// What is wrong with the relative link `target` in the doc `file`, if anything: a file that
/// does not exist, a path above the repository, or an anchor no heading of a Markdown file has
/// in Gitea. Links into excluded paths are not followed.
fn link(docs: &Docs, library: &mut Library, file: usize, target: &str) -> Result<Option<String>> {
    let (path, anchor) = target.split_once('#').unwrap_or((target, ""));
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let path = percent_decode_str(path).decode_utf8_lossy();
    let doc_path = library.docs[file].path.clone();
    let rel = match (path.is_empty(), path.strip_prefix('/')) {
        (true, _) => Some(doc_path.clone()),
        (false, Some(from_root)) => normalize("", from_root),
        (false, None) => {
            let dir = doc_path.rsplit_once('/').map_or("", |(dir, _)| dir);
            normalize(dir, &path)
        }
    };
    let Some(rel) = rel else {
        return Ok(Some(format!("{target}: points above the project")));
    };
    if docs.exclude.is_match(&rel) {
        return Ok(None);
    }
    let loc = Loc::Rel(rel.clone());
    let place = if rel.is_empty() { Some(Place::Folder(loc.clone())) } else { docs.exists(&loc)? };
    let Some(place) = place else {
        return Ok(Some(format!("{target}: no such file {rel}")));
    };
    if anchor.is_empty() || !is_markdown(&rel) || matches!(place, Place::Folder(_)) {
        return Ok(None);
    }
    let anchor = percent_decode_str(anchor).decode_utf8_lossy().to_lowercase();
    let anchor = anchor.strip_prefix("user-content-").unwrap_or(&anchor).to_owned();
    let index = library.load(docs, &loc)?;
    let doc = &library.docs[index];
    if doc.headings.iter().any(|heading| heading.anchor.to_lowercase() == anchor) {
        return Ok(None);
    }
    if let Some(repeat) = doc.headings.iter().find(|heading| heading.slug == anchor) {
        return Ok(Some(format!(
            "{target}: Gitea gives the repeated heading '{}' no anchor of its own; #{} opens the first",
            repeat.title, repeat.anchor
        )));
    }
    let anchors: Vec<&str> = doc.headings.iter().map(|heading| heading.anchor.as_str()).collect();
    let near: Vec<String> =
        closest(&anchor, anchors.into_iter(), 2).into_iter().map(|a| format!("#{a}")).collect();
    Ok(Some(format!("{target}: no heading #{anchor} in {rel}{}", super::among(&near))))
}

/// `path` from the folder `dir`, both relative to the project root, with `.` and `..` folded;
/// None when it climbs above the root.
fn normalize(dir: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The line of `doc` that holds the byte `offset`.
fn line_of(doc: &Doc, offset: usize) -> usize {
    doc.text[..offset].matches('\n').count() + 1
}

/// The `max_file` limit of the doc at `path`: the number, or the value of the first glob of
/// the table that matches.
fn max_file(limits: Option<&MaxFile>, path: &str) -> Result<Option<u64>> {
    match limits {
        None => Ok(None),
        Some(MaxFile::All(max)) => Ok(Some(*max)),
        Some(MaxFile::By(table)) => {
            for (glob, value) in table {
                let set = crate::test::glob_set(std::slice::from_ref(glob))
                    .map_err(|error| usage(format!("[docs] max_file '{glob}': {error}")))?;
                if set.is_match(path) {
                    let max = value.as_integer().filter(|max| *max >= 0);
                    let max = max.ok_or_else(|| {
                        usage(format!("[docs] max_file '{glob}': not a number of bytes"))
                    })?;
                    return Ok(Some(max as u64));
                }
            }
            Ok(None)
        }
    }
}
