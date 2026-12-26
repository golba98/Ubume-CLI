//! The plan review prompt shown in place of the composer when a plan is ready: "Implement in
//! Auto" or "Redo plan", chosen with ←/→ (or ↑/↓, Tab) and Enter, or the `I` / `R` (`U`)
//! hotkeys. Esc cancels the review.
//!
//! It occupies the composer's slot and takes the composer's focus id, and claims the focus
//! back whenever it loses it. Esc is held for [`ESCAPE_SETTLE_MS`] so that an arrow key split
//! across two stdin reads moves the selection instead of cancelling.
//! [`measure_plan_action_picker_rows`] matches the drawn height (one row, or three below
//! [`VERTICAL_LAYOUT_BREAKPOINT`] columns).

use ubume_core::Millis;
use ubume_layout::{BoxNode, Element, FlexDirection, TextNode};
use ubume_term::input::Key;
use ubume_term::input::raw_arrow_keys::{ArrowDirection, get_arrow_direction};
use ubume_term::input::raw_stdin_signals::{
    RawStdinSignalSpec, RawStdinSignals, is_mouse_report_sequence,
};
use ubume_text::js;

use crate::input::focus::FocusTargetId;
use crate::theme::{Theme, ThemeToken};

/// What the user chose in the plan review prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanActionValue {
    /// Carry the plan out.
    Implement,
    /// Write the plan again.
    Revise,
    /// Leave the review.
    Cancel,
}

impl PlanActionValue {
    /// The value's name in the reference (`implement`, `revise`, `cancel`).
    pub fn id(self) -> &'static str {
        match self {
            PlanActionValue::Implement => "implement",
            PlanActionValue::Revise => "revise",
            PlanActionValue::Cancel => "cancel",
        }
    }
}

struct ActionRow {
    key: &'static str,
    label: &'static str,
    value: PlanActionValue,
}

const ACTION_ROWS: [ActionRow; 2] = [
    ActionRow {
        key: "I",
        label: "Implement in Auto",
        value: PlanActionValue::Implement,
    },
    ActionRow {
        key: "R",
        label: "Redo plan",
        value: PlanActionValue::Revise,
    },
];

/// Below this many terminal columns the prompt stacks its choices.
pub const VERTICAL_LAYOUT_BREAKPOINT: usize = 56;

/// Ink delivers a lone Escape 20 ms after it arrives, so an arrow key split across two stdin
/// reads looks like "cancel review" followed by stray text. A cancel is held this long, in
/// milliseconds, to see whether the sequence completes.
pub const ESCAPE_SETTLE_MS: Millis = 60.0;

/// How long, in milliseconds, raw input is kept to reassemble a split arrow key.
pub const RAW_BUFFER_IDLE_MS: Millis = 120.0;

/// How long, in milliseconds, the printable fragments of a mouse report are swallowed.
const MOUSE_HOLD_MS: Millis = 32.0;

/// The one raw-input signal the prompt watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mouse;

/// The rows the prompt takes in a terminal `cols` wide.
pub fn measure_plan_action_picker_rows(cols: usize) -> usize {
    if cols < VERTICAL_LAYOUT_BREAKPOINT {
        3
    } else {
        1
    }
}

/// What the prompt is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanActionPickerProps {
    /// The terminal's columns (80 when unknown).
    pub cols: usize,
    /// Whether the prompt holds the composer's focus.
    pub focused: bool,
}

/// What the prompt asks the application to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanActionPickerAction {
    /// A choice was made (`onSelect`).
    Select(PlanActionValue),
    /// The review was cancelled (`onCancel`).
    Cancel,
    /// Give this focus id the keyboard focus.
    Focus(FocusTargetId),
}

/// The prompt's own state.
#[derive(Debug, Clone)]
pub struct PlanActionPickerState {
    /// The highlighted choice: 0 implement, 1 redo.
    pub selected_index: usize,
    raw_buffer: String,
    raw_buffer_deadline: Option<Millis>,
    pending_escape: bool,
    escape_deadline: Option<Millis>,
    signals: RawStdinSignals<Mouse>,
}

