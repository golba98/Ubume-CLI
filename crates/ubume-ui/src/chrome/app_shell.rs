//! The shell that draws overlay screens (pickers, settings, viewers): the header, a panel
//! stage sized by the layout budget, an optional hint and the composer, in a box exactly as
//! tall as the terminal less one row.
//!
//! The main screen is [`crate::timeline::transcript_shell`]; the application mounts this shell
//! only while an overlay is open. The reference's shell also drew the main screen (a scrolling
//! timeline, a full-output mode, a replacement panel); the application never reaches those
//! branches, so they are not here. What remains is the overlay branch: header, gap, panel
//! stage, hint, composer, the cramped message and the layout debug line.
//!
//! Sizes come from [`compute_app_layout_budget`]. The shell passes them to the panel as
//! [`PanelContexts`]: the panel is built by a closure that receives them, which stands for the
//! reference's four React contexts and the props it cloned onto the panel element.
//!
//! The reference kept the last valid row budget in a ref and reused it when a measurement was
//! not a positive finite number. A [`TerminalViewport`] always carries positive whole sizes
//! and the budget is a count, so a measurement is never invalid and the guard has no
//! counterpart. The reference's memo comparator and render-debug hooks have none either: the
//! shell is a plain function of its props.
//!
//! `UBUME_DEBUG_LAYOUT=1` (read from the [`Env`] given) adds a red line with the budget at the
//! top of the panel stage.

use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::env::Env;
use ubume_layout::{
    AlignItems, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};

use super::top_header::{self, TopHeaderProps, UpdateAvailableInfo};
use crate::layout::{
    ActivePanelLayout, AppLayoutBudget, AppLayoutBudgetParams, Layout, LayoutMode,
    MIN_TERMINAL_COLS, MIN_TERMINAL_ROWS, PanelLayout, TerminalViewport, compute_app_layout_budget,
    shell_height, shell_width,
};
use crate::render::responsive_header::HEADER_CONSTRAINTS;
use crate::theme::{Theme, ThemeToken};

// Header-to-composer gap by terminal height tier for the cold-start spacer. All tiers are one
// row; they stay separate so the tiers can diverge.
const COMPACT_HEADER_TO_COMPOSER_GAP_ROWS: usize = 1;
const MEDIUM_HEADER_TO_COMPOSER_GAP_ROWS: usize = 1;
const TALL_HEADER_TO_COMPOSER_GAP_ROWS: usize = 1;

/// Rows of blank spacer needed to fill the shell below the intro and content and above the
/// composer, so short content still pins the composer to the bottom.
pub fn calculate_native_spacer_rows(
    shell_rows: f64,
    intro_rows: f64,
    composer_rows: f64,
    static_rows: f64,
    live_rows: f64,
) -> f64 {
    let available_body_rows = (shell_rows - intro_rows - composer_rows).max(0.0);
    let visible_body_content_rows = static_rows.max(0.0) + live_rows.max(0.0);
    (available_body_rows - visible_body_content_rows).max(0.0)
}

/// The gap between the header and composer before any transcript exists, bounded by
/// `available_rows` and by the rows left after header and composer: one row in compact
/// layouts or terminals of 18 rows or fewer, otherwise the height tier's constant.
pub fn calculate_cold_start_spacer_rows(
    shell_rows: usize,
    header_rows: usize,
    composer_rows: usize,
    layout_mode: LayoutMode,
    available_rows: usize,
) -> usize {
    if available_rows == 0 {
        return 0;
    }
    let rows_after_header_and_composer = shell_rows
        .saturating_sub(header_rows)
        .saturating_sub(composer_rows);
    let preferred = if layout_mode == LayoutMode::Compact || shell_rows <= 18 {
        1
    } else if shell_rows >= 36 {
        TALL_HEADER_TO_COMPOSER_GAP_ROWS
    } else if shell_rows >= 28 {
        MEDIUM_HEADER_TO_COMPOSER_GAP_ROWS
    } else {
        COMPACT_HEADER_TO_COMPOSER_GAP_ROWS
    };
    available_rows
        .min(rows_after_header_and_composer)
        .min(preferred)
}

