//! Replays the provider picker goldens dumped by `parity/ui/panels_routing_provider_picker.ts`:
//! every frame the reference's Ink drew, cell for cell, with the callbacks after every key,
//! the props changes made while the picker is open, and the reference's own test cases.

mod panel_support;
mod panels_routing_support;

use std::collections::BTreeMap;

use panel_support::{Driven, InkInput, check_frame, theme};
use panels_routing_support::{ContextsJson, LayoutJson, PanelLayoutJson, mode, picker_layout};
use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderConfig, ProviderId};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::PanelLayout;
use ubume_ui::panels::model_picker_screen::PickerLayout;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses, ProviderPickerEvent,
    ProviderPickerProps, ProviderPickerState, view,
};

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

fn replay(file: &str, name: &str) {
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
        let statuses = props.statuses();
        let state = ProviderPickerState::new(
            &props.props(&statuses, true),
            props.initial_provider_id,
            &layout,
        );
        let mut picker = Picker {
            state,
            props,
            layout,
        };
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
                let statuses = picker.props.statuses();
                let props = picker.props.props(&statuses, ink.focused);
                picker.state.sync(&props, &picker.layout);
            }
            let calls = ink.step(&mut picker, step.write.as_deref(), step.wait);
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
    }
    eprintln!("{name}: {live_differs} recorded frames differ in the live instance's cached layout");
    report.finish(name);
}

#[test]
fn provider_picker_frames_match_the_reference() {
    replay(
        "panels_routing_provider_picker_frames.json",
        "panels_routing_provider_picker_frames",
    );
}

#[test]
fn provider_picker_keys_match_the_reference() {
    replay(
        "panels_routing_provider_picker_keys.json",
        "panels_routing_provider_picker_keys",
    );
}

#[test]
fn provider_picker_named_sequences_match_the_reference() {
    replay(
        "panels_routing_provider_picker_named.json",
        "panels_routing_provider_picker_named",
    );
}

#[test]
fn provider_picker_follows_props_changes_like_the_reference() {
    replay(
        "panels_routing_provider_picker_changes.json",
        "panels_routing_provider_picker_changes",
    );
}