impl Default for PlanActionPickerState {
    fn default() -> Self {
        PlanActionPickerState {
            selected_index: 0,
            raw_buffer: String::new(),
            raw_buffer_deadline: None,
            pending_escape: false,
            escape_deadline: None,
            signals: RawStdinSignals::new(&[(
                Mouse,
                RawStdinSignalSpec {
                    matches: is_mouse_report_sequence,
                    hold_ms: MOUSE_HOLD_MS,
                },
            )]),
        }
    }
}

impl PlanActionPickerState {
    /// The highlighted choice.
    pub fn selected_value(&self) -> PlanActionValue {
        ACTION_ROWS[self.selected_index].value
    }

    fn move_selection(&mut self, direction: ArrowDirection) {
        let step = match direction {
            ArrowDirection::Left | ArrowDirection::Up => ACTION_ROWS.len() - 1,
            ArrowDirection::Down | ArrowDirection::Right => 1,
        };
        self.selected_index = (self.selected_index + step) % ACTION_ROWS.len();
    }

    fn clear_pending_escape(&mut self) {
        self.pending_escape = false;
        self.escape_deadline = None;
    }

    /// The focus effect: the prompt is only shown while the plan review is up, so any loss
    /// of focus (Ink drops it on a bare Escape) is spurious. Call on mount and whenever the
    /// focus changes; it asks for the composer's focus when `focused` is false.
    pub fn focus_effect(&self, focused: bool) -> Option<PlanActionPickerAction> {
        (!focused).then_some(PlanActionPickerAction::Focus(FocusTargetId::Composer))
    }

    /// Takes one raw stdin chunk that arrived at `now`, before its keys are handled. A mouse
    /// report opens a window in which keys are ignored; raw bytes are kept for
    /// [`RAW_BUFFER_IDLE_MS`] to reassemble an arrow key whose leading Escape Ink already
    /// delivered as a held cancel, in which case the cancel is dropped and the selection moves.
    pub fn on_raw_chunk(&mut self, raw: &str, now: Millis) {
        self.signals.on_raw_chunk(raw, now);
        if is_mouse_report_sequence(raw) {
            self.raw_buffer.clear();
            return;
        }
        let joined = format!("{}{raw}", self.raw_buffer);
        self.raw_buffer = js::slice(&joined, -16, js::utf16_len(&joined) as i64).to_string();
        self.raw_buffer_deadline = Some(now + RAW_BUFFER_IDLE_MS);
        let Some(direction) = get_arrow_direction(&self.raw_buffer) else {
            return;
        };
        self.raw_buffer.clear();
        if self.pending_escape {
            self.clear_pending_escape();
            self.move_selection(direction);
        }
    }

    /// Handles one key at `now`, as the prompt's `useInput` handler does. Nothing happens
    /// unless `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw, so Enter chooses the drawn highlight, while moves accumulate in `self`.
    pub fn input(
        &mut self,
        rendered: &PlanActionPickerState,
        input: &str,
        key: &Key,
        props: &PlanActionPickerProps,
        now: Millis,
    ) -> Vec<PlanActionPickerAction> {
        if !props.focused || self.signals.is_active(Mouse, now) {
            return Vec::new();
        }
        if key.escape {
            self.pending_escape = true;
            self.escape_deadline = Some(now + ESCAPE_SETTLE_MS);
            return Vec::new();
        }
        // The tail of an escape sequence Ink could not reassemble; the raw handler owns it.
        if input.starts_with('[') || input.starts_with('O') {
            return Vec::new();
        }
        self.clear_pending_escape();
        if key.return_key {
            let value = ACTION_ROWS
                .get(rendered.selected_index)
                .map_or(PlanActionValue::Implement, |row| row.value);
            return vec![PlanActionPickerAction::Select(value)];
        }
        if key.up_arrow || key.left_arrow || (key.shift && key.tab) {
            self.move_selection(ArrowDirection::Left);
            return Vec::new();
        }
        if key.down_arrow || key.right_arrow || key.tab {
            self.move_selection(ArrowDirection::Right);
            return Vec::new();
        }
        if js::utf16_len(input) == 1 && !key.meta && !key.ctrl {
            let lower = input.to_lowercase();
            if lower == "i" {
                return vec![PlanActionPickerAction::Select(PlanActionValue::Implement)];
            }
            if lower == "r" || lower == "u" {
                return vec![PlanActionPickerAction::Select(PlanActionValue::Revise)];
            }
        }
        Vec::new()
    }

