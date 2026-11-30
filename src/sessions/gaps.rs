//! `kit sessions gaps`: where agents did by hand what kit does, one row per class, against the
//! window before, and the scratch scripts that fall in no class.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use regex::{Regex, RegexSet};
use serde::Serialize;
use serde_json::json;

use super::cost::short;
use super::{
    Example, Origin, Remote, Scope, Scratch, Since, agent_name, folded, limit, newer_copy, numbers,
    place, scratch_of, script_files, seconds, session_of, since, sources, wanted,
};
use crate::output::{cut, print_json};
use crate::project::home;
use crate::transcripts::{self, Role, Source};
use crate::usage::{self, Spent};
use crate::{Ctx, shell};

#[derive(clap::Args)]
pub struct Args {
    /// The window: the last N days (14d) or hours (12h), or since a UTC date (2026-10-20). It is
    /// compared with the window of the same length before it.
    #[arg(long, value_name = "WHEN", value_parser = since, default_value = "14d")]
    pub(super) since: Since,
    /// How many uncovered script names to print.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..))]
    pub(super) limit: u64,
    /// Read every project, not only the one around the current directory.
    #[arg(long)]
    pub(super) all: bool,
    #[command(flatten)]
    pub(super) remote: Remote,
}

/// What a script does, from its text: the classes it falls in as a bit mask (see `CONTENT`) and
/// its main import or command.
#[derive(Clone, Default)]
pub struct Content {
    mask: u32,
    main: String,
}

/// A class of manual work: the commands it counts, the names and contents of the scripts it
/// counts, and the kit command that covers it.
struct Class {
    name: &'static str,
    /// The covering kit command, as printed, and the regex of its calls (see `cmds --match`).
    kit: &'static str,
    cover: &'static str,
    /// The regex of the commands it counts (see `cmds --match`).
    command: Option<&'static str>,
    /// The words of the script names it counts: `edit-1.py` has `edit`.
    words: &'static [&'static str],
    /// The index in `CONTENT` of what its scripts do.
    content: Option<usize>,
    /// A test a command the regex found must pass too, from its program and words.
    check: Option<fn(&str, &[String]) -> bool>,
}

const BROWSER: usize = 0;
const IMAGE: usize = 1;
const API: usize = 2;
const REWRITE: usize = 3;
const FFMPEG: usize = 4;
const TRANSCRIPTS: usize = 5;

/// What a script's text must hold to fall in a class by content. `REWRITE` is `rewrites`; `API`
/// also takes `/api/v1/` on a Gitea host, directly or through a base-URL variable (see
/// `Patterns::gitea_api`).
const CONTENT: [&str; 6] = [
    r"(?i)playwright|puppeteer|chromium\.launch|webkit\.launch|addCookies|selenium",
    r"\b(from|import) PIL\b|\bImage\.open\(|\bimport cv2\b|require\(.sharp.\)|from .sharp.",
    r"\btea api\b",
    "$^",
    r"\b(ffmpeg|ffprobe)\b",
    r#"\.claude(-[\w.-]+)?(/|["'] */ *["']|["'], *["'])projects|\.codex/sessions|opencode\.db"#,
];

const READS: [&str; 5] = ["read_text(", "readFileSync", "File.read(", "readlines()", "fs.readFile"];
const REPLACES: [&str; 5] = [".replace(", "re.sub(", "re.subn(", ".gsub(", "str_replace"];
/// A write to a file by path: not `.write(` alone, which `sys.stdout` takes as well. A mode is
/// a whole quoted string (`'w'`, `"ab"`, `'r+'`), and `open(` looks for it only inside its own
/// parentheses, so `Image.open('a.png')` and `open(p).read().replace('a', 'b')` write nothing.
const WRITES: &str = r#"write_text\(|write_bytes\(|writeFileSync|fs\.(promises\.)?writeFile|File\.write\(|IO\.write\(|\bopen\((?:[^()\n]|\([^()\n]*\))*?,\s*(?:mode\s*=\s*)?['"](?:(?:[wax]|r\+)[bt+]*['"]|>)|\.open\(\s*(?:mode\s*=\s*)?['"](?:[wax]|r\+)[bt+]*['"]"#;
/// What reads stdin or writes stdout in JavaScript, which `readFileSync` and `writeFileSync`
/// also take.
const STDIO: &str =
    r#"readFileSync\(\s*(0\b|['"]/dev/stdin)|writeFileSync\(\s*(1\b|['"]/dev/stdout)"#;

const LITERALS: &str = r#"\b([A-Za-z_]\w*)\s*=\s*(?:(?:pathlib\.)?Path\(\s*)?(['"])([^'"\n]*)['"]"#;
/// A name set to an expression, up to the end of its statement: `q = p`,
/// `src = Path(sys.argv[1])`.
const ALIASES: &str = r"\b([A-Za-z_]\w*)[ \t]*=[ \t]*([^=;\n\s][^;\n]*)";

const VISUAL: &[&str] = &[
    "shot",
    "shots",
    "screenshot",
    "capture",
    "probe",
    "measure",
    "overflow",
    "split",
    "crop",
    "slice",
    "zoom",
    "sheet",
    "grid",
    "compare",
    "diff",
    "cmp",
];
const GITEA: &[&str] =
    &["pr", "pull", "issue", "issues", "merge", "tea", "gitea", "comment", "body"];
const EDIT: &[&str] = &["edit", "replace", "patch", "rewrite"];

const fn class(
    name: &'static str,
    kit: &'static str,
    cover: &'static str,
    command: Option<&'static str>,
    words: &'static [&'static str],
    content: Option<usize>,
) -> Class {
    Class { name, kit, cover, command, words, content, check: None }
}

const PR_ISSUE: &str = r"(^|/)kit (pr|issue)( |$)";
const REPLACE: &str = r"(^|/)kit replace( |$)";
const WAIT: &str = r"(^|/)kit (dev|wait|test)( |$)";
const FILM: &str = r"(^|/)kit (film|render)( |$)";
const SHOT: &str = r"(^|/)kit (shot|probe|site)( |$)";
const IMG: &str = r"(^|/)kit (img|gallery)( |$)";

