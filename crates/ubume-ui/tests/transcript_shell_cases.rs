//! The reference's `TranscriptShell.test.tsx`, run against the main screen state with the
//! stand-in application loop. The reference reads the text Ink wrote; here the text is what
//! the state returned: the rows written into scrollback plus the live rows of each frame.

mod transcript_support;

use serde_json::{Value, json};
use transcript_support::{Owned, Played, Player, decode_event};
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::Platform;
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_layout::TextNode;
use ubume_ui::render::logo_variants::{LOGO_COMPACT, LOGO_LARGE};
use ubume_ui::render::wordmark_art::{MAX_WORDMARK_ROWS, WORDMARK_ROWS, wordmark_art};
use ubume_ui::timeline::transcript_shell::CRAMPED_MESSAGE;

fn runtime() -> Value {
    serde_json::to_value(resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .expect("runtime")
}

fn event(value: Value) -> TimelineEvent {
    decode_event(&value, &runtime())
}

fn system(id: i64, title: &str, content: &str) -> TimelineEvent {
    event(json!({"id": id, "type": "system", "createdAt": id, "title": title, "content": content}))
}

fn system_event(id: i64, content: &str) -> TimelineEvent {
    system(id, &format!("System {id}"), content)
}

fn launch(id: i64) -> TimelineEvent {
    system(
        id,
        "Launch mode",
        "Ready. Type a prompt, run !shell, or use /command.\nTip: /workspace relaunch <path>",
    )
}

fn migration(id: i64) -> TimelineEvent {
    system(
        id,
        "Provider migrated",
        "Antigravity provider is no longer supported. Reverted to Local.",
    )
}

fn user(turn: i64, prompt: &str) -> TimelineEvent {
    event(
        json!({"id": turn * 10, "type": "user", "createdAt": turn, "prompt": prompt, "turnId": turn}),
    )
}

fn run_json(turn: i64, prompt: &str) -> Value {
    json!({
        "id": turn * 10 + 1, "type": "run", "createdAt": turn, "startedAt": turn, "durationMs": null,
        "backendId": "codex-subprocess", "backendLabel": "Ubume", "prompt": prompt,
        "progressEntries": [], "status": "running", "summary": "thinking...", "truncatedOutput": false,
        "toolActivities": [], "activity": [], "touchedFileCount": 0, "errorMessage": null, "turnId": turn,
        "streamItems": [], "responseSegments": [], "lastStreamSeq": 0, "activeResponseSegmentId": null,
    })
}

fn running_run(turn: i64, prompt: &str) -> TimelineEvent {
    event(run_json(turn, prompt))
}

fn streaming_run_json(turn: i64, prompt: &str, tools: usize, tail: &str, status: &str) -> Value {
    let mut run = run_json(turn, prompt);
    let activities: Vec<Value> = (0..tools)
        .map(|i| {
            json!({
                "id": format!("tool-{i}"), "command": format!("cat file-{i:03}.txt"),
                "status": "completed", "startedAt": turn + i as i64,
                "completedAt": turn + i as i64 + 1, "streamSeq": i + 1,
            })
        })
        .collect();
    let mut items: Vec<Value> = (0..tools)
        .map(|i| json!({"streamSeq": i + 1, "kind": "action", "refId": format!("tool-{i}")}))
        .collect();
    let seq = tools + 1;
    items.push(json!({"streamSeq": seq, "kind": "response", "refId": "response-101-tail"}));
    let done = status == "completed";
    run["toolActivities"] = Value::Array(activities);
    run["responseSegments"] = json!([{
        "id": "response-101-tail", "streamSeq": seq, "chunks": [tail],
        "status": if done { "completed" } else { "active" }, "startedAt": turn,
    }]);
    run["streamItems"] = Value::Array(items);
    run["lastStreamSeq"] = json!(seq);
    run["activeResponseSegmentId"] = if done {
        Value::Null
    } else {
        json!("response-101-tail")
    };
    if done {
        run["status"] = json!("completed");
        run["durationMs"] = json!(10);
    }
    run
}

fn streaming_run(turn: i64, prompt: &str, tools: usize, tail: &str) -> TimelineEvent {
    event(streaming_run_json(turn, prompt, tools, tail, "running"))
}

fn finalized_turn(turn: i64) -> Vec<TimelineEvent> {
    let mut run = run_json(turn, &format!("task {turn}"));
    run["status"] = json!("completed");
    run["durationMs"] = json!(5);
    run["summary"] = json!("completed");
    run["responseSegments"] = json!([{
        "id": format!("response-{turn}"), "streamSeq": 1, "chunks": [format!("answer {turn}")],
        "status": "completed", "startedAt": turn,
    }]);
    run["streamItems"] =
        json!([{"streamSeq": 1, "kind": "response", "refId": format!("response-{turn}")}]);
    run["lastStreamSeq"] = json!(1);
    vec![user(turn, &format!("task {turn}")), event(run)]
}

fn summary() -> RuntimeSummary {
    RuntimeSummary {
        provider_label: "Local".into(),
        model: "gpt-5.4".into(),
        model_label: Some("qwen/qwen3.6-35b-a3b".into()),
        reasoning_label: "High".into(),
        context_label: Some("115 / 262K".into()),
        mode_label: "Full Auto".into(),
        sandbox_label: "Workspace Write".into(),
        approval_label: "Never".into(),
        network_label: "Enabled".into(),
        writable_roots_label: "none".into(),
    }
}

/// Props like the reference's `transcriptNode` defaults: purple theme, 120x30, the composer a
/// one-row text that claims five rows.
fn base(static_events: Vec<TimelineEvent>, cols: usize, rows: usize) -> Owned {
    Owned {
        cols,
        rows,
        composer: Some(TextNode::new("LIVE PROMPT").into()),
        composer_rows: 5,
        notice: None,
        logo_style: StartupLogoStyle::Normal,
        middle_line: StartupHeaderMiddleLine::Provider,
        usage_label: None,
        model_label: None,
        summary: Some(summary()),
        theme: "purple".into(),
        startup_animation: false,
        visible: true,
        clear_count: 0,
        repaint_generation: 0,
        verbose: false,
        workspace_root: Some("/workspace/ubume".into()),
        workspace_label: "/workspace/ubume".into(),
        static_events,
        active_events: Vec::new(),
        ui: UiState::Idle,
    }
}

fn set_prompt(owned: &mut Owned, prompt: &str) {
    owned.composer = Some(TextNode::new(prompt).into());
}

fn style(name: &str) -> StartupLogoStyle {
    StartupLogoStyle::from_id(name).expect("logo style")
}

/// The shell with the text it has written so far.
struct Harness {
    player: Player,
    owned: Owned,
    /// Every frame's scrollback rows and live rows, in order.
    output: String,
    /// The live rows of the latest frame.
    frame: Vec<String>,
    frame_widths: Vec<usize>,
    reset_seen: bool,
}

impl Harness {
    fn new(owned: Owned) -> Harness {
        let mut harness = Harness {
            player: Player::new(),
            owned,
            output: String::new(),
            frame: Vec::new(),
            frame_widths: Vec::new(),
            reset_seen: false,
        };
        let played = harness.player.play(&harness.owned);
        harness.absorb(played);
        harness
    }

    fn absorb(&mut self, played: Vec<Played>) {
        for played in played {
            for line in &played.written {
                self.output.push_str(&line.text());
                self.output.push('\n');
            }
            self.frame = played.frame.live.iter().map(|line| line.text()).collect();
            self.frame_widths = played.frame.live.iter().map(|line| line.width()).collect();
            for line in &self.frame {
                self.output.push_str(line);
                self.output.push('\n');
            }
            if played.frame.history_reset {
                self.reset_seen = true;
            }
        }
    }

    /// Changes the props and runs the shell to rest.
    fn apply(&mut self, change: impl FnOnce(&mut Owned)) {
        change(&mut self.owned);
        let played = self.player.play(&self.owned);
        self.absorb(played);
    }

    fn mark(&self) -> usize {
        self.output.len()
    }

    fn since(&self, mark: usize) -> &str {
        &self.output[mark..]
    }

    fn frame_text(&self) -> String {
        self.frame.join("\n")
    }
}

fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

fn first_line_index(text: &str, needle: &str) -> Option<usize> {
    text.split('\n').position(|line| line.contains(needle))
}

fn assert_full_large_logo(text: &str) {
    for line in LOGO_LARGE {
        assert!(
            text.contains(line.trim()),
            "expected full large logo row: {line}"
        );
    }
}

fn brand_tier(text: &str) -> &'static str {
    for rows in WORDMARK_ROWS..=MAX_WORDMARK_ROWS {
        let art = wordmark_art(rows as f64).expect("wordmark");
        if art.iter().all(|line| text.contains(line.trim())) {
            return if rows >= 6 { "large" } else { "compact" };
        }
    }
    if text.contains(LOGO_LARGE[0].trim()) {
        "large"
    } else if text.contains(LOGO_COMPACT[0]) {
        "compact"
    } else if text.contains("UBUME") || text.contains("Ubume v") {
        "wordmark"
    } else {
        "none"
    }
}

