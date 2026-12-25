//! The cases of the reference's `BottomComposer.test.ts`, one Rust test for each: the footer
//! label fitting, personas, row measurement, command suggestions, the status line for every
//! provider and run state, the context meter, the interrupt hints, and the rendered rows
//! fitting the width, including a typing session through terminal resizes.

mod panel_support;

use panel_support::theme;
use ubume_core::provider_runtime::context_metadata::{
    ModelSpec, PendingModelSpec, PendingModelSpecStatus, VerifiedModelSpec, VerifiedModelSpecStatus,
};
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_layout::{BoxNode, render_to_string};
use ubume_term::input::parse_input;
use ubume_text::width as text_width;
use ubume_ui::chrome::bottom_composer::view;
use ubume_ui::chrome::composer::composer_model::{
    BottomComposerMeasureParams, BottomComposerProps, ComposerPersona, InterruptHint,
    StatusLineParams, fit_footer_runtime_label, get_command_suggestion_state, get_composer_persona,
    get_token_bar_display, get_visible_composer_status_line, measure_bottom_composer_rows,
};
use ubume_ui::chrome::composer::use_composer_input::{
    ComposerLive, ComposerRequest, ComposerState,
};
use ubume_ui::input::input_buffer::{
    InputViewportParams, create_input_row_window, create_input_viewport, get_composer_row_layout,
};
use ubume_ui::input::pasted_content::AtomicTokenIds;
use ubume_ui::input::slash_commands::get_slash_command_suggestions;
use ubume_ui::layout::{Layout, content_width, create_layout_snapshot};

fn layout(cols: usize, rows: usize) -> Layout {
    create_layout_snapshot(Some(cols as u16), Some(rows as u16), None).layout()
}

fn thinking() -> UiState {
    UiState::Thinking { turn_id: 1 }
}

fn measure(layout: Layout, ui_state: &UiState, value: &str, cursor: usize) -> usize {
    measure_bottom_composer_rows(&BottomComposerMeasureParams {
        permission_pending: false,
        layout,
        width: layout.cols,
        ui_state,
        interrupt_hint: None,
        value,
        cursor,
        queue_count: 0,
    })
}

fn status(
    ui_state: UiState,
    value: &str,
    provider: Option<&str>,
    seconds: Option<f64>,
    cli: Option<ExternalCliStatus>,
    hint: Option<InterruptHint>,
) -> String {
    get_visible_composer_status_line(&StatusLineParams {
        ui_state: &ui_state,
        interrupt_hint: hint,
        value,
        allow_commands: true,
        active_provider_id: provider,
        run_elapsed_seconds: seconds,
        external_cli_status: cli,
    })
}

fn working(provider: &str, seconds: f64, cli: Option<ExternalCliStatus>) -> String {
    status(thinking(), "", Some(provider), Some(seconds), cli, None)
}

fn pending_spec() -> ModelSpec {
    ModelSpec::Pending(PendingModelSpec {
        status: PendingModelSpecStatus::Unknown,
        context_window: (),
        max_output_tokens: (),
        source_url: String::new(),
        verified_at: (),
        error: None,
    })
}

fn commands(value: &str) -> Vec<&'static str> {
    get_command_suggestion_state(value, true)
        .suggestions
        .iter()
        .map(|command| command.cmd)
        .collect()
}

#[test]
fn narrow_footer_truncation_retains_coherent_provider_model_labels_within_a_cell_budget() {
    let label = "OpenAI Codex CLI / gpt-5.4 (High)";
    let fitted = fit_footer_runtime_label(label, 28.0);
    assert!(
        fitted.contains("OpenAI") && fitted.ends_with(" / gpt-5.4 (High)"),
        "{fitted}"
    );
    assert_eq!(fit_footer_runtime_label(label, 100.0), label);
    let wide = format!(
        "{}{}",
        "開発👩🏽‍💻 provider".repeat(10),
        " / model👩🏽‍💻".repeat(20)
    );
    for width in 1..100 {
        let fitted = fit_footer_runtime_label(&wide, width as f64);
        assert!(text_width(&fitted) <= width, "{width}: {fitted}");
        assert!(!fitted.ends_with('\u{200d}'));
    }
    assert_eq!(fit_footer_runtime_label(label, f64::NAN), "");
}

