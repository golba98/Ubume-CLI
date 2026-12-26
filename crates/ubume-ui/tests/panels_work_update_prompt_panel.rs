//! Replays the update prompt goldens dumped by `parity/ui/panels_work_update_prompt_panel.ts`:
//! every frame the reference's Ink drew, cell for cell, and the callbacks and runner calls
//! after every key, output chunk and result.
//!
//! What the keys do is also recorded apart from the look, in `snapshots/ui/update_prompt_panel`:
//! the phase, the highlighted item, the command's output, the error and the focus.

mod panel_support;

use panel_support::{Driven, InkInput, Recorded, check_frame, theme};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ubume_core::process::command_runner::{CommandResult, CommandStatus};
use ubume_core::version::package_manager::GlobalPackageManager;
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, KeyStep, Report, Snapshots, load_golden, rerun_keys};
use ubume_ui::panels::update_prompt_panel::{
    UpdatePromptAction, UpdatePromptPanelProps, UpdatePromptPanelState, UpdateUiState, view,
};

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ResultJson {
    status: String,
    exit_code: Option<i64>,
    #[serde(default)]
    stderr: String,
    #[serde(default)]
    error_code: Option<String>,
    user_message: String,
}

impl ResultJson {
    fn result(&self) -> CommandResult {
        CommandResult {
            status: CommandStatus::from_id(&self.status).expect("a known status"),
            exit_code: self.exit_code,
            stderr: self.stderr.clone(),
            error_code: self.error_code.clone(),
            user_message: self.user_message.clone(),
            ..CommandResult::completed()
        }
    }
}

#[derive(Deserialize)]
struct Step {
    write: Option<String>,
    #[serde(default)]
    wait: f64,
    text: Option<String>,
    resolve: Option<ResultJson>,
    attempt: Option<u64>,
    frame: String,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    pm: String,
    current: String,
    latest: String,
    start_output: Option<String>,
    initial: Recorded,
    frames: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

/// The prompt with a fake update runner standing in for the application.
#[derive(Clone)]
struct Panel {
    state: UpdatePromptPanelState,
    current: String,
    latest: String,
    package_manager: GlobalPackageManager,
    focused: bool,
    start_output: Option<String>,
    attempts: u64,
}

impl Panel {
    fn props(&self) -> UpdatePromptPanelProps<'_> {
        UpdatePromptPanelProps {
            current_version: &self.current,
            latest_version: &self.latest,
            package_manager: self.package_manager,
            focused: self.focused,
        }
    }

    /// Carries out the prompt's actions, as the application and the fake runner would.
    fn apply(&mut self, actions: Vec<UpdatePromptAction>, focus: &mut bool) -> Vec<Value> {
        let mut calls = Vec::new();
        for action in actions {
            match action {
                UpdatePromptAction::Skip => calls.push(json!("skip")),
                UpdatePromptAction::Restart => calls.push(json!("restart")),
                UpdatePromptAction::Focus => *focus = true,
                UpdatePromptAction::StartUpdate {
                    attempt,
                    package_manager,
                } => {
                    calls.push(json!(format!("run:{}", package_manager.id())));
                    self.attempts = attempt;
                    if let Some(output) = self.start_output.clone() {
                        self.state.on_output(attempt, &output);
                    }
                }
                UpdatePromptAction::CancelUpdate { .. } => calls.push(json!("cancel")),
            }
        }
        calls
    }

    /// Runs the effects after a draw until they settle.
    fn effects(&mut self, focus: &mut bool) -> Vec<Value> {
        let (current, latest) = (self.current.clone(), self.latest.clone());
        let props = UpdatePromptPanelProps {
            current_version: &current,
            latest_version: &latest,
            package_manager: self.package_manager,
            focused: *focus,
        };
        let actions = self.state.sync_effects(&props);
        self.apply(actions, focus)
    }
}

impl Driven for Panel {
    fn raw(&mut self, chunk: &str, _now: f64) -> Vec<Value> {
        self.state.on_raw_chunk(chunk);
        Vec::new()
    }

    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        let props = UpdatePromptPanelProps {
            focused,
            ..rendered.props()
        };
        let actions = self.state.input(&rendered.state, input, key, &props);
        self.apply(actions, focus)
    }

    fn after_draw(&mut self, focus: &mut bool, _now: f64) -> Vec<Value> {
        self.effects(focus)
    }
}

/// What the prompt is opened with, and what the update command then reports.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Opening {
    current: String,
    latest: String,
    package_manager: String,
    start_output: Option<String>,
    events: Vec<Event>,
}

