//! Parsing one terminal input string into a keypress: Ink's `parse-keypress.js`, covering the
//! kitty keyboard protocol (`CSI codepoint ; modifiers : event ; text u` and the enhanced
//! legacy keys `CSI n ; modifiers : event ~`), the legacy xterm, rxvt, putty and Cygwin
//! sequences, Alt-prefixed characters and control characters.

use std::sync::LazyLock;

use regex::Regex;

use super::kitty_keyboard::modifiers;
use super::lower_case::LOWER_CASE;

/// Whether a kitty key event is a press, a repeat or a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventType {
    /// The key went down.
    Press,
    /// The key is held and auto-repeating.
    Repeat,
    /// The key came up.
    Release,
}

impl EventType {
    /// The name Ink uses: `"press"`, `"repeat"` or `"release"`.
    pub fn as_str(self) -> &'static str {
        match self {
            EventType::Press => "press",
            EventType::Repeat => "repeat",
            EventType::Release => "release",
        }
    }

    fn resolve(value: f64) -> EventType {
        if value == 3.0 {
            EventType::Release
        } else if value == 2.0 {
            EventType::Repeat
        } else {
            EventType::Press
        }
    }
}

/// One parsed keypress, with the fields of the object Ink's `parseKeypress` returns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Keypress {
    /// Key name (`"up"`, `"return"`, `"a"`, `"f5"`, `"space"`, …), or empty when unknown.
    pub name: String,
    /// Control was held.
    pub ctrl: bool,
    /// Alt or Meta was held (or the key came with an Escape prefix).
    pub meta: bool,
    /// Shift was held.
    pub shift: bool,
    /// The input the keypress was parsed from.
    pub sequence: String,
    /// The input again; absent only for a legacy Return.
    pub raw: Option<String>,
    /// The legacy key code with prefixes and modifiers removed (`"[A"`, `"[3~"`), when the
    /// input was a legacy function-key sequence.
    pub code: Option<String>,
    /// Super was held. Present only for kitty keys.
    pub super_key: Option<bool>,
    /// Hyper was held. Present only for kitty keys.
    pub hyper: Option<bool>,
    /// Caps Lock was on. Present only for kitty keys.
    pub caps_lock: Option<bool>,
    /// Num Lock was on. Present only for kitty keys.
    pub num_lock: Option<bool>,
    /// Press, repeat or release. Present only for kitty keys.
    pub event_type: Option<EventType>,
    /// The input was a kitty keyboard protocol sequence.
    pub is_kitty_protocol: bool,
    /// The kitty key produces text.
    pub is_printable: bool,
    /// The text a printable kitty key produces.
    pub text: Option<String>,
}

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a valid keypress pattern")
}

static META_KEY_CODE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\x1b([a-zA-Z0-9])$"));
static FN_KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:\x1b+)(O|N|\[|\[\[)(?:([0-9]+)(?:;([0-9]+))?([~^$])|(?:1;)?([0-9]+)?([a-zA-Z]))")
});
static KITTY_KEY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\x1b\[([0-9]+)(?:;([0-9]+)(?::([0-9]+))?(?:;([0-9:]+))?)?u$"));
static KITTY_SPECIAL_KEY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\x1b\[([0-9]+);([0-9]+):([0-9]+)([A-Za-z~])$"));

/// Key names for legacy codes (the key code with Escapes and modifiers removed).
fn key_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "OP" | "[P" | "[11~" | "[[A" => "f1",
        "OQ" | "[Q" | "[12~" | "[[B" => "f2",
        "OR" | "[R" | "[13~" | "[[C" => "f3",
        "OS" | "[S" | "[14~" | "[[D" => "f4",
        "[[E" | "[15~" => "f5",
        "[17~" => "f6",
        "[18~" => "f7",
        "[19~" => "f8",
        "[20~" => "f9",
        "[21~" => "f10",
        "[23~" => "f11",
        "[24~" => "f12",
        "[A" | "OA" | "[a" | "Oa" => "up",
        "[B" | "OB" | "[b" | "Ob" => "down",
        "[C" | "OC" | "[c" | "Oc" => "right",
        "[D" | "OD" | "[d" | "Od" => "left",
        "[E" | "OE" | "[e" | "Oe" => "clear",
        "[F" | "OF" | "[4~" | "[8~" | "[8$" | "[8^" => "end",
        "[H" | "OH" | "[1~" | "[7~" | "[7$" | "[7^" => "home",
        "[2~" | "[2$" | "[2^" => "insert",
        "[3~" | "[3$" | "[3^" => "delete",
        "[5~" | "[[5~" | "[5$" | "[5^" => "pageup",
        "[6~" | "[[6~" | "[6$" | "[6^" => "pagedown",
        "[Z" => "tab",
        _ => return None,
    })
}

