//! `kit json`: values, the shape and the key differences of JSON and TOML, from a file, stdin
//! or a file in a git revision, in place of `python3 -c 'import json…'` one-liners and
//! `git show REV:F | python3`.

use std::collections::BTreeMap;
use std::io::Read;
use std::process::Command;

use anyhow::{Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use crate::field::{self, Path};
use crate::output::{print_json, size, usage};
use crate::{Ctx, output};

#[derive(clap::Args)]
pub struct Args {
    /// A JSON or TOML file, `-` for stdin, or REV:PATH for a file as it is in a git revision.
    #[arg(value_name = "SOURCE", required_unless_present = "keys_diff")]
    source: Option<String>,
    /// What to print: `a.b`, `items[].id`, `list[0]`, `list[-1]`, `"key.with.dots".x`
    /// [default: the whole value].
    #[arg(value_name = "PATH")]
    paths: Vec<String>,
    /// Print the keys, types and sizes under each path instead of the values.
    #[arg(long)]
    shape: bool,
    /// Print the keys of the object at each path, one per line; of an array of objects, the
    /// keys any of them has.
    #[arg(long, conflicts_with_all = ["shape", "keys_diff"])]
    keys: bool,
    /// Compare the nested keys of two sources, such as locale files; exits 1 when one has keys
    /// the other lacks.
    #[arg(long, num_args = 2, value_names = ["A", "B"], conflicts_with_all = ["source", "shape"])]
    keys_diff: Option<Vec<String>>,
    /// Read the input as this format instead of choosing by the extension or the text.
    #[arg(long, value_enum)]
    format: Option<Format>,
    /// Stop the text at N bytes (0 for all); the last line says what was cut.
    #[arg(long, value_name = "N", default_value_t = LIMIT)]
    max_bytes: u64,
}

/// The default limit, half of `kit docs show`'s: a value is denser than prose.
const LIMIT: u64 = 8_192;

/// The widest path column `--shape` pads to.
const WIDE: usize = 40;

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Format {
    Json,
    Toml,
}

pub fn run(ctx: &Ctx, args: Args) -> Result<()> {
    let paths = args.paths.iter().map(|text| Path::parse(text).map_err(usage));
    let mut paths = paths.collect::<Result<Vec<Path>>>()?;
    if let Some(pair) = &args.keys_diff {
        if !paths.is_empty() {
            return Err(usage("--keys-diff takes no PATH: it compares the whole of A and B"));
        }
        return keys_diff(ctx, &args, &pair[0], &pair[1]);
    }
    let source = args.source.as_deref().expect("clap requires SOURCE");
    let (value, format) = load(ctx, source, args.format)?;
    if paths.is_empty() {
        paths.push(Path::parse(".").expect("the whole value"));
    }
    let mut picked = Vec::new();
    for path in &paths {
        let found = path.select(&value).map_err(|error| anyhow!("{source}: {error}"))?;
        picked.push((path, found));
    }
    if args.shape {
        let mut rows = Vec::new();
        for (path, found) in &picked {
            let mut shape = Shape::default();
            found.iter().for_each(|(_, value)| shape.add(value));
            let root = if path.steps.is_empty() { "." } else { path.text.as_str() };
            shape.rows(root, None, &mut rows);
        }
        if ctx.json {
            return print_json(&rows);
        }
        let wide = rows.iter().map(|row| row.path.chars().count()).max().unwrap_or(0).min(WIDE);
        let text: String =
            rows.iter().map(|row| format!("{:wide$}  {}\n", row.path, row.shape)).collect();
        return print_bounded(&text, args.max_bytes, "a deeper PATH");
    }
    if args.keys {
        let mut keys = std::collections::BTreeSet::new();
        let mut empty: Vec<&str> = Vec::new();
        for (path, found) in &picked {
            let mut objects = 0;
            for (_, value) in found {
                let items = match value {
                    Value::Array(items) => items.iter().collect(),
                    other => vec![*other],
                };
                for item in items {
                    if let Value::Object(map) = item {
                        objects += 1;
                        keys.extend(map.keys().map(String::as_str));
                    }
                }
            }
            if objects == 0 {
                empty.push(path.text.as_str());
            }
        }
        if !empty.is_empty() {
            let at = empty.join(", ");
            bail!("{source}: no keys at {at}: not an object or an array of objects");
        }
        if ctx.json {
            return print_json(&keys);
        }
        let text: String = keys.iter().map(|key| format!("{key}\n")).collect();
        return print_bounded(&text, args.max_bytes, "a deeper PATH");
    }
    if ctx.json {
        let values: Vec<Picked> = picked
            .iter()
            .flat_map(|(_, found)| found.iter())
            .map(|(at, value)| Picked {
                path: if at.is_empty() { "." } else { at.as_str() },
                value,
            })
            .collect();
        return print_json(&Values { source, format, values });
    }
    // One PATH without `[]` prints its value whole, pretty and a string raw, as `--field`
    // does; otherwise each value is a line of compact JSON, after its concrete path when there
    // are several PATHs, so a line break in a string cannot split it.
    let several = picked.len() > 1 || picked[0].0.many();
    let mut text = String::new();
    for (_, found) in &picked {
        for (at, value) in found {
            if picked.len() > 1 {
                text.push_str(if at.is_empty() { "." } else { at });
                text.push_str(": ");
            }
            match value {
                Value::Array(_) | Value::Object(_) if !several => {
                    text.push_str(&serde_json::to_string_pretty(value)?)
                }
                other => text.push_str(&field::text(other, !several)),
            }
            text.push('\n');
        }
    }
    print_bounded(&text, args.max_bytes, "--shape for the structure, or a PATH")
}

#[derive(Serialize)]
struct Values<'a> {
    source: &'a str,
    format: Format,
    values: Vec<Picked<'a>>,
}

