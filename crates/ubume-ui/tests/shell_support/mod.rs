//! Support for the whole-screen tests: the application's own composition of the screen (the
//! transcript shell for the main screen, held hidden behind the overlay shell for every other
//! screen) around the real bottom composer, and the text the reference's Ink test terminal
//! would have been given.

#![allow(dead_code)] // Each test binary uses a different part of this module.

use serde_json::{Value, json};
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{HeaderConfig, StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::{Env, Platform};
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_layout::{Element, TextNode, render_to_string};
use ubume_testkit::Grid;
use ubume_ui::chrome::app_shell::{AppShellProps, view as shell_view};
use ubume_ui::chrome::bottom_composer::view as composer_view;
use ubume_ui::chrome::composer::composer_model::{
    BottomComposerProps, measure_bottom_composer_rows,
};
use ubume_ui::chrome::composer::use_composer_input::ComposerState;
use ubume_ui::layout::{TerminalViewport, create_terminal_viewport};
use ubume_ui::panels::plan_action_picker::{
    PlanActionPickerProps, PlanActionPickerState, measure_plan_action_picker_rows,
    view as plan_picker_view,
};
use ubume_ui::theme::Theme;

#[path = "../transcript_support/mod.rs"]
pub mod transcript_support;

use transcript_support::{Owned, Player, decode_event, summary_of};

pub fn theme(name: &str) -> &'static Theme {
    Theme::built_in(name).unwrap_or_else(|| panic!("unknown theme {name}"))
}

pub fn viewport(cols: usize, rows: usize) -> TerminalViewport {
    create_terminal_viewport(
        u16::try_from(cols).ok(),
        u16::try_from(rows).ok(),
        None,
        false,
    )
}

/// What the composer is drawn from, the fields the reference's tests set.
#[derive(Clone)]
pub struct ComposerSpec {
    /// The plan action picker takes the composer's place.
    pub plan: bool,
    pub mode: String,
    pub model: String,
    pub footer_model_display: Option<String>,
    pub reasoning_level: String,
    pub context_display: Option<String>,
    pub tokens_used: f64,
    /// Animate the busy status; the golden scenes switch it off to stay independent of time.
    pub busy_loader: bool,
}

impl ComposerSpec {
    pub fn plain() -> ComposerSpec {
        ComposerSpec {
            plan: false,
            mode: "auto-edit".into(),
            model: "gpt-5.4".into(),
            footer_model_display: None,
            reasoning_level: "medium".into(),
            context_display: None,
            tokens_used: 0.0,
            busy_loader: true,
        }
    }

    pub fn used() -> ComposerSpec {
        ComposerSpec {
            tokens_used: 1200.0,
            ..ComposerSpec::plain()
        }
    }

    pub fn claude() -> ComposerSpec {
        ComposerSpec {
            mode: "full-auto".into(),
            model: "Claude Code CLI / Sonnet 4.6 / reasoning: Low".into(),
            footer_model_display: Some("Claude Code CLI / Sonnet 4.6 (Low)".into()),
            reasoning_level: String::new(),
            context_display: Some("0 / 200K".into()),
            ..ComposerSpec::plain()
        }
    }

    pub fn mini() -> ComposerSpec {
        ComposerSpec {
            model: "OpenAI Codex CLI / gpt-5.4-mini".into(),
            footer_model_display: Some("OpenAI Codex CLI / gpt-5.4-mini (Low)".into()),
            reasoning_level: String::new(),
            context_display: Some("0 / ~200K".into()),
            ..ComposerSpec::plain()
        }
    }

    pub fn plan_picker() -> ComposerSpec {
        ComposerSpec {
            plan: true,
            ..ComposerSpec::plain()
        }
    }

    pub fn from_json(spec: &Value) -> ComposerSpec {
        let text = |name: &str| spec[name].as_str().map(str::to_string);
        ComposerSpec {
            plan: spec["plan"].as_bool().unwrap_or(false),
            mode: text("mode").unwrap_or_default(),
            model: text("model").unwrap_or_default(),
            footer_model_display: text("footerModelDisplay"),
            reasoning_level: text("reasoningLevel").unwrap_or_default(),
            context_display: text("contextDisplay"),
            tokens_used: spec["tokensUsed"].as_f64().unwrap_or(0.0),
            busy_loader: false,
        }
    }

