//! The pure text-editing model behind the composer: sanitizing input, cursor movement,
//! insertion and deletion, wrapping into a scrollable viewport, horizontal row windowing,
//! word, line and vertical navigation, coalescing undo, and history search.
//!
//! Cursor offsets are UTF-16 code units into the string, as the reference stores them, so a
//! cursor saved in a draft or reported to the user means the same thing in both apps. Every
//! operation keeps the cursor off the middle of a surrogate pair, and the word and vertical
//! helpers snap out of the middle of atomic chips (see [`super::pasted_content`]). Widths are
//! terminal cells from [`ubume_text::width`], not string lengths.
//!
//! Owns no state except [`InputUndo`], which the caller holds.

use std::sync::LazyLock;

use regex::Regex;
use ubume_core::clock::Millis;
use ubume_text::{WrappedRow, js, units, width, wrap_rows};

use super::pasted_content::find_pasted_content_span;

mod unicode_tables;

/// A wrapped composer row: its text and UTF-16 source offsets.
pub type WrappedInputRow = WrappedRow;

/// A value and cursor after an edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputEdit {
    /// The edited text.
    pub value: String,
    /// The cursor, as a UTF-16 offset into `value`.
    pub cursor_offset: usize,
}

/// The wrapped row and cell column a cursor offset falls on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorLocation {
    /// Index of the wrapped row.
    pub row: usize,
    /// Terminal cells before the cursor on that row.
    pub column: usize,
}

/// What [`create_input_viewport`] needs: the text, the cursor, and the window size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputViewportParams<'a> {
    /// The composer text (normalized again before wrapping).
    pub text: &'a str,
    /// The cursor, as a UTF-16 offset into `text`.
    pub cursor_offset: usize,
    /// Cells available per row.
    pub width: usize,
    /// Rows the viewport may show; at least one is shown.
    pub max_visible_rows: usize,
    /// The scroll row persisted from the previous render, if any.
    pub scroll_row: Option<usize>,
}

/// All wrapped rows plus the visible window of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputViewport {
    /// Every wrapped row of the text.
    pub rows: Vec<WrappedInputRow>,
    /// The rows inside the window, starting at `scroll_row`.
    pub visible_rows: Vec<WrappedInputRow>,
    /// The row holding the cursor, counted from the first row.
    pub cursor_row: usize,
    /// Cells before the cursor on its row.
    pub cursor_column: usize,
    /// The first visible row; callers persist it and pass it back on the next render.
    pub scroll_row: usize,
}

/// The bordered composer row's chrome widths and prompt glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComposerRowChrome {
    /// Cells of the left border.
    pub border_left: usize,
    /// Cells of the right border.
    pub border_right: usize,
    /// Cells of padding inside the left border.
    pub padding_left: usize,
    /// Cells of padding inside the right border.
    pub padding_right: usize,
    /// The prompt drawn before the text.
    pub prompt: &'static str,
}

/// The composer row as drawn; [`get_composer_row_layout`] and the renderer must agree on it.
pub const COMPOSER_ROW_CHROME: ComposerRowChrome = ComposerRowChrome {
    border_left: 1,
    border_right: 1,
    padding_left: 1,
    padding_right: 1,
    prompt: "❯ ",
};

/// A composer row's outer width split into its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComposerRowLayout {
    /// Cells inside the border and padding.
    pub body_width: usize,
    /// Cells of the prompt glyph.
    pub prompt_width: usize,
    /// Cells left for editable text.
    pub editor_width: usize,
}

/// One rendered composer row cut to the visible width around the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRowWindow {
    /// Text before the cursor cell.
    pub before: String,
    /// The cursor cell's grapheme: `" "` past the end, empty when no cursor was asked for.
    pub current: String,
    /// Text after the cursor cell.
    pub after: String,
    /// The cursor's cell column inside the window.
    pub cursor_column: usize,
}

/// Composer text plus cursor offset: the draft the composer edits and [`InputUndo`]
/// snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Draft {
    /// The text.
    pub value: String,
    /// The cursor, as a UTF-16 offset into `value`.
    pub cursor: usize,
}