#[test]
fn renders_theme_feedback_without_adding_transcript_events() {
    let mut harness = Harness::new(base(Vec::new(), 100, 22));
    harness.apply(|owned| owned.notice = Some("Theme switched to Monochrome.".into()));
    assert!(harness.output.contains("Theme switched to Monochrome."));
    assert!(harness.owned.static_events.is_empty());
}

#[test]
fn keeps_the_intro_present_across_prompt_rerenders() {
    let events = vec![launch(1), system_event(2, "initial history line")];
    let mut harness = Harness::new(base(events, 120, 30));
    harness.apply(|owned| set_prompt(owned, "UPDATED LIVE PROMPT"));
    assert!(count(&harness.output, "Ubume v") >= 1);
    assert!(count(&harness.output, "Provider: Local") >= 1);
    assert!(harness.output.contains("UPDATED LIVE PROMPT"));
}

#[test]
fn rendering_identical_props_again_keeps_a_single_intro() {
    // The reference drops Ink's frame cache between the renders; the main screen has no frame
    // cache, so this checks the part that matters: the same props never write history twice.
    let events = vec![launch(1), system_event(2, "initial history line")];
    let mut harness = Harness::new(base(events, 120, 30));
    assert_eq!(count(&harness.output, "Ubume v"), 1);
    assert_eq!(count(&harness.output, "Launch mode"), 1);
    harness.apply(|_| {});
    assert_eq!(
        count(&harness.output, "Ubume v"),
        1,
        "no duplicated committed history"
    );
    assert_eq!(count(&harness.output, "Launch mode"), 1);
    assert!(harness.output.contains("LIVE PROMPT"));
}

