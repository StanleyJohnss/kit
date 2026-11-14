//! Paths into a JSON value, for `--field PATH`: dotted keys, `[N]` (`[-1]` the last element),
//! `[]` for every element, and `"a.b"` for a key with dots or brackets: `checks[0].name`,
//! `items[].id`, `[0].ax`, `"en.US".title`. A leading `.` is allowed, as jq writes it, and `.`
//! alone is the whole value.

use std::fmt::Write as _;

use serde_json::Value;

/// One step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Key(String),
    /// From the end when negative.
    Index(i64),
    /// `[]`: every element of an array.
    Each,
}

/// A parsed path, with the text it came from for messages and `PATH: value` lines.
#[derive(Debug, Clone)]
pub struct Path {
    pub text: String,
    pub steps: Vec<Step>,
}

/// How many keys an error about a missing key lists.
const KEYS_SHOWN: usize = 20;

impl Path {
    /// Parses `text`; the error says what is wrong in one line.
    pub fn parse(text: &str) -> Result<Path, String> {
        let bad = |what: &str| format!("path {text:?}: {what}");
        if text.is_empty() {
            return Err("an empty path; `.` is the whole value".to_owned());
        }
        let mut steps = Vec::new();
        let mut rest = text.strip_prefix('.').unwrap_or(text);
        // Whether a key may start here: at the start and after a dot.
        let mut key_next = true;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix('[') {
                let end = after.find(']').ok_or_else(|| bad("`[` without `]`"))?;
                let inside = after[..end].trim();
                steps.push(match inside {
                    "" => Step::Each,
                    _ => Step::Index(inside.parse().map_err(|_| {
                        bad(&format!(
                            "[{inside}] is no index; use [N], [-1] or [], and \"key\" for a key"
                        ))
                    })?),
                });
                rest = &after[end + 1..];
                key_next = false;
            } else if let Some(after) = rest.strip_prefix('.') {
                if key_next || after.is_empty() || after.starts_with(['.', '[']) {
                    return Err(bad("an empty key"));
                }
                rest = after;
                key_next = true;
            } else if !key_next {
                return Err(bad("a key must follow a `.`"));
            } else if let Some(after) = rest.strip_prefix('"') {
                let (key, used) =
                    quoted(after).ok_or_else(|| bad("a `\"` without its closing one"))?;
                steps.push(Step::Key(key));
                rest = &after[used..];
                key_next = false;
            } else {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                steps.push(Step::Key(rest[..end].to_owned()));
                rest = &rest[end..];
                key_next = false;
            }
        }
        Ok(Path { text: text.to_owned(), steps })
    }

    /// Whether the path can reach more than one value: it has a `[]`.
    pub fn many(&self) -> bool {
        self.steps.contains(&Step::Each)
    }

    /// The values the path reaches in `value`, with the concrete path of each: one, or one per
    /// element for each `[]`. After a `[]`, an element the rest of the path does not fit, such
    /// as an object without the key, is skipped, so a key only some elements have still picks
    /// theirs. The error, when nothing is left, names where the path stopped and what is there:
    /// an object's keys, an array's length.
    pub fn select<'v>(&self, value: &'v Value) -> Result<Vec<(String, &'v Value)>, String> {
        let mut found = vec![(String::new(), value)];
        let mut each = false;
        for step in &self.steps {
            let mut next = Vec::new();
            let mut first_miss = None;
            for (at, value) in found {
                let hit = match (step, value) {
                    (Step::Each, Value::Array(items)) => {
                        let each = items.iter().enumerate();
                        next.extend(each.map(|(i, inner)| (format!("{at}[{i}]"), inner)));
                        continue;
                    }
                    (Step::Key(key), Value::Object(map)) => {
                        map.get(key).map(|inner| (join(&at, key), inner))
                    }
                    (Step::Index(index), Value::Array(items)) => {
                        at_index(items, *index).map(|(i, inner)| (format!("{at}[{i}]"), inner))
                    }
                    _ => None,
                };
                match hit {
                    Some(hit) => next.push(hit),
                    None if !each => return Err(miss(step, &at, value)),
                    None if first_miss.is_none() => first_miss = Some(miss(step, &at, value)),
                    None => {}
                }
            }
            if let (true, Some(miss)) = (next.is_empty(), first_miss) {
                return Err(miss);
            }
            each |= *step == Step::Each;
            found = next;
        }
        Ok(found)
    }
}

