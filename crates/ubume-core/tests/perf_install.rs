//! Installing diagnostics for the whole process: which channels the environment turns on, and
//! how `perf::trace` and the process-wide calls reach their files. One test, because the
//! installed diagnostics are shared by the whole test binary.

use std::path::Path;

use ubume_core::perf::{self, Channel, bench_trace, profiler, render_debug, resize_trace};
use ubume_core::terminal::terminal_title::{
    TerminalTitleState, TitleOrigin, TitleStream, TitleTraceContext, TitleWriteOptions,
    set_terminal_title_lifecycle_state, trace_terminal_title_sequences,
};
use ubume_core::{Env, Host, Platform};
use ubume_json::{Object, Value, json};

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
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
fn installed_diagnostics_route_every_channel() {
    let temp = tempfile::tempdir().unwrap();
    let path = |name: &str| temp.path().join(name);
    let text = |name: &str| path(name).to_string_lossy().into_owned();
    let home = temp.path().to_string_lossy().into_owned();
    let env = Env::from_pairs(
        Platform::Linux,
        [
            ("UBUME_DEBUG_INPUT", "1".to_string()),
            ("UBUME_DEBUG_INPUT_LOG", text("input.log")),
            ("UBUME_DEBUG_UPDATE_CHECK", "1".to_string()),
            ("UBUME_DEBUG_UPDATE_CHECK_FILE", text("update.jsonl")),
            ("UBUME_DEBUG_LOCAL_STREAM", "1".to_string()),
            ("UBUME_DEBUG_LOCAL_STREAM_FILE", text("local.jsonl")),
            ("UBUME_RENDER_DEBUG", "1".to_string()),
            ("UBUME_RENDER_DEBUG_FILE", text("render.log")),
            ("UBUME_DEBUG_TERMINAL_TITLE", "yes".to_string()),
            ("UBUME_TERMINAL_TITLE_DEBUG_FILE", text("title/title.log")),
            ("UBUME_STARTUP_TRACE", text("startup.jsonl")),
            ("UBUME_BENCH_TRACE", text("bench.jsonl")),
            ("UBUME_RESIZE_TRACE", text("resize.jsonl")),
            ("UBUME_PERF", "1".to_string()),
        ]
        .iter()
        .map(|(name, value)| (*name, value.as_str())),
    );
    let host = Host::new(Platform::Linux, env, &home, &home);
    perf::uninstall();
    assert!(!render_debug::is_render_debug_enabled());
    let diagnostics = perf::install_from_host(&host);
    assert_eq!(diagnostics.channels(), Channel::ALL.to_vec());
    for channel in Channel::ALL {
        assert!(perf::enabled(channel), "{channel:?}");
    }

    // Debug log channels through the facade.
    perf::trace(Channel::Input, "key", || fields(json!({"key": "a"})));
    perf::trace(Channel::Input, "paste", Object::new);
    perf::trace(Channel::UpdateCheck, "start", Object::new);
    perf::trace(Channel::LocalStream, "chunk", || {
        fields(json!({"content": "secret"}))
    });
    let input = lines(&path("input.log"));
    assert_eq!(input[0]["seq"], 1);
    assert_eq!(input[0]["key"], "a");
    assert_eq!(input[1]["seq"], 2);
    assert_eq!(lines(&path("update.jsonl"))[0]["event"], "start");
    assert_eq!(
        lines(&path("local.jsonl"))[0]["content"],
        "[redacted:6 chars]"
    );

    // Render: the session record, events by name and terminal writes.
    render_debug::configure(&host);
    perf::trace(Channel::Render, "terminal.clearScreen", || {
        fields(json!({"source": "unit"}))
    });
    render_debug::trace_render("Header", None, Object::new);
    let mut state = TerminalTitleState::new();
    state.write_title(
        "Ubume",
        TitleWriteOptions {
            reason: Some("unit"),
            force: None,
        },
        &mut |_| {},
    );
    perf::trace(Channel::Render, "terminalWrite", || {
        fields(json!({"stream": "stderr", "source": "chunk", "chunk": "\u{1b}[2J"}))
    });
    let render = lines(&path("render.log"));
    assert_eq!(render[0]["kind"], "session");
    assert_eq!(render[1]["kind"], "terminal");
    assert_eq!(render[1]["event"], "clearScreen");
    assert_eq!(render[1]["source"], "unit");
    assert_eq!(render[2]["kind"], "render");
    assert_eq!(render[2]["reason"], "unknown");
    assert_eq!(render[3]["kind"], "stdout");
    assert_eq!(render[3]["source"], "terminalTitle:unit");
    // The title write carries its sequence, so it is classified as one.
    assert_eq!(render[3]["containsTitleSequence"], true);
    assert_eq!(render[3]["containsViewportClear"], false);
    assert_eq!(
        render[3]["bytes"],
        "\u{1b}]0;Ubume\u{7}\u{1b}]2;Ubume\u{7}".len()
    );
    assert_eq!(render[4]["kind"], "stderr");
    assert_eq!(render[4]["containsViewportClear"], true);
    assert_eq!(
        render_debug::dump_render_counts(),
        fields(json!({"Header": 1}))
    );

    // The terminal title log puts the lifecycle state before the event.
    set_terminal_title_lifecycle_state("IDLE");
    let context = TitleTraceContext::new("unit", TitleStream::Stdout, TitleOrigin::Child);
    assert!(trace_terminal_title_sequences(
        "\u{1b}]2;hello\u{7}",
        &context
    ));
    let title = lines(&path("title/title.log"));
    let last = title.last().unwrap().as_object().unwrap();
    assert_eq!(
        last.keys().take(5).collect::<Vec<_>>(),
        ["ts", "pid", "lifecycleState", "event", "source"]
    );
    assert_eq!(last["lifecycleState"], "IDLE");
    assert_eq!(last["event"], "terminalTitleSequence");
    assert_eq!(last["pid"], std::process::id());

    // Benchmark and resize traces, held until flushed.
    bench_trace::startup_mark("start-app", None);
    perf::trace(Channel::Startup, "settings-loaded", Object::new);
    bench_trace::stream_mark("reduce", Some("⟦4⟧"));
    perf::trace(Channel::Stream, "frame", || fields(json!({"frame": "⟦4⟧"})));
    resize_trace::trace_resize("notification", || None);
    assert_eq!(resize_trace::resize_generation(), 1);
    assert_eq!(resize_trace::time_layout(|| 5), 5);
    assert!(!path("startup.jsonl").exists());
    perf::flush();
    let startup = lines(&path("startup.jsonl"));
    assert_eq!(startup.len(), 2);
    assert_eq!(startup[1]["stage"], "settings-loaded");
    let bench = lines(&path("bench.jsonl"));
    assert_eq!(bench[1]["fresh"], json!([4]));
    assert_eq!(lines(&path("resize.jsonl"))[1]["stage"], "yogaLayout");

    // The profiler.
    profiler::start_session("3");
    perf::trace(Channel::Profile, "submit", Object::new);
    profiler::inc("chunks", 2.0);
    profiler::set_meta("status", || Value::from("done"));
    let session = profiler::session().unwrap();
    assert!(session.marks.contains_key("submit"));
    profiler::persist_session(&session);
    assert_eq!(
        lines(&path(".ubume-perf.jsonl"))[0]["counters"]["chunks"],
        2
    );

    // Reconfiguring with every flag off turns the render channel off.
    let quiet = Host::new(Platform::Linux, Env::new(Platform::Linux), &home, &home);
    render_debug::configure(&quiet);
    assert!(!perf::enabled(Channel::Render));
    assert!(perf::enabled(Channel::Input));

    perf::uninstall();
    assert!(perf::installed().is_none());
    assert!(!bench_trace::stream_trace_enabled());
    assert!(render_debug::dump_render_counts().is_empty());
}
