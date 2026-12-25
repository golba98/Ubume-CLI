//! Playwright's US keyboard: what a key name or character means, and the events it sends.

use ubume_core::Platform;
use ubume_json::{Value, json};

use super::{Failure, Limit, Page};

/// `code`, key code, key code without the key's side (0: the same), `key` and shifted `key`.
type Key = (&'static str, u32, u32, &'static str, &'static str);

/// Playwright's `USKeyboardLayout`, without the keys no name of a tool can reach.
const LAYOUT: &[Key] = &[
    ("Escape", 27, 0, "Escape", ""),
    ("F1", 112, 0, "F1", ""),
    ("F2", 113, 0, "F2", ""),
    ("F3", 114, 0, "F3", ""),
    ("F4", 115, 0, "F4", ""),
    ("F5", 116, 0, "F5", ""),
    ("F6", 117, 0, "F6", ""),
    ("F7", 118, 0, "F7", ""),
    ("F8", 119, 0, "F8", ""),
    ("F9", 120, 0, "F9", ""),
    ("F10", 121, 0, "F10", ""),
    ("F11", 122, 0, "F11", ""),
    ("F12", 123, 0, "F12", ""),
    ("Backquote", 192, 0, "`", "~"),
    ("Digit1", 49, 0, "1", "!"),
    ("Digit2", 50, 0, "2", "@"),
    ("Digit3", 51, 0, "3", "#"),
    ("Digit4", 52, 0, "4", "$"),
    ("Digit5", 53, 0, "5", "%"),
    ("Digit6", 54, 0, "6", "^"),
    ("Digit7", 55, 0, "7", "&"),
    ("Digit8", 56, 0, "8", "*"),
    ("Digit9", 57, 0, "9", "("),
    ("Digit0", 48, 0, "0", ")"),
    ("Minus", 189, 0, "-", "_"),
    ("Equal", 187, 0, "=", "+"),
    ("Backslash", 220, 0, "\\", "|"),
    ("Backspace", 8, 0, "Backspace", ""),
    ("Tab", 9, 0, "Tab", ""),
    ("KeyQ", 81, 0, "q", "Q"),
    ("KeyW", 87, 0, "w", "W"),
    ("KeyE", 69, 0, "e", "E"),
    ("KeyR", 82, 0, "r", "R"),
    ("KeyT", 84, 0, "t", "T"),
    ("KeyY", 89, 0, "y", "Y"),
    ("KeyU", 85, 0, "u", "U"),
    ("KeyI", 73, 0, "i", "I"),
    ("KeyO", 79, 0, "o", "O"),
    ("KeyP", 80, 0, "p", "P"),
    ("BracketLeft", 219, 0, "[", "{"),
    ("BracketRight", 221, 0, "]", "}"),
    ("KeyA", 65, 0, "a", "A"),
    ("KeyS", 83, 0, "s", "S"),
    ("KeyD", 68, 0, "d", "D"),
    ("KeyF", 70, 0, "f", "F"),
    ("KeyG", 71, 0, "g", "G"),
    ("KeyH", 72, 0, "h", "H"),
    ("KeyJ", 74, 0, "j", "J"),
    ("KeyK", 75, 0, "k", "K"),
    ("KeyL", 76, 0, "l", "L"),
    ("Semicolon", 186, 0, ";", ":"),
    ("Quote", 222, 0, "'", "\""),
    ("Enter", 13, 0, "Enter", ""),
    ("ShiftLeft", 160, 16, "Shift", ""),
    ("KeyZ", 90, 0, "z", "Z"),
    ("KeyX", 88, 0, "x", "X"),
    ("KeyC", 67, 0, "c", "C"),
    ("KeyV", 86, 0, "v", "V"),
    ("KeyB", 66, 0, "b", "B"),
    ("KeyN", 78, 0, "n", "N"),
    ("KeyM", 77, 0, "m", "M"),
    ("Comma", 188, 0, ",", "<"),
    ("Period", 190, 0, ".", ">"),
    ("Slash", 191, 0, "/", "?"),
    ("ControlLeft", 162, 17, "Control", ""),
    ("MetaLeft", 91, 0, "Meta", ""),
    ("AltLeft", 164, 18, "Alt", ""),
    ("Space", 32, 0, " ", ""),
    ("PageUp", 33, 0, "PageUp", ""),
    ("PageDown", 34, 0, "PageDown", ""),
    ("Insert", 45, 0, "Insert", ""),
    ("Delete", 46, 0, "Delete", ""),
    ("Home", 36, 0, "Home", ""),
    ("End", 35, 0, "End", ""),
    ("ArrowLeft", 37, 0, "ArrowLeft", ""),
    ("ArrowUp", 38, 0, "ArrowUp", ""),
    ("ArrowRight", 39, 0, "ArrowRight", ""),
    ("ArrowDown", 40, 0, "ArrowDown", ""),
];

/// The keys on the left or right of the keyboard.
const SIDED: [&str; 4] = ["ShiftLeft", "ControlLeft", "MetaLeft", "AltLeft"];

/// What the Mac does with a chord, which Chromium has to be told there.
const MAC_COMMANDS: &[(&str, &[&str])] = &[
    ("Backspace", &["deleteBackward"]),
    ("Enter", &["insertNewline"]),
    ("Escape", &["cancelOperation"]),
    ("ArrowUp", &["moveUp"]),
    ("ArrowDown", &["moveDown"]),
    ("ArrowLeft", &["moveLeft"]),
    ("ArrowRight", &["moveRight"]),
    ("F5", &["complete"]),
    ("Delete", &["deleteForward"]),
    ("Home", &["scrollToBeginningOfDocument"]),
    ("End", &["scrollToEndOfDocument"]),
    ("PageUp", &["scrollPageUp"]),
    ("PageDown", &["scrollPageDown"]),
    ("Shift+Backspace", &["deleteBackward"]),
    ("Shift+Enter", &["insertNewline"]),
    ("Shift+Escape", &["cancelOperation"]),
    ("Shift+ArrowUp", &["moveUpAndModifySelection"]),
    ("Shift+ArrowDown", &["moveDownAndModifySelection"]),
    ("Shift+ArrowLeft", &["moveLeftAndModifySelection"]),
    ("Shift+ArrowRight", &["moveRightAndModifySelection"]),
    ("Shift+F5", &["complete"]),
    ("Shift+Delete", &["deleteForward"]),
    (
        "Shift+Home",
        &["moveToBeginningOfDocumentAndModifySelection"],
    ),
    ("Shift+End", &["moveToEndOfDocumentAndModifySelection"]),
    ("Shift+PageUp", &["pageUpAndModifySelection"]),
    ("Shift+PageDown", &["pageDownAndModifySelection"]),
    ("Control+Tab", &["selectNextKeyView"]),
    ("Control+Enter", &["insertLineBreak"]),
    ("Control+KeyA", &["moveToBeginningOfParagraph"]),
    ("Control+KeyB", &["moveBackward"]),
    ("Control+KeyD", &["deleteForward"]),
    ("Control+KeyE", &["moveToEndOfParagraph"]),
    ("Control+KeyF", &["moveForward"]),
    ("Control+KeyH", &["deleteBackward"]),
    ("Control+KeyK", &["deleteToEndOfParagraph"]),
    ("Control+KeyL", &["centerSelectionInVisibleArea"]),
    ("Control+KeyN", &["moveDown"]),
    (
        "Control+KeyO",
        &["insertNewlineIgnoringFieldEditor", "moveBackward"],
    ),
    ("Control+KeyP", &["moveUp"]),
    ("Control+KeyT", &["transpose"]),
    ("Control+KeyV", &["pageDown"]),
    ("Control+KeyY", &["yank"]),
    (
        "Control+Backspace",
        &["deleteBackwardByDecomposingPreviousCharacter"],
    ),
    ("Control+ArrowUp", &["scrollPageUp"]),
    ("Control+ArrowDown", &["scrollPageDown"]),
    ("Control+ArrowLeft", &["moveToLeftEndOfLine"]),
    ("Control+ArrowRight", &["moveToRightEndOfLine"]),
    ("Shift+Control+Enter", &["insertLineBreak"]),
    ("Shift+Control+Tab", &["selectPreviousKeyView"]),
    (
        "Shift+Control+KeyA",
        &["moveToBeginningOfParagraphAndModifySelection"],
    ),
    ("Shift+Control+KeyB", &["moveBackwardAndModifySelection"]),
    (
        "Shift+Control+KeyE",
        &["moveToEndOfParagraphAndModifySelection"],
    ),
    ("Shift+Control+KeyF", &["moveForwardAndModifySelection"]),
    ("Shift+Control+KeyN", &["moveDownAndModifySelection"]),
    ("Shift+Control+KeyP", &["moveUpAndModifySelection"]),
    ("Shift+Control+KeyV", &["pageDownAndModifySelection"]),
    (
        "Shift+Control+Backspace",
        &["deleteBackwardByDecomposingPreviousCharacter"],
    ),
    ("Shift+Control+ArrowUp", &["scrollPageUp"]),
    ("Shift+Control+ArrowDown", &["scrollPageDown"]),
    (
        "Shift+Control+ArrowLeft",
        &["moveToLeftEndOfLineAndModifySelection"],
    ),
    (
        "Shift+Control+ArrowRight",
        &["moveToRightEndOfLineAndModifySelection"],
    ),
    ("Alt+Backspace", &["deleteWordBackward"]),
    ("Alt+Enter", &["insertNewlineIgnoringFieldEditor"]),
    ("Alt+Escape", &["complete"]),
    (
        "Alt+ArrowUp",
        &["moveBackward", "moveToBeginningOfParagraph"],
    ),
    ("Alt+ArrowDown", &["moveForward", "moveToEndOfParagraph"]),
    ("Alt+ArrowLeft", &["moveWordLeft"]),
    ("Alt+ArrowRight", &["moveWordRight"]),
    ("Alt+Delete", &["deleteWordForward"]),
    ("Alt+PageUp", &["pageUp"]),
    ("Alt+PageDown", &["pageDown"]),
    ("Shift+Alt+Backspace", &["deleteWordBackward"]),
    ("Shift+Alt+Enter", &["insertNewlineIgnoringFieldEditor"]),
    ("Shift+Alt+Escape", &["complete"]),
    (
        "Shift+Alt+ArrowUp",
        &["moveParagraphBackwardAndModifySelection"],
    ),
    (
        "Shift+Alt+ArrowDown",
        &["moveParagraphForwardAndModifySelection"],
    ),
    ("Shift+Alt+ArrowLeft", &["moveWordLeftAndModifySelection"]),
    ("Shift+Alt+ArrowRight", &["moveWordRightAndModifySelection"]),
    ("Shift+Alt+Delete", &["deleteWordForward"]),
    ("Shift+Alt+PageUp", &["pageUp"]),
    ("Shift+Alt+PageDown", &["pageDown"]),
    ("Control+Alt+KeyB", &["moveWordBackward"]),
    ("Control+Alt+KeyF", &["moveWordForward"]),
    ("Control+Alt+Backspace", &["deleteWordBackward"]),
    (
        "Shift+Control+Alt+KeyB",
        &["moveWordBackwardAndModifySelection"],
    ),
    (
        "Shift+Control+Alt+KeyF",
        &["moveWordForwardAndModifySelection"],
    ),
    ("Shift+Control+Alt+Backspace", &["deleteWordBackward"]),
    ("Meta+Backspace", &["deleteToBeginningOfLine"]),
    ("Meta+ArrowUp", &["moveToBeginningOfDocument"]),
    ("Meta+ArrowDown", &["moveToEndOfDocument"]),
    ("Meta+ArrowLeft", &["moveToLeftEndOfLine"]),
    ("Meta+ArrowRight", &["moveToRightEndOfLine"]),
    ("Shift+Meta+Backspace", &["deleteToBeginningOfLine"]),
    (
        "Shift+Meta+ArrowUp",
        &["moveToBeginningOfDocumentAndModifySelection"],
    ),
    (
        "Shift+Meta+ArrowDown",
        &["moveToEndOfDocumentAndModifySelection"],
    ),
    (
        "Shift+Meta+ArrowLeft",
        &["moveToLeftEndOfLineAndModifySelection"],
    ),
    (
        "Shift+Meta+ArrowRight",
        &["moveToRightEndOfLineAndModifySelection"],
    ),
    ("Meta+KeyA", &["selectAll"]),
    ("Meta+KeyC", &["copy"]),
    ("Meta+KeyX", &["cut"]),
    ("Meta+KeyV", &["paste"]),
    ("Meta+KeyZ", &["undo"]),
    ("Shift+Meta+KeyZ", &["redo"]),
];

/// The modifiers in the order Playwright names them in a chord, with their bit.
const MODIFIERS: [(&str, u32); 4] = [("Shift", 8), ("Control", 2), ("Alt", 1), ("Meta", 4)];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Description {
    key: String,
    code: &'static str,
    key_code: u32,
    text: String,
    location: u32,
}

/// What a key name or character means while these modifiers are held.
fn describe(name: &str, held: u32) -> Option<Description> {
    let name = match name {
        "Shift" => "ShiftLeft",
        "Control" => "ControlLeft",
        "Alt" => "AltLeft",
        "Meta" => "MetaLeft",
        "\n" | "\r" => "Enter",
        other => other,
    };
    let by_code = LAYOUT.iter().find(|key| key.0 == name);
    let (entry, shifted) = match by_code {
        // Shift changes what a key named by its place gives, not a character asked for.
        Some(entry) => (entry, held & 8 != 0 && !entry.4.is_empty()),
        None => match LAYOUT.iter().find(|key| key.3 == name && name.len() == 1) {
            Some(entry) => (entry, false),
            None => (
                LAYOUT
                    .iter()
                    .find(|key| !key.4.is_empty() && key.4 == name)?,
                true,
            ),
        },
    };
    let (code, key_code, unsided, key, shift_key) = *entry;
    let key = if shifted { shift_key } else { key };
    let mut text = match key {
        _ if key.len() == 1 => key.to_string(),
        "Enter" => "\r".to_string(),
        _ => String::new(),
    };
    if held != 0 && held != 8 {
        text.clear();
    }
    Some(Description {
        key: key.to_string(),
        code,
        key_code: if unsided == 0 { key_code } else { unsided },
        text,
        location: u32::from(SIDED.contains(&code)),
    })
}

/// The keys of a chord such as `Control+A`; a `+` of its own is a key.
fn chord(keys: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut building = String::new();
    for character in keys.chars() {
        if character == '+' && !building.is_empty() {
            parts.push(std::mem::take(&mut building));
        } else {
            building.push(character);
        }
    }
    parts.push(building);
    parts
}

/// The keyboard during one action: which modifiers are down.
struct Keyboard<'a> {
    page: &'a Page,
    limit: Limit<'a>,
    held: u32,
    mac: bool,
    platform: Platform,
}