/// Names Ink treats as keys rather than text: every legacy key name plus `"backspace"`. A
/// legacy keypress with one of these names gives a handler empty input.
pub const NON_ALPHANUMERIC_KEYS: [&str; 25] = [
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
    "up",
    "down",
    "right",
    "left",
    "clear",
    "end",
    "home",
    "insert",
    "delete",
    "pageup",
    "pagedown",
    "tab",
    "backspace",
];

fn is_shift_code(code: &str) -> bool {
    matches!(
        code,
        "[a" | "[b" | "[c" | "[d" | "[e" | "[2$" | "[3$" | "[5$" | "[6$" | "[7$" | "[8$" | "[Z"
    )
}

fn is_ctrl_code(code: &str) -> bool {
    matches!(
        code,
        "Oa" | "Ob" | "Oc" | "Od" | "Oe" | "[2^" | "[3^" | "[5^" | "[6^" | "[7^" | "[8^"
    )
}

/// Names of special kitty codepoints (functional keys in the private use area and a few
/// control characters).
fn kitty_codepoint_name(codepoint: u32) -> Option<&'static str> {
    Some(match codepoint {
        27 => "escape",
        9 => "tab",
        127 | 8 => "backspace",
        57358 => "capslock",
        57359 => "scrolllock",
        57360 => "numlock",
        57361 => "printscreen",
        57362 => "pause",
        57363 => "menu",
        57376 => "f13",
        57377 => "f14",
        57378 => "f15",
        57379 => "f16",
        57380 => "f17",
        57381 => "f18",
        57382 => "f19",
        57383 => "f20",
        57384 => "f21",
        57385 => "f22",
        57386 => "f23",
        57387 => "f24",
        57388 => "f25",
        57389 => "f26",
        57390 => "f27",
        57391 => "f28",
        57392 => "f29",
        57393 => "f30",
        57394 => "f31",
        57395 => "f32",
        57396 => "f33",
        57397 => "f34",
        57398 => "f35",
        57399 => "kp0",
        57400 => "kp1",
        57401 => "kp2",
        57402 => "kp3",
        57403 => "kp4",
        57404 => "kp5",
        57405 => "kp6",
        57406 => "kp7",
        57407 => "kp8",
        57408 => "kp9",
        57409 => "kpdecimal",
        57410 => "kpdivide",
        57411 => "kpmultiply",
        57412 => "kpsubtract",
        57413 => "kpadd",
        57414 => "kpenter",
        57415 => "kpequal",
        57416 => "kpseparator",
        57417 => "kpleft",
        57418 => "kpright",
        57419 => "kpup",
        57420 => "kpdown",
        57421 => "kppageup",
        57422 => "kppagedown",
        57423 => "kphome",
        57424 => "kpend",
        57425 => "kpinsert",
        57426 => "kpdelete",
        57427 => "kpbegin",
        57428 => "mediaplay",
        57429 => "mediapause",
        57430 => "mediaplaypause",
        57431 => "mediareverse",
        57432 => "mediastop",
        57433 => "mediafastforward",
        57434 => "mediarewind",
        57435 => "mediatracknext",
        57436 => "mediatrackprevious",
        57437 => "mediarecord",
        57438 => "lowervolume",
        57439 => "raisevolume",
        57440 => "mutevolume",
        57441 => "leftshift",
        57442 => "leftcontrol",
        57443 => "leftalt",
        57444 => "leftsuper",
        57445 => "lefthyper",
        57446 => "leftmeta",
        57447 => "rightshift",
        57448 => "rightcontrol",
        57449 => "rightalt",
        57450 => "rightsuper",
        57451 => "righthyper",
        57452 => "rightmeta",
        57453 => "isoLevel3Shift",
        57454 => "isoLevel5Shift",
        _ => return None,
    })
}

