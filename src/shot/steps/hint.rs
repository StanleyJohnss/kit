//! What an error in a steps file says besides what went wrong: the form that works, and where
//! the grammar is. Agents bring Playwright's selectors and keys with them, and kit names the
//! step that takes their place instead of translating them.

use std::sync::LazyLock;

use regex::Regex;

use crate::docs::distance;

/// The last line of an error in a steps file.
const GRAMMAR: &str = "`kit skill steps` prints the grammar of a steps file.";

/// Ends an error message with the pointer to the grammar, on a line of its own after an example
/// and in the same line after a short message.
pub fn grammar(message: &str) -> String {
    match message.contains('\n') {
        true => format!("{message}\n{GRAMMAR}"),
        false => match message.trim_end_matches('.') {
            question if question.ends_with('?') => format!("{question} {GRAMMAR}"),
            message => format!("{message}. {GRAMMAR}"),
        },
    }
}

/// The steps sheet that `--help-steps` prints.
pub fn sheet() -> &'static str {
    // Until the skill has a sheet per command, the steps line of the skill is the sheet.
    include_str!("../../skill.md")
        .lines()
        .find(|line| line.contains("--steps FILE"))
        .unwrap_or_default()
}

/// The error of `kit steps` and `kit shot-steps`, which are not commands.
pub fn not_a_command() -> anyhow::Error {
    crate::output::usage(format!(
        "`kit steps` and `kit shot-steps` are not commands: steps run through `kit shot URL \
         --steps FILE.toml`. {GRAMMAR}"
    ))
}

/// The error for a TOML file kit could not read into steps: an unknown key gets its place in
/// the grammar, any other error TOML's own words.
pub fn toml_error(file: &str, text: &str, error: &toml::de::Error) -> String {
    let message = error.message();
    let unknown = message
        .strip_prefix("unknown field `")
        .and_then(|rest| rest.split_once('`'))
        .zip(error.span());
    let Some(((key, rest), span)) = unknown else {
        return grammar(format!("{file}: {error}").trim_end());
    };
    let known: Vec<&str> = rest.split('`').skip(1).step_by(2).collect();
    let before = &text[..span.start.min(text.len())];
    let line = before.lines().count().max(1);
    let steps = before.lines().filter(|line| matches!(line.trim(), "[[steps]]" | "[[step]]"));
    let place = match steps.count() {
        0 => format!("{file}:{line}"),
        number => format!("{file}: step {number} (line {line})"),
    };
    grammar(&format!("{place}: unknown key `{key}`. {}", unknown_key(key, &known)))
}

/// What to write instead of an unknown key: the step key that does what the key's name says,
/// or the closest key.
fn unknown_key(key: &str, known: &[&str]) -> String {
    let plain = key.to_lowercase().replace('_', "-");
    let text = "expect-text = \"…\", which waits for the text (in = \"CSS\" looks in one element)";
    let flag = |flag: &str| {
        format!(
            "{flag} is an option of the kit shot call, not a key of a step: write it in the \
             command."
        )
    };
    let instead = match plain.as_str() {
        "wait-text"
        | "wait-for-text"
        | "wait-until-text"
        | "contains"
        | "has-text"
        | "expect-contains"
        | "expect-text-contains"
        | "text-visible" => text,
        "equals" | "expect-equals" | "expect-text-equals" | "text-equals" => {
            "expect-text = \"…\" with exact = true"
        }
        "wait-for" | "wait-for-selector" | "wait-selector" | "wait-visible" => {
            "wait = \"CSS\", which waits until the element is visible"
        }
        "wait-ms" | "sleep" | "pause" | "wait-time" => "wait = MS, such as wait = 500",
        "wait-url" | "url-contains" | "expect-location" => "expect-url = \"GLOB\"",
        "goto" | "navigate" | "visit" | "url" | "go" | "page" => {
            "open = \"/path\", resolved against the target"
        }
        "type" | "input" | "enter" | "write" | "type-text" | "fill-text" => {
            "fill = \"CSS\" with text = \"…\""
        }
        "screenshot" | "capture" | "snap" | "take-shot" | "save" => "shot = \"NAME\"",
        "eval" | "evaluate" | "script" | "exec" | "run" => "js = \"…\"",
        "expect" | "assert" | "exists" | "expect-exists" | "expect-present" | "visible" => {
            "expect-visible = \"CSS\""
        }
        "hidden" | "not-visible" | "expect-not-visible" | "expect-gone" | "gone"
        | "expect-absent" | "wait-hidden" => "expect-hidden = \"CSS\"",
        "key" | "press-key" | "keypress" | "keyboard" => {
            "press = \"Enter\", with on = \"CSS\" to focus an element first"
        }
        "scroll-to" | "scroll-into-view" | "scroll-down" => {
            "scroll = \"CSS\", \"bottom\" or \"top\""
        }
        "focus" => "expect-focus = \"CSS\"",
        "expect-class" | "class" => "expect-attr = \"CSS\" with attr = \"class\" and value = \"…\"",
        "width" | "height" => {
            "--width and --height in the command, or viewport = \"WxH\" in a step"
        }
        "pad" => return flag("--pad"),
        "full" | "full-page" => return flag("--full"),
        "dpr" | "mobile" | "hide" | "freeze" | "clip" | "unstick" => {
            return flag(&format!("--{plain}"));
        }
        "scheme" | "dark" => return flag("--scheme light,dark"),
        _ if known.contains(&plain.as_str()) => {
            return format!("The key is spelled `{plain}`.");
        }
        _ => {
            let near = known
                .iter()
                .map(|name| (distance(&plain, name), *name))
                .min()
                .filter(|(far, name)| *far <= 3 && *far * 2 < name.len().max(plain.len()));
            return match near {
                Some((_, name)) => format!("Did you mean `{name}`?"),
                None => "A step has one action key (open, wait, js, click, click-text, fill, \
                         press, shot, an expect- check) and the keys that go with it."
                    .into(),
            };
        }
    };
    format!("Use {instead}.")
}

