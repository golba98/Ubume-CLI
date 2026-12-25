//! The one-line text prompt overlay: a title card above a bordered input with a block
//! cursor. Used to add or remove a writable root, to locate a moved workspace, and in place
//! of the composer for plan feedback.
//!
//! The panel owns the value and the cursor, both seeded from the initial value when it
//! mounts. The trimmed value is submitted; the caller validates and applies it. Mouse reports
//! are stripped from typed and pasted text. The value is kept as UTF-16 code units and the
//! cursor is a code-unit index, with no special handling of surrogate pairs or wide glyphs
//! (unlike the composer), so editing behaves exactly as the reference does.
//!
//! Keys, while focused: Left/Right move, Backspace and Delete both delete the unit before
//! the cursor, Enter submits, Esc cancels; Ctrl and Meta chords are ignored.

use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, TextNode};
use ubume_term::input::Key;
use ubume_text::js;
use unicode_segmentation::UnicodeSegmentation;

use crate::input::input_buffer::strip_mouse_escapes;
use crate::theme::{Theme, ThemeToken};

/// The default label before the input.
pub const DEFAULT_INPUT_LABEL: &str = "Input";

/// The default key hint under the input.
pub const DEFAULT_FOOTER_HINT: &str = "Esc to close · Enter to confirm";

/// What the prompt is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct TextEntryPanelProps<'a> {
    /// The heading.
    pub title: &'a str,
    /// The text beside the heading.
    pub subtitle: &'a str,
    /// Dimmed text shown in the cursor cell while the value is empty.
    pub placeholder: &'a str,
    /// The label before the input, followed by `: ` ([`DEFAULT_INPUT_LABEL`] by default).
    pub input_label: &'a str,
    /// The key hint under the input ([`DEFAULT_FOOTER_HINT`] by default).
    pub footer_hint: &'a str,
    /// Whether the prompt holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the prompt asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextEntryPanelAction {
    /// The trimmed value was submitted (`onSubmit`). A unit of a surrogate pair left on its
    /// own by editing becomes U+FFFD here, as a Rust string cannot hold it.
    Submit(String),
    /// The prompt was closed (`onCancel`).
    Cancel,
}

/// The prompt's own state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEntryPanelState {
    /// The value as UTF-16 code units.
    value: Vec<u16>,
    /// The cursor, as a code-unit index into the value.
    cursor: usize,
}

/// JavaScript's `slice(start, end)` on code units, with both ends clamped.
fn slice(units: &[u16], start: usize, end: usize) -> &[u16] {
    let end = end.min(units.len());
    let start = start.min(end);
    &units[start..end]
}

fn is_js_whitespace(unit: u16) -> bool {
    char::from_u32(u32::from(unit)).is_some_and(js::is_whitespace)
}

impl TextEntryPanelState {
    /// The state when the prompt mounts: the initial value, with the cursor at its end.
    pub fn new(initial_value: &str) -> TextEntryPanelState {
        let value: Vec<u16> = initial_value.encode_utf16().collect();
        TextEntryPanelState {
            cursor: value.len(),
            value,
        }
    }

    /// The value, with any unpaired surrogate as U+FFFD.
    pub fn value(&self) -> String {
        String::from_utf16_lossy(&self.value)
    }

    /// The value as UTF-16 code units.
    pub fn value_units(&self) -> &[u16] {
        &self.value
    }

    /// The cursor, as a code-unit index into the value.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The value with JavaScript's `trim()` applied.
    fn trimmed(&self) -> &[u16] {
        let start = self
            .value
            .iter()
            .position(|unit| !is_js_whitespace(*unit))
            .unwrap_or(self.value.len());
        let end = self
            .value
            .iter()
            .rposition(|unit| !is_js_whitespace(*unit))
            .map_or(start, |index| index + 1);
        &self.value[start..end.max(start)]
    }