/// Letter-terminated kitty special keys (`CSI 1 ; modifiers : event letter`).
fn kitty_special_letter_key(terminator: &str) -> Option<&'static str> {
    Some(match terminator {
        "A" => "up",
        "B" => "down",
        "C" => "right",
        "D" => "left",
        "E" => "clear",
        "F" => "end",
        "H" => "home",
        "P" => "f1",
        "Q" => "f2",
        "R" => "f3",
        "S" => "f4",
        _ => return None,
    })
}

/// Number-terminated kitty special keys (`CSI number ; modifiers : event ~`).
fn kitty_special_number_key(number: f64) -> Option<&'static str> {
    if !(0.0..=24.0).contains(&number) {
        return None;
    }
    Some(match number as u32 {
        2 => "insert",
        3 => "delete",
        5 => "pageup",
        6 => "pagedown",
        7 => "home",
        8 => "end",
        11 => "f1",
        12 => "f2",
        13 => "f3",
        14 => "f4",
        15 => "f5",
        17 => "f6",
        18 => "f7",
        19 => "f8",
        20 => "f9",
        21 => "f10",
        23 => "f11",
        24 => "f12",
        _ => return None,
    })
}

/// JavaScript's `parseInt(text, 10)` for a string of ASCII digits (empty gives NaN).
fn parse_digits(text: &str) -> f64 {
    if text.is_empty() {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// JavaScript's ToInt32, which every bitwise operator applies to its operands.
fn to_int32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    let wrapped = value.trunc().rem_euclid(4_294_967_296.0);
    let signed = if wrapped >= 2_147_483_648.0 {
        wrapped - 4_294_967_296.0
    } else {
        wrapped
    };
    signed as i32
}

fn bit(value: f64, mask: i32) -> bool {
    to_int32(value) & mask != 0
}

fn valid_codepoint(codepoint: f64) -> Option<char> {
    if (0.0..=1_114_111.0).contains(&codepoint) {
        char::from_u32(codepoint as u32)
    } else {
        None
    }
}

/// The lower case of one character, as the reference's runtime computes it with
/// `toLowerCase` (its Unicode version, not the one the Rust standard library follows).
pub fn lower_case(character: char) -> String {
    match LOWER_CASE.binary_search_by_key(&(character as u32), |&(code, _)| code) {
        Ok(found) => LOWER_CASE[found].1.to_string(),
        Err(_) => character.to_string(),
    }
}

fn safe_from_code_point(codepoint: f64) -> String {
    valid_codepoint(codepoint).map_or_else(|| "?".to_string(), String::from)
}

struct KittyModifiers {
    ctrl: bool,
    shift: bool,
    meta: bool,
    super_key: bool,
    hyper: bool,
    caps_lock: bool,
    num_lock: bool,
}

fn parse_kitty_modifiers(value: f64) -> KittyModifiers {
    KittyModifiers {
        ctrl: bit(value, modifiers::CTRL),
        shift: bit(value, modifiers::SHIFT),
        meta: bit(value, modifiers::META | modifiers::ALT),
        super_key: bit(value, modifiers::SUPER),
        hyper: bit(value, modifiers::HYPER),
        caps_lock: bit(value, modifiers::CAPS_LOCK),
        num_lock: bit(value, modifiers::NUM_LOCK),
    }
}

fn kitty_keypress(
    sequence: &str,
    name: String,
    mods: KittyModifiers,
    event_type: EventType,
    is_printable: bool,
    text: Option<String>,
) -> Keypress {
    Keypress {
        name,
        ctrl: mods.ctrl,
        meta: mods.meta,
        shift: mods.shift,
        sequence: sequence.to_string(),
        raw: Some(sequence.to_string()),
        code: None,
        super_key: Some(mods.super_key),
        hyper: Some(mods.hyper),
        caps_lock: Some(mods.caps_lock),
        num_lock: Some(mods.num_lock),
        event_type: Some(event_type),
        is_kitty_protocol: true,
        is_printable,
        text,
    }
}

fn parse_kitty_keypress(s: &str) -> Option<Keypress> {
    let captures = KITTY_KEY.captures(s)?;
    let group = |index: usize| captures.get(index).map(|found| found.as_str());
    let codepoint = parse_digits(group(1).unwrap_or_default());
    let modifiers = group(2).map_or(0.0, |value| (parse_digits(value) - 1.0).max(0.0));
    let event_type = group(3).map_or(1.0, parse_digits);
    let character = valid_codepoint(codepoint)?;
    let mut text = group(4).map(|field| {
        field
            .split(':')
            .map(|part| safe_from_code_point(parse_digits(part)))
            .collect::<String>()
    });
    let value = character as u32;
    let (name, is_printable) = if value == 32 {
        ("space".to_string(), true)
    } else if value == 13 {
        ("return".to_string(), true)
    } else if let Some(name) = kitty_codepoint_name(value) {
        (name.to_string(), false)
    } else if (1..=26).contains(&value) {
        (char::from(b'a' + (value - 1) as u8).to_string(), false)
    } else {
        (lower_case(character), true)
    };
    if is_printable && text.as_deref().is_none_or(str::is_empty) {
        text = Some(character.to_string());
    }
    Some(kitty_keypress(
        s,
        name,
        parse_kitty_modifiers(modifiers),
        EventType::resolve(event_type),
        is_printable,
        text,
    ))
}

fn parse_kitty_special_key(s: &str) -> Option<Keypress> {
    let captures = KITTY_SPECIAL_KEY.captures(s)?;
    let group = |index: usize| captures.get(index).map_or("", |found| found.as_str());
    let number = parse_digits(group(1));
    let modifiers = (parse_digits(group(2)) - 1.0).max(0.0);
    let event_type = parse_digits(group(3));
    let terminator = group(4);
    let name = if terminator == "~" {
        kitty_special_number_key(number)
    } else {
        kitty_special_letter_key(terminator)
    }?;
    Some(kitty_keypress(
        s,
        name.to_string(),
        parse_kitty_modifiers(modifiers),
        EventType::resolve(event_type),
        false,
        None,
    ))
}

/// Parses one input string the way Ink's `parseKeypress` does.
pub fn parse_keypress(s: &str) -> Keypress {
    if let Some(keypress) = parse_kitty_keypress(s) {
        return keypress;
    }
    if let Some(keypress) = parse_kitty_special_key(s) {
        return keypress;
    }
    // A kitty CSI-u shape that was rejected (an invalid codepoint) gives a safe empty key
    // rather than falling through to the legacy parser.
    if KITTY_KEY.is_match(s) {
        return Keypress {
            sequence: s.to_string(),
            raw: Some(s.to_string()),
            is_kitty_protocol: true,
            ..Keypress::default()
        };
    }

    let mut key = Keypress {
        sequence: s.to_string(),
        raw: Some(s.to_string()),
        ..Keypress::default()
    };
    let mut chars = s.chars();
    let single = match (chars.next(), chars.next()) {
        (Some(first), None) if (first as u32) < 0x10000 => Some(first),
        _ => None,
    };

    if s == "\r" || s == "\u{1b}\r" {
        key.raw = None;
        key.name = "return".to_string();
        key.meta = s.len() == 2;
    } else if s == "\n" {
        key.name = "enter".to_string();
    } else if s == "\t" {
        key.name = "tab".to_string();
    } else if s == "\u{8}" || s == "\u{1b}\u{8}" || s == "\u{7f}" || s == "\u{1b}\u{7f}" {
        key.name = "backspace".to_string();
        key.meta = s.starts_with('\u{1b}');
    } else if s == "\u{1b}" || s == "\u{1b}\u{1b}" {
        key.name = "escape".to_string();
        key.meta = s.len() == 2;
    } else if s == " " || s == "\u{1b} " {
        key.name = "space".to_string();
        key.meta = s.len() == 2;
    } else if let Some(first) = single.filter(|first| *first <= '\u{1a}') {
        key.name = char::from(first as u8 + b'a' - 1).to_string();
        key.ctrl = true;
    } else if single.is_some_and(|first| first.is_ascii_digit()) {
        key.name = "number".to_string();
    } else if let Some(first) = single.filter(char::is_ascii_lowercase) {
        key.name = first.to_string();
    } else if let Some(first) = single.filter(char::is_ascii_uppercase) {
        key.name = first.to_ascii_lowercase().to_string();
        key.shift = true;
    } else if let Some(parts) = META_KEY_CODE.captures(s) {
        let letter = parts.get(1).map_or("", |found| found.as_str());
        key.name = letter.to_ascii_lowercase();
        key.meta = true;
        key.shift = letter.bytes().all(|byte| byte.is_ascii_uppercase());
    } else if let Some(parts) = FN_KEY.captures(s) {
        let mut segments = s.chars();
        if segments.next() == Some('\u{1b}') && segments.next() == Some('\u{1b}') {
            key.meta = true;
        }
        let group = |index: usize| {
            parts
                .get(index)
                .map(|found| found.as_str())
                .filter(|text| !text.is_empty())
        };
        let code: String = [group(1), group(2), group(4), group(6)]
            .into_iter()
            .flatten()
            .collect();
        let modifier = group(3).or(group(5)).map_or(1.0, parse_digits) - 1.0;
        key.ctrl = bit(modifier, 4);
        key.meta = key.meta || bit(modifier, 10);
        key.shift = bit(modifier, 1);
        key.name = key_name(&code).unwrap_or_default().to_string();
        key.shift = is_shift_code(&code) || key.shift;
        key.ctrl = is_ctrl_code(&code) || key.ctrl;
        key.code = Some(code);
    }
    key
}

#[cfg(test)]
mod tests {
    use super::{EventType, parse_keypress, to_int32};

    #[test]
    fn javascript_int32_wraps_and_drops_non_finite() {
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(4_294_967_296.0), 0);
        assert_eq!(to_int32(4_294_967_300.0), 4);
        assert_eq!(to_int32(2_147_483_648.0), i32::MIN);
        assert_eq!(to_int32(f64::INFINITY), 0);
        assert_eq!(to_int32(f64::NAN), 0);
    }

    #[test]
    fn legacy_and_kitty_arrows() {
        let up = parse_keypress("\u{1b}[A");
        assert_eq!(up.name, "up");
        assert_eq!(up.code.as_deref(), Some("[A"));
        let ctrl_right = parse_keypress("\u{1b}[1;5C");
        assert_eq!(ctrl_right.name, "right");
        assert!(ctrl_right.ctrl);
        let release = parse_keypress("\u{1b}[1;1:3A");
        assert!(release.is_kitty_protocol);
        assert_eq!(release.event_type, Some(EventType::Release));
    }

    #[test]
    fn kitty_text_keys() {
        let key = parse_keypress("\u{1b}[97;5u");
        assert_eq!(key.name, "a");
        assert!(key.ctrl);
        assert!(key.is_printable);
        assert_eq!(key.text.as_deref(), Some("a"));
        let invalid = parse_keypress("\u{1b}[1114112u");
        assert!(invalid.is_kitty_protocol);
        assert_eq!(invalid.name, "");
        assert_eq!(invalid.event_type, None);
    }
}
