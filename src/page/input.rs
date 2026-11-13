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

    /// Whether the combo copies, cuts or pastes: Control or Meta with C, V or X, Shift or
    /// Control with Insert, or Shift with Delete.
    pub fn uses_clipboard(&self) -> bool {
        let held = |name: &str| self.modifiers.iter().any(|(_, key)| key.key == name);
        match self.key.code {
            "KeyC" | "KeyV" | "KeyX" => held("Control") || held("Meta"),
            "Insert" => held("Shift") || held("Control"),
            "Delete" => held("Shift"),
            _ => false,
        }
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
    /// The Mac editing commands the key's down event carries, such as `selectAll:` for Meta+A:
    /// a browser on the Mac edits text through them, not through the key alone.
    pub commands: Vec<&'static str>,
}

/// Playwright's macEditingCommands (playwright-core 1.63.0): a shortcut, its modifiers in the
/// order Shift, Control, Alt, Meta and the key's code, then its commands.
const MAC_COMMANDS: &str = "
Backspace=deleteBackward: Enter=insertNewline: NumpadEnter=insertNewline: Escape=cancelOperation:
ArrowUp=moveUp: ArrowDown=moveDown: ArrowLeft=moveLeft: ArrowRight=moveRight: F5=complete:
Delete=deleteForward: Home=scrollToBeginningOfDocument: End=scrollToEndOfDocument:
PageUp=scrollPageUp: PageDown=scrollPageDown: Shift+Backspace=deleteBackward:
Shift+Enter=insertNewline: Shift+NumpadEnter=insertNewline: Shift+Escape=cancelOperation:
Shift+ArrowUp=moveUpAndModifySelection: Shift+ArrowDown=moveDownAndModifySelection:
Shift+ArrowLeft=moveLeftAndModifySelection: Shift+ArrowRight=moveRightAndModifySelection:
Shift+F5=complete: Shift+Delete=deleteForward:
Shift+Home=moveToBeginningOfDocumentAndModifySelection:
Shift+End=moveToEndOfDocumentAndModifySelection: Shift+PageUp=pageUpAndModifySelection:
Shift+PageDown=pageDownAndModifySelection: Shift+Numpad5=delete: Control+Tab=selectNextKeyView:
Control+Enter=insertLineBreak: Control+NumpadEnter=insertLineBreak:
Control+Quote=insertSingleQuoteIgnoringSubstitution: Control+KeyA=moveToBeginningOfParagraph:
Control+KeyB=moveBackward: Control+KeyD=deleteForward: Control+KeyE=moveToEndOfParagraph:
Control+KeyF=moveForward: Control+KeyH=deleteBackward: Control+KeyK=deleteToEndOfParagraph:
Control+KeyL=centerSelectionInVisibleArea: Control+KeyN=moveDown:
Control+KeyO=insertNewlineIgnoringFieldEditor:,moveBackward: Control+KeyP=moveUp:
Control+KeyT=transpose: Control+KeyV=pageDown: Control+KeyY=yank:
Control+Backspace=deleteBackwardByDecomposingPreviousCharacter: Control+ArrowUp=scrollPageUp:
Control+ArrowDown=scrollPageDown: Control+ArrowLeft=moveToLeftEndOfLine:
Control+ArrowRight=moveToRightEndOfLine: Shift+Control+Enter=insertLineBreak:
Shift+Control+NumpadEnter=insertLineBreak: Shift+Control+Tab=selectPreviousKeyView:
Shift+Control+Quote=insertDoubleQuoteIgnoringSubstitution:
Shift+Control+KeyA=moveToBeginningOfParagraphAndModifySelection:
Shift+Control+KeyB=moveBackwardAndModifySelection:
Shift+Control+KeyE=moveToEndOfParagraphAndModifySelection:
Shift+Control+KeyF=moveForwardAndModifySelection: Shift+Control+KeyN=moveDownAndModifySelection:
Shift+Control+KeyP=moveUpAndModifySelection: Shift+Control+KeyV=pageDownAndModifySelection:
Shift+Control+Backspace=deleteBackwardByDecomposingPreviousCharacter:
Shift+Control+ArrowUp=scrollPageUp: Shift+Control+ArrowDown=scrollPageDown:
Shift+Control+ArrowLeft=moveToLeftEndOfLineAndModifySelection:
Shift+Control+ArrowRight=moveToRightEndOfLineAndModifySelection: Alt+Backspace=deleteWordBackward:
Alt+Enter=insertNewlineIgnoringFieldEditor: Alt+NumpadEnter=insertNewlineIgnoringFieldEditor:
Alt+Escape=complete: Alt+ArrowUp=moveBackward:,moveToBeginningOfParagraph:
Alt+ArrowDown=moveForward:,moveToEndOfParagraph: Alt+ArrowLeft=moveWordLeft:
Alt+ArrowRight=moveWordRight: Alt+Delete=deleteWordForward: Alt+PageUp=pageUp:
Alt+PageDown=pageDown: Shift+Alt+Backspace=deleteWordBackward:
Shift+Alt+Enter=insertNewlineIgnoringFieldEditor:
Shift+Alt+NumpadEnter=insertNewlineIgnoringFieldEditor: Shift+Alt+Escape=complete:
Shift+Alt+ArrowUp=moveParagraphBackwardAndModifySelection:
Shift+Alt+ArrowDown=moveParagraphForwardAndModifySelection:
Shift+Alt+ArrowLeft=moveWordLeftAndModifySelection:
Shift+Alt+ArrowRight=moveWordRightAndModifySelection: Shift+Alt+Delete=deleteWordForward:
Shift+Alt+PageUp=pageUp: Shift+Alt+PageDown=pageDown: Control+Alt+KeyB=moveWordBackward:
Control+Alt+KeyF=moveWordForward: Control+Alt+Backspace=deleteWordBackward:
Shift+Control+Alt+KeyB=moveWordBackwardAndModifySelection:
Shift+Control+Alt+KeyF=moveWordForwardAndModifySelection:
Shift+Control+Alt+Backspace=deleteWordBackward: Meta+NumpadSubtract=cancel:
Meta+Backspace=deleteToBeginningOfLine: Meta+ArrowUp=moveToBeginningOfDocument:
Meta+ArrowDown=moveToEndOfDocument: Meta+ArrowLeft=moveToLeftEndOfLine:
Meta+ArrowRight=moveToRightEndOfLine: Shift+Meta+NumpadSubtract=cancel:
Shift+Meta+Backspace=deleteToBeginningOfLine:
Shift+Meta+ArrowUp=moveToBeginningOfDocumentAndModifySelection:
Shift+Meta+ArrowDown=moveToEndOfDocumentAndModifySelection:
Shift+Meta+ArrowLeft=moveToLeftEndOfLineAndModifySelection:
Shift+Meta+ArrowRight=moveToRightEndOfLineAndModifySelection: Meta+KeyA=selectAll: Meta+KeyC=copy:
Meta+KeyX=cut: Meta+KeyV=paste: Meta+KeyZ=undo: Shift+Meta+KeyZ=redo:
";

