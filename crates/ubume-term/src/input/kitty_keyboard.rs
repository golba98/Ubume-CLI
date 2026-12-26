//! Kitty keyboard protocol flags and modifier bits, as Ink defines them.
//! See <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>.

/// One progressive-enhancement flag of the kitty keyboard protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KittyFlag {
    /// Report ambiguous keys (Escape, Alt+key, Ctrl+key) as `CSI … u`.
    DisambiguateEscapeCodes,
    /// Report press, repeat and release.
    ReportEventTypes,
    /// Report shifted and base-layout keys.
    ReportAlternateKeys,
    /// Report every key, including text keys, as an escape code.
    ReportAllKeysAsEscapeCodes,
    /// Report the text a key produces.
    ReportAssociatedText,
}

impl KittyFlag {
    /// The flag's bit in the protocol's flag mask.
    pub fn bit(self) -> u32 {
        match self {
            KittyFlag::DisambiguateEscapeCodes => 1,
            KittyFlag::ReportEventTypes => 2,
            KittyFlag::ReportAlternateKeys => 4,
            KittyFlag::ReportAllKeysAsEscapeCodes => 8,
            KittyFlag::ReportAssociatedText => 16,
        }
    }
}

/// The flag mask for a set of flags, as written in `CSI > flags u`.
pub fn resolve_flags(flags: &[KittyFlag]) -> u32 {
    flags.iter().fold(0, |mask, flag| mask | flag.bit())
}

/// The sequence that pushes the given flags onto the terminal's keyboard mode stack, as Ink
/// writes it when the protocol is enabled.
pub fn enable_sequence(flags: &[KittyFlag]) -> String {
    format!("\u{1b}[>{}u", resolve_flags(flags))
}

/// The sequence that pops the keyboard mode Ink pushed, written when the terminal is handed
/// to a child process or released.
pub const DISABLE_SEQUENCE: &str = "\u{1b}[<u";

/// Modifier bits of the kitty protocol. The wire value is one more than the sum of these.
pub mod modifiers {
    /// Shift.
    pub const SHIFT: i32 = 1;
    /// Alt (Option).
    pub const ALT: i32 = 2;
    /// Control.
    pub const CTRL: i32 = 4;
    /// Super (Command, Windows key).
    pub const SUPER: i32 = 8;
    /// Hyper.
    pub const HYPER: i32 = 16;
    /// Meta.
    pub const META: i32 = 32;
    /// Caps Lock is on.
    pub const CAPS_LOCK: i32 = 64;
    /// Num Lock is on.
    pub const NUM_LOCK: i32 = 128;
}

#[cfg(test)]
mod tests {
    use super::{KittyFlag, enable_sequence, resolve_flags};

    #[test]
    fn flags_combine_into_a_mask() {
        assert_eq!(resolve_flags(&[]), 0);
        assert_eq!(resolve_flags(&[KittyFlag::DisambiguateEscapeCodes]), 1);
        assert_eq!(
            resolve_flags(&[
                KittyFlag::DisambiguateEscapeCodes,
                KittyFlag::ReportEventTypes,
                KittyFlag::ReportAlternateKeys,
                KittyFlag::ReportAllKeysAsEscapeCodes,
                KittyFlag::ReportAssociatedText,
            ]),
            31
        );
        assert_eq!(
            enable_sequence(&[KittyFlag::DisambiguateEscapeCodes]),
            "\u{1b}[>1u"
        );
    }
}
