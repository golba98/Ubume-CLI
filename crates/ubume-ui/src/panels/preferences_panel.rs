//! The `/preferences` overlay: a list of Ubume's appearance settings, grouped under section
//! headers, each with its current value. Choosing an entry opens that setting's own picker;
//! Esc closes.
//!
//! The panel is a thin shell: entries say what they show and which screen they open, and the
//! caller applies values, so `/theme`, the preferences' Color Theme entry and the startup
//! pickers all change the same state. Layout and keys follow
//! [`super::selection_panel`]: one line per entry, a scrolling window sized by the panel
//! layout (12 rows by 80 columns without one). The border, title and hint need 5 rows, and
//! the section headers are shown only when every entry fits beside them.
//!
//! Keys, while focused: Up/Down or `k`/`j` move, Page Up/Page Down move by one window,
//! Home/End jump, Enter opens, Esc closes.

use std::collections::HashSet;

use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_term::input::Key;
use ubume_text::{clamp_visual, js};

use super::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};
use crate::layout::PanelLayout;
use crate::theme::{Theme, ThemeToken};

/// The section an entry without one is listed under.
pub const DEFAULT_PREFERENCES_SECTION: &str = "Appearance";

const TITLE: &str = "Ubume Preferences  Configure the look and feel";
const HINT: &str = "↑↓ move · Enter open · Esc close";
/// The label every column of labels is at least as wide as.
const MIN_LABEL: &str = "Color Theme";

ubume_core::string_enum! {
    /// The screen an entry opens.
    pub enum PreferencesTarget {
        StartupLogoPicker = "startup-logo-picker",
        StartupAnimationPicker = "startup-animation-picker",
        ThemePicker = "theme-picker",
        StartupHeaderPicker = "startup-header-picker",
        StartupRenderingPicker = "startup-rendering-picker",
    }
}

/// One entry: what it shows and which screen it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreferencesEntry {
    /// The setting's stable identifier.
    pub id: String,
    /// The setting's name.
    pub label: String,
    /// The setting's current value, as shown beside the label.
    pub value: String,
    /// The header the entry is listed under; [`DEFAULT_PREFERENCES_SECTION`] when `None`.
    pub section: Option<String>,
    /// The screen the entry opens.
    pub target: PreferencesTarget,
}

/// What the panel is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct PreferencesPanelProps<'a> {
    /// The entries in display order.
    pub entries: &'a [PreferencesEntry],
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreferencesPanelAction {
    /// Open the entry's screen (`onSelect`).
    Select(PreferencesEntry),
    /// Close the panel (`onCancel`).
    Cancel,
}

/// The rows a panel layout gives the panel: at least 1, and 12 without a layout.
fn available_rows(panel_layout: Option<&PanelLayout>) -> usize {
    panel_layout
        .map_or(12, |layout| layout.available_rows)
        .max(1)
}

/// The columns inside the border: at least 1, from 80 without a layout.
fn inner_width(panel_layout: Option<&PanelLayout>) -> i64 {
    (panel_layout.map_or(80, |layout| layout.available_cols) as i64 - 2).max(1)
}

/// How the panel is arranged at a size.
struct Arrangement {
    chrome: bool,
    sections: bool,
    section_count: usize,
}

fn arrangement(entries: &[PreferencesEntry], panel_layout: Option<&PanelLayout>) -> Arrangement {
    let rows = available_rows(panel_layout);
    let chrome = rows >= 5;
    let section_count = entries
        .iter()
        .map(|entry| {
            entry
                .section
                .as_deref()
                .unwrap_or(DEFAULT_PREFERENCES_SECTION)
        })
        .collect::<HashSet<_>>()
        .len();
    Arrangement {
        chrome,
        sections: chrome && rows >= entries.len() + section_count + 4,
        section_count,
    }
}

/// The width of the label column, counted in UTF-16 code units as the reference pads it.
fn label_width(entries: &[PreferencesEntry]) -> usize {
    entries
        .iter()
        .map(|entry| js::utf16_len(&entry.label))
        .fold(js::utf16_len(MIN_LABEL), usize::max)
}

