//! The thinking-budget editor shown instead of the reasoning level list when the provider's
//! reasoning control is a token budget (see [`super::simple_pickers::reasoning_picker`]).
//!
//! The editor owns a draft (the stepped or chosen value, such as `budget:8000` or `auto`;
//! empty for Default, which leaves the budget to the provider) and
//! the digits typed so far. Values are checked against the control; the chosen one is
//! reported and the caller saves it.
//!
//! Keys, while focused: digits type a budget (8 digits at most), Backspace/Delete erase,
//! Left/Down and Right/Up step the draft by 1024 tokens (dropping typed digits), `A` sets
//! `auto` when the control offers it, `D` sets `budget:0` when reasoning can be turned off,
//! `E` sets Default,
//! Enter saves (nothing happens when the value is not allowed), Esc cancels.

use ubume_core::models::reasoning_control::{
    BudgetStep, KnownReasoning, default_reasoning, is_supported_reasoning, step_reasoning_budget,
};
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_layout::{BorderStyle, BoxNode, Element, FlexDirection, TextNode};
use ubume_term::input::Key;

/// The most digits a typed budget keeps.
const MAX_DIGITS: usize = 8;

/// What the editor is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct ReasoningBudgetPickerProps<'a> {
    /// The provider's control. The editor is meant for a budget control; any other accepts
    /// no value and offers no steps.
    pub control: &'a ReasoningControl,
    /// Whether the editor holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the editor asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningBudgetPickerAction {
    /// Save this reasoning value (`onSelect`).
    Select(String),
    /// Close without saving (`onCancel`).
    Cancel,
}

/// The parts of a budget control the editor shows and checks.
struct Limits {
    min: i64,
    max: i64,
    auto: bool,
    can_disable: bool,
}

fn limits(control: &ReasoningControl) -> Limits {
    match control {
        ReasoningControl::Budget {
            min,
            max,
            auto,
            can_disable,
            ..
        } => Limits {
            min: *min,
            max: *max,
            auto: *auto,
            can_disable: *can_disable,
        },
        _ => Limits {
            min: 0,
            max: 0,
            auto: false,
            can_disable: false,
        },
    }
}

/// The editor's own state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasoningBudgetPickerState {
    /// The stepped or chosen value.
    pub draft: String,
    /// The digits typed since the last step; they win over the draft when not empty.
    pub entry: String,
}

impl ReasoningBudgetPickerState {
    /// The state when the editor mounts: `value` (empty for Default), or the model's own
    /// default where the control does not allow it, and nothing typed.
    pub fn new(control: &ReasoningControl, value: &str) -> ReasoningBudgetPickerState {
        let draft = Some(value.to_string())
            .filter(|value| value.is_empty() || is_supported_reasoning(Some(control), value))
            .or_else(|| default_reasoning(control))
            .unwrap_or_default();
        ReasoningBudgetPickerState {
            draft,
            entry: String::new(),
        }
    }

    fn step(&mut self, control: &ReasoningControl, direction: BudgetStep) {
        self.entry.clear();
        // Default steps from the budget it stands for.
        let from = if self.draft.is_empty() {
            default_reasoning(control).unwrap_or_default()
        } else {
            self.draft.clone()
        };
        if let Some(next) = step_reasoning_budget(control, &from, direction) {
            self.draft = next;
        }
    }

    /// Handles one key, as the editor's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw: Enter saves the drawn value, while typing, erasing and steps
    /// accumulate.
    pub fn input(
        &mut self,
        rendered: &ReasoningBudgetPickerState,
        input: &str,
        key: &Key,
        props: &ReasoningBudgetPickerProps<'_>,
    ) -> Vec<ReasoningBudgetPickerAction> {
        if !props.focused {
            return Vec::new();
        }
        let control = props.control;
        let limits = limits(control);
        if key.escape {
            return vec![ReasoningBudgetPickerAction::Cancel];
        }
        if key.return_key {
            let value = if rendered.entry.is_empty() {
                rendered.draft.clone()
            } else {
                format!("budget:{}", rendered.entry)
            };
            return if value.is_empty() || is_supported_reasoning(Some(control), &value) {
                vec![ReasoningBudgetPickerAction::Select(value)]
            } else {
                Vec::new()
            };
        }
        if key.backspace || key.delete {
            self.entry.pop();
        } else if !input.is_empty() && input.bytes().all(|byte| byte.is_ascii_digit()) {
            self.entry.push_str(input);
            self.entry.truncate(MAX_DIGITS);
        } else if key.left_arrow || key.down_arrow {
            self.step(control, BudgetStep::Down);
        } else if key.right_arrow || key.up_arrow {
            self.step(control, BudgetStep::Up);
        } else if input.to_lowercase() == "a" && limits.auto {
            self.entry.clear();
            self.draft = "auto".to_string();
        } else if input.to_lowercase() == "d" && limits.can_disable {
            self.entry.clear();
            self.draft = "budget:0".to_string();
        } else if input.to_lowercase() == "e" {
            self.entry.clear();
            self.draft.clear();
        }
        Vec::new()
    }
}