    /// The composer for a terminal of `cols` x `rows` in run state `ui`, and its row count.
    /// `busy_loader` is on only for an idle composer in the golden scenes.
    pub fn build(&self, cols: usize, rows: usize, ui: &UiState, now: f64) -> (Element, usize) {
        let viewport = viewport(cols, rows);
        if self.plan {
            let props = PlanActionPickerProps {
                cols: 80,
                focused: true,
            };
            let element =
                plan_picker_view(&props, &PlanActionPickerState::default(), theme("purple"));
            return (element, measure_plan_action_picker_rows(80));
        }
        let mut props = BottomComposerProps::new(viewport.layout(), ui.clone());
        props.mode = self.mode.clone();
        props.model = self.model.clone();
        props.footer_model_display = self.footer_model_display.clone();
        props.reasoning_level = self.reasoning_level.clone();
        props.context_display = self.context_display.clone();
        props.tokens_used = self.tokens_used;
        props.show_busy_loader = self.busy_loader;
        let mut state = ComposerState::new(&props);
        state.commit(&props, now);
        let element = composer_view(&props, &state, theme("purple"), now);
        (
            element,
            measure_bottom_composer_rows(&props.measure_params()),
        )
    }
}

/// The shared runtime of the run events.
pub fn runtime() -> Value {
    serde_json::to_value(resolve_runtime_config(
        &default_runtime_config(),
        Platform::Linux,
    ))
    .expect("runtime")
}

/// The header summary the reference's `buildRuntimeSummary(TEST_RUNTIME)` gives.
pub fn test_summary() -> RuntimeSummary {
    summary_of(&json!({
        "providerLabel": "Ubume Core", "model": "gpt-5.4", "reasoningLabel": "High",
        "modeLabel": "Full Access", "sandboxLabel": "Workspace write",
        "approvalLabel": "On request", "networkLabel": "Net: off", "writableRootsLabel": "Roots: 0",
    }))
    .expect("summary")
}

fn event(value: Value) -> TimelineEvent {
    decode_event(&value, &runtime())
}

fn run_event(id: i64, turn: i64, millis: i64, prompt: &str, touched: i64) -> Value {
    json!({
        "id": id, "type": "run", "createdAt": id, "startedAt": id, "durationMs": millis,
        "backendId": "codex-subprocess", "backendLabel": "Ubume", "prompt": prompt,
        "progressEntries": [], "status": "completed", "summary": "Completed",
        "truncatedOutput": false, "toolActivities": [], "activity": [],
        "touchedFileCount": touched, "errorMessage": null, "turnId": turn,
    })
}

/// The reference's `EVENTS`: a notice, a prompt, its run and the answer.
pub fn events() -> Vec<TimelineEvent> {
    let prompt = "Reproduce the resize flicker and fix it.";
    vec![
        event(
            json!({"id": 1, "type": "system", "createdAt": 1, "title": "Launch mode", "content": "Dev shell attached"}),
        ),
        event(json!({"id": 2, "type": "user", "createdAt": 2, "prompt": prompt, "turnId": 1})),
        event(run_event(3, 1, 1250, prompt, 1)),
        event(json!({
            "id": 4, "type": "assistant", "createdAt": 4,
            "content": "Root cause looks like a layout gutter mismatch during resize.\n\nThis response is intentionally a bit longer to force wrapping at smaller widths.",
            "contentChunks": [], "turnId": 1,
        })),
    ]
}

/// The second turn of the reference's multi-turn test.
pub fn second_turn() -> Vec<TimelineEvent> {
    vec![
        event(
            json!({"id": 30, "type": "user", "createdAt": 30, "prompt": "Second prompt marker", "turnId": 2}),
        ),
        event(run_event(31, 2, 200, "Second prompt marker", 0)),
        event(
            json!({"id": 32, "type": "assistant", "createdAt": 32, "content": "Second assistant response marker", "contentChunks": [], "turnId": 2}),
        ),
    ]
}

pub fn system_event(id: i64, title: &str, content: &str) -> TimelineEvent {
    event(json!({"id": id, "type": "system", "createdAt": id, "title": title, "content": content}))
}

pub fn shell_event() -> TimelineEvent {
    event(json!({
        "id": 20, "type": "shell", "createdAt": 20, "command": "echo command output marker",
        "lines": ["command output marker"], "stderrLines": [], "summary": "command output marker",
        "status": "completed", "exitCode": 0, "durationMs": 10,
    }))
}

