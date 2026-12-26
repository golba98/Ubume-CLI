//! The mode, theme and reasoning pickers: [`super::selection_panel`] set up for each, and
//! [`super::reasoning_budget_picker`] in place of the level list for budget controls.
//!
//! Each builder only describes the list; the caller passes the current values in, draws the
//! selection panel from the description and applies the choice. Each picker has its own
//! focus target so focus routing can find it.

use ubume_core::config::settings::{
    AVAILABLE_THEMES, Mode, format_reasoning_label, format_theme_label,
};
use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
use ubume_core::provider_runtime::types::ReasoningControl;

use super::selection_panel::{SelectionItem, SelectionPanelProps, SelectionPanelState};
use crate::input::focus::FocusTargetId;

/// The mark after the current choice's label.
const CURRENT_MARK: &str = "  ✓";

/// A selection panel set up for one picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerSpec {
    /// The focus target the panel registers.
    pub focus_id: FocusTargetId,
    /// The heading.
    pub title: &'static str,
    /// Appended to the heading on wide panels.
    pub subtitle: String,
    /// The choices.
    pub items: Vec<SelectionItem>,
    /// The value highlighted when the panel mounts (the first item when no item has it).
    pub initial_value: Option<String>,
    /// Whether the caller previews each highlighted value (`onHighlight`); otherwise the
    /// panel's highlight reports are ignored.
    pub previews: bool,
}

impl PickerSpec {
    /// The panel's state when it mounts.
    pub fn state(&self) -> SelectionPanelState {
        SelectionPanelState::new(&self.items, self.initial_value.as_deref())
    }

    /// The panel's props. None of these pickers offers a replay.
    pub fn props(&self, focused: bool) -> SelectionPanelProps<'_> {
        SelectionPanelProps {
            title: self.title,
            subtitle: &self.subtitle,
            items: &self.items,
            replay: false,
            focused,
        }
    }
}

fn marked(label: &str, current: bool) -> String {
    if current {
        format!("{label}{CURRENT_MARK}")
    } else {
        label.to_string()
    }
}

/// The execution-mode picker. The first item, `plan`, toggles plan mode (marked when
/// `plan_mode`); the others are the modes, with `current_mode` marked. The highlight starts
/// on `plan`.
pub fn mode_picker(current_mode: &str, plan_mode: bool) -> PickerSpec {
    let items = std::iter::once(SelectionItem::new(marked("Plan", plan_mode), "plan"))
        .chain(Mode::ALL.iter().map(|mode| {
            SelectionItem::new(marked(mode.label(), mode.id() == current_mode), mode.id())
        }))
        .collect();
    PickerSpec {
        focus_id: FocusTargetId::ModePicker,
        title: "Select mode",
        subtitle:
            "Plan inspects without changing files; execution modes control implementation access."
                .to_string(),
        items,
        initial_value: None,
        previews: false,
    }
}

/// The theme picker, starting on `current_theme` (marked). The caller previews each
/// highlighted theme before Enter commits it.
pub fn theme_picker(current_theme: &str) -> PickerSpec {
    let items = AVAILABLE_THEMES
        .iter()
        .map(|(id, _)| {
            SelectionItem::new(marked(format_theme_label(id), *id == current_theme), *id)
        })
        .collect();
    PickerSpec {
        focus_id: FocusTargetId::ThemePicker,
        title: "Select visual theme",
        subtitle: "Use arrow keys and Enter to switch. Esc closes the panel.".to_string(),
        items,
        initial_value: Some(current_theme.to_string()),
        previews: true,
    }
}

/// What the reasoning picker shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningPicker {
    /// The level list.
    Levels(PickerSpec),
    /// The budget editor ([`super::reasoning_budget_picker`]) for `control`, starting from
    /// `value`. It registers [`FocusTargetId::ReasoningPicker`].
    Budget {
        /// The provider's budget control.
        control: ReasoningControl,
        /// The current reasoning value.
        value: String,
    },
}