/// The #234 rows first, in its order, then the added classes. Commands are counted, scripts as
/// files (and the inline scripts of a call).
const CLASSES: [Class; 21] = [
    class("tea api", "kit pr, issue", PR_ISSUE, Some("^tea api"), &[], None),
    class(
        "tea pulls|pr|issues|issue|comment",
        "kit pr, issue",
        PR_ISSUE,
        Some("^tea (pulls|pr|issues|issue|comment)"),
        &[],
        None,
    ),
    class(
        "git worktree add|remove",
        "kit task",
        r"(^|/)kit task( |$)",
        Some("^git worktree (add|remove)"),
        &[],
        None,
    ),
    Class {
        check: Some(super::in_place),
        ..class("sed -i, perl -i", "kit replace", REPLACE, Some("^(sed|perl) "), &[], None)
    },
    class("sleep", "kit wait, dev, test", WAIT, Some("^sleep"), &[], None),
    class("pkill", "kit dev", WAIT, Some("^pkill"), &[], None),
    class("ssh", "kit ssh, deploy", r"(^|/)kit (ssh|deploy)( |$)", Some("^ssh "), &[], None),
    class("ffmpeg, ffprobe", "kit film, render", FILM, Some("^(ffmpeg|ffprobe) "), &[], None),
    class("convert, magick, sips", "kit img", IMG, Some("^(convert|magick|sips) "), &[], None),
    class("scripts named like screenshots", "kit shot, probe, img", SHOT, None, VISUAL, None),
    class("scripts named like Gitea calls", "kit pr, issue", PR_ISSUE, None, GITEA, None),
    class("scripts named like edits", "kit replace", REPLACE, None, EDIT, None),
    class(
        "curl or scripts of Gitea's /api/v1",
        "kit pr, issue",
        PR_ISSUE,
        Some("^curl .*/api/v1/"),
        &[],
        Some(API),
    ),
    class(
        "git -C worktrees/ status",
        "kit task ls",
        r"(^|/)kit task ls( |$)",
        Some(r"^git -C \S*worktrees/\S* status"),
        &[],
        None,
    ),
    class(
        "sed -n A,Bp on Markdown",
        "kit docs show",
        r"(^|/)kit docs( |$)",
        Some(r"^sed -n [0-9]+(,[0-9$]+)?p \S+\.md( |$)"),
        &[],
        None,
    ),
    class(
        "git show REV:FILE",
        "kit code show",
        r"(^|/)kit code( |$)",
        Some(r"^git (-[Cc] \S+ )*show( \S+)* [^\s:-][^\s:]*:[^\s:]"),
        &[],
        None,
    ),
    class(
        "transcript readers",
        "kit sessions",
        r"(^|/)kit sessions( |$)",
        Some(
            r"^(grep|rg|jq|find|cat|ls|head|tail|wc|awk|sed|zgrep|python3?|node|xargs|du|stat) .*(\.claude(-[\w.-]+)?/projects|\.codex/sessions|opencode\.db)",
        ),
        &[],
        Some(TRANSCRIPTS),
    ),
    class("scripts driving a browser", "kit shot, probe, site", SHOT, None, &[], Some(BROWSER)),
    class("scripts editing images", "kit img", IMG, None, &[], Some(IMAGE)),
    class(
        "scripts reading and writing a file back",
        "kit replace",
        REPLACE,
        None,
        &[],
        Some(REWRITE),
    ),
    class("scripts running ffmpeg", "kit film, render", FILM, None, &[], Some(FFMPEG)),
];

/// The options of node and bun that take the next word as their value.
const JS_VALUED: [&str; 9] = [
    "-r",
    "-C",
    "--require",
    "--import",
    "--loader",
    "--input-type",
    "--preload",
    "--cwd",
    "--conditions",
];

/// The names and tongues of the interpreters whose inline scripts are read.
const INTERPRETERS: [&str; 9] =
    ["python", "python3", "python2", "node", "nodejs", "bun", "deno", "ruby", "perl"];

const PYTHON_STD: [&str; 40] = [
    "os",
    "sys",
    "re",
    "json",
    "pathlib",
    "subprocess",
    "time",
    "glob",
    "shutil",
    "argparse",
    "collections",
    "datetime",
    "math",
    "itertools",
    "functools",
    "typing",
    "textwrap",
    "tempfile",
    "io",
    "base64",
    "hashlib",
    "random",
    "urllib",
    "string",
    "csv",
    "struct",
    "__future__",
    "dataclasses",
    "traceback",
    "signal",
    "logging",
    "copy",
    "pprint",
    "html",
    "uuid",
    "zipfile",
    "gzip",
    "statistics",
    "operator",
    "unicodedata",
];
const NODE_STD: [&str; 24] = [
    "fs",
    "path",
    "os",
    "child_process",
    "util",
    "url",
    "crypto",
    "http",
    "https",
    "zlib",
    "assert",
    "events",
    "stream",
    "buffer",
    "readline",
    "process",
    "module",
    "perf_hooks",
    "worker_threads",
    "net",
    "tty",
    "timers",
    "fs/promises",
    "querystring",
];
const SHELL_SKIP: [&str; 30] = [
    "set", "echo", "export", "cd", "printf", "mkdir", "test", "[", "[[", "source", "exit", "true",
    "false", "trap", "read", "local", "declare", "unset", "shift", "return", "eval", "wait", ":",
    ".", "rm", "cat", "ln", "cp", "mv", "chmod",
];

/// Variable names in a script or shell call assigned a Gitea base URL.
#[derive(Default)]
struct GiteaVars {
    /// Variables assigned a Gitea host URL (e.g. `BASE="https://gitea.example.com"`).
    hosts: Vec<String>,
    /// Variables assigned a Gitea `/api/v1` base URL (e.g. `API="https://gitea.example.com/api/v1"`).
    api: Vec<String>,
}

/// The compiled patterns: the commands of the classes and of their kit commands in one set, the
/// contents, and the imports.
struct Patterns {
    set: RegexSet,
    /// The class of each command pattern; the patterns after them are the kit commands'.
    owner: Vec<usize>,
    /// The pattern index in `set` of the `curl` Gitea `/api/v1` row.
    api_command: Option<usize>,
    /// The index in `set` of each class's kit command.
    cover: Vec<usize>,
    content: Vec<Regex>,
    /// A Gitea host (`gitea::hosts`) as a whole name, an optional port, then `/api/v1`; None
    /// without any host.
    gitea: Option<Regex>,
    /// A variable assigned a Gitea host URL (optionally ending in `/api/v1`); None without any
    /// host.
    gitea_assign: Option<Regex>,
    writes: Regex,
    stdio: Regex,
    /// A name set to quoted text, or to a `Path` of it: `p = 'a.md'`.
    literals: Regex,
    /// A name set to another expression: `q = p`.
    aliases: Regex,
    imports: [Regex; 4],
    /// The functions a shell script defines: `name() {`, `function name`.
    functions: Regex,
}

