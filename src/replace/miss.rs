//! The line of a file that comes closest to a text `kit replace` did not find, so a wrong
//! space, quote or indent is fixed in one try.

use crate::replace::cut;

/// Below this share of common character pairs, a line is no near miss.
const SIMILAR: f64 = 0.4;
/// Lines of the wanted text to compare; a longer text is judged by its first ones.
const MOST_LINES: usize = 30;

/// Describes the line of `data` (after the first `skip` lines) that is closest to `wanted`,
/// with its number, or says that no line is close. A text of several lines is compared line
/// by line, and the description is of the old line that fits worst, as that is the one to fix.
pub fn closest_line(wanted: &str, data: &[u8], skip: usize) -> String {
    let text = String::from_utf8_lossy(data);
    let lines: Vec<(usize, &str)> =
        text.lines().enumerate().skip(skip).map(|(index, line)| (index + 1, line)).collect();
    let asked: Vec<(usize, &str)> = wanted
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(MOST_LINES)
        .map(|(index, line)| (index + 1, line))
        .collect();
    if lines.is_empty() || asked.is_empty() {
        return "the file has no line to compare with".to_owned();
    }
    let squashed: Vec<String> = lines.iter().map(|(_, line)| squash(line)).collect();
    let grams: Vec<Vec<(char, char)>> = squashed.iter().map(|line| bigrams(line)).collect();
    // For each wanted line: its score against the best line (2.0 for a line that is there
    // byte for byte), and which line that is.
    let mut worst: Option<(f64, usize, usize)> = None;
    for (at, &(_, ask)) in asked.iter().enumerate() {
        let (flat, ask_grams) = (squash(ask), bigrams(&squash(ask)));
        let mut best = (-1.0, 0);
        for (index, (_, line)) in lines.iter().enumerate() {
            let score = if *line == ask {
                2.0
            } else if squashed[index] == flat {
                1.0
            } else {
                dice(&ask_grams, &grams[index])
            };
            if score > best.0 {
                best = (score, index);
            }
            if score == 2.0 {
                break;
            }
        }
        if worst.is_none_or(|(score, ..)| best.0 < score) {
            worst = Some((best.0, at, best.1));
        }
    }
    let Some((score, at, index)) = worst else { return String::new() };
    let (ask_number, ask) = asked[at];
    let (number, line) = lines[index];
    if score == 2.0 {
        return "every line of the old text is in the file, but not together as written (check \
                the order, the line breaks and the blank lines between them)"
            .to_owned();
    }
    let several = wanted.lines().filter(|line| !line.trim().is_empty()).count() > 1;
    let who =
        if several { format!("old line {ask_number} {:?}", cut(ask, 100)) } else { String::new() };
    if score < SIMILAR {
        return match several {
            true => format!("{who} has no similar line"),
            false => "no line is close to it".to_owned(),
        };
    }
    let spacing = if score == 1.0 { " (only the spacing differs)" } else { "" };
    let found = format!("line {number}: {:?}{spacing}", cut(line, 100));
    match several {
        true => format!("{who} is closest to {found}"),
        false => format!("closest {found}"),
    }
}

/// A line with its runs of white space made single spaces and its ends trimmed.
fn squash(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The sorted pairs of neighbouring characters of a line.
fn bigrams(line: &str) -> Vec<(char, char)> {
    let chars: Vec<char> = line.chars().collect();
    let mut pairs: Vec<(char, char)> = chars.windows(2).map(|pair| (pair[0], pair[1])).collect();
    pairs.sort_unstable();
    pairs
}

/// The Dice coefficient of two sorted lists of character pairs: 2 * common / total.
fn dice(a: &[(char, char)], b: &[(char, char)]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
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
    2.0 * common as f64 / (a.len() + b.len()) as f64
}
