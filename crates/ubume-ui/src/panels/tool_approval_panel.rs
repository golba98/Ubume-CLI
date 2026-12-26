//! The permission prompt (`tool-approval` screen): the request's evidence in a bounded,
//! scrollable details area and its choices, each answered by a stable action id. The
//! application owns Ctrl+C and settling the request.

use ubume_core::providers::tool_approval::tool_approval_actions;
use ubume_core::providers::types::{
    ToolApprovalAction, ToolApprovalDecision, ToolApprovalKind, ToolApprovalRequest,
    ToolApprovalSelection,
};
use ubume_layout::{BorderStyle, BoxNode, Element, FlexDirection, Overflow, TextNode, TextWrap};
use ubume_term::input::Key;

use super::tool_approval_layout::{
    approval_evidence_rows, visible_approval_text, wrap_approval_text,
};
use super::use_tool_approval_input::{
    ApprovalDetailsScroll, ToolApprovalInput, ToolApprovalInputEvent, ToolApprovalInputParams,
};
use crate::layout::ActivePanelLayout;
use crate::theme::{Theme, ThemeToken};

/// What the prompt is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct ToolApprovalPanelProps<'a> {
    /// The request to answer. Give it its identity with
    /// [`ubume_core::providers::tool_approval::tool_approval_request_id`] before showing it;
    /// a request without one is answered with an empty identity.
    pub request: &'a ToolApprovalRequest,
}

impl ToolApprovalPanelProps<'_> {
    /// The identity answers to this request carry.
    pub fn request_id(&self) -> &str {
        self.request.request_id.as_deref().unwrap_or("")
    }
}

/// Where the prompt is drawn: the measured panel box AppShell provides, and the terminal
/// size used when there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolApprovalPanelLayout {
    /// The panel box (`useActivePanelLayout()`), when the shell provides one.
    pub active: Option<ActivePanelLayout>,
    /// The terminal's columns.
    pub columns: usize,
    /// The terminal's rows.
    pub rows: usize,
}

/// What the prompt asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolApprovalPanelAction {
    /// Settle the request with this answer.
    Select(ToolApprovalSelection),
}

/// The prompt's own state: the highlighted choice and the details scroll, each remembered
/// for the request it was made on, and which request has been answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolApprovalPanelState {
    /// The request the highlight was chosen for, and the chosen action id.
    selection: Option<(String, Option<String>)>,
    /// The request the details were scrolled for, and the offset.
    scroll: Option<(String, usize)>,
    input: ToolApprovalInput,
}

/// One row of the choices list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOptionLine {
    /// The row's text, with the `> ` marker on the first row of the highlighted choice.
    pub text: String,
    /// The index of the choice the row belongs to.
    pub index: usize,
}

/// Everything the prompt shows for one set of props, state and layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolApprovalGeometry {
    /// The identity answers carry.
    pub request_id: String,
    /// The choices on offer; empty when the request or its list is invalid.
    pub options: Vec<ToolApprovalAction>,
    /// The index of the highlighted choice.
    pub selected: usize,
    /// The prompt's width, border included.
    pub width: usize,
    /// The width inside the border and padding.
    pub inner_width: usize,
    /// The most rows the prompt may take.
    pub max_height: usize,
    /// Every row of the choices list.
    pub option_lines: Vec<ApprovalOptionLine>,
    /// Whether the shell-command warning row is shown.
    pub warning: bool,
    /// Rows that are always shown: border, title, two help rows and the warning.
    pub chrome: usize,
    /// Rows given to the choices list.
    pub option_rows: usize,
    /// The evidence rows, followed by the highlighted choice's full label when its rows do
    /// not fit in the choices list.
    pub evidence: Vec<String>,
    /// Rows given to the details area.
    pub detail_rows: usize,
    /// The largest useful details scroll offset.
    pub max_offset: usize,
    /// The details scroll offset in effect.
    pub offset: usize,
    /// The first choices row shown, so the highlighted choice is visible.
    pub option_start: usize,
    /// The prompt's height, border included.
    pub height: usize,
}

fn index_of(options: &[ToolApprovalAction], id: Option<&str>) -> usize {
    options
        .iter()
        .position(|action| Some(action.id.as_str()) == id)
        .unwrap_or(0)
}

