//! The `/usage` overlay (`usage-panel` screen): the active provider's usage snapshot, with
//! rows built by [`super::usage_panel_rows`], in a scrollable bordered box with a pinned
//! footer of freshness and key hints.
//!
//! State: the scroll offset and a clock that ticks every second, so relative times ("resets
//! in …") and the refresh cooldown stay current. The usage view, the cooldown and what the
//! actions do belong to the application.
//!
//! Keys, while focused: `R` refreshes (ignored while a request runs or during the cooldown),
//! Up/`k` and Down/`j` scroll one row, Page Up and Page Down one page, Esc or `q` closes.

use ubume_core::Millis;
use ubume_core::time::Zone;
use ubume_core::usage::usage_service::UsageViewState;
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, TextNode, TextWrap};
use ubume_term::input::Key;

use super::usage_panel_rows::{
    UsageFooterOptions, UsageRow, UsageRowOptions, UsageRowTone, build_usage_footer_rows,
    build_usage_panel_rows,
};
use crate::layout::{LayoutMode, PanelLayout};
use crate::theme::{Theme, ThemeToken};

/// How often the panel's clock advances, in milliseconds.
pub const USAGE_PANEL_TICK_MS: Millis = 1000.0;

/// What the usage panel is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct UsagePanelProps<'a> {
    /// The usage view of the active scope.
    pub view: &'a UsageViewState,
    /// When `R` contacts the provider again, in epoch milliseconds; 0 when a refresh is
    /// always allowed.
    pub refresh_available_at: Millis,
    /// The zone absolute times are shown in (the system zone in the application).
    pub zone: Zone,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the panel asks the application to do in answer to a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsagePanelAction {
    /// Read usage from the provider again.
    Refresh,
    /// Close the panel.
    Close,
}

/// The panel's own state: its clock and how far the body is scrolled.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsagePanelState {
    /// The time relative texts are computed against; set by [`UsagePanelState::mount`] and
    /// advanced by [`UsagePanelState::tick`].
    pub clock: Millis,
    /// Rows scrolled off the top, before clamping to the current content.
    pub offset: usize,
    next_tick: Option<Millis>,
}

/// The rows and scroll bounds the panel shows for one set of props and state.
#[derive(Debug, Clone, PartialEq)]
pub struct UsagePanelGeometry {
    /// Whether the compact layout applies (no description, links or source, no footer gap).
    pub compact: bool,
    /// The width the rows are built for.
    pub width: usize,
    /// Every body row.
    pub rows: Vec<UsageRow>,
    /// Body rows that fit above the footer.
    pub height: usize,
    /// The largest useful scroll offset.
    pub max_offset: usize,
    /// The scroll offset in effect.
    pub visible_offset: usize,
    /// The pinned footer rows.
    pub footer: Vec<UsageRow>,
    /// Rows between the body and the footer.
    pub footer_gap: usize,
    /// Milliseconds until a refresh is allowed; zero or less when it is.
    pub cooldown_ms: Millis,
}

/// Computes what the panel shows. `panel_layout` is the panel layout the shell provides, or
/// `None` outside it (a 76-column, 20-row budget is assumed then).
pub fn usage_panel_geometry(
    props: &UsagePanelProps<'_>,
    state: &UsagePanelState,
    panel_layout: Option<&PanelLayout>,
) -> UsagePanelGeometry {
    let compact = panel_layout.is_some_and(|layout| layout.mode == LayoutMode::Compact)
        || panel_layout.map_or(24, |layout| layout.available_rows) < 16;
    // The layout budget already excludes this panel's border, padding and title row.
    let width = panel_layout
        .map_or(76, |layout| layout.available_cols)
        .max(12);
    let available_rows = panel_layout.map_or(20, |layout| layout.available_rows);
    let rows = build_usage_panel_rows(
        props.view,
        &UsageRowOptions {
            width,
            now: state.clock,
            compact,
            zone: props.zone,
        },
    );
    let footer_options = |scrollable| UsageFooterOptions {
        width,
        now: state.clock,
        zone: props.zone,
        refresh_available_at: props.refresh_available_at,
        scrollable,
    };
    // Size the body against the footer it would need when scrolling (the widest variant).
    let reserved_footer = build_usage_footer_rows(props.view, &footer_options(true));
    // Non-compact layouts budget one extra row, used as the gap above the footer.
    let footer_gap = if compact { 0 } else { 1 };
    let height = available_rows
        .saturating_sub(reserved_footer.len() + footer_gap)
        .max(3);
    let max_offset = rows.len().saturating_sub(height);
    let visible_offset = state.offset.min(max_offset);
    let footer = build_usage_footer_rows(props.view, &footer_options(max_offset > 0));
    UsagePanelGeometry {
        compact,
        width,
        rows,
        height,
        max_offset,
        visible_offset,
        footer,
        footer_gap,
        cooldown_ms: props.refresh_available_at - state.clock,
    }
}

/// The theme color of a row tone.
fn tone_color(theme: &Theme, tone: UsageRowTone) -> Option<&str> {
    let token = match tone {
        UsageRowTone::Muted => ThemeToken::TextMuted,
        UsageRowTone::Dim => ThemeToken::TextDim,
        UsageRowTone::Accent => ThemeToken::Accent,
        UsageRowTone::Success => ThemeToken::Success,
        UsageRowTone::Warning => ThemeToken::Warning,
        UsageRowTone::Error => ThemeToken::Error,
        UsageRowTone::Text => ThemeToken::Text,
    };
    theme.raw(token)
}

