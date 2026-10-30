//! The record of `kit test` runs, one file per repository shared by its worktrees, and the
//! Checks section `kit pr` builds from it for a commit.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::dev::{fnv1a, fnv1a_from};
use crate::gitea::git;
use crate::project::{root_hash, state_dir};

/// One `kit test` run: when and where, the commit and tree it ran on, what it picked and how
/// each stage it ran ended.
#[derive(Serialize, Deserialize)]
pub struct Run {
    /// UTC, `YYYYMMDDTHHMMSSZ`.
    pub time: String,
    pub machine: String,
    pub head: String,
    /// `clean`, or `dirty` and a fingerprint of the changed and untracked files.
    pub tree: String,
    pub selection: Selection,
    /// The stages `kit test --all` runs by the kit.toml of the run: those a merge needs passed.
    #[serde(default)]
    pub required: Vec<String>,
    pub stages: Vec<StageRun>,
}

#[derive(Serialize, Deserialize)]
pub struct Selection {
    /// `changed`, `all` or `rerun-failed`.
    pub pick: String,
    pub profile: Option<String>,
    pub base: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct StageRun {
    pub name: String,
    /// ok, failed or skipped; `interrupted` when a signal cut it short, `not run`
    /// when its slots stayed busy or the run ended before it started.
    pub status: String,
    pub seconds: f64,
}

const CLEAN: &str = "clean";

/// The full HEAD SHA and the tree state of the worktree at `root`.
pub fn state(root: &Path) -> Result<(String, String)> {
    let head = git(root, &["rev-parse", "HEAD"])?;
    // Tracked changes with their content, then the untracked files git does not ignore, hashed
    // as they stream in.
    let mut hash = Fnv(fnv1a(&[]));
    let args = ["diff", "HEAD", "--binary", "--no-ext-diff", "--no-renames"];
    let mut diff = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running git diff")?;
    let copied = io::copy(&mut diff.stdout.take().context("git diff's output")?, &mut hash);
    let status = diff.wait().context("running git diff")?;
    if !status.success() {
        bail!("git {}: {status}", args.join(" "));
    }
    let changed = copied.context("reading git diff")?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    if changed == 0 && untracked.is_empty() {
        return Ok((head, CLEAN.to_owned()));
    }
    for file in untracked.split('\0').filter(|file| !file.is_empty()) {
        hash.write_all(file.as_bytes())?;
        hash.write_all(&[0])?;
        if let Ok(mut content) = File::open(root.join(file)) {
            let _ = io::copy(&mut content, &mut hash);
        }
        hash.write_all(&[0])?;
    }
    Ok((head, format!("dirty {:012x}", hash.0 >> 16)))
}

/// FNV-1a, as `dev::fnv1a`, fed in pieces.
struct Fnv(u64);

impl Write for Fnv {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = fnv1a_from(self.0, bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The repository's record file, keyed by the git directory its worktrees share.
fn store(root: &Path) -> Result<PathBuf> {
    Ok(state_dir()?.join("test").join(format!("runs-{}.jsonl", repository_hash(root)?)))
}

/// The hash of the git directory that the worktrees of `root`'s repository share.
pub fn repository_hash(root: &Path) -> Result<String> {
    let common = git(root, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let common = fs::canonicalize(&common).unwrap_or_else(|_| common.into());
    Ok(root_hash(&common))
}

/// How large the record grows before `append` drops its older half.
const KEEP_BYTES: usize = 1 << 20;

/// Adds `run` to the repository's record, a JSON line under a lock, so parallel runs in its
/// worktrees each add theirs whole. Past `KEEP_BYTES` the oldest lines go, through a rename,
/// so a reader without the lock sees the old file or the new one.
pub fn append(root: &Path, run: &Run) -> Result<()> {
    let path = store(root)?;
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(path.parent().unwrap_or(&path))?;
        let lock = File::options().create(true).append(true).open(path.with_extension("lock"))?;
        lock.lock()?;
        let mut line = serde_json::to_string(run)?;
        line.push('\n');
        let mut file = File::options().create(true).append(true).open(&path)?;
        file.write_all(line.as_bytes())?;
        if file.metadata()?.len() as usize > KEEP_BYTES {
            let bytes = fs::read(&path)?;
            let start = trim_from(&bytes, KEEP_BYTES / 2);
            let temp = path.with_extension(format!("{}.tmp", std::process::id()));
            let trimmed = fs::write(&temp, &bytes[start..]).and_then(|()| fs::rename(&temp, &path));
            if trimmed.is_err() {
                let _ = fs::remove_file(&temp);
            }
            trimmed?;
        }
        Ok(())
    };
    write().with_context(|| format!("writing {}", path.display()))
}

/// Where the record `bytes` starts once trimmed to about `keep` bytes of whole lines; never
/// past the start of the newest line, however long.
fn trim_from(bytes: &[u8], keep: usize) -> usize {
    let line_after =
        |at: usize| bytes[at..].iter().position(|&byte| byte == b'\n').map(|n| at + n + 1);
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let newest = body.iter().rposition(|&byte| byte == b'\n').map_or(0, |at| at + 1);
    let cut = bytes.len().saturating_sub(keep);
    // A cut on the start of a line keeps that line.
    let start = if cut == 0 || bytes[cut - 1] == b'\n' { Some(cut) } else { line_after(cut) };
    start.map_or(newest, |start| start.min(newest))
}

/// The repository's runs, oldest first; none when kit test never ran here. A line that does
/// not parse is left out.
pub fn load(root: &Path) -> Result<Vec<Run>> {
    let path = store(root)?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    Ok(text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
}

/// What the runs on `sha` with a clean tree say: the newest ok or failed result of each stage,
/// in the order the stages first ran, and each stage they require without one, with the status
/// it last had there (`not run` when they never list it). `required` is false when they
/// require no stage, as records from before `required` do.
struct Newest<'a> {
    results: Vec<(&'a StageRun, &'a Run)>,
    missing: Vec<(&'a str, &'a str)>,
    required: bool,
}

fn newest<'a>(runs: &'a [Run], sha: &str) -> Newest<'a> {
    let mut results: Vec<(&StageRun, &Run)> = Vec::new();
    let mut last: BTreeMap<&str, &str> = BTreeMap::new();
    let mut required: Vec<&str> = Vec::new();
    for run in runs.iter().filter(|run| run.head == sha && run.tree == CLEAN) {
        for name in &run.required {
            if !required.contains(&name.as_str()) {
                required.push(name);
            }
        }
        for stage in &run.stages {
            last.insert(&stage.name, &stage.status);
            if !["ok", "failed"].contains(&&*stage.status) {
                continue;
            }
            match results.iter_mut().find(|(seen, _)| seen.name == stage.name) {
                Some(entry) => *entry = (stage, run),
                None => results.push((stage, run)),
            }
        }
    }
    let any = !required.is_empty();
    required.retain(|name| !results.iter().any(|(stage, _)| stage.name == *name));
    let missing =
        required.into_iter().map(|name| (name, last.get(name).copied().unwrap_or("not run")));
    Newest { results, missing: missing.collect(), required: any }
}

/// Whether, in the runs on `sha` with a clean tree, every stage `kit test --all` runs has
/// passed and no stage's newest result is a failure: what `kit pr merge` takes as proof. The
/// stages may pass in several runs.
pub fn passed(runs: &[Run], sha: &str) -> bool {
    let newest = newest(runs, sha);
    newest.required
        && newest.missing.is_empty()
        && newest.results.iter().all(|(stage, _)| stage.status == "ok")
}

/// The `## Checks` section for `sha`: the newest result of each stage that passed or failed in
/// runs on it with a clean tree, the stages `--all` runs that have none with the status they
/// last had, and how many runs on it had a dirty tree.
pub fn section(runs: &[Run], sha: &str) -> String {
    let on_sha: Vec<&Run> = runs.iter().filter(|run| run.head == sha).collect();
    let dirty = on_sha.iter().filter(|run| run.tree != CLEAN).count();
    let Newest { results, missing, .. } = newest(runs, sha);
    let mut text = String::from("## Checks\n\n");
    if on_sha.is_empty() {
        text.push_str(&format!("No `kit test` run on {sha} on {}.\n", machine()));
    } else if results.is_empty() && missing.is_empty() {
        text.push_str(&format!("No `kit test` run on {sha} with a clean tree.\n"));
    } else {
        text.push_str(&format!(
            "{}\n`kit test` on {sha}, clean tree:\n\n",
            marker(sha, &machine())
        ));
        for (stage, run) in &results {
            let status = if stage.status == "ok" { "ok" } else { "FAILED" };
            let (name, seconds, when) = (&stage.name, stage.seconds, time(&run.time));
            text.push_str(&format!("- {name} {status} {seconds:.1}s, {when} on {}\n", run.machine));
        }
        for (name, status) in missing {
            text.push_str(&format!("- {name} {status}\n"));
        }
    }
    match dirty {
        0 => {}
        1 => text.push_str("\n1 run on it with a dirty tree is not counted.\n"),
        n => text.push_str(&format!("\n{n} runs on it with a dirty tree are not counted.\n")),
    }
    text
}

/// `20261029T201349Z` as `2026-10-29 20:13 UTC`.
fn time(stamp: &str) -> String {
    match (stamp.get(..4), stamp.get(4..6), stamp.get(6..8), stamp.get(9..11), stamp.get(11..13)) {
        (Some(y), Some(m), Some(d), Some(h), Some(min)) => format!("{y}-{m}-{d} {h}:{min} UTC"),
        _ => stamp.to_owned(),
    }
}

/// `body` with the Checks section for `sha`. Unless this machine's `runs` hold a run on `sha`
/// with a clean tree, a section that kit's marker names as another machine's results on `sha`
/// stays: the one in `body`, or, when `body` has no Checks section, the one in `current`, the
/// PR's body on the server. Otherwise the section comes from `runs`.
pub fn put_checks(body: &str, current: Option<&str>, runs: &[Run], sha: &str) -> String {
    if !runs.iter().any(|run| run.head == sha && run.tree == CLEAN) {
        let here = machine();
        if find_section(body).is_some() {
            if their_section(body, sha, &here).is_some() {
                return body.to_owned();
            }
        } else if let Some(section) = current.and_then(|text| their_section(text, sha, &here)) {
            return put_section(body, &format!("{}\n", section.trim_end()));
        }
    }
    put_section(body, &section(runs, sha))
}

/// The Checks section of `text` when its marker names results on `sha` of a machine other
/// than `here`.
fn their_section<'a>(text: &'a str, sha: &str, here: &str) -> Option<&'a str> {
    let (from, to) = find_section(text)?;
    let section = &text[from..to];
    marked_machine(section, sha).is_some_and(|name| name != here).then_some(section)
}

