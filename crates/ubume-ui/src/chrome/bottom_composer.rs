//! The bottom composer: the prompt box, the command and file suggestion rows, the transient
//! status row (thinking timer, interrupt hints) and the runtime footer (mode, provider, model,
//! reasoning, context meter).
//!
//! Drawing only. Input handling, editing and paste assembly live in
//! [`super::composer::use_composer_input`]; row measurement and status text in
//! [`super::composer::composer_model`]. The draft and cursor belong to the application and
//! arrive in the props.
//!
//! The reference skips redrawing the composer during streaming unless one of a list of props
//! changed (`areBottomComposerPropsEqual`). Here the composer is drawn from its current props
//! whenever the application draws.

use ubume_core::clock::Millis;
use ubume_core::session::types::UiState;
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, JustifyContent, Overflow, TextNode,
    TextWrap,
};
use ubume_text::{js, width as text_width};

use super::composer::composer_model::{
    BottomComposerProps, ComposerPersona, fit_footer_runtime_label,
};
use super::composer::use_composer_input::{ComposerState, status_text_props};
use super::status_indicators::{animated_status_text, spinner};
use crate::chrome::composer::composer_model::get_external_cli_label;
use crate::input::input_buffer::{COMPOSER_ROW_CHROME, create_input_row_window};
use crate::layout::LayoutMode;
use crate::render::runtime_display::get_mode_display_spec;
use crate::theme::{Theme, ThemeToken};

/// A text in a theme color, or without a color where the theme has none for the token.
fn text(content: impl Into<String>, color: Option<&str>) -> TextNode {
    let node = TextNode::new(content);
    match color {
        Some(color) => node.color(color),
        None => node,
    }
}

fn full_width() -> Dimension {
    Dimension::percent(100)
}

/// The footer's runtime label in its colors: `provider / model (reasoning)`, each part in its
/// own color, or the whole label in the model color when it has no slash.
pub fn render_footer_runtime(display: &str, theme: &Theme) -> Element {
    let color = |token| theme.raw(token);
    let Some(slash) = display.find('/') else {
        return text(display, color(ThemeToken::Model))
            .wrap(TextWrap::Truncate)
            .into();
    };
    let provider_part = js::trim(&display[..slash]);
    let remaining = js::trim(&display[slash + 1..]);
    let row = BoxNode::new()
        .flex_direction(FlexDirection::Row)
        .overflow(Overflow::Hidden)
        .child(text(provider_part, color(ThemeToken::Provider)))
        .child(text(" / ", color(ThemeToken::TextMuted)));
    let Some(paren) = remaining.find('(') else {
        return row.child(text(remaining, color(ThemeToken::Model))).into();
    };
    let model_part = js::trim(&remaining[..paren]);
    let mut reasoning_part = js::trim(&remaining[paren + 1..]);
    if let Some(stripped) = reasoning_part.strip_suffix(')') {
        reasoning_part = js::trim(stripped);
    }
    row.child(text(model_part, color(ThemeToken::Model)))
        .child(text(" (", color(ThemeToken::TextMuted)))
        .child(text(reasoning_part, color(ThemeToken::AccentMuted)))
        .child(text(")", color(ThemeToken::TextMuted)))
        .into()
}

/// The cursor cell: inverted in the theme's text and surface colors while focused.
fn cursor_cell(content: &str, focused: bool, theme: &Theme) -> TextNode {
    let mut node = TextNode::new(content);
    if focused {
        if let Some(background) = theme.raw(ThemeToken::Text) {
            node = node.background_color(background);
        }
        if let Some(color) = theme.raw(ThemeToken::Surface) {
            node = node.color(color);
        }
    }
    node
}

