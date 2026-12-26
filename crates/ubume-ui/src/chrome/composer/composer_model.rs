//! The composer's view model: the props it is drawn from ([`BottomComposerProps`]), its
//! persona for the run state, the slash-command suggestion state, the status-line text, the
//! context meter and the row measurement ([`measure_bottom_composer_rows`]) the application
//! uses to budget terminal rows before drawing.
//!
//! Pure functions only. The measurement must stay in step with what
//! [`crate::chrome::bottom_composer::view`] draws, or the transcript and the composer overlap.

use ubume_core::provider_runtime::context_metadata::{
    ModelSpec, PendingModelSpec, PendingModelSpecStatus, format_context_compact,
};
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_text::{clamp_visual, js, width as text_width};

use crate::chrome::status_indicators::{StatusAnimationFlags, is_animated_busy_state};
use crate::input::input_buffer::{
    InputViewportParams, create_input_viewport, get_composer_row_layout, normalize_cursor_offset,
    normalize_input_text, slice16_to,
};
use crate::input::slash_commands::{SlashCommand, get_slash_command_suggestions};
use crate::layout::{Layout, LayoutMode};

ubume_core::string_enum! {
    /// Which face the composer shows for the run state.
    pub enum ComposerPersona {
        /// Nothing is running.
        Idle = "idle",
        /// A run or a shell command is in flight.
        Busy = "busy",
        /// The provider asked the user a question.
        Answer = "answer",
        /// The last run failed.
        Error = "error",
    }
}

/// The most draft rows the composer shows at once; a taller draft scrolls.
pub const MAX_VISIBLE_INPUT_ROWS: usize = 5;

/// Fits a `provider / model (reasoning)` footer label into `width` cells, keeping both route
/// labels recognizable: the provider gets at most a third of the room. A label without a
/// slash, or a width under five cells, is simply cut with an ellipsis. Empty for a width that
/// is not a positive number.
pub fn fit_footer_runtime_label(label: &str, width: f64) -> String {
    if !width.is_finite() || width <= 0.0 {
        return String::new();
    }
    let width = width.floor();
    if text_width(label) as f64 <= width {
        return label.to_string();
    }
    let cells = width as usize;
    let Some(slash) = label.find('/') else {
        return clamp_visual(label, cells);
    };
    if width < 5.0 {
        return clamp_visual(label, cells);
    }
    let provider = js::trim(&label[..slash]);
    let model = js::trim(&label[slash + 1..]);
    let provider_width = text_width(provider).min(((width - 3.0) / 3.0).floor().max(1.0) as usize);
    format!(
        "{} / {}",
        clamp_visual(provider, provider_width),
        clamp_visual(model, cells.saturating_sub(provider_width + 3))
    )
}

/// Which parts of the composer fit in the terminal's height, shared by the measurement and the
/// view. The draft itself is never cut, only scrolled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComposerGeometry {
    /// The prompt box has its rounded border (six rows or more).
    pub bordered: bool,
    /// The file, queue and suggestion rows are shown (twelve rows or more).
    pub show_auxiliary: bool,
    /// The status row is shown (six rows or more).
    pub show_status: bool,
    /// The runtime footer is shown (three rows or more).
    pub footer: bool,
    /// How many draft rows are visible, from one to [`MAX_VISIBLE_INPUT_ROWS`].
    pub max_input_rows: usize,
}

/// The geometry for a terminal `rows` high, with `auxiliary_rows` file, queue and suggestion
/// rows and `status_rows` status rows wanted. A height that is not a number counts as 24.
pub fn composer_geometry(rows: f64, auxiliary_rows: usize, status_rows: usize) -> ComposerGeometry {
    let height = if rows.is_finite() {
        rows.floor().max(1.0)
    } else {
        24.0
    };
    let bordered = height >= 6.0;
    let show_auxiliary = height >= 12.0;
    let show_status = height >= 6.0;
    let footer = height >= 3.0;
    let reserved = 1
        + 1
        + if bordered { 2 } else { 0 }
        + usize::from(footer)
        + if show_auxiliary { auxiliary_rows } else { 0 }
        + if show_status { status_rows } else { 0 };
    let room = height - reserved as f64;
    ComposerGeometry {
        bordered,
        show_auxiliary,
        show_status,
        footer,
        max_input_rows: room.min(MAX_VISIBLE_INPUT_ROWS as f64).max(1.0) as usize,
    }
}