    /// Handles one key, as the prompt's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw: Enter submits the drawn value, and edits are made at the drawn cursor
    /// while the cursor moves accumulate.
    pub fn input(
        &mut self,
        rendered: &TextEntryPanelState,
        input: &str,
        key: &Key,
        props: &TextEntryPanelProps<'_>,
    ) -> Vec<TextEntryPanelAction> {
        if !props.focused {
            return Vec::new();
        }
        if key.escape {
            return vec![TextEntryPanelAction::Cancel];
        }
        if key.return_key {
            return vec![TextEntryPanelAction::Submit(String::from_utf16_lossy(
                rendered.trimmed(),
            ))];
        }
        if key.left_arrow {
            self.cursor = self.cursor.saturating_sub(1);
            return Vec::new();
        }
        if key.right_arrow {
            self.cursor = rendered.value.len().min(self.cursor + 1);
            return Vec::new();
        }
        if key.backspace || key.delete {
            let at = rendered.cursor;
            if at == 0 {
                return Vec::new();
            }
            let mut next = slice(&self.value, 0, at - 1).to_vec();
            next.extend_from_slice(slice(&self.value, at, usize::MAX));
            self.value = next;
            self.cursor = self.cursor.saturating_sub(1);
            return Vec::new();
        }
        if input.is_empty() || key.ctrl || key.meta {
            return Vec::new();
        }
        let filtered = strip_mouse_escapes(input);
        if filtered.is_empty() {
            return Vec::new();
        }
        let inserted: Vec<u16> = filtered.encode_utf16().collect();
        let at = rendered.cursor;
        let mut next = slice(&self.value, 0, at).to_vec();
        next.extend_from_slice(&inserted);
        next.extend_from_slice(slice(&self.value, at, usize::MAX));
        self.value = next;
        self.cursor += inserted.len();
        Vec::new()
    }
}

/// The value split around the cursor so the cursor cell can be drawn inverted, as code
/// units: a split can leave half of a surrogate pair on either side.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Display {
    before: Vec<u16>,
    current: Vec<u16>,
    after: Vec<u16>,
    is_placeholder: bool,
}

fn display(state: &TextEntryPanelState, placeholder: &str) -> Display {
    if state.value.is_empty() {
        let current = if placeholder.is_empty() {
            " "
        } else {
            placeholder
        };
        return Display {
            before: Vec::new(),
            current: current.encode_utf16().collect(),
            after: Vec::new(),
            is_placeholder: true,
        };
    }
    let length = state.value.len();
    let cursor = state.cursor.min(length);
    let current = state
        .value
        .get(cursor)
        .map_or_else(|| vec![u16::from(b' ')], |unit| vec![*unit]);
    let after_start = cursor + usize::from(cursor < length);
    Display {
        before: state.value[..cursor].to_vec(),
        current,
        after: state.value[after_start..].to_vec(),
        is_placeholder: false,
    }
}

/// A stretch of code units: well-formed text, or one unpaired surrogate.
enum Run {
    Text(String),
    Lone,
}

fn runs(units: &[u16]) -> Vec<Run> {
    let mut out = Vec::new();
    let mut text = String::new();
    for item in char::decode_utf16(units.iter().copied()) {
        match item {
            Ok(character) => text.push(character),
            Err(_) => {
                if !text.is_empty() {
                    out.push(Run::Text(std::mem::take(&mut text)));
                }
                out.push(Run::Lone);
            }
        }
    }
    if !text.is_empty() {
        out.push(Run::Text(text));
    }
    out
}

fn has_unpaired_surrogate(units: &[u16]) -> bool {
    char::decode_utf16(units.iter().copied()).any(|item| item.is_err())
}

/// One terminal cell of the input row: its text (empty for the second half of a wide
/// grapheme) and the piece that wrote it (`None` for a blank Ink put back).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cell {
    text: String,
    piece: Option<usize>,
}

