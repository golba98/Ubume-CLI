//! Replays the provider picker goldens dumped by
//! `parity/ui/panels_routing_provider_picker_model.ts`: the grouping and drill-in rows over
//! registry and generated provider lists, the table layout for every width, the window swept
//! over list lengths, selections and row budgets, and the key resolver over every key.

use serde::Deserialize;
use serde_json::{Value, json};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderConfig, ProviderId};
use ubume_term::input::Key;
use ubume_testkit::{Report, load_golden};
use ubume_ui::panels::provider_picker_model::{
    ProviderPickerCommand, ProviderPickerKeyContext, ProviderPickerMode, ProviderPickerWindow,
    ProviderPickerWindowParams, ProviderTableLayout, build_local_backend_rows,
    calculate_provider_picker_window, get_codexa_native_model_providers,
    get_initial_provider_index, get_provider_picker_help, get_provider_picker_title,
    get_table_layout, group_codexa_native_providers, local_backend_at, resolve_provider_picker_key,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderCase {
    providers: Vec<Value>,
    grouped: Vec<Value>,
    native_models: Vec<Value>,
    local_rows: Vec<Vec<Value>>,
    initial_index: Vec<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TableJson {
    provider: i64,
    model: i64,
    context: i64,
    tool: i64,
    stream: i64,
    status: i64,
    trailing_padding: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyJson {
    ctrl: bool,
    escape: bool,
    home: bool,
    end: bool,
    page_up: bool,
    page_down: bool,
    up_arrow: bool,
    down_arrow: bool,
    #[serde(rename = "return")]
    return_key: bool,
}

impl KeyJson {
    fn key(&self) -> Key {
        Key {
            ctrl: self.ctrl,
            escape: self.escape,
            home: self.home,
            end: self.end,
            page_up: self.page_up,
            page_down: self.page_down,
            up_arrow: self.up_arrow,
            down_arrow: self.down_arrow,
            return_key: self.return_key,
            ..Key::default()
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextJson {
    mode: ProviderPickerMode,
    row_count: usize,
    page_size: i64,
    selected_provider: Option<ProviderConfig>,
    selected_index: i64,
    grouped_providers: Vec<ProviderConfig>,
    codexa_native_models: Vec<ProviderConfig>,
    local_backend_row_count: usize,
    active_local_backend: LocalBackendId,
}

#[derive(Deserialize)]
struct KeyCase {
    context: ContextJson,
    commands: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelGolden {
    provider_cases: Vec<ProviderCase>,
    local_backend_at: Vec<(i64, LocalBackendId)>,
    titles: Vec<(ProviderPickerMode, String, String)>,
    table_layouts: Vec<(i64, bool, TableJson)>,
    keys: Vec<(String, KeyJson)>,
    key_cases: Vec<KeyCase>,
}

fn values(providers: &[ProviderConfig]) -> Vec<Value> {
    providers
        .iter()
        .map(|provider| serde_json::to_value(provider).unwrap_or(Value::Null))
        .collect()
}

/// A command as the reference writes it (`undefined` fields left out).
fn command_value(command: &ProviderPickerCommand) -> Value {
    match command {
        ProviderPickerCommand::None => json!({ "kind": "none" }),
        ProviderPickerCommand::Cancel => json!({ "kind": "cancel" }),
        ProviderPickerCommand::Move { delta } => json!({ "kind": "move", "delta": delta }),
        ProviderPickerCommand::Jump { index } => json!({ "kind": "jump", "index": index }),
        ProviderPickerCommand::Open { mode, index } => {
            json!({ "kind": "open", "mode": mode.id(), "index": index })
        }
        ProviderPickerCommand::Action {
            provider_id,
            action,
            local_backend,
            with_local_backend,
        } => {
            let mut value = json!({
                "kind": "action",
                "providerId": provider_id.id(),
                "action": action.id(),
                "withLocalBackend": with_local_backend,
            });
            if let (Some(backend), Some(fields)) = (local_backend, value.as_object_mut()) {
                fields.insert("localBackend".into(), json!(backend.id()));
            }
            value
        }
    }
}

#[test]
fn provider_picker_model_matches_the_reference() {
    let golden: ModelGolden = load_golden("ui", "panels_routing_provider_picker_model.json");
    let mut report = Report::default();
    let initial_ids: Vec<Option<ProviderId>> = std::iter::once(None)
        .chain(ProviderId::ALL.iter().copied().map(Some))
        .collect();
    for (index, case) in golden.provider_cases.iter().enumerate() {
        let providers: Vec<ProviderConfig> = case
            .providers
            .iter()
            .map(|provider| serde_json::from_value(provider.clone()).expect("a provider record"))
            .collect();
        let providers = &providers;
        // The records must survive the trip through the Rust type unchanged.
        report.check(
            || format!("case {index} providers round trip"),
            values(providers),
            case.providers.clone(),
        );
        let grouped = group_codexa_native_providers(providers);
        report.check(
            || format!("case {index} grouped"),
            values(&grouped),
            case.grouped.clone(),
        );
        report.check(
            || format!("case {index} native models"),
            values(&get_codexa_native_model_providers(providers)),
            case.native_models.clone(),
        );
        for (backend, want) in [LocalBackendId::LmStudio, LocalBackendId::Unsloth]
            .iter()
            .zip(&case.local_rows)
        {
            report.check(
                || format!("case {index} local rows {backend}"),
                values(&build_local_backend_rows(providers, *backend)),
                want.clone(),
            );
        }
        for (id, want) in initial_ids.iter().zip(&case.initial_index) {
            report.check(
                || format!("case {index} initial index {id:?}"),
                get_initial_provider_index(&grouped, *id),
                *want,
            );
        }
    }
    for (index, backend) in &golden.local_backend_at {
        report.check(
            || format!("local backend at {index}"),
            local_backend_at(*index),
            *backend,
        );
    }
    for (mode, title, help) in &golden.titles {
        report.check(
            || format!("title {mode}"),
            get_provider_picker_title(*mode),
            title.as_str(),
        );
        report.check(
            || format!("help {mode}"),
            get_provider_picker_help(*mode),
            help.as_str(),
        );
    }
    for (width, micro, want) in &golden.table_layouts {
        report.check(
            || format!("table layout {width} {micro}"),
            get_table_layout(*width, *micro),
            ProviderTableLayout {
                provider: want.provider,
                model: want.model,
                context: want.context,
                tool: want.tool,
                stream: want.stream,
                status: want.status,
                trailing_padding: want.trailing_padding,
            },
        );
    }
    for (index, case) in golden.key_cases.iter().enumerate() {
        let json = &case.context;
        let context = ProviderPickerKeyContext {
            mode: json.mode,
            row_count: json.row_count,
            page_size: json.page_size,
            selected_provider: json.selected_provider.as_ref(),
            selected_index: json.selected_index,
            grouped_providers: &json.grouped_providers,
            codexa_native_models: &json.codexa_native_models,
            local_backend_row_count: json.local_backend_row_count,
            active_local_backend: json.active_local_backend,
        };
        for ((input, key), want) in golden.keys.iter().zip(&case.commands) {
            let got = resolve_provider_picker_key(input, &key.key(), &context);
            report.check(
                || format!("key case {index} {input:?}"),
                command_value(&got),
                want.clone(),
            );
        }
    }
    report.finish("panels_routing_provider_picker_model");
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ranges {
    item_count: [i64; 2],
    selected_index: [i64; 2],
    available_rows: [i64; 2],
    scroll_offset: Vec<i64>,
    active_route_index: Vec<i64>,
}

#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
struct Params {
    item_count: usize,
    selected_index: i64,
    available_rows: i64,
    scroll_offset: i64,
    active_route_index: i64,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
#[serde(rename_all = "camelCase")]
struct WindowOut {
    start: usize,
    end: usize,
    capacity: usize,
    selected_index: usize,
    has_overflow: bool,
    hidden_above: usize,
    hidden_below: usize,
    show_range: bool,
    show_border: bool,
    show_title: bool,
    render_mode: String,
}

impl From<ProviderPickerWindow> for WindowOut {
    fn from(window: ProviderPickerWindow) -> WindowOut {
        WindowOut {
            start: window.start,
            end: window.end,
            capacity: window.capacity,
            selected_index: window.selected_index,
            has_overflow: window.has_overflow,
            hidden_above: window.hidden_above,
            hidden_below: window.hidden_below,
            show_range: window.show_range,
            show_border: window.show_border,
            show_title: window.show_title,
            render_mode: "compact".to_string(),
        }
    }
}

#[derive(Deserialize)]
struct WindowCase {
    params: Params,
    out: WindowOut,
}

#[derive(Deserialize)]
struct WindowGolden {
    ranges: Ranges,
    sweep: String,
    windows: Vec<WindowCase>,
}

fn encode(window: &ProviderPickerWindow) -> String {
    let digit = |value: usize| char::from_digit(value as u32, 36).unwrap_or('?');
    let bit = |value: bool| if value { '1' } else { '0' };
    [
        digit(window.start),
        digit(window.end),
        digit(window.capacity),
        digit(window.selected_index),
        bit(window.has_overflow),
        digit(window.hidden_above),
        digit(window.hidden_below),
        bit(window.show_range),
        bit(window.show_border),
        bit(window.show_title),
    ]
    .iter()
    .collect()
}

#[test]
fn provider_picker_window_matches_the_reference() {
    let golden: WindowGolden = load_golden("ui", "panels_routing_provider_picker_window.json");
    let ranges = &golden.ranges;
    let mut report = Report::default();
    let mut offset = 0;
    for item_count in ranges.item_count[0]..=ranges.item_count[1] {
        for selected_index in ranges.selected_index[0]..=ranges.selected_index[1] {
            for available_rows in ranges.available_rows[0]..=ranges.available_rows[1] {
                for &scroll_offset in &ranges.scroll_offset {
                    for &active_route_index in &ranges.active_route_index {
                        let params = ProviderPickerWindowParams {
                            item_count: item_count as usize,
                            selected_index,
                            available_rows,
                            scroll_offset,
                            active_route_index,
                        };
                        let got = encode(&calculate_provider_picker_window(params));
                        let want = golden.sweep.get(offset..offset + 10).unwrap_or("");
                        offset += 10;
                        report.check(|| format!("{params:?}"), got.as_str(), want);
                    }
                }
            }
        }
    }
    report.check(|| "sweep length".to_string(), offset, golden.sweep.len());
    for case in &golden.windows {
        let params = case.params;
        let got = calculate_provider_picker_window(ProviderPickerWindowParams {
            item_count: params.item_count,
            selected_index: params.selected_index,
            available_rows: params.available_rows,
            scroll_offset: params.scroll_offset,
            active_route_index: params.active_route_index,
        });
        report.check(
            || format!("window {params:?}"),
            WindowOut::from(got),
            case.out.clone(),
        );
    }
    report.finish("panels_routing_provider_picker_window");
}