#[derive(Serialize)]
struct Picked<'a> {
    path: &'a str,
    value: &'a Value,
}

/// Prints `text` up to `limit` bytes in whole lines, the first line at least in part, and then
/// a line saying how much was cut and how to see it.
fn print_bounded(text: &str, limit: u64, narrower: &str) -> Result<()> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    if limit == 0 || text.len() <= limit {
        print!("{text}");
        return Ok(());
    }
    let limit = (0..=limit).rev().find(|&at| text.is_char_boundary(at)).unwrap_or(0);
    let end = text[..limit].rfind('\n').map_or(limit, |at| at + 1);
    let shown = &text[..end];
    print!("{shown}");
    if !shown.ends_with('\n') {
        println!();
    }
    let left = (text.len() - end) as u64;
    let lines = text[end..].lines().count();
    println!(
        "[cut at the {} limit, {} in {lines} lines left: --max-bytes {} prints all; {narrower}]",
        size(limit as u64),
        size(left),
        text.len()
    );
    Ok(())
}

/// The value a source holds and the format it was read as.
fn load(ctx: &Ctx, source: &str, format: Option<Format>) -> Result<(Value, Format)> {
    let (name, text) = read(ctx, source)?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.trim().is_empty() {
        return Err(anyhow!("{source}: no input, the text is empty"));
    }
    let by_name = match name.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()) {
        Some(ext) if ext == "toml" => Some(Format::Toml),
        Some(ext) if ["json", "jsonl", "ndjson", "geojson", "har"].contains(&ext.as_str()) => {
            Some(Format::Json)
        }
        _ => None,
    };
    match format.or(by_name) {
        Some(Format::Json) => {
            Ok((json(text).map_err(|error| anyhow!("{source}: {error}"))?, Format::Json))
        }
        Some(Format::Toml) => {
            Ok((toml(text).map_err(|error| anyhow!("{source}: {error}"))?, Format::Toml))
        }
        // Neither the flag nor the name says: JSON, else TOML, and the error of the one the
        // text looks like.
        None => match json(text) {
            Ok(value) => Ok((value, Format::Json)),
            Err(json) => match toml(text) {
                Ok(value) => Ok((value, Format::Toml)),
                Err(toml) => {
                    let looks_json = text.trim_start().starts_with(['{', '[', '"']);
                    let error = if looks_json { json } else { toml };
                    Err(anyhow!("{source}: neither JSON nor TOML: {error}"))
                }
            },
        },
    }
}