/// Output or a result of the command, arriving in place of a key.
#[derive(Deserialize, Serialize)]
struct Event {
    /// The step it is.
    at: usize,
    attempt: Option<u64>,
    text: Option<String>,
    resolve: Option<ResultJson>,
}

/// A mounted prompt, and what it asked for on mounting.
fn open(opening: &Opening) -> (Panel, Vec<Value>) {
    let mut panel = Panel {
        state: UpdatePromptPanelState::default(),
        current: opening.current.clone(),
        latest: opening.latest.clone(),
        package_manager: GlobalPackageManager::from_id(&opening.package_manager)
            .expect("a package manager"),
        focused: true,
        start_output: opening.start_output.clone(),
        attempts: 0,
    };
    let mut focus = true;
    let calls = panel.effects(&mut focus);
    (panel, calls)
}

/// One key chunk, or else what the command reported (if anything) and the effects after it.
fn step(
    panel: &mut Panel,
    ink: &mut InkInput,
    write: Option<&str>,
    wait: f64,
    event: Option<&Event>,
) -> Vec<Value> {
    if let Some(write) = write {
        ink.focused = panel.focused;
        let calls = ink.step(panel, Some(write), wait);
        panel.focused = ink.focused;
        return calls;
    }
    if let Some(event) = event {
        let attempt = event.attempt.unwrap_or(panel.attempts);
        if let Some(text) = &event.text {
            panel.state.on_output(attempt, text);
        } else if let Some(result) = &event.resolve {
            let package_manager = panel.package_manager;
            panel
                .state
                .on_finished(attempt, &result.result(), package_manager);
        }
    }
    let mut focus = panel.focused;
    let calls = panel.effects(&mut focus);
    panel.focused = focus;
    calls
}

/// What a person could notice changing.
fn state(panel: &Panel) -> Value {
    let phase = match panel.state.update_state {
        UpdateUiState::Available => "available",
        UpdateUiState::Installing => "installing",
        UpdateUiState::Success => "success",
        UpdateUiState::Failed => "failed",
    };
    json!({
        "phase": phase,
        "selected": panel.state.selected_item(),
        "output": panel.state.output_lines,
        "error": panel.state.error_message,
        "focused": panel.focused,
    })
}

#[test]
fn update_prompt_frames_match_the_reference() {
    let golden: Golden = load_golden("ui", "panels_work_update_prompt_panel.json");
    let mut report = Report::default();
    let mut recorded = Vec::new();
    for case in &golden.cases {
        let mut opening = Opening {
            current: case.current.clone(),
            latest: case.latest.clone(),
            package_manager: case.pm.clone(),
            start_output: case.start_output.clone(),
            events: Vec::new(),
        };
        let (mut panel, mount_calls) = open(&opening);
        let mut ink = InkInput::new();
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let opened = (mount_calls.clone(), state(&panel));
        let mut steps = Vec::new();
        report.check(
            || what("mount calls"),
            mount_calls,
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &view(&panel.props(), &panel.state, theme),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let event = (step.text.is_some() || step.resolve.is_some()).then(|| Event {
                at: index,
                attempt: step.attempt,
                text: step.text.clone(),
                resolve: step.resolve.clone(),
            });
            let calls = self::step(
                &mut panel,
                &mut ink,
                step.write.as_deref(),
                step.wait,
                event.as_ref(),
            );
            opening.events.extend(event);
            report.check(
                || what(&format!("calls after step {index}")),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &view(&panel.props(), &panel.state, theme),
                case.columns,
                &step.frame,
            );
            steps.push(KeyStep {
                keys: step.write.clone(),
                wait: step.wait as u64,
                calls: step.calls.clone(),
                state: state(&panel),
            });
        }
        recorded.push(KeyCase {
            case: what(""),
            props: json!(opening),
            calls: opened.0,
            state: opened.1,
            steps,
        });
    }
    report.finish("panels_work_update_prompt_panel");
    let mut snapshots = Snapshots::new("ui/update_prompt_panel");
    snapshots.keys("keys", &recorded);
    snapshots.finish();
    type_the_recording_again();
}

/// Needs no golden, and stays when the frames go.
fn type_the_recording_again() {
    rerun_keys("ui/update_prompt_panel", "keys", |case| {
        let opening: Opening = serde_json::from_value(case.props.clone()).expect("an opening");
        let (mut panel, calls) = open(&opening);
        let mut ink = InkInput::new();
        let mut index = 0;
        case.rerun((calls, state(&panel)), |typed| {
            let event = opening.events.iter().find(|event| event.at == index);
            index += 1;
            let calls = step(
                &mut panel,
                &mut ink,
                typed.keys.as_deref(),
                typed.wait as f64,
                event,
            );
            (calls, state(&panel))
        })
    });
}

