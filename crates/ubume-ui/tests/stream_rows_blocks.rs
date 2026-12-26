//! Replays the goldens dumped by `parity/ui/stream_rows_blocks.ts`: burst compaction, the
//! collection of a run's stream events, the rows of every block kind, the action rows with one
//! field changed at a time, the summary card, recorded answers, and the grouping of events into
//! render items (opacity, run phase, the startup intro item).

mod stream_rows_support;

use serde_json::{Value, json};
use stream_rows_support::{decode_event, decode_render_item, empty_env, encode_rows};
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_core::env::{Env, Platform};
use ubume_core::session::types::{
    AssistantEvent, RunEvent, RunProgressBlock, RunResponseSegment, RunToolActivity, TimelineEvent,
    UiState,
};
use ubume_json::Tri;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::{Layout, LayoutMode, StartupHeaderMode};
use ubume_ui::render::startup_logo_layout::StartupLogoSize;
use ubume_ui::rows::Tone;
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::cards::TurnRenderItem;
use ubume_ui::timeline::measure::event_rows::StandaloneTimelineEvent;
use ubume_ui::timeline::measure::stable_snapshot::RenderTimelineItem;
use ubume_ui::timeline::measure::startup_branding_rows::IntroRenderTimelineItem;
use ubume_ui::timeline::measure::stream_rows::{
    ActionRowsParams, ActionSummaryRowsParams, StreamEvent, StreamEventRowsParams,
    build_action_event_rows, build_action_summary_rows, build_recorded_answer_rows,
    build_stream_event_rows, collect_stream_events, compact_action_bursts,
};
use ubume_ui::timeline::timeline_items::{
    IntroItemParams, TimelineItem, build_active_render_items, build_intro_render_item,
    build_static_render_items, build_timeline_items, create_turn_opacity_resolver,
    format_auth_label, get_active_turn_id, get_running_turn_ids, is_busy_ui_state,
    is_standalone_event, resolve_turn_opacity,
};
use ubume_ui::timeline::turn_group::resolve_turn_run_phase;

fn from_value<T: serde::de::DeserializeOwned>(value: &Value) -> T {
    match serde_json::from_value(value.clone()) {
        Ok(value) => value,
        Err(error) => panic!("does not decode ({error}): {value}"),
    }
}

fn tone(value: &Value) -> Tone {
    from_value(value)
}

fn stream_event(value: &Value) -> StreamEvent {
    let stream_seq = value["streamSeq"].as_u64().expect("streamSeq");
    match value["kind"].as_str().expect("kind") {
        "thinking" => StreamEvent::Thinking {
            stream_seq,
            block: from_value::<RunProgressBlock>(&value["block"]),
        },
        "action" => StreamEvent::Action {
            stream_seq,
            tool: from_value::<RunToolActivity>(&value["tool"]),
        },
        "response" => StreamEvent::Response {
            stream_seq,
            segment: from_value::<RunResponseSegment>(&value["segment"]),
        },
        "plan" => StreamEvent::Plan {
            stream_seq,
            plan_text: value["planText"].as_str().expect("planText").to_string(),
            approved: value["approved"].as_bool().expect("approved"),
        },
        other => panic!("unknown event kind {other}"),
    }
}

/// How the parity script describes a stream event.
fn describe_event(event: &StreamEvent) -> Value {
    match event {
        StreamEvent::Thinking { stream_seq, block } => {
            json!([
                "thinking",
                stream_seq,
                block.id,
                block.text,
                block.status.id()
            ])
        }
        StreamEvent::Action { stream_seq, tool } => json!(["action", stream_seq, tool.id]),
        StreamEvent::Response {
            stream_seq,
            segment,
        } => json!([
            "response",
            stream_seq,
            segment.id,
            segment.status.id(),
            segment.text()
        ]),
        StreamEvent::Plan {
            stream_seq,
            plan_text,
            approved,
        } => json!(["plan", stream_seq, plan_text, approved]),
        StreamEvent::ActionSummary {
            stream_seq,
            id,
            label,
            count,
        } => json!(["actionSummary", stream_seq, id, label, count]),
    }
}

