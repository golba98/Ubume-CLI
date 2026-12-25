//! Key to action mapping for the composer, plus the raw escape sequences the composer watches
//! on stdin.
//!
//! [`composer_keymap`] is the single source of truth for composer key bindings. It is pure:
//! the decoded key plus a snapshot of composer state (open search, file or command
//! suggestions, a pending Ctrl+X chord, raw-stdin signals) map to one [`ComposerAction`]. The
//! order of the checks is the precedence: global shortcuts first, then modal states (history
//! search, suggestion lists), then editing.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::clock::Millis;

/// A decoded key press and the kind of a kitty key event, as the terminal's input decoder
/// produces them.
pub use ubume_term::input::{EventType as KeyEventType, Key};

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a valid key sequence pattern")
}

/// The bracketed-paste opener, with or without its ESC byte.
pub static BRACKETED_PASTE_START: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?:\x1B)?\[200~"));

/// The bracketed-paste closer, with or without its ESC byte.
pub static BRACKETED_PASTE_END: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?:\x1B)?\[201~"));

/// The Delete key's sequence, with an optional modifier parameter.
pub static DELETE_ESCAPE_SEQUENCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^\x1B\[3(?:;[0-9]+)?~$"));

/// Shift+Tab in its legacy, xterm, kitty and modifyOtherKeys spellings.
pub static BACKTAB_ESCAPE_SEQUENCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:\x1B\[Z|\x1B\[1;2Z|\x1B\[9;2u|\x1B\[27;2;9~)"));

/// Ctrl+M as the kitty keyboard protocol reports it (distinct from Enter).
pub static CTRL_M_ESCAPE_SEQUENCE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\x1B\[109;5u$"));

/// Ctrl+Alt+P, legacy or kitty.
pub static CTRL_ALT_P_ESCAPE_SEQUENCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:\x1B\x10|\x1B\[112;[78]u)"));

/// A plain chunk at least this long (UTF-16 units) may be the start of an unbracketed paste.
pub const PASTE_CHUNK_CANDIDATE_MIN: usize = 64;

/// An unbracketed paste burst ends once no chunk has arrived for this long.
pub const PASTE_CHUNK_SETTLE_MS: Millis = 12.0;

/// Which delete the terminal actually sent, read from the raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteIntent {
    /// The Backspace byte (`BS` or `DEL`).
    Backspace,
    /// The Delete key's escape sequence.
    Delete,
}

/// Which delete the terminal sent, from the raw bytes of one read.
pub fn resolve_delete_intent_from_raw_input(raw: &str) -> Option<DeleteIntent> {
    if raw == "\u{8}" || raw == "\u{7F}" || raw == "\u{1B}\u{7F}" {
        return Some(DeleteIntent::Backspace);
    }
    if DELETE_ESCAPE_SEQUENCE.is_match(raw) {
        return Some(DeleteIntent::Delete);
    }
    None
}

/// True when the raw bytes contain Shift+Tab.
pub fn is_backtab_sequence(raw: &str) -> bool {
    BACKTAB_ESCAPE_SEQUENCE.is_match(raw)
}

/// The composer state the keymap looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ComposerKeyContext<'a> {
    /// The raw bytes were a mouse report.
    pub mouse_event: bool,
    /// The raw bytes were Shift+Tab.
    pub backtab_event: bool,
    /// The raw bytes were the kitty Ctrl+M.
    pub ctrl_m_event: bool,
    /// The raw bytes were Ctrl+Alt+P.
    pub ctrl_alt_p_event: bool,
    /// The open history search's query, or `None` when no search is open.
    pub search_query: Option<&'a str>,
    /// How many file suggestions are listed.
    pub file_suggestion_count: usize,
    /// The `@query` being completed, if any.
    pub file_query: Option<&'a str>,
    /// Whether the slash-command list is showing.
    pub show_suggestions: bool,
    /// How many slash commands are listed.
    pub suggestion_count: usize,
    /// A Ctrl+X chord is pending.
    pub chord: bool,
}

ubume_core::string_enum! {
    /// What a key does in the composer.
    pub enum ComposerAction {
        Ignore = "ignore",
        RawCycleMode = "raw-cycle-mode",
        CycleMode = "cycle-mode",
        RawModelPicker = "raw-model-picker",
        RawProviderPicker = "raw-provider-picker",
        Quit = "quit",
        Interrupt = "interrupt",
        Redraw = "redraw",
        HistorySearch = "history-search",
        DismissFiles = "dismiss-files",
        Cancel = "cancel",
        StartChord = "start-chord",
        Transcript = "transcript",
        ExternalEditor = "external-editor",
        StartHistorySearch = "start-history-search",
        ModelPicker = "model-picker",
        LineBoundary = "line-boundary",
        LineShortcut = "line-shortcut",
        CharacterShortcut = "character-shortcut",
        WordBoundary = "word-boundary",
        KillText = "kill-text",
        Yank = "yank",
        Undo = "undo",
        PasteImage = "paste-image",
        SendNow = "send-now",
        Newline = "newline",
        Vertical = "vertical",
        AcceptFile = "accept-file",
        AcceptCommand = "accept-command",
        Submit = "submit",
        Left = "left",
        Right = "right",
        Backspace = "backspace",
        Delete = "delete",
        Text = "text",
        SendNowChord = "send-now-chord",
    }
}

/// Maps one key event and the composer state to the action it triggers.
pub fn composer_keymap(input: &str, key: &Key, ctx: &ComposerKeyContext<'_>) -> ComposerAction {
    use ComposerAction as A;
    let ctrl = |letter: &str| key.ctrl && input == letter;
    if ctx.mouse_event {
        return A::Ignore;
    }
    if ctx.backtab_event {
        return A::RawCycleMode;
    }
    if key.tab && key.shift {
        return A::CycleMode;
    }
    if ctx.ctrl_m_event {
        return A::RawModelPicker;
    }
    if ctx.ctrl_alt_p_event {
        return A::RawProviderPicker;
    }
    if ctrl("q") {
        return A::Quit;
    }
    if ctrl("c") {
        return A::Interrupt;
    }
    if ctrl("l") {
        return A::Redraw;
    }
    if ctx.search_query.is_some() {
        return A::HistorySearch;
    }
    if key.escape && ctx.file_suggestion_count > 0 {
        return A::DismissFiles;
    }
    if key.escape {
        return A::Cancel;
    }
    if ctx.chord && ctrl("s") {
        return A::SendNowChord;
    }
    if ctrl("x") {
        return A::StartChord;
    }
    if ctrl("t") {
        return A::Transcript;
    }
    if ctrl("g") {
        return A::ExternalEditor;
    }
    if ctrl("r") {
        return A::StartHistorySearch;
    }
    if ctrl("o") || (key.meta && input == "p") {
        return A::ModelPicker;
    }
    if key.home || key.end {
        return A::LineBoundary;
    }
    if ctrl("a") || ctrl("e") {
        return A::LineShortcut;
    }
    if ctrl("b") || ctrl("f") {
        return A::CharacterShortcut;
    }
    if key.meta && (input == "b" || input == "f") {
        return A::WordBoundary;
    }
    if ctrl("w") || ctrl("u") || ctrl("k") {
        return A::KillText;
    }
    if ctrl("y") {
        return A::Yank;
    }
    if ctrl("_") || ctrl("\u{1F}") {
        return A::Undo;
    }
    if ctrl("v") {
        return A::PasteImage;
    }
    if key.ctrl && key.return_key {
        return A::SendNow;
    }
    if (key.return_key && (key.shift || key.meta)) || ctrl("j") || ctrl("\n") {
        return A::Newline;
    }
    if key.up_arrow || key.down_arrow || ctrl("p") || ctrl("n") {
        return A::Vertical;
    }
    if (key.tab || key.return_key) && ctx.file_suggestion_count > 0 && ctx.file_query.is_some() {
        return A::AcceptFile;
    }
    if (key.tab || key.right_arrow) && ctx.show_suggestions && ctx.suggestion_count > 0 {
        return A::AcceptCommand;
    }
    if key.return_key {
        return A::Submit;
    }
    if key.left_arrow {
        return A::Left;
    }
    if key.right_arrow {
        return A::Right;
    }
    if key.backspace || input == "\u{8}" || (input == "\u{7F}" && !key.delete) {
        return A::Backspace;
    }
    if key.delete || (input == "\u{7F}" && key.delete) {
        return A::Delete;
    }
    if !key.ctrl
        && !key.meta
        && !key.escape
        && !input.is_empty()
        && input != "\u{7F}"
        && input != "\u{8}"
    {
        return A::Text;
    }
    A::Ignore
}