#[test]
fn maps_the_idle_state_to_the_idle_composer_persona() {
    assert_eq!(get_composer_persona(&UiState::Idle), ComposerPersona::Idle);
}

#[test]
fn maps_busy_answer_and_error_states_to_the_right_personas() {
    assert_eq!(get_composer_persona(&thinking()), ComposerPersona::Busy);
    assert_eq!(
        get_composer_persona(&UiState::Responding { turn_id: 1 }),
        ComposerPersona::Busy
    );
    assert_eq!(
        get_composer_persona(&UiState::ShellRunning { shell_id: 7 }),
        ComposerPersona::Busy
    );
    assert_eq!(
        get_composer_persona(&UiState::AwaitingUserAction {
            turn_id: 2,
            question: "Need Redis?".to_string()
        }),
        ComposerPersona::Answer
    );
    assert_eq!(
        get_composer_persona(&UiState::Error {
            turn_id: 3,
            message: "Boom".to_string()
        }),
        ComposerPersona::Error
    );
}

#[test]
fn measures_compact_idle_bottom_chrome_as_metadata_plus_prompt_border() {
    assert_eq!(measure(layout(100, 30), &UiState::Idle, "", 0), 4);
}

#[test]
fn keeps_the_composer_status_row_visible_in_normal_24_row_terminals() {
    assert_eq!(measure(layout(80, 24), &thinking(), "", 0), 5);
}

#[test]
fn does_not_render_an_exact_slash_command_draft_as_a_suggestion_row() {
    let exact = get_command_suggestion_state("/clear", true);
    assert!(exact.show_suggestions);
    assert!(exact.reserve_suggestion_row);
    assert!(exact.suggestions.is_empty());
}

#[test]
fn keeps_partial_slash_command_suggestions_visible() {
    let partial = get_command_suggestion_state("/clea", true);
    assert!(partial.show_suggestions);
    assert!(partial.reserve_suggestion_row);
    assert_eq!(commands("/clea"), ["/clear"]);
}

#[test]
fn surfaces_the_provider_picker_suggestion_for_root_prefixes_and_alias_input() {
    assert!(get_command_suggestion_state("/", true).show_suggestions);
    for prefix in ["/", "/p", "/pro", "/pr"] {
        assert!(commands(prefix).contains(&"/providers"), "{prefix}");
    }
    assert!(get_command_suggestion_state("/provider", true).show_suggestions);
    assert_eq!(commands("/provider"), ["/providers"]);
    assert!(get_command_suggestion_state("/providers", true).show_suggestions);
    assert_eq!(commands("/providers"), ["/providers"]);
    let alias = get_slash_command_suggestions("/provider")
        .into_iter()
        .find(|suggestion| suggestion.cmd == "/providers")
        .expect("the provider picker");
    assert_eq!(alias.aliases, ["/provider"]);
}

#[test]
fn keeps_exact_and_partial_slash_command_row_budgets_stable() {
    let layout = layout(100, 30);
    let partial = measure(layout, &UiState::Idle, "/clea", 5);
    let exact = measure(layout, &UiState::Idle, "/clear", 6);
    assert_eq!(exact, partial);
}

#[test]
fn suppresses_completed_response_status_while_a_slash_command_draft_is_active() {
    let answer = UiState::AnswerVisible { turn_id: 1 };
    assert_eq!(status(answer.clone(), "/clear", None, None, None, None), "");
    assert_eq!(
        status(answer, "next prompt", None, None, None, None),
        "✧ Ubume response complete"
    );
}

#[test]
fn shows_antigravity_specific_status_when_thinking_with_google_provider_at_0_seconds() {
    assert_eq!(working("google", 0.0, None), "Starting Antigravity CLI");
}

