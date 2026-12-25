//! The option-cycling settings form: one row per setting, each showing all of its options
//! with the active one bracketed. Used for the `/settings` overlay and by
//! [`super::codexa_settings_panel`].
//!
//! The panel owns the highlighted row and a draft copy of the values taken when it mounts;
//! nothing is applied until Enter saves the whole draft, and Esc discards it. All rows are
//! drawn (there is no scrolling).
//!
//! Keys, while focused: Up/Down choose a setting, Left/Right cycle its option (wrapping),
//! Enter saves, Esc cancels.

use indexmap::IndexMap;
use ubume_core::config::settings::SettingDefinition;
use ubume_json::{Object, Value, is_array_index_key};
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, FlexWrap, Overflow, TextNode,
};
use ubume_term::input::Key;

use crate::theme::{Theme, ThemeToken};

/// The default heading.
pub const DEFAULT_SETTINGS_TITLE: &str = "Settings";

const INSTRUCTIONS: &str = "↑↓ setting  ←→ option  Esc to close · Enter to confirm";

/// One choice of a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingChoice {
    /// What the draft holds when the choice is active.
    pub value: String,
    /// What the row shows.
    pub label: String,
}

/// One row of the form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingRow {
    /// The draft key the row edits.
    pub key: String,
    /// The row's name.
    pub label: String,
    /// Shown under the heading while the row is highlighted, when present and not empty.
    pub description: Option<String>,
    /// The choices, in cycling order.
    pub options: Vec<SettingChoice>,
}

impl From<&SettingDefinition> for SettingRow {
    fn from(definition: &SettingDefinition) -> SettingRow {
        SettingRow {
            key: definition.key.to_string(),
            label: definition.label.to_string(),
            description: Some(definition.description.to_string()),
            options: definition
                .options
                .iter()
                .map(|option| SettingChoice {
                    value: option.value.to_string(),
                    label: option.label.to_string(),
                })
                .collect(),
        }
    }
}

/// Setting values by key, in the order a JavaScript object keeps its keys (array-index keys
/// first, ascending, then the others in insertion order).
pub type SettingValues = IndexMap<String, String>;

/// Puts `values` in JavaScript object key order.
fn js_order(values: &mut SettingValues) {
    if !values.keys().any(|key| is_array_index_key(key)) {
        return;
    }
    let entries: Vec<(String, String)> = std::mem::take(values).into_iter().collect();
    let (mut indexed, named): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|(key, _)| is_array_index_key(key));
    indexed.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(u64::MAX));
    values.extend(indexed);
    values.extend(named);
}

/// The values as a JSON object, as the reference's `onSave` receives them.
pub fn setting_values_object(values: &SettingValues) -> Object {
    values
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value.clone())))
        .collect()
}

/// What the form is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct SettingsPanelProps<'a> {
    /// The heading ([`DEFAULT_SETTINGS_TITLE`] by default).
    pub title: &'a str,
    /// The rows, in display order.
    pub settings: &'a [SettingRow],
    /// Whether the form holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the form asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsPanelAction {
    /// Save the whole draft (`onSave`).
    Save(SettingValues),
    /// Close without saving (`onCancel`).
    Cancel,
}

/// Steps to the previous or next option, wrapping around. An unknown current value counts
/// as the first option. A setting without options keeps its value.
fn cycle_option(definition: &SettingRow, current: Option<&str>, forward: bool) -> Option<String> {
    let count = definition.options.len();
    if count == 0 {
        return current.map(str::to_string);
    }
    let index = definition
        .options
        .iter()
        .position(|option| Some(option.value.as_str()) == current)
        .unwrap_or(0);
    let next = if forward {
        (index + 1) % count
    } else {
        (index + count - 1) % count
    };
    Some(definition.options[next].value.clone())
}

/// The form's own state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsPanelState {
    /// The highlighted row; -1 after moving down in an empty form.
    pub selected_index: i64,
    /// The values being edited.
    pub draft: SettingValues,
}

impl SettingsPanelState {
    /// The state when the form mounts: the first row highlighted and a copy of `values`.
    /// Later changes of the caller's values do not reset the draft.
    pub fn new(values: &SettingValues) -> SettingsPanelState {
        let mut draft = values.clone();
        js_order(&mut draft);
        SettingsPanelState {
            selected_index: 0,
            draft,
        }
    }