/// One blank row under the header, except in compact layouts and terminals of 18 rows or
/// fewer.
pub fn calculate_header_to_content_gap_rows(layout: &Layout) -> usize {
    if layout.mode == LayoutMode::Compact || layout.rows <= 18 {
        0
    } else {
        1
    }
}

/// What an overlay shell is drawn from.
pub struct AppShellProps<'a> {
    /// The terminal viewport.
    pub layout: TerminalViewport,
    /// What is known about the Codex sign-in, shown in the header.
    pub auth_state: CodexAuthState,
    /// The workspace as the settings name it.
    pub workspace_label: &'a str,
    /// The runtime labels the header shows.
    pub runtime_summary: Option<&'a RuntimeSummary>,
    /// Which header lines are shown.
    pub header_config: HeaderConfig,
    /// The update notice, when an update is available.
    pub update_available: Option<&'a UpdateAvailableInfo>,
    /// The composer, always drawn below the stage.
    pub composer: Element,
    /// Rows the composer occupies; feeds the layout budget.
    pub composer_rows: usize,
    /// A hint under the panel stage; takes two rows when there is room for it.
    pub panel_hint: Option<Element>,
    /// The theme colors come from.
    pub theme: &'a Theme,
    /// The environment (`UBUME_DEBUG_LAYOUT`, `UBUME_NO_ASCII_LOGO`, ...).
    pub env: &'a Env,
}

/// The sizes the shell gives the panel it hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelContexts {
    /// The rows the panel stage has for the panel.
    pub available_rows: usize,
    /// The measured box of a bordered panel inside the stage.
    pub active_panel_layout: ActivePanelLayout,
    /// The room inside a panel's border and headers.
    pub panel_layout: PanelLayout,
    /// The whole row budget.
    pub budget: AppLayoutBudget,
    /// The rows the header takes.
    pub header_rows: usize,
}

/// The layout the header is drawn with: on short terminals with an overlay open, compact and
/// at most 71 columns wide, so the panel stage keeps as many rows as possible.
fn header_layout(layout: &TerminalViewport) -> Layout {
    if layout.rows <= 24 {
        Layout {
            cols: layout.cols.min(71),
            rows: layout.rows,
            mode: LayoutMode::Compact,
        }
    } else {
        layout.layout()
    }
}

fn to_u16(value: usize) -> Option<u16> {
    u16::try_from(value).ok()
}

/// The rows the header may use.
fn header_available_rows(layout: &TerminalViewport, composer_rows: usize) -> usize {
    shell_height(to_u16(layout.rows))
        .saturating_sub(composer_rows)
        .saturating_sub(HEADER_CONSTRAINTS.overlay_content_reserve_rows)
        .saturating_sub(HEADER_CONSTRAINTS.live_safety_rows)
}

/// The sizes the shell computes for `props`, or `None` when the terminal is too small for
/// the shell and only the cramped message is drawn.
pub fn panel_contexts(props: &AppShellProps<'_>) -> Option<PanelContexts> {
    let layout = &props.layout;
    if layout.is_cramped {
        return None;
    }
    let shell_rows = shell_height(to_u16(layout.rows));
    let content_width = layout.content_width;
    let header_available = header_available_rows(layout, props.composer_rows);
    let header_rows = top_header::measure_top_header_rows(
        &header_layout(layout),
        &props.header_config,
        props.update_available.is_some(),
        Some(header_available as f64),
        Some(content_width as f64),
        props.env,
    );
    let hint_fits = shell_rows as i64 - props.composer_rows as i64 - header_rows as i64 >= 3;
    let panel_hint_rows = if props.panel_hint.is_some() && hint_fits {
        2
    } else {
        0
    };
    let budget = compute_app_layout_budget(AppLayoutBudgetParams {
        cols: to_u16(layout.cols),
        rows: to_u16(layout.rows),
        composer_rows: Some(props.composer_rows),
        panel_hint_rows,
        header_rows: Some(header_rows),
        header_gap_rows: None,
        no_ascii_logo: props.env.get("UBUME_NO_ASCII_LOGO") == Some("1"),
    });

    // Inner size of a bordered panel box inside the stage. The border (and its title row) is
    // dropped below 7 rows and the header row below 9, so tiny terminals still get at least
    // one content row.
    let timeline_rows = budget.transcript_rows.max(2);
    let panel_box_height = timeline_rows.saturating_sub(2 * budget.panel_stage_padding_y);
    let show_border = panel_box_height >= 7;
    let border_rows = if show_border { 2 } else { 0 };
    let border_cols = if show_border { 4 } else { 0 };
    let panel_title_rows = usize::from(show_border);
    let panel_header_rows = usize::from(panel_box_height >= 9);
    let chrome_rows = border_rows + panel_title_rows + panel_header_rows;
    let active_panel_layout = ActivePanelLayout {
        width: content_width,
        height: panel_box_height,
        available_rows: panel_box_height.saturating_sub(chrome_rows).max(1),
        available_cols: content_width.saturating_sub(border_cols).max(1),
    };
    let panel_layout = PanelLayout {
        mode: budget.mode,
        available_rows: budget.active_panel_rows,
        available_cols: budget.active_panel_cols,
    };
    Some(PanelContexts {
        available_rows: budget.panel_rows,
        active_panel_layout,
        panel_layout,
        budget,
        header_rows,
    })
}

