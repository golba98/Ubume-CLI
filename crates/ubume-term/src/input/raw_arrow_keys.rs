//! Arrow keys found directly in raw stdin chunks. Panels that also watch raw stdin next to the
//! parsed keys use this as a fallback for arrow presses the parsed key flags miss, for example
//! when a leading Escape was already delivered on its own. A port of the reference's
//! `rawArrowKeys.ts`.

/// An arrow key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArrowDirection {
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
}

impl ArrowDirection {
    /// The reference's name: `"up"`, `"down"`, `"left"` or `"right"`.
    pub fn as_str(self) -> &'static str {
        match self {
            ArrowDirection::Up => "up",
            ArrowDirection::Down => "down",
            ArrowDirection::Left => "left",
            ArrowDirection::Right => "right",
        }
    }
}

/// A left or right arrow key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HorizontalArrowDirection {
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
}

impl HorizontalArrowDirection {
    /// The reference's name: `"left"` or `"right"`.
    pub fn as_str(self) -> &'static str {
        match self {
            HorizontalArrowDirection::Left => "left",
            HorizontalArrowDirection::Right => "right",
        }
    }
}

fn direction(final_byte: u8) -> Option<ArrowDirection> {
    match final_byte {
        b'A' => Some(ArrowDirection::Up),
        b'B' => Some(ArrowDirection::Down),
        b'C' => Some(ArrowDirection::Right),
        b'D' => Some(ArrowDirection::Left),
        _ => None,
    }
}

/// The first arrow key in a raw chunk, in CSI form (`ESC [ C`, `ESC [ 1;5C`) or SS3 form
/// (`ESC O C`); terminals send either depending on cursor-key mode, and modifiers add
/// parameters. Kitty encodes arrows the same way.
pub fn get_arrow_direction(raw: &str) -> Option<ArrowDirection> {
    let bytes = raw.as_bytes();
    for (escape, _) in raw.match_indices('\u{1b}') {
        let mut index = escape + 1;
        match bytes.get(index) {
            Some(b'[') => {
                index += 1;
                while bytes
                    .get(index)
                    .is_some_and(|byte| byte.is_ascii_digit() || *byte == b';')
                {
                    index += 1;
                }
            }
            Some(b'O') => index += 1,
            _ => continue,
        }
        if let Some(found) = bytes.get(index).copied().and_then(direction) {
            return Some(found);
        }
    }
    None
}

/// The first arrow key in a raw chunk when it is left or right; `None` for up and down.
pub fn get_horizontal_arrow_direction(raw: &str) -> Option<HorizontalArrowDirection> {
    match get_arrow_direction(raw)? {
        ArrowDirection::Left => Some(HorizontalArrowDirection::Left),
        ArrowDirection::Right => Some(HorizontalArrowDirection::Right),
        ArrowDirection::Up | ArrowDirection::Down => None,
    }
}

#[cfg(test)]
mod tests {
    use super::ArrowDirection::{Down, Left, Right, Up};
    use super::{HorizontalArrowDirection, get_arrow_direction, get_horizontal_arrow_direction};

    const ESC: &str = "\u{1b}";

    #[test]
    fn resolves_csi_and_application_cursor_arrows() {
        assert_eq!(get_arrow_direction(&format!("{ESC}[A")), Some(Up));
        assert_eq!(get_arrow_direction(&format!("{ESC}[B")), Some(Down));
        assert_eq!(get_arrow_direction(&format!("{ESC}[C")), Some(Right));
        assert_eq!(get_arrow_direction(&format!("{ESC}[D")), Some(Left));
        assert_eq!(get_arrow_direction(&format!("{ESC}OC")), Some(Right));
        assert_eq!(get_arrow_direction(&format!("{ESC}OD")), Some(Left));
    }

    #[test]
    fn resolves_modified_arrows_that_carry_csi_parameters() {
        assert_eq!(get_arrow_direction(&format!("{ESC}[1;5C")), Some(Right));
        assert_eq!(get_arrow_direction(&format!("{ESC}[1;2D")), Some(Left));
    }

    #[test]
    fn finds_an_arrow_that_completes_a_buffered_escape_prefix() {
        assert_eq!(get_arrow_direction(&format!("{ESC}{}", "[C")), Some(Right));
    }

    #[test]
    fn ignores_non_arrow_input() {
        // A bare remnant without ESC is not an arrow.
        assert_eq!(get_arrow_direction("[C"), None);
        assert_eq!(get_arrow_direction(ESC), None);
        assert_eq!(get_arrow_direction("plain text"), None);
        // SGR mouse reports are not arrows.
        assert_eq!(get_arrow_direction(&format!("{ESC}[<0;83;19M")), None);
    }

    #[test]
    fn horizontal_helper_drops_vertical_arrows() {
        assert_eq!(
            get_horizontal_arrow_direction(&format!("{ESC}[C")),
            Some(HorizontalArrowDirection::Right)
        );
        assert_eq!(
            get_horizontal_arrow_direction(&format!("{ESC}[D")),
            Some(HorizontalArrowDirection::Left)
        );
        assert_eq!(get_horizontal_arrow_direction(&format!("{ESC}[A")), None);
        assert_eq!(get_horizontal_arrow_direction(&format!("{ESC}[B")), None);
    }
}