fn pad2(text: String) -> String {
    if js::utf16_len(&text) < 2 {
        format!("0{text}")
    } else {
        text
    }
}

/// `mm:ss` for a number of seconds, as the status line's timer shows it.
pub fn format_elapsed(seconds: f64) -> String {
    let minutes = js::number_to_string((seconds / 60.0).floor());
    let rest = js::number_to_string(seconds % 60.0);
    format!("{}:{}", pad2(minutes), pad2(rest))
}

/// The context meter's parts.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenBarDisplay {
    /// The tokens used, grouped (`10,000`), or `Context` when the window is unknown.
    pub used_text: String,
    /// The window, grouped, or compact with a `~` when estimated (`~400K`); `Unknown` when not
    /// known.
    pub limit_text: String,
    /// How full the window is, floored and capped at 100; `None` when the window is unknown.
    pub percentage: Option<f64>,
    /// The window is an estimate.
    pub is_estimated_limit: bool,
    /// The window is known.
    pub has_known_limit: bool,
}

/// The context meter for `tokens_used` tokens of `model_spec`'s window.
pub fn get_token_bar_display(tokens_used: f64, model_spec: &ModelSpec) -> TokenBarDisplay {
    let ModelSpec::Verified(spec) = model_spec else {
        return TokenBarDisplay {
            used_text: "Context".to_string(),
            limit_text: "Unknown".to_string(),
            percentage: None,
            is_estimated_limit: false,
            has_known_limit: false,
        };
    };
    let is_estimated = spec.is_estimated == Some(true);
    let window = spec.context_window as f64;
    let percentage = if window > 0.0 {
        let floored = (tokens_used / window * 100.0).floor();
        // `Math.min` keeps NaN, where `f64::min` would drop it.
        if floored.is_nan() {
            floored
        } else {
            floored.min(100.0)
        }
    } else {
        0.0
    };
    TokenBarDisplay {
        used_text: js::to_locale_string_en_us(tokens_used),
        limit_text: if is_estimated {
            format!("~{}", format_context_compact(window))
        } else {
            js::to_locale_string_en_us(window)
        },
        percentage: Some(percentage),
        is_estimated_limit: is_estimated,
        has_known_limit: true,
    }
}

ubume_core::string_enum! {
    /// The composer's status after Ctrl+C: a run is stopping, or the next press quits.
    pub enum InterruptHint {
        Stopping = "stopping",
        ConfirmExit = "confirm-exit",
    }
}