    /// When a held Escape or the raw-input buffer next expires.
    pub fn next_deadline(&self) -> Option<Millis> {
        match (self.escape_deadline, self.raw_buffer_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Runs the timers due at `now`: a held Escape that no arrow key completed cancels the
    /// review, and raw input left idle is dropped.
    pub fn poll(&mut self, now: Millis) -> Vec<PlanActionPickerAction> {
        let mut actions = Vec::new();
        if self.raw_buffer_deadline.is_some_and(|due| due <= now) {
            self.raw_buffer_deadline = None;
            self.raw_buffer.clear();
        }
        if self.escape_deadline.is_some_and(|due| due <= now) {
            self.escape_deadline = None;
            if self.pending_escape {
                self.pending_escape = false;
                actions.push(PlanActionPickerAction::Cancel);
            }
        }
        actions
    }

    /// Stops the timers. Call when the prompt is unmounted.
    pub fn unmount(&mut self) {
        self.raw_buffer_deadline = None;
        self.escape_deadline = None;
        self.signals.clear();
    }
}

fn text(content: &str, color: Option<&str>) -> TextNode {
    let node = TextNode::new(content);
    match color {
        Some(color) => node.color(color),
        None => node,
    }
}

/// The prompt as a layout element, drawn in the composer's slot.
pub fn view(
    props: &PlanActionPickerProps,
    state: &PlanActionPickerState,
    theme: &Theme,
) -> Element {
    let vertical = props.cols < VERTICAL_LAYOUT_BREAKPOINT;
    let color = |token| theme.raw(token);
    let render_action = |index: usize, row: &ActionRow| {
        let selected = index == state.selected_index;
        let marker = if selected {
            "› "
        } else if vertical {
            "  "
        } else {
            ""
        };
        TextNode::empty()
            .span(text(
                marker,
                color(if selected {
                    ThemeToken::Accent
                } else {
                    ThemeToken::TextDim
                }),
            ))
            .span(text(
                &format!("[{}] {}", row.key, row.label),
                color(if selected {
                    ThemeToken::Text
                } else {
                    ThemeToken::TextMuted
                }),
            ))
    };
    let title = text(
        "Plan ready",
        color(if props.focused {
            ThemeToken::Text
        } else {
            ThemeToken::TextMuted
        }),
    )
    .bold(props.focused);
    if vertical {
        return BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .child(title)
            .children(
                ACTION_ROWS
                    .iter()
                    .enumerate()
                    .map(|(index, row)| render_action(index, row)),
            )
            .into();
    }
    let mut line = TextNode::empty()
        .span(title)
        .span(text("  ", color(ThemeToken::TextDim)));
    for (index, row) in ACTION_ROWS.iter().enumerate() {
        line = line.span(render_action(index, row));
        if index < ACTION_ROWS.len() - 1 {
            line = line.span(text("   ", color(ThemeToken::TextDim)));
        }
    }
    line.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_stacks_below_the_breakpoint() {
        assert_eq!(measure_plan_action_picker_rows(55), 3);
        assert_eq!(measure_plan_action_picker_rows(56), 1);
        assert_eq!(measure_plan_action_picker_rows(80), 1);
    }

    #[test]
    fn a_held_escape_cancels_unless_an_arrow_completes_it() {
        let props = PlanActionPickerProps {
            cols: 80,
            focused: true,
        };
        let escape = Key {
            escape: true,
            ..Key::default()
        };
        let mut state = PlanActionPickerState::default();
        let rendered = state.clone();
        state.on_raw_chunk("\u{1b}", 0.0);
        assert!(state.input(&rendered, "", &escape, &props, 20.0).is_empty());
        assert_eq!(state.next_deadline(), Some(80.0));
        state.on_raw_chunk("[B", 30.0);
        assert_eq!(state.selected_index, 1);
        assert!(state.poll(200.0).is_empty());

        let rendered = state.clone();
        assert!(
            state
                .input(&rendered, "", &escape, &props, 300.0)
                .is_empty()
        );
        assert_eq!(state.poll(359.0), vec![]);
        assert_eq!(state.poll(360.0), vec![PlanActionPickerAction::Cancel]);
    }
}