impl Patterns {
    fn new(hosts: &[String]) -> Patterns {
        let mut list = Vec::new();
        let mut owner = Vec::new();
        let mut api_command = None;
        for (at, class) in CLASSES.iter().enumerate() {
            if let Some(pattern) = class.command {
                if class.content == Some(API) {
                    api_command = Some(list.len());
                }
                list.push(pattern);
                owner.push(at);
            }
        }
        let mut cover = Vec::new();
        for class in &CLASSES {
            let at = match list.iter().position(|p| *p == class.cover) {
                Some(at) if at >= owner.len() => at,
                _ => {
                    list.push(class.cover);
                    list.len() - 1
                }
            };
            cover.push(at);
        }
        let compile = |pattern: &str| Regex::new(pattern).expect("a fixed pattern");
        let import = |pattern: &str| compile(&format!("(?m){pattern}"));
        let (gitea, gitea_assign) = if hosts.is_empty() {
            (None, None)
        } else {
            let names = hosts.iter().map(|host| regex::escape(host)).collect::<Vec<_>>().join("|");
            let url = format!(
                r#"(?:https?://)?\[?(?:{names})\]?(?::\d+)?(/api/v1(?:/[^\s'"`}});,|&]*)?)?/?"#
            );
            let direct = compile(&format!(
                r#"(?i)(^|[^\w.-])\[?(?:{names})\]?(:\d+)?/api/v1(?:/|['"\s`}}|;,)]|$)"#
            ));
            let assign = compile(&format!(
                r#"(?i)\b([A-Za-z_]\w*)[ \t]*=[ \t]*(?:['"`]?(?:\$\{{[A-Za-z_]\w*:?-)?|(?:os\.environ\.get|os\.getenv)\([^)\n#]*,\s*['"]|process\.env\.[A-Za-z_]\w*\s*(?:\|\||\?\?)\s*['"`]){url}(?:['"`\}}\s;,)&|]|$)"#
            ));
            (Some(direct), Some(assign))
        };
        Patterns {
            set: RegexSet::new(&list).expect("fixed patterns"),
            owner,
            api_command,
            cover,
            content: CONTENT.iter().map(|pattern| compile(pattern)).collect(),
            gitea,
            gitea_assign,
            writes: compile(WRITES),
            stdio: compile(STDIO),
            literals: compile(LITERALS),
            aliases: compile(ALIASES),
            imports: [
                import(r"^\+?\s*(?:from|import)\s+([A-Za-z_][A-Za-z0-9_]*)"),
                import(r#"(?:require\(\s*|\bfrom\s+|^\+?\s*import\s+)['"]([^'"]+)['"]"#),
                import(r#"^\+?\s*require\s+['"]([^'"]+)['"]"#),
                import(r"^\+?\s*use\s+([A-Za-z][A-Za-z0-9_:]*)"),
            ],
            functions: compile(r"(?m)^\+?\s*(?:function\s+([\w-]+)|([\w-]+)\s*\(\s*\))"),
        }
    }

    /// What a script does and its main import or command; `path` names its language, and is
    /// empty for an inline script.
    fn content(&self, text: &str, path: &str) -> Content {
        let mut mask = 0;
        for (bit, pattern) in self.content.iter().enumerate() {
            let found = match bit {
                REWRITE => self.rewrites(text),
                API => pattern.is_match(text) || self.gitea_api(text, &self.gitea_vars(text)),
                _ => pattern.is_match(text),
            };
            mask |= u32::from(found) << bit;
        }
        let main = if path.is_empty() { String::new() } else { self.main(text, path) };
        Content { mask, main }
    }

    /// The first import that is not the language's own library, else the language; for another
    /// script, the program it runs most (see below), else `sh`.
    fn main(&self, text: &str, path: &str) -> String {
        let ext = path.rsplit_once('.').map_or("", |(_, ext)| ext);
        let first = |at: usize, std: &[&str]| {
            let names = self.imports[at].captures_iter(text).map(|found| found[1].to_owned());
            let mut names = names.filter(|name| {
                let name = name.strip_prefix("node:").unwrap_or(name);
                !name.starts_with('.') && !std.contains(&name)
            });
            names.next()
        };
        let (language, found) = match ext {
            "py" => ("python", first(0, &PYTHON_STD)),
            "js" | "mjs" | "cjs" | "ts" | "mts" => ("node", first(1, &NODE_STD)),
            "rb" => ("ruby", first(2, &[])),
            "pl" => ("perl", first(3, &["strict", "warnings", "utf8"])),
            // The program it runs most, the first of them on a tie: one call of `git` says less
            // than ten of `curl`. A function the script defines is none.
            _ => {
                let defined = self.functions.captures_iter(text);
                let defined = defined.filter_map(|found| found.get(1).or(found.get(2)));
                let defined = defined.map(|name| name.as_str().to_owned());
                let defined = defined.collect::<HashSet<_>>();
                let commands = shell::split(text);
                let programs = commands.iter().filter_map(|c| shell::program(&c.words));
                let programs = programs.map(|(program, _)| program).filter(|program| {
                    !SHELL_SKIP.contains(&program.as_str())
                        && !program.starts_with('$')
                        && !defined.contains(program)
                });
                // Each program's count and where it first ran.
                let mut counts: HashMap<String, (usize, Reverse<usize>)> = HashMap::new();
                for (at, program) in programs.enumerate() {
                    counts.entry(program).or_insert((0, Reverse(at))).0 += 1;
                }
                let found = counts.into_iter().max_by_key(|(_, rank)| *rank);
                ("sh", found.map(|(program, _)| program))
            }
        };
        found.unwrap_or_else(|| language.to_owned())
    }

    /// A command's text from its program on (see `from_program`) and the patterns of the set it
    /// matches, each class's check passed; None for a command without a program. `vars` holds
    /// Gitea base-URL variables assigned in the enclosing shell call.
    fn matched(&self, command: &shell::Simple, vars: &GiteaVars) -> Option<(String, Vec<usize>)> {
        let (program, text) = from_program(command)?;
        let mut found: Vec<usize> = self
            .set
            .matches(&text)
            .into_iter()
            .filter(|at| {
                let Some(class) = self.owner.get(*at).map(|class| &CLASSES[*class]) else {
                    return true;
                };
                let gitea = class.content != Some(API) || self.gitea_api(&text, vars);
                gitea && class.check.is_none_or(|check| check(&program, &command.words))
            })
            .collect();
        // `API=https://gitea.example.com/api/v1 && curl "$API/repos/..."`: `/api/v1` sits in the
        // variable assignment rather than the curl command itself.
        if program == "curl"
            && let Some(api_at) = self.api_command
            && !found.contains(&api_at)
            && uses_api_var(&text, &vars.api)
        {
            found.push(api_at);
        }
        Some((text, found))
    }

    /// Variables assigned a Gitea base URL (or `/api/v1` base URL) in `text`.
    fn gitea_vars(&self, text: &str) -> GiteaVars {
        let mut vars = GiteaVars::default();
        let Some(assign) = &self.gitea_assign else { return vars };
        for found in assign.captures_iter(text) {
            let name = found[1].to_owned();
            if found.get(2).is_some() {
                if !vars.api.contains(&name) {
                    vars.api.push(name);
                }
            } else if !vars.hosts.contains(&name) {
                vars.hosts.push(name);
            }
        }
        vars
    }

    /// Whether a text calls `/api/v1/` of a Gitea host — directly, through a variable assigned a
    /// Gitea base URL, or through a Gitea-named variable (`$GITEA/api/v1/`). Crates.io's or a
    /// project's own API does not match.
    fn gitea_api(&self, text: &str, vars: &GiteaVars) -> bool {
        if self.gitea.as_ref().is_some_and(|api| api.is_match(text)) {
            return true;
        }
        for (at, _) in text.match_indices("api/v1") {
            let after = text.as_bytes().get(at + 6).copied();
            if after.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                continue;
            }
            let (before, slashed) = if at > 0 && text.as_bytes()[at - 1] == b'/' {
                (&text[..at - 1], true)
            } else {
                (&text[..at], false)
            };
            if let Some(var) = var_before(before, slashed)
                && (vars.hosts.iter().any(|known| known == var)
                    || var.to_ascii_lowercase().contains("gitea"))
            {
                return true;
            }
        }
        uses_api_var(text, &vars.api)
    }

    /// Whether a script reads a file, replaces text in it and writes back a path it read, or one
    /// whose path kit cannot find or resolve.
    fn rewrites(&self, text: &str) -> bool {
        let text = &*self.stdio.replace_all(text, "");
        let has = |list: &[&str]| list.iter().any(|part| text.contains(part));
        // `sys.stdin.read()`, `sys.stdin.buffer.read()` and `open(0).read()` read no file.
        let stdin = ["stdin", "stdin.buffer", "open(0)"];
        let reads = has(&READS)
            || text
                .match_indices(".read()")
                .any(|(at, _)| !stdin.iter().any(|s| text[..at].ends_with(s)));
        if !reads || !has(&REPLACES) || !self.writes.is_match(text) {
            return false;
        }
        let (read, written) = self.paths(text);
        // A write back is proven by a written path that resolves to the text a read one does,
        // or is written as the same expression. A write whose path kit cannot find or resolve
        // may be one.
        let back = written.iter().flatten().any(|path| read.contains(path));
        back || written.iter().any(|path| path.as_ref().is_none_or(|(_, known)| !known))
    }

    /// The paths a script reads and the ones it writes, each as the quoted text or the text a
    /// name was set to, else as its expression, with whether it resolved to text; None for a
    /// write whose path kit cannot find.
    #[allow(clippy::type_complexity)]
    fn paths(&self, text: &str) -> (Vec<(String, bool)>, Vec<Option<(String, bool)>>) {
        let mut names = HashMap::new();
        for found in self.literals.captures_iter(text) {
            names.entry(found[1].to_owned()).or_insert_with(|| found[3].to_owned());
        }
        let mut aliases = HashMap::new();
        for found in self.aliases.captures_iter(text) {
            let value = found.get(2).map_or("", |value| value.as_str().trim());
            aliases.entry(found[1].to_owned()).or_insert(value);
        }
        let path = |arg: Option<&str>| {
            let mut arg = arg?.trim();
            // A name set to another expression stands for it, a few names deep.
            for _ in 0..4 {
                arg = arg.strip_prefix("pathlib.").unwrap_or(arg);
                arg = match arg.strip_prefix("Path(") {
                    Some(rest) => first_arg(rest)?.trim(),
                    None => arg,
                };
                match aliases.get(arg) {
                    Some(value) if !names.contains_key(arg) => arg = value,
                    _ => break,
                }
            }
            let quoted = arg.len() >= 2
                && (arg.starts_with('\'') || arg.starts_with('"'))
                && arg.ends_with(&arg[..1]);
            let (path, known) = match names.get(arg) {
                _ if quoted => (&arg[1..arg.len() - 1], true),
                Some(value) => (value.as_str(), true),
                None => (arg, false),
            };
            (!path.is_empty()).then(|| (path.to_owned(), known))
        };
        // `io.open(` and `codecs.open(` take the path first, as `open(` does.
        let module = |before: &str| {
            ["io.", "codecs."].iter().any(|module| {
                before.strip_suffix(module).is_some_and(|before| {
                    !before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
                })
            })
        };
        let mut written = Vec::new();
        // Where each write by `open(` starts, so the reads skip it.
        let mut opens = Vec::new();
        for found in self.writes.find_iter(text) {
            let call = found.as_str();
            let (start, end) = (found.start(), found.end());
            let target = if call.starts_with("write_") {
                path(receiver(&text[..start]))
            } else if call.starts_with(".open(") {
                opens.push(start);
                path(receiver(&text[..start + 1]))
            } else if call.starts_with("open(") {
                opens.push(start);
                // Perl's `open(FH, '>', PATH)` names the handle first.
                if call.ends_with('>') { None } else { path(first_arg(&text[start + 5..])) }
            } else {
                // `fs.writeFile` matches the start of `fs.writeFileSync(`.
                let rest = &text[end..];
                let rest = rest.strip_prefix("Sync").unwrap_or(rest);
                let rest = rest.trim_start().strip_prefix('(').unwrap_or(rest);
                path(first_arg(rest))
            };
            // `open(P, 'r+')` reads the file it writes.
            if call.contains("r+") {
                opens.retain(|at| *at != start);
            }
            written.push(target);
        }
        let mut read = Vec::new();
        for (at, call) in text.match_indices("open(") {
            let plain = module(&text[..at])
                || !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.');
            if plain && !opens.contains(&at) {
                read.extend(path(first_arg(&text[at + call.len()..])));
            }
        }
        for (at, _) in text.match_indices(".open(") {
            if !opens.contains(&at) && !module(&text[..at + 1]) {
                read.extend(path(receiver(&text[..at + 1])));
            }
        }
        for call in ["readFileSync(", "File.read(", "fs.readFile("] {
            for (at, _) in text.match_indices(call) {
                read.extend(path(first_arg(&text[at + call.len()..])));
            }
        }
        for (at, _) in text.match_indices(".read_text(") {
            read.extend(path(receiver(&text[..at + 1])));
        }
        (read, written)
    }
}

/// The first argument of a call whose text after the opening parenthesis is `rest`: up to the
/// first comma or closing parenthesis outside brackets and quotes, a backslash in quotes
/// escaping the next character.
fn first_arg(rest: &str) -> Option<&str> {
    let (mut depth, mut quote, mut escaped) = (0usize, None, false);
    for (at, c) in rest.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match (quote, c) {
            (Some(_), '\\') => escaped = true,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ',' | ')') if depth == 0 => return Some(&rest[..at]),
            (None, ')' | ']' | '}') => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    None
}

/// The object a method is called on, from the text before the method's `.`: a name
/// (`p`, `self.path`) or a call (`Path('a')`).
fn receiver(before: &str) -> Option<&str> {
    let before = before.strip_suffix('.')?;
    let mut start = before.len();
    if before.ends_with(')') {
        let mut depth = 0;
        for (at, c) in before.char_indices().rev() {
            match c {
                ')' => depth += 1,
                '(' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                start = at;
                break;
            }
        }
    }
    let name = before[..start].trim_end_matches(|c: char| c.is_alphanumeric() || "_.".contains(c));
    let found = &before[name.len()..];
    (!found.is_empty()).then_some(found)
}

/// The script text an interpreter command runs by itself: the argument of its `-c` or `-e`
/// (`-p`, `--eval`, `--print` for node and bun; `eval` for deno) before any script path, or the
/// heredoc that feeds it when it reads its script from stdin (no script path, or `-`). `fed` is
/// the body of the heredoc that feeds the command, itself or through a pipe. A script path or a
/// module (`python3 tool.py -c config.toml`, `python3 -m mod`) is not inline.
///
/// The option tables are per language and local to this walker; `sessions::in_place` walks
/// sed's and perl's option clusters on its own tables.
fn inline(command: &shell::Simple, fed: Option<&str>) -> Option<String> {
    let at = shell::program_at(&command.words)?;
    let (program, _) = shell::program(&command.words)?;
    if !INTERPRETERS.contains(&program.as_str()) {
        return None;
    }
    let language = program.trim_end_matches(|c: char| c.is_ascii_digit());
    let javascript = matches!(language, "node" | "nodejs" | "bun");
    // The letters whose value is the script (the rest of their cluster, else the next word), the
    // letters that take the next word (or the rest of their cluster), and the letters that take
    // the rest of their cluster.
    let (code, valued, attached) = match language {
        "python" => ("c", "WX", ""),
        "perl" => ("eE", "I", "iFMmxdDC"),
        "ruby" => ("e", "CEIr", "xiWKFT"),
        _ => ("", "", ""),
    };
    let mut words = command.words[at + 1..].iter();
    while let Some(word) = words.next() {
        if word == "-" {
            return fed.map(str::to_owned);
        }
        if let Some(long) = word.strip_prefix("--") {
            if javascript && JS_VALUED.contains(&word.as_str()) {
                words.next();
                continue;
            }
            match long.split_once('=') {
                Some(("eval" | "print", text)) if !text.is_empty() && javascript => {
                    return Some(text.to_owned());
                }
                None if matches!(long, "eval" | "print") && javascript => {
                    return words.next().cloned();
                }
                _ => {}
            }
            continue;
        }
        let Some(cluster) = word.strip_prefix('-') else {
            // deno's `eval CODE`, `deno run -` and `bun run -`; any other word is a script path
            // or a subcommand.
            if language == "deno" && word == "eval" {
                return words.last().cloned();
            }
            if matches!(language, "deno" | "bun")
                && word == "run"
                && words.as_slice().first().is_some_and(|word| word == "-")
            {
                return fed.map(str::to_owned);
            }
            return None;
        };
        if javascript {
            // `-e`, `-p`, `-pe`: the script is the next word; `-r MODULE` takes one too.
            if !cluster.is_empty() && cluster.chars().all(|c| matches!(c, 'e' | 'p')) {
                return words.next().cloned();
            }
            if JS_VALUED.contains(&word.as_str()) {
                words.next();
            }
            continue;
        }
        let mut letters = cluster.chars();
        while let Some(letter) = letters.next() {
            let rest = letters.as_str();
            if language == "python" && letter == 'm' {
                return None;
            }
            if code.contains(letter) {
                return if rest.is_empty() { words.next().cloned() } else { Some(rest.to_owned()) };
            }
            if valued.contains(letter) {
                if rest.is_empty() {
                    words.next();
                }
                break;
            }
            if attached.contains(letter) {
                break;
            }
            if language == "perl" && matches!(letter, 'l' | '0') {
                letters = rest.trim_start_matches(|c: char| c.is_ascii_digit()).chars();
            }
        }
    }
    fed.map(str::to_owned)
}

/// A shell call's commands that fall in the classes, or its inline scripts' contents, and the
/// scratch scripts it writes.
struct Seen<'a> {
    hit: Option<Hit<'a>>,
    scratch: Option<Scratch<'a>>,
    source: &'a Source,
}