fn turn_item(value: &Value, runtime: &Value) -> TurnRenderItem {
    match decode_render_item(value, runtime) {
        RenderTimelineItem::Turn(item) => *item,
        _ => panic!("not a turn item"),
    }
}

fn event_identity(event: &StandaloneTimelineEvent) -> (i64, &'static str) {
    match event {
        StandaloneTimelineEvent::System(event) => (event.id, "system"),
        StandaloneTimelineEvent::Error(event) => (event.id, "error"),
        StandaloneTimelineEvent::Shell(event) => (event.id, "shell"),
    }
}

fn describe_item(item: &RenderTimelineItem) -> Value {
    match item {
        RenderTimelineItem::Turn(item) => json!([
            "turn",
            item.key,
            item.padded,
            item.item.turn_id,
            item.item.turn_index,
            item.item.user.as_ref().map(|user| user.id),
            item.item.run.as_ref().map(|run| run.id),
            item.item.assistant.as_ref().map(|assistant| assistant.id),
            item.render_state.opacity.id(),
            item.render_state.question,
            item.render_state.run_phase.id(),
        ]),
        RenderTimelineItem::Event(item) => {
            let (id, kind) = event_identity(&item.event);
            json!(["event", item.key, item.padded, id, kind])
        }
        RenderTimelineItem::Intro(item) => json!(["intro", item.key, item.padded]),
    }
}

#[test]
fn burst_compaction_matches_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_small.json");
    let mut report = Report::default();
    for (index, case) in golden["bursts"]
        .as_array()
        .expect("bursts")
        .iter()
        .enumerate()
    {
        let events: Vec<StreamEvent> = case["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(stream_event)
            .collect();
        let verbose = case["verbose"].as_bool().expect("verbose");
        let finalized = case["finalized"].as_bool().expect("finalized");
        let got: Vec<Value> = compact_action_bursts(events, verbose, finalized)
            .iter()
            .map(describe_event)
            .collect();
        report.check(
            || format!("burst case {index} (verbose {verbose}, finalized {finalized})"),
            Value::Array(got),
            case["out"].clone(),
        );
    }
    report.finish("burst compaction");
}

#[test]
fn summary_cards_match_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_small.json");
    let mut report = Report::default();
    for (index, case) in golden["summaries"]
        .as_array()
        .expect("summaries")
        .iter()
        .enumerate()
    {
        let mut caches = TimelineMeasureCaches::new();
        for (call_number, call) in case["calls"].as_array().expect("calls").iter().enumerate() {
            let event = &call["event"];
            let params = &call["params"];
            let rows = build_action_summary_rows(
                &mut caches,
                &ActionSummaryRowsParams {
                    key_prefix: params["keyPrefix"].as_str().expect("keyPrefix"),
                    width: params["width"].as_u64().expect("width") as usize,
                    id: event["id"].as_str().expect("id"),
                    label: event["label"].as_str().expect("label"),
                    count: event["count"].as_u64().expect("count") as usize,
                    border_tone: tone(&params["borderTone"]),
                },
            );
            report.check(
                || format!("summary case {index} call {call_number}: {call}"),
                encode_rows(&rows),
                call["rows"].clone(),
            );
        }
    }
    report.finish("summary cards");
}

#[test]
fn turn_opacity_matches_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_small.json");
    let mut report = Report::default();
    for (index, case) in golden["opacity"]
        .as_array()
        .expect("opacity")
        .iter()
        .enumerate()
    {
        let turn_ids: Vec<i64> = case["turnIds"]
            .as_array()
            .expect("turnIds")
            .iter()
            .map(|id| id.as_i64().expect("id"))
            .collect();
        let resolver = create_turn_opacity_resolver(&turn_ids);
        for probe in case["probes"].as_array().expect("probes") {
            let turn_id = probe["turnId"].as_i64().expect("turnId");
            let active = probe["activeTurnId"].as_i64();
            report.check(
                || format!("opacity case {index}: {turn_ids:?} turn {turn_id} active {active:?}"),
                resolver.resolve(turn_id, active).id(),
                probe["resolved"].as_str().expect("resolved"),
            );
            report.check(
                || {
                    format!(
                        "direct opacity case {index}: {turn_ids:?} turn {turn_id} active {active:?}"
                    )
                },
                resolve_turn_opacity(&turn_ids, turn_id, active).id(),
                probe["direct"].as_str().expect("direct"),
            );
        }
    }
    report.finish("turn opacity");
}