/// The name the format is chosen by and the text of a source: a file, stdin, or REV:PATH read
/// through git from the current directory.
fn read(ctx: &Ctx, source: &str) -> Result<(String, String)> {
    if source == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).map_err(|error| anyhow!("stdin: {error}"))?;
        return Ok((String::new(), text));
    }
    let file = ctx.start.join(source);
    if file.exists() {
        let text =
            std::fs::read_to_string(&file).map_err(|error| usage(format!("{source}: {error}")))?;
        return Ok((source.to_owned(), text));
    }
    let Some((rev, inner)) =
        source.split_once(':').filter(|(rev, inner)| !rev.is_empty() && !inner.is_empty())
    else {
        return Err(usage(format!("{source}: no such file; a file in a revision is REV:PATH")));
    };
    if rev.starts_with('-') {
        return Err(usage(format!("{source}: a revision cannot start with `-`")));
    }
    let output = Command::new("git")
        .args(["show", "--end-of-options"])
        .arg(source)
        .current_dir(&ctx.start)
        .output()
        .map_err(|error| output::missing(format!("git: {error}")))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let error = error.lines().next().unwrap_or("git show failed").trim_start_matches("fatal: ");
        return Err(output::foreign_usage(format!("{rev}:{inner}"), error));
    }
    let text =
        String::from_utf8(output.stdout).map_err(|_| usage(format!("{source}: not UTF-8")))?;
    Ok((inner.to_owned(), text))
}

/// One JSON value, or an array of the values of JSON Lines.
fn json(text: &str) -> Result<Value, String> {
    let mut values = Vec::new();
    for value in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        values.push(value.map_err(|error| error.to_string())?);
    }
    match values.len() {
        0 => Err("no JSON value".to_owned()),
        1 => Ok(values.pop().expect("one value")),
        _ => Ok(Value::Array(values)),
    }
}

/// A TOML document as JSON, dates as their text.
fn toml(text: &str) -> Result<Value, String> {
    let table: toml::Table = toml::from_str(text).map_err(|error| {
        // The first line says where, the last what; the snippet between is noise here.
        let error = error.to_string();
        let lines: Vec<&str> = error.lines().filter(|line| !line.trim().is_empty()).collect();
        match lines.as_slice() {
            [first, .., last] => format!("{first}: {last}"),
            _ => error.trim().to_owned(),
        }
    })?;
    Ok(from_toml(toml::Value::Table(table)))
}

fn from_toml(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Integer(number) => Value::from(number),
        toml::Value::Float(number) => serde_json::Number::from_f64(number)
            .map_or_else(|| Value::String(number.to_string()), Value::Number),
        toml::Value::Boolean(flag) => Value::Bool(flag),
        toml::Value::Datetime(date) => Value::String(date.to_string()),
        toml::Value::Array(items) => Value::Array(items.into_iter().map(from_toml).collect()),
        toml::Value::Table(table) => {
            Value::Object(table.into_iter().map(|(key, value)| (key, from_toml(value))).collect())
        }
    }
}

/// The types and sizes of the values merged into one place of a document: the elements of an
/// array merge, and so do the values of a key across them.
#[derive(Default)]
struct Shape {
    nulls: usize,
    bools: usize,
    numbers: usize,
    strings: usize,
    /// The shortest and longest string in characters.
    chars: (usize, usize),
    arrays: usize,
    /// The shortest and longest array.
    items: (usize, usize),
    each: Option<Box<Shape>>,
    objects: usize,
    /// The fewest and most keys of an object.
    sizes: (usize, usize),
    keys: BTreeMap<String, Shape>,
    /// Values merged here.
    seen: usize,
}

#[derive(Serialize)]
struct Row {
    path: String,
    shape: String,
}

fn widen(range: &mut (usize, usize), first: bool, value: usize) {
    *range = if first { (value, value) } else { (range.0.min(value), range.1.max(value)) };
}

fn span(range: (usize, usize)) -> String {
    match range.0 == range.1 {
        true => range.0.to_string(),
        false => format!("{}-{}", range.0, range.1),
    }
}

impl Shape {
    fn add(&mut self, value: &Value) {
        self.seen += 1;
        match value {
            Value::Null => self.nulls += 1,
            Value::Bool(_) => self.bools += 1,
            Value::Number(_) => self.numbers += 1,
            Value::String(text) => {
                widen(&mut self.chars, self.strings == 0, text.chars().count());
                self.strings += 1;
            }
            Value::Array(items) => {
                widen(&mut self.items, self.arrays == 0, items.len());
                self.arrays += 1;
                let each = self.each.get_or_insert_default();
                items.iter().for_each(|item| each.add(item));
            }
            Value::Object(map) => {
                widen(&mut self.sizes, self.objects == 0, map.len());
                self.objects += 1;
                for (key, value) in map {
                    self.keys.entry(key.clone()).or_default().add(value);
                }
            }
        }
    }