#[test]
fn includes_elapsed_timer_in_antigravity_status_after_first_second() {
    assert_eq!(
        working("google", 3.0, None),
        "Starting Antigravity CLI  00:03"
    );
}

#[test]
fn shows_reassurance_message_in_antigravity_status_at_5_seconds() {
    assert_eq!(
        working("google", 5.0, None),
        "Antigravity CLI is still starting. The upstream CLI can take a moment  00:05"
    );
}

#[test]
fn shows_still_waiting_message_in_antigravity_status_at_15_seconds() {
    assert_eq!(
        working("google", 15.0, None),
        "Still waiting for Antigravity CLI  00:15"
    );
}

#[test]
fn shows_generic_thinking_status_for_unknown_local_provider() {
    assert_eq!(working("local", 10.0, None), "✧ Ubume is working");
}

#[test]
fn shows_starting_claude_code_at_0_seconds_for_anthropic_provider() {
    assert_eq!(working("anthropic", 0.0, None), "Starting Claude Code");
}

#[test]
fn includes_elapsed_timer_in_claude_code_status_after_first_second() {
    assert_eq!(
        working("anthropic", 3.0, None),
        "Starting Claude Code  00:03"
    );
}

#[test]
fn shows_reassurance_message_at_5_seconds_for_claude_code() {
    assert_eq!(
        working("anthropic", 5.0, None),
        "Claude Code is still starting. The upstream CLI can take a moment  00:05"
    );
}

#[test]
fn shows_still_waiting_message_at_15_seconds_for_claude_code() {
    assert_eq!(
        working("anthropic", 15.0, None),
        "Still waiting for Claude Code  00:15"
    );
}

#[test]
fn shows_starting_codex_cli_at_0_seconds_for_openai_provider() {
    assert_eq!(working("openai", 0.0, None), "Starting Codex CLI");
}

#[test]
fn includes_elapsed_timer_in_codex_cli_status_after_first_second() {
    assert_eq!(working("openai", 3.0, None), "Starting Codex CLI  00:03");
}

fn responding(provider: &str) -> String {
    status(
        UiState::Responding { turn_id: 1 },
        "",
        Some(provider),
        None,
        None,
        None,
    )
}

#[test]
fn shows_google_is_working_status_when_responding_with_google_provider() {
    assert_eq!(responding("google"), "✧ Google is working");
}

#[test]
fn shows_claude_is_working_status_when_responding_with_anthropic_provider() {
    assert_eq!(responding("anthropic"), "✧ Claude is working");
}

#[test]
fn shows_codex_is_working_status_when_responding_with_openai_provider() {
    assert_eq!(responding("openai"), "✧ Codex is working");
}

#[test]
fn shows_generic_thinking_status_when_responding_with_unknown_provider() {
    assert_eq!(responding("local"), "✧ Ubume is working");
}

#[test]
fn shows_error_message_in_status_for_google_provider_in_error_state_regardless_of_elapsed_time() {
    let error = UiState::Error {
        turn_id: 1,
        message: "Gemini CLI failed to start".to_string(),
    };
    assert_eq!(
        status(error, "", Some("google"), Some(30.0), None, None),
        "Gemini CLI failed to start"
    );
}

#[test]
fn shows_error_message_in_status_for_anthropic_provider_in_error_state_regardless_of_elapsed_time()
{
    let error = UiState::Error {
        turn_id: 1,
        message: "Claude Code failed to start".to_string(),
    };
    assert_eq!(
        status(error, "", Some("anthropic"), Some(30.0), None, None),
        "Claude Code failed to start"
    );
}

#[test]
fn get_token_bar_display_returns_null_percentage_not_0_for_an_unknown_spec() {
    let display = get_token_bar_display(5_000.0, &pending_spec());
    assert_eq!(display.percentage, None);
    assert_eq!(display.used_text, "Context");
    assert_eq!(display.limit_text, "Unknown");
    assert!(!display.is_estimated_limit);
    assert!(!display.has_known_limit);
}

