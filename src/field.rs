//! `--field PATH`: fields picked from a command's JSON and printed as text. The path syntax is
//! dotted keys and array indexes, `[]` for every element: `checks[0].name`, `items[].id`,
//! `[0].ax`.

use std::fmt::Write as _;

use serde_json::Value;

/// One step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Key(String),
    Index(usize),
    /// `[]`: every element of an array.
    Each,
}

/// A parsed path, with the text it came from for messages and `PATH: value` lines.
#[derive(Debug, Clone)]
pub struct Path {
    pub text: String,
    pub steps: Vec<Step>,
}

impl Path {
    /// Parses `text`; the error says what is wrong in one line.
    pub fn parse(text: &str) -> Result<Path, String> {
        let mut steps = Vec::new();
        let mut rest = text;
        // Whether a key may start here: at the start and after a dot.
        let mut key_next = true;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix('[') {
                let end = after.find(']').ok_or_else(|| format!("{text:?}: `[` without `]`"))?;
                let inside = &after[..end];
                steps.push(match inside {
                    "" => Step::Each,
                    _ => {
                        Step::Index(inside.parse().map_err(|_| {
                            format!("{text:?}: [{inside}] is no index; use [N] or []")
                        })?)
                    }
                });
                rest = &after[end + 1..];
                key_next = false;
            } else if let Some(after) = rest.strip_prefix('.') {
                if key_next || after.is_empty() || after.starts_with(['.', '[']) {
                    return Err(format!("{text:?}: an empty key"));
                }
                rest = after;
                key_next = true;
            } else if key_next {
                let end = rest.find(['.', '[']).unwrap_or(rest.len());
                steps.push(Step::Key(rest[..end].to_owned()));
                rest = &rest[end..];
                key_next = false;
            } else {
                return Err(format!("{text:?}: a key must follow a `.`"));
            }
        }
        if steps.is_empty() {
            return Err("an empty path".to_owned());
        }
        Ok(Path { text: text.to_owned(), steps })
    }

    /// The values the path reaches in `value`: one, or one per element for each `[]`. The error
    /// names where the path stopped and what is there: an object's keys, an array's length.
    pub fn select<'v>(&self, value: &'v Value) -> Result<Vec<&'v Value>, String> {
        let mut found = vec![(String::new(), value)];
        for step in &self.steps {
            let mut next = Vec::new();
            for (at, value) in found {
                let here = if at.is_empty() { "the top".to_owned() } else { format!("{at:?}") };
                match (step, value) {
                    (Step::Key(key), Value::Object(map)) => match map.get(key) {
                        Some(inner) => next.push((join(&at, key), inner)),
                        None => {
                            let keys: Vec<&str> = map.keys().map(String::as_str).collect();
                            let keys =
                                if keys.is_empty() { "none".into() } else { keys.join(", ") };
                            return Err(format!("no key {key:?} at {here}; keys: {keys}"));
                        }
                    },
                    (Step::Index(index), Value::Array(items)) => match items.get(*index) {
                        Some(inner) => next.push((format!("{at}[{index}]"), inner)),
                        None => {
                            return Err(format!("no [{index}] at {here}: {} items", items.len()));
                        }
                    },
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
        Ok(found.into_iter().map(|(_, value)| value).collect())
    }
}

fn join(at: &str, key: &str) -> String {
    if at.is_empty() { key.to_owned() } else { format!("{at}.{key}") }
}

fn kind(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(_) => "a bool".to_owned(),
        Value::Number(_) => "a number".to_owned(),
        Value::String(_) => "a string".to_owned(),
        Value::Array(items) => format!("an array of {}", items.len()),
        Value::Object(_) => "an object".to_owned(),
    }
}

/// A value as text: a string raw, anything else as compact JSON.
pub fn text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The lines `paths` pick from `value`, each ending in a newline: a value per line, an element
/// of `[]` included, as `PATH: value` when there are several paths.
pub fn render(value: &Value, paths: &[Path]) -> Result<String, String> {
    let mut out = String::new();
    for path in paths {
        let values =
            path.select(value).map_err(|error| format!("--field {}: {error}", path.text))?;
        for value in values {
            if paths.len() > 1 {
                let _ = write!(out, "{}: ", path.text);
            }
            out.push_str(&text(value));
            out.push('\n');
        }
    }
    Ok(out)
}