/// The message drawn instead of the shell below the smallest supported size.
fn cramped_view(layout: &TerminalViewport, theme: &Theme) -> Element {
    let mut message = TextNode::new(format!(
        "Resize to at least {MIN_TERMINAL_COLS}\u{d7}{MIN_TERMINAL_ROWS}"
    ))
    .wrap(TextWrap::Truncate);
    if let Some(color) = theme.raw(ThemeToken::Error) {
        message = message.color(color);
    }
    BoxNode::new()
        .width(shell_width(to_u16(layout.cols)))
        .height(1)
        .overflow(Overflow::Hidden)
        .child(message)
        .into()
}

/// The overlay shell for `props`, with the panel built by `panel` from the sizes the shell
/// computed. Below the smallest supported size `panel` is not called and the cramped message
/// is returned.
pub fn view(props: AppShellProps<'_>, panel: impl FnOnce(&PanelContexts) -> Element) -> Element {
    let Some(contexts) = panel_contexts(&props) else {
        return cramped_view(&props.layout, props.theme);
    };
    let layout = &props.layout;
    let shell_rows = shell_height(to_u16(layout.rows));
    let shell_cols = shell_width(to_u16(layout.cols));
    let content_width = layout.content_width;
    let budget = &contexts.budget;
    let timeline_rows = budget.transcript_rows.max(2);

    let mut main = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(content_width)
        .height(Dimension::percent(100));

    if budget.header_rows > 0 {
        let header = top_header::view(
            &TopHeaderProps {
                auth_state: props.auth_state,
                workspace_label: props.workspace_label,
                layout: header_layout(layout),
                runtime_summary: props.runtime_summary,
                header_config: props.header_config,
                update_available: props.update_available,
                available_rows: Some(header_available_rows(layout, props.composer_rows) as f64),
                available_columns: Some(content_width as f64),
            },
            props.theme,
            props.env,
        );
        if let Some(header) = header {
            main = main.child(header);
        }
    }

    if budget.header_gap_rows > 0 {
        main = main.child(BoxNode::new().height(budget.header_gap_rows));
    }

    // The stage that holds the panel.
    let mut stage = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(timeline_rows)
        .overflow(Overflow::Hidden)
        .padding_y(budget.panel_stage_padding_y);
    if props.env.get("UBUME_DEBUG_LAYOUT") == Some("1") {
        let mut line = TextNode::new(format!(
            "DEBUG layout: rows={} cols={} mode={} headerRows={} panelRows={} bottomChromeRows={}",
            layout.rows,
            layout.cols,
            layout.mode.as_str(),
            contexts.header_rows,
            contexts.available_rows,
            budget.bottom_chrome_budget.total_rows,
        ));
        line = line.color("red");
        stage = stage.child(BoxNode::new().child(line));
    }
    stage = stage.child(panel(&contexts));
    main = main.child(stage);

    if let Some(hint) = props.panel_hint
        && shell_rows as i64 - props.composer_rows as i64 - contexts.header_rows as i64 >= 3
    {
        main = main.child(hint);
    }

    main = main.child(
        BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .flex_shrink(0)
            .child(props.composer),
    );

    let mut root = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .height(shell_rows);
    if shell_cols > content_width {
        root = root.align_items(AlignItems::Center);
    }
    root.child(main).into()
}
