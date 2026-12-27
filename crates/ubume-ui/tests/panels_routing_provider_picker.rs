//! Replays the provider picker goldens dumped by `parity/ui/panels_routing_provider_picker.ts`:
//! every frame the reference's Ink drew, cell for cell, with the callbacks after every key,
//! the props changes made while the picker is open, and the reference's own test cases.
//!
//! What the keys do is also recorded apart from the frames, in `snapshots/ui/provider_picker`,
//! and typed again from that recording alone.

#[path = "panels_routing_support/keys.rs"]
mod keys;
mod panel_support;
mod panels_routing_support;

use std::collections::BTreeMap;

use panel_support::{Driven, InkInput, check_frame, theme};
use panels_routing_support::{ContextsJson, LayoutJson, PanelLayoutJson, mode, picker_layout};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderBackendType, ProviderConfig, ProviderId, ProviderRouteMode,
};
use ubume_term::input::Key;
use ubume_testkit::{KeyCase, Report, load_golden, rerun_keys};
use ubume_ui::layout::{LayoutMode, PanelLayout};
use ubume_ui::panels::model_picker_screen::PickerLayout;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses, ProviderPickerEvent,
    ProviderPickerProps, ProviderPickerState, view,
};
use ubume_ui::panels::provider_picker_model::{ProviderPickerMode, local_backend_at};

#[derive(Deserialize, Clone)]
struct StatusJson {
    state: String,
    label: String,
}

impl StatusJson {
    fn status(&self) -> LocalBackendStatus {
        LocalBackendStatus {
            state: LocalBackendState::from_id(&self.state)
                .unwrap_or_else(|| panic!("unknown state {}", self.state)),
            label: self.label.clone(),
        }
    }
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PropsJson {
    providers: Vec<ProviderConfig>,
    initial_provider_id: Option<ProviderId>,
    active_local_backend: Option<LocalBackendId>,
    local_backend_statuses: Option<BTreeMap<String, StatusJson>>,
    local_selection_message: Option<String>,
    available_rows: Option<usize>,
    panel_layout: Option<PanelLayoutJson>,
    debug: Option<bool>,
}

impl PropsJson {
    fn statuses(&self) -> LocalBackendStatuses {
        let get = |name: &str| {
            self.local_backend_statuses
                .as_ref()
                .and_then(|map| map.get(name))
                .map(StatusJson::status)
        };
        LocalBackendStatuses {
            lm_studio: get("lm-studio"),
            unsloth: get("unsloth"),
        }
    }

    fn props<'a>(
        &'a self,
        statuses: &'a LocalBackendStatuses,
        focused: bool,
    ) -> ProviderPickerProps<'a> {
        ProviderPickerProps {
            providers: &self.providers,
            active_local_backend: self
                .active_local_backend
                .unwrap_or(LocalBackendId::LmStudio),
            local_backend_statuses: statuses,
            local_selection_message: self.local_selection_message.as_deref(),
            focused,
            debug_layout: self.debug.unwrap_or(false),
        }
    }

    /// The picker's surroundings: the recorded ones, with the explicit props the reference's
    /// tests pass in place of the shell's.
    fn layout(&self, layout: &LayoutJson, contexts: Option<&ContextsJson>) -> PickerLayout {
        let mut picker = picker_layout(layout, contexts);
        if let Some(rows) = self.available_rows {
            picker.available_rows = Some(rows);
        }
        if let Some(panel) = &self.panel_layout {
            picker.panel_layout = Some(PanelLayout {
                mode: mode(&panel.mode),
                available_rows: panel.available_rows,
                available_cols: panel.available_cols,
            });
        }
        picker
    }
}

/// New props given to the open picker.
#[derive(Deserialize)]
struct Rerender {
    columns: usize,
    layout: LayoutJson,
    contexts: Option<ContextsJson>,
    props: PropsJson,
}

#[derive(Deserialize)]
struct Recorded {
    frame: String,
    live: Option<String>,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct StepFrame {
    rerender: Option<Rerender>,
    write: Option<String>,
    wait: f64,
    frame: String,
    live: Option<String>,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    theme: String,
    cols: usize,
    rows: usize,
    columns: usize,
    shell: bool,
    layout: LayoutJson,
    contexts: Option<ContextsJson>,
    props: PropsJson,
    initial: Recorded,
    frames: Vec<StepFrame>,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Clone)]
struct Picker {
    state: ProviderPickerState,
    props: PropsJson,
    layout: PickerLayout,
}

