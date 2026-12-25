//! Terminal control sequences, as the reference writes them.

/// Begin and end a synchronized update, so a frame is shown whole.
pub const SYNC_BEGIN: &str = "\u{1B}[?2026h";
pub const SYNC_END: &str = "\u{1B}[?2026l";

/// Clears the viewport and homes the cursor. Scrollback is kept.
pub const CLEAR_VIEWPORT: &str = "\u{1B}[2J\u{1B}[H";
/// Clears the viewport and scrollback and homes the cursor.
pub const CLEAR_TRANSCRIPT: &str = "\u{1B}[2J\u{1B}[3J\u{1B}[H";

pub const ALT_SCREEN_ENTER: &str = "\u{1B}[?1049h";
pub const ALT_SCREEN_LEAVE: &str = "\u{1B}[?1049l";

pub const CURSOR_HIDE: &str = "\u{1B}[?25l";
pub const CURSOR_SHOW: &str = "\u{1B}[?25h";
pub const CURSOR_HOME: &str = "\u{1B}[H";

pub const ERASE_LINE_END: &str = "\u{1B}[K";
pub const ERASE_BELOW: &str = "\u{1B}[J";

pub const BRACKETED_PASTE_ENABLE: &str = "\u{1B}[?2004h";
pub const BRACKETED_PASTE_DISABLE: &str = "\u{1B}[?2004l";

pub const MOUSE_ENABLE: &str = "\u{1B}[?1000h\u{1B}[?1006h";
/// Turns off every mouse mode the app or a crashed child may have left on.
pub const MOUSE_DISABLE: &str = "\u{1B}[?1000l\u{1B}[?1002l\u{1B}[?1003l\u{1B}[?1006l\u{1B}[?1015l";

/// Kitty keyboard protocol with "disambiguate escape codes", pushed on start and popped on exit.
pub const KITTY_KEYBOARD_PUSH: &str = "\u{1B}[>1u";
pub const KITTY_KEYBOARD_POP: &str = "\u{1B}[<u";

/// Resets attributes and ends a synchronized update: written when a queued frame is abandoned.
pub const ABANDON_FRAME: &str = "\u{1B}[0m\u{1B}[?2026l";

/// Puts the terminal's modes back when no renderer is left to do it (a panic, a fatal error):
/// ends a synchronized update, leaves the alternate screen, resets attributes, shows the
/// cursor, and turns off mouse reporting and bracketed paste.
pub const EMERGENCY_RESTORE: &str = "\u{1B}[?2026l\u{1B}[?1049l\u{1B}[0m\u{1B}[?25h\u{1B}[?1000l\u{1B}[?1002l\u{1B}[?1003l\u{1B}[?1006l\u{1B}[?1015l\u{1B}[?2004l";

/// Moves the cursor up `rows` lines. Empty for zero.
pub fn cursor_up(rows: usize) -> String {
    if rows == 0 {
        String::new()
    } else {
        format!("\u{1B}[{rows}A")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_restore_is_built_from_the_named_sequences() {
        let expected = [
            SYNC_END,
            ALT_SCREEN_LEAVE,
            "\u{1B}[0m",
            CURSOR_SHOW,
            MOUSE_DISABLE,
            BRACKETED_PASTE_DISABLE,
        ]
        .concat();
        assert_eq!(EMERGENCY_RESTORE, expected);
    }
}