    /// Handles one key, as the form's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw: Enter saves the drawn draft and Left/Right cycle the drawn row, while
    /// row moves and option changes accumulate.
    pub fn input(
        &mut self,
        rendered: &SettingsPanelState,
        key: &Key,
        props: &SettingsPanelProps<'_>,
    ) -> Vec<SettingsPanelAction> {
        if !props.focused {
            return Vec::new();
        }
        if key.escape {
            return vec![SettingsPanelAction::Cancel];
        }
        if key.return_key {
            return vec![SettingsPanelAction::Save(rendered.draft.clone())];
        }
        if key.up_arrow {
            self.selected_index = (self.selected_index - 1).max(0);
            return Vec::new();
        }
        if key.down_arrow {
            self.selected_index = (props.settings.len() as i64 - 1).min(self.selected_index + 1);
            return Vec::new();
        }
        if key.left_arrow || key.right_arrow {
            let Some(definition) = usize::try_from(rendered.selected_index)
                .ok()
                .and_then(|index| props.settings.get(index))
            else {
                return Vec::new();
            };
            let current = self.draft.get(&definition.key).map(String::as_str);
            if let Some(next) = cycle_option(definition, current, key.right_arrow) {
                self.draft.insert(definition.key.clone(), next);
                js_order(&mut self.draft);
            }
        }
        Vec::new()
    }

    /// The row whose description is shown: the highlighted one, else the first.
    fn active_setting<'a>(&self, settings: &'a [SettingRow]) -> Option<&'a SettingRow> {
        usize::try_from(self.selected_index)
            .ok()
            .and_then(|index| settings.get(index))
            .or_else(|| settings.first())
    }
}

fn colored(text: TextNode, color: Option<&str>) -> TextNode {
    match color {
        Some(color) => text.color(color),
        None => text,
    }
}

fn card(border: Option<&str>) -> BoxNode {
    let card = BoxNode::new().border_style(BorderStyle::Round);
    match border {
        Some(color) => card.border_color(color),
        None => card,
    }
}