/// Where a vertical move lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerticalMove {
    /// The new cursor (unchanged at a boundary).
    pub cursor: usize,
    /// The sticky column the move aimed for.
    pub column: usize,
    /// True when there is no row in that direction, so callers can fall through to history.
    pub boundary: bool,
}

// ─── UTF-16 helpers ──────────────────────────────────────────────────────────────────────

/// True when UTF-16 offset `offset` falls between the two halves of a surrogate pair.
fn inside_surrogate_pair(text: &str, offset: usize) -> bool {
    let mut seen = 0;
    for scalar in text.chars() {
        let next = seen + scalar.len_utf16();
        if next > offset {
            return offset > seen;
        }
        seen = next;
    }
    false
}

/// UTF-16 length of the scalar starting exactly at `offset`, if one starts there.
fn scalar_len_at(text: &str, offset: usize) -> Option<usize> {
    let mut seen = 0;
    for scalar in text.chars() {
        if seen == offset {
            return Some(scalar.len_utf16());
        }
        seen += scalar.len_utf16();
        if seen > offset {
            return None;
        }
    }
    None
}

/// UTF-16 length of the scalar ending exactly at `offset`, if one ends there.
fn scalar_len_before(text: &str, offset: usize) -> Option<usize> {
    let mut seen = 0;
    for scalar in text.chars() {
        let next = seen + scalar.len_utf16();
        if next == offset {
            return Some(scalar.len_utf16());
        }
        if next > offset {
            return None;
        }
        seen = next;
    }
    None
}

/// `text.slice(start, end)` with UTF-16 offsets.
pub(crate) fn slice16(text: &str, start: usize, end: usize) -> &str {
    js::slice(text, start as i64, end as i64)
}

/// `text.slice(start)` with a UTF-16 offset.
pub(crate) fn slice16_from(text: &str, start: usize) -> &str {
    &text[js::byte_index_at_utf16(text, start)..]
}

/// `text.slice(0, end)` with a UTF-16 offset.
pub(crate) fn slice16_to(text: &str, end: usize) -> &str {
    &text[..js::byte_index_at_utf16(text, end)]
}

// ─── Normalizing ─────────────────────────────────────────────────────────────────────────

/// An SGR mouse report (`ESC [ < b ; x ; y M|m`), with or without its ESC byte.
static LEAKED_SGR_MOUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\x1B)?\[<[0-9]+;[0-9]+;[0-9]+[Mm]").expect("a valid mouse report pattern")
});

/// Canonicalizes text entering the buffer: drops leaked mouse reports, strips terminal
/// control sequences and normalizes line breaks. Applied to both the existing value and the
/// inserted text on every edit.
pub fn normalize_input_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let without_mouse = LEAKED_SGR_MOUSE.replace_all(text, "");
    let sanitized = ubume_text::sanitize::sanitize_terminal_input(&without_mouse);
    ubume_text::normalize_line_breaks(&sanitized).into_owned()
}

/// Removes leaked SGR mouse reports only, without any other sanitizing.
pub fn strip_mouse_escapes(input: &str) -> String {
    LEAKED_SGR_MOUSE.replace_all(input, "").into_owned()
}

/// Clamps `cursor_offset` into `0..=len` and moves it back one unit when it would split a
/// surrogate pair.
pub fn normalize_cursor_offset(text: &str, cursor_offset: usize) -> usize {
    let safe = cursor_offset.min(js::utf16_len(text));
    if safe > 0 && inside_surrogate_pair(text, safe) {
        return safe - 1;
    }
    safe
}

// ─── Cursor movement ─────────────────────────────────────────────────────────────────────

/// Moves one code point left (two UTF-16 units across a surrogate pair).
pub fn move_cursor_left(text: &str, cursor_offset: usize) -> usize {
    let safe = normalize_cursor_offset(text, cursor_offset);
    if safe == 0 {
        return 0;
    }
    safe - scalar_len_before(text, safe).unwrap_or(1)
}

