//! The cases of the reference's `renderDebug.test.ts` and `localStreamDebug.test.ts`.

use std::path::Path;
use std::sync::Arc;

use ubume_core::perf::{Diagnostics, ProcessStamp};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_json::{Object, Value, json};

fn host(home: &Path, pairs: &[(&str, &str)]) -> Host {
    let home = home.to_string_lossy().into_owned();
    Host::new(
        Platform::Darwin,
        Env::from_pairs(Platform::Darwin, pairs.iter().copied()),
        &home,
        &home,
    )
}

fn diagnostics(host: &Host) -> Diagnostics {
    Diagnostics::new(
        host,
        Arc::new(ManualClock::new(1_765_000_000_000.0)),
        ProcessStamp {
            pid: 4242,
            time_origin_ms: 1_764_999_999_000.5,
            mono_base_ns: 0,
        },
    )
}

/// `configureRenderDebug(env)`: fresh diagnostics configured from `pairs`.
fn configured(home: &Path, pairs: &[(&str, &str)]) -> Diagnostics {
    let host = host(home, pairs);
    let diagnostics = diagnostics(&host);
    diagnostics.render.configure(&host);
    diagnostics
}

fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .split('\n')
        .map(|line| ubume_json::parse(line).unwrap())
        .collect()
}

fn fields(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => Object::new(),
    }
}

#[test]
fn render_debug_stays_quiet_by_default() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("quiet.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(temp.path(), &[("UBUME_RENDER_DEBUG_FILE", &log_text)]);
    diagnostics
        .render
        .trace_event("test", "quiet", Object::new());
    diagnostics
        .render
        .trace_render("QuietComponent", Some("test"), Object::new());
    assert!(!log.exists());
}

#[test]
fn render_debug_writes_jsonl_only_when_explicitly_enabled() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("enabled.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_RENDER_DEBUG", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics
        .render
        .trace_render("EnabledComponent", Some("unit"), Object::new());
    assert_eq!(diagnostics.render.render_debug_log_path(), log_text);
    let records = records(&log);
    assert_eq!(records[0]["kind"], "session");
    assert_eq!(records[1]["kind"], "render");
    assert_eq!(records[1]["component"], "EnabledComponent");
    assert_eq!(records[1]["reason"], "unit");
}

#[test]
fn render_debug_defaults_to_user_data_diagnostic_logs() {
    let temp = tempfile::tempdir().unwrap();
    let diagnostics = configured(temp.path(), &[("UBUME_DATA_DIR", "/custom/ubume")]);
    assert_eq!(
        diagnostics.render.render_debug_log_path(),
        "/custom/ubume/debug/render-status.log"
    );
}

#[test]
fn model_state_debug_alias_enables_the_render_status_log() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("model-state.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_DEBUG_MODEL_STATE", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics
        .render
        .trace_event("model", "alias", Object::new());
    assert_eq!(diagnostics.render.render_debug_log_path(), log_text);
    let records = records(&log);
    assert_eq!(records[0]["kind"], "session");
    assert_eq!(records[1]["kind"], "model");
    assert_eq!(records[1]["event"], "alias");
}

