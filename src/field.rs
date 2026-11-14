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
    /// element for each `[]`. The error names where the path stopped and what is there: an
    /// object's keys, an array's length.
    pub fn select<'v>(&self, value: &'v Value) -> Result<Vec<(String, &'v Value)>, String> {
        let mut found = vec![(String::new(), value)];
        for step in &self.steps {
            let mut next = Vec::new();
            for (at, value) in found {
                let here = || if at.is_empty() { "the top".to_owned() } else { at.clone() };
                match (step, value) {
                    (Step::Key(key), Value::Object(map)) => match map.get(key) {
                        Some(inner) => next.push((join(&at, key), inner)),
                        None => {
                            let (here, keys) = (here(), keys(map));
                            return Err(format!("no key {key:?} at {here}; keys: {keys}"));
                        }
                    },
                    (Step::Index(index), Value::Array(items)) => {
                        let len = items.len() as i64;
                        let at_index = if *index < 0 { len + index } else { *index };
                        match usize::try_from(at_index).ok().and_then(|i| items.get(i)) {
                            Some(inner) => next.push((format!("{at}[{at_index}]"), inner)),
                            None => {
                                return Err(format!("no [{index}] at {}: {len} items", here()));
                            }
                        }
                    }
                    (Step::Each, Value::Array(items)) => next.extend(
                        items.iter().enumerate().map(|(i, inner)| (format!("{at}[{i}]"), inner)),
                    ),
                    (step, value) => {
                        let wanted = match step {
                            Step::Key(key) => format!("key {key:?}"),
                            Step::Index(index) => format!("[{index}]"),
                            Step::Each => "[]".to_owned(),
                        };
                        return Err(format!("no {wanted} at {}: it is {}", here(), kind(value)));
                    }
                }
            }
            found = next;
        }
        Ok(found)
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
/// of `[]` included, as `PATH: value` when there are several paths. A string prints raw only
/// for one path without `[]`; elsewhere it prints as a JSON string, so a line break in it
/// cannot split a value over lines.
pub fn render(value: &Value, paths: &[Path]) -> Result<String, String> {
    let mut out = String::new();
    let raw = matches!(paths, [path] if !path.many());
    for path in paths {
        let values =
            path.select(value).map_err(|error| format!("--field {}: {error}", path.text))?;
        for (_, value) in values {
            if paths.len() > 1 {
                let _ = write!(out, "{}: ", path.text);
            }
            out.push_str(&text(value, raw));
            out.push('\n');
        }
    }
    Ok(out)
}
