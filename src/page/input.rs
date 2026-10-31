//! Keys as kit presses them in any engine: a combo such as `Control+A` and the key events that
//! press it. Each engine maps the events and the modifiers to its own protocol.

use chromiumoxide::keys::{KeyDefinition, get_key_definition};

/// The modifier keys a combo may hold, in the order of kit's bits.
const NAMES: [&str; 4] = ["Alt", "Control", "Meta", "Shift"];
const SHIFT: u8 = 8;

/// The modifier keys held: Alt, Control, Meta and Shift in kit's bits 1, 2, 4 and 8.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Modifiers(u8);

impl Modifiers {
    /// CDP's mask: Alt 1, Control 2, Meta 4, Shift 8.
    pub fn cdp(self) -> i64 {
        self.mask([1, 2, 4, 8])
    }

    /// WebKit's mask: Shift 1, Control 2, Alt 4, Meta 8.
    pub fn webkit(self) -> i64 {
        self.mask([4, 2, 8, 1])
    }

    /// The modifiers held as Playwright's macEditingCommands names them before a key's code,
    /// in its order: `Shift+Control+Alt+Meta+`.
    pub fn prefix(self) -> String {
        let order = [3, 1, 0, 2].into_iter().filter(|&at| self.0 & 1 << at != 0);
        order.map(|at| format!("{}+", NAMES[at])).collect()
    }

    /// The sum of the bits `masks` gives, in the order of NAMES, for the modifiers held.
    fn mask(self, masks: [i64; 4]) -> i64 {
        (0..4).filter(|at| self.0 & 1 << at != 0).map(|at| masks[at]).sum()
    }
}

/// A key such as `Enter`, or a combo such as `Control+A` or `Shift+Tab`: the modifiers in the
/// order they go down, each with its bit, and the key.
pub struct Combo {
    modifiers: Vec<(u8, &'static KeyDefinition)>,
    key: &'static KeyDefinition,
}

impl Combo {
    /// The combo `text` names, or None when a modifier or the key is not one.
    pub fn parse(text: &str) -> Option<Combo> {
        let (modifiers, key) = match text.strip_suffix("++") {
            Some(modifiers) => (modifiers, "+"),
            None => match text.rsplit_once('+') {
                Some((modifiers, key)) if !key.is_empty() => (modifiers, key),
                _ => ("", text),
            },
        };
        let modifiers = (!modifiers.is_empty()).then(|| modifiers.split('+')).into_iter().flatten();
        let modifiers = modifiers
            .map(|name| {
                let at = NAMES.iter().position(|known| *known == name)?;
                Some((1 << at, get_key_definition(name)?))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Combo { modifiers, key: get_key_definition(key)? })
    }
}

/// How a key event moves the key: `RawDown` goes down without typing, `Down` types `text`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyKind {
    RawDown,
    Down,
    Up,
}

/// One key event of a press, with the modifiers held while it happens.
pub struct KeyEvent {
    pub kind: KeyKind,
    pub key: &'static KeyDefinition,
    pub modifiers: Modifiers,
    pub text: Option<&'static str>,
}

/// The events that press `combo` in the focused element: the modifiers go down in order, the
/// key goes down and up, and the modifiers come up in reverse. A key held with Control, Alt or
/// Meta types no text.
pub fn key_events(combo: &Combo) -> Vec<KeyEvent> {
    let event = |kind, key, held, text| KeyEvent { kind, key, modifiers: Modifiers(held), text };
    let mut events = Vec::new();
    let mut held = 0;
    for &(bit, key) in &combo.modifiers {
        held |= bit;
        events.push(event(KeyKind::RawDown, key, held, None));
    }
    let key = if held & SHIFT != 0 { shifted(combo.key) } else { combo.key };
    let typed = key.text.or((key.key.chars().count() == 1).then_some(key.key));
    let typed = typed.filter(|_| held & !SHIFT == 0);
    let down = if typed.is_some() { KeyKind::Down } else { KeyKind::RawDown };
    events.push(event(down, key, held, typed));
    events.push(event(KeyKind::Up, key, held, None));
    for &(bit, key) in combo.modifiers.iter().rev() {
        held &= !bit;
        events.push(event(KeyKind::Up, key, held, None));
    }
    events
}

/// The key Shift makes of a letter or a symbol on a US keyboard: `a` gives `A`, `1` gives `!`.
fn shifted(key: &'static KeyDefinition) -> &'static KeyDefinition {
    const PLAIN: &str = "`1234567890-=[]\\;',./";
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    let mut chars = key.key.chars();
    let (Some(char), None) = (chars.next(), chars.next()) else { return key };
    let shift = if char.is_ascii_lowercase() {
        Some(char.to_ascii_uppercase())
    } else {
        PLAIN.find(char).and_then(|at| SHIFTED.chars().nth(at))
    };
    shift.and_then(|char| get_key_definition(char.to_string())).unwrap_or(key)
}
