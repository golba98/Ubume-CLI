//! Replays the diagnostic scenarios dumped from the reference by `parity/core/perf_traces.ts`
//! and compares every file written, line for line, and every value the calls return.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use ubume_core::perf::render_debug::{LifecycleDebug, RenderWatch};
use ubume_core::perf::{Diagnostics, ProcessStamp, profiler::build_summary};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct ClockStart {
    wall0: f64,
    origin: f64,
    mono0: String,
}

#[derive(Deserialize)]
struct Scenario {
    env: BTreeMap<String, String>,
    clock: ClockStart,
    ops: Vec<Value>,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Golden {
    pid: u32,
    scenarios: Vec<Scenario>,
}

fn text<'a>(op: &'a Value, name: &str) -> &'a str {
    op[name]
        .as_str()
        .unwrap_or_else(|| panic!("{name} in {op}"))
}

fn object(op: &Value, name: &str) -> Object {
    match &op[name] {
        Value::Object(map) => map.clone(),
        other => panic!("{name} is {other}"),
    }
}

fn optional_object(op: &Value, name: &str) -> Option<Object> {
    match &op[name] {
        Value::Null => None,
        _ => Some(object(op, name)),
    }
}

fn layout_number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => None,
        Value::String(name) => Some(match name.as_str() {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            "-0" => -0.0,
            other => panic!("number {other}"),
        }),
        other => other.as_f64(),
    }
}

fn list_files(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            list_files(root, &path, files);
        } else {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            files.insert(relative, std::fs::read_to_string(&path).unwrap());
        }
    }
}