/// A `TimelineItem` or the intro item as the golden's JSON.
fn intro_value(item: &IntroRenderTimelineItem) -> Value {
    let intro = &item.intro;
    let mut map = serde_json::Map::new();
    let mut put = |key: &str, value: Value| {
        map.insert(key.to_string(), value);
    };
    let tri = |value: &Tri<String>| match value {
        Tri::Absent => None,
        Tri::Null => Some(Value::Null),
        Tri::Value(text) => Some(json!(text)),
    };
    put("version", json!(intro.version));
    put("layoutMode", json!(intro.layout_mode.as_str()));
    if let Some(mode) = intro.startup_header_mode {
        put("startupHeaderMode", json!(mode.as_str()));
    }
    put("authLabel", json!(intro.auth_label));
    put("workspaceLabel", json!(intro.workspace_label));
    for (key, value) in [
        ("providerLabel", &intro.provider_label),
        ("modelLabel", &intro.model_label),
        ("startupModelLabel", &intro.startup_model_label),
        ("usageLabel", &intro.usage_label),
        ("workspacePath", &intro.workspace_path),
    ] {
        if let Some(value) = tri(value) {
            put(key, value);
        }
    }
    if let Some(line) = intro.middle_line {
        put("middleLine", json!(line.id()));
    }
    if let Some(style) = intro.logo_style {
        put("logoStyle", json!(style.id()));
    }
    match &intro.logo_size {
        Tri::Absent => {}
        Tri::Null => put("logoSize", Value::Null),
        Tri::Value(size) => put(
            "logoSize",
            json!({"columns": size.columns, "rows": size.rows, "gap": size.gap}),
        ),
    }
    if let Some(layout) = &intro.header_layout {
        put(
            "headerLayout",
            serde_json::to_value(layout).expect("layout"),
        );
    }
    json!({"key": item.key, "type": "intro", "padded": item.padded, "intro": Value::Object(map)})
}

fn optional_text(params: &Value, key: &str) -> Option<String> {
    params[key].as_str().map(str::to_string)
}

fn tri_param(params: &Value, key: &str) -> Tri<String> {
    match params.get(key) {
        None => Tri::Absent,
        Some(Value::Null) => Tri::Null,
        Some(value) => Tri::Value(value.as_str().unwrap_or("").to_string()),
    }
}

#[test]
fn intro_items_match_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_small.json");
    let mut report = Report::default();
    for (index, case) in golden["intros"]
        .as_array()
        .expect("intros")
        .iter()
        .enumerate()
    {
        let params = &case["params"];
        let env = match case["channel"].as_str() {
            Some(channel) => Env::from_pairs(Platform::Linux, [("UBUME_CHANNEL", channel)]),
            None => empty_env(),
        };
        let auth_state = CodexAuthState::from_id(params["authState"].as_str().expect("auth"))
            .expect("auth state");
        let item = build_intro_render_item(
            IntroItemParams {
                auth_state,
                workspace_label: params["workspaceLabel"]
                    .as_str()
                    .expect("label")
                    .to_string(),
                layout: Layout {
                    cols: params["layout"]["cols"].as_u64().expect("cols") as usize,
                    rows: params["layout"]["rows"].as_u64().expect("rows") as usize,
                    mode: match params["layout"]["mode"].as_str() {
                        Some("compact") => LayoutMode::Compact,
                        Some("regular") => LayoutMode::Regular,
                        _ => LayoutMode::Expanded,
                    },
                },
                startup_header_mode: match params["startupHeaderMode"].as_str() {
                    Some("large") => Some(StartupHeaderMode::Large),
                    Some("compact") => Some(StartupHeaderMode::Compact),
                    Some("tiny") => Some(StartupHeaderMode::Tiny),
                    _ => None,
                },
                provider_label: optional_text(params, "providerLabel"),
                model_label: optional_text(params, "modelLabel"),
                middle_line: params["middleLine"]
                    .as_str()
                    .and_then(StartupHeaderMiddleLine::from_id),
                startup_model_label: tri_param(params, "startupModelLabel"),
                usage_label: tri_param(params, "usageLabel"),
                workspace_path: optional_text(params, "workspacePath"),
                logo_style: params["logoStyle"]
                    .as_str()
                    .and_then(StartupLogoStyle::from_id),
                logo_size: match params.get("logoSize") {
                    None => Tri::Absent,
                    Some(Value::Null) => Tri::Null,
                    Some(size) => Tri::Value(from_value::<StartupLogoSize>(size)),
                },
                header_layout: None,
            },
            &env,
        );
        report.check(
            || format!("intro case {index}: {params}"),
            intro_value(&item),
            case["item"].clone(),
        );
        report.check(
            || format!("auth label case {index}"),
            format_auth_label(auth_state),
            case["authLabel"].as_str().expect("authLabel").to_string(),
        );
    }
    report.finish("intro items");
}