/// What the composer is drawn from: the reference's `BottomComposerProps` without its
/// callbacks, which come back as requests from the composer's input methods, plus the two
/// things the reference reads from its surroundings (the focus and the environment switches
/// of the status animation).
///
/// The input methods read these as they were at the last drawing, as the reference's handlers
/// do: pass the props the composer was last drawn with.
#[derive(Debug, Clone, PartialEq)]
pub struct BottomComposerProps {
    /// The composer takes keys (`inputEnabled`, default true).
    pub input_enabled: bool,
    /// A tool approval waits for the user; the composer shows a paused line.
    pub permission_pending: bool,
    /// The terminal layout.
    pub layout: Layout,
    /// The composer's width in cells (the layout's columns by default).
    pub width: usize,
    /// The run state.
    pub ui_state: UiState,
    /// The Ctrl+C hint, if one is showing.
    pub interrupt_hint: Option<InterruptHint>,
    /// The active theme's name (default `purple`). `custom` uses the theme the composer is
    /// drawn inside.
    pub theme_name: String,
    /// The permission mode (`suggest`, `auto-edit`, `full-auto`), or empty.
    pub mode: String,
    /// The model's display name.
    pub model: String,
    /// The footer's runtime label; when absent the model and reasoning level are shown.
    pub footer_model_display: Option<String>,
    /// The reasoning level, or empty.
    pub reasoning_level: String,
    /// A ready-made context meter text; when absent or empty the token bar is shown.
    pub context_display: Option<String>,
    /// Whether the footer shows the context meter.
    pub show_context: bool,
    /// Session plan mode is on.
    pub plan_mode: bool,
    /// Animate the busy status (default true).
    pub show_busy_loader: bool,
    /// The estimated tokens of the conversation.
    pub tokens_used: f64,
    /// The active model's context window facts.
    pub model_spec: ModelSpec,
    /// The draft.
    pub value: String,
    /// The cursor, a UTF-16 offset into the draft.
    pub cursor: usize,
    /// The workspace whose files `@` completes; none or empty disables the listing.
    pub workspace_root: Option<String>,
    /// Earlier prompts, newest first, for Ctrl+R.
    pub history: Vec<String>,
    /// Queued prompts.
    pub queue_count: usize,
    /// The queue is paused.
    pub queue_paused: bool,
    /// The active provider (`openai`, `anthropic`, `google`, …), or empty.
    pub active_provider_id: String,
    /// Whether the provider's tool has produced output yet.
    pub external_cli_status: Option<ExternalCliStatus>,
    /// Whether the focus manager gives the composer the keyboard (the result of the
    /// reference's `useFocus`).
    pub focused: bool,
    /// The environment switches of the status animation.
    pub status_flags: StatusAnimationFlags,
}

impl BottomComposerProps {
    /// The reference's defaults for a terminal `layout` and run state `ui_state`: input
    /// enabled, full width, the `purple` theme, the busy loader on, an unknown model window, an
    /// empty draft, and the keyboard focus.
    pub fn new(layout: Layout, ui_state: UiState) -> BottomComposerProps {
        BottomComposerProps {
            input_enabled: true,
            permission_pending: false,
            layout,
            width: layout.cols,
            ui_state,
            interrupt_hint: None,
            theme_name: "purple".to_string(),
            mode: String::new(),
            model: String::new(),
            footer_model_display: None,
            reasoning_level: String::new(),
            context_display: None,
            show_context: false,
            plan_mode: false,
            show_busy_loader: true,
            tokens_used: 0.0,
            model_spec: fallback_model_spec(),
            value: String::new(),
            cursor: 0,
            workspace_root: None,
            history: Vec::new(),
            queue_count: 0,
            queue_paused: false,
            active_provider_id: String::new(),
            external_cli_status: None,
            focused: true,
            status_flags: StatusAnimationFlags::default(),
        }
    }

    /// The measurement parameters of these props.
    pub fn measure_params(&self) -> BottomComposerMeasureParams<'_> {
        BottomComposerMeasureParams {
            permission_pending: self.permission_pending,
            layout: self.layout,
            width: self.width,
            ui_state: &self.ui_state,
            interrupt_hint: self.interrupt_hint,
            value: &self.value,
            cursor: self.cursor,
            queue_count: self.queue_count,
        }
    }
}

/// What [`measure_bottom_composer_rows`] reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BottomComposerMeasureParams<'a> {
    /// A tool approval waits for the user.
    pub permission_pending: bool,
    /// The terminal layout.
    pub layout: Layout,
    /// The composer's width in cells.
    pub width: usize,
    /// The run state.
    pub ui_state: &'a UiState,
    /// The Ctrl+C hint, if one is showing.
    pub interrupt_hint: Option<InterruptHint>,
    /// The draft.
    pub value: &'a str,
    /// The cursor, a UTF-16 offset.
    pub cursor: usize,
    /// Queued prompts.
    pub queue_count: usize,
}