impl Cell {
    fn blank() -> Cell {
        Cell {
            text: " ".to_string(),
            piece: None,
        }
    }
}

/// The cells Ink leaves for texts written side by side when some hold an unpaired
/// surrogate. Ink lays the texts out with such a unit measuring no columns, then writes it
/// into a cell of its own (shown as U+FFFD), so the rest of that text runs one cell further
/// and the next text overwrites it. The model is Ink's output writer: one cell per grapheme
/// of width at most 1, blanks repaired around a wide grapheme that is cut.
fn ink_cells(pieces: &[&[u16]]) -> Vec<Cell> {
    fn text_at(cells: &[Cell], index: usize) -> Option<String> {
        cells.get(index).map(|cell| cell.text.clone())
    }
    fn set(cells: &mut Vec<Cell>, index: usize, cell: Cell) {
        if cells.len() <= index {
            cells.resize(index + 1, Cell::blank());
        }
        cells[index] = cell;
    }
    let mut cells: Vec<Cell> = Vec::new();
    let mut x = 0;
    for (index, units) in pieces.iter().enumerate() {
        if units.is_empty() {
            continue;
        }
        let runs = runs(units);
        let mut offset = x;
        if text_at(&cells, offset).as_deref() == Some("")
            && offset > 0
            && text_at(&cells, offset - 1).is_some_and(|text| ubume_text::string_width(&text) > 1)
        {
            set(&mut cells, offset - 1, Cell::blank());
        }
        for run in &runs {
            match run {
                Run::Lone => {
                    let text = "\u{fffd}".to_string();
                    set(
                        &mut cells,
                        offset,
                        Cell {
                            text,
                            piece: Some(index),
                        },
                    );
                    offset += 1;
                }
                Run::Text(text) => {
                    for grapheme in text.graphemes(true) {
                        let width = ubume_text::string_width(grapheme).max(1);
                        set(
                            &mut cells,
                            offset,
                            Cell {
                                text: grapheme.to_string(),
                                piece: Some(index),
                            },
                        );
                        for extra in 1..width {
                            set(
                                &mut cells,
                                offset + extra,
                                Cell {
                                    text: String::new(),
                                    piece: Some(index),
                                },
                            );
                        }
                        offset += width;
                    }
                }
            }
        }
        if text_at(&cells, offset).as_deref() == Some("") {
            set(&mut cells, offset, Cell::blank());
        }
        x += runs
            .iter()
            .map(|run| match run {
                Run::Text(text) => ubume_text::string_width(text),
                Run::Lone => 0,
            })
            .sum::<usize>();
    }
    cells
}

fn colored(text: TextNode, color: Option<&str>) -> TextNode {
    match color {
        Some(color) => text.color(color),
        None => text,
    }
}

fn bordered(border: Option<&str>) -> BoxNode {
    let card = BoxNode::new().border_style(BorderStyle::Round);
    match border {
        Some(color) => card.border_color(color),
        None => card,
    }
}