#[test]
fn action_rows_match_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_actions.json");
    let mut report = Report::default();
    for (index, case) in golden["actions"]
        .as_array()
        .expect("actions")
        .iter()
        .enumerate()
    {
        let mut caches = TimelineMeasureCaches::new();
        for (call_number, call) in case["calls"].as_array().expect("calls").iter().enumerate() {
            let tool: RunToolActivity = from_value(&call["tool"]);
            let params = &call["params"];
            let rows = build_action_event_rows(
                &mut caches,
                &ActionRowsParams {
                    key_prefix: params["keyPrefix"].as_str().expect("keyPrefix"),
                    width: params["width"].as_u64().expect("width") as usize,
                    stream_seq: params["streamSeq"].as_u64().expect("streamSeq"),
                    tool: &tool,
                    border_tone: tone(&params["borderTone"]),
                    verbose: params["verbose"].as_bool().expect("verbose"),
                    is_live: params["isLive"].as_bool().expect("isLive"),
                },
            );
            report.check(
                || format!("action case {index} call {call_number}: {call}"),
                encode_rows(&rows),
                call["rows"].clone(),
            );
        }
    }
    for (index, case) in golden["recorded"]
        .as_array()
        .expect("recorded")
        .iter()
        .enumerate()
    {
        let item = turn_item(&case["item"], &Value::Null);
        let width = case["width"].as_u64().expect("width") as usize;
        let mut caches = TimelineMeasureCaches::new();
        report.check(
            || format!("recorded answer case {index} at {width}"),
            encode_rows(&build_recorded_answer_rows(&mut caches, &item, width)),
            case["rows"].clone(),
        );
    }
    report.finish("action rows and recorded answers");
}

#[test]
fn collected_stream_events_match_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_collect.json");
    let runtime = &golden["runRuntime"];
    let mut report = Report::default();
    for (index, case) in golden["collect"]
        .as_array()
        .expect("collect")
        .iter()
        .enumerate()
    {
        let item = turn_item(&case["item"], runtime);
        let got: Vec<Value> = collect_stream_events(&item)
            .iter()
            .map(describe_event)
            .collect();
        report.check(
            || format!("collect case {index}: {}", case["item"]),
            Value::Array(got),
            case["out"].clone(),
        );
    }
    report.finish("collected stream events");
}

fn replay_event_rows(file: &str, report: &mut Report) {
    let golden: Value = load_golden("ui", file);
    let runtime = &golden["runRuntime"];
    for (index, case) in golden["eventRows"]
        .as_array()
        .expect("eventRows")
        .iter()
        .enumerate()
    {
        let item = turn_item(&case["item"], runtime);
        let verbose = case["verbose"].as_bool().expect("verbose");
        let finalized = case["finalized"].as_bool().expect("finalized");
        let events = compact_action_bursts(collect_stream_events(&item), verbose, finalized);
        let mut caches = TimelineMeasureCaches::new();
        for built in case["built"].as_array().expect("built") {
            let position = built["index"].as_u64().expect("index") as usize;
            let params = &built["params"];
            let rows = build_stream_event_rows(
                &mut caches,
                &StreamEventRowsParams {
                    item: &item,
                    event: &events[position],
                    is_live: params["isLive"].as_bool().expect("isLive"),
                    is_last_event: params["isLastEvent"].as_bool().expect("isLastEvent"),
                    inner_width: params["innerWidth"].as_u64().expect("innerWidth") as usize,
                    verbose: params["verbose"].as_bool().expect("verbose"),
                    workspace_root: params["workspaceRoot"].as_str(),
                    force_stable: params["forceStable"].as_bool().expect("forceStable"),
                },
            );
            report.check(
                || format!("{file} case {index} event {position}: {params}"),
                encode_rows(&rows),
                built["rows"].clone(),
            );
        }
    }
}