/// One screen of a scene: everything the application's composition is drawn from.
#[derive(Clone)]
pub struct Scene {
    pub cols: usize,
    pub rows: usize,
    pub screen: String,
    pub auth_state: CodexAuthState,
    pub workspace_label: String,
    pub clear_count: u64,
    pub static_events: Vec<TimelineEvent>,
    pub active_events: Vec<TimelineEvent>,
    pub ui: UiState,
    pub panel: Vec<String>,
    pub composer: ComposerSpec,
    pub header_config: HeaderConfig,
}

impl Scene {
    pub fn new() -> Scene {
        Scene {
            cols: 120,
            rows: 40,
            screen: "main".into(),
            auth_state: CodexAuthState::Authenticated,
            workspace_label: "C:\\Test".into(),
            clear_count: 0,
            static_events: Vec::new(),
            active_events: Vec::new(),
            ui: UiState::Idle,
            panel: Vec::new(),
            composer: ComposerSpec::plain(),
            header_config: HeaderConfig::default(),
        }
    }

    pub fn size(mut self, cols: usize, rows: usize) -> Scene {
        self.cols = cols;
        self.rows = rows;
        self
    }

    pub fn events(mut self, events: Vec<TimelineEvent>) -> Scene {
        self.static_events = events;
        self
    }

    pub fn ui(mut self, ui: UiState) -> Scene {
        self.ui = ui;
        self
    }

    pub fn composer(mut self, composer: ComposerSpec) -> Scene {
        self.composer = composer;
        self
    }

    pub fn workspace(mut self, label: &str) -> Scene {
        self.workspace_label = label.to_string();
        self
    }

    pub fn auth(mut self, state: CodexAuthState) -> Scene {
        self.auth_state = state;
        self
    }

    pub fn cleared(mut self, count: u64) -> Scene {
        self.clear_count = count;
        self
    }

    pub fn overlay(mut self, screen: &str, panel: &[&str]) -> Scene {
        self.screen = screen.to_string();
        self.panel = panel.iter().map(|line| line.to_string()).collect();
        self
    }

    /// The header settings the reference's startup tests use.
    pub fn startup_header(mut self) -> Scene {
        self.header_config = HeaderConfig {
            show_model: false,
            show_reasoning: false,
            show_context: false,
            ..HeaderConfig::default()
        };
        self
    }

    pub fn header(mut self, config: HeaderConfig) -> Scene {
        self.header_config = config;
        self
    }

    fn built_composer(&self) -> (Element, usize) {
        self.composer.build(self.cols, self.rows, &self.ui, 0.0)
    }

    pub fn owned(&self, visible: bool) -> Owned {
        let (composer, composer_rows) = self.built_composer();
        Owned {
            cols: self.cols,
            rows: self.rows,
            composer: visible.then_some(composer),
            composer_rows,
            notice: None,
            logo_style: StartupLogoStyle::Normal,
            middle_line: StartupHeaderMiddleLine::Provider,
            usage_label: None,
            model_label: None,
            summary: Some(test_summary()),
            theme: "purple".to_string(),
            startup_animation: false,
            visible,
            clear_count: self.clear_count,
            repaint_generation: 0,
            verbose: false,
            workspace_root: None,
            workspace_label: self.workspace_label.clone(),
            static_events: self.static_events.clone(),
            active_events: self.active_events.clone(),
            ui: self.ui.clone(),
        }
    }

    /// The overlay shell of this scene.
    pub fn overlay_element(&self) -> Element {
        let env = Env::new(Platform::Linux);
        let summary = test_summary();
        let (composer, composer_rows) = self.built_composer();
        let panel = self.panel.join("\n");
        shell_view(
            AppShellProps {
                layout: viewport(self.cols, self.rows),
                auth_state: self.auth_state,
                workspace_label: &self.workspace_label,
                runtime_summary: Some(&summary),
                header_config: self.header_config,
                update_available: None,
                composer,
                composer_rows,
                panel_hint: None,
                theme: theme("purple"),
                env: &env,
            },
            |_| TextNode::new(panel).into(),
        )
    }
}

/// The terminal under the application: what has been written, write by write, and what the
/// screen shows.
pub struct Run {
    pub player: Player,
    mounted: bool,
    /// Everything written, in order, as the reference's test reads the stream.
    pub output: String,
    /// One entry per write: the rows that became scrollback and the live rows.
    pub writes: Vec<String>,
    /// The live rows of the last write.
    pub live: Vec<String>,
}