#[test]
fn clear_count_change_remounts_and_repaints_fresh_static_content() {
    let mut harness = Harness::new(base(vec![launch(1)], 120, 30));
    assert_eq!(count(&harness.output, "Ubume v"), 1);
    harness.apply(|owned| owned.clear_count = 1);
    assert_eq!(
        count(&harness.output, "Ubume v"),
        2,
        "a fresh static mount after the clear"
    );
    assert!(harness.reset_seen);
}

#[test]
fn fresh_launch_renders_the_banner_before_launch_mode() {
    let harness = Harness::new(base(vec![launch(1)], 120, 30));
    let text = &harness.output;
    assert_full_large_logo(text);
    assert!(text.contains("██████"));
    assert!(text.contains("Ubume v"));
    assert!(text.contains("Workspace: ubume"));
    assert!(text.contains("Provider: Local"));
    assert!(text.find("██████") < text.find("Launch mode"));
    assert_eq!(count(text, "Ubume v"), 1);
    assert_eq!(count(text, "Launch mode"), 1);
}

#[test]
fn fresh_launch_with_provider_migration_keeps_one_logo_composer_and_footer() {
    let mut owned = base(vec![launch(1), migration(2)], 120, 30);
    set_prompt(
        &mut owned,
        "│ ❯\nLocal / qwen/qwen3.6-35b-a3b (High)\nContext: 115 / 262K",
    );
    let harness = Harness::new(owned);
    let text = &harness.output;
    assert_full_large_logo(text);
    assert_eq!(count(text, "Provider migrated"), 1);
    assert_eq!(count(text, "Launch mode"), 1);
    assert_eq!(count(text, "│ ❯"), 1, "no second composer prompt");
    assert_eq!(count(text, "Context:"), 1, "no second runtime footer");
    assert!(text.find("██████") < text.find("Launch mode"));
    assert!(text.find("Launch mode") < text.find("Provider migrated"));
    assert!(text.find("Provider migrated") < text.find("│ ❯"));
}

#[test]
fn fresh_launch_reserves_top_space_so_the_large_logo_is_not_clipped() {
    let harness = Harness::new(base(vec![launch(1)], 120, 30));
    assert_full_large_logo(&harness.output);
    let first = first_line_index(&harness.output, LOGO_LARGE[0].trim()).expect("logo row");
    assert!(
        first > 0,
        "the large logo must not start on the first terminal row"
    );
}

#[test]
fn first_submitted_prompt_remains_visible() {
    let mut harness = Harness::new(base(vec![launch(1)], 120, 30));
    harness.apply(|owned| {
        owned.active_events = vec![user(10, "hi"), running_run(10, "hi")];
        owned.ui = UiState::Thinking { turn_id: 10 };
        set_prompt(owned, "BOTTOM COMPOSER AFTER SUBMIT");
    });
    let text = &harness.output;
    assert_full_large_logo(text);
    assert!(count(text, "Ubume v") >= 1);
    assert_eq!(count(text, "Launch mode"), 1);
    assert!(text.find("Launch mode") < text.rfind("PROMPT"));
    assert!(text.rfind("PROMPT") < text.rfind("hi"));
    assert!(text.rfind("hi") < text.rfind("BOTTOM COMPOSER AFTER SUBMIT"));
}