impl<'a> Keyboard<'a> {
    fn new(page: &'a Page, limit: Limit<'a>) -> Keyboard<'a> {
        let state = page.connection.lock();
        Keyboard {
            page,
            limit,
            held: 0,
            mac: state.user_agent.contains("Macintosh"),
            platform: state.platform,
        }
    }

    fn key(&mut self, name: &str, down: bool) -> Result<(), Failure> {
        let name = match name {
            "ControlOrMeta" if self.platform == Platform::Darwin => "Meta",
            "ControlOrMeta" => "Control",
            other => other,
        };
        let description = describe(name, self.held)
            .ok_or_else(|| Failure::failed(format!("Unknown key: \"{name}\"")))?;
        let modifier = MODIFIERS
            .iter()
            .find(|(name, _)| *name == description.key)
            .map_or(0, |(_, bit)| *bit);
        if down {
            self.held |= modifier;
        } else {
            self.held &= !modifier;
        }
        let mut event = json!({
            "type": if !down { "keyUp" } else if description.text.is_empty() { "rawKeyDown" } else { "keyDown" },
            "modifiers": self.held,
            "windowsVirtualKeyCode": description.key_code,
            "code": description.code,
            "key": description.key,
            "location": description.location
        });
        if down {
            event["commands"] = self.commands(description.code);
            event["text"] = json!(description.text);
            event["unmodifiedText"] = json!(description.text);
            event["autoRepeat"] = json!(false);
            event["isKeypad"] = json!(false);
        }
        self.page
            .call("Input.dispatchKeyEvent", event, self.limit)
            .map(|_| ())
    }

    fn commands(&self, code: &str) -> Value {
        if !self.mac {
            return json!([]);
        }
        let mut chord: Vec<&str> = MODIFIERS
            .iter()
            .filter(|(_, bit)| self.held & bit != 0)
            .map(|(name, _)| *name)
            .collect();
        chord.push(code);
        let chord = chord.join("+");
        let commands = MAC_COMMANDS
            .iter()
            .find(|(of, _)| *of == chord)
            .map_or(&[][..], |(_, commands)| *commands);
        json!(
            commands
                .iter()
                .filter(|command| !command.starts_with("insert"))
                .collect::<Vec<_>>()
        )
    }

    fn press(&mut self, keys: &str) -> Result<(), Failure> {
        let mut parts = chord(keys);
        let key = parts.pop().unwrap_or_default();
        for modifier in &parts {
            self.key(modifier, true)?;
        }
        self.key(&key, true)?;
        self.key(&key, false)?;
        for modifier in parts.iter().rev() {
            self.key(modifier, false)?;
        }
        Ok(())
    }
}

