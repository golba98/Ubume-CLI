//! Replays the goldens dumped by `parity/ui/panels_routing_sign_in_panels.ts`: the auth panel,
//! the permissions panel and the provider setup prompt as the reference's Ink drew them, cell
//! for cell, with the callbacks after every key.

mod panel_support;
mod panels_routing_support;

use panel_support::{Driven, InkInput, check_frame, theme};
use panels_routing_support::{PanelLayoutJson, mode};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::codex::codex_auth::CodexAuthProbeResult;
use ubume_core::config::runtime_types::{ResolvedRuntimeConfig, RuntimeConfig};
use ubume_core::time::Zone;
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::auth_panel::{self, AuthPanelAction, AuthPanelProps, AuthPanelProvider};
use ubume_ui::panels::permissions_panel::{PermissionsPanel, PermissionsPanelEvent};
use ubume_ui::panels::provider_setup_prompt::{ProviderSetupEvent, ProviderSetupPrompt};
use ubume_ui::panels::selection_panel::{SelectionPanelAction, SelectionPanelState};

fn layout_of(json: &Option<PanelLayoutJson>) -> Option<PanelLayout> {
    json.as_ref().map(|panel| PanelLayout {
        mode: mode(&panel.mode),
        available_rows: panel.available_rows,
        available_cols: panel.available_cols,
    })
}

#[derive(Deserialize)]
struct Recorded {
    frame: String,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct StepFrame {
    write: Option<String>,
    wait: f64,
    frame: String,
    calls: Vec<Value>,
}

// ─── Auth panel ──────────────────────────────────────────────────────────────

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ProviderJson {
    label: String,
    auth_label: String,
    status_message: String,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AuthPropsJson {
    provider: ProviderJson,
    auth_preference: String,
    auth_status: CodexAuthProbeResult,
    auth_status_busy: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AuthCase {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: Option<PanelLayoutJson>,
    props: AuthPropsJson,
    offset: i32,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct AuthGolden {
    cases: Vec<AuthCase>,
}

#[derive(Clone)]
struct Auth {
    provider: AuthPanelProvider,
    preference: String,
    status: CodexAuthProbeResult,
    busy: bool,
    layout: Option<PanelLayout>,
    zone: Zone,
}

impl Auth {
    fn props(&self, focused: bool) -> AuthPanelProps<'_> {
        AuthPanelProps {
            provider: &self.provider,
            auth_preference: &self.preference,
            auth_status: &self.status,
            auth_status_busy: self.busy,
            panel_layout: self.layout,
            zone: self.zone,
            focused,
        }
    }
}

impl Driven for Auth {
    fn key(
        &mut self,
        _rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        auth_panel::input(input, key, &self.props(focused))
            .into_iter()
            .map(|action| match action {
                AuthPanelAction::SetPreference(value) => json!({ "preference": value }),
                AuthPanelAction::RefreshAuthStatus => json!("refresh"),
                AuthPanelAction::Close => json!("close"),
            })
            .collect()
    }
}

#[test]
fn auth_panel_frames_and_keys_match_the_reference() {
    let golden: AuthGolden = load_golden("ui", "panels_routing_auth_panel.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let mut auth = Auth {
            provider: AuthPanelProvider {
                label: case.props.provider.label.clone(),
                auth_label: case.props.provider.auth_label.clone(),
                status_message: case.props.provider.status_message.clone(),
            },
            preference: case.props.auth_preference.clone(),
            status: case.props.auth_status.clone(),
            busy: case.props.auth_status_busy,
            layout: layout_of(&case.panel_layout),
            zone: Zone::fixed_minutes(case.offset),
        };
        let mut ink = InkInput::new();
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &auth_panel::view(&auth.props(ink.focused), theme),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let calls = ink.step(&mut auth, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &auth_panel::view(&auth.props(ink.focused), theme),
                case.columns,
                &step.frame,
            );
        }
    }
    report.finish("panels_routing_auth_panel");
}

// ─── Permissions panel ───────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PermissionsCase {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: Option<PanelLayoutJson>,
    runtime: RuntimeConfig,
    resolved: ResolvedRuntimeConfig,
    provider_managed: Option<bool>,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct PermissionsGolden {
    cases: Vec<PermissionsCase>,
}

#[derive(Clone)]
struct Permissions {
    panel: PermissionsPanel,
    state: SelectionPanelState,
    layout: Option<PanelLayout>,
}

impl Permissions {
    fn effects(&mut self) {
        let props = self.panel.props(true);
        self.state.sync_effects(&props, self.layout.as_ref());
    }
}

impl Driven for Permissions {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.panel.props(focused);
        self.state
            .input(
                &rendered.state,
                input,
                key,
                &props,
                rendered.layout.as_ref(),
            )
            .into_iter()
            .filter_map(|action| self.panel.event(action))
            .map(|event| match event {
                PermissionsPanelEvent::Select(action) => json!({ "select": action.id() }),
                PermissionsPanelEvent::Cancel => json!("cancel"),
            })
            .collect()
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.effects();
        Vec::new()
    }
}