#[test]
fn reflows_the_running_turn_when_the_terminal_becomes_wider() {
    let prompt = "Update the README structure so every section is easier to read and then update the existing pull request";
    let active = || vec![user(10, prompt), running_run(10, prompt)];
    let mut owned = base(vec![launch(1)], 60, 30);
    owned.active_events = active();
    owned.ui = UiState::Thinking { turn_id: 10 };
    let mut harness = Harness::new(owned);
    assert!(!harness.output.contains(prompt), "wrapped at 60 columns");

    let mark = harness.mark();
    harness.apply(|owned| owned.cols = 140);
    let wide = harness.since(mark);
    assert!(wide.contains(prompt));
    assert_eq!(count(wide, prompt), 1);
}

#[test]
fn commits_complete_history_without_clearing() {
    let mut events = vec![launch(90)];
    events.extend((0..30).map(|i| system_event(i + 100, &format!("history line {i}"))));
    let harness = Harness::new(base(events, 120, 30));
    let text = &harness.output;
    assert!(text.contains("history line 0"));
    assert!(text.contains("history line 29"));
    assert!(text.rfind("LIVE PROMPT") > text.rfind("history line 29"));
    assert_eq!(
        harness.player.state.last_frame().map(|f| f.generation),
        Some(1)
    );
}

#[test]
fn tail_windows_a_long_streaming_turn() {
    let prompt = "read every file and summarize";
    let rows = 14;
    let mut owned = base(vec![launch(1)], 100, rows);
    owned.active_events = vec![
        user(10, prompt),
        streaming_run(10, prompt, 30, "Summary so far"),
    ];
    owned.ui = UiState::Responding { turn_id: 10 };
    let mut harness = Harness::new(owned);
    let generation = harness.player.state.last_frame().map(|f| f.generation);
    harness.reset_seen = false;
    for (tools, tail) in [(40, "Summary so far, more"), (50, "Summary complete")] {
        harness.apply(|owned| {
            owned.active_events = vec![user(10, prompt), streaming_run(10, prompt, tools, tail)];
        });
    }
    assert!(
        !harness.reset_seen,
        "streaming frames must never clear the terminal"
    );
    assert_eq!(
        harness.player.state.last_frame().map(|f| f.generation),
        generation
    );
    let last = harness.frame_text();
    assert!(last.contains("Summary complete"));
    assert!(last.contains("file-049.txt"));
    assert!(
        !last.contains("file-000.txt"),
        "the head of the live turn is windowed away"
    );
    assert!(
        harness.frame.len() < rows,
        "live frame has {} lines",
        harness.frame.len()
    );

    let before_finalize = harness.mark();
    harness.apply(|owned| {
        owned.static_events = vec![
            launch(1),
            user(10, prompt),
            event(streaming_run_json(
                10,
                prompt,
                50,
                "Summary complete",
                "completed",
            )),
        ];
        owned.active_events = Vec::new();
        owned.ui = UiState::Idle;
    });
    assert!(
        !harness.reset_seen,
        "finalize must append to scrollback without clearing"
    );
    let finalized = harness.since(before_finalize);
    assert!(
        finalized.contains("file-000.txt"),
        "finalize commits the whole turn"
    );
    assert!(finalized.contains("Summary complete"));
}

#[test]
fn a_new_composer_does_not_rebuild_finalized_turns() {
    let mut events = vec![launch(1)];
    events.extend((1..=20).flat_map(finalized_turn));
    let mut harness = Harness::new(base(events, 120, 40));
    let builds = |harness: &Harness| {
        harness
            .player
            .state
            .static_cache()
            .map(|cache| cache.turn_builds())
            .unwrap_or(0)
    };
    let before = builds(&harness);
    harness.apply(|owned| set_prompt(owned, "UPDATED PROMPT"));
    assert_eq!(
        builds(&harness),
        before,
        "a keystroke-equivalent rerender must not rebuild turns"
    );
    assert!(harness.output.contains("UPDATED PROMPT"));

    // A streaming turn is measured as live rows; the finalized turns stay cached.
    harness.apply(|owned| {
        owned.active_events = vec![user(99, "live task"), running_run(99, "live task")];
        owned.ui = UiState::Thinking { turn_id: 99 };
    });
    assert!(
        builds(&harness) <= before + 1,
        "at most the running turn is built by the cache"
    );
}

#[test]
fn hides_the_transcript_during_overlay_mode_and_restores_it() {
    let initial = vec![launch(199), system_event(200, "visible history")];
    let mut hidden = initial.clone();
    hidden.push(system_event(201, "queued while overlay is visible"));
    let mut harness = Harness::new(base(initial.clone(), 120, 30));
    harness.apply(|owned| {
        owned.visible = false;
        set_prompt(owned, "HIDDEN PROMPT");
    });
    assert!(!harness.output.contains("HIDDEN PROMPT"));
    harness.apply(|owned| {
        owned.static_events = hidden.clone();
        set_prompt(owned, "STILL HIDDEN");
    });
    assert!(!harness.output.contains("queued while overlay is visible"));
    harness.apply(|owned| {
        owned.visible = true;
        set_prompt(owned, "RESTORED PROMPT");
    });
    assert_eq!(count(&harness.output, "Ubume v"), 1);
    assert!(harness.output.contains("queued while overlay is visible"));
    assert!(harness.output.contains("RESTORED PROMPT"));
}