fn calls_of(events: Vec<ProviderPickerEvent>) -> Vec<Value> {
    events
        .into_iter()
        .map(|event| match event {
            ProviderPickerEvent::Action {
                provider_id,
                action,
                local_backend,
                with_local_backend,
            } => {
                let mut args = vec![json!(provider_id.id()), json!(action.id())];
                if with_local_backend {
                    args.push(local_backend.map_or(Value::Null, |backend| json!(backend.id())));
                }
                json!({ "action": args })
            }
            ProviderPickerEvent::Cancel => json!("cancel"),
            ProviderPickerEvent::LocalBackendsOpen => json!("open"),
            ProviderPickerEvent::LocalBackendsLeave => json!("leave"),
        })
        .collect()
}

impl Driven for Picker {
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
        let statuses = rendered.props.statuses();
        let props = rendered.props.props(&statuses, focused);
        calls_of(
            self.state
                .input(&rendered.state, input, key, &props, &rendered.layout),
        )
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<Value> {
        self.state.sync_effects(&self.layout);
        Vec::new()
    }
}

fn draw(picker: &Picker, focused: bool, theme: &ubume_ui::theme::Theme) -> ubume_layout::Element {
    let statuses = picker.props.statuses();
    view(
        &picker.props.props(&statuses, focused),
        &picker.state,
        theme,
        &picker.layout,
    )
}

// ─── What the keys do ────────────────────────────────────────────────────────

/// What a person could notice changing in the open picker.
fn picker_state(picker: &Picker) -> Value {
    let state = &picker.state;
    let selected = state.rows().get(state.index).map(|provider| {
        // Both rows of the Local list are the Local provider; the backend tells them apart.
        if state.mode == ProviderPickerMode::LocalBackends {
            format!("local:{}", local_backend_at(state.index as i64).id())
        } else {
            provider.id.id().to_string()
        }
    });
    json!({
        "list": state.mode.id(),
        "at": state.index,
        "of": state.rows().len(),
        "provider": selected,
        "scroll": state.scroll_offset,
    })
}

/// A provider as one word list, `openai active default`: all of it that a key looks at.
fn provider_json(provider: &ProviderConfig) -> Value {
    let mut text = provider.id.id().to_string();
    if provider.is_active_route {
        text.push_str(" active");
    }
    if provider.is_default {
        text.push_str(" default");
    }
    if !provider.enabled {
        text.push_str(" off");
    }
    json!(text)
}

fn provider_from(value: &Value) -> ProviderConfig {
    let mut words = value.as_str().expect("a provider").split(' ');
    let id = words.next().and_then(ProviderId::from_id).expect("an id");
    let flags: Vec<&str> = words.collect();
    ProviderConfig {
        id,
        display_name: id.id().to_string(),
        current_model: String::new(),
        context_length_label: None,
        context_length_source: None,
        capability_profile: None,
        backend_type: ProviderBackendType::OpenaiApiKey,
        route_mode: ProviderRouteMode::InUbume,
        enabled: !flags.contains(&"off"),
        status_label: String::new(),
        launch_command: None,
        is_default: flags.contains(&"default"),
        is_active_route: flags.contains(&"active"),
        route_unavailable_reason: None,
        route_diagnostics: None,
    }
}

/// What of the props and the surroundings changes what a key does.
fn props_json(picker: &Picker) -> Value {
    let props = &picker.props;
    let geometry = picker.layout.geometry(42, 30);
    let mut value = json!({
        "providers": props.providers.iter().map(provider_json).collect::<Vec<_>>(),
        "rows": geometry.panel_layout.available_rows,
    });
    if let Some(id) = props.initial_provider_id {
        value["initial"] = json!(id.id());
    }
    if let Some(backend) = props.active_local_backend {
        value["local"] = json!(backend.id());
    }
    value
}