#[test]
fn permissions_panel_frames_and_keys_match_the_reference() {
    let golden: PermissionsGolden = load_golden("ui", "panels_routing_permissions_panel.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let panel = PermissionsPanel::new(
            &case.runtime,
            &case.resolved,
            case.provider_managed.unwrap_or(false),
        );
        let state = panel.state();
        let mut picker = Permissions {
            panel,
            state,
            layout: layout_of(&case.panel_layout),
        };
        picker.effects();
        let mut ink = InkInput::new();
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        let draw = |picker: &Permissions, focused: bool| {
            picker
                .panel
                .view(&picker.state, theme, picker.layout.as_ref(), focused)
        };
        check_frame(
            &mut report,
            || what("initial"),
            &draw(&picker, ink.focused),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let calls = ink.step(&mut picker, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &draw(&picker, ink.focused),
                case.columns,
                &step.frame,
            );
        }
    }
    report.finish("panels_routing_permissions_panel");
}

// ─── Provider setup prompt ───────────────────────────────────────────────────

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SetupPropsJson {
    provider_label: String,
    executable: String,
    install_command: Option<String>,
    setup_command: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetupCase {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    panel_layout: Option<PanelLayoutJson>,
    props: SetupPropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct SetupGolden {
    cases: Vec<SetupCase>,
}

#[derive(Clone)]
struct Setup {
    prompt: ProviderSetupPrompt,
    state: SelectionPanelState,
    layout: Option<PanelLayout>,
}

impl Setup {
    fn effects(&mut self) {
        let props = self.prompt.props(true);
        self.state.sync_effects(&props, self.layout.as_ref());
    }
}

impl Driven for Setup {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.prompt.props(focused);
        self.state
            .input(
                &rendered.state,
                input,
                key,
                &props,
                rendered.layout.as_ref(),
            )
            .into_iter()
            .filter_map(|action: SelectionPanelAction| self.prompt.event(action))
            .map(|event| match event {
                ProviderSetupEvent::Install => json!("install"),
                ProviderSetupEvent::Cancel => json!("cancel"),
            })
            .collect()
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.effects();
        Vec::new()
    }
}

#[test]
fn provider_setup_prompt_frames_and_keys_match_the_reference() {
    let golden: SetupGolden = load_golden("ui", "panels_routing_provider_setup_prompt.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} {step}",
                case.name, case.theme, case.cols, case.rows
            )
        };
        let prompt = ProviderSetupPrompt::new(
            &case.props.provider_label,
            &case.props.executable,
            case.props.install_command.as_deref(),
            &case.props.setup_command,
        );
        let state = prompt.state();
        let mut setup = Setup {
            prompt,
            state,
            layout: layout_of(&case.panel_layout),
        };
        setup.effects();
        let mut ink = InkInput::new();
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        let draw = |setup: &Setup, focused: bool| {
            setup
                .prompt
                .view(&setup.state, theme, setup.layout.as_ref(), focused)
        };
        check_frame(
            &mut report,
            || what("initial"),
            &draw(&setup, ink.focused),
            case.columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            let calls = ink.step(&mut setup, step.write.as_deref(), step.wait);
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &draw(&setup, ink.focused),
                case.columns,
                &step.frame,
            );
        }
    }
    report.finish("panels_routing_provider_setup_prompt");
}
