//! What an input handler receives for one emitted input string: the `(input, key)` pair Ink's
//! `useInput` builds from a parsed keypress, including its kitty keyboard protocol rules.

use super::keypress::{EventType, Keypress, NON_ALPHANUMERIC_KEYS, parse_keypress};

/// The key flags a handler sees, mirroring Ink's `Key` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Key {
    /// Up arrow.
    pub up_arrow: bool,
    /// Down arrow.
    pub down_arrow: bool,
    /// Left arrow.
    pub left_arrow: bool,
    /// Right arrow.
    pub right_arrow: bool,
    /// Page Down.
    pub page_down: bool,
    /// Page Up.
    pub page_up: bool,
    /// Home.
    pub home: bool,
    /// End.
    pub end: bool,
    /// Return (Ink's `key.return`).
    pub return_key: bool,
    /// Escape.
    pub escape: bool,
    /// Control was held.
    pub ctrl: bool,
    /// Shift was held, or the input is one upper-case ASCII letter.
    pub shift: bool,
    /// Tab (also Shift+Tab, with `shift`).
    pub tab: bool,
    /// Backspace.
    pub backspace: bool,
    /// Delete (forward delete).
    pub delete: bool,
    /// Alt or Meta was held.
    pub meta: bool,
    /// Super was held (kitty only; Ink's `key.super`).
    pub super_key: bool,
    /// Hyper was held (kitty only).
    pub hyper: bool,
    /// Caps Lock was on (kitty only).
    pub caps_lock: bool,
    /// Num Lock was on (kitty only).
    pub num_lock: bool,
    /// Press, repeat or release (kitty only).
    pub event_type: Option<EventType>,
}

/// One handler call: the input text and the key flags.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyInput {
    /// The text Ink passes as `input`: printable text, a Ctrl letter's name, or empty for keys.
    pub input: String,
    /// The key flags.
    pub key: Key,
}

/// Builds the handler call for a parsed keypress, as `useInput` does.
pub fn key_input(keypress: &Keypress) -> KeyInput {
    let name = keypress.name.as_str();
    let mut key = Key {
        up_arrow: name == "up",
        down_arrow: name == "down",
        left_arrow: name == "left",
        right_arrow: name == "right",
        page_down: name == "pagedown",
        page_up: name == "pageup",
        home: name == "home",
        end: name == "end",
        return_key: name == "return",
        escape: name == "escape",
        ctrl: keypress.ctrl,
        shift: keypress.shift,
        tab: name == "tab",
        backspace: name == "backspace",
        delete: name == "delete",
        meta: keypress.meta,
        super_key: keypress.super_key.unwrap_or(false),
        hyper: keypress.hyper.unwrap_or(false),
        caps_lock: keypress.caps_lock.unwrap_or(false),
        num_lock: keypress.num_lock.unwrap_or(false),
        event_type: keypress.event_type,
    };

    let mut input = if keypress.is_kitty_protocol {
        if keypress.is_printable {
            keypress.text.clone().unwrap_or_else(|| name.to_string())
        } else if keypress.ctrl && name.encode_utf16().count() == 1 {
            // Ctrl+letter in the codepoint 1–26 form: not text, but handlers match on the letter.
            name.to_string()
        } else {
            String::new()
        }
    } else if keypress.ctrl {
        name.to_string()
    } else {
        keypress.sequence.clone()
    };

    if !keypress.is_kitty_protocol && NON_ALPHANUMERIC_KEYS.contains(&name) {
        input.clear();
    }
    // Drop the Escape of a broken or incomplete sequence the parser did not resolve.
    if let Some(rest) = input.strip_prefix('\u{1b}') {
        input = rest.to_string();
    }
    let mut chars = input.chars();
    if let (Some(only), None) = (chars.next(), chars.next())
        && only.is_ascii_uppercase()
    {
        key.shift = true;
    }
    KeyInput { input, key }
}

/// Parses one emitted input string and builds the handler call for it.
pub fn parse_input(data: &str) -> KeyInput {
    key_input(&parse_keypress(data))
}

#[cfg(test)]
mod tests {
    use super::parse_input;

    #[test]
    fn keys_give_empty_input_and_text_passes_through() {
        let up = parse_input("\u{1b}[A");
        assert_eq!(up.input, "");
        assert!(up.key.up_arrow);
        let text = parse_input("hello");
        assert_eq!(text.input, "hello");
        let ctrl_c = parse_input("\u{3}");
        assert_eq!(ctrl_c.input, "c");
        assert!(ctrl_c.key.ctrl);
        let escape = parse_input("\u{1b}");
        assert_eq!(escape.input, "");
        assert!(escape.key.escape);
        let shifted = parse_input("A");
        assert!(shifted.key.shift);
    }

    #[test]
    fn kitty_ctrl_letters_keep_their_name() {
        let ctrl_c = parse_input("\u{1b}[99;5u");
        assert_eq!(ctrl_c.input, "c");
        assert!(ctrl_c.key.ctrl);
        let ctrl_m = parse_input("\u{1b}[109;5u");
        assert_eq!(ctrl_m.input, "m");
        let release = parse_input("\u{1b}[97;1:3u");
        assert_eq!(release.input, "a");
        assert_eq!(release.key.event_type, Some(super::EventType::Release));
    }
}
