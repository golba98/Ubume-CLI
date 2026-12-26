//! Turns the key events of a Windows console into the bytes a terminal would send.
//!
//! With virtual terminal input on, the console itself writes escape sequences for the keys
//! that have one, one event for each character. What is left is choosing the events that
//! carry text and joining the two halves of characters outside the basic plane.

/// The Alt key, as Windows numbers it.
const ALT_KEY: u16 = 0x12;

/// One key event of the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleKey {
    pub pressed: bool,
    /// The number of the key on the keyboard.
    pub key: u16,
    /// The UTF-16 unit it types, or 0.
    pub unit: u16,
    /// How often it repeated while it was held.
    pub repeat: u16,
}

/// Joins key events to text across reads.
#[derive(Debug, Default)]
pub struct ConsoleText {
    /// The first half of a character whose second half has not arrived.
    high: Option<u16>,
}

impl ConsoleText {
    /// The text `keys` type, as UTF-8.
    pub fn read(&mut self, keys: &[ConsoleKey]) -> Vec<u8> {
        let units = keys.iter().filter(|key| types(key)).flat_map(|key| {
            let repeat = usize::from(key.repeat.max(1));
            std::iter::repeat_n(key.unit, repeat)
        });
        let mut pending: Vec<u16> = self.high.take().into_iter().chain(units).collect();
        self.high = pending.pop_if(|last| (0xd800..0xdc00).contains(last));
        String::from_utf16_lossy(&pending).into_bytes()
    }
}

/// Whether the event types its character. A character entered by its number (Alt and digits)
/// arrives when Alt is released; every other release types nothing.
fn types(key: &ConsoleKey) -> bool {
    key.unit != 0 && (key.pressed || key.key == ALT_KEY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(unit: u16) -> ConsoleKey {
        ConsoleKey {
            pressed: true,
            key: 0,
            unit,
            repeat: 1,
        }
    }

    fn typed(text: &str) -> Vec<ConsoleKey> {
        text.encode_utf16().map(press).collect()
    }

    #[test]
    fn text_and_escape_sequences_arrive_as_they_are() {
        let mut text = ConsoleText::default();
        assert_eq!(
            text.read(&typed("h\u{e9}\u{1b}[A")),
            "h\u{e9}\u{1b}[A".as_bytes()
        );
        assert_eq!(text.read(&[]), b"");
    }

    #[test]
    fn releases_and_keys_without_text_type_nothing() {
        let mut text = ConsoleText::default();
        let release = ConsoleKey {
            pressed: false,
            ..press(u16::from(b'a'))
        };
        assert_eq!(text.read(&[press(0), release]), b"");
    }

    #[test]
    fn a_held_key_repeats() {
        let held = ConsoleKey {
            repeat: 3,
            ..press(u16::from(b'x'))
        };
        assert_eq!(ConsoleText::default().read(&[held]), b"xxx");
    }

    #[test]
    fn a_character_entered_by_number_arrives_with_the_release_of_alt() {
        let release = ConsoleKey {
            pressed: false,
            key: ALT_KEY,
            ..press(0x20ac)
        };
        assert_eq!(
            ConsoleText::default().read(&[release]),
            "\u{20ac}".as_bytes()
        );
    }

    #[test]
    fn a_character_split_between_two_reads_is_joined() {
        let keys = typed("a\u{1f600}");
        let mut text = ConsoleText::default();
        assert_eq!(text.read(&keys[..2]), b"a");
        assert_eq!(text.read(&keys[2..]), "\u{1f600}".as_bytes());
    }

    #[test]
    fn half_a_character_followed_by_something_else_is_marked() {
        let mut text = ConsoleText::default();
        assert_eq!(text.read(&[press(0xd83d)]), b"");
        assert_eq!(text.read(&typed("b")), "\u{fffd}b".as_bytes());
    }
}
