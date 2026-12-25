//! The reference's whole-screen tests (`AppShell.test.tsx`, `AppShellIntegration.test.tsx`,
//! `AppShellResize.test.tsx`), run against the application's own composition: the transcript
//! shell for the main screen and the overlay shell for every other screen, around the real
//! bottom composer. The reference reads the text Ink wrote; here it is what the shell
//! returned, write by write (`Run`).
//!
//! The reference's main-screen tests mount `AppShell` with `screen="main"`, a branch the
//! application never reaches (it mounts `TranscriptShell`). Where an assertion cannot hold in
//! the application's real composition, the test says so and asserts what the reference's own
//! application path (proved cell by cell in `shell_scenes.rs`) does instead.

mod panel_support;
mod shell_support;

use shell_support::*;
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::settings::HeaderConfig;
use ubume_core::session::types::UiState;
use ubume_ui::layout::{advance_terminal_viewport, create_terminal_viewport};

fn thinking() -> UiState {
    UiState::Thinking { turn_id: 1 }
}

fn responding() -> UiState {
    UiState::Responding { turn_id: 1 }
}

const LONG_WORKSPACE: &str = "C:\\Development\\1-JavaScript\\13-Custom CLI";

fn lines_of(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

#[test]
fn does_not_render_passive_update_notice_replaced_by_interactive_prompt() {
    let text = shown(&Scene::new().events(events()).workspace(LONG_WORKSPACE));
    assert!(!text.contains("Update available: Ubume"));
    assert!(!text.contains("is available"));
    assert!(!text.contains("Run: npm install -g @golba98/ubume@latest"));
}

#[test]
fn header_omits_model_context_while_composer_status_row_renders_active_model_and_context() {
    let scene = Scene::new()
        .size(130, 40)
        .workspace("13-Custom-CLI-Normal")
        .composer(ComposerSpec::claude());
    let text = shown(&scene);
    assert!(!followed_by(&text, "Model:", "Claude Code CLI"));
    let lines = lines_of(&text);
    let runtime = "Claude Code CLI / Sonnet 4.6 (Low)";
    let status = lines
        .iter()
        .rposition(|l| l.contains(runtime))
        .expect("status row");
    let prompt = lines[..status]
        .iter()
        .rposition(|l| l.contains('❯') && l.contains("Ask Ubume"))
        .expect("composer prompt should render");
    let chrome = lines[prompt.saturating_sub(2)..].join("\n");
    assert_eq!(
        count(&chrome, "Context:"),
        0,
        "cloud context metadata must be absent"
    );
    assert_eq!(
        count(&chrome, runtime),
        1,
        "runtime metadata renders exactly once"
    );
    assert_eq!(
        status,
        prompt + 2,
        "status row directly follows the input border"
    );
    assert!(lines[status].contains(runtime));
    assert!(!lines[status].contains("Context:"));
}

#[test]
fn bottom_chrome_100x22_renders_runtime_context_once_below_composer() {
    let scene = Scene::new()
        .size(100, 22)
        .workspace("13-Custom-CLI-Normal")
        .composer(ComposerSpec::mini());
    let text = shown(&scene);
    let lines = lines_of(&text);
    assert!(text.contains("██████") || text.contains("UBUME") || text.contains("Ubume"));
    assert!(followed_by(&text, "❯", "Ask Ubume"));
    let runtime = "OpenAI Codex CLI / gpt-5.4-mini";
    let at = lines
        .iter()
        .rposition(|l| l.contains(runtime))
        .expect("runtime metadata");
    let prompt = lines[..at]
        .iter()
        .rposition(|l| l.contains('❯') && l.contains("Ask Ubume"))
        .expect("composer prompt");
    assert_eq!(
        at,
        prompt + 2,
        "runtime sits directly below the input border"
    );
    let chrome = lines[prompt.saturating_sub(2)..].join("\n");
    assert_eq!(count(&chrome, "Context:"), 0);
    assert_eq!(count(&chrome, runtime), 1);
}

#[test]
fn startup_uses_the_large_logo_only_when_the_viewport_height_can_contain_it() {
    let text = shown(&Scene::new().size(120, 30).workspace(LONG_WORKSPACE));
    assert!(text.contains("██████"));
    assert!(text.contains("Ubume v"));
    assert!(has_composer_box(&text));
}

#[test]
fn startup_uses_compact_side_by_side_ascii_header_at_normal_shorter_terminal_width() {
    let text = shown(&Scene::new().size(100, 24).workspace(LONG_WORKSPACE));
    assert!(text.contains("██████"));
    assert!(text.contains("Ubume v"));
    // The reference's application path writes "Workspace: 13-Custom CLI" and "Startup
    // Provider:", not the legacy header's "Workspace: …\13-Custom CLI" (golden: startup 100x24).
    assert!(followed_by(&text, "Workspace:", "13-Custom CLI"));
    assert!(text.contains("Provider: Ubume Core"));
    assert!(followed_by(&text, "gpt-5.4 (medium)", "· Auto"));
    assert!(!text.contains("Model: gpt-5.4"));
    assert!(!text.contains("Reasoning:"));
    assert!(has_composer_box(&text));
}

#[test]
fn startup_micro_mode_keeps_the_live_header_and_composer_visible() {
    let text = shown(&Scene::new().size(39, 13).workspace(LONG_WORKSPACE));
    assert!(text.contains("Ubume"));
    assert!(has_composer_box(&text));
    assert!(!text.contains("██████"));
}

#[test]
fn x80x24_keeps_the_last_timeline_content_visible_above_the_composer() {
    let text = shown(
        &Scene::new()
            .size(80, 24)
            .events(events())
            .composer(ComposerSpec::used()),
    );
    assert!(text.contains("Root cause looks like a layout gutter mismatch"));
    assert!(has_composer_box(&text));
    assert!(!followed_by(&text, "Auto", "gpt-5.4 (medium)"));
}

#[test]
fn larger_terminals_keep_the_composer_metadata_row() {
    let text = shown(
        &Scene::new()
            .size(100, 30)
            .events(events())
            .composer(ComposerSpec::used()),
    );
    assert!(followed_by(&text, "gpt-5.4 (medium)", "· Auto"));
    assert!(text.contains("Dev shell attached"));
    assert!(text.to_lowercase().contains("gpt-5.4"));
}

#[test]
fn cramped_busy_state_uses_the_run_footer_in_app_composition() {
    let text = shown(
        &Scene::new()
            .size(80, 24)
            .events(events())
            .ui(thinking())
            .composer(ComposerSpec::used()),
    );
    assert!(text.to_lowercase().contains("ubume is working"));
    assert!(
        !text.to_lowercase().contains("ubume | gpt-5.4")
            && !followed_by(&text.to_lowercase(), "ubume", "| gpt-5.4")
    );
    assert!(!text.contains("UBUME AGENT"));
}

#[test]
fn cramped_streaming_state_avoids_response_labelled_footer_text() {
    let text = shown(
        &Scene::new()
            .size(80, 24)
            .events(events())
            .ui(responding())
            .composer(ComposerSpec::used()),
    );
    let lower = text.to_lowercase();
    assert!(lower.contains("ubume is working"));
    assert!(!lower.contains("ubume is streaming"));
    assert!(!lower.contains("streaming response"));
}

#[test]
fn non_main_screens_center_the_active_panel_and_keep_the_composer_visible() {
    let scene = Scene::new()
        .size(100, 30)
        .events(events())
        .workspace(LONG_WORKSPACE)
        .overlay("theme-picker", &["Theme panel"]);
    let text = shown(&scene);
    assert!(text.contains("Theme panel"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn overlay_panels_100x22_prioritize_visible_options_over_the_large_startup_logo() {
    let scene = Scene::new()
        .size(100, 22)
        .events(events())
        .workspace(LONG_WORKSPACE)
        .startup_header()
        .overlay(
            "theme-picker",
            &[
                "Midnight Purple",
                "Codex the Black",
                "Dracula Night",
                "Deep Oceanic",
            ],
        );
    let text = shown(&scene);
    assert!(text.contains("Ubume v"));
    assert!(!text.contains("██████"));
    for option in [
        "Midnight Purple",
        "Codex the Black",
        "Dracula Night",
        "Deep Oceanic",
    ] {
        assert!(text.contains(option), "{option}");
    }
    assert!(text.contains("Ask Ubume"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn non_main_panel_content_updates_while_the_active_screen_is_unchanged() {
    let mut run = Run::new();
    let base = Scene::new().size(100, 30).events(events());
    run.show(
        &base
            .clone()
            .overlay("model-picker", &["Loading model list"]),
    );
    run.show(&base.overlay("model-picker", &["Interactive model list"]));
    assert!(run.output.contains("Loading model list"));
    assert!(run.output.contains("Interactive model list"));
    assert!(run.live.join("\n").contains("Interactive model list"));
}

#[test]
fn model_picker_renders_as_a_compact_command_panel_with_composer() {
    let scene = Scene::new()
        .size(120, 30)
        .events(events())
        .workspace(LONG_WORKSPACE)
        .overlay("model-picker", &["Select model command panel"]);
    let text = shown(&scene);
    assert!(text.contains("Select model command panel"));
    assert!(text.contains("Ubume v"));
    assert!(text.contains("gpt-5.4 (medium)"));
}

#[test]
fn main_screen_keeps_the_transcript_visible_while_showing_the_plan_action_picker() {
    let mut run = Run::new();
    run.show(
        &Scene::new()
            .size(100, 30)
            .events(events())
            .workspace(LONG_WORKSPACE)
            .composer(ComposerSpec::plan_picker()),
    );
    let frame = compact(&run.screen());
    assert!(frame.contains("Reproducetheresizeflickerandfixit."));
    assert!(frame.contains("Rootcauselookslikealayoutguttermismatchduringresize."));
    assert!(frame.contains("Planready"));
    assert!(frame.contains("[I]ImplementinAuto"));
    assert!(frame.contains("[R]Redoplan"));
    assert!(!frame.contains("╭──Planready"));
    assert!(!frame.contains("Requestchanges"));
    assert!(!frame.contains("Addconstraints"));
}

#[test]
fn memoized_composer_re_renders_when_only_the_terminal_height_changes() {
    for rows in [30, 24] {
        let text = shown(&Scene::new().size(100, rows).composer(ComposerSpec::used()));
        assert!(
            followed_by(&text, "gpt-5.4 (medium)", "· Auto"),
            "{rows} rows"
        );
    }
}

#[test]
fn terminal_viewport_ignores_invalid_restore_sizes_and_bumps_layout_epoch_on_recovery() {
    // The reference's hook debounces with timers; the state machine under it is the function.
    let start = create_terminal_viewport(Some(120), Some(40), None, false);
    let probe = |v: &ubume_ui::layout::TerminalViewport| {
        format!(
            "stable:{}x{} raw:{}x{} unstable:{} epoch:{}",
            v.cols,
            v.rows,
            v.raw_cols.unwrap_or(0),
            v.raw_rows.unwrap_or(0),
            v.unstable,
            v.layout_epoch
        )
    };
    assert_eq!(
        probe(&start),
        "stable:120x40 raw:120x40 unstable:false epoch:0"
    );
    let invalid = advance_terminal_viewport(&start, Some(0), Some(0), false);
    assert_eq!(
        probe(&invalid),
        "stable:120x40 raw:0x0 unstable:true epoch:0"
    );
    let recovered = advance_terminal_viewport(&invalid, Some(120), Some(40), false);
    assert_eq!(
        probe(&recovered),
        "stable:120x40 raw:120x40 unstable:false epoch:1"
    );
}

#[test]
fn startup_metadata_stacks_workspace_between_version_and_auth_in_the_right_block() {
    use ubume_core::config::settings::StartupLogoStyle;
    use ubume_ui::layout::StartupHeaderMode;
    use ubume_ui::timeline::timeline_items::{IntroItemParams, build_intro_render_item};
    use ubume_ui::timeline::timeline_measure::{
        SnapshotItem, TimelineBuildOptions, TimelineMeasureCaches, build_timeline_snapshot,
    };
    let env = ubume_core::env::Env::new(ubume_core::env::Platform::Linux);
    let layout = create_terminal_viewport(Some(120), Some(40), None, false);
    let item = build_intro_render_item(
        IntroItemParams {
            auth_state: CodexAuthState::Checking,
            workspace_label: "Ubume".into(),
            layout: layout.layout(),
            startup_header_mode: None::<StartupHeaderMode>,
            provider_label: None,
            model_label: None,
            middle_line: None,
            startup_model_label: ubume_json::Tri::Absent,
            usage_label: ubume_json::Tri::Absent,
            workspace_path: Some("C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal".into()),
            logo_style: None::<StartupLogoStyle>,
            logo_size: ubume_json::Tri::Absent,
            header_layout: None,
        },
        &env,
    );
    let mut caches = TimelineMeasureCaches::new();
    let snapshot = build_timeline_snapshot(
        &[SnapshotItem::Intro(&item)],
        &TimelineBuildOptions {
            total_width: layout.cols - 1,
            verbose_mode: false,
            debug_label: Some("static-intro"),
            workspace_root: None,
        },
        &mut caches,
        &env,
    )
    .expect("snapshot");
    let rows: Vec<String> = snapshot
        .rows
        .iter()
        .map(|r| r.spans.iter().map(|s| s.text.as_str()).collect::<String>())
        .collect();
    let version = rows
        .iter()
        .position(|r| r.contains("Ubume v"))
        .expect("version row");
    let auth = rows
        .iter()
        .position(|r| r.contains("Auth: Checking"))
        .expect("auth row");
    let workspace = rows
        .iter()
        .position(|r| r.contains("Workspace: Ubume"))
        .expect("workspace row");
    assert_eq!(workspace, version + 1, "workspace directly below version");
    assert_eq!(auth, workspace + 1, "auth directly below workspace");
    assert!(!rows[workspace + 1..].join("\n").contains("Workspace:"));
}

#[test]
fn header_renders_before_committed_prompt_and_assistant_transcript_content() {
    let text = shown(&Scene::new().events(events()));
    assert_header_before(&text, "Reproduce the resize flicker and fix it.");
    assert_header_before(&text, "Root cause looks like a layout gutter mismatch");
}

#[test]
fn header_renders_before_command_output_and_system_notices() {
    let notices = vec![
        shell_event(),
        system_event(21, "Model settings updated", "model notice marker"),
        system_event(22, "Settings", "Workspace display set to Name (name)."),
    ];
    let text = shown(&Scene::new().events(notices));
    assert_header_before(&text, "command output marker");
    assert_header_before(&text, "Model settings updated");
    assert_header_before(&text, "Workspace display set to Name");
}

#[test]
fn settings_panel_renders_below_the_header() {
    let mut run = Run::new();
    run.show(&Scene::new().events(events()));
    run.show(
        &Scene::new()
            .events(events())
            .overlay("settings-panel", &["Settings panel marker"]),
    );
    assert_header_before(&run.output, "Settings panel marker");
    let overlay = run.live.join("\n");
    assert_header_before(&overlay, "Settings panel marker");
}

#[test]
fn header_remains_topmost_after_multiple_prompt_and_response_cycles() {
    let mut all = events();
    all.extend(second_turn());
    let mut run = Run::new();
    run.show(&Scene::new().events(all));
    assert_header_before(&run.output, "Second prompt marker");
    assert_header_before(&run.output, "Second assistant response marker");
    assert_eq!(
        max_per_write(&run.writes, logo_runs),
        1,
        "each frame has one header"
    );
    assert_eq!(
        max_per_write(&run.writes, metadata_count),
        1,
        "each frame has one metadata block"
    );
}

#[test]
fn header_is_not_duplicated_by_provider_migration_and_route_switch_transcript_events() {
    let routed = vec![
        system_event(
            50,
            "Provider migrated",
            "Antigravity provider is no longer supported. Reverted to OpenAI.",
        ),
        system_event(
            51,
            "Provider route active",
            "Google is active via gemini-cli-auth: gemini-3-flash-preview.",
        ),
    ];
    let mut run = Run::new();
    run.show(&Scene::new().events(routed));
    assert!(run.output.contains("Provider migrated"));
    assert!(run.output.contains("Provider route active"));
    assert_eq!(
        max_per_write(&run.writes, logo_runs),
        1,
        "route events add no banner"
    );
    assert_eq!(
        max_per_write(&run.writes, metadata_count),
        1,
        "route events do not duplicate metadata"
    );
}

#[test]
fn project_instructions_render_with_breathing_room_below_the_live_header() {
    let notice = vec![system_event(
        60,
        "Project instructions",
        "Loaded C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal\\AGENTS.md.",
    )];
    let mut run = Run::new();
    run.show(&Scene::new().events(notice));
    let rows = lines_of(&run.output);
    let last_logo = rows
        .iter()
        .rposition(|r| is_artwork(r))
        .expect("logo should render");
    let project = rows
        .iter()
        .position(|r| r.contains("Project instructions"))
        .expect("notice");
    assert!(
        project > last_logo + 1,
        "the notice must not touch the logo block"
    );
    assert_header_before(&run.output, "Project instructions");
    assert_eq!(max_per_write(&run.writes, logo_runs), 1);
}

#[test]
fn live_header_remains_visible_when_transitioning_from_startup_frame_to_first_prompt() {
    let mut run = Run::new();
    run.show(&Scene::new());
    let mark = run.show(&Scene::new().events(events()));
    // The application writes the header into scrollback once, at the start; the first prompt
    // adds the transcript below it and does not write it again (golden: first prompt).
    let after = run.since(mark).to_string();
    assert!(after.contains("Reproduce the resize flicker and fix it."));
    assert!(after.contains("Root cause looks like a layout gutter mismatch"));
    assert_eq!(logo_runs(&after), 0);
    let screen = run.screen();
    assert!(screen.contains("██████"));
    assert!(screen.contains("Ubume v"));
    assert!(screen.contains("Workspace: Test"));
    assert_eq!(count(&screen, "Ubume v"), 1);
    assert_header_before(&screen, "Reproduce the resize flicker and fix it.");
    assert_header_before(&screen, "Root cause looks like a layout gutter mismatch");
}

#[test]
fn workspace_label_updates_on_cold_start_without_remounting_the_app_shell() {
    let mut run = Run::new();
    run.show(&Scene::new().workspace("C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal"));
    run.show(&Scene::new().workspace("Ubume"));
    // With the classic banner the header is scrollback and is not rewritten for a new label
    // (golden: workspace label update); nothing else opens and the logo stays bounded.
    assert!(!run.output.contains("Settings"));
    assert!(logo_runs(&run.output) <= 4, "label changes stay bounded");
    assert_eq!(count(&run.screen(), "Ubume v"), 1);
}

#[test]
fn post_clear_empty_native_frame_renders_the_live_header_and_empty_composer() {
    let text = shown(&Scene::new().cleared(1));
    assert!(text.contains("██████"));
    assert!(text.contains("Ubume v"));
    assert!(has_composer_box(&text));
    assert!(!text.contains("Reproduce the resize flicker and fix it."));
}

#[test]
fn clear_transition_physically_reprints_the_intro_after_previous_transcript_output() {
    let mut run = Run::new();
    run.show(&Scene::new().events(events()));
    let mark = run.show(&Scene::new().cleared(1));
    let after = run.since(mark).to_string();
    assert!(after.contains("Ubume v"));
    assert!(has_composer_box(&after));
    assert!(!after.contains("Reproduce the resize flicker and fix it."));
    assert!(!after.contains("Root cause looks like a layout gutter mismatch"));
}

#[test]
fn live_header_remains_visible_when_panel_opens_and_then_closes() {
    let mut run = Run::new();
    run.show(&Scene::new().events(events()));
    run.show(&Scene::new().events(events()).overlay("model-picker", &[]));
    run.show(&Scene::new().events(events()));
    // After the close the header is in scrollback, still on screen, once.
    let screen = run.screen();
    assert!(screen.contains("██████"));
    assert!(screen.contains("Ubume v"));
    assert_eq!(count(&screen, "Ubume v"), 1);
    assert!(
        run.output
            .contains("Reproduce the resize flicker and fix it.")
    );
}

#[test]
fn startup_header_remains_bounded_after_a_terminal_resize_on_the_startup_frame() {
    let mut run = Run::new();
    run.show(&Scene::new());
    run.show(&Scene::new().size(140, 45));
    assert!(
        logo_runs(&run.output) <= 4,
        "resize must not replay the startup logo without bound"
    );
}

#[test]
fn live_header_updates_auth_state_during_startup_without_transcript_output() {
    let config = HeaderConfig {
        show_auth_status: true,
        ..HeaderConfig::default()
    };
    let mut run = Run::new();
    run.show(&Scene::new().auth(CodexAuthState::Checking).header(config));
    run.show(
        &Scene::new()
            .auth(CodexAuthState::Authenticated)
            .header(config),
    );
    assert!(run.output.contains("██████"));
    // The classic banner carries no auth line in the application path (golden: auth resolves);
    // the overlay shell does, with the setting on.
    let overlay = shown(
        &Scene::new()
            .auth(CodexAuthState::Authenticated)
            .header(config)
            .overlay("settings-panel", &["x"]),
    );
    assert!(overlay.contains("Auth: Authenticated"), "{overlay}");
    assert!(!run.output.contains("Settings"));
}

#[test]
fn cold_start_stability_opening_and_closing_model_picker_does_not_expand_ui() {
    let mut run = Run::new();
    run.show(&Scene::new());
    run.show(&Scene::new().overlay("model-picker", &[]));
    run.show(&Scene::new());
    assert!(run.output.contains("Ubume v"));
    let screen_rows = run
        .screen()
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .count();
    assert!(
        screen_rows < 40,
        "the screen stays bounded on cold start: {screen_rows}"
    );
    let written = run
        .output
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .count();
    assert!(
        written < 40,
        "output stays bounded on cold start: {written}"
    );
}

#[test]
fn cold_start_stability_opening_and_closing_provider_picker_does_not_duplicate_header() {
    let mut run = Run::new();
    run.show(&Scene::new());
    run.show(&Scene::new().overlay("provider-picker", &["Provider Picker"]));
    let mark = run.show(&Scene::new());
    let after = run.since(mark).to_string();
    // The close frame is the composer alone; the header is scrollback above it, once.
    assert!(has_composer_box(&after));
    assert_eq!(logo_runs(&after), 0);
    assert_eq!(metadata_count(&after), 0);
    let screen = run.screen();
    assert_eq!(logo_runs(&screen), 1, "one logo on screen");
    assert_eq!(metadata_count(&screen), 1, "one metadata block on screen");
    assert!(screen.contains("██████"));
}

#[test]
fn cold_start_stability_system_events_do_not_break_the_startup_frame() {
    let text = shown(&Scene::new().events(vec![system_event(
        100,
        "Model updated",
        "Switching to gpt-4",
    )]));
    assert!(text.contains("██████"));
    assert!(text.contains("Model updated"));
    let lines = text.split('\n').filter(|l| !l.trim().is_empty()).count();
    assert!(
        lines < 25,
        "output stays capped with system events: {lines}"
    );
}

#[test]
fn cold_start_stability_panel_height_is_bounded_on_cold_start() {
    let scene = Scene::new().overlay("model-picker", &["Transient Picker"]);
    let text = shown(&scene);
    assert!(text.contains("Transient Picker"));
    let after = &text[text.rfind("Transient Picker").unwrap_or(0)..];
    assert!(
        after.split('\n').count() <= scene.rows,
        "panel height is bounded"
    );
}

#[test]
fn overlay_only_shells_never_measure_hidden_history() {
    // The reference counts reads of the history fields while an overlay is open. The overlay
    // shell takes no events at all, so the half that can be checked here is that every size the
    // reference visits draws a complete shell, and that the hidden transcript gives the same
    // history back on return.
    let mut run = Run::new();
    run.show(&Scene::new().size(100, 22).events(events()));
    for (cols, rows) in [(160, 40), (60, 20), (100, 22)] {
        let before = run.output.len();
        run.show(
            &Scene::new()
                .size(cols, rows)
                .events(events())
                .overlay("resume-picker", &["Resume fixture"]),
        );
        let text = run.since(before);
        assert!(text.contains("Resume fixture"), "{cols}x{rows}");
        assert!(text.contains("Ask Ubume"), "{cols}x{rows}");
        assert!(
            !text.contains("HISTORY") && !text.contains("Root cause"),
            "{cols}x{rows}"
        );
    }
    run.show(&Scene::new().size(100, 22).events(events()));
    assert!(
        run.screen()
            .contains("Root cause looks like a layout gutter mismatch")
    );
}