/// The slash-command suggestion row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSuggestionState {
    /// The draft is a command name being typed: the list takes Tab, → and Enter.
    pub show_suggestions: bool,
    /// The row is kept even when every match is hidden, so an exact command does not make the
    /// composer jump.
    pub reserve_suggestion_row: bool,
    /// The commands listed.
    pub suggestions: Vec<&'static SlashCommand>,
}

/// The placeholder model window: unknown.
pub fn fallback_model_spec() -> ModelSpec {
    ModelSpec::Pending(PendingModelSpec {
        status: PendingModelSpecStatus::Unknown,
        context_window: (),
        max_output_tokens: (),
        source_url: String::new(),
        verified_at: (),
        error: None,
    })
}

/// The name of a run state's kind, as the reference spells it (`IDLE`, `THINKING`, …).
pub fn ui_state_kind(ui_state: &UiState) -> &'static str {
    match ui_state {
        UiState::Idle => "IDLE",
        UiState::Thinking { .. } => "THINKING",
        UiState::Responding { .. } => "RESPONDING",
        UiState::AnswerVisible { .. } => "ANSWER_VISIBLE",
        UiState::AwaitingUserAction { .. } => "AWAITING_USER_ACTION",
        UiState::Error { .. } => "ERROR",
        UiState::ShellRunning { .. } => "SHELL_RUNNING",
    }
}

/// The composer's persona for a run state.
pub fn get_composer_persona(ui_state: &UiState) -> ComposerPersona {
    if is_animated_busy_state(ui_state_kind(ui_state)) {
        return ComposerPersona::Busy;
    }
    match ui_state {
        UiState::AwaitingUserAction { .. } => ComposerPersona::Answer,
        UiState::Error { .. } => ComposerPersona::Error,
        _ => ComposerPersona::Idle,
    }
}

/// The suggestion state for a draft: a draft that starts with `/` and holds no space lists
/// the commands its first word begins. An exact command is hidden from its own list unless it
/// has aliases.
pub fn get_command_suggestion_state(value: &str, allow_commands: bool) -> CommandSuggestionState {
    let is_command_prefix = allow_commands && value.starts_with('/');
    let can_suggest = is_command_prefix && !value.contains(' ');
    if !can_suggest {
        return CommandSuggestionState {
            show_suggestions: false,
            reserve_suggestion_row: false,
            suggestions: Vec::new(),
        };
    }
    let command_prefix = crate::input::input_buffer::js_to_lower_case(value);
    let matching = get_slash_command_suggestions(&command_prefix);
    let exact = matching
        .iter()
        .find(|command| command.cmd == command_prefix);
    let suppress_exact = exact.is_none_or(|command| command.aliases.is_empty());
    let suggestions = matching
        .iter()
        .copied()
        .filter(|command| !(suppress_exact && command.cmd == command_prefix))
        .collect();
    CommandSuggestionState {
        show_suggestions: true,
        reserve_suggestion_row: !matching.is_empty(),
        suggestions,
    }
}

/// The `@query` being completed: the text after an `@` that starts the last run of
/// non-whitespace before the cursor (`/(?:^|\s)@([^\s]*)$/` on the text before the cursor).
pub fn file_query_before(text: &str) -> Option<&str> {
    let run = match text.rfind(js::is_whitespace) {
        Some(at) => {
            let scalar = text[at..].chars().next().map_or(1, char::len_utf8);
            &text[at + scalar..]
        }
        None => text,
    };
    run.strip_prefix('@')
}

/// The draft before the cursor, `value.slice(0, cursor)`.
pub(crate) fn text_before_cursor(value: &str, cursor: usize) -> &str {
    slice16_to(value, cursor.min(js::utf16_len(value)))
}