/// The editor as a layout element.
pub fn view(props: &ReasoningBudgetPickerProps<'_>, state: &ReasoningBudgetPickerState) -> Element {
    let limits = limits(props.control);
    let shown = if !state.entry.is_empty() {
        state.entry.clone()
    } else if state.draft.is_empty() {
        KnownReasoning::of(props.control).label("")
    } else {
        state.draft.replacen("budget:", "", 1)
    };
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .border_style(BorderStyle::Round)
        .child(
            TextNode::empty()
                .text(if props.focused { "› " } else { "" })
                .text("Thinking budget: ")
                .text(shown)
                .bold(true),
        )
        .child(
            TextNode::empty()
                .text(format!(
                    "{}–{} tokens · type a budget or arrows adjust · Enter save · Esc cancel",
                    limits.min, limits.max
                ))
                .text(if limits.auto { " · A auto" } else { "" })
                .text(if limits.can_disable { " · D off" } else { "" })
                .text(" · E default"),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(auto: bool, can_disable: bool, default: i64) -> ReasoningControl {
        ReasoningControl::Budget {
            min: 1024,
            max: 32768,
            r#default,
            auto,
            can_disable,
        }
    }

    fn key(edit: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        edit(&mut key);
        key
    }

    /// Feeds each `(input, key)` as its own stdin read.
    fn press(
        state: &mut ReasoningBudgetPickerState,
        control: &ReasoningControl,
        keys: &[(&str, Key)],
    ) -> Vec<ReasoningBudgetPickerAction> {
        let props = ReasoningBudgetPickerProps {
            control,
            focused: true,
        };
        let mut actions = Vec::new();
        for (input, key) in keys {
            let rendered = state.clone();
            actions.extend(state.input(&rendered, input, key, &props));
        }
        actions
    }

    #[test]
    fn a_value_outside_the_control_starts_from_its_default() {
        let control = budget(true, false, -1);
        assert_eq!(
            ReasoningBudgetPickerState::new(&control, "high").draft,
            "auto"
        );
        let control = budget(false, false, 8192);
        assert_eq!(
            ReasoningBudgetPickerState::new(&control, "budget:5").draft,
            "budget:8192"
        );
    }

    #[test]
    fn default_is_shown_saved_and_handed_back_with_e() {
        let control = budget(false, false, 8192);
        let mut state = ReasoningBudgetPickerState::new(&control, "");
        assert_eq!(state.draft, "");
        let enter = [("", key(|key| key.return_key = true))];
        assert_eq!(
            press(&mut state, &control, &enter),
            [ReasoningBudgetPickerAction::Select(String::new())]
        );
        press(
            &mut state,
            &control,
            &[("", key(|key| key.right_arrow = true))],
        );
        assert_eq!(state.draft, "budget:9216");
        press(&mut state, &control, &[("E", Key::default())]);
        assert_eq!(state.draft, "");
    }

    #[test]
    fn typed_digits_win_over_the_draft_and_keep_eight_digits() {
        let control = budget(false, false, 8192);
        let mut state = ReasoningBudgetPickerState::new(&control, "budget:8192");
        let digits = |text: &'static str| (text, Key::default());
        press(&mut state, &control, &[digits("2048"), digits("1234567")]);
        assert_eq!(state.entry, "20481234");
        let actions = press(
            &mut state,
            &control,
            &[("", key(|key| key.return_key = true))],
        );
        assert!(actions.is_empty(), "20481234 is beyond the maximum");
        press(
            &mut state,
            &control,
            &[
                ("", key(|key| key.backspace = true)),
                ("", key(|key| key.backspace = true)),
                ("", key(|key| key.backspace = true)),
                ("", key(|key| key.backspace = true)),
            ],
        );
        let actions = press(
            &mut state,
            &control,
            &[("", key(|key| key.return_key = true))],
        );
        assert_eq!(
            actions,
            vec![ReasoningBudgetPickerAction::Select("budget:2048".into())]
        );
    }

    #[test]
    fn arrows_step_and_letters_choose_auto_or_off_when_offered() {
        let control = budget(true, true, 8192);
        let mut state = ReasoningBudgetPickerState::new(&control, "budget:2048");
        press(
            &mut state,
            &control,
            &[("", key(|key| key.left_arrow = true))],
        );
        assert_eq!(state.draft, "budget:1024");
        press(
            &mut state,
            &control,
            &[("", key(|key| key.left_arrow = true))],
        );
        assert_eq!(state.draft, "budget:1024");
        press(&mut state, &control, &[("A", key(|key| key.shift = true))]);
        assert_eq!(state.draft, "auto");
        press(&mut state, &control, &[("d", Key::default())]);
        assert_eq!(state.draft, "budget:0");
        let actions = press(
            &mut state,
            &control,
            &[("", key(|key| key.return_key = true))],
        );
        assert_eq!(
            actions,
            vec![ReasoningBudgetPickerAction::Select("budget:0".into())]
        );
        let plain = budget(false, false, 8192);
        let mut state = ReasoningBudgetPickerState::new(&plain, "budget:2048");
        press(
            &mut state,
            &plain,
            &[("a", Key::default()), ("d", Key::default())],
        );
        assert_eq!(state.draft, "budget:2048");
    }
}