/// Sets a text's color when the theme has one, as Ink ignores `color={undefined}`.
fn colored(text: TextNode, color: Option<&str>) -> TextNode {
    match color {
        Some(color) => text.color(color),
        None => text,
    }
}

/// The panel as a layout element. Draw it in the panel stage, which is as wide as the
/// content area.
pub fn view(
    props: &UsagePanelProps<'_>,
    state: &UsagePanelState,
    theme: &Theme,
    panel_layout: Option<&PanelLayout>,
) -> Element {
    let geometry = usage_panel_geometry(props, state, panel_layout);
    let title = match &props.view.snapshot {
        Some(snapshot) => format!("Usage · {}", snapshot.provider_label),
        None => "Provider Usage".to_string(),
    };
    let heading = if props.view.in_flight && props.view.snapshot.is_some() {
        format!("{title} · refreshing…")
    } else {
        title
    };
    let visible = geometry
        .rows
        .iter()
        .skip(geometry.visible_offset)
        .take(geometry.height);
    let footer = BoxNode::new()
        .margin_top(geometry.footer_gap)
        .flex_direction(FlexDirection::Column)
        .children(geometry.footer.iter().map(|row| {
            colored(TextNode::new(row.text.clone()), tone_color(theme, row.tone))
                .wrap(TextWrap::Truncate)
        }));
    let mut panel = BoxNode::new().border_style(BorderStyle::Round);
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    panel
        .flex_direction(FlexDirection::Column)
        .padding_x(1)
        .width(Dimension::percent(100))
        .child(
            colored(TextNode::new(heading), theme.raw(ThemeToken::Accent))
                .bold(true)
                .wrap(TextWrap::Truncate),
        )
        .children(visible.map(|row| {
            let text = if row.text.is_empty() {
                " ".to_string()
            } else {
                row.text.clone()
            };
            colored(TextNode::new(text), tone_color(theme, row.tone))
                .bold(row.bold)
                .wrap(TextWrap::Truncate)
        }))
        .child(footer)
        .into()
}

impl UsagePanelState {
    /// Starts the clock. Call once when the panel is mounted, with the current time.
    pub fn mount(&mut self, now: Millis) {
        self.clock = now;
        self.next_tick = Some(now + USAGE_PANEL_TICK_MS);
    }

    /// When the clock next advances, for an application that waits for its next deadline.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.next_tick
    }

    /// Advances the clock once a tick is due, as the reference's one-second interval does.
    /// Call it whenever [`UsagePanelState::next_deadline`] has passed; returns whether the
    /// clock changed.
    pub fn tick(&mut self, now: Millis) -> bool {
        let Some(due) = self.next_tick else {
            return false;
        };
        if now < due {
            return false;
        }
        let mut next = due;
        while next <= now {
            next += USAGE_PANEL_TICK_MS;
        }
        self.next_tick = Some(next);
        let changed = self.clock != now;
        self.clock = now;
        changed
    }

    /// Stops the clock. Call when the panel is unmounted.
    pub fn unmount(&mut self) {
        self.next_tick = None;
    }

    /// Handles one key, as the panel's `useInput` handler does: scrolling changes the state,
    /// refresh and close come back as actions. Nothing happens unless `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw, so values the handler reads from the drawn panel (the scroll bounds and
    /// the cooldown) come from `rendered`, while the scroll offset itself accumulates in
    /// `self`.
    pub fn input(
        &mut self,
        rendered: &UsagePanelState,
        input: &str,
        key: &Key,
        props: &UsagePanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<UsagePanelAction> {
        if !props.focused {
            return Vec::new();
        }
        if key.escape || input == "q" {
            return vec![UsagePanelAction::Close];
        }
        let geometry = usage_panel_geometry(props, rendered, panel_layout);
        if input == "r" || input == "R" {
            if !props.view.in_flight && geometry.cooldown_ms <= 0.0 {
                return vec![UsagePanelAction::Refresh];
            }
            return Vec::new();
        }
        let max_offset = geometry.max_offset as i64;
        let page = geometry.height as i64;
        let delta = if key.up_arrow || input == "k" {
            -1
        } else if key.down_arrow || input == "j" {
            1
        } else if key.page_up {
            -page
        } else if key.page_down {
            page
        } else {
            return Vec::new();
        };
        let current = (self.offset as i64).min(max_offset);
        self.offset = (current + delta).min(max_offset).max(0) as usize;
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_ticks_once_a_second_from_mount() {
        let mut state = UsagePanelState::default();
        state.mount(1_000.0);
        assert_eq!(state.next_deadline(), Some(2_000.0));
        assert!(!state.tick(1_999.0));
        assert!(state.tick(2_000.0));
        assert_eq!(state.clock, 2_000.0);
        assert_eq!(state.next_deadline(), Some(3_000.0));
        assert!(state.tick(5_500.0));
        assert_eq!(state.next_deadline(), Some(6_000.0));
        state.unmount();
        assert_eq!(state.next_deadline(), None);
    }
}