fn spec_of(window: u64, output: u64, source: &str, estimated: Option<bool>) -> ModelSpec {
    ModelSpec::Verified(VerifiedModelSpec {
        status: VerifiedModelSpecStatus::Verified,
        context_window: window,
        max_output_tokens: output,
        source_url: source.to_string(),
        verified_at: 0.0,
        is_estimated: estimated,
    })
}

#[test]
fn get_token_bar_display_returns_correct_non_null_percentage_for_a_verified_spec() {
    let display = get_token_bar_display(10_000.0, &spec_of(200_000, 64_000, "", None));
    assert_eq!(display.percentage, Some(5.0));
    assert!(!display.is_estimated_limit);
    assert!(display.has_known_limit);
    assert_eq!(display.used_text, "10,000");
}

#[test]
fn get_token_bar_display_formats_refreshed_lm_studio_context_meter() {
    let display = get_token_bar_display(0.0, &spec_of(32_000, 32_000, "lmstudio-api", None));
    assert_eq!(display.used_text, "0");
    assert_eq!(display.limit_text, "32,000");
    assert_eq!(display.percentage, Some(0.0));
    assert!(display.has_known_limit);
}

#[test]
fn get_token_bar_display_does_not_add_tilde_prefix_for_a_documented_verified_context_window() {
    let display = get_token_bar_display(10_000.0, &spec_of(200_000, 64_000, "", None));
    assert!(!display.is_estimated_limit);
    assert!(!display.limit_text.starts_with('~'));
}

#[test]
fn shows_working_not_startup_message_when_provider_is_ready_and_thinking_google() {
    let turn = UiState::Thinking { turn_id: 2 };
    let ready = Some(ExternalCliStatus::Ready);
    assert_eq!(
        status(turn.clone(), "", Some("google"), Some(0.0), ready, None),
        "✧ Google is working"
    );
    assert_eq!(
        status(turn, "", Some("google"), Some(20.0), ready, None),
        "✧ Google is working"
    );
}

#[test]
fn shows_working_not_startup_message_when_provider_is_ready_and_thinking_anthropic() {
    let turn = UiState::Thinking { turn_id: 2 };
    assert_eq!(
        status(
            turn,
            "",
            Some("anthropic"),
            Some(0.0),
            Some(ExternalCliStatus::Ready),
            None
        ),
        "✧ Claude is working"
    );
}

#[test]
fn shows_working_not_startup_message_when_provider_is_ready_and_thinking_openai() {
    let turn = UiState::Thinking { turn_id: 2 };
    assert_eq!(
        status(
            turn,
            "",
            Some("openai"),
            Some(0.0),
            Some(ExternalCliStatus::Ready),
            None
        ),
        "✧ Codex is working"
    );
}

#[test]
fn still_shows_startup_messages_when_external_cli_status_is_starting_google_at_0_seconds() {
    assert_eq!(
        working("google", 0.0, Some(ExternalCliStatus::Starting)),
        "Starting Antigravity CLI"
    );
}

#[test]
fn still_shows_still_waiting_when_external_cli_status_is_starting_at_15_seconds_google() {
    assert_eq!(
        working("google", 15.0, Some(ExternalCliStatus::Starting)),
        "Still waiting for Antigravity CLI  00:15"
    );
}

#[test]
fn still_shows_startup_messages_when_external_cli_status_is_idle() {
    assert_eq!(
        working("google", 0.0, Some(ExternalCliStatus::Idle)),
        "Starting Antigravity CLI"
    );
}

#[test]
fn regression_second_prompt_with_ready_provider_never_shows_still_waiting_for_antigravity_cli() {
    let line = status(
        UiState::Thinking { turn_id: 2 },
        "",
        Some("google"),
        Some(20.0),
        Some(ExternalCliStatus::Ready),
        None,
    );
    let lower = line.to_lowercase();
    for startup in [
        "still waiting for antigravity cli",
        "starting antigravity cli",
        "checking antigravity",
    ] {
        assert!(!lower.contains(startup), "{line}");
    }
}