/// Moves one code point right (two UTF-16 units across a surrogate pair).
pub fn move_cursor_right(text: &str, cursor_offset: usize) -> usize {
    let safe = normalize_cursor_offset(text, cursor_offset);
    let length = js::utf16_len(text);
    if safe >= length {
        return length;
    }
    safe + scalar_len_at(text, safe).unwrap_or(1)
}

// ─── Text mutations ──────────────────────────────────────────────────────────────────────

/// Inserts normalized `text` at the cursor; the cursor ends after the inserted text.
pub fn insert_input_text(value: &str, cursor_offset: usize, text: &str) -> InputEdit {
    let value = normalize_input_text(value);
    let safe = normalize_cursor_offset(&value, cursor_offset);
    let inserted = normalize_input_text(text);
    let mut out = String::with_capacity(value.len() + inserted.len());
    out.push_str(slice16_to(&value, safe));
    out.push_str(&inserted);
    out.push_str(slice16_from(&value, safe));
    InputEdit {
        value: out,
        cursor_offset: safe + js::utf16_len(&inserted),
    }
}

/// Backspace: deletes one code point before the cursor. Callers handle whole-chip deletion.
pub fn delete_input_backward(value: &str, cursor_offset: usize) -> InputEdit {
    let value = normalize_input_text(value);
    let safe = normalize_cursor_offset(&value, cursor_offset);
    if safe == 0 {
        return InputEdit {
            value,
            cursor_offset: 0,
        };
    }
    let previous = move_cursor_left(&value, safe);
    let out = format!(
        "{}{}",
        slice16_to(&value, previous),
        slice16_from(&value, safe)
    );
    InputEdit {
        value: out,
        cursor_offset: previous,
    }
}

/// Delete key: deletes one code point after the cursor; the cursor does not move.
pub fn delete_input_forward(value: &str, cursor_offset: usize) -> InputEdit {
    let value = normalize_input_text(value);
    let safe = normalize_cursor_offset(&value, cursor_offset);
    if safe >= js::utf16_len(&value) {
        return InputEdit {
            value,
            cursor_offset: safe,
        };
    }
    let next = move_cursor_right(&value, safe);
    let out = format!("{}{}", slice16_to(&value, safe), slice16_from(&value, next));
    InputEdit {
        value: out,
        cursor_offset: safe,
    }
}

// ─── Viewport ────────────────────────────────────────────────────────────────────────────

/// Wraps normalized text into rows of at most `width` cells, keeping source offsets per row.
pub fn wrap_input_rows(text: &str, width: usize) -> Vec<WrappedInputRow> {
    wrap_rows(&normalize_input_text(text), width, None)
}

/// Finds the wrapped row and cell column of a UTF-16 cursor offset. Offsets past the end land
/// at the end of the last row.
pub fn locate_cursor(rows: &[WrappedInputRow], cursor_offset: usize) -> CursorLocation {
    for (index, row) in rows.iter().enumerate() {
        if cursor_offset <= row.end {
            let relative = cursor_offset.min(row.end).saturating_sub(row.start);
            return CursorLocation {
                row: index,
                column: width(slice16_to(&row.text, relative)),
            };
        }
    }
    match rows.last() {
        Some(last) => CursorLocation {
            row: rows.len() - 1,
            column: width(&last.text),
        },
        None => CursorLocation { row: 0, column: 0 },
    }
}

/// The smallest scroll change that keeps `cursor_row` inside a window of `visible_row_count`
/// rows, never scrolling past the last full window. `total_row_count` defaults to
/// `cursor_row + 1`.
pub fn clamp_scroll_to_cursor(
    scroll_row: usize,
    cursor_row: usize,
    visible_row_count: usize,
    total_row_count: Option<usize>,
) -> usize {
    let total = total_row_count.unwrap_or(cursor_row + 1);
    let visible = visible_row_count.max(1);
    let max_scroll = total.saturating_sub(visible);
    let mut next = scroll_row.min(max_scroll);
    if cursor_row < next {
        next = cursor_row;
    }
    if cursor_row >= next + visible {
        next = cursor_row + 1 - visible;
    }
    next.min(max_scroll)
}

