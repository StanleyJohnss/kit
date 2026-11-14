//! `kit docs for`: the doc sections `[[docs.rule]]` ties to changed files or named paths, to
//! read before writing the code rather than meet in review.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use super::refs::{self, Library, Target};
use super::{Common, Docs, Rule, show, size};
use crate::Ctx;
use crate::output::{print_json, usage};
use crate::project::absolute;

#[derive(clap::Args)]
#[command(group(clap::ArgGroup::new("files").required(true).args(["changed", "paths"])))]
pub struct ForArgs {
    /// The files `kit test --changed` takes: changed since the merge base with origin's default
    /// branch, uncommitted and untracked ones included.
    #[arg(long)]
    changed: bool,
    /// Compare with REF instead of origin's default branch.
    #[arg(long, value_name = "REF", requires = "changed")]
    base: Option<String>,
    /// Files, existing or not, instead of the changed ones.
    #[arg(value_name = "PATH", conflicts_with = "changed")]
    paths: Vec<String>,
    /// Also print the sections' text.
    #[arg(long)]
    show: bool,
    #[command(flatten)]
    common: Common,
}

#[derive(Serialize)]
struct Applies {
    #[serde(rename = "ref")]
    reference: String,
    bytes: usize,
    note: Option<String>,
    /// Each mask that matched, with the files it matched.
    matched: Vec<Matched>,
}

#[derive(Serialize)]
struct Matched {
    mask: String,
    files: Vec<String>,
}

#[derive(Serialize)]
struct ForReport {
    /// The project's `[[docs.rule]]` count.
    rules: usize,
    files: usize,
    sections: Vec<Applies>,
    shown: Option<show::Report>,
}

pub fn run(ctx: &Ctx, args: ForArgs) -> Result<()> {
    let docs = Docs::new(ctx, &args.common)?;
    let rules: &[Rule] = ctx.project.as_ref().map_or(&[], |project| &project.config.docs.rule);
    // A project without rules ties no docs to paths, whatever the files: no diff to compute.
    if rules.is_empty() {
        if ctx.json {
            return print_json(&serde_json::json!({ "rules": 0, "sections": [] }));
        }
        println!("no [[docs.rule]] in kit.toml: this project ties no docs to paths");
        return Ok(());
    }
    let fallback = crate::task::TaskConfig::default();
    let task = ctx.project.as_ref().map_or(&fallback, |project| &project.config.task);
    let files: Vec<String> = match args.changed {
        true => crate::test::changed(&docs.root, task, args.base.as_deref(), None)?.2,
        false => args.paths.iter().map(|path| docs.relative(path)).collect(),
    };
    let mut library = Library::default();
    let mut found: Vec<(Target, Applies)> = Vec::new();
    for rule in rules {
        let mut matched = Vec::new();
        for mask in &rule.paths {
            let mask = mask.get_ref();
            let set = crate::test::glob_set(std::slice::from_ref(mask))
                .map_err(|error| usage(format!("[[docs.rule]] paths '{mask}': {error}")))?;
            let hits: Vec<String> =
                files.iter().filter(|file| set.is_match(file)).cloned().collect();
            if !hits.is_empty() {
                matched.push(Matched { mask: mask.clone(), files: hits });
            }
        }
        if matched.is_empty() {
            continue;
        }
        let section = rule.section.get_ref();
        let target = refs::resolve(&docs, &mut library, section)
            .map_err(|error| usage(format!("[[docs.rule]] section {section}: {error:#}")))?;
        let (reference, bytes) = describe(&library, target);
        match found.iter_mut().find(|(known, _)| *known == target) {
            // A section several rules name prints once, with all their masks.
            Some((_, applies)) => applies.matched.extend(matched),
            None => {
                let note = rule.note.clone();
                found.push((target, Applies { reference, bytes, note, matched }));
            }
        }
    }
    let targets: Vec<Target> = found.iter().map(|(target, _)| *target).collect();
    let sections: Vec<Applies> = found.into_iter().map(|(_, applies)| applies).collect();
    if !ctx.json {
        for applies in &sections {
            let note = applies.note.as_deref().map_or(String::new(), |note| format!("  {note}"));
            println!("{}  {}{note}", applies.reference, size(applies.bytes));
            for matched in &applies.matched {
                println!("  {}: {}", matched.mask, matched.files.join(", "));
            }
        }
        let plural = if files.len() == 1 { "" } else { "s" };
        match sections.len() {
            0 => println!("no [[docs.rule]] applies to the {} file{plural}", files.len()),
            n => println!(
                "{n} section{} for {} file{plural}",
                if n == 1 { "" } else { "s" },
                files.len()
            ),
        }
    }
    let shown = match args.show && !targets.is_empty() {
        true => Some(show::emit(&docs, &library, &targets, false, !ctx.json)?),
        false => None,
    };
    if ctx.json {
        return print_json(&ForReport { rules: rules.len(), files: files.len(), sections, shown });
    }
    Ok(())
}

/// A target's ref and size.
fn describe(library: &Library, target: Target) -> (String, usize) {
    match target {
        Target::Section(file, at) => {
            let doc = &library.docs[file];
            let heading = &doc.headings[at];
            (doc.reference(heading), heading.end - heading.start)
        }
        Target::Lines(file, from, to) => {
            let doc = &library.docs[file];
            let lines = doc.text.lines().skip(from - 1).take(to - from + 1);
            (format!("{}:{from}-{to}", doc.path), lines.map(|line| line.len() + 1).sum())
        }
        Target::File(file) => {
            let doc = &library.docs[file];
            (doc.path.clone(), doc.text.len())
        }
    }
}

impl Docs {
    /// `path` from the project root, as `kit test --changed` lists files; as given when it
    /// lies outside.
    fn relative(&self, path: &str) -> String {
        let full = absolute(&self.cwd.join(path));
        if let Ok(rel) = full.strip_prefix(&self.root) {
            return rel.to_string_lossy().into_owned();
        }
        // The current directory may reach the root through a symlink: compare real paths.
        let real = |path: &Path| path.canonicalize().ok();
        let name = full.file_name().map(Path::new);
        let resolved = full.parent().and_then(real).zip(name).map(|(dir, name)| dir.join(name));
        match (resolved, real(&self.root)) {
            (Some(file), Some(root)) => match file.strip_prefix(&root) {
                Ok(rel) => rel.to_string_lossy().into_owned(),
                Err(_) => path.to_owned(),
            },
            _ => path.to_owned(),
        }
    }
}
