//! Pure text-editing transitions for the bottom composer.
//!
//! Each function maps a composer action (see [`super::composer_keymap`]) and the current draft
//! to the next draft. The composer decides which action runs, then calls these functions and
//! commits the result. That keeps the editing rules (chips moving as one unit, readline kill
//! and yank, `\` plus Enter line continuation, slash-command completion on Enter) testable on
//! their own.
//!
//! Cursor offsets are UTF-16 offsets into the value. Pasted and attached content is an atomic
//! token (see [`crate::input::pasted_content`]), so left, right, backspace and delete step over
//! a whole token before falling back to per-character movement.

use ubume_text::js;

use crate::input::input_buffer::{
    delete_input_backward, delete_input_forward, js_to_lower_case, line_boundary, move_cursor_left,
    move_cursor_right, slice16_from, slice16_to, word_boundary,
};
use crate::input::pasted_content::{
    DeleteDirection, HorizontalDirection, delete_adjacent_pasted_content,
    move_across_pasted_content,
};
use crate::input::slash_commands::{SlashCommand, get_slash_command_suggestions};

use super::composer_keymap::DeleteIntent;

pub use crate::input::input_buffer::Draft as DraftState;

/// One character left, or across a whole chip if one is adjacent.
pub fn move_draft_left(value: &str, cursor: usize) -> usize {
    move_across_pasted_content(value, cursor, HorizontalDirection::Left)
        .unwrap_or_else(|| move_cursor_left(value, cursor))
}

/// One character right, or across a whole chip if one is adjacent.
pub fn move_draft_right(value: &str, cursor: usize) -> usize {
    move_across_pasted_content(value, cursor, HorizontalDirection::Right)
        .unwrap_or_else(|| move_cursor_right(value, cursor))
}

/// Backspace: removes an adjacent chip whole, else one character.
pub fn delete_draft_backward(draft: &DraftState) -> DraftState {
    let next =
        delete_adjacent_pasted_content(&draft.value, draft.cursor, DeleteDirection::Backward)
            .unwrap_or_else(|| delete_input_backward(&draft.value, draft.cursor));
    DraftState {
        value: next.value,
        cursor: next.cursor_offset,
    }
}

/// Forward delete: removes an adjacent chip whole, else one character.
///
/// `raw_intent == Some(Backspace)` covers terminals that send the Backspace byte (`DEL`,
/// 0x7f) where the key decoder reports Delete: the edit is a plain backward delete. Unlike
/// [`delete_draft_backward`], that path does not treat chips as one unit, as in the reference.
pub fn delete_draft_forward(draft: &DraftState, raw_intent: Option<DeleteIntent>) -> DraftState {
    if raw_intent == Some(DeleteIntent::Backspace) {
        let next = delete_input_backward(&draft.value, draft.cursor);
        return DraftState {
            value: next.value,
            cursor: next.cursor_offset,
        };
    }
    let next = delete_adjacent_pasted_content(&draft.value, draft.cursor, DeleteDirection::Forward)
        .unwrap_or_else(|| delete_input_forward(&draft.value, draft.cursor));
    DraftState {
        value: next.value,
        cursor: next.cursor_offset,
    }
}

/// The draft after a readline kill, plus the removed text for Ctrl+Y.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KilledDraft {
    /// The text after the kill.
    pub value: String,
    /// The cursor, at the start of the removed range.
    pub cursor: usize,
    /// The removed text.
    pub killed: String,
}

/// Readline kill. Ctrl+W (`"w"`) removes the previous word, Ctrl+U (`"u"`) to the start of
/// the line, and Ctrl+K (`"k"`) to the end of the line; any other shortcut acts as Ctrl+U.
pub fn kill_draft_text(draft: &DraftState, shortcut: &str) -> KilledDraft {
    let DraftState { value, cursor } = draft;
    let cursor = *cursor;
    let edge = if shortcut == "w" {
        word_boundary(value, cursor, -1, true)
    } else {
        line_boundary(value, cursor, shortcut == "k")
    };
    let from = edge.min(cursor);
    let to = edge.max(cursor);
    KilledDraft {
        value: format!("{}{}", slice16_to(value, from), slice16_from(value, to)),
        cursor: from,
        killed: js::slice(value, from as i64, to as i64).to_string(),
    }
}

/// Replaces the `@query` typed before the cursor with a chip token and a trailing space.
///
/// `file_query` is the text after `@` (it may be empty); `token` is the atomic `[File: …]`
/// token, made by the caller because token ids are not deterministic.
pub fn insert_file_token(draft: &DraftState, file_query: &str, token: &str) -> DraftState {
    let start = draft.cursor.saturating_sub(js::utf16_len(file_query) + 1);
    DraftState {
        value: format!(
            "{}{token} {}",
            slice16_to(&draft.value, start),
            slice16_from(&draft.value, draft.cursor)
        ),
        cursor: start + js::utf16_len(token) + 1,
    }
}

/// Replaces the draft with a completed slash command plus a trailing space.
pub fn complete_slash_command(command: &str) -> DraftState {
    DraftState {
        value: format!("{command} "),
        cursor: js::utf16_len(command) + 1,
    }
}

fn matches_command_or_alias(command: &SlashCommand, typed: &str) -> bool {
    command.cmd == typed || command.aliases.contains(&typed)
}

/// What pressing Enter does with the current draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitResolution {
    /// A `\` before the cursor became a newline.
    ContinueLine(DraftState),
    /// A partial slash command was completed instead of submitted.
    CompleteCommand(DraftState),
    /// The draft is sent.
    Submit,
    /// A blank draft: nothing happens.
    Ignore,
}

/// What [`resolve_submit`] looks at.
#[derive(Debug, Clone, Copy)]
pub struct SubmitContext<'a> {
    /// The current draft.
    pub draft: &'a DraftState,
    /// Whether the slash-command list is showing.
    pub show_suggestions: bool,
    /// The suggestions in the list.
    pub suggestions: &'a [&'static SlashCommand],
    /// The highlighted suggestion.
    pub selected_index: usize,
}

/// Decides the outcome of Enter, in this order:
/// 1. A `\` just before the cursor becomes a newline (line continuation).
/// 2. A partial slash command with a highlighted suggestion is completed rather than
///    submitted, unless the draft already names a command or one of its aliases.
/// 3. A non-blank draft is submitted.
/// 4. A blank draft is ignored.
pub fn resolve_submit(context: SubmitContext<'_>) -> SubmitResolution {
    let DraftState { value, cursor } = context.draft;
    let cursor = *cursor;

    if slice16_to(value, cursor).ends_with('\\') {
        return SubmitResolution::ContinueLine(DraftState {
            value: format!(
                "{}\n{}",
                slice16_to(value, cursor - 1),
                slice16_from(value, cursor)
            ),
            cursor,
        });
    }

    let trimmed = js::trim(value);
    let typed = js_to_lower_case(trimmed);
    let names_exact_command = get_slash_command_suggestions(trimmed)
        .iter()
        .any(|command| matches_command_or_alias(command, &typed));
    if !names_exact_command
        && context.show_suggestions
        && !context.suggestions.is_empty()
        && let Some(selected) = context.suggestions.get(context.selected_index)
        && !matches_command_or_alias(selected, &typed)
    {
        return SubmitResolution::CompleteCommand(complete_slash_command(selected.cmd));
    }

    if trimmed.is_empty() {
        SubmitResolution::Ignore
    } else {
        SubmitResolution::Submit
    }
}