struct Hit<'a> {
    key: String,
    time: String,
    /// Whether it is in the window asked for, else in the one before.
    now: bool,
    project: String,
    session: String,
    source: &'a Source,
    /// The pattern's index in the set, how many commands of the call it found, and the first
    /// such command cut short (empty for a kit command's pattern).
    counts: Vec<(usize, u64, String)>,
    /// The contents of an inline script, as a mask, and the call's start.
    inline: u32,
    text: String,
}

/// The newest call of a row, which the example names.
struct Newest<'a> {
    time: String,
    key: String,
    project: String,
    session: String,
    source: &'a Source,
    text: String,
}

#[derive(Default)]
struct Tally<'a> {
    calls: u64,
    /// The units of the calls in the window, the writing and running calls of scripts.
    spent: Spent,
    previous: u64,
    runs: u64,
    projects: HashMap<String, u64>,
    newest: Option<Newest<'a>>,
}

impl<'a> Tally<'a> {
    /// Counts `calls` of a project in the window or the one before, and their units in the
    /// window; `newest` builds the example when this call is the newest so far.
    fn add(
        &mut self,
        now: bool,
        (calls, spent): (u64, Spent),
        project: &str,
        at: (&str, &str),
        newest: impl FnOnce() -> Newest<'a>,
    ) {
        if now {
            self.calls += calls;
            self.spent.add(spent, 1.0);
            *self.projects.entry(project.to_owned()).or_default() += calls;
        } else {
            self.previous += calls;
        }
        if self.newest.as_ref().is_none_or(|kept| (&*kept.time, &*kept.key) < at) {
            self.newest = Some(newest());
        }
    }
}