/// Wraps the text and computes the visible slice, the cursor's row and column, and the
/// clamped scroll row. The viewport only scrolls when the cursor leaves it.
pub fn create_input_viewport(params: InputViewportParams<'_>) -> InputViewport {
    let rows = wrap_input_rows(params.text, params.width);
    let cursor = locate_cursor(&rows, params.cursor_offset);
    let scroll_row = clamp_scroll_to_cursor(
        params.scroll_row.unwrap_or(0),
        cursor.row,
        params.max_visible_rows,
        Some(rows.len()),
    );
    let end = (scroll_row + params.max_visible_rows.max(1)).min(rows.len());
    let visible_rows = rows
        .get(scroll_row.min(end)..end)
        .map(<[WrappedInputRow]>::to_vec)
        .unwrap_or_default();
    InputViewport {
        rows,
        visible_rows,
        cursor_row: cursor.row,
        cursor_column: cursor.column,
        scroll_row,
    }
}

/// Splits a composer row's outer width into body (inside border and padding), prompt and
/// editable text widths, as [`COMPOSER_ROW_CHROME`] is drawn.
pub fn get_composer_row_layout(total_width: usize) -> ComposerRowLayout {
    let chrome = COMPOSER_ROW_CHROME;
    let body_width = total_width.saturating_sub(
        chrome.border_left + chrome.border_right + chrome.padding_left + chrome.padding_right,
    );
    let prompt_width = width(chrome.prompt);
    ComposerRowLayout {
        body_width,
        prompt_width,
        editor_width: body_width.saturating_sub(prompt_width),
    }
}

/// Bounds a wrapped row, including its highlighted character or trailing cursor, to
/// `width_cells` cells. When the row is wider, the window shifts right just enough to keep the
/// cursor cell visible. `cursor_column` may be fractional; `None` asks for no cursor.
pub fn create_input_row_window(
    text: &str,
    width_cells: usize,
    cursor_column: Option<f64>,
) -> InputRowWindow {
    if width_cells == 0 {
        return InputRowWindow {
            before: String::new(),
            current: String::new(),
            after: String::new(),
            cursor_column: 0,
        };
    }
    // The renderer advances at least one cell per grapheme, even for invisible ids. Keep
    // zero-cell units in the buffer, but never draw them.
    let units: Vec<_> = units(text)
        .into_iter()
        .filter(|unit| unit.width > 0)
        .collect();
    let mut column = 0;
    let mut cursor_index = units.len();
    let mut columns = Vec::with_capacity(units.len());
    for (index, unit) in units.iter().enumerate() {
        let start = column;
        if let Some(cursor) = cursor_column
            && cursor_index == units.len()
            && unit.width > 0
            && (start + unit.width) as f64 > cursor
        {
            cursor_index = index;
        }
        column += unit.width;
        columns.push(start);
    }
    let has_cursor = cursor_column.is_some();
    let cursor_start = columns.get(cursor_index).copied().unwrap_or(column);
    let current = if has_cursor {
        units.get(cursor_index).map_or(" ", |unit| unit.text)
    } else {
        ""
    };
    let cursor_width = width(current);
    // A wide glyph cannot fit in a one-cell viewport: show a cursor cell instead.
    if cursor_width > width_cells {
        return InputRowWindow {
            before: String::new(),
            current: " ".to_string(),
            after: String::new(),
            cursor_column: 0,
        };
    }
    let mut start_index = 0;
    if has_cursor {
        let minimum_start = (cursor_start + cursor_width).saturating_sub(width_cells);
        while start_index < cursor_index
            && columns.get(start_index).copied().unwrap_or(column) < minimum_start
        {
            start_index += 1;
        }
    }
    let mut used = 0;
    let mut before = String::new();
    let mut after = String::new();
    for (index, unit) in units.iter().enumerate().skip(start_index) {
        if used + unit.width > width_cells {
            break;
        }
        if !has_cursor || index < cursor_index {
            before.push_str(unit.text);
        } else if index > cursor_index {
            after.push_str(unit.text);
        }
        used += unit.width;
    }
    let cursor_column = width(&before);
    InputRowWindow {
        before,
        current: current.to_string(),
        after,
        cursor_column,
    }
}