/// How many terminal rows the composer takes with these props, border, footer and bottom
/// padding included.
pub fn measure_bottom_composer_rows(params: &BottomComposerMeasureParams<'_>) -> usize {
    if params.permission_pending {
        return 2;
    }
    let persona = get_composer_persona(params.ui_state);
    let allow_commands = persona != ComposerPersona::Answer;
    let prompt_width = get_composer_row_layout(params.width).editor_width;
    let normalized_value = normalize_input_text(params.value);
    let normalized_cursor = normalize_cursor_offset(&normalized_value, params.cursor);
    let command_suggestion_state = get_command_suggestion_state(&normalized_value, allow_commands);
    let has_file_query =
        file_query_before(text_before_cursor(params.value, params.cursor)).is_some();
    let auxiliary_rows = usize::from(params.queue_count > 0 || has_file_query)
        + usize::from(command_suggestion_state.reserve_suggestion_row);
    let status_rows = usize::from(
        !get_visible_composer_status_line(&StatusLineParams {
            ui_state: params.ui_state,
            interrupt_hint: params.interrupt_hint,
            value: &normalized_value,
            allow_commands,
            active_provider_id: None,
            run_elapsed_seconds: None,
            external_cli_status: None,
        })
        .is_empty(),
    );
    let geometry = composer_geometry(params.layout.rows as f64, auxiliary_rows, status_rows);
    let viewport = create_input_viewport(InputViewportParams {
        text: &normalized_value,
        cursor_offset: normalized_cursor,
        width: prompt_width,
        max_visible_rows: geometry.max_input_rows,
        scroll_row: Some(0),
    });
    let bottom_padding = usize::from(params.layout.mode != LayoutMode::Compact);
    let transient_status_rows = if geometry.show_status { status_rows } else { 0 };
    viewport.visible_rows.len()
        + if geometry.bordered { 2 } else { 0 }
        + if geometry.show_auxiliary {
            auxiliary_rows
        } else {
            0
        }
        + transient_status_rows
        + usize::from(geometry.footer)
        + bottom_padding
}

/// The tool a provider runs behind the scenes, named while it starts.
pub fn get_external_cli_label(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "google" => Some("Antigravity CLI"),
        "anthropic" => Some("Claude Code"),
        "openai" => Some("Codex CLI"),
        _ => None,
    }
}

/// The provider's short name in "… is working".
pub fn get_provider_ready_label(provider_id: &str) -> Option<&'static str> {
    match provider_id {
        "google" => Some("Google"),
        "anthropic" => Some("Claude"),
        "openai" => Some("Codex"),
        _ => None,
    }
}

/// The status line for a run state: start-up progress with a timer while a provider's tool
/// starts, "… is working" while it runs, and the state's message otherwise. `None` when idle.
pub fn get_status_line(
    ui_state: &UiState,
    active_provider_id: Option<&str>,
    run_elapsed_seconds: Option<f64>,
    external_cli_status: Option<ExternalCliStatus>,
) -> Option<String> {
    let ready_or_ubume =
        || get_provider_ready_label(active_provider_id.unwrap_or("")).unwrap_or("Ubume");
    match ui_state {
        UiState::Thinking { .. } => {
            let cli_label = active_provider_id
                .filter(|id| !id.is_empty())
                .and_then(get_external_cli_label);
            if let Some(cli_label) = cli_label
                && external_cli_status != Some(ExternalCliStatus::Ready)
            {
                let elapsed = run_elapsed_seconds.unwrap_or(0.0);
                let timer = if elapsed > 0.0 {
                    format!("  {}", format_elapsed(elapsed))
                } else {
                    String::new()
                };
                if elapsed >= 15.0 {
                    return Some(format!("Still waiting for {cli_label}{timer}"));
                }
                if elapsed >= 5.0 {
                    return Some(format!(
                        "{cli_label} is still starting. The upstream CLI can take a moment{timer}"
                    ));
                }
                return Some(format!("Starting {cli_label}{timer}"));
            }
            Some(format!("✧ {} is working", ready_or_ubume()))
        }
        UiState::Responding { .. } => Some(format!("✧ {} is working", ready_or_ubume())),
        UiState::AnswerVisible { .. } => Some("✧ Ubume response complete".to_string()),
        UiState::ShellRunning { .. } => Some("✧ Ubume is running command".to_string()),
        UiState::AwaitingUserAction { .. } => Some("✧ waiting for your answer".to_string()),
        UiState::Error { message, .. } => Some(message.clone()),
        UiState::Idle => None,
    }
}