/// The line `section` puts above results: hidden in the rendered body, it names the commit and
/// the machine whose runs they are.
fn marker(sha: &str, machine: &str) -> String {
    format!("<!-- kit-checks sha={sha} machine={machine} -->")
}

/// The machine the marker in `section`, a Checks section, names for `sha`. Only the marker
/// decides: lines added around it by hand count as kit's.
fn marked_machine<'a>(section: &'a str, sha: &str) -> Option<&'a str> {
    section.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("<!-- kit-checks sha=")?.strip_suffix(" -->")?;
        let (marked, name) = rest.split_once(" machine=")?;
        (marked == sha && !name.is_empty()).then_some(name)
    })
}

/// `body` with its Checks section replaced by `section`, or with `section` added at the end
/// after a blank line. The section takes the line ending of the heading it replaces, or else
/// of the body's last line; the bytes around it stay as they are.
pub fn put_section(body: &str, section: &str) -> String {
    let found = find_section(body);
    let eol = match found {
        Some((from, _)) => line_ending(body[from..].split_inclusive('\n').next().unwrap_or("")),
        None => line_ending(&body[..body.rfind('\n').map_or(0, |at| at + 1)]),
    };
    let section = section.replace("\r\n", "\n").replace('\n', eol);
    if let Some((from, to)) = found {
        let gap = if to < body.len() { eol } else { "" };
        return format!("{}{section}{gap}{}", &body[..from], &body[to..]);
    }
    let mut out = body.to_owned();
    if !out.is_empty() {
        if !out.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(eol);
    }
    out.push_str(&section);
    out
}