#[derive(Serialize)]
struct Count {
    project: String,
    calls: u64,
}

#[derive(Serialize)]
struct Row {
    class: String,
    /// The covering kit command, its calls in the window, and the share of the class in the
    /// calls of both, in percent.
    kit: Option<&'static str>,
    /// The units of its calls, whole, and the part of them its outputs kept in context.
    units: u64,
    kept_units: u64,
    /// Some of its calls' transcripts could not be read for their units.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unread: bool,
    calls: u64,
    kit_calls: Option<u64>,
    share: Option<f64>,
    previous: u64,
    /// The change against the window before, in percent; None when it had none.
    change: Option<f64>,
    runs: Option<u64>,
    projects: Vec<Count>,
    example: Option<Example>,
}

pub(super) fn run(ctx: &Ctx, args: Args, scope: &Scope) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let start = args.since.start;
    let floor = start.saturating_sub(now.saturating_sub(start));
    let sources = sources(Some(floor))?;
    let patterns = &Patterns::new(&crate::gitea::hosts(ctx));
    let own = patterns.owner.len();
    let seen = transcripts::scan(&sources, None, scope.only(), |source, mut item| {
        if item.role != Role::Command || !wanted(&item, scope, Some(floor)) {
            return None;
        }
        let mut counts: Vec<(usize, u64, String)> = Vec::new();
        let mut inline_mask = 0;
        if item.shell {
            let call_vars = patterns.gitea_vars(&item.text);
            let commands = shell::split(&item.text);
            // The heredoc that feeds the command, itself or through a pipe.
            let mut fed: Option<&str> = None;
            for command in &commands {
                fed = if command.heredoc {
                    Some(&command.body)
                } else {
                    fed.filter(|_| command.piped)
                };
                if let Some(script) = inline(command, fed) {
                    inline_mask |= patterns.content(&script, "").mask;
                }
                let Some((text, found)) = patterns.matched(command, &call_vars) else { continue };
                for at in found {
                    match counts.iter_mut().find(|found| found.0 == at) {
                        Some(found) => found.1 += 1,
                        None => counts.push((
                            at,
                            1,
                            if at < own { cut(&text, 160) } else { String::new() },
                        )),
                    }
                }
            }
        }
        let inline = inline_mask;
        let hit = (!counts.is_empty() || inline != 0).then(|| Hit {
            key: item.key.clone(),
            now: seconds(&item.time).is_some_and(|time| time >= start),
            time: item.time.clone(),
            project: item.project.clone(),
            session: item.session.clone(),
            source,
            counts,
            inline,
            text: if inline != 0 { folded(&item.text, 160) } else { String::new() },
        });
        let scratch = scratch_of(source, &mut item, &|text, path| patterns.content(text, path));
        (hit.is_some() || scratch.is_some()).then_some(Seen { hit, scratch, source })
    });
    let mut hits: HashMap<String, Hit> = HashMap::new();
    let mut written = Vec::new();
    // The transcripts of the window's calls and scripts, read again for their units.
    let mut used = Vec::new();
    for found in seen {
        let scratch = found.scratch.as_ref();
        let wrote =
            scratch.is_some_and(|scratch| seconds(&scratch.time).is_some_and(|t| t >= start));
        if wrote || found.hit.as_ref().is_some_and(|hit| hit.now) {
            used.push(found.source);
        }
        written.extend(found.scratch);
        if let Some(hit) = found.hit {
            let newer = |kept: &Hit| {
                newer_copy((&hit.time, &hit.source.path), (&kept.time, &kept.source.path))
            };
            if hits.get(&hit.key).is_none_or(newer) {
                hits.insert(hit.key.clone(), hit);
            }
        }
    }
    let scripts = script_files(written);
    used.sort_by_key(|source| ptr::from_ref(*source) as usize);
    used.dedup_by(|a, b| ptr::eq(*a, *b));
    let home = home().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default();
    let spent = usage::spent(&used, &home);
    spent.warn();

    let mut classes: Vec<Tally> = CLASSES.iter().map(|_| Tally::default()).collect();
    let mut covers = vec![0u64; patterns.set.len()];
    let mut uncovered: HashMap<(String, String), Tally> = HashMap::new();
    for (key, hit) in &hits {
        let at = (hit.time.as_str(), key.as_str());
        let make = |text: &str| Newest {
            time: hit.time.clone(),
            key: key.clone(),
            project: hit.project.clone(),
            session: hit.session.clone(),
            source: hit.source,
            text: text.to_owned(),
        };
        // A class counts a call once: by its commands, else by an inline script's contents.
        let mut counted = [false; CLASSES.len()];
        for (found, count, text) in &hit.counts {
            if *found >= own {
                covers[*found] += if hit.now { *count } else { 0 };
                continue;
            }
            counted[patterns.owner[*found]] = true;
            let tally = &mut classes[patterns.owner[*found]];
            let units = spent.of([key.as_str()], hit.source);
            tally.add(hit.now, (*count, units), &hit.project, at, || make(text));
        }
        for ((class, tally), counted) in CLASSES.iter().zip(&mut classes).zip(counted) {
            if !counted && class.content.is_some_and(|bit| hit.inline >> bit & 1 == 1) {
                let units = spent.of([key.as_str()], hit.source);
                tally.add(hit.now, (1, units), &hit.project, at, || make(&hit.text));
                tally.runs += u64::from(hit.now);
            }
        }
    }
    for script in &scripts {
        let now = seconds(&script.time).is_some_and(|time| time >= start);
        let words = script.name.split(['-', '_', '.']).collect::<Vec<_>>();
        let (project, session, source) = match &script.origin {
            Some(Origin { project, session, source }) => (project.as_str(), session, *source),
            None => continue,
        };
        let make = || Newest {
            time: script.time.clone(),
            key: script.key.clone(),
            project: project.to_owned(),
            session: session.clone(),
            source,
            text: script.path.clone(),
        };
        let at = (script.time.as_str(), script.key.as_str());
        // A script costs the call that wrote it and the calls that ran it, each call once.
        let calls = script.ran.iter().map(String::as_str);
        let cost = spent.of(calls.chain([script.key.as_str()]), source);
        let mut covered = script.content.mask != 0;
        for (class, tally) in CLASSES.iter().zip(&mut classes) {
            let by_name = class.words.iter().any(|word| words.contains(word));
            let by_content = class.content.is_some_and(|bit| script.content.mask >> bit & 1 == 1);
            if by_name || by_content {
                covered = true;
                tally.add(now, (1, cost), project, at, make);
                tally.runs += if now { script.runs } else { 0 };
            }
        }
        if !covered {
            let id = (script.name.clone(), script.content.main.clone());
            let tally = uncovered.entry(id).or_default();
            tally.add(now, (1, cost), project, at, make);
            tally.runs += if now { script.runs } else { 0 };
        }
    }

    // The rows, with the examples' entry numbers read once for all of them.
    let build = |name: String, kit: Option<(&'static str, u64)>, runs: bool, tally: Tally| {
        let share =
            kit.map(|(_, kit)| tally.calls as f64 * 100.0 / (tally.calls + kit).max(1) as f64);
        let change = (tally.previous > 0)
            .then(|| (tally.calls as f64 - tally.previous as f64) * 100.0 / tally.previous as f64);
        let mut projects = tally.projects.into_iter().collect::<Vec<_>>();
        projects.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let example = tally.newest.map(|n| Example {
            time: n.time,
            project: n.project,
            agent: agent_name(n.source),
            file: n.source.path.clone(),
            session: session_of(n.source, n.session),
            entry: None,
            command: n.text,
            key: n.key,
        });
        Row {
            class: name,
            kit: kit.map(|(kit, _)| kit),
            units: tally.spent.total().round() as u64,
            kept_units: tally.spent.kept.round() as u64,
            unread: tally.spent.unread,
            calls: tally.calls,
            kit_calls: kit.map(|(_, kit)| kit),
            share,
            previous: tally.previous,
            change,
            runs: runs.then_some(tally.runs),
            projects: projects
                .into_iter()
                .map(|(project, calls)| Count { project, calls })
                .collect(),
            example,
        }
    };
    let mut rows = Vec::new();
    for (at, (class, tally)) in CLASSES.iter().zip(classes).enumerate() {
        let kit = Some((class.kit, covers[patterns.cover[at]]));
        let scripted = !class.words.is_empty() || class.content.is_some();
        rows.push(build(class.name.to_owned(), kit, scripted, tally));
    }
    // The most units first, then #234's order.
    rows.sort_by_key(|row| Reverse(row.units));
    let mut gaps = uncovered
        .into_iter()
        .filter(|(_, tally)| tally.calls > 0)
        .map(|((name, main), tally)| build(format!("{name} ({main})"), None, true, tally))
        .collect::<Vec<_>>();
    gaps.sort_by(|a, b| {
        let rank = |row: &Row| (row.units, row.calls, row.runs);
        rank(b).cmp(&rank(a)).then_with(|| a.class.cmp(&b.class))
    });
    let total = gaps.iter().map(|row| row.calls).sum::<u64>();
    let (mut gaps, rest) = limit(gaps, args.limit);
    let wanted = rows.iter().chain(&gaps).filter_map(|row| row.example.as_ref());
    let wanted = wanted.map(|example| (&example.file, Role::Command, &example.key));
    let numbers = numbers(&sources, wanted);
    for row in rows.iter_mut().chain(&mut gaps) {
        if let Some(example) = &mut row.example {
            let id = (example.file.clone(), Role::Command, example.key.clone());
            example.entry = numbers.get(&id).copied();
        }
    }
    let days = |from: u64, to: u64| {
        let day =
            |secs: u64| transcripts::utc(secs as i64 * 1000).get(..10).unwrap_or("").to_owned();
        format!("{}..{}", day(from), day(to))
    };
    let window = format!("{} against {}", days(start, now), days(floor, start));
    if ctx.json {
        return print_json(&json!({
            "classes": rows, "uncovered": gaps, "total": total, "rest": rest, "window": window,
            "project": scope.name(), "seen": scope.seen(), "read": sources.len()
        }));
    }
    if hits.is_empty() && scripts.is_empty() {
        println!("{}", scope.none("calls", sources.len()));
        return Ok(());
    }
    println!(
        "{:>6} {:>6} {:>6} {:>6} {:>6} {:<38} {:<21} projects, newest",
        "units", "calls", "share", "prev", "change", "class", "kit command"
    );
    for row in &rows {
        let kit = row.kit.unwrap_or_default();
        println!(
            "{:>6} {:>6} {} {:>6} {} {:<38} {kit:<21} {}",
            short(row.units as f64) + if row.unread { "?" } else { "" },
            row.calls,
            percent(row.share),
            row.previous,
            change(row),
            row.class,
            tail(row)
        );
    }
    println!(
        "{:>6} {:>6} {:>6} {:>6} {:>6} uncovered scripts: name (main import or command)",
        "units", "files", "runs", "prev", "change"
    );
    for row in &gaps {
        println!(
            "{:>6} {:>6} {:>6} {:>6} {} {:<38} {}",
            short(row.units as f64) + if row.unread { "?" } else { "" },
            row.calls,
            row.runs.unwrap_or_default(),
            row.previous,
            change(row),
            row.class,
            tail(row)
        );
    }
    let more = if rest > 0 { format!("; {rest} more names, raise --limit") } else { String::new() };
    println!("{total} scripts in no class, window {window}, {}{more}", scope.read(sources.len()));
    Ok(())
}