#[test]
fn render_debug_creates_missing_log_directories() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("nested").join("render-debug.log");
    let log_text = log.to_string_lossy().into_owned();
    configured(
        temp.path(),
        &[
            ("UBUME_RENDER_DEBUG", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    assert!(log.exists());
}

#[test]
fn render_debug_records_lifecycle_layout_and_blank_frame_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("diagnostics.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_RENDER_DEBUG", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    let render = &diagnostics.render;
    render.trace_lifecycle_event("Timeline", "mount", fields(json!({"viewportRows": 12})));
    render.trace_layout_validity(
        "Timeline",
        &[("viewportRows", Some(0.0)), ("cols", Some(120.0))],
    );
    render.trace_blank_frame(
        "Timeline",
        fields(json!({"reason": "visible-rows-zero-with-events"})),
    );
    let records = records(&log);
    assert_eq!(records[1]["kind"], "lifecycle");
    assert_eq!(records[1]["component"], "Timeline");
    assert_eq!(records[1]["event"], "mount");
    assert_eq!(records[2]["kind"], "layout");
    assert_eq!(records[2]["event"], "invalidLayout");
    assert_eq!(
        records[2]["invalidValues"],
        json!([{"key": "viewportRows", "value": 0}])
    );
    assert_eq!(records[3]["kind"], "blankFrame");
    assert_eq!(records[3]["reason"], "visible-rows-zero-with-events");
}

#[test]
fn terminal_writes_are_classified_for_clear_and_reset_diagnosis() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("terminal.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_RENDER_DEBUG", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics.render.trace_terminal_write(
        "stdout",
        "unit",
        "\x1b[2J\x1b[3J\x1b[H\x1bc\x1b[?1049h\x1b]0;UBUME\x07\x1b[?2004h\x1b[?1000h",
    );
    let records = records(&log);
    assert_eq!(records[1]["kind"], "stdout");
    for name in [
        "containsViewportClear",
        "containsScrollbackClear",
        "containsCursorHome",
        "containsTerminalReset",
        "containsAlternateScreen",
        "containsTitleSequence",
        "containsBracketedPaste",
        "containsMouseMode",
    ] {
        assert_eq!(records[1][name], true, "{name}");
    }
}

#[test]
fn ubume_debug_render_aliases_render_debug_logging() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("alias.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_DEBUG_RENDER", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics
        .render
        .trace_render("AliasComponent", Some("unit"), Object::new());
    let records = records(&log);
    assert_eq!(records[0]["kind"], "session");
    assert_eq!(records[1]["kind"], "render");
    assert_eq!(records[1]["component"], "AliasComponent");
}

#[test]
fn render_trace_flag_enables_compact_render_diagnostics() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("trace.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_DEBUG_RENDER_TRACE", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics
        .render
        .trace_render("TraceComponent", Some("unit"), Object::new());
    diagnostics
        .render
        .trace_flicker_event("viewportSlice", fields(json!({"reason": "unit"})));
    let records = records(&log);
    assert_eq!(records[0]["kind"], "session");
    assert_eq!(records[1]["kind"], "render");
    assert_eq!(records[1]["component"], "TraceComponent");
    assert_eq!(records[2]["kind"], "flicker");
    assert_eq!(records[2]["event"], "viewportSlice");
}

#[test]
fn lifecycle_trace_is_gated_by_ubume_debug_lifecycle() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("lifecycle.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_DEBUG_LIFECYCLE", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics.render.trace_lifecycle_transition(fields(json!({
        "prevKind": "THINKING",
        "nextKind": "IDLE",
        "reason": "unit",
    })));
    let records = records(&log);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["kind"], "lifecycle");
    assert_eq!(records[0]["reason"], "unit");
}

#[test]
fn flicker_trace_is_gated_by_ubume_debug_flicker() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("flicker.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let diagnostics = configured(
        temp.path(),
        &[
            ("UBUME_DEBUG_FLICKER", "1"),
            ("UBUME_RENDER_DEBUG_FILE", &log_text),
        ],
    );
    diagnostics
        .render
        .trace_flicker_event("timelineRender", fields(json!({"reason": "unit"})));
    diagnostics.render.trace_status_tick(fields(json!({
        "owner": "Status",
        "label": "Codex is thinking",
    })));
    let records = records(&log);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["kind"], "flicker");
    assert_eq!(records[0]["event"], "timelineRender");
    assert_eq!(records[1]["kind"], "flicker");
    assert_eq!(records[1]["event"], "statusTick");
}

#[test]
fn local_stream_diagnostics_redact_response_content_by_default() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("stream.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let host = host(
        temp.path(),
        &[
            ("UBUME_DEBUG_LOCAL_STREAM", "1"),
            ("UBUME_DEBUG_LOCAL_STREAM_FILE", &log_text),
        ],
    );
    diagnostics(&host).debug.trace_local_stream(
        "chunk",
        fields(json!({
            "raw": "private response",
            "choices": [{"content": "secret text", "finish_reason": "stop"}],
        })),
    );
    let line = std::fs::read_to_string(&log).unwrap();
    assert!(!line.contains("private response") && !line.contains("secret text"));
    assert!(line.contains("redacted:16 chars"));
    assert!(line.contains("finish_reason"));
}

#[test]
fn local_stream_diagnostics_include_content_only_with_explicit_consent() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("stream.jsonl");
    let log_text = log.to_string_lossy().into_owned();
    let host = host(
        temp.path(),
        &[
            ("UBUME_DEBUG_LOCAL_STREAM", "1"),
            ("UBUME_DEBUG_LOCAL_STREAM_CONTENT", "1"),
            ("UBUME_DEBUG_LOCAL_STREAM_FILE", &log_text),
        ],
    );
    diagnostics(&host)
        .debug
        .trace_local_stream("chunk", fields(json!({"raw": "diagnostic response"})));
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("diagnostic response")
    );
}