/// What the reasoning picker is built from.
#[derive(Debug, Clone, Copy)]
pub struct ReasoningPickerInputs<'a> {
    /// The provider's reasoning control; a budget control opens the budget editor.
    pub control: Option<&'a ReasoningControl>,
    /// The current reasoning value (marked in the list).
    pub current_reasoning: &'a str,
    /// The model the levels are for, named in the subtitle.
    pub current_model: &'a str,
    /// The levels to list.
    pub reasoning_levels: &'a [ReasoningEffortCapability],
    /// The model's suggested level; highlighted when the current one is not listed.
    pub default_reasoning: Option<&'a str>,
    /// Where the levels came from, appended to the subtitle when present and not empty.
    pub source_label: Option<&'a str>,
}

/// The reasoning picker: the level list, or the budget editor for budget controls.
pub fn reasoning_picker(inputs: &ReasoningPickerInputs<'_>) -> ReasoningPicker {
    if let Some(control @ ReasoningControl::Budget { .. }) = inputs.control {
        return ReasoningPicker::Budget {
            control: control.clone(),
            value: inputs.current_reasoning.to_string(),
        };
    }
    let items: Vec<SelectionItem> = inputs
        .reasoning_levels
        .iter()
        .map(|level| {
            SelectionItem::new(
                marked(&level.label, level.id == inputs.current_reasoning),
                level.id.clone(),
            )
        })
        .collect();
    let default_reasoning = inputs.default_reasoning;
    let base = match default_reasoning.filter(|value| !value.is_empty()) {
        Some(default) => format!(
            "Suggested for {}: {}",
            inputs.current_model,
            format_reasoning_label(default)
        ),
        None => format!("Detected levels for {}", inputs.current_model),
    };
    let subtitle = match inputs.source_label.filter(|label| !label.is_empty()) {
        Some(source) => format!("{base} · {source}"),
        None => base,
    };
    let initial_value = if items
        .iter()
        .any(|item| item.value == inputs.current_reasoning)
    {
        Some(inputs.current_reasoning.to_string())
    } else {
        default_reasoning.map(str::to_string)
    };
    ReasoningPicker::Levels(PickerSpec {
        focus_id: FocusTargetId::ReasoningPicker,
        title: "Select reasoning level",
        subtitle,
        items,
        initial_value,
        previews: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(id: &str, label: &str) -> ReasoningEffortCapability {
        ReasoningEffortCapability {
            id: id.into(),
            label: label.into(),
            description: None,
        }
    }

    fn labels(spec: &PickerSpec) -> Vec<&str> {
        spec.items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn the_mode_picker_starts_on_plan_and_marks_the_current_mode() {
        let spec = mode_picker("auto-edit", true);
        assert_eq!(
            labels(&spec),
            vec!["Plan  ✓", "Read-only", "Auto  ✓", "Full Access"]
        );
        assert_eq!(spec.state().selected_index, 0);
    }

    #[test]
    fn the_theme_picker_starts_on_the_current_theme() {
        let spec = theme_picker("ocean");
        assert_eq!(spec.items.len(), 9);
        assert_eq!(spec.items[7].label, "Deep Oceanic  ✓");
        assert_eq!(spec.state().selected_index, 7);
        assert!(spec.previews);
    }

    #[test]
    fn the_reasoning_picker_falls_back_to_the_suggested_level() {
        let levels = [level("low", "Low"), level("high", "High")];
        let picker = reasoning_picker(&ReasoningPickerInputs {
            control: None,
            current_reasoning: "minimal",
            current_model: "gpt-5",
            reasoning_levels: &levels,
            default_reasoning: Some("high"),
            source_label: Some("live catalog"),
        });
        let ReasoningPicker::Levels(spec) = picker else {
            panic!("expected the level list");
        };
        assert_eq!(spec.subtitle, "Suggested for gpt-5: High · live catalog");
        assert_eq!(spec.state().selected_index, 1);
    }

    #[test]
    fn a_budget_control_opens_the_budget_editor() {
        let control = ReasoningControl::Budget {
            min: 1024,
            max: 8192,
            r#default: 2048,
            auto: false,
            can_disable: true,
        };
        let picker = reasoning_picker(&ReasoningPickerInputs {
            control: Some(&control),
            current_reasoning: "budget:4096",
            current_model: "claude",
            reasoning_levels: &[],
            default_reasoning: None,
            source_label: None,
        });
        assert_eq!(
            picker,
            ReasoningPicker::Budget {
                control,
                value: "budget:4096".into()
            }
        );
    }
}