/// JavaScript's `padEnd(width)` with spaces, counted in UTF-16 code units.
fn pad_end(text: &str, width: usize) -> String {
    let length = js::utf16_len(text);
    let mut padded = text.to_string();
    padded.extend(std::iter::repeat_n(' ', width.saturating_sub(length)));
    padded
}

/// The panel's own state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreferencesPanelState {
    /// The highlighted entry; -1 after End in an empty list. A value outside the list
    /// highlights nothing.
    pub selected_index: i64,
    /// The first visible entry as of the last draw.
    pub scroll_offset: usize,
}

impl PreferencesPanelState {
    /// The state when the panel mounts: the first entry highlighted.
    pub fn new() -> PreferencesPanelState {
        PreferencesPanelState::default()
    }

    /// The visible window over `entries`.
    pub fn viewport(
        &self,
        entries: &[PreferencesEntry],
        panel_layout: Option<&PanelLayout>,
    ) -> PickerViewport {
        let arrangement = arrangement(entries, panel_layout);
        let chrome_rows = if arrangement.chrome {
            4 + if arrangement.sections {
                arrangement.section_count
            } else {
                0
            }
        } else {
            0
        };
        calculate_responsive_picker_viewport(PickerViewportOptions {
            item_count: entries.len() as f64,
            selected_index: self.selected_index as f64,
            available_rows: available_rows(panel_layout) as f64,
            chrome_rows: chrome_rows as f64,
            scroll_offset: Some(self.scroll_offset as f64),
        })
    }

    /// Keeps the drawn window's start as the scroll offset, as the reference does while
    /// drawing. Call after every draw, including the first.
    pub fn sync_render(
        &mut self,
        entries: &[PreferencesEntry],
        panel_layout: Option<&PanelLayout>,
    ) {
        self.scroll_offset = self.viewport(entries, panel_layout).start;
    }