/// The line ending `line` ends with: CRLF, or LF also when it has none.
fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") { "\r\n" } else { "\n" }
}

/// Whether `text`, a line without its indent and trailing spaces, is the Checks heading:
/// level 2, the title `Checks` in any case.
fn is_checks_heading(text: &str) -> bool {
    heading(text).is_some_and(|(level, title)| level == 2 && title.eq_ignore_ascii_case("checks"))
}

/// The level and title of `text`, a line without its indent and trailing spaces, when it is
/// an ATX heading: one to six `#`s, then a space or tab before the title, whose closing `#`s
/// are left out.
fn heading(text: &str) -> Option<(usize, &str)> {
    let level = text.bytes().take_while(|&byte| byte == b'#').count();
    let rest = &text[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let title = rest.trim_matches([' ', '\t']);
    let open = title.trim_end_matches('#');
    if open.is_empty() || open.ends_with([' ', '\t']) {
        return Some((level, open.trim_end_matches([' ', '\t'])));
    }
    Some((level, title))
}

/// The bytes of `body`'s Checks section: from its heading, outside a code fence, to the next
/// `#` heading of level 1 or 2 outside one, or to the end. A setext heading (a line underlined
/// with `=` or `-`) does not end it: telling one from a list's lazy line over a thematic break
/// takes a full Markdown parser.
fn find_section(body: &str) -> Option<(usize, usize)> {
    // The marker and length of the open code fence, which only a fence as long closes.
    let mut fence: Option<(u8, usize)> = None;
    let mut start = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let text = unindent(line.trim_end());
        if let Some((mark, len)) = fence {
            if text.is_some_and(|text| {
                fence_run(text, mark).is_some_and(|(n, rest)| n >= len && rest.is_empty())
            }) {
                fence = None;
            }
        } else if let Some(text) = text {
            let opens = b"`~".iter().copied().find_map(|mark| {
                let (len, info) = fence_run(text, mark)?;
                (mark == b'~' || !info.contains('`')).then_some((mark, len))
            });
            match start {
                _ if opens.is_some() => fence = opens,
                None if is_checks_heading(text) => start = Some(offset),
                Some(from) if heading(text).is_some_and(|(level, _)| level <= 2) => {
                    return Some((from, offset));
                }
                _ => {}
            }
        }
        offset += line.len();
    }
    start.map(|from| (from, body.len()))
}