/// Runs one scenario's calls and returns the values they returned, by call index.
fn run(
    diagnostics: &Diagnostics,
    host: &Host,
    clock: &ManualClock,
    dir: &str,
    ops: &[Value],
) -> Vec<Option<Value>> {
    let mut watches: HashMap<String, RenderWatch> = HashMap::new();
    let mut mounted: HashMap<u64, LifecycleDebug> = HashMap::new();
    let render = &diagnostics.render;
    let bench = &diagnostics.bench;
    let profiler = &diagnostics.profiler;
    ops.iter()
        .map(|op| {
            let mut result = None;
            match text(op, "op") {
                "advance" => clock.advance(Duration::from_millis(op["ms"].as_u64().unwrap())),
                "input" => diagnostics
                    .debug
                    .trace_input_debug(text(op, "event"), object(op, "details")),
                "local" => diagnostics
                    .debug
                    .trace_local_stream(text(op, "event"), object(op, "details")),
                "update" => diagnostics
                    .debug
                    .trace_update_check(text(op, "event"), object(op, "details")),
                "model" => diagnostics
                    .debug
                    .trace_model_state_debug(text(op, "event"), object(op, "details")),
                "renderConfigure" => render.configure(host),
                "render" => render.trace_render(
                    text(op, "component"),
                    op["reason"].as_str(),
                    object(op, "fields"),
                ),
                "lifecycleEvent" => render.trace_lifecycle_event(
                    text(op, "component"),
                    text(op, "event"),
                    object(op, "fields"),
                ),
                "blankFrame" => {
                    render.trace_blank_frame(text(op, "component"), object(op, "fields"))
                }
                "layoutValidity" => {
                    let fields: Vec<(String, Option<f64>)> = op["fields"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|pair| {
                            (
                                pair[0].as_str().unwrap().to_string(),
                                layout_number(&pair[1]),
                            )
                        })
                        .collect();
                    let borrowed: Vec<(&str, Option<f64>)> = fields
                        .iter()
                        .map(|(key, value)| (key.as_str(), *value))
                        .collect();
                    render.trace_layout_validity(text(op, "component"), &borrowed);
                }
                "stateTransition" => render.trace_state_transition(object(op, "fields")),
                "event" => {
                    render.trace_event(text(op, "channel"), text(op, "event"), object(op, "fields"))
                }
                "eventLazy" => {
                    render.trace_event_lazy(text(op, "channel"), text(op, "event"), || {
                        object(op, "fields")
                    })
                }
                "schedulerFlush" => render.trace_scheduler_flush(object(op, "fields")),
                "statusTick" => render.trace_status_tick(object(op, "fields")),
                "timelineUpdate" => render.trace_timeline_update(object(op, "fields")),
                "lifecycleTransition" => render.trace_lifecycle_transition(object(op, "fields")),
                "flicker" => render.trace_flicker_event(text(op, "event"), object(op, "fields")),
                "terminalWrite" => {
                    render.trace_terminal_write(
                        text(op, "stream"),
                        text(op, "source"),
                        text(op, "chunk"),
                    );
                }
                "terminalWriteBytes" => {
                    let bytes: Vec<u8> = op["bytes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|byte| byte.as_u64().unwrap() as u8)
                        .collect();
                    render.trace_terminal_write_bytes(
                        text(op, "stream"),
                        text(op, "source"),
                        &bytes,
                    );
                }
                "terminalClear" => {
                    render.trace_terminal_clear(text(op, "source"), object(op, "fields"))
                }
                "renderCounts" => result = Some(Value::Object(render.dump_render_counts())),
                "flags" => {
                    result = Some(json!({
                        "renderDebug": render.is_render_debug_enabled(),
                        "plainActions": render.is_plain_actions_debug_enabled(),
                        "renderLogPath": render.render_debug_log_path().replace(dir, "{S}"),
                        "streamTrace": bench.stream_trace_enabled(),
                        "resizeTrace": diagnostics.resize.enabled(),
                    }));
                }
                name @ ("watchRender" | "watchFlicker") => {
                    let key = format!("{name}:{}", op["instance"]);
                    let watch = watches.entry(key).or_default();
                    let watched = object(op, "watched");
                    if name == "watchRender" {
                        render.observe_render(watch, text(op, "name"), &watched);
                    } else {
                        render.observe_flicker(watch, text(op, "name"), &watched);
                    }
                }
                "lifecycleHook" => {
                    let instance = op["instance"].as_u64().unwrap();
                    mounted.entry(instance).or_insert_with(|| {
                        LifecycleDebug::mount(render, text(op, "component"), object(op, "fields"))
                    });
                }
                "lifecycleCleanup" => {
                    if let Some(hook) = mounted.remove(&op["instance"].as_u64().unwrap()) {
                        hook.unmount(render);
                    }
                }
                "startupMark" => {
                    bench.startup_mark(text(op, "stage"), optional_object(op, "detail"))
                }
                "startupMarkOnce" => {
                    bench.startup_mark_once(text(op, "stage"), optional_object(op, "detail"));
                }
                "startupMarkProcessStart" => bench.startup_mark_process_start(),
                "streamMark" => bench.stream_mark(text(op, "stage"), op["text"].as_str()),
                "beginStreamTrace" => bench.begin_stream_trace(),
                "inkOutputGenerated" => bench.trace_ink_output_generated(),
                "frameTokens" => bench.trace_frame_tokens(text(op, "frame")),
                "benchFlush" => bench.flush(),
                "resize" => diagnostics
                    .resize
                    .trace(text(op, "stage"), optional_object(op, "fields")),
                "resizeGeneration" => result = Some(Value::from(diagnostics.resize.generation())),
                "resizeFlush" => diagnostics.resize.flush(),
                "perfStart" => profiler.start_session(text(op, "runId")),
                "perfMark" => profiler.mark(text(op, "label")),
                "perfInc" => profiler.inc(text(op, "counter"), op["by"].as_f64().unwrap_or(1.0)),
                "perfAccumulate" => {
                    profiler.accumulate(text(op, "key"), op["ms"].as_f64().unwrap())
                }
                "perfMeta" => profiler.set_meta(text(op, "key"), op["value"].clone()),
                "perfPersist" => {
                    let session = profiler.session();
                    if let Some(session) = &session {
                        profiler.persist_session(session);
                    }
                    result = Some(Value::from(session.is_some()));
                }
                "perfSummary" => {
                    result = Some(
                        profiler
                            .session()
                            .map_or(Value::Null, |session| Value::from(build_summary(&session))),
                    );
                }
                other => panic!("unknown op {other}"),
            }
            result
        })
        .collect()
}

#[test]
fn diagnostic_files_match_the_reference() {
    let golden: Golden = load_golden("core", "perf_traces.json");
    let mut report = Report::default();
    for (index, scenario) in golden.scenarios.iter().enumerate() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(format!("s{index}"));
        std::fs::create_dir_all(root.join("home")).unwrap();
        let root = root.canonicalize().unwrap();
        let dir = root.to_string_lossy().into_owned();
        let env = Env::from_pairs(
            Platform::Darwin,
            scenario
                .env
                .iter()
                .map(|(name, value)| (name.clone(), value.replace("{S}", &dir))),
        );
        let home = format!("{dir}/home");
        let host = Host::new(Platform::Darwin, env, &home, &dir);
        let clock = ManualClock::new(scenario.clock.wall0);
        let stamp = ProcessStamp {
            pid: golden.pid,
            time_origin_ms: scenario.clock.origin,
            mono_base_ns: scenario.clock.mono0.parse().unwrap(),
        };
        let diagnostics = Diagnostics::new(&host, Arc::new(clock.clone()), stamp);
        let results = run(&diagnostics, &host, &clock, &dir, &scenario.ops);
        diagnostics.flush();

        for (step, (op, result)) in scenario.ops.iter().zip(results).enumerate() {
            if let Some(want) = op.get("result") {
                report.check(
                    || format!("scenario {index} step {step}: {op}"),
                    result.as_ref(),
                    Some(want),
                );
            }
        }
        let mut files = BTreeMap::new();
        list_files(&root, &root, &mut files);
        report.check(
            || format!("scenario {index}: files written"),
            files.keys().collect::<Vec<_>>(),
            scenario.files.keys().collect::<Vec<_>>(),
        );
        for (name, want) in &scenario.files {
            let got = files.get(name).map(String::as_str).unwrap_or("");
            let got_lines: Vec<&str> = got.split_inclusive('\n').collect();
            let want_lines: Vec<&str> = want.split_inclusive('\n').collect();
            report.check(
                || format!("scenario {index}: line count of {name}"),
                got_lines.len(),
                want_lines.len(),
            );
            for (line, want_line) in want_lines.iter().enumerate() {
                report.check(
                    || format!("scenario {index}: {name} line {}", line + 1),
                    got_lines.get(line).copied(),
                    Some(*want_line),
                );
            }
        }
    }
    report.finish("perf_traces");
}