/// How a selector that is not CSS is written, and what takes its place.
pub fn selector(key: &str, css: &str) -> Option<String> {
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i):(has-text|has-not-text|text|text-is|text-matches|contains)\(|(^|\s)text=|^\s*internal:text",
        )
        .unwrap()
    });
    static NTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|\s)nth=|:nth-match\(").unwrap());
    static VISIBLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":visible($|[^\w-])").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(^|\s)(role|id|css|xpath|data-testid|data-test-id|data-test)=|^\s*(internal:|//)|>>",
        )
        .unwrap()
    });
    let bare = unquoted(css);
    let advice = if TEXT.is_match(&bare) {
        let label = label(css);
        format!(
            "  click by text: click-text = {label:?}\n  \
             check text:    expect-text = {label:?}, with in = \"CSS\" for one element\n  \
             The element itself: a CSS selector such as \"button.save\" or \"[data-id=save]\"."
        )
    } else if NTH.is_match(&bare) {
        "  The Nth match: a CSS structural selector such as \".row:nth-child(2) button\", \
         or a more specific one such as \"[data-id=second] button\"."
            .to_owned()
    } else if VISIBLE.is_match(&bare) {
        "  Drop :visible: a step waits up to --timeout for its element to be visible.".to_owned()
    } else if OTHER.is_match(&bare) {
        "  CSS has [role=button], #id, [data-testid=x] and \"a b\" for a descendant; \
         there is no >>, xpath= or css=."
            .to_owned()
    } else {
        return None;
    };
    Some(format!(
        "{css:?} in {key} is Playwright's selector syntax, which kit does not translate: \
         selectors are CSS only.\n{advice}"
    ))
}

/// The selector with what is inside its quotes blanked, so that a `>>` or `text=` in an
/// attribute's value is not taken for syntax.
fn unquoted(css: &str) -> String {
    let mut quote = None;
    css.chars()
        .map(|c| match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                c
            }
            (Some(open), _) if c == open => {
                quote = None;
                c
            }
            (Some(_), _) => ' ',
            (None, _) => c,
        })
        .collect()
}

/// The text a Playwright text selector looks for: its first quoted string, or what follows
/// `text=`.
fn label(css: &str) -> String {
    static QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"['"]([^'"]*)['"]"#).unwrap());
    if let Some(found) = QUOTED.captures(css) {
        return found[1].to_owned();
    }
    match css.split_once("text=") {
        Some((_, rest)) => rest.split(">>").next().unwrap_or_default().trim().to_owned(),
        None => "Label".into(),
    }
}

/// A step that works, for a pairing error that begins with `key`: `text goes with fill`,
/// `value goes with expect-attr and expect-value`. None where the message says it all.
pub fn example(key: &str) -> Option<&'static str> {
    Some(match key {
        "text" | "fill" => {
            "[[steps]]\n  fill = \"#email\"\n  text = \"a@b.c\"\n  \
             [[steps]]\n  click-text = \"Save\"\n  \
             [[steps]]\n  expect-text = \"Saved\""
        }
        "value" | "attr" | "expect-attr" | "expect-value" => {
            "[[steps]]\n  expect-attr = \"#save\"\n  attr = \"aria-disabled\"\n  \
             value = \"false\"\n  \
             [[steps]]\n  expect-value = \"#email\"\n  value = \"a@b.c\""
        }
        "in" | "exact" => "[[steps]]\n  expect-text = \"Saved\"\n  in = \"#toast\"\n  exact = true",
        "count" | "expect-count" => "[[steps]]\n  expect-count = \".row\"\n  count = 3",
        "select" | "option" => "[[steps]]\n  select = \"#country\"\n  option = \"Norway\"",
        "to" | "swipe" | "drag" | "distance" => {
            "[[steps]]\n  swipe = \".carousel\"\n  to = \"left\"\n  \
             [[steps]]\n  drag = \".card\"\n  to = \".column-2\""
        }
        "upload" | "files" => "[[steps]]\n  upload = \"input[type=file]\"\n  files = [\"a.png\"]",
        "pinch" | "scale" => "[[steps]]\n  pinch = \"#map\"\n  scale = 2.0",
        "selector" => "[[steps]]\n  shot = \"card\"\n  selector = \".card\"",
        "on" => "[[steps]]\n  press = \"Enter\"\n  on = \"#search\"",
        _ => return None,
    })
}

/// The example for the end of "one action per step" and "no action".
pub const ONE_ACTION: &str =
    "A step with one action:\n  [[steps]]\n  click = \"#save\"\n  [[steps]]\n  shot = \"saved\"";