/// The element `index` points at, counting from the end when negative, with its index.
fn at_index(items: &[Value], index: i64) -> Option<(usize, &Value)> {
    let at = if index < 0 { items.len() as i64 + index } else { index };
    let at = usize::try_from(at).ok()?;
    Some((at, items.get(at)?))
}

/// Why `step` reaches nothing in `value` at `at`.
fn miss(step: &Step, at: &str, value: &Value) -> String {
    let here = if at.is_empty() { "the top" } else { at };
    match (step, value) {
        (Step::Key(key), Value::Object(map)) => {
            format!("no key {key:?} at {here}; keys: {}", keys(map))
        }
        (Step::Index(index), Value::Array(items)) => {
            format!("no [{index}] at {here}: {} items", items.len())
        }
        (step, value) => {
            let wanted = match step {
                Step::Key(key) => format!("key {key:?}"),
                Step::Index(index) => format!("[{index}]"),
                Step::Each => "[]".to_owned(),
            };
            format!("no {wanted} at {here}: it is {}", kind(value))
        }
    }
}

/// The text of a quoted key after its opening `"`, with `\"` and `\\` unescaped, and the bytes
/// it took, the closing quote included.
fn quoted(text: &str) -> Option<(String, usize)> {
    let mut key = String::new();
    let mut chars = text.char_indices();
    while let Some((at, char)) = chars.next() {
        match char {
            '"' => return Some((key, at + 1)),
            '\\' => key.push(chars.next()?.1),
            other => key.push(other),
        }
    }
    None
}

/// A key appended to a path, quoted when it holds what the syntax uses.
pub fn join(at: &str, key: &str) -> String {
    let plain = !key.is_empty() && !key.contains(['.', '[', ']', '"']);
    let key = match plain {
        true => key.to_owned(),
        false => format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\"")),
    };
    if at.is_empty() { key } else { format!("{at}.{key}") }
}

/// The first keys of an object, for an error.
fn keys(map: &serde_json::Map<String, Value>) -> String {
    if map.is_empty() {
        return "none".to_owned();
    }
    let shown: Vec<&str> = map.keys().take(KEYS_SHOWN).map(String::as_str).collect();
    match map.len().saturating_sub(KEYS_SHOWN) {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// What a value is, for an error.
pub fn kind(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(_) => "a bool".to_owned(),
        Value::Number(_) => "a number".to_owned(),
        Value::String(_) => "a string".to_owned(),
        Value::Array(items) => format!("an array of {}", items.len()),
        Value::Object(map) => format!("an object of {} keys", map.len()),
    }
}

/// A value as text: a string raw when `raw`, else quoted; anything else as compact JSON.
pub fn text(value: &Value, raw: bool) -> String {
    match value {
        Value::String(text) if raw => text.clone(),
        other => other.to_string(),
    }
}

/// The lines `paths` pick from `value`, each ending in a newline: a value per line, an element
/// of `[]` included, as `PATH: value` when there are several paths, PATH being the concrete
/// path (`stages[2].targets`) when any of them has `[]`. A string prints raw only
/// for one path without `[]`; elsewhere it prints as a JSON string, so a line break in it
/// cannot split a value over lines.
pub fn render(value: &Value, paths: &[Path]) -> Result<String, String> {
    let mut out = String::new();
    let raw = matches!(paths, [path] if !path.many());
    // With several paths and a `[]` among them, a line names the element it came from, since
    // the elements a path skips would otherwise shift one path's lines against another's.
    let concrete = paths.iter().any(Path::many);
    for path in paths {
        let values =
            path.select(value).map_err(|error| format!("--field {}: {error}", path.text))?;
        for (at, value) in values {
            if paths.len() > 1 {
                let label = match (concrete, at.is_empty()) {
                    (false, _) => path.text.as_str(),
                    (true, true) => ".",
                    (true, false) => at.as_str(),
                };
                let _ = write!(out, "{label}: ");
            }
            out.push_str(&text(value, raw));
            out.push('\n');
        }
    }
    Ok(out)
}