/// The Mac editing commands of the key with `code` pressed with the modifiers `held`, as
/// Playwright sends them on the Mac; none on other systems, whose browsers edit by the keys.
fn mac_commands(held: u8, code: &str) -> Vec<&'static str> {
    if !crate::tools::MAC {
        return Vec::new();
    }
    // Shift, Control, Alt and Meta, as kit's bits 8, 2, 1 and 4.
    let order = [(SHIFT, "Shift"), (2, "Control"), (1, "Alt"), (4, "Meta")];
    let mut shortcut: Vec<&str> =
        order.iter().filter(|(bit, _)| held & bit != 0).map(|(_, name)| *name).collect();
    shortcut.push(code);
    let shortcut = format!("{}=", shortcut.join("+"));
    let found = MAC_COMMANDS.split_whitespace().find_map(|entry| entry.strip_prefix(&shortcut));
    found.map(|commands| commands.split(',').collect()).unwrap_or_default()
}

/// The events that press `combo` in the focused element: the modifiers go down in order, the
/// key goes down and up, and the modifiers come up in reverse. A key held with Control, Alt or
/// Meta types no text.
pub fn key_events(combo: &Combo) -> Vec<KeyEvent> {
    let event = |kind, key, held, text| {
        let commands = Vec::new();
        KeyEvent { kind, key, modifiers: Modifiers(held), text, commands }
    };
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
    events
        .push(KeyEvent { commands: mac_commands(held, key.code), ..event(down, key, held, typed) });
    events.push(event(KeyKind::Up, key, held, None));
    for &(bit, key) in combo.modifiers.iter().rev() {
        held &= !bit;
        events.push(event(KeyKind::Up, key, held, None));
    }
    events
}

/// Sends `combo`'s key events through `send`. An event that fails, which the bound may cut
/// after it landed, is followed by the `releases` of what was pressed so far, whose own
/// failures are left out, and its failure is returned.
pub async fn press<E>(
    combo: &Combo,
    send: impl AsyncFn(&KeyEvent) -> Result<(), E>,
) -> Result<(), E> {
    let events = key_events(combo);
    for (index, event) in events.iter().enumerate() {
        if let Err(error) = send(event).await {
            for release in releases(&events, index) {
                let _ = send(release).await;
            }
            return Err(error);
        }
    }
    Ok(())
}

/// The events of `key_events` that let go what the events up to `failed`, which failed and may
/// have landed anyway, pressed: each key down so far comes up, a failed key up is sent again,
/// in the order `key_events` lets them go. The ups follow the downs in reverse, so these are
/// the last ones.
fn releases(events: &[KeyEvent], failed: usize) -> &[KeyEvent] {
    let left = (failed + 1).min(events.len().saturating_sub(failed));
    &events[events.len() - left..]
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