impl Run {
    pub fn new() -> Run {
        Run {
            player: Player::new(),
            mounted: false,
            output: String::new(),
            writes: Vec::new(),
            live: Vec::new(),
        }
    }

    /// Shows the scene and runs the application to rest; returns where the output was before.
    pub fn show(&mut self, scene: &Scene) -> usize {
        let mark = self.output.len();
        if scene.screen == "main" {
            self.mounted = true;
            let played = self.player.play(&scene.owned(true));
            for played in played {
                let mut write = String::new();
                for line in &played.written {
                    write.push_str(&line.text());
                    write.push('\n');
                }
                self.live = played.frame.live.iter().map(|line| line.text()).collect();
                for line in &self.live {
                    write.push_str(line);
                    write.push('\n');
                }
                self.output.push_str(&write);
                self.writes.push(write);
            }
        } else {
            if self.mounted {
                // The transcript stays mounted, hidden.
                self.player.play(&scene.owned(false));
            }
            let drawn = render_to_string(&scene.overlay_element(), scene.cols);
            let height = drawn.split('\n').count() as u16;
            // A little wider than the terminal so that no row of the shell wraps in the grid.
            let rows = Grid::from_ansi(&drawn, scene.cols as u16 + 8, height).text();
            let mut write = rows.join("\n");
            write.push('\n');
            self.live = rows;
            self.output.push_str(&write);
            self.writes.push(write);
        }
        mark
    }

    /// The text written since `mark`.
    pub fn since(&self, mark: usize) -> &str {
        &self.output[mark..]
    }

    /// What the terminal shows: everything written to scrollback, then the live rows.
    pub fn screen(&self) -> String {
        let mut rows: Vec<String> = self
            .player
            .state
            .history()
            .iter()
            .map(|line| line.text())
            .collect();
        rows.extend(self.live.iter().cloned());
        rows.join("\n")
    }
}

/// The text one scene shows in a fresh terminal.
pub fn shown(scene: &Scene) -> String {
    let mut run = Run::new();
    run.show(scene);
    run.output
}

pub fn count(text: &str, needle: &str) -> usize {
    text.matches(needle).count()
}

/// `first` and then, after one or more whitespace characters, `second` (`first\s+second`).
pub fn followed_by(text: &str, first: &str, second: &str) -> bool {
    text.match_indices(first).any(|(index, _)| {
        let rest = &text[index + first.len()..];
        let trimmed = rest.trim_start();
        trimmed.len() < rest.len() && trimmed.starts_with(second)
    })
}

/// `\n\s*╭[─]+╮\n\s*│ ❯`: a closed top border directly above the prompt line.
pub fn has_composer_box(text: &str) -> bool {
    let rows: Vec<&str> = text.split('\n').collect();
    rows.windows(2).any(|pair| {
        let top = pair[0].trim_start();
        top.starts_with('╭')
            && top.ends_with('╮')
            && top.chars().count() >= 3
            && top
                .chars()
                .skip(1)
                .take(top.chars().count() - 2)
                .all(|c| c == '─')
            && pair[1].trim_start().starts_with("│ ❯")
    })
}

/// Artwork rows: the characters the reference's logo counter looks for.
pub fn is_artwork(line: &str) -> bool {
    line.chars().any(|c| "█▀▄╔╗╚╝═║".contains(c))
}

/// The number of separate runs of logo artwork rows (`countLogoInOutput`).
pub fn logo_runs(text: &str) -> usize {
    let mut runs = 0;
    let mut previous = false;
    for line in text.split('\n') {
        let artwork = is_artwork(line);
        if artwork && !previous {
            runs += 1;
        }
        previous = artwork;
    }
    runs
}

pub fn metadata_count(text: &str) -> usize {
    count(text, "Ubume v")
}

pub fn max_per_write(writes: &[String], counter: impl Fn(&str) -> usize) -> usize {
    writes.iter().map(|write| counter(write)).max().unwrap_or(0)
}

/// The text with every whitespace character removed (`compactText`).
pub fn compact(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Asserts that `marker` is drawn after the header (`assertHeaderBefore`).
pub fn assert_header_before(text: &str, marker: &str) {
    let header = text.find("Ubume v").expect("header should render");
    let at = text
        .find(marker)
        .unwrap_or_else(|| panic!("marker should render: {marker}"));
    assert!(
        header < at,
        "header should render before {marker}; header index {header}, marker index {at}"
    );
}
