//! Paths into a JSON value: dotted keys, `[N]` (`[-1]` the last element), `[]` for every
//! element, and `"a.b"` for a key with dots or brackets: `components.schemas.User`,
//! `items[].id`, `"en.US".title`. A leading `.` is allowed, as jq writes it, and `.` alone is
//! the whole value.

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

/// A parsed path, with the text it came from for messages.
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
                if key_next || after.is_empty() || after.starts_with('.') {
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
        if key_next && !steps.is_empty() {
            return Err(bad("an empty key"));
        }
        Ok(Path { text: text.to_owned(), steps })
    }

    /// The values the path reaches in `value`, with the concrete path of each: one, or one per
    /// element for each `[]`. The error names where the path stopped and what is there: an
    /// object's keys, an array's length.
    pub fn select<'v>(&self, value: &'v Value) -> Result<Vec<(String, &'v Value)>, String> {
        let mut found = vec![(String::new(), value)];
        for step in &self.steps {
            let mut next = Vec::new();
            for (at, value) in found {
                let here = if at.is_empty() { "the top".to_owned() } else { at.clone() };
                match (step, value) {
                    (Step::Key(key), Value::Object(map)) => match map.get(key) {
                        Some(inner) => next.push((join(&at, key), inner)),
                        None => {
                            return Err(format!("no key {key:?} at {here}; keys: {}", keys(map)));
                        }
                    },
                    (Step::Index(index), Value::Array(items)) => {
                        let len = items.len() as i64;
                        let at_index = if *index < 0 { len + index } else { *index };
                        match usize::try_from(at_index).ok().and_then(|i| items.get(i)) {
                            Some(inner) => next.push((format!("{at}[{at_index}]"), inner)),
                            None => {
                                return Err(format!("no [{index}] at {here}: {len} items"));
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
                        return Err(format!("no {wanted} at {here}: it is {}", kind(value)));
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
    let more = map.len().saturating_sub(KEYS_SHOWN);
    let more = match more {
        0 => String::new(),
        n => format!(" and {n} more (--shape lists them)"),
    };
    format!("{}{more}", shown.join(", "))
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
