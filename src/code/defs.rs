//! The definitions of a source file, for `kit code find`: Python by indentation, Rust and
//! TS/JS by braces, Markdown by headings as `kit docs` reads them. Each is a range of lines,
//! from its decorators, attributes and the comments right above it to its last line.

use std::sync::LazyLock;

use regex::Regex;

use crate::markdown;

/// A definition's first line, with what is right above it, its own first line and its last,
/// from 1.
pub type Def = (usize, usize, usize);

/// The languages whose definitions kit reads; any other file has none.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Python,
    Rust,
    Script,
    Markdown,
}

impl Kind {
    fn of(path: &str) -> Option<Kind> {
        let extension = path.rsplit_once('.').map_or("", |(_, extension)| extension);
        Some(match extension.to_ascii_lowercase().as_str() {
            "py" | "pyi" => Kind::Python,
            "rs" => Kind::Rust,
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Kind::Script,
            "md" | "markdown" => Kind::Markdown,
            _ => return None,
        })
    }
}

/// The definitions in `lines` of the file at `path`.
pub fn definitions(path: &str, lines: &[String]) -> Vec<Def> {
    match Kind::of(path) {
        Some(Kind::Python) => python(lines),
        Some(kind @ (Kind::Rust | Kind::Script)) => braced(kind, lines),
        // A section's own text, to its first subheading: a match there is in no subsection.
        Some(Kind::Markdown) => {
            let text = lines.join("\n");
            markdown::outline(&text)
                .iter()
                .map(|heading| (heading.line, heading.line, heading.own_last))
                .collect()
        }
        None => Vec::new(),
    }
}

/// The innermost of `definitions` that holds `line`.
pub fn around(definitions: &[Def], line: usize) -> Option<Def> {
    let holding = definitions.iter().filter(|(from, _, to)| (*from..=*to).contains(&line));
    holding.min_by_key(|(from, _, to)| to - from).copied()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Python's `def`, `async def` and `class` blocks: to the last line indented deeper, with
/// the decorators and comments right above. Lines inside brackets or a triple-quoted string
/// continue the line before, whatever their indent.
fn python(lines: &[String]) -> Vec<Def> {
    let continued = python_continued(lines);
    // A line that ends no block: blank, a continuation or a comment.
    let loose = |at: usize| {
        let text = lines[at].trim_start();
        text.is_empty() || continued[at] || text.starts_with('#')
    };
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let text = line.trim_start();
        let opens = ["def ", "async def ", "class "].iter().any(|word| text.starts_with(word));
        if continued[at] || !opens {
            continue;
        }
        let depth = indent(line);
        let after =
            (at + 1..lines.len()).find(|&next| !loose(next) && indent(&lines[next]) <= depth);
        let after = after.unwrap_or(lines.len());
        // The last line of the body: not blank, and not a comment back at the def's indent.
        let last = (at..after)
            .rev()
            .find(|&end| {
                let text = lines[end].trim_start();
                end == at
                    || continued[end]
                    || (!text.is_empty()
                        && !(text.starts_with('#') && indent(&lines[end]) <= depth))
            })
            .unwrap_or(at);
        let mut first = at;
        while first > 0 {
            let above = first - 1;
            let text = lines[above].trim_start();
            if !continued[above] && (text.starts_with('@') || text.starts_with('#')) {
                first = above;
                continue;
            }
            // The arguments of a decorator over several lines.
            let start = (0..=above).rev().find(|&at| !continued[at]).unwrap_or(0);
            if continued[above] && lines[start].trim_start().starts_with('@') {
                first = start;
                continue;
            }
            break;
        }
        found.push((first + 1, at + 1, last + 1));
    }
    found
}