#[test]
fn clear_rerender_shows_a_fresh_banner_once_without_stale_messages() {
    let before = vec![launch(300), system_event(301, "old message before clear")];
    let mut harness = Harness::new(base(before, 120, 30));
    let mark = harness.mark();
    harness.apply(|owned| {
        owned.static_events = vec![launch(400)];
        owned.clear_count = 1;
        set_prompt(
            owned,
            "PROMPT AFTER CLEAR\nLocal / qwen/qwen3.6-35b-a3b (High)\nContext: 115 / 262K",
        );
    });
    let text = harness.since(mark);
    assert_full_large_logo(text);
    assert!(text.contains("██████"));
    assert!(text.contains("Launch mode"));
    assert!(text.contains("PROMPT AFTER CLEAR"));
    assert!(text.contains("Local / qwen/qwen3.6-35b-a3b (High)"));
    assert!(text.contains("Context: 115 / 262K"));
    assert_eq!(count(text, "Ubume v"), 1);
    assert_eq!(count(text, "Launch mode"), 1);
    assert!(!text.contains("old message before clear"));
}

#[test]
fn fresh_startup_and_clear_render_the_same_branded_home_screen() {
    let cases = [
        (140, 40, "large"),
        (120, 32, "large"),
        (100, 28, "large"),
        (80, 24, "large"),
        (70, 20, "compact"),
        (60, 18, "compact"),
        (39, 24, "compact"),
    ];
    let prompt = "│ ❯ Ask Ubume, run !shell, or use /command\nOpenAI Codex CLI / gpt-5.4-mini (Low)\nContext: 0 / 1M";
    for (cols, rows, tier) in cases {
        let size = format!("{cols}x{rows}");
        let mut owned = base(vec![launch(500), migration(501)], cols, rows);
        set_prompt(&mut owned, prompt);
        let mut harness = Harness::new(owned);
        let fresh = harness.output.clone();
        assert_eq!(brand_tier(&fresh), tier, "{size} brand tier");
        if rows > 18 || cols < 60 {
            assert!(fresh.contains("Ubume v"), "{size}");
        }
        assert!(fresh.contains("Workspace: ubume"), "{size}");
        assert!(fresh.contains("Provider: Local"), "{size}");
        assert_eq!(count(&fresh, "│ ❯"), 1, "{size}: one composer");
        assert_eq!(count(&fresh, "Context:"), 1, "{size}: one footer");
        let lines: Vec<&str> = fresh.split('\n').collect();
        let brand = lines
            .iter()
            .position(|line| {
                line.contains("██████")
                    || line.contains("UBUME")
                    || line.contains("Ubume v")
                    || line.contains("Workspace: ubume")
            })
            .expect("branding");
        let composer = lines
            .iter()
            .position(|line| line.contains("│ ❯"))
            .expect("composer");
        assert!(composer > brand, "{size}: branding before composer");
        assert_eq!(count(&fresh, "Provider migrated"), 1, "{size}");
        assert_eq!(count(&fresh, "Launch mode"), 1, "{size}");

        harness.apply(|owned| {
            owned.static_events = vec![launch(600), migration(601)];
            owned.clear_count = 1;
        });
        let after = harness.output.clone();
        assert!(count(&after, "Provider migrated") >= 1);
        assert!(count(&after, "Launch mode") >= 1);
        assert_eq!(
            brand_tier(&after),
            brand_tier(&fresh),
            "{size}: same tier after clear"
        );
    }
}