// The colocated reference tests, `UpdatePromptPanel.test.tsx`, with the fake runner played by
// the test: `StartUpdate` is a run, `CancelUpdate` a cancel, and results are fed back.

mod reference {
    use super::Panel;
    use super::panel_support::{InkInput, theme};
    use serde_json::{Value, json};
    use ubume_core::process::command_runner::{CommandResult, CommandStatus};
    use ubume_core::version::package_manager::GlobalPackageManager;
    use ubume_layout::render_to_string;
    use ubume_term::input::raw_arrow_keys::{
        HorizontalArrowDirection, get_horizontal_arrow_direction,
    };
    use ubume_ui::panels::update_prompt_panel::{UpdatePromptPanelState, view};

    struct Harness {
        panel: Panel,
        ink: InkInput,
        calls: Vec<Value>,
        output: String,
    }

    impl Harness {
        fn new(package_manager: GlobalPackageManager, start_output: Option<&str>) -> Harness {
            let mut panel = Panel {
                state: UpdatePromptPanelState::default(),
                current: "1.0.4".into(),
                latest: "1.0.5".into(),
                package_manager,
                focused: true,
                start_output: start_output.map(str::to_string),
                attempts: 0,
            };
            let mut focus = true;
            let calls = panel.effects(&mut focus);
            let mut harness = Harness {
                panel,
                ink: InkInput::new(),
                calls,
                output: String::new(),
            };
            harness.draw();
            harness
        }

        fn draw(&mut self) {
            let element = view(&self.panel.props(), &self.panel.state, theme("purple"));
            let frame = render_to_string(&element, 120);
            self.output.push_str(&ubume_text::ansi::strip(&frame));
            self.output.push('\n');
        }

        fn write(&mut self, chunk: &str, wait: f64) {
            self.ink.focused = self.panel.focused;
            let calls = self.ink.step(&mut self.panel, Some(chunk), wait);
            self.panel.focused = self.ink.focused;
            self.calls.extend(calls);
            self.draw();
        }

        fn finish(&mut self, attempt: u64, result: &CommandResult) {
            let package_manager = self.panel.package_manager;
            self.panel
                .state
                .on_finished(attempt, result, package_manager);
            let mut focus = self.panel.focused;
            let calls = self.panel.effects(&mut focus);
            self.calls.extend(calls);
            self.draw();
        }

        fn count(&self, call: &str) -> usize {
            self.calls
                .iter()
                .filter(|value| **value == json!(call))
                .count()
        }
    }

    fn failed(exit_code: i64, stderr: &str, user_message: &str) -> CommandResult {
        CommandResult {
            status: CommandStatus::Failed,
            exit_code: Some(exit_code),
            stderr: stderr.into(),
            user_message: user_message.into(),
            ..CommandResult::completed()
        }
    }

    #[test]
    fn recognizes_vte_application_cursor_and_modified_horizontal_arrows() {
        use HorizontalArrowDirection::{Left, Right};
        assert_eq!(get_horizontal_arrow_direction("\u{1b}[D"), Some(Left));
        assert_eq!(get_horizontal_arrow_direction("\u{1b}OC"), Some(Right));
        assert_eq!(get_horizontal_arrow_direction("\u{1b}[1;5C"), Some(Right));
        assert_eq!(get_horizontal_arrow_direction("\u{1b}[1;2D"), Some(Left));
    }

    #[test]
    fn prompt_shows_exact_versions_actions_and_the_detected_package_manager_command() {
        let h = Harness::new(GlobalPackageManager::Bun, None);
        assert!(h.output.contains("Update available: Ubume 1.0.5"));
        assert!(h.output.contains("Current version: 1.0.4"));
        assert!(
            regex::Regex::new(r"❯ \[ Update now \]\s+\[ Later \]")
                .unwrap()
                .is_match(&h.output)
        );
        assert!(
            h.output
                .contains("←/→ to choose · Enter to confirm · Esc to close")
        );
        assert!(h.output.contains("bun add -g ubume@latest"));
        assert!(!h.output.contains("npm install -g"));
    }