#[test]
fn stream_event_rows_match_the_reference() {
    let mut report = Report::default();
    replay_event_rows("stream_rows_blocks_events_0.json", &mut report);
    replay_event_rows("stream_rows_blocks_events_1.json", &mut report);
    report.finish("stream event rows");
}

#[test]
fn render_items_match_the_reference() {
    let golden: Value = load_golden("ui", "stream_rows_blocks_items.json");
    let runtime = &golden["runRuntime"];
    let mut report = Report::default();

    for (index, case) in golden["grouping"]
        .as_array()
        .expect("grouping")
        .iter()
        .enumerate()
    {
        let events: Vec<TimelineEvent> = case["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(|event| decode_event(event, runtime))
            .collect();
        let items = build_timeline_items(&events);
        let described: Vec<Value> = items
            .iter()
            .map(|item| match item {
                TimelineItem::Turn(turn) => json!([
                    "turn",
                    turn.turn_id,
                    turn.turn_index,
                    turn.user.as_ref().map(|user| user.id),
                    turn.run.as_ref().map(|run| run.id),
                    turn.assistant.as_ref().map(|assistant| assistant.id),
                ]),
                TimelineItem::Event(event) => {
                    let (id, kind) = event_identity(event);
                    json!(["event", id, kind])
                }
            })
            .collect();
        report.check(
            || format!("grouping case {index}"),
            Value::Array(described),
            case["items"].clone(),
        );

        let turn_ids: Vec<i64> = case["turnIds"]
            .as_array()
            .expect("turnIds")
            .iter()
            .map(|id| id.as_i64().expect("id"))
            .collect();
        let static_items = build_static_render_items(
            &items,
            &turn_ids,
            case["activeTurnId"].as_i64(),
            case["questionTurnId"].as_i64(),
            case["question"].as_str(),
        );
        report.check(
            || format!("static items case {index}"),
            Value::Array(static_items.iter().map(describe_item).collect()),
            case["staticItems"].clone(),
        );

        for state_case in case["uiStates"].as_array().expect("uiStates") {
            let state: UiState = from_value(&state_case["state"]);
            report.check(
                || format!("active turn id case {index} {state:?}"),
                get_active_turn_id(&state),
                state_case["activeTurnId"].as_i64(),
            );
            report.check(
                || format!("busy case {index} {state:?}"),
                is_busy_ui_state(&state),
                state_case["busy"].as_bool().expect("busy"),
            );
            let active = build_active_render_items(&items, &turn_ids, &state);
            report.check(
                || format!("active items case {index} {state:?}"),
                Value::Array(active.iter().map(describe_item).collect()),
                state_case["items"].clone(),
            );
        }
        report.check(
            || format!("running turn ids case {index}"),
            json!(get_running_turn_ids(&events)),
            case["running"].clone(),
        );
        report.check(
            || format!("standalone case {index}"),
            json!(events.iter().map(is_standalone_event).collect::<Vec<_>>()),
            case["standalone"].clone(),
        );
    }

    for (index, case) in golden["phases"]
        .as_array()
        .expect("phases")
        .iter()
        .enumerate()
    {
        let run: Option<RunEvent> = case["run"].as_object().map(|_| {
            let mut run = case["run"].clone();
            run["runtime"] = runtime.clone();
            from_value(&run)
        });
        let assistant: Option<AssistantEvent> = case["assistant"]
            .as_object()
            .map(|_| from_value(&case["assistant"]));
        let state: UiState = from_value(&case["state"]);
        let turn_id = case["turnId"].as_i64().expect("turnId");
        report.check(
            || format!("run phase case {index}: {state:?} turn {turn_id}"),
            resolve_turn_run_phase(run.as_ref(), assistant.as_ref(), &state, turn_id).id(),
            case["phase"].as_str().expect("phase"),
        );
    }
    report.finish("render items");
}