/// `line` without the up to three spaces a heading or a fence may start with; None when it has
/// more, so it is indented code.
fn unindent(line: &str) -> Option<&str> {
    let text = line.trim_start_matches(' ');
    (line.len() - text.len() <= 3).then_some(text)
}

/// The length of the run of three or more `mark`s `text` starts with, and the rest trimmed.
fn fence_run(text: &str, mark: u8) -> Option<(usize, &str)> {
    let len = text.bytes().take_while(|&byte| byte == mark).count();
    (len >= 3).then(|| (len, text[len..].trim()))
}

/// This machine's host name.
pub fn machine() -> String {
    let mut name = [0u8; 256];
    // SAFETY: gethostname writes at most name.len() bytes into name.
    let found = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
    let end = name.iter().position(|&byte| byte == 0).unwrap_or(name.len());
    if found { String::from_utf8_lossy(&name[..end]).into_owned() } else { "?".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef01234567";
    const B: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn run(head: &str, tree: &str, stages: &[(&str, &str)]) -> Run {
        Run {
            time: "20261029T201349Z".into(),
            machine: "box".into(),
            head: head.into(),
            tree: tree.into(),
            selection: Selection { pick: "all".into(), profile: None, base: None },
            required: stages.iter().map(|(name, _)| (*name).into()).collect(),
            stages: stages
                .iter()
                .map(|(name, status)| StageRun {
                    name: (*name).into(),
                    status: (*status).into(),
                    seconds: 1.0,
                })
                .collect(),
        }
    }

    #[test]
    fn merge_proof_is_a_clean_run_on_the_sha_that_failed_nothing() {
        let ok = [("fmt", "ok"), ("test", "ok")];
        assert!(passed(&[run(A, CLEAN, &ok)], A));
        assert!(!passed(&[run(A, CLEAN, &ok)], B));
        assert!(!passed(&[run(A, "dirty 0123456789ab", &ok)], A));
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "ok"), ("test", "failed")])], A));
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "failed"), ("test", "skipped")])], A));
        assert!(!passed(&[run(A, CLEAN, &[])], A));
        // An earlier failure does not undo a later run that passed.
        assert!(passed(&[run(A, CLEAN, &[("test", "failed")]), run(A, CLEAN, &ok)], A));
    }

    #[test]
    fn a_run_cut_short_proves_nothing_about_the_stages_it_did_not_start() {
        assert!(!passed(&[run(A, CLEAN, &[("fmt", "ok"), ("test", "not run")])], A));
    }

    #[test]
    fn merge_proof_needs_the_newest_result_of_every_required_stage_ok() {
        let required = vec!["fmt".to_owned(), "test".to_owned()];
        let subset = |stages| Run { required: required.clone(), ..run(A, CLEAN, stages) };
        // A --changed or --profile run that left a required stage out.
        assert!(!passed(&[subset(&[("fmt", "ok")])], A));
        // Results add up across runs, and the newest of each stage counts.
        let full = run(A, CLEAN, &[("fmt", "ok"), ("test", "failed")]);
        assert!(passed(&[full, subset(&[("test", "ok")])], A));
        let full = run(A, CLEAN, &[("fmt", "ok"), ("test", "ok")]);
        assert!(!passed(&[full, subset(&[("test", "failed")])], A));
        // The section shows what the rule sees.
        let text = section(&[subset(&[("fmt", "ok")])], A);
        assert!(text.contains("- fmt ok") && text.contains("- test not run"));
        let text = section(&[run(A, CLEAN, &[("fmt", "failed"), ("test", "skipped")])], A);
        assert!(text.contains("- fmt FAILED") && text.contains("- test skipped"));
    }

    #[test]
    fn trim_keeps_the_newest_line_whole() {
        let bytes = b"old\nolder\nnewest line\n";
        assert_eq!(&bytes[trim_from(bytes, 14)..], b"newest line\n");
        // A cut that falls on the start of a line keeps that line.
        assert_eq!(&bytes[trim_from(bytes, 18)..], b"older\nnewest line\n");
        // A newest line longer than `keep` stays whole.
        assert_eq!(&bytes[trim_from(bytes, 5)..], b"newest line\n");
    }

    #[test]
    fn checks_section_replaces_its_own_lines_only() {
        let new = "## Checks\n\nnew\n";
        let body =
            "# What\n\ntext\n\n## Checks\n\nold\n```\n## not a heading\n```\n\n## Next\n\nend";
        let want = "# What\n\ntext\n\n## Checks\n\nnew\n\n## Next\n\nend";
        assert_eq!(put_section(body, new), want);
        // At the end it runs to the end; without one it goes after a blank line.
        assert_eq!(put_section("a\n\n## Checks  \nold\n", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("a", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("a\n", new), "a\n\n## Checks\n\nnew\n");
        assert_eq!(put_section("", new), new);
        // A heading in a code fence is not the section.
        let fenced = "```\n## Checks\n```\n";
        assert_eq!(put_section(fenced, new), format!("{fenced}\n{new}"));
        // A fence closes only with its own marker, at least as long; ```x``` opens none.
        let nested = "~~~~\n```\n## Checks\n~~~\n~~~~\n```x```\n## Checks\nold\n## Next\n";
        let want = "~~~~\n```\n## Checks\n~~~\n~~~~\n```x```\n## Checks\n\nnew\n\n## Next\n";
        assert_eq!(put_section(nested, new), want);
        // A CRLF body gets CRLF lines, the blank line kit adds included.
        assert_eq!(put_section("a\r\n", new), "a\r\n\r\n## Checks\r\n\r\nnew\r\n");
        let crlf = "## Checks\r\nold\r\n## Next\r\n";
        assert_eq!(put_section(crlf, new), "## Checks\r\n\r\nnew\r\n\r\n## Next\r\n");
        // Any case, spaces or tabs after the marks, and closing marks.
        for heading in ["## checks", "##  Checks ##", "##\tCHECKS\t#"] {
            let body = format!("{heading}\nold\n# Next\n");
            assert_eq!(put_section(&body, new), "## Checks\n\nnew\n\n# Next\n");
        }
        assert_eq!(put_section("##Checks\n", new), "##Checks\n\n## Checks\n\nnew\n");
        // The ending is the replaced heading's, or the last line's when added.
        assert_eq!(put_section("a\r\n## Checks\nold\n", new), "a\r\n## Checks\n\nnew\n");
        assert_eq!(put_section("a\r\nb\n", new), "a\r\nb\n\n## Checks\n\nnew\n");
    }

    #[test]
    fn checks_section_of_another_machine_stays_without_a_clean_run_here() {
        // Its marker decides, also over stages without a result.
        let intro = format!("`kit test` on {A}, clean tree:\n\n- test not run\n");
        let theirs = format!("a\n\n## Checks\n\n{}\n{intro}", marker(A, "other-test-host"));
        assert_eq!(put_checks(&theirs, None, &[], A), theirs);
        // A dirty run here does not replace it, a clean one does.
        let dirty = run(A, "dirty 0123456789ab", &[("fmt", "ok")]);
        assert_eq!(put_checks(&theirs, None, &[dirty], A), theirs);
        let clean = put_checks(&theirs, None, &[run(A, CLEAN, &[("fmt", "ok")])], A);
        assert!(clean.contains("- fmt ok") && !clean.contains("other-test-host"));
        // It comes from the PR's body on the server only when the new body has no section.
        assert_eq!(put_checks("a\n", Some(&theirs), &[], A), theirs);
        let no_run = format!("No `kit test` run on {A} on ");
        let own = put_checks("a\n\n## Checks\n\nmine\n", Some(&theirs), &[], A);
        assert!(own.contains(&no_run) && !own.contains("other-test-host"));
        // A section marked for another SHA or this machine, or without a marker, is replaced.
        let mine = theirs.replace("other-test-host", &machine());
        let hand = format!("a\n\n## Checks\n\n{intro}");
        for other in [theirs.replace(A, B), mine, hand] {
            assert!(put_checks(&other, Some(&other), &[], A).contains(&no_run));
        }
    }
}