/// A shell command's program and its text from the program's word on: any `VAR=1`, `sudo`,
/// `timeout 30` or `do` before it left out, its path cut to the file name, and kit's global
/// flags (`--json`, `--project DIR`) left out after `kit`. None for a command without a program.
pub(super) fn from_program(command: &shell::Simple) -> Option<(String, String)> {
    let at = shell::program_at(&command.words)?;
    let (program, _) = shell::program(&command.words)?;
    let mut rest = command.words[at + 1..].iter().peekable();
    if program == "kit" {
        while let Some(flag) =
            rest.next_if(|w| *w == "--json" || *w == "--project" || w.starts_with("--project="))
        {
            if flag == "--project" {
                rest.next();
            }
        }
    }
    let mut text = program.clone();
    for word in rest {
        text.push(' ');
        text.push_str(word);
    }
    Some((program, text))
}

/// A share in percent, `-` where there is none.
fn percent(share: Option<f64>) -> String {
    share.map_or_else(|| format!("{:>6}", "-"), |share| format!("{share:>5.1}%"))
}

/// `+25%`, `-40%`, `new` where the window before had none, `-` where neither had.
fn change(row: &Row) -> String {
    let text = match row.change {
        Some(change) => format!("{change:+.0}%"),
        None if row.calls > 0 => "new".to_owned(),
        None => "-".to_owned(),
    };
    format!("{text:>6}")
}