/// What [`get_visible_composer_status_line`] reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatusLineParams<'a> {
    /// The run state.
    pub ui_state: &'a UiState,
    /// The Ctrl+C hint, if one is showing.
    pub interrupt_hint: Option<InterruptHint>,
    /// The draft.
    pub value: &'a str,
    /// Slash commands are allowed (not answering a question).
    pub allow_commands: bool,
    /// The active provider.
    pub active_provider_id: Option<&'a str>,
    /// Seconds since the run started.
    pub run_elapsed_seconds: Option<f64>,
    /// Whether the provider's tool has produced output yet.
    pub external_cli_status: Option<ExternalCliStatus>,
}

/// The status row's text, or empty when the row is hidden: the Ctrl+C hints first, then the
/// state's status line, hidden while answering a question and, when nothing runs, while a
/// command is being typed.
pub fn get_visible_composer_status_line(params: &StatusLineParams<'_>) -> String {
    match params.interrupt_hint {
        Some(InterruptHint::Stopping) => return "✧ Stopping · Ctrl+C again to exit".to_string(),
        Some(InterruptHint::ConfirmExit) => return "Press Ctrl+C again to exit".to_string(),
        None => {}
    }
    let persona = get_composer_persona(params.ui_state);
    let raw = get_status_line(
        params.ui_state,
        params.active_provider_id,
        params.run_elapsed_seconds,
        params.external_cli_status,
    )
    .unwrap_or_default();
    let is_command_draft = params.allow_commands && params.value.starts_with('/');
    if raw.is_empty()
        || persona == ComposerPersona::Answer
        || (is_command_draft && persona != ComposerPersona::Busy)
    {
        return String::new();
    }
    raw
}

/// The placeholder shown in an empty draft.
pub fn get_placeholder(persona: ComposerPersona) -> &'static str {
    match persona {
        ComposerPersona::Answer => "Type your answer...",
        ComposerPersona::Error => "Ask again or use /command",
        ComposerPersona::Busy => "",
        ComposerPersona::Idle => "Ask Ubume, run !shell, or use /command",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_query_is_the_run_after_an_at_sign() {
        assert_eq!(file_query_before("@"), Some(""));
        assert_eq!(file_query_before("see @src/a"), Some("src/a"));
        assert_eq!(file_query_before("a@b"), None);
        assert_eq!(file_query_before("x @a@b"), Some("a@b"));
        assert_eq!(file_query_before("@a b"), None);
        assert_eq!(file_query_before("x\u{3000}@q"), Some("q"));
        // NEL is not whitespace to JavaScript.
        assert_eq!(file_query_before("x\u{85}@q"), None);
        assert_eq!(file_query_before(""), None);
    }

    #[test]
    fn elapsed_time_pads_minutes_and_seconds() {
        assert_eq!(format_elapsed(0.0), "00:00");
        assert_eq!(format_elapsed(3.0), "00:03");
        assert_eq!(format_elapsed(75.0), "01:15");
        assert_eq!(format_elapsed(6000.0), "100:00");
    }

    #[test]
    fn geometry_drops_parts_as_the_terminal_shrinks() {
        let tall = composer_geometry(24.0, 1, 1);
        assert!(tall.bordered && tall.show_auxiliary && tall.show_status && tall.footer);
        assert_eq!(tall.max_input_rows, 5);
        let short = composer_geometry(5.0, 2, 1);
        assert!(!short.bordered && !short.show_auxiliary && short.footer);
        assert_eq!(short.max_input_rows, 2);
        assert_eq!(composer_geometry(f64::NAN, 0, 0).max_input_rows, 5);
        assert_eq!(composer_geometry(1.0, 0, 0).max_input_rows, 1);
    }
}