    /// The rows of this place and those under it; `of` is how many objects held this key.
    fn rows(&self, at: &str, of: Option<usize>, rows: &mut Vec<Row>) {
        let mut kinds = Vec::new();
        if self.objects > 0 {
            kinds.push(format!("object of {} keys", span(self.sizes)));
        }
        if self.arrays > 0 {
            kinds.push(format!("array of {}", span(self.items)));
        }
        if self.strings > 0 {
            kinds.push(format!("string of {} chars", span(self.chars)));
        }
        for (count, name) in [(self.numbers, "number"), (self.bools, "bool"), (self.nulls, "null")]
        {
            if count > 0 {
                kinds.push(name.to_owned());
            }
        }
        let mut shape = kinds.join(" | ");
        if let Some(of) = of.filter(|&of| self.seen < of) {
            shape.push_str(&format!(", in {} of {of}", self.seen));
        }
        rows.push(Row { path: at.to_owned(), shape });
        let at = if at == "." { "" } else { at };
        if let Some(each) = self.each.as_deref().filter(|each| each.seen > 0) {
            each.rows(&format!("{at}[]"), None, rows);
        }
        for (key, inner) in &self.keys {
            inner.rows(&field::join(at, key), Some(self.objects), rows);
        }
    }
}

/// The nested keys of a document, the elements of each array merged under `[]`.
#[derive(Default)]
struct Keys {
    keys: BTreeMap<String, Keys>,
    each: Option<Box<Keys>>,
}

impl Keys {
    fn add(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    self.keys.entry(key.clone()).or_default().add(value);
                }
            }
            Value::Array(items) => {
                let each = self.each.get_or_insert_default();
                items.iter().for_each(|item| each.add(item));
            }
            _ => {}
        }
    }

    /// How many keys lie under this place.
    fn count(&self) -> usize {
        let each = self.each.as_ref().map_or(0, |each| each.count());
        self.keys.values().map(|inner| 1 + inner.count()).sum::<usize>() + each
    }

    /// The places under `self` that `other` lacks, each with the keys under it; a missing
    /// object is one place, not one per key inside it.
    fn lacking(&self, other: &Keys, at: &str, out: &mut Vec<Missing>) {
        for (key, inner) in &self.keys {
            let here = field::join(at, key);
            match other.keys.get(key) {
                Some(theirs) => inner.lacking(theirs, &here, out),
                None => out.push(Missing { path: here, keys_under: inner.count() }),
            }
        }
        let here = format!("{at}[]");
        match (&self.each, &other.each) {
            (Some(mine), Some(theirs)) => mine.lacking(theirs, &here, out),
            (Some(mine), None) if mine.count() > 0 => {
                out.push(Missing { path: here, keys_under: mine.count() })
            }
            _ => {}
        }
    }
}

#[derive(Serialize)]
struct Missing {
    path: String,
    /// Keys inside the missing place.
    keys_under: usize,
}

#[derive(Serialize)]
struct KeysDiff<'a> {
    a: &'a str,
    b: &'a str,
    a_keys: usize,
    b_keys: usize,
    only_a: Vec<Missing>,
    only_b: Vec<Missing>,
}

fn keys_diff(ctx: &Ctx, args: &Args, a: &str, b: &str) -> Result<()> {
    let mut sides = [Keys::default(), Keys::default()];
    for (side, source) in sides.iter_mut().zip([a, b]) {
        side.add(&load(ctx, source, args.format)?.0);
    }
    let [mine, theirs] = &sides;
    let mut diff = KeysDiff {
        a,
        b,
        a_keys: mine.count(),
        b_keys: theirs.count(),
        only_a: Vec::new(),
        only_b: Vec::new(),
    };
    mine.lacking(theirs, "", &mut diff.only_a);
    theirs.lacking(mine, "", &mut diff.only_b);
    if ctx.json {
        print_json(&diff)?;
    } else {
        let mut text = format!(
            "{a} {} keys, {b} {} keys: {} only in {a}, {} only in {b}\n",
            diff.a_keys,
            diff.b_keys,
            diff.only_a.len(),
            diff.only_b.len()
        );
        for (name, missing) in [(a, &diff.only_a), (b, &diff.only_b)] {
            for place in missing.iter() {
                text.push_str(&format!("only in {name}: {}", place.path));
                if place.keys_under > 0 {
                    text.push_str(&format!(" ({} keys under it)", place.keys_under));
                }
                text.push('\n');
            }
        }
        print_bounded(&text, args.max_bytes, "--json lists them all")?;
    }
    match diff.only_a.len() + diff.only_b.len() {
        0 => Ok(()),
        n => Err(anyhow!("{n} places differ in their keys")),
    }
}