// ─── Navigation ──────────────────────────────────────────────────────────────────────────

/// Snaps an offset strictly inside a chip to the chip edge in `direction`.
fn atomic_offset(value: &str, offset: usize, direction: isize) -> usize {
    match find_pasted_content_span(value, offset) {
        Some(span) if offset > span.start && offset < span.end => {
            if direction < 0 {
                span.start
            } else {
                span.end
            }
        }
        _ => normalize_cursor_offset(value, offset),
    }
}

/// Offset of the start (`end == false`) or end (`end == true`) of the logical line at
/// `cursor`.
pub fn line_boundary(value: &str, cursor: usize, end: bool) -> usize {
    let mut position = 0;
    if !end {
        if cursor == 0 {
            return 0;
        }
        let mut last = None;
        for scalar in value.chars() {
            if position > cursor - 1 {
                break;
            }
            if scalar == '\n' {
                last = Some(position);
            }
            position += scalar.len_utf16();
        }
        return last.map_or(0, |found| found + 1);
    }
    for scalar in value.chars() {
        if scalar == '\n' && position >= cursor {
            return position;
        }
        position += scalar.len_utf16();
    }
    position
}

/// True when `scalar` falls in one of the sorted inclusive `ranges`.
fn in_ranges(ranges: &[(u32, u32)], scalar: char) -> bool {
    let code = u32::from(scalar);
    ranges
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// True for `[\p{L}\p{N}]`: a letter or a number, as the reference's runtime classifies it.
pub fn is_word_character(scalar: char) -> bool {
    in_ranges(unicode_tables::WORD, scalar)
}

/// Offset of the previous (`direction < 0`) or next word boundary. Words are runs of letters
/// and digits, or of any non-whitespace when `whitespace` is true. Walks by code point and
/// snaps out of chips.
pub fn word_boundary(value: &str, cursor: usize, direction: isize, whitespace: bool) -> usize {
    let is_word = |scalar: char| {
        if whitespace {
            !js::is_whitespace(scalar)
        } else {
            is_word_character(scalar)
        }
    };
    let characters: Vec<char> = value.chars().collect();
    let mut positions = Vec::with_capacity(characters.len() + 1);
    positions.push(0);
    for scalar in &characters {
        let last = positions.last().copied().unwrap_or(0);
        positions.push(last + scalar.len_utf16());
    }
    let mut index = positions
        .iter()
        .position(|&position| position >= cursor)
        .unwrap_or(characters.len());
    if direction < 0 {
        while index > 0 && !is_word(characters[index - 1]) {
            index -= 1;
        }
        while index > 0 && is_word(characters[index - 1]) {
            index -= 1;
        }
    } else {
        while index < characters.len() && !is_word(characters[index]) {
            index += 1;
        }
        while index < characters.len() && is_word(characters[index]) {
            index += 1;
        }
    }
    atomic_offset(value, positions[index], direction)
}

/// Moves the cursor one wrapped row up (`-1`) or down (`+1`), aiming for `desired_column`
/// (the sticky column) or the current column.
pub fn vertical_cursor(
    value: &str,
    cursor: usize,
    width_cells: usize,
    direction: isize,
    desired_column: Option<usize>,
) -> VerticalMove {
    let rows = wrap_input_rows(value, width_cells);
    let position = locate_cursor(&rows, cursor);
    let column = desired_column.unwrap_or(position.column);
    let target = position.row as isize + direction;
    let Some(row) = usize::try_from(target)
        .ok()
        .and_then(|index| rows.get(index))
    else {
        return VerticalMove {
            cursor,
            column,
            boundary: true,
        };
    };
    let mut offset = row.start;
    let mut probe = String::new();
    for scalar in row.text.chars() {
        probe.clear();
        probe.push_str(slice16(value, row.start, offset));
        probe.push(scalar);
        if width(&probe) > column {
            break;
        }
        offset += scalar.len_utf16();
    }
    VerticalMove {
        cursor: atomic_offset(value, offset, direction),
        column,
        boundary: false,
    }
}

// ─── Undo ────────────────────────────────────────────────────────────────────────────────

/// Entries kept by [`InputUndo`].
const UNDO_LIMIT: usize = 100;
/// Typing within this many milliseconds of the previous keystroke joins its undo entry.
const UNDO_COALESCE_MS: Millis = 600.0;

/// Bounded undo stack (100 entries) for the composer.
///
/// Consecutive single-unit insertions made within 600 ms of each other on an unchanged base
/// value coalesce into one entry, so undo removes a typed burst rather than one character.
/// Any other edit starts a new entry, and [`InputUndo::undo`] breaks the current run.
#[derive(Debug, Clone, Default)]
pub struct InputUndo {
    entries: Vec<Draft>,
    last_edit: Millis,
    last_value: String,
}

impl InputUndo {
    /// An empty stack.
    pub fn new() -> InputUndo {
        InputUndo::default()
    }

    /// Records the edit from `before` to `after`, made at `now` (`Date.now()`).
    pub fn record(&mut self, before: &Draft, after: &Draft, now: Millis) {
        if before.value == after.value {
            return;
        }
        let typing = js::utf16_len(&after.value) == js::utf16_len(&before.value) + 1;
        if !typing
            || now - self.last_edit > UNDO_COALESCE_MS
            || before.value != self.last_value
            || self.entries.is_empty()
        {
            self.entries.push(before.clone());
            if self.entries.len() > UNDO_LIMIT {
                self.entries.remove(0);
            }
        }
        self.last_edit = if typing { now } else { 0.0 };
        self.last_value.clone_from(&after.value);
    }

    /// Pops the most recent snapshot, if any, and ends the coalescing run.
    pub fn undo(&mut self) -> Option<Draft> {
        self.last_edit = 0.0;
        self.last_value.clear();
        self.entries.pop()
    }
}

// ─── History search ──────────────────────────────────────────────────────────────────────

/// Whether the scalars of `context`, read outward from the sigma, reach a cased letter
/// before anything that is neither cased nor case-ignorable. A case-ignorable scalar is
/// skipped even when it is also cased.
fn reaches_cased_letter(mut context: impl Iterator<Item = char>) -> bool {
    context
        .find(|&scalar| !in_ranges(unicode_tables::CASE_IGNORABLE, scalar))
        .is_some_and(|scalar| in_ranges(unicode_tables::CASED, scalar))
}

/// `text.toLowerCase()`: full, locale-independent Unicode lowercasing with the reference
/// runtime's tables, including the final-sigma rule (a capital sigma ending a word becomes
/// `ς`).
pub fn js_to_lower_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, scalar) in text.char_indices() {
        if scalar == '\u{3A3}' {
            let after = &text[index + scalar.len_utf8()..];
            let final_sigma = reaches_cased_letter(text[..index].chars().rev())
                && !reaches_cased_letter(after.chars());
            out.push(if final_sigma { '\u{3C2}' } else { '\u{3C3}' });
            continue;
        }
        let code = u32::from(scalar);
        match unicode_tables::LOWERCASE.binary_search_by_key(&code, |&(from, _)| from) {
            Ok(found) => out.push_str(unicode_tables::LOWERCASE[found].1),
            Err(_) => out.push(scalar),
        }
    }
    out
}

/// Case-insensitive substring search over `history`: the `offset`-th match in slice order
/// (the composer's Ctrl+R search cycles `offset`), or `None`.
pub fn search_history<'a, S: AsRef<str>>(
    history: &'a [S],
    query: &str,
    offset: usize,
) -> Option<&'a str> {
    let query = js_to_lower_case(query);
    history
        .iter()
        .map(AsRef::as_ref)
        .filter(|item| js_to_lower_case(item).contains(&query))
        .nth(offset)
}