    /// Handles one key, as the panel's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw: moves accumulate, while Enter opens the drawn highlight and a page is
    /// the drawn window's height.
    pub fn input(
        &mut self,
        rendered: &PreferencesPanelState,
        input: &str,
        key: &Key,
        props: &PreferencesPanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<PreferencesPanelAction> {
        if !props.focused {
            return Vec::new();
        }
        let entries = props.entries;
        let last = entries.len() as i64 - 1;
        if key.escape {
            return vec![PreferencesPanelAction::Cancel];
        }
        if key.return_key {
            return usize::try_from(rendered.selected_index)
                .ok()
                .and_then(|index| entries.get(index))
                .map(|entry| PreferencesPanelAction::Select(entry.clone()))
                .into_iter()
                .collect();
        }
        let page = rendered.viewport(entries, panel_layout).capacity as i64;
        if key.home {
            self.selected_index = 0;
        } else if key.end {
            self.selected_index = last;
        } else if key.page_up {
            self.selected_index = (self.selected_index - page).max(0);
        } else if key.page_down {
            self.selected_index = last.min(self.selected_index + page);
        } else if key.up_arrow || input == "k" {
            self.selected_index = (self.selected_index - 1).max(0);
        } else if key.down_arrow || input == "j" {
            self.selected_index = last.min(self.selected_index + 1);
        }
        Vec::new()
    }
}

fn colored(text: TextNode, color: Option<&str>) -> TextNode {
    match color {
        Some(color) => text.color(color),
        None => text,
    }
}

/// The panel as a layout element. Draw it in the panel stage.
pub fn view(
    props: &PreferencesPanelProps<'_>,
    state: &PreferencesPanelState,
    theme: &Theme,
    panel_layout: Option<&PanelLayout>,
) -> Element {
    let color = |token| theme.raw(token);
    let entries = props.entries;
    let arrangement = arrangement(entries, panel_layout);
    let inner_width = inner_width(panel_layout);
    let viewport = state.viewport(entries, panel_layout);
    let label_width = label_width(entries);
    let mut panel = BoxNode::new();
    if arrangement.chrome {
        panel = panel.border_style(BorderStyle::Round);
    }
    if let Some(border) = color(ThemeToken::BorderFocused) {
        panel = panel.border_color(border);
    }
    let mut panel = panel
        .padding_x(if arrangement.chrome { 1 } else { 0 })
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .overflow(Overflow::Hidden);
    if arrangement.chrome {
        panel = panel.child(
            colored(
                TextNode::new(clamp_visual(TITLE, inner_width as usize)),
                color(ThemeToken::Accent),
            )
            .bold(true)
            .wrap(TextWrap::Truncate),
        );
    }
    let label_room = (inner_width - 2).max(1) as usize;
    let value_room = (inner_width - 2 - label_width as i64).max(1) as usize;
    let visible = entries
        .get(viewport.start..viewport.end)
        .unwrap_or_default();
    panel = panel.children(visible.iter().enumerate().map(|(offset, entry)| {
        let index = viewport.start + offset;
        let selected = index as i64 == state.selected_index;
        let mut row = BoxNode::new()
            .width(Dimension::percent(100))
            .flex_direction(FlexDirection::Column)
            .overflow(Overflow::Hidden);
        let starts_section = index == 0
            || entries.get(index - 1).map(|previous| &previous.section) != Some(&entry.section);
        if arrangement.sections && starts_section {
            row = row.child(colored(
                TextNode::new(
                    entry
                        .section
                        .as_deref()
                        .unwrap_or(DEFAULT_PREFERENCES_SECTION),
                ),
                color(ThemeToken::TextMuted),
            ));
        }
        let label = format!(
            "{}{}",
            if selected { "> " } else { "  " },
            pad_end(&entry.label, label_width)
        );
        row.child(
            BoxNode::new()
                .width(Dimension::percent(100))
                .child(
                    colored(
                        TextNode::new(clamp_visual(&label, label_room)),
                        color(if selected {
                            ThemeToken::Accent
                        } else {
                            ThemeToken::TextMuted
                        }),
                    )
                    .bold(selected)
                    .wrap(TextWrap::Truncate),
                )
                .child(
                    colored(
                        TextNode::new(clamp_visual(&format!("  {}", entry.value), value_room)),
                        color(if selected {
                            ThemeToken::Text
                        } else {
                            ThemeToken::TextDim
                        }),
                    )
                    .wrap(TextWrap::Truncate),
                ),
        )
    }));
    if arrangement.chrome {
        panel = panel.child(colored(TextNode::new(HINT), color(ThemeToken::TextDim)));
    }
    panel.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutMode;
    use ubume_layout::render_to_string;

    fn entry(id: &str, label: &str, value: &str, target: PreferencesTarget) -> PreferencesEntry {
        PreferencesEntry {
            id: id.into(),
            label: label.into(),
            value: value.into(),
            section: None,
            target,
        }
    }

    /// The entries of the reference's colocated tests.
    fn entries() -> Vec<PreferencesEntry> {
        vec![
            entry(
                "startup-logo",
                "Startup Logo",
                "Normal",
                PreferencesTarget::StartupLogoPicker,
            ),
            entry(
                "startup-animation",
                "Startup Animation",
                "On",
                PreferencesTarget::StartupAnimationPicker,
            ),
            entry(
                "color-theme",
                "Color Theme",
                "Ubume Dark",
                PreferencesTarget::ThemePicker,
            ),
        ]
    }

    fn key(edit: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        edit(&mut key);
        key
    }

    /// Feeds each chunk as its own stdin read, drawing in between.
    fn press(
        state: &mut PreferencesPanelState,
        entries: &[PreferencesEntry],
        panel_layout: Option<&PanelLayout>,
        chunks: &[(&str, Key)],
    ) -> Vec<String> {
        let props = PreferencesPanelProps {
            entries,
            focused: true,
        };
        let mut calls = Vec::new();
        for (input, key) in chunks {
            let rendered = state.clone();
            for action in state.input(&rendered, input, key, &props, panel_layout) {
                calls.push(match action {
                    PreferencesPanelAction::Select(entry) => {
                        format!("{}:{}", entry.id, entry.target.id())
                    }
                    PreferencesPanelAction::Cancel => "cancel".to_string(),
                });
            }
            state.sync_render(entries, panel_layout);
        }
        calls
    }

    fn plain(
        entries: &[PreferencesEntry],
        state: &PreferencesPanelState,
        panel_layout: Option<&PanelLayout>,
        columns: usize,
    ) -> String {
        let props = PreferencesPanelProps {
            entries,
            focused: true,
        };
        let theme = Theme::built_in("purple").unwrap_or_else(Theme::dark);
        let frame = render_to_string(&view(&props, state, theme, panel_layout), columns);
        ubume_text::ansi::strip(&frame).into_owned()
    }

    // The colocated reference tests, `PreferencesPanel.test.tsx`.

    #[test]
    fn renders_the_appearance_entries_with_their_current_values() {
        let output = plain(&entries(), &PreferencesPanelState::new(), None, 120);
        assert!(output.contains("Ubume Preferences"));
        assert!(output.contains("Appearance"));
        assert!(output.contains("> Startup Logo       Normal"));
        assert!(output.contains("Startup Animation  On"));
        assert!(output.contains("Color Theme        Ubume Dark"));
    }

    #[test]
    fn enter_opens_the_highlighted_entry_and_arrow_keys_move_the_selection() {
        let entries = entries();
        let mut state = PreferencesPanelState::new();
        let enter = || ("", key(|key| key.return_key = true));
        let down = || ("", key(|key| key.down_arrow = true));
        assert_eq!(
            press(&mut state, &entries, None, &[enter()]),
            vec!["startup-logo:startup-logo-picker"]
        );
        assert_eq!(
            press(&mut state, &entries, None, &[down(), enter()]),
            vec!["startup-animation:startup-animation-picker"]
        );
        assert_eq!(
            press(&mut state, &entries, None, &[down(), enter()]),
            vec!["color-theme:theme-picker"]
        );
    }

    #[test]
    fn escape_cancels_without_opening_a_setting_screen() {
        let mut state = PreferencesPanelState::new();
        let calls = press(
            &mut state,
            &entries(),
            None,
            &[("", key(|key| key.escape = true))],
        );
        assert_eq!(calls, vec!["cancel"]);
    }

    #[test]
    fn j_and_k_move_like_arrow_keys_and_the_selection_cannot_leave_the_list() {
        let entries = entries();
        let mut state = PreferencesPanelState::new();
        let enter = || ("", key(|key| key.return_key = true));
        let letter = |input: &'static str| (input, Key::default());
        assert_eq!(
            press(&mut state, &entries, None, &[letter("k"), enter()]),
            vec!["startup-logo:startup-logo-picker"]
        );
        assert_eq!(
            press(
                &mut state,
                &entries,
                None,
                &[letter("j"), letter("j"), letter("j"), enter()]
            ),
            vec!["color-theme:theme-picker"]
        );
    }

    #[test]
    fn the_logo_entry_value_follows_the_persisted_style() {
        let entries = vec![entry(
            "startup-logo",
            "Startup Logo",
            "minimal",
            PreferencesTarget::StartupLogoPicker,
        )];
        assert!(plain(&entries, &PreferencesPanelState::new(), None, 120).contains("minimal"));
    }

    #[test]
    fn all_header_and_rendering_settings_remain_reachable_in_a_short_viewport() {
        let mut entries = entries();
        entries.push(entry(
            "rendering",
            "Logo Rendering",
            "Auto",
            PreferencesTarget::StartupRenderingPicker,
        ));
        entries.push(PreferencesEntry {
            section: Some("Startup Header".into()),
            ..entry(
                "header",
                "Middle Line",
                "Provider",
                PreferencesTarget::StartupHeaderPicker,
            )
        });
        let layout = PanelLayout {
            mode: LayoutMode::Compact,
            available_rows: 5,
            available_cols: 55,
        };
        let mut state = PreferencesPanelState::new();
        state.sync_render(&entries, Some(&layout));
        press(
            &mut state,
            &entries,
            Some(&layout),
            &[("", key(|key| key.end = true))],
        );
        let text = plain(&entries, &state, Some(&layout), 100);
        assert!(text.contains("Middle Line"));
        assert!(text.trim_end().split('\n').count() <= 5);
        let calls = press(
            &mut state,
            &entries,
            Some(&layout),
            &[("", key(|key| key.return_key = true))],
        );
        assert_eq!(calls, vec!["header:startup-header-picker"]);
    }
}