/// Computes what the prompt shows.
pub fn tool_approval_geometry(
    props: &ToolApprovalPanelProps<'_>,
    state: &ToolApprovalPanelState,
    layout: &ToolApprovalPanelLayout,
) -> ToolApprovalGeometry {
    let request = props.request;
    let request_id = props.request_id().to_string();
    let options = tool_approval_actions(request);
    let initial_id = options
        .iter()
        .find(|action| action.decision == ToolApprovalDecision::AllowOnce)
        .or(options.first())
        .map(|action| action.id.clone());
    let selected = match &state.selection {
        Some((id, chosen)) if *id == request_id => index_of(&options, chosen.as_deref()),
        _ => index_of(&options, initial_id.as_deref()),
    };
    let width = layout
        .active
        .map_or(layout.columns, |active| active.width)
        .max(6);
    let inner_width = width.saturating_sub(4).max(2);
    let max_height = layout
        .active
        .map_or(layout.rows as i64 - 2, |active| active.height as i64)
        .max(4) as usize;
    let evidence_rows = approval_evidence_rows(request, inner_width);
    let option_lines: Vec<ApprovalOptionLine> = options
        .iter()
        .enumerate()
        .flat_map(|(index, option)| {
            wrap_approval_text(&format!("{}. {}", index + 1, option.label), inner_width - 2)
                .into_iter()
                .enumerate()
                .map(move |(line, text)| ApprovalOptionLine {
                    text: format!(
                        "{}{text}",
                        if line == 0 && index == selected {
                            "> "
                        } else {
                            "  "
                        }
                    ),
                    index,
                })
        })
        .collect();
    let warning = request.kind == Some(ToolApprovalKind::Command) || request.tool == "run_shell";
    let chrome = 5 + usize::from(warning);
    let option_rows = option_lines
        .len()
        .max(1)
        .min((max_height as i64 - chrome as i64 - 1).max(1) as usize);
    let selected_label_rows = wrap_approval_text(
        &format!(
            "Selected action (full label):\n{}",
            options
                .get(selected)
                .map_or("", |action| action.label.as_str())
        ),
        inner_width,
    );
    let selected_rows = option_lines
        .iter()
        .filter(|line| line.index == selected)
        .count();
    let evidence = if selected_rows > option_rows {
        evidence_rows
            .into_iter()
            .chain(selected_label_rows)
            .collect()
    } else {
        evidence_rows
    };
    let detail_rows = evidence
        .len()
        .min((max_height as i64 - chrome as i64 - option_rows as i64).max(0) as usize);
    let max_offset = evidence.len().saturating_sub(detail_rows);
    let scrolled = match &state.scroll {
        Some((id, offset)) if *id == request_id => *offset,
        _ => 0,
    };
    let offset = scrolled.min(max_offset);
    let first_selected = option_lines
        .iter()
        .position(|line| line.index == selected)
        .unwrap_or(0);
    let option_start = first_selected.min(option_lines.len().saturating_sub(option_rows));
    let height = max_height.min(chrome + detail_rows + option_rows);
    ToolApprovalGeometry {
        request_id,
        options,
        selected,
        width,
        inner_width,
        max_height,
        option_lines,
        warning,
        chrome,
        option_rows,
        evidence,
        detail_rows,
        max_offset,
        offset,
        option_start,
        height,
    }
}

/// `row(text, color, bold)`: one truncated line in a one-row box.
fn row(text: &str, color: Option<&str>, bold: bool) -> BoxNode {
    let content = if text.is_empty() { " " } else { text };
    let mut node = TextNode::new(content).bold(bold).wrap(TextWrap::Truncate);
    if let Some(color) = color {
        node = node.color(color);
    }
    BoxNode::new().height(1).flex_shrink(0).child(node)
}