fn picker_from(value: &Value) -> (PropsJson, PickerLayout) {
    let props = PropsJson {
        providers: value["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .map(provider_from)
            .collect(),
        initial_provider_id: value["initial"]
            .as_str()
            .map(|id| ProviderId::from_id(id).expect("an id")),
        active_local_backend: value["local"]
            .as_str()
            .map(|id| LocalBackendId::from_id(id).expect("a backend")),
        local_backend_statuses: None,
        local_selection_message: None,
        available_rows: None,
        panel_layout: None,
        debug: None,
    };
    let layout = PickerLayout {
        panel_layout: Some(PanelLayout {
            mode: LayoutMode::Regular,
            available_rows: value["rows"].as_u64().expect("rows") as usize,
            available_cols: 80,
        }),
        ..PickerLayout::default()
    };
    (props, layout)
}

fn open(props: PropsJson, layout: PickerLayout) -> Picker {
    let statuses = props.statuses();
    let state = ProviderPickerState::new(
        &props.props(&statuses, true),
        props.initial_provider_id,
        &layout,
    );
    Picker {
        state,
        props,
        layout,
    }
}

fn apply(picker: &mut Picker, focused: bool) {
    let statuses = picker.props.statuses();
    let props = picker.props.props(&statuses, focused);
    picker.state.sync(&props, &picker.layout);
}

fn type_again(case: &KeyCase) -> KeyCase {
    let (props, layout) = picker_from(&case.props);
    let changes = case.props["changes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    keys::rerun(
        case,
        open(props, layout),
        picker_state,
        |picker, ink, step| {
            for change in changes
                .iter()
                .filter(|change| change["step"] == json!(step))
            {
                (picker.props, picker.layout) = picker_from(change);
                apply(picker, ink.focused);
            }
        },
    )
}

fn replay(file: &str, name: &str, folder: &str) {
    let mut cases = Vec::new();
    let golden: Golden = load_golden("ui", file);
    let mut report = Report::default();
    let mut live_differs = 0;
    for case in &golden.cases {
        live_differs += usize::from(case.initial.live.is_some());
        live_differs += case
            .frames
            .iter()
            .filter(|step| step.live.is_some())
            .count();
        let theme = theme(&case.theme);
        let what = |step: &str| {
            format!(
                "{} {} {}x{} shell={} {step}",
                case.name, case.theme, case.cols, case.rows, case.shell
            )
        };
        let props = case.props.clone();
        let layout = props.layout(&case.layout, case.contexts.as_ref());
        let mut picker = open(props, layout);
        let mut recorded = KeyCase {
            case: what("").trim_end().to_string(),
            props: props_json(&picker),
            calls: Vec::new(),
            state: picker_state(&picker),
            steps: Vec::new(),
        };
        let mut changes = Vec::new();
        let mut ink = InkInput::new();
        let mut columns = case.columns;
        report.check(
            || what("initial calls"),
            Vec::<Value>::new(),
            case.initial.calls.clone(),
        );
        check_frame(
            &mut report,
            || what("initial"),
            &draw(&picker, ink.focused, theme),
            columns,
            &case.initial.frame,
        );
        for (index, step) in case.frames.iter().enumerate() {
            if let Some(rerender) = &step.rerender {
                picker.props = rerender.props.clone();
                picker.layout = picker
                    .props
                    .layout(&rerender.layout, rerender.contexts.as_ref());
                columns = rerender.columns;
                let mut change = props_json(&picker);
                change["step"] = json!(index);
                changes.push(change);
                apply(&mut picker, ink.focused);
            }
            let calls = ink.step(&mut picker, step.write.as_deref(), step.wait);
            recorded.steps.push(keys::step(
                step.write.as_deref(),
                step.wait,
                calls.clone(),
                picker_state(&picker),
            ));
            report.check(
                || what(&format!("calls after step {index} {:?}", step.write)),
                calls,
                step.calls.clone(),
            );
            check_frame(
                &mut report,
                || what(&format!("frame after step {index} {:?}", step.write)),
                &draw(&picker, ink.focused, theme),
                columns,
                &step.frame,
            );
        }
        if !changes.is_empty() {
            recorded.props["changes"] = Value::Array(changes);
        }
        cases.push(recorded);
    }
    eprintln!("{name}: {live_differs} recorded frames differ in the live instance's cached layout");
    report.finish(name);
    keys::record(folder, &cases);
    rerun_keys(folder, "keys", type_again);
}

#[test]
fn provider_picker_frames_match_the_reference() {
    replay(
        "panels_routing_provider_picker_frames.json",
        "panels_routing_provider_picker_frames",
        "ui/provider_picker/opening",
    );
}

#[test]
fn provider_picker_keys_match_the_reference() {
    replay(
        "panels_routing_provider_picker_keys.json",
        "panels_routing_provider_picker_keys",
        "ui/provider_picker",
    );
}

#[test]
fn provider_picker_named_sequences_match_the_reference() {
    replay(
        "panels_routing_provider_picker_named.json",
        "panels_routing_provider_picker_named",
        "ui/provider_picker/named",
    );
}

#[test]
fn provider_picker_follows_props_changes_like_the_reference() {
    replay(
        "panels_routing_provider_picker_changes.json",
        "panels_routing_provider_picker_changes",
        "ui/provider_picker/changes",
    );
}