#[test]
fn markdown_streaming_and_width_changes_preserve_the_composer_and_bounds() {
    let prompt = "markdown preview";
    let mut source = String::from(
        "# Summary\n\n```ts\n  const n = 1;\n```\n\n|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n",
    );
    source.push_str(
        &(0..12)
            .map(|i| format!("|alpha {i}|beta {i}|gamma {i}|fourth {i}|fifth {i}|"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let composer = "COMPOSER_SENTINEL\nSTATUS_SENTINEL";
    let mut owned = base(Vec::new(), 80, 32);
    owned.active_events = vec![user(150, prompt), streaming_run(150, prompt, 0, &source)];
    owned.ui = UiState::Responding { turn_id: 150 };
    set_prompt(&mut owned, composer);
    let mut harness = Harness::new(owned);
    harness.reset_seen = false;
    for width in [40, 60, 80, 100, 120, 160, 40] {
        harness.apply(|owned| {
            owned.cols = width;
            owned.active_events = vec![
                user(150, prompt),
                streaming_run(150, prompt, 0, &format!("{source}\n")),
            ];
        });
        let frame = harness.frame_text();
        assert_eq!(count(&frame, "COMPOSER_SENTINEL"), 1);
        assert_eq!(count(&frame, "STATUS_SENTINEL"), 1);
        assert!(frame.find("COMPOSER_SENTINEL") < frame.find("STATUS_SENTINEL"));
        assert!(harness.frame.len() <= 32, "height at {width}");
        assert!(!frame.contains("|---") && !frame.contains("|First|"));
        assert!(
            harness.frame_widths.iter().all(|w| *w <= width),
            "row overflow at {width}"
        );
    }
    harness.apply(|owned| {
        owned.static_events = vec![
            user(150, prompt),
            event(streaming_run_json(150, prompt, 0, &source, "completed")),
        ];
        owned.active_events = Vec::new();
        owned.ui = UiState::Idle;
        owned.cols = 40;
    });
    for i in 0..12 {
        assert!(harness.output.contains(&format!("alpha {i}")), "alpha {i}");
    }
}

#[test]
fn startup_logo_styles_render_the_selected_branding() {
    for name in ["minimal", "simple"] {
        let mut owned = base(vec![launch(900)], 120, 30);
        owned.logo_style = style(name);
        let harness = Harness::new(owned);
        assert!(harness.output.contains("Ubume CLI v"), "{name}");
        assert!(harness.output.contains("Local"), "{name}");
        assert_eq!(
            count(&harness.output, "██████"),
            0,
            "{name} must not draw the banner"
        );
    }
}

#[test]
fn normal_startup_logo_keeps_the_classic_large_banner() {
    let harness = Harness::new(base(vec![launch(910)], 120, 40));
    assert!(count(&harness.output, "██████") > 0);
    assert!(harness.output.contains("Startup Provider: Local"));
}

#[test]
fn compact_home_stays_at_the_top_and_updates_metadata() {
    let events = vec![launch(1000)];
    let mut owned = base(events, 120, 30);
    owned.logo_style = style("minimal");
    let mut harness = Harness::new(owned);
    let initial = harness.frame_text();
    assert_eq!(first_line_index(&initial, "Ubume CLI v"), Some(0));
    assert_eq!(first_line_index(&initial, "Local"), Some(1));
    assert_eq!(first_line_index(&initial, "/workspace/ubume"), Some(2));
    assert_eq!(count(&initial, "LIVE PROMPT"), 1);
    let generation = harness.player.state.last_frame().map(|f| f.generation);
    harness.apply(|owned| {
        owned.theme = "mono".into();
        let mut summary = summary();
        summary.provider_label = "Updated".into();
        summary.model_label = Some("New Model".into());
        owned.summary = Some(summary);
    });
    let updated = harness.frame_text();
    assert!(updated.contains("Updated"));
    assert_eq!(count(&updated, "Ubume CLI v"), 1);
    assert_eq!(count(&updated, "Launch mode"), 1);
    assert_eq!(first_line_index(&updated, "Ubume CLI v"), Some(0));
    let head = |text: &str| {
        text.split('\n')
            .next()
            .unwrap_or("")
            .chars()
            .take(15)
            .collect::<String>()
    };
    assert_eq!(head(&updated), head(&initial));
    assert_eq!(
        harness.player.state.last_frame().map(|f| f.generation),
        generation,
        "a theme change is not a static repaint"
    );
}

#[test]
fn compact_header_stays_live_beside_a_short_first_turn() {
    let events = vec![launch(1100), migration(1101)];
    let mut owned = base(events, 120, 30);
    owned.logo_style = style("simple");
    let mut harness = Harness::new(owned);
    let before = harness.mark();
    harness.apply(|owned| {
        owned.active_events = vec![
            user(1110, "FIRST PROMPT"),
            running_run(1110, "FIRST PROMPT"),
        ];
        owned.ui = UiState::Thinking { turn_id: 1110 };
    });
    let committed = harness.since(before).to_string();
    assert_eq!(count(&committed, "Ubume CLI v"), 1);
    assert_eq!(count(&committed, "Launch mode"), 1);
    assert_eq!(count(&committed, "Provider migrated"), 1);
    assert!(committed.find("Ubume CLI v") < committed.find("Launch mode"));
    assert!(committed.find("Launch mode") < committed.find("FIRST PROMPT"));
    let after_commit = harness.mark();
    harness.apply(|owned| set_prompt(owned, "TYPED WHILE RUNNING"));
    assert!(harness.mark() >= after_commit);
    assert_eq!(count(&harness.frame_text(), "Ubume CLI v"), 1);
    assert!(harness.frame_text().contains("TYPED WHILE RUNNING"));
}

#[test]
fn compact_home_resize_overlays_and_clear_keep_one_bounded_header() {
    let events = vec![launch(1200)];
    let mut owned = base(events, 120, 30);
    owned.logo_style = style("minimal");
    let mut harness = Harness::new(owned);
    for (cols, rows) in [(120, 30), (43, 14), (24, 12), (80, 24)] {
        harness.apply(|owned| {
            owned.cols = cols;
            owned.rows = rows;
        });
        let frame = harness.frame_text();
        assert!(
            harness.frame.len() <= rows,
            "{cols}x{rows} stays inside viewport"
        );
        assert!(
            harness.frame_widths.iter().all(|w| *w <= cols),
            "width at {cols}"
        );
        assert_eq!(first_line_index(&frame, "Ubume CLI v"), Some(0));
        assert_eq!(count(&frame, "LIVE PROMPT"), 1);
        if cols < 43 {
            let top = harness.frame[..3].join("\n");
            assert!(!top.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)));
        }
    }
    harness.apply(|owned| owned.visible = false);
    assert!(!harness.frame_text().contains("LIVE PROMPT"));
    harness.apply(|owned| {
        owned.visible = true;
        owned.clear_count = 1;
    });
    let frame = harness.frame_text();
    assert_eq!(count(&frame, "Ubume CLI v"), 1);
    assert_eq!(count(&frame, "LIVE PROMPT"), 1);
    let next = first_line_index(&frame, "Ubume CLI v").expect("header") + 1;
    assert!(harness.frame[next].chars().any(|c| "█▀▄".contains(c)));
}

#[test]
fn compact_header_hands_off_once_and_stays_historical_after_a_larger_resize() {
    let mut owned = base(Vec::new(), 120, 18);
    owned.logo_style = style("minimal");
    let mut harness = Harness::new(owned);
    assert!(harness.frame_text().contains("Ubume CLI v"));
    let history = (0..30)
        .map(|i| format!("history line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    harness.apply(|owned| owned.static_events = vec![user(1300, &history)]);
    assert!(harness.output.contains("history line 29"));
    assert!(!harness.frame_text().contains("Ubume CLI v"));
    harness.apply(|owned| {
        owned.rows = 100;
        owned.repaint_generation = 1;
    });
    assert!(!harness.frame_text().contains("Ubume CLI v"));
    assert!(harness.frame_text().contains("LIVE PROMPT"));
    harness.apply(|owned| {
        owned.static_events = Vec::new();
        owned.clear_count = 1;
    });
    assert_eq!(count(&harness.frame_text(), "Ubume CLI v"), 1);
}

fn logo_row_count(frame: &[String]) -> usize {
    frame
        .iter()
        .position(|line| !line.chars().any(|c| "█▀▄".contains(c)))
        .unwrap_or(frame.len())
}

#[test]
fn compact_home_keeps_the_base_mark_through_live_resize_sequences() {
    let sizes = [
        (60, 20, 3),
        (100, 30, 3),
        (120, 40, 3),
        (200, 60, 3),
        (60, 20, 3),
        (80, 24, 3),
        (240, 70, 3),
        (40, 12, 0),
        (300, 90, 3),
        (300, 24, 3),
        (60, 90, 3),
        (160, 45, 3),
        (20, 10, 0),
    ];
    let mut owned = base(vec![launch(1400)], 60, 20);
    owned.logo_style = style("simple");
    let mut harness = Harness::new(owned);
    for (cols, rows, expected) in sizes {
        harness.apply(|owned| {
            owned.cols = cols;
            owned.rows = rows;
            set_prompt(owned, "KEEP ME");
        });
        let frame = harness.frame_text();
        let label = format!("{cols}x{rows}");
        assert!(harness.frame.len() <= rows, "{label}: inside the viewport");
        assert!(
            harness.frame_widths.iter().all(|w| *w <= cols),
            "{label}: no wide line"
        );
        assert_eq!(count(&frame, "Ubume CLI v"), 1, "{label}: one header");
        assert_eq!(count(&frame, "KEEP ME"), 1, "{label}: prompt visible");
        if rows >= 20 {
            assert_eq!(count(&frame, "Launch mode"), 1, "{label}: notice");
        }
        assert_eq!(
            logo_row_count(&harness.frame),
            expected,
            "{label}: logo rows"
        );
        if expected > 0 {
            assert_eq!(
                first_line_index(&frame, "Ubume CLI v"),
                Some(0),
                "{label}: top-aligned"
            );
        }
    }
}

#[test]
fn rapid_resizes_during_the_startup_animation_settle_on_one_header() {
    let mut owned = base(vec![launch(1500)], 120, 40);
    owned.logo_style = style("minimal");
    owned.startup_animation = true;
    let mut player = Player::new();
    let mut now = player.clock.now_ms();
    let mut last = player.show(&owned);
    for step in 0..20 {
        owned.cols = 60 + (step * 37) % 200;
        owned.rows = 16 + (step * 13) % 60;
        last = player.show(&owned);
        now += 10.0;
        let ticked = player.tick(&owned, now);
        if let Some(frame) = ticked.into_iter().last() {
            last = vec![frame];
        }
    }
    owned.cols = 200;
    owned.rows = 60;
    player.show(&owned);
    let settled = player.play(&owned);
    if let Some(frame) = settled.into_iter().last() {
        last = vec![frame];
    }
    let live: Vec<String> = last[0].frame.live.iter().map(|line| line.text()).collect();
    assert_eq!(count(&live.join("\n"), "Ubume CLI v"), 1);
    assert_eq!(logo_row_count(&live), 3);
    // The animation finished: the final 12x3 mark, both brackets in place.
    let first = &live[0];
    let a = first.find("▄▀").expect("first bracket");
    let b = first[a + 6..]
        .find("▄▀")
        .map(|i| i + a + 6)
        .expect("second bracket");
    assert!(first[b + 6..].contains("▀▄"), "closing bracket in {first}");
    assert!(last[0].frame.live.iter().all(|line| line.width() <= 200));
}

#[test]
fn a_hidden_transcript_defers_historical_reflow_during_selector_resizes() {
    let events: Vec<TimelineEvent> = (1..=12).flat_map(finalized_turn).collect();
    let mut harness = Harness::new(base(events, 120, 30));
    harness.apply(|owned| owned.visible = false);
    assert!(harness.player.state.next_deadline().is_none());
    let builds = |harness: &Harness| {
        harness
            .player
            .state
            .static_cache()
            .map_or(0, |c| c.turn_builds())
    };
    let before = builds(&harness);
    harness.apply(|owned| {
        owned.cols = 60;
        owned.rows = 20;
    });
    assert_eq!(
        builds(&harness),
        before,
        "hidden history must not delay overlay resize input"
    );
    assert!(
        harness.player.state.next_deadline().is_none(),
        "nothing is prepared while hidden"
    );

    // Showing the transcript prepares its new width cooperatively.
    harness.owned.visible = true;
    let props = harness.owned.props(&harness.player.host);
    let frame = harness
        .player
        .state
        .render(&props, &harness.player.clock, &mut harness.player.caches)
        .expect("render");
    assert!(frame.history_reflow_pending);
    assert!(harness.player.state.next_deadline().is_some());
}

/// A clock whose monotonic reading moves one millisecond each time it is read, so a time-boxed
/// slice of preparation measures a few items instead of the whole history.
struct Ticking(ManualClock);

impl Clock for Ticking {
    fn now_ms(&self) -> f64 {
        self.0.now_ms()
    }

    fn instant(&self) -> std::time::Instant {
        self.0.advance(std::time::Duration::from_millis(1));
        self.0.instant()
    }
}

#[test]
fn historical_reflow_finishes_while_the_same_active_turn_keeps_streaming() {
    let events: Vec<TimelineEvent> = (1..=300).flat_map(finalized_turn).collect();
    let mut owned = base(events, 120, 30);
    let mut player = Player::new();
    player.play(&owned);
    let clock = Ticking(player.clock.clone());
    owned.cols = 60;
    owned.rows = 20;
    owned.ui = UiState::Thinking { turn_id: 500 };
    let mut snapshots = 0;
    let mut prepared = false;
    for _ in 0..5000 {
        snapshots += 1;
        owned.active_events = vec![
            user(500, "ongoing"),
            streaming_run(500, "ongoing", 0, &format!("token {snapshots}")),
        ];
        let props = owned.props(&player.host);
        let frame = player
            .state
            .render(&props, &clock, &mut player.caches)
            .expect("render");
        if !frame.history_reflow_pending {
            prepared = true;
            break;
        }
        // One slice of preparation runs between two snapshots.
        if let Some(due) = player.state.next_deadline() {
            if due > clock.now_ms() {
                player.clock.advance(std::time::Duration::from_secs_f64(
                    (due - clock.now_ms()) / 1000.0,
                ));
            }
            player
                .state
                .step(&clock, &mut player.caches, &player.host)
                .expect("step");
        }
    }
    assert!(prepared, "history publishes before streaming stops");
    assert!(
        snapshots > 1,
        "multiple active snapshots arrived during preparation"
    );
}

/// Recorded in DIVERGENCES.md: the reference leaves this screen empty.
#[test]
fn a_terminal_made_too_low_says_how_large_it_must_be() {
    let mut player = Player::new();
    player.play(&base(Vec::new(), 60, 22));
    let played = player.play(&base(Vec::new(), 60, 2));
    let frame = &played.last().expect("a frame").frame;
    assert!(frame.cramped);
    assert_eq!(frame.live, [ubume_term::Line::plain(CRAMPED_MESSAGE)]);
}