/// The form as a layout element.
pub fn view(props: &SettingsPanelProps<'_>, state: &SettingsPanelState, theme: &Theme) -> Element {
    let color = |token| theme.raw(token);
    let description = state
        .active_setting(props.settings)
        .and_then(|setting| setting.description.as_deref())
        .filter(|description| !description.is_empty());
    let mut heading = card(color(ThemeToken::Border))
        .padding_x(2)
        .padding_y(1)
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .child(
            BoxNode::new()
                .child(
                    colored(
                        TextNode::empty().text(props.title).text(" "),
                        color(ThemeToken::Accent),
                    )
                    .bold(true),
                )
                .child(colored(
                    TextNode::new(INSTRUCTIONS),
                    color(ThemeToken::TextMuted),
                )),
        );
    if let Some(description) = description {
        heading = heading.child(BoxNode::new().margin_top(1).child(colored(
            TextNode::new(description),
            color(ThemeToken::TextDim),
        )));
    }
    let rows = props.settings.iter().enumerate().map(|(index, setting)| {
        let selected = index as i64 == state.selected_index;
        let current = state.draft.get(&setting.key);
        let options = setting
            .options
            .iter()
            .enumerate()
            .map(|(option_index, option)| {
                let active = Some(&option.value) == current;
                let label = if active {
                    format!("[{}]", option.label)
                } else {
                    option.label.clone()
                };
                let tone = match (active, selected) {
                    (true, true) => ThemeToken::Accent,
                    (true, false) => ThemeToken::Text,
                    (false, _) => ThemeToken::TextDim,
                };
                colored(
                    TextNode::empty()
                        .text(if option_index > 0 { "  " } else { "" })
                        .text(label),
                    color(tone),
                )
                .bold(active)
            });
        BoxNode::new()
            .flex_direction(FlexDirection::Row)
            .overflow(Overflow::Hidden)
            .child(BoxNode::new().width(3).flex_shrink(0).child(colored(
                TextNode::new(if selected { "▸ " } else { "  " }),
                color(if selected {
                    ThemeToken::Accent
                } else {
                    ThemeToken::TextDim
                }),
            )))
            .child(
                BoxNode::new()
                    .width(20)
                    .flex_shrink(0)
                    .overflow(Overflow::Hidden)
                    .child(
                        colored(
                            TextNode::new(setting.label.clone()),
                            color(if selected {
                                ThemeToken::Text
                            } else {
                                ThemeToken::TextMuted
                            }),
                        )
                        .bold(selected),
                    ),
            )
            .child(
                BoxNode::new()
                    .flex_direction(FlexDirection::Row)
                    .flex_wrap(FlexWrap::NoWrap)
                    .flex_grow(1)
                    .flex_shrink(1)
                    .overflow(Overflow::Hidden)
                    .children(options),
            )
    });
    let form = card(color(ThemeToken::BorderFocused))
        .padding_x(2)
        .padding_y(1)
        .margin_top(1)
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .children(rows);
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .margin_top(1)
        .child(heading)
        .child(form)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<SettingRow> {
        let option = |value: &str, label: &str| SettingChoice {
            value: value.into(),
            label: label.into(),
        };
        vec![
            SettingRow {
                key: "directory".into(),
                label: "Directory".into(),
                description: Some("Controls the displayed workspace label.".into()),
                options: vec![option("normal", "Normal"), option("simple", "Simple")],
            },
            SettingRow {
                key: "density".into(),
                label: "Density".into(),
                description: Some("Controls how dense the rows feel.".into()),
                options: vec![
                    option("cozy", "Cozy"),
                    option("compact", "Compact"),
                    option("dense", "Dense"),
                ],
            },
        ]
    }

    fn values() -> SettingValues {
        IndexMap::from([
            ("directory".to_string(), "normal".to_string()),
            ("density".to_string(), "cozy".to_string()),
        ])
    }

    fn key(edit: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        edit(&mut key);
        key
    }

    /// Feeds keys one chunk each, as separate stdin reads.
    fn press(
        state: &mut SettingsPanelState,
        settings: &[SettingRow],
        keys: &[Key],
    ) -> Vec<SettingsPanelAction> {
        let props = SettingsPanelProps {
            title: DEFAULT_SETTINGS_TITLE,
            settings,
            focused: true,
        };
        let mut actions = Vec::new();
        for key in keys {
            let rendered = state.clone();
            actions.extend(state.input(&rendered, key, &props));
        }
        actions
    }

    fn saved(actions: &[SettingsPanelAction]) -> Option<String> {
        actions.iter().rev().find_map(|action| match action {
            SettingsPanelAction::Save(values) => Some(ubume_json::stringify(&Value::Object(
                setting_values_object(values),
            ))),
            SettingsPanelAction::Cancel => None,
        })
    }

    // The colocated reference tests, `SettingsPanel.test.tsx`.

    #[test]
    fn up_and_down_move_between_settings_rows_before_changing_values() {
        let settings = rows();
        let mut state = SettingsPanelState::new(&values());
        let actions = press(
            &mut state,
            &settings,
            &[
                key(|key| key.down_arrow = true),
                key(|key| key.right_arrow = true),
                key(|key| key.return_key = true),
            ],
        );
        assert_eq!(
            saved(&actions).as_deref(),
            Some(r#"{"directory":"normal","density":"compact"}"#)
        );
    }

    #[test]
    fn changing_settings_in_the_panel_does_not_save_repeatedly_before_enter() {
        let settings = rows();
        let mut state = SettingsPanelState::new(&values());
        let actions = press(
            &mut state,
            &settings,
            &[
                key(|key| key.right_arrow = true),
                key(|key| key.right_arrow = true),
                key(|key| key.down_arrow = true),
                key(|key| key.right_arrow = true),
            ],
        );
        assert!(actions.is_empty());
        let actions = press(&mut state, &settings, &[key(|key| key.return_key = true)]);
        assert_eq!(actions.len(), 1);
        assert_eq!(
            saved(&actions).as_deref(),
            Some(r#"{"directory":"normal","density":"compact"}"#)
        );
    }

    #[test]
    fn left_and_right_cycle_the_active_option_and_wrap_across_the_list() {
        let settings = rows();
        let mut state = SettingsPanelState::new(&values());
        let actions = press(
            &mut state,
            &settings,
            &[
                key(|key| key.left_arrow = true),
                key(|key| key.return_key = true),
            ],
        );
        assert_eq!(
            saved(&actions).as_deref(),
            Some(r#"{"directory":"simple","density":"cozy"}"#)
        );
    }

    #[test]
    fn escape_cancels_the_panel_without_saving_the_draft_values() {
        let settings = rows();
        let mut state = SettingsPanelState::new(&values());
        let actions = press(
            &mut state,
            &settings,
            &[
                key(|key| key.right_arrow = true),
                key(|key| key.escape = true),
            ],
        );
        assert_eq!(actions, vec![SettingsPanelAction::Cancel]);
    }

    #[test]
    fn printable_input_is_ignored_while_the_settings_panel_is_focused() {
        let settings = rows();
        let mut state = SettingsPanelState::new(&values());
        let printable = ubume_term::input::parse_input("abc");
        let actions = press(
            &mut state,
            &settings,
            &[
                printable.key,
                key(|key| key.right_arrow = true),
                key(|key| key.return_key = true),
            ],
        );
        assert_eq!(
            saved(&actions).as_deref(),
            Some(r#"{"directory":"simple","density":"cozy"}"#)
        );
    }

    #[test]
    fn values_keep_javascript_key_order() {
        let mut values = SettingValues::new();
        values.insert("b".into(), "1".into());
        values.insert("2".into(), "x".into());
        values.insert("1".into(), "y".into());
        let state = SettingsPanelState::new(&values);
        assert_eq!(state.draft.keys().collect::<Vec<_>>(), vec!["1", "2", "b"]);
    }
}
