//! The line of a file that comes closest to a text `kit replace` did not find, so a wrong
//! space, quote or indent is fixed in one try.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use crate::replace::cut;

/// Below this share of common character pairs, a line is no near miss.
const SIMILAR: f64 = 0.4;
/// Lines of the wanted text, among those the file lacks, to compare; the first ones are
/// judged when more are missing.
const MOST_LINES: usize = 30;
/// What a line that only contains the wanted line can score at most: 1.0 is for a line that
/// differs in spacing alone.
const CONTAINING: f64 = 0.99;

/// Scores closer than this are equal, so the line nearer in length wins.
const TIE: f64 = 1e-9;

type Pair = (char, char);

/// A wanted line, squashed, with its length in characters and its character pairs sorted
/// and counted.
struct Asked {
    flat: String,
    length: usize,
    sorted: Vec<Pair>,
    counts: HashMap<Pair, i32>,
}

impl Asked {
    fn new(line: &str) -> Asked {
        let flat = squash(line);
        let length = flat.chars().count();
        let mut sorted = pairs(&flat);
        sorted.sort_unstable();
        let mut counts = HashMap::new();
        for &pair in &sorted {
            *counts.entry(pair).or_insert(0) += 1;
        }
        Asked { flat, length, sorted, counts }
    }
}

/// A line of the file, squashed, with its length in characters and its character pairs
/// sorted, worked out once for all the wanted lines; its pairs in order are worked out only
/// for a line worth the scan.
struct Held {
    flat: String,
    length: usize,
    pairs: OnceCell<Vec<Pair>>,
    sorted: Vec<Pair>,
}

impl Held {
    fn new(line: &str) -> Held {
        let flat = squash(line);
        let length = flat.chars().count();
        let mut sorted = pairs(&flat);
        sorted.sort_unstable();
        Held { flat, length, pairs: OnceCell::new(), sorted }
    }
}

/// Describes the line of `data` (after the first `skip` lines) that is closest to `wanted`,
/// with its number, or says that no line is close. `what` names the wanted text in the
/// description, such as "old text" or "--from anchor". A text of several lines is compared
/// line by line, and the description is of the line that fits worst, as that is the one to fix.
/// The flag is true when the description holds the number of a line of the file.
pub fn closest_line(what: &str, wanted: &str, data: &[u8], skip: usize) -> (String, bool) {
    let text = String::from_utf8_lossy(data);
    let lines: Vec<(usize, &str)> =
        text.lines().enumerate().skip(skip).map(|(index, line)| (index + 1, line)).collect();
    let asked: Vec<(usize, &str)> = wanted
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(index, line)| (index + 1, line))
        .collect();
    if asked.is_empty() {
        return (format!("the {what} has no non-blank line"), false);
    }
    if lines.is_empty() {
        return ("the file has no line to compare with".to_owned(), false);
    }
    let present: HashSet<&str> = lines.iter().map(|(_, line)| *line).collect();
    let missing: Vec<(usize, &str)> =
        asked.iter().filter(|(_, ask)| !present.contains(ask)).take(MOST_LINES).copied().collect();
    if missing.is_empty() {
        let why = format!(
            "every line of the {what} is in the file, but not together as written (check the \
             order, the line breaks and the blank lines between them)"
        );
        return (why, false);
    }
    let held: Vec<Held> = lines.iter().map(|(_, line)| Held::new(line)).collect();
    let mut have = HashMap::new();
    // For each line the file lacks: its score against the best line, and which line that is.
    let mut worst: Option<(f64, usize, usize)> = None;
    for (at, &(_, ask)) in missing.iter().enumerate() {
        let ask = Asked::new(ask);
        let mut best = (-1.0, 0);
        // The distance in characters from the wanted line, to prefer the nearer of equal
        // scores.
        let apart = |index: usize| held[index].length.abs_diff(ask.length);
        for (index, line) in held.iter().enumerate() {
            let score =
                if line.flat == ask.flat { 1.0 } else { score(&ask, line, best.0, &mut have) };
            let tie = (score - best.0).abs() < TIE;
            if (score > best.0 && !tie) || (tie && apart(index) < apart(best.1)) {
                best = (score, index);
            }
        }
        if worst.is_none_or(|(score, ..)| best.0 < score) {
            worst = Some((best.0, at, best.1));
        }
    }
    let Some((score, at, index)) = worst else { return (String::new(), false) };
    let (ask_number, ask) = missing[at];
    let (number, line) = lines[index];
    let several = asked.len() > 1;
    let who = format!("line {ask_number} of the {what} {:?}", cut(ask, 100));
    if score < SIMILAR {
        let why = match several {
            true => format!("{who} has no similar line"),
            false => "no line is close to it".to_owned(),
        };
        return (why, false);
    }
    let spacing = if held[index].flat == squash(ask) { " (only the spacing differs)" } else { "" };
    let found = format!("line {number}: {:?}{spacing}", cut(line, 100));
    let why = match several {
        true => format!("{who} is closest to {found}"),
        false => format!("closest {found}"),
    };
    (why, true)
}

/// A line with its runs of white space made single spaces and its ends trimmed.
fn squash(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The pairs of neighbouring characters of a line, in order.
fn pairs(line: &str) -> Vec<Pair> {
    let chars: Vec<char> = line.chars().collect();
    chars.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

/// How much of `ask` a line holds, from 0 to 1. A line no longer than the wanted one is
/// scored by the Dice coefficient, 2 * common / total, of their character pairs. A longer line
/// by the share of the wanted pairs in its best stretch of that length, so a short text that
/// is part of a long line (`foo(bar, 1)` in `let r = foo(bar,1).unwrap();`) still shows.
/// A longer line that cannot reach `floor` scores 0; `have` is scratch space for the scan.
fn score(ask: &Asked, line: &Held, floor: f64, have: &mut HashMap<Pair, i32>) -> f64 {
    let (wanted, held) = (ask.sorted.len(), line.sorted.len());
    if wanted == 0 || held == 0 {
        return 0.0;
    }
    let all = common(&ask.sorted, &line.sorted);
    if held <= wanted {
        return 2.0 * all as f64 / (wanted + held) as f64;
    }
    // No stretch holds more of the wanted pairs than the whole line, so a line that cannot
    // reach the best so far or the near-miss bar is not worth the scan. One that can only
    // tie the best is scanned, as it may be nearer in length.
    let share = all as f64 / wanted as f64;
    if share < SIMILAR || share < floor - TIE {
        return 0.0;
    }
    let line = line.pairs.get_or_init(|| pairs(&line.flat));
    have.clear();
    let (mut now, mut most) = (0, 0);
    for (index, &pair) in line.iter().enumerate() {
        let held = have.entry(pair).or_insert(0);
        if *held < ask.counts.get(&pair).copied().unwrap_or(0) {
            now += 1;
        }
        *held += 1;
        if index >= wanted {
            let out = line[index - wanted];
            let held = have.entry(out).or_insert(0);
            *held -= 1;
            if *held < ask.counts.get(&out).copied().unwrap_or(0) {
                now -= 1;
            }
        }
        most = most.max(now);
    }
    (most as f64 / wanted as f64).min(CONTAINING)
}

/// The number of pairs two sorted lists share.
fn common(a: &[Pair], b: &[Pair]) -> usize {
    let (mut i, mut j, mut common) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
        }
    }
    common
}