    #[test]
    fn update_now_with_a_successful_runner_reaches_the_done_phase() {
        let mut h = Harness::new(GlobalPackageManager::Pnpm, None);
        let available = h.output.len();
        h.write("\r", 0.0);
        h.finish(1, &CommandResult::completed());
        assert_eq!(h.calls, vec![json!("run:pnpm")]);
        let after = &h.output[available..];
        assert!(after.contains("Installing Ubume 1.0.5"));
        assert!(after.contains("Ubume v1.0.5 installed successfully."));
        assert!(after.contains("Restart Ubume to use the new version."));
        assert!(after.contains("❯ [ Restart now ]"));
        assert!(after.contains("Enter to restart · Esc to stay in Ubume"));
        h.write("\r", 20.0);
        assert_eq!(h.count("restart"), 1);
        assert_eq!(h.count("skip"), 0);
    }

    #[test]
    fn permission_failure_shows_guidance_without_sudo() {
        let mut h = Harness::new(GlobalPackageManager::Npm, None);
        h.write("\r", 0.0);
        h.finish(
            1,
            &failed(
                243,
                "npm ERR! Error: EACCES: permission denied, access '/usr/local/lib/node_modules'",
                "npm ERR! Error: EACCES: permission denied",
            ),
        );
        assert!(h.output.contains("Update failed."));
        assert!(h.output.contains("npm config get prefix"));
        assert!(!h.output.to_lowercase().contains("sudo"));
    }

    #[test]
    fn non_permission_failure_surfaces_the_runners_user_message() {
        let mut h = Harness::new(GlobalPackageManager::Npm, None);
        h.write("\r", 0.0);
        h.finish(
            1,
            &failed(
                1,
                "npm ERR! network request failed",
                "npm ERR! network request failed",
            ),
        );
        assert!(h.output.contains("Update failed."));
        assert!(h.output.contains("network request failed"));
    }

    #[test]
    fn right_arrow_selects_later_and_esc_also_skips_without_running_an_update() {
        let mut h = Harness::new(GlobalPackageManager::Npm, None);
        h.write("\u{1b}[C", 20.0);
        assert!(
            regex::Regex::new(r"\[ Update now \]\s+❯ \[ Later \]")
                .unwrap()
                .is_match(&h.output)
        );
        h.write("\r", 20.0);
        assert_eq!(h.count("skip"), 1);
        assert!(!h.calls.iter().any(|call| call.to_string().contains("run:")));

        let mut h = Harness::new(GlobalPackageManager::Npm, None);
        h.write("\u{1b}", 150.0);
        assert_eq!(h.count("skip"), 1);
        assert!(!h.calls.iter().any(|call| call.to_string().contains("run:")));
    }

    #[test]
    fn installing_replaces_the_available_card_and_esc_cancels_back_to_a_clean_available_state() {
        let mut h = Harness::new(GlobalPackageManager::Npm, Some("downloading package\n"));
        let before_install = h.output.len();
        h.write("\r", 60.0);
        let installing = h.output[before_install..].to_string();
        assert_eq!(h.count("run:npm"), 1);
        assert!(installing.contains("Installing Ubume 1.0.5"));
        assert!(installing.contains("downloading package"));
        assert!(installing.contains("Esc to cancel"));
        assert!(!installing.contains("Update available: Ubume"));
        assert!(!installing.contains("Current version:"));
        assert!(!installing.contains("Run: npm install"));

        let before_cancel = h.output.len();
        h.write("\u{1b}", 150.0);
        let available_again = h.output[before_cancel..].to_string();
        assert_eq!(h.count("cancel"), 1);
        assert_eq!(h.count("skip"), 0);
        assert!(available_again.contains("Update available: Ubume 1.0.5"));
        assert!(available_again.contains("Current version: 1.0.4"));
        assert!(!available_again.contains("Installing Ubume"));
        assert!(!available_again.contains("downloading package"));

        // A canceled attempt may resolve later; it must not replace the restored state.
        h.finish(1, &CommandResult::completed());
        assert!(!h.output[before_cancel..].contains("installed successfully"));

        // The cancellation fully resets the attempt lifecycle, so retry works.
        h.write("\r", 200.0);
        assert_eq!(h.count("run:npm"), 2);
        h.write("\u{1b}", 150.0);
        assert_eq!(h.count("cancel"), 2);
        assert_eq!(h.count("skip"), 0);
    }

    #[test]
    fn escape_immediately_after_install_starts_cannot_surface_stale_installer_state() {
        let mut h = Harness::new(GlobalPackageManager::Npm, None);
        let start = h.output.len();
        h.write("\r\u{1b}", 180.0);
        let transition = h.output[start..].to_string();
        assert!(transition.contains("Update available: Ubume 1.0.5"));
        let last = transition.rfind("Update available").unwrap();
        assert!(!transition[last..].contains("Installing Ubume"));
        assert!(h.count("cancel") <= 1);
        assert_eq!(h.count("skip"), 0);
    }
}