#[test]
fn get_token_bar_display_0_64k_spec_shows_0_used_text_and_64_000_limit_text_not_unknown() {
    let display = get_token_bar_display(0.0, &spec_of(64_000, 64_000, "", None));
    assert!(display.has_known_limit);
    assert_eq!(display.used_text, "0");
    assert_eq!(display.limit_text, "64,000");
    assert_eq!(display.percentage, Some(0.0));
}

#[test]
fn get_token_bar_display_uses_math_floor_1999_over_200000_rounds_down_to_0_percent() {
    let display = get_token_bar_display(1_999.0, &spec_of(200_000, 200_000, "", None));
    assert_eq!(display.percentage, Some(0.0));
}

#[test]
fn get_token_bar_display_unknown_spec_regression_has_known_limit_is_false() {
    assert!(!get_token_bar_display(99_999.0, &pending_spec()).has_known_limit);
}

#[test]
fn get_token_bar_display_with_is_estimated_spec_returns_limit_text_with_tilde_prefix_and_compact_format()
 {
    let display = get_token_bar_display(
        0.0,
        &spec_of(400_000, 400_000, "known-registry", Some(true)),
    );
    assert_eq!(display.limit_text, "~400K");
    assert!(display.is_estimated_limit);
    assert!(display.has_known_limit);
}

#[test]
fn get_token_bar_display_with_is_estimated_spec_still_has_correct_percentage() {
    let display = get_token_bar_display(
        40_000.0,
        &spec_of(400_000, 400_000, "known-registry", Some(true)),
    );
    assert_eq!(display.percentage, Some(10.0));
    assert!(display.has_known_limit);
}

#[test]
fn get_token_bar_display_with_is_estimated_uses_compact_m_suffix_for_1m_context() {
    let display = get_token_bar_display(
        0.0,
        &spec_of(1_048_576, 1_048_576, "known-registry", Some(true)),
    );
    assert_eq!(display.limit_text, "~1.0M");
    assert!(display.is_estimated_limit);
}

#[test]
fn get_token_bar_display_with_is_estimated_false_uses_comma_format_regression_guard() {
    let display = get_token_bar_display(0.0, &spec_of(400_000, 400_000, "", Some(false)));
    assert_eq!(display.limit_text, "400,000");
    assert!(!display.is_estimated_limit);
}

#[test]
fn keeps_the_working_row_alongside_command_suggestions_during_a_run() {
    let layout = layout(100, 30);
    let busy = thinking();
    let plain = measure(layout, &busy, "hello", 5);
    let command = measure(layout, &busy, "/model", 6);
    assert_eq!(
        status(busy, "/model", None, None, None, None),
        "✧ Ubume is working"
    );
    assert_eq!(command, plain + 1);
}

#[test]
fn reports_each_cli_as_waiting_only_until_it_produces_output() {
    for (provider, label, name) in [
        ("openai", "Codex CLI", "Codex"),
        ("anthropic", "Claude Code", "Claude"),
        ("google", "Antigravity CLI", "Google"),
    ] {
        assert_eq!(
            working(provider, 30.0, Some(ExternalCliStatus::Starting)),
            format!("Still waiting for {label}  00:30")
        );
        assert_eq!(
            working(provider, 30.0, Some(ExternalCliStatus::Ready)),
            format!("✧ {name} is working")
        );
    }
}

#[test]
fn stopping_status_stays_truthful_while_a_command_draft_is_present() {
    assert_eq!(
        status(
            UiState::Idle,
            "/model",
            None,
            None,
            None,
            Some(InterruptHint::Stopping)
        ),
        "✧ Stopping · Ctrl+C again to exit"
    );
}

#[test]
fn an_armed_exit_shows_the_confirm_hint_on_the_idle_composer() {
    assert_eq!(
        status(
            UiState::Idle,
            "",
            None,
            None,
            None,
            Some(InterruptHint::ConfirmExit)
        ),
        "Press Ctrl+C again to exit"
    );
}