/// The prompt as a layout element. Draw it in the panel stage, which is as wide as the
/// content area.
pub fn view(
    props: &ToolApprovalPanelProps<'_>,
    state: &ToolApprovalPanelState,
    theme: &Theme,
    layout: &ToolApprovalPanelLayout,
) -> Element {
    let g = tool_approval_geometry(props, state, layout);
    let muted = theme.raw(ThemeToken::TextMuted);
    let warning = theme.raw(ThemeToken::Warning);
    let dim = theme.raw(ThemeToken::TextDim);
    let count = g.options.len();
    let shortcut = match count {
        0 => String::new(),
        1 => "1".to_string(),
        _ => format!("1–{}", count.min(9)),
    };
    let provider = props.request.provider.as_deref().unwrap_or("Local model");
    let title = format!(
        "{} PERMISSION",
        visible_approval_text(&provider.to_uppercase())
    );
    let details = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(g.detail_rows)
        .flex_shrink(0)
        .overflow(Overflow::Hidden)
        .children(
            g.evidence
                .iter()
                .skip(g.offset)
                .take(g.detail_rows)
                .map(|line| BoxNode::new().flex_shrink(0).child(row(line, muted, false))),
        );
    let choices = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(g.option_rows)
        .flex_shrink(0)
        .overflow(Overflow::Hidden);
    let choices = if count > 0 {
        choices.children(
            g.option_lines
                .iter()
                .skip(g.option_start)
                .take(g.option_rows)
                .map(|line| {
                    let chosen = line.index == g.selected;
                    let color = if chosen {
                        theme.raw(ThemeToken::Text)
                    } else {
                        muted
                    };
                    BoxNode::new()
                        .flex_shrink(0)
                        .child(row(&line.text, color, chosen))
                }),
        )
    } else {
        choices.child(row("No supported actions. Esc denies.", warning, false))
    };
    let help = if count > 0 {
        let keys = if shortcut.is_empty() {
            String::new()
        } else {
            format!(" or {shortcut}")
        };
        format!("↑↓/j/k · Enter{keys} select · Esc deny")
    } else {
        "Enter or Esc denies".to_string()
    };
    let position = format!(
        "{}{}",
        if g.max_offset > 0 {
            format!(
                "Details {}–{}/{} · PgUp/PgDn Home/End",
                g.offset + 1,
                g.evidence.len().min(g.offset + g.detail_rows),
                g.evidence.len()
            )
        } else {
            String::new()
        },
        if g.option_lines.len() > g.option_rows {
            format!(" · Action {}/{}", g.selected + 1, count)
        } else {
            String::new()
        }
    );
    let mut panel = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .border_style(BorderStyle::Round);
    if let Some(color) = warning {
        panel = panel.border_color(color);
    }
    let mut panel = panel
        .padding_x(1)
        .width(g.width)
        .height(g.height)
        .flex_shrink(0)
        .overflow(Overflow::Hidden)
        .child(row(&title, warning, true))
        .child(details);
    if g.warning {
        panel = panel.child(row(
            "Shell commands affect files, processes and network.",
            warning,
            false,
        ));
    }
    panel
        .child(choices)
        .child(row(&help, dim, false))
        .child(row(&position, dim, false))
        .into()
}

impl ToolApprovalPanelState {
    /// Whether the request with this identity has been answered from this prompt.
    pub fn has_answered(&self, request_id: &str) -> bool {
        self.input.has_answered(request_id)
    }

    /// Handles one key, as the prompt's input hook does. The prompt owns the keyboard while
    /// it is shown, whatever has focus.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw, so the highlight and scroll a key starts from are the drawn ones (two
    /// Down keys in one chunk move once), while the record of an answer takes effect at once.
    pub fn input(
        &mut self,
        rendered: &ToolApprovalPanelState,
        input: &str,
        key: &Key,
        props: &ToolApprovalPanelProps<'_>,
        layout: &ToolApprovalPanelLayout,
    ) -> Vec<ToolApprovalPanelAction> {
        let g = tool_approval_geometry(props, rendered, layout);
        let params = ToolApprovalInputParams {
            request_id: &g.request_id,
            options: &g.options,
            selected: g.selected,
            details: ApprovalDetailsScroll {
                offset: g.offset,
                max_offset: g.max_offset,
                rows: g.detail_rows,
            },
        };
        match self.input.handle(input, key, &params) {
            Some(ToolApprovalInputEvent::Navigate(index)) => {
                let id = g.options.get(index).map(|action| action.id.clone());
                self.selection = Some((g.request_id.clone(), id));
                Vec::new()
            }
            Some(ToolApprovalInputEvent::Scroll(offset)) => {
                self.scroll = Some((g.request_id.clone(), offset));
                Vec::new()
            }
            Some(ToolApprovalInputEvent::Select(selection)) => {
                vec![ToolApprovalPanelAction::Select(selection)]
            }
            None => Vec::new(),
        }
    }
}