/// Whether each line starts inside brackets or a triple-quoted string.
fn python_continued(lines: &[String]) -> Vec<bool> {
    let mut quote: Option<&str> = None;
    let mut depth = 0usize;
    let mut continued = Vec::with_capacity(lines.len());
    for line in lines {
        continued.push(quote.is_some() || depth > 0);
        let mut rest = line.as_str();
        while !rest.is_empty() {
            if let Some(close) = quote {
                match rest.find(close) {
                    Some(at) => {
                        rest = &rest[at + 3..];
                        quote = None;
                    }
                    None => break,
                }
                continue;
            }
            if let Some(open) = ["\"\"\"", "'''"].into_iter().find(|open| rest.starts_with(open)) {
                quote = Some(open);
                rest = &rest[3..];
                continue;
            }
            let mut chars = rest.chars();
            let c = chars.next().unwrap_or_default();
            match c {
                '#' => break,
                '"' | '\'' => {
                    // A string on one line, with its escapes.
                    let mut escaped = false;
                    let end = chars.as_str().char_indices().find(|&(_, next)| {
                        let closes = !escaped && next == c;
                        escaped = !escaped && next == '\\';
                        closes
                    });
                    let Some((end, _)) = end else { break };
                    rest = &rest[1 + end + 1..];
                    continue;
                }
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            rest = chars.as_str();
        }
    }
    continued
}

/// A definition's first line in Rust: `fn`, `impl`, `struct` and the rest, after `pub` and
/// the qualifiers.
static RUST: LazyLock<Regex> = LazyLock::new(|| {
    let qualifiers = r#"(?:(?:default|async|const|unsafe|extern(?:\s+"[^"]*")?)\s+)*"#;
    let items = r"(?:(?:fn|impl|struct|enum|trait|mod|union|type|static|const)\b|macro_rules!)";
    Regex::new(&format!(r"^\s*(?:pub(?:\([^)]*\))?\s+)?{qualifiers}{items}")).expect("valid regex")
});

/// A definition's first line in TS or JS: a function, class, interface, enum, type or
/// namespace; a `const` that holds a function, an object or an array; a method; a test block.
static SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    let lead = r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?";
    let items = r"(?:function\b|class\b|interface\b|enum\b|namespace\b|type\s+[\w$]+)";
    let value =
        r"(?:const|let|var)\s+[\w$]+[^=]*=\s*(?:async\s+)?(?:function\b|\(|[\w$]+\s*=>|<|\{|\[)";
    let method = r"(?:(?:public|private|protected|static|readonly|async|override|get|set)\s+)*\*?([\w$#]+)\s*(?:<[^>]*>)?\s*\(.*\)\s*(?::[^{]*)?\{\s*$";
    let test = r"(?:test|it|describe|beforeEach|afterEach|beforeAll|afterAll)(?:\.\w+)*\(";
    Regex::new(&format!(r"{lead}(?:{items}|{value})|^\s*{test}|^\s*{method}")).expect("valid regex")
});

/// Words a method's name may not be: the statements that look like one.
const STATEMENTS: [&str; 12] = [
    "if", "for", "while", "switch", "catch", "return", "function", "else", "do", "with", "new",
    "await",
];

/// The starts of a TS/JS line that continues the line before.
const LEADS: [&str; 14] = ["|", "&", ".", "?", ":", "+", "-", "*", "/", "%", "=", ">", "^", ","];

/// Rust and TS/JS definitions: from a definition's first line to where its braces close, or
/// to a `;` before any brace; in TS/JS also to the first line that ends outside every bracket
/// and continues nothing, by its end or the next line's start.
fn braced(kind: Kind, lines: &[String]) -> Vec<Def> {
    let (code, inside) = stripped(kind, lines);
    let mut found = Vec::new();
    for (at, line) in code.iter().enumerate() {
        if inside[at] {
            continue;
        }
        let opens = match kind {
            Kind::Rust => RUST.is_match(line),
            _ => SCRIPT.captures(line).is_some_and(|found| {
                found.get(1).is_none_or(|name| !STATEMENTS.contains(&name.as_str()))
            }),
        };
        let Some(last) = opens.then(|| block_end(kind, &code, at)).flatten() else { continue };
        // The attributes, decorators and comments right above, doc comments' inner lines too.
        let mut first = at;
        while first > 0 {
            let text = lines[first - 1].trim_start();
            let attribute = ["#[", "//", "@", "/*", "*"].iter().any(|lead| text.starts_with(lead));
            if attribute {
                first -= 1;
                continue;
            }
            // The lines of an attribute over several, from `#[cfg(any(` to `))]`.
            match attribute_head(&code, first - 1) {
                Some(head) => first = head,
                None => break,
            }
        }
        found.push((first + 1, at + 1, last + 1));
    }
    found
}

/// The first line of the attribute over several lines that ends at `end`: the line from which
/// the brackets close by `end`, when it starts with `#[`, within 30 lines.
fn attribute_head(code: &[String], end: usize) -> Option<usize> {
    if !code[end].trim_end().ends_with(']') {
        return None;
    }
    // The brackets that close from here down to `end`, less those that open.
    let mut open = 0isize;
    for at in (end.saturating_sub(30)..=end).rev() {
        for c in code[at].chars() {
            match c {
                '(' | '[' | '{' => open -= 1,
                ')' | ']' | '}' => open += 1,
                _ => {}
            }
        }
        if open <= 0 {
            return (open == 0 && code[at].trim_start().starts_with("#[")).then_some(at);
        }
    }
    None
}

