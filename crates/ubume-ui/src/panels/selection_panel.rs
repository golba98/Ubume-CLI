//! The generic single-choice list overlay: a bordered box with a title, a scrolling list and
//! a key hint. It backs the mode, theme and reasoning pickers ([`super::simple_pickers`]), the
//! logo rendering picker, the permission pickers and others.
//!
//! The panel owns the highlighted index and the scroll offset; the items and what a choice
//! does belong to the caller. Its size comes from the panel layout the shell provides (12
//! rows by 80 columns without one). Below 3 rows the border, title and hint are dropped so at
//! least the list remains.
//!
//! Keys, while focused: Up/Down or `k`/`j` move, Page Up/Page Down move by one window,
//! Home/End jump, Enter chooses, Esc cancels, and `r` replays when the caller offers it.

use ubume_core::values::clamp_index;
use ubume_layout::TextWrap;
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode};
use ubume_term::input::Key;
use ubume_text::clamp_visual;

use super::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};
use crate::layout::PanelLayout;
use crate::theme::{Theme, ThemeToken};

/// One choice in the list. Values must be unique.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionItem {
    /// What the row shows.
    pub label: String,
    /// What choosing the row reports.
    pub value: String,
}

impl SelectionItem {
    /// An item from its label and value.
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> SelectionItem {
        SelectionItem {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// What the panel is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct SelectionPanelProps<'a> {
    /// The heading.
    pub title: &'a str,
    /// Appended to the heading when the panel is at least 70 columns wide inside.
    pub subtitle: &'a str,
    /// The choices.
    pub items: &'a [SelectionItem],
    /// Whether the caller offers a replay (`onReplay`): `r` asks for it and the hint says so.
    pub replay: bool,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionPanelAction {
    /// The highlighted item was chosen (`onSelect`).
    Select(String),
    /// The highlight moved by a key, for live previews (`onHighlight`).
    Highlight(String),
    /// The panel was closed (`onCancel`).
    Cancel,
    /// The caller's replay was asked for (`onReplay`).
    Replay,
}

/// The rows a panel layout gives the panel: at least 1, and 12 without a layout.
fn available_rows(panel_layout: Option<&PanelLayout>) -> usize {
    panel_layout
        .map_or(12, |layout| layout.available_rows)
        .max(1)
}

/// The columns inside the border: at least 1, from 80 without a layout.
fn inner_width(panel_layout: Option<&PanelLayout>) -> usize {
    (panel_layout.map_or(80, |layout| layout.available_cols) as i64 - 2).max(1) as usize
}

/// The panel's own state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionPanelState {
    /// The highlighted item.
    pub selected_index: usize,
    /// The first visible item as of the last draw.
    pub scroll_offset: usize,
    /// The item count the selection was last kept valid for.
    item_count: usize,
}

impl SelectionPanelState {
    /// The state when the panel mounts: `initial_value` is highlighted when an item has it,
    /// else the first item.
    pub fn new(items: &[SelectionItem], initial_value: Option<&str>) -> SelectionPanelState {
        let selected_index = initial_value
            .filter(|value| !value.is_empty())
            .and_then(|value| items.iter().position(|item| item.value == value))
            .unwrap_or(0);
        SelectionPanelState {
            selected_index,
            scroll_offset: 0,
            item_count: items.len(),
        }
    }

    /// The visible window for `item_count` items.
    pub fn viewport(
        &self,
        item_count: usize,
        panel_layout: Option<&PanelLayout>,
    ) -> PickerViewport {
        let rows = available_rows(panel_layout);
        calculate_responsive_picker_viewport(PickerViewportOptions::new(
            item_count,
            self.selected_index,
            rows,
            if rows >= 3 { 2 } else { 0 },
            self.scroll_offset,
        ))
    }

    /// Runs the effects that follow a draw: the selection is kept inside a list that shrank,
    /// and the drawn window's start becomes the scroll offset. Call after every draw,
    /// including the first.
    pub fn sync_effects(
        &mut self,
        props: &SelectionPanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
    ) {
        let start = self.viewport(props.items.len(), panel_layout).start;
        if self.item_count != props.items.len() {
            self.item_count = props.items.len();
            self.selected_index = clamp_index(self.selected_index as i64, props.items.len());
        }
        self.scroll_offset = start;
    }

    fn highlight(&mut self, index: i64, items: &[SelectionItem]) -> Vec<SelectionPanelAction> {
        let next = clamp_index(index, items.len());
        self.selected_index = next;
        items
            .get(next)
            .map(|item| SelectionPanelAction::Highlight(item.value.clone()))
            .into_iter()
            .collect()
    }

    /// Handles one key, as the panel's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw, so moves are computed from the drawn highlight (two Down keys in one
    /// chunk move once) and Enter chooses the drawn one.
    pub fn input(
        &mut self,
        rendered: &SelectionPanelState,
        input: &str,
        key: &Key,
        props: &SelectionPanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<SelectionPanelAction> {
        if !props.focused {
            return Vec::new();
        }
        let items = props.items;
        let viewport = rendered.viewport(items.len(), panel_layout);
        let selected = rendered.selected_index as i64;
        let page = viewport.capacity.max(1) as i64;
        if input == "r" && props.replay {
            return vec![SelectionPanelAction::Replay];
        }
        if key.escape {
            return vec![SelectionPanelAction::Cancel];
        }
        if key.return_key {
            return items
                .get(viewport.selected_index)
                .map(|item| SelectionPanelAction::Select(item.value.clone()))
                .into_iter()
                .collect();
        }
        if key.home {
            return self.highlight(0, items);
        }
        if key.end {
            return self.highlight(items.len() as i64 - 1, items);
        }
        if key.page_up {
            return self.highlight(selected - page, items);
        }
        if key.page_down {
            return self.highlight(selected + page, items);
        }
        if key.up_arrow || input == "k" {
            return self.highlight(selected - 1, items);
        }
        if key.down_arrow || input == "j" {
            return self.highlight(selected + 1, items);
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
    props: &SelectionPanelProps<'_>,
    state: &SelectionPanelState,
    theme: &Theme,
    panel_layout: Option<&PanelLayout>,
) -> Element {
    let rows = available_rows(panel_layout);
    let inner_width = inner_width(panel_layout);
    let chrome = rows >= 3;
    let viewport = state.viewport(props.items.len(), panel_layout);
    let title_text = if viewport.has_overflow {
        format!(
            "{} · {}/{}",
            props.title,
            viewport.selected_index + 1,
            props.items.len()
        )
    } else {
        props.title.to_string()
    };
    let heading = if inner_width >= 70 {
        format!("{title_text}  {}", props.subtitle)
    } else {
        title_text
    };
    let mut panel = BoxNode::new();
    if chrome {
        panel = panel.border_style(BorderStyle::Round);
    }
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    let mut panel = panel
        .padding_x(if chrome { 1 } else { 0 })
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column)
        .overflow(Overflow::Hidden);
    if chrome {
        panel = panel.child(
            colored(
                TextNode::new(clamp_visual(&heading, inner_width)),
                theme.raw(ThemeToken::Accent),
            )
            .bold(true)
            .wrap(TextWrap::Truncate),
        );
    }
    let label_width = (inner_width as i64 - 2).max(1) as usize;
    let visible = props
        .items
        .get(viewport.start..viewport.end)
        .unwrap_or_default();
    panel = panel.children(visible.iter().enumerate().map(|(offset, item)| {
        let selected = viewport.start + offset == viewport.selected_index;
        let color = theme.raw(if selected {
            ThemeToken::Accent
        } else {
            ThemeToken::TextMuted
        });
        BoxNode::new()
            .width(Dimension::percent(100))
            .overflow(Overflow::Hidden)
            .child(
                colored(
                    TextNode::empty()
                        .text(if selected { "> " } else { "  " })
                        .text(clamp_visual(&item.label, label_width)),
                    color,
                )
                .bold(selected)
                .wrap(TextWrap::Truncate),
            )
    }));
    if chrome {
        panel = panel.child(colored(
            TextNode::empty()
                .text("↑↓ move · Enter confirm")
                .text(if props.replay {
                    " · r preview/replay"
                } else {
                    ""
                })
                .text(" · Esc close"),
            theme.raw(ThemeToken::TextDim),
        ));
    }
    panel.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutMode;

    fn items(count: usize) -> Vec<SelectionItem> {
        (0..count)
            .map(|index| SelectionItem::new(format!("Item {index}"), format!("v{index}")))
            .collect()
    }

    fn props(items: &[SelectionItem]) -> SelectionPanelProps<'_> {
        SelectionPanelProps {
            title: "Pick",
            subtitle: "one",
            items,
            replay: false,
            focused: true,
        }
    }

    fn down() -> Key {
        Key {
            down_arrow: true,
            ..Key::default()
        }
    }

    #[test]
    fn the_initial_value_is_highlighted_and_an_unknown_or_empty_one_falls_back() {
        let list = items(4);
        assert_eq!(
            SelectionPanelState::new(&list, Some("v2")).selected_index,
            2
        );
        assert_eq!(
            SelectionPanelState::new(&list, Some("zz")).selected_index,
            0
        );
        assert_eq!(SelectionPanelState::new(&list, Some("")).selected_index, 0);
        assert_eq!(SelectionPanelState::new(&list, None).selected_index, 0);
    }

    #[test]
    fn keys_of_one_chunk_move_from_the_drawn_highlight() {
        let list = items(5);
        let props = props(&list);
        let mut state = SelectionPanelState::new(&list, None);
        let rendered = state.clone();
        let first = state.input(&rendered, "", &down(), &props, None);
        let second = state.input(&rendered, "", &down(), &props, None);
        assert_eq!(first, vec![SelectionPanelAction::Highlight("v1".into())]);
        assert_eq!(second, first);
        assert_eq!(state.selected_index, 1);
    }

    #[test]
    fn a_shrunken_list_keeps_the_selection_inside_it() {
        let list = items(10);
        let mut state = SelectionPanelState::new(&list, Some("v9"));
        let layout = PanelLayout {
            mode: LayoutMode::Compact,
            available_rows: 6,
            available_cols: 40,
        };
        state.sync_effects(&props(&list), Some(&layout));
        assert_eq!(state.scroll_offset, 6);
        let short = items(3);
        state.sync_effects(&props(&short), Some(&layout));
        assert_eq!(state.selected_index, 2);
    }
}