/// Whether `text` uses any variable already holding `<gitea>/api/v1...`: either followed by `/`
/// (`$API/repos/...`, `API + "/..."`) or as a shell URL argument (`$URL`, `${URL}`).
fn uses_api_var(text: &str, api_vars: &[String]) -> bool {
    if api_vars.is_empty() {
        return false;
    }
    if text.match_indices('/').any(|(at, _)| {
        var_before(&text[..at], true).is_some_and(|var| api_vars.iter().any(|v| v == var))
    }) {
        return true;
    }
    api_vars.iter().any(|var| {
        let plain = format!("${var}");
        let braced = format!("${{{var}}}");
        text.contains(&braced)
            || text.match_indices(&plain).any(|(at, _)| {
                let after = text.as_bytes().get(at + plain.len()).copied();
                !after.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
    })
}

/// The identifier at the end of `text` (must start with a letter or `_`).
fn trailing_ident(text: &str) -> Option<&str> {
    let trimmed = text.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let name = &text[trimmed.len()..];
    name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_').then_some(name)
}

/// The variable name immediately before a URL suffix (`/` or `api/v1`):
/// `$VAR`, `${VAR}`, `${VAR%/}`, `${VAR}:3000`, `{VAR}`, `#{VAR}`, `VAR + "`, `VAR, "`, or
/// `VAR.rstrip(...) + "`. Without a leading slash (`slashed == false`), only braced
/// interpolation (`${VAR}api/v1`) and string concatenation (`VAR + "api/v1`) qualify.
fn var_before(before: &str, slashed: bool) -> Option<&str> {
    let mut s = before.trim_end();
    // Strip an explicit `:PORT` after a host variable (`https://${HOST}:3000/api/v1/`).
    if slashed
        && let Some((head, port)) = s.rsplit_once(':')
        && !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
    {
        s = head;
    }
    if let Some(rest) = s.strip_suffix(['"', '\'', '`']) {
        let rest = rest.trim_end();
        let rest = rest.strip_suffix(['+', ','])?.trim_end();
        let rest = if rest.ends_with(')')
            && let Some(dot) = rest.rfind('.')
        {
            rest[..dot].trim_end()
        } else {
            rest
        };
        return trailing_ident(rest);
    }
    if let Some(rest) = s.strip_suffix('}') {
        let rest = rest.trim_end_matches(['/', '%']);
        let name = trailing_ident(rest)?;
        let pre = &rest[..rest.len() - name.len()];
        return pre.ends_with('{').then_some(name);
    }
    if slashed {
        let name = trailing_ident(s)?;
        let pre = &s[..s.len() - name.len()];
        return pre.ends_with('$').then_some(name);
    }
    None
}

/// The top projects and the newest example of a row.
fn tail(row: &Row) -> String {
    let projects = row.projects.iter().take(3);
    let projects = projects.map(|top| format!("{} {}", top.project, top.calls));
    let mut line = projects.collect::<Vec<_>>().join(", ");
    if let Some(example) = &row.example {
        let time = example.time.get(..16).unwrap_or(&example.time).replacen('T', " ", 1);
        let at = place(&example.session, example.agent.as_deref(), example.entry);
        line = format!("{line} | {time} {at}");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns() -> Patterns {
        Patterns::new(&["gitea.example.com".to_owned(), "192.0.2.10".to_owned()])
    }

    fn matches_curl_api(p: &Patterns, shell_text: &str) -> bool {
        let vars = p.gitea_vars(shell_text);
        let api_at = p.api_command.expect("api command pattern");
        shell::split(shell_text)
            .iter()
            .filter_map(|cmd| p.matched(cmd, &vars))
            .any(|(_, found)| found.contains(&api_at))
    }

    #[test]
    fn gitea_api_counts_base_url_in_variable_without_regressing() {
        let p = patterns();

        // Direct Gitea URL still counts; non-Gitea /api/v1/ does not.
        assert!(matches_curl_api(&p, "curl -s https://gitea.example.com/api/v1/repos/o/r/pulls"));
        assert!(!matches_curl_api(&p, "curl -s https://crates.io/api/v1/crates/serde"));
        assert!(!matches_curl_api(&p, "curl -s http://127.0.0.1:8000/api/v1/users"));

        // Shell variable assigned a Gitea base URL (separate command, env prefix, or /api/v1).
        assert!(matches_curl_api(
            &p,
            "BASE=https://gitea.example.com && curl -s \"$BASE/api/v1/repos/o/r/pulls\""
        ));
        assert!(matches_curl_api(
            &p,
            "BASE=https://gitea.example.com curl -s \"${BASE}/api/v1/repos/o/r/pulls\""
        ));
        assert!(matches_curl_api(
            &p,
            "API=https://gitea.example.com/api/v1 && curl -s \"$API/repos/o/r/pulls\""
        ));
        assert!(matches_curl_api(
            &p,
            "URL=https://gitea.example.com/api/v1/repos/o/r/pulls && curl -s \"$URL\""
        ));
        assert!(matches_curl_api(
            &p,
            "HOST=gitea.example.com && curl -s \"https://${HOST}:3000/api/v1/repos/o/r/pulls\""
        ));
        // Unassigned Gitea-named env var.
        assert!(matches_curl_api(&p, "curl -s \"$GITEA/api/v1/repos/o/r/pulls\""));
        assert!(matches_curl_api(&p, "curl -s \"${GITEA_URL}/api/v1/repos/o/r/pulls\""));

        // Unrelated APP variable or comment mentioning Gitea must NOT count.
        assert!(!matches_curl_api(
            &p,
            "GITEA=https://gitea.example.com; APP=http://127.0.0.1:8000; curl -s \"$APP/api/v1/users\""
        ));
        assert!(!matches_curl_api(&p, "curl -s \"$APP_URL/api/v1/users\""));

        // Python and JS scripts with base URL in a variable.
        let py =
            "BASE = 'https://gitea.example.com'\nrequests.get(f'{BASE}/api/v1/repos/o/r/pulls')\n";
        assert_ne!(p.content(py, "check.py").mask & (1 << API), 0);

        let js =
            "const base = 'https://gitea.example.com:3000';\nfetch(`${base}/api/v1/repos/o/r`);\n";
        assert_ne!(p.content(js, "check.mjs").mask & (1 << API), 0);

        let py_concat =
            "BASE = 'https://gitea.example.com/'\nurl = BASE.rstrip('/') + '/api/v1/repos/o/r'\n";
        assert_ne!(p.content(py_concat, "check.py").mask & (1 << API), 0);

        // Script mentioning Gitea in a comment while calling a local /api/v1/ must NOT count.
        let non_gitea = "# repo: https://gitea.example.com/owner/app\n\
                         APP = 'http://127.0.0.1:8000'\n\
                         requests.get(f'{APP}/api/v1/health')\n";
        assert_eq!(p.content(non_gitea, "check.py").mask & (1 << API), 0);
    }
}