/// The last line of the definition that starts at `at`, None when no brace or end comes
/// within 30 lines.
fn block_end(kind: Kind, code: &[String], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut braced = false;
    for (end, line) in code.iter().enumerate().skip(at) {
        for c in line.chars() {
            match c {
                '{' | '(' | '[' => {
                    depth += 1;
                    braced |= c == '{';
                }
                '}' | ')' | ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && braced {
                        return Some(end);
                    }
                }
                ';' if depth == 0 => return Some(end),
                _ => {}
            }
        }
        let text = line.trim_end();
        let continues =
            ["=", ">", ",", "(", "|", "&", "?", ":", "{"].iter().any(|tail| text.ends_with(tail));
        if kind == Kind::Script && depth == 0 && !continues && !text.trim().is_empty() {
            // A next line that starts with an operator or `.` continues this one: `| B`,
            // `&& ready`, `.then(next)`.
            let next =
                code[end + 1..].iter().map(|line| line.trim_start()).find(|line| !line.is_empty());
            if !next.is_some_and(|next| LEADS.iter().any(|lead| next.starts_with(lead))) {
                return Some(end);
            }
        }
        if !braced && end >= at + 30 {
            return None;
        }
    }
    braced.then(|| code.len() - 1)
}

/// Each line with its comments and the insides of its strings left out, and whether it
/// starts inside a block comment or a string.
fn stripped(kind: Kind, lines: &[String]) -> (Vec<String>, Vec<bool>) {
    #[derive(PartialEq)]
    enum State {
        Code,
        Comment,
        Text(char),
        /// A Rust raw string, which ends at a quote and this many `#`.
        Raw(usize),
    }
    let mut state = State::Code;
    let mut code = Vec::with_capacity(lines.len());
    let mut inside = Vec::with_capacity(lines.len());
    for line in lines {
        inside.push(state != State::Code);
        let chars: Vec<char> = line.chars().collect();
        let mut kept = String::new();
        let mut at = 0;
        while at < chars.len() {
            let c = chars[at];
            let next = chars.get(at + 1).copied();
            match state {
                State::Comment => {
                    if c == '*' && next == Some('/') {
                        state = State::Code;
                        at += 1;
                    }
                }
                State::Text(quote) => {
                    if c == '\\' {
                        at += 1;
                    } else if c == quote {
                        kept.push(c);
                        state = State::Code;
                    }
                }
                State::Raw(hashes) => {
                    let closes = chars[at + 1..].iter().take(hashes).filter(|&&c| c == '#');
                    if c == '"' && closes.count() == hashes {
                        kept.push(c);
                        state = State::Code;
                        at += hashes;
                    }
                }
                State::Code => match c {
                    '/' if next == Some('/') => break,
                    '/' if next == Some('*') => {
                        state = State::Comment;
                        at += 1;
                    }
                    'r' if kind == Kind::Rust && raw(&chars, at).is_some() => {
                        let hashes = raw(&chars, at).unwrap_or_default();
                        kept.push('"');
                        state = State::Raw(hashes);
                        at += hashes + 1;
                    }
                    '"' | '`' => {
                        kept.push(c);
                        state = State::Text(c);
                    }
                    '\'' if kind == Kind::Script => {
                        kept.push(c);
                        state = State::Text(c);
                    }
                    '\'' => {
                        // A char literal, `'x'` or `'\n'`; else a lifetime or a label.
                        if next == Some('\\') {
                            let close = chars[at + 2..].iter().take(10).position(|&c| c == '\'');
                            at += close.map_or(0, |close| close + 2);
                        } else if chars.get(at + 2) == Some(&'\'') {
                            at += 2;
                        }
                    }
                    _ => kept.push(c),
                },
            }
            at += 1;
        }
        // Only Rust strings and JS template literals run on to the next line.
        if kind == Kind::Script && matches!(state, State::Text('"' | '\'')) {
            state = State::Code;
        }
        code.push(kept);
    }
    (code, inside)
}

/// The `#` count of the Rust raw string whose `r` is at `at`: `r"`, `r#"` or `br"`, after no
/// other part of a name.
fn raw(chars: &[char], at: usize) -> Option<usize> {
    let name = |at: usize| chars[at].is_alphanumeric() || chars[at] == '_';
    let after_name = match at {
        0 => false,
        1 => name(0) && chars[0] != 'b',
        _ => name(at - 1) && (chars[at - 1] != 'b' || name(at - 2)),
    };
    let hashes = chars[at + 1..].iter().take_while(|&&c| c == '#').count();
    (!after_name && chars.get(at + 1 + hashes) == Some(&'"')).then_some(hashes)
}