/// The label, the value before the cursor, the cursor cell and the rest, side by side.
fn input_row(props: &TextEntryPanelProps<'_>, display: &Display, theme: &Theme) -> BoxNode {
    let color = |token| theme.raw(token);
    let value_color = color(if display.is_placeholder {
        ThemeToken::TextDim
    } else {
        ThemeToken::Text
    });
    let style = |piece: Option<usize>, text: String| {
        let node = TextNode::new(text);
        match piece {
            None => node,
            Some(0) => colored(node, color(ThemeToken::Text)),
            Some(2) => {
                let node = match color(ThemeToken::Text) {
                    Some(background) => node.background_color(background),
                    None => node,
                };
                colored(node, color(ThemeToken::Surface))
            }
            Some(_) => colored(node, value_color),
        }
    };
    let pieces = [&display.before, &display.current, &display.after];
    if !pieces.iter().any(|units| has_unpaired_surrogate(units)) {
        let label = colored(
            TextNode::empty().text(props.input_label).text(": "),
            color(ThemeToken::Text),
        );
        return BoxNode::new().child(label).children(
            pieces
                .iter()
                .enumerate()
                .map(|(index, units)| style(Some(index + 1), String::from_utf16_lossy(units))),
        );
    }
    let label: Vec<u16> = format!("{}: ", props.input_label).encode_utf16().collect();
    let cells = ink_cells(&[&label, &display.before, &display.current, &display.after]);
    let mut groups: Vec<(Option<usize>, String)> = Vec::new();
    for cell in cells.into_iter().filter(|cell| !cell.text.is_empty()) {
        match groups.last_mut() {
            Some((piece, text)) if *piece == cell.piece => text.push_str(&cell.text),
            _ => groups.push((cell.piece, cell.text)),
        }
    }
    BoxNode::new().children(groups.into_iter().map(|(piece, text)| style(piece, text)))
}

/// The prompt as a layout element.
pub fn view(
    props: &TextEntryPanelProps<'_>,
    state: &TextEntryPanelState,
    theme: &Theme,
) -> Element {
    let color = |token| theme.raw(token);
    let display = display(state, props.placeholder);
    let heading = bordered(color(ThemeToken::Border))
        .padding_x(2)
        .padding_y(1)
        .width(Dimension::percent(100))
        .child(
            colored(
                TextNode::empty().text(props.title).text(" "),
                color(ThemeToken::Accent),
            )
            .bold(true),
        )
        .child(colored(
            TextNode::new(props.subtitle),
            color(ThemeToken::TextMuted),
        ));
    let input = bordered(color(ThemeToken::BorderFocused))
        .padding_x(2)
        .padding_y(1)
        .margin_top(1)
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .child(input_row(props, &display, theme))
        .child(BoxNode::new().margin_top(1).child(colored(
            TextNode::new(props.footer_hint),
            color(ThemeToken::TextDim),
        )));
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .margin_top(1)
        .child(heading)
        .child(input)
        .into()
}

/// The fixed height reserved for the prompt when it replaces the composer. It does not
/// account for a wrapped title or subtitle.
pub fn measure_text_entry_panel_rows() -> usize {
    13
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props() -> TextEntryPanelProps<'static> {
        TextEntryPanelProps {
            title: "Title",
            subtitle: "Subtitle",
            placeholder: "",
            input_label: DEFAULT_INPUT_LABEL,
            footer_hint: DEFAULT_FOOTER_HINT,
            focused: true,
        }
    }

    fn key(edit: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        edit(&mut key);
        key
    }

    #[test]
    fn two_backspaces_in_one_chunk_delete_at_the_drawn_cursor() {
        let mut state = TextEntryPanelState::new("abcde");
        let rendered = state.clone();
        let backspace = key(|key| key.backspace = true);
        state.input(&rendered, "", &backspace, &props());
        state.input(&rendered, "", &backspace, &props());
        assert_eq!(state.value(), "abcd");
        assert_eq!(state.cursor(), 3);
    }

    #[test]
    fn enter_submits_the_trimmed_value_and_backspace_can_split_a_pair() {
        let mut state = TextEntryPanelState::new("  😀 ");
        let rendered = state.clone();
        assert_eq!(
            state.input(&rendered, "", &key(|key| key.return_key = true), &props()),
            vec![TextEntryPanelAction::Submit("😀".into())]
        );
        let left = key(|key| key.left_arrow = true);
        state.input(&rendered, "", &left, &props());
        let rendered = state.clone();
        state.input(&rendered, "", &key(|key| key.backspace = true), &props());
        assert_eq!(state.value_units().len(), 4);
        assert_eq!(state.value(), "  \u{fffd} ");
    }

    #[test]
    fn the_height_is_fixed() {
        assert_eq!(measure_text_entry_panel_rows(), 13);
    }
}
