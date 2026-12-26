//! The mode, theme and reasoning pickers: [`super::selection_panel`] set up for each, and
//! [`super::reasoning_budget_picker`] in place of the level list for budget controls.
//!
//! Each builder only describes the list; the caller passes the current values in, draws the
//! selection panel from the description and applies the choice. Each picker has its own
//! focus target so focus routing can find it.

use ubume_core::config::settings::{AVAILABLE_THEMES, Mode, format_theme_label};
use ubume_core::models::reasoning_control::{KnownReasoning, is_supported_reasoning};
use ubume_core::provider_launcher::types::ProviderId;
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
    /// What is known about the model's reasoning; a budget control opens the budget editor.
    pub known: KnownReasoning<'a>,
    /// The provider the model belongs to.
    pub provider_id: ProviderId,
    /// What was picked for the model; empty for Default.
    pub picked: &'a str,
    /// The model the levels are for, named in the subtitle.
    pub current_model: &'a str,
    /// Where the levels came from, for the subtitle.
    pub source_label: &'a str,
}

/// The reasoning picker: Default and the levels, or the budget editor for budget controls.
pub fn reasoning_picker(inputs: &ReasoningPickerInputs<'_>) -> ReasoningPicker {
    let ReasoningPickerInputs { known, picked, .. } = *inputs;
    // What the model gets, which may be less than was picked.
    let used = known.settle(inputs.provider_id, picked);
    if let Some(control @ ReasoningControl::Budget { .. }) = known.control() {
        let offered = picked.is_empty() || is_supported_reasoning(Some(control), picked);
        return ReasoningPicker::Budget {
            control: control.clone(),
            value: if offered { picked.to_string() } else { used },
        };
    }
    // A level in the model's name is the one in use, whatever was picked.
    let marked_value = if known.in_the_name() { &used } else { picked };
    let choices = known.choices();
    let items: Vec<SelectionItem> = choices
        .iter()
        .map(|id| SelectionItem::new(marked(&known.label(id), *id == marked_value), *id))
        .collect();
    let initial_value = if choices.contains(&marked_value) {
        marked_value.to_string()
    } else {
        used
    };
    ReasoningPicker::Levels(PickerSpec {
        focus_id: FocusTargetId::ReasoningPicker,
        title: "Select reasoning level",
        subtitle: format!(
            "Levels for {} · {}",
            inputs.current_model, inputs.source_label
        ),
        items,
        initial_value: Some(initial_value),
        previews: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::models::codex_model_capabilities::{
        CodexModelCapability, ModelCapabilitySource, ReasoningEffortCapability,
    };
    use ubume_core::provider_runtime::types::ReasoningTransport;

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

    fn model(control: ReasoningControl) -> CodexModelCapability {
        CodexModelCapability {
            id: "m".into(),
            model: "m".into(),
            label: "M".into(),
            description: None,
            available: true,
            hidden: false,
            is_default: false,
            default_reasoning_level: None,
            supported_reasoning_levels: None,
            reasoning_level_count: None,
            reasoning_control: Some(control),
            reasoning_preference: None,
            source: ModelCapabilitySource::Runtime,
            raw: ubume_json::Value::Null,
        }
    }

    fn levels(transport: ReasoningTransport) -> CodexModelCapability {
        model(ReasoningControl::Levels {
            levels: vec![level("low", "Low"), level("high", "High")],
            r#default: "high".into(),
            transport,
        })
    }

    fn opened(model: &CodexModelCapability, picked: &str) -> ReasoningPicker {
        reasoning_picker(&ReasoningPickerInputs {
            known: KnownReasoning::from(Some(model)),
            provider_id: ProviderId::Openai,
            picked,
            current_model: "gpt-5",
            source_label: "From Codex",
        })
    }

    /// The rows, and the highlighted one.
    fn list(model: &CodexModelCapability, picked: &str) -> (Vec<String>, usize) {
        let ReasoningPicker::Levels(spec) = opened(model, picked) else {
            panic!("expected the level list");
        };
        assert_eq!(spec.subtitle, "Levels for gpt-5 · From Codex");
        let at = spec.state().selected_index;
        (
            spec.items.iter().map(|item| item.label.clone()).collect(),
            at,
        )
    }

    #[test]
    fn the_reasoning_picker_offers_default_first_and_marks_the_pick() {
        let model = levels(ReasoningTransport::Parameter);
        for (picked, rows, at) in [
            ("", ["Default (High)  ✓", "Low", "High"], 0),
            ("low", ["Default (High)", "Low  ✓", "High"], 1),
            // Not offered: nothing is marked, and the highlight is on what is used.
            ("max", ["Default (High)", "Low", "High"], 2),
        ] {
            assert_eq!(list(&model, picked), (rows.map(String::from).to_vec(), at));
        }
    }

    #[test]
    fn a_level_in_the_models_name_has_no_default() {
        let model = levels(ReasoningTransport::Variant);
        assert_eq!(list(&model, ""), (vec!["Low".into(), "High  ✓".into()], 1));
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
        let model = model(control.clone());
        for (picked, value) in [
            ("budget:4096", "budget:4096"),
            ("", ""),
            ("budget:99999", "budget:8192"),
        ] {
            assert_eq!(
                opened(&model, picked),
                ReasoningPicker::Budget {
                    control: control.clone(),
                    value: value.into()
                }
            );
        }
    }
}