/// Presses a key or chord wherever the focus is.
pub(super) fn press(page: &Page, keys: &str, limit: Limit<'_>) -> Result<(), Failure> {
    Keyboard::new(page, limit).press(keys)
}

/// Types text one character at a time: as a key where the keyboard has one.
pub(super) fn type_text(page: &Page, text: &str, limit: Limit<'_>) -> Result<(), Failure> {
    let mut keyboard = Keyboard::new(page, limit);
    for character in text.chars() {
        let character = character.to_string();
        if describe(&character, 0).is_some() {
            keyboard.press(&character)?;
        } else {
            insert_text(page, &character, limit)?;
        }
    }
    Ok(())
}

/// Puts text where the focus is, without key events.
pub(super) fn insert_text(page: &Page, text: &str, limit: Limit<'_>) -> Result<(), Failure> {
    page.call("Input.insertText", json!({ "text": text }), limit)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_splits_at_plus_and_keeps_a_plus_of_its_own() {
        assert_eq!(chord("Control+A"), ["Control", "A"]);
        assert_eq!(chord("+"), ["+"]);
        assert_eq!(chord("Shift++"), ["Shift", "+"]);
    }

    #[test]
    fn a_name_means_what_playwright_says_it_means() {
        let of = |name, held| {
            let found = describe(name, held).expect(name);
            (found.key, found.code, found.key_code, found.text)
        };
        let want = |key: &str, code, key_code, text: &str| {
            (key.to_string(), code, key_code, text.to_string())
        };
        assert_eq!(of("a", 0), want("a", "KeyA", 65, "a"));
        assert_eq!(of("A", 0), want("A", "KeyA", 65, "A"));
        assert_eq!(of("a", 8), want("a", "KeyA", 65, "a"));
        assert_eq!(of("KeyA", 8), want("A", "KeyA", 65, "A"));
        assert_eq!(of("A", 2), want("A", "KeyA", 65, ""));
        assert_eq!(of("7", 0), want("7", "Digit7", 55, "7"));
        assert_eq!(of("Enter", 0), want("Enter", "Enter", 13, "\r"));
        assert_eq!(of("Space", 0), want(" ", "Space", 32, " "));
        assert_eq!(of("Tab", 0), want("Tab", "Tab", 9, ""));
        assert_eq!(of("Control", 0), want("Control", "ControlLeft", 17, ""));
        assert!(describe("é", 0).is_none());
        assert!(describe("F13", 0).is_none());
    }
}