/// The composer for `props` with `state`, at time `now` (for the status animation and the
/// spinner). `inherited` is the theme the composer is drawn inside: the status label always
/// uses it, the rest of the composer uses the theme named in the props.
pub fn view(
    props: &BottomComposerProps,
    state: &ComposerState,
    inherited: &Theme,
    now: Millis,
) -> Element {
    let model = state.view_model(props, inherited);
    let theme = model.theme;
    let color = |token| theme.raw(token);
    let width = props.width;

    if props.permission_pending {
        let shown = if props.value.is_empty() {
            "Composer paused"
        } else {
            props.value.as_str()
        };
        return BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .width(width)
            .height(2)
            .flex_shrink(0)
            .child(
                BoxNode::new().height(1).flex_shrink(0).child(
                    TextNode::empty()
                        .text("› ")
                        .text(shown)
                        .wrap(TextWrap::Truncate)
                        .color_opt(color(ThemeToken::TextMuted)),
                ),
            )
            .child(
                BoxNode::new().height(1).flex_shrink(0).child(
                    text(
                        "Awaiting permission · Ctrl+C stop",
                        color(ThemeToken::Warning),
                    )
                    .wrap(TextWrap::Truncate),
                ),
            )
            .into();
    }

    let token = &model.token_display;
    let percentage_suffix = token
        .percentage
        .map(|percentage| {
            format!(
                " · {}{}%",
                if token.is_estimated_limit { "~" } else { "" },
                js::number_to_string(percentage)
            )
        })
        .unwrap_or_default();
    let context_display = props
        .context_display
        .as_deref()
        .filter(|display| !display.is_empty());
    let context_text = match context_display {
        Some(display) => display.to_string(),
        None if token.has_known_limit => {
            format!(
                "{} / {}{percentage_suffix}",
                token.used_text, token.limit_text
            )
        }
        None => "Unknown".to_string(),
    };
    let context_width = if props.show_context {
        text_width(&format!("Context: {context_text}")).min(width / 2)
    } else {
        0
    };
    let footer_width = (width as i64 - 2 - context_width as i64).max(1);
    let mode_label = (!props.mode.is_empty()).then(|| get_mode_display_spec(&props.mode, theme));
    let mode_suffix = if props.plan_mode {
        "  · PLAN".to_string()
    } else if let Some(spec) = &mode_label {
        format!("  · {}", spec.label)
    } else {
        String::new()
    };
    let suffix_width = text_width(&mode_suffix) as i64;
    let show_footer_mode = if props.plan_mode {
        footer_width >= suffix_width + 5
    } else {
        text_width(&model.footer_runtime_display) as i64 + suffix_width <= footer_width
    };
    let fitted_runtime = fit_footer_runtime_label(
        &model.footer_runtime_display,
        (footer_width - if show_footer_mode { suffix_width } else { 0 }) as f64,
    );

    // The prompt line is shared by the bordered and the borderless layouts.
    let mut editor = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(model.prompt_width)
        .flex_shrink(0)
        .overflow(Overflow::Hidden);
    if props.value.is_empty() {
        editor = editor.child(
            BoxNode::new()
                .width(full_width())
                .overflow(Overflow::Hidden)
                .child(cursor_cell(" ", model.is_focused, theme))
                .child(text(
                    model.placeholder_text.as_str(),
                    color(ThemeToken::TextMuted),
                )),
        );
    } else {
        let viewport = &model.prompt_viewport;
        let visible_cursor_row = viewport.cursor_row as i64 - viewport.scroll_row as i64;
        for (index, row) in viewport.visible_rows.iter().enumerate() {
            let is_cursor_row = index as i64 == visible_cursor_row;
            let segments = create_input_row_window(
                &row.text,
                model.prompt_width,
                is_cursor_row.then_some(viewport.cursor_column as f64),
            );
            let mut line = BoxNode::new()
                .width(full_width())
                .overflow(Overflow::Hidden);
            if is_cursor_row {
                line = line
                    .child(text(segments.before.as_str(), color(ThemeToken::Text)))
                    .child(cursor_cell(&segments.current, model.is_focused, theme))
                    .child(text(segments.after.as_str(), color(ThemeToken::Text)));
            } else {
                let before = if segments.before.is_empty() {
                    " "
                } else {
                    segments.before.as_str()
                };
                line = line.child(text(before, color(ThemeToken::Text)));
            }
            editor = editor.child(line);
        }
    }
    let prompt_line = BoxNode::new()
        .flex_direction(FlexDirection::Row)
        .width(model.row_layout.body_width)
        .child(
            BoxNode::new()
                .width(model.row_layout.prompt_width)
                .flex_shrink(0)
                .child(text(model.prompt_prefix, color(ThemeToken::Text)).bold(true)),
        )
        .child(editor);

    let mut prompt_box = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(full_width())
        .padding_left(COMPOSER_ROW_CHROME.padding_left)
        .padding_right(COMPOSER_ROW_CHROME.padding_right)
        .padding_y(0);
    if model.geometry.bordered {
        prompt_box = prompt_box.border_style(BorderStyle::Round);
    }
    let border = color(if model.is_answer_mode {
        ThemeToken::Warning
    } else {
        ThemeToken::Border
    });
    if let Some(border) = border {
        prompt_box = prompt_box.border_color(border);
    }
    let mut root = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .padding_bottom(if model.layout_mode == LayoutMode::Compact {
            0
        } else {
            1
        })
        .width(width)
        .child(prompt_box.child(prompt_line));

    let search_text =
        |query: &str| format!("History search: {query} · Ctrl+R next · Enter accept · Esc cancel");
    if model.geometry.show_auxiliary && (model.file_query.is_some() || props.queue_count > 0) {
        let line = if let Some(query) = &model.search_query {
            search_text(query)
        } else if model.file_query.is_some() {
            match model
                .file_suggestions
                .get(model.selected_index)
                .filter(|path| !path.is_empty())
            {
                Some(path) => format!("@ {path} · ↑↓ choose · Tab attach"),
                None => "No matching files".to_string(),
            }
        } else {
            format!(
                "{} queued{} · /queue · Ctrl+X Ctrl+S send now",
                props.queue_count,
                if props.queue_paused { " (paused)" } else { "" }
            )
        };
        root = root.child(
            BoxNode::new()
                .padding_x(1)
                .height(1)
                .overflow(Overflow::Hidden)
                .child(text(line, color(ThemeToken::TextDim)).wrap(TextWrap::Truncate)),
        );
    }
    if model.geometry.show_auxiliary && model.command_suggestion_state.reserve_suggestion_row {
        let line = if model.suggestion_text.is_empty() {
            " "
        } else {
            model.suggestion_text.as_str()
        };
        root = root.child(
            BoxNode::new()
                .padding_left(1)
                .margin_top(0)
                .width(full_width())
                .overflow(Overflow::Hidden)
                .child(text(line, color(ThemeToken::TextDim)).wrap(TextWrap::Truncate)),
        );
    }

    if model.show_transient_status_row {
        let (spinner_frame, status_frame) = state.animation_frames(props, now);
        let mut left = BoxNode::new()
            .flex_shrink(1)
            .flex_grow(1)
            .overflow(Overflow::Hidden)
            .flex_direction(FlexDirection::Row);
        if get_external_cli_label(&props.active_provider_id).is_some()
            && matches!(props.ui_state, UiState::Thinking { .. })
        {
            left = left
                .child(spinner(spinner_frame, color(ThemeToken::Accent), inherited))
                .child(TextNode::new(" "));
        }
        let status = status_text_props(props, model.persona, &model.raw_status_line);
        left = left.child(animated_status_text(
            &status,
            status_frame,
            props.status_flags,
            inherited,
        ));
        let mut row = BoxNode::new()
            .padding_x(1)
            .margin_top(0)
            .height(1)
            .width(full_width())
            .justify_content(JustifyContent::SpaceBetween)
            .overflow(Overflow::Hidden)
            .child(left);
        if model.persona == ComposerPersona::Busy {
            row = row.child(BoxNode::new().flex_shrink(0).child(text(
                "Enter queue · Ctrl+C stop",
                color(ThemeToken::TextDim),
            )));
        }
        root = root.child(row);
    }

    if model.geometry.footer {
        let mut left = BoxNode::new()
            .flex_grow(1)
            .flex_shrink(1)
            .overflow(Overflow::Hidden)
            .flex_direction(FlexDirection::Row);
        left = if let (Some(query), None, 0) = (
            model.search_query.as_deref(),
            model.file_query.as_deref(),
            props.queue_count,
        ) {
            left.child(
                text(search_text(query), color(ThemeToken::TextDim)).wrap(TextWrap::Truncate),
            )
        } else if fitted_runtime == model.footer_runtime_display {
            left.child(render_footer_runtime(&model.footer_runtime_display, theme))
        } else {
            left.child(text(fitted_runtime, color(ThemeToken::Model)).wrap(TextWrap::Truncate))
        };
        if model.search_query.is_none() && show_footer_mode {
            if props.plan_mode {
                left = left.child(text("  · PLAN", color(ThemeToken::Accent)));
            } else if let Some(spec) = &mode_label {
                left = left.child(text(
                    format!("  · {}", spec.label),
                    spec.ring_color.as_deref(),
                ));
            }
        }
        let mut footer = BoxNode::new()
            .height(1)
            .overflow(Overflow::Hidden)
            .padding_left(1)
            .padding_right(1)
            .margin_top(0)
            .width(full_width())
            .justify_content(JustifyContent::SpaceBetween)
            .child(left);
        if props.show_context {
            let label = text("Context: ", color(ThemeToken::TextMuted));
            let meter = if let Some(display) = context_display {
                BoxNode::new()
                    .flex_direction(FlexDirection::Row)
                    .child(label)
                    .child(text(display, color(ThemeToken::Context)))
            } else if token.has_known_limit {
                let mut limit = TextNode::empty()
                    .text(" / ")
                    .text(token.limit_text.as_str())
                    .text(percentage_suffix.as_str());
                if let Some(dim) = color(ThemeToken::TextDim) {
                    limit = limit.color(dim);
                }
                BoxNode::new()
                    .flex_direction(FlexDirection::Row)
                    .child(label)
                    .child(text(token.used_text.as_str(), color(ThemeToken::Context)))
                    .child(limit)
            } else {
                BoxNode::new()
                    .flex_direction(FlexDirection::Row)
                    .child(label)
                    .child(text("Unknown", color(ThemeToken::TextDim)))
            };
            footer = footer.child(
                BoxNode::new()
                    .flex_shrink(0)
                    .width(context_width)
                    .height(1)
                    .overflow(Overflow::Hidden)
                    .child(meter),
            );
        }
        root = root.child(footer);
    }
    root.into()
}

/// Sets a color when the theme has one.
trait ColorOpt {
    fn color_opt(self, color: Option<&str>) -> Self;
}

impl ColorOpt for TextNode {
    fn color_opt(self, color: Option<&str>) -> Self {
        match color {
            Some(color) => self.color(color),
            None => self,
        }
    }
}