#[test]
fn an_armed_exit_reserves_the_status_row() {
    let layout = layout(100, 30);
    let idle = UiState::Idle;
    let armed = measure_bottom_composer_rows(&BottomComposerMeasureParams {
        permission_pending: false,
        layout,
        width: layout.cols,
        ui_state: &idle,
        interrupt_hint: Some(InterruptHint::ConfirmExit),
        value: "",
        cursor: 0,
        queue_count: 0,
    });
    assert_eq!(armed, measure(layout, &idle, "", 0) + 1);
}

/// The reference's `composerProps` helper: a 100 by 30 terminal, THINKING, OpenAI starting.
fn composer_props() -> BottomComposerProps {
    let mut props = BottomComposerProps::new(layout(100, 30), thinking());
    props.active_provider_id = "openai".to_string();
    props.external_cli_status = Some(ExternalCliStatus::Starting);
    props
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn draw_in_box(props: &BottomComposerProps, width: usize, cols: usize) -> String {
    let mut state = ComposerState::new(props);
    state.commit(props, 0.0);
    let element = view(props, &state, theme("dark"), 0.0);
    strip_ansi(&render_to_string(
        &BoxNode::new().width(width).child(element).into(),
        cols,
    ))
}

#[test]
fn rendered_composer_rows_fit_the_supplied_width_including_pasted_content_and_cursor() {
    let mut ids = AtomicTokenIds::new(1_765_000_000_000.0);
    let token = ids.create_atomic_content_token("[Pasted Content 22,703 chars]");
    let layout = layout(120, 24);
    let widths = [20, 40, content_width(Some(120)), layout.cols];
    for width in widths {
        let editor_width = get_composer_row_layout(width).editor_width;
        let cases = [
            String::new(),
            "hello".to_string(),
            format!("{token} short"),
            format!("{token} {}", "abcdefghij".repeat(20)),
            "x".repeat(editor_width),
            "字".repeat(editor_width),
            "e\u{301}👩‍💻字".repeat(10),
        ];
        for value in &cases {
            let length = value.encode_utf16().count();
            for cursor in [0, length / 2, length] {
                let mut props = composer_props();
                props.layout = layout;
                props.width = width;
                props.ui_state = UiState::Idle;
                props.value = value.clone();
                props.cursor = cursor;
                let plain = draw_in_box(&props, width, layout.cols);
                let lines: Vec<&str> = plain.split('\n').collect();
                let top = lines
                    .iter()
                    .position(|line| line.starts_with('╭'))
                    .expect("top border");
                let bottom = lines
                    .iter()
                    .enumerate()
                    .position(|(index, line)| index > top && line.starts_with('╰'))
                    .expect("bottom border");
                for line in &lines[top..=bottom] {
                    assert_eq!(text_width(line), width, "{width} {value:?} {cursor} {line}");
                    assert!(
                        line.ends_with('│') || line.ends_with('╮') || line.ends_with('╯'),
                        "right boundary missing: {line}"
                    );
                }
                assert!(lines[top + 1].starts_with("│ ❯ "));
                assert_eq!(
                    bottom - top + 1 + 1,
                    measure_bottom_composer_rows(&props.measure_params()),
                    "measurement must match prompt and metadata rows"
                );
                if !value.is_empty() {
                    let viewport = create_input_viewport(InputViewportParams {
                        text: value,
                        cursor_offset: cursor,
                        width: editor_width,
                        max_visible_rows: 5,
                        scroll_row: None,
                    });
                    let row_index = viewport.cursor_row - viewport.scroll_row;
                    let row = &viewport.visible_rows[row_index];
                    let window = create_input_row_window(
                        &row.text,
                        editor_width,
                        Some(viewport.cursor_column as f64),
                    );
                    let expected: String = format!(
                        "{}{}{}{}",
                        if row_index == 0 { "│ ❯ " } else { "│   " },
                        window.before,
                        window.current,
                        window.after
                    )
                    .chars()
                    .filter(|c| !matches!(*c, '\u{2063}' | '\u{fe00}'..='\u{fe09}'))
                    .collect();
                    assert!(
                        lines[top + 1 + row_index].starts_with(&expected),
                        "{expected:?} vs {:?}",
                        lines[top + 1 + row_index]
                    );
                }
            }
        }
    }
}

/// The application's side of the composer in the resize test: the draft it keeps and the
/// submissions it saw.
struct Editor {
    props: BottomComposerProps,
    state: ComposerState,
    ids: AtomicTokenIds,
    submitted: String,
}

impl Editor {
    fn draw(&mut self, now: f64) {
        for _ in 0..8 {
            if !self.state.commit(&self.props, now) {
                return;
            }
        }
    }

    fn type_text(&mut self, text: &str, now: f64) {
        self.state.on_raw_chunk(text, now);
        let parsed = parse_input(text);
        let props = self.props.clone();
        let requests = self.state.key(
            &props,
            &parsed.input,
            &parsed.key,
            ComposerLive::at(now),
            &mut self.ids,
        );
        for request in requests {
            match request {
                ComposerRequest::ChangeInput { value, cursor } => {
                    self.props.value = value;
                    self.props.cursor = cursor;
                }
                ComposerRequest::Submit => self.submitted = self.props.value.clone(),
                _ => {}
            }
        }
        self.draw(now);
    }
}

#[test]
fn focused_input_retains_pasted_tokens_typed_text_and_submission_through_terminal_resize() {
    let mut ids = AtomicTokenIds::new(1_765_000_000_000.0);
    let token = ids.create_atomic_content_token("[Pasted Content 22,703 chars]");
    let draft = format!("{token} ");
    let mut props = composer_props();
    props.layout = layout(120, 24);
    props.width = 120;
    props.ui_state = UiState::Idle;
    props.value = draft.clone();
    props.cursor = draft.encode_utf16().count();
    let state = ComposerState::new(&props);
    let mut editor = Editor {
        props,
        state,
        ids,
        submitted: String::new(),
    };
    editor.draw(0.0);
    let mut now = 0.0;
    for columns in [120, 40, 20, 80, 120] {
        editor.props.layout = layout(columns, 24);
        editor.props.width = columns;
        editor.draw(now);
        editor.type_text("xyz", now);
        now += 80.0;
        let mut state = editor.state.clone();
        state.commit(&editor.props, now);
        let element = view(&editor.props, &state, theme("dark"), now);
        let plain = strip_ansi(&render_to_string(&element, columns));
        let lines: Vec<&str> = plain.split('\n').collect();
        let top = lines
            .iter()
            .rposition(|line| line.starts_with('╭'))
            .expect("top");
        let bottom = lines
            .iter()
            .enumerate()
            .position(|(index, line)| index > top && line.starts_with('╰'))
            .expect("bottom");
        for line in &lines[top..=bottom] {
            assert_eq!(text_width(line), columns, "{line}");
        }
        assert!(
            editor.props.value.starts_with(&token),
            "display filtering must preserve the token's invisible ID"
        );
        assert!(
            lines[top..bottom].iter().any(|line| line.contains("xyz")),
            "{columns}: {lines:?}"
        );
    }
    assert_eq!(editor.props.value, format!("{token} {}", "xyz".repeat(5)));
    editor.type_text("\r", now);
    assert_eq!(editor.submitted, editor.props.value);
}

#[test]
fn context_footer_is_absent_for_cloud_and_returns_for_local_at_each_width() {
    for width in [40, 60, 80, 100, 120, 160] {
        let mut props = composer_props();
        props.layout = layout(width, 30);
        props.width = width;
        props.ui_state = UiState::Idle;
        props.context_display = Some("1K / 32K".to_string());
        props.footer_model_display = Some("Local / fixture".to_string());
        let frame = |show_context: bool| {
            let mut props = props.clone();
            props.show_context = show_context;
            draw_in_box(&props, width, width)
        };
        assert!(frame(true).contains("Context:"), "{width}");
        let remote = frame(false);
        for absent in ["Context:", "1K / 32K", "Unknown", "N/A"] {
            assert!(!remote.contains(absent), "{width}: {absent}");
        }
        assert!(frame(true).contains("Context:"));
        for line in remote.split('\n') {
            assert!(text_width(line) <= width);
        }
    }
}
