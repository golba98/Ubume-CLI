//! The timed parts of the benchmark and resize traces, the memory report and the profiler,
//! driven by a manual clock.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ubume_core::perf::resize_trace::RESIZE_PENDING_LIMIT;
use ubume_core::perf::{Diagnostics, ProcessStamp};
use ubume_core::{Env, Host, ManualClock, Platform};
use ubume_json::{Object, Value, json};

fn setup(home: &Path, pairs: &[(&str, String)]) -> (Diagnostics, ManualClock) {
    let home = home.to_string_lossy().into_owned();
    let host = Host::new(
        Platform::Linux,
        Env::from_pairs(
            Platform::Linux,
            pairs.iter().map(|(name, value)| (*name, value.as_str())),
        ),
        &home,
        &home,
    );
    let clock = ManualClock::new(2_000_000.0);
    let diagnostics = Diagnostics::new(
        &host,
        Arc::new(clock.clone()),
        ProcessStamp {
            pid: 7,
            time_origin_ms: 1_000.5,
            mono_base_ns: 100,
        },
    );
    (diagnostics, clock)
}

fn lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| ubume_json::parse(line).unwrap())
        .collect()
}

#[test]
fn benchmark_records_are_held_until_the_flush_interval() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("startup.jsonl");
    let (diagnostics, clock) = setup(
        temp.path(),
        &[("UBUME_STARTUP_TRACE", file.to_string_lossy().into_owned())],
    );
    let bench = &diagnostics.bench;
    assert_eq!(diagnostics.next_deadline(), None);
    bench.startup_mark_process_start();
    clock.advance(Duration::from_millis(3));
    bench.startup_mark("start-app", None);
    let deadline = diagnostics.next_deadline().expect("a flush is due");
    diagnostics.poll();
    assert!(!file.exists());
    clock.advance(Duration::from_millis(247));
    diagnostics.poll();
    assert_eq!(
        lines(&file),
        [
            json!({"t": 1000.5, "pid": 7, "stage": "bun-process-start"}),
            json!({"run": "default:0", "t": 1003.5, "monoNs": "3000100", "pid": 7, "stage": "start-app"}),
        ]
    );
    assert!(diagnostics.next_deadline().unwrap() > deadline);
    bench.startup_mark("later", None);
    diagnostics.flush();
    assert_eq!(lines(&file).len(), 3);
}

#[test]
fn resize_sampling_measures_the_lateness_of_the_loop() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("resize.jsonl");
    let (diagnostics, clock) = setup(
        temp.path(),
        &[("UBUME_RESIZE_TRACE", file.to_string_lossy().into_owned())],
    );
    let resize = &diagnostics.resize;
    diagnostics.poll();
    assert_eq!(
        diagnostics.next_deadline(),
        None,
        "nothing runs before tracing starts"
    );
    let mut fields = Object::new();
    fields.insert("cols".into(), 80.into());
    resize.trace("notification", Some(fields));
    clock.advance(Duration::from_millis(4));
    diagnostics.poll();
    clock.advance(Duration::from_millis(31));
    diagnostics.poll();
    let width = resize.time_layout(|| {
        clock.advance(Duration::from_millis(2));
        42
    });
    assert_eq!(width, 42);
    clock.advance(Duration::from_millis(100));
    diagnostics.poll();
    let records = lines(&file);
    assert_eq!(
        records[0],
        json!({"pid": 7, "generation": 1, "monoNs": "100", "stage": "notification", "cols": 80})
    );
    assert_eq!(records[1]["stage"], "sample");
    assert_eq!(records[1]["delayMs"], json!(25));
    assert!(records[1]["cpu"]["user"].is_u64() && records[1]["cpu"]["system"].is_u64());
    assert!(records[1]["rss"].as_u64().is_some_and(|rss| rss > 0));
    assert_eq!(
        records[1].as_object().unwrap().keys().collect::<Vec<_>>(),
        [
            "pid",
            "generation",
            "monoNs",
            "stage",
            "delayMs",
            "cpu",
            "rss"
        ]
    );
    assert_eq!(
        records[2],
        json!({"pid": 7, "generation": 1, "monoNs": "37000100", "stage": "yogaLayout", "durationMs": 2})
    );
    assert_eq!(records[3]["stage"], "sample");
    assert_eq!(records[3]["delayMs"], json!(92));
    assert_eq!(records.len(), 4);
}

#[test]
fn held_resize_lines_keep_only_the_newest() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("resize.jsonl");
    let (diagnostics, _clock) = setup(
        temp.path(),
        &[("UBUME_RESIZE_TRACE", file.to_string_lossy().into_owned())],
    );
    for index in 0..RESIZE_PENDING_LIMIT + 5 {
        let mut fields = Object::new();
        fields.insert("i".into(), index.into());
        diagnostics.resize.trace("write", Some(fields));
    }
    diagnostics.flush();
    let records = lines(&file);
    assert_eq!(records.len(), RESIZE_PENDING_LIMIT);
    assert_eq!(records[0]["i"], 5);
}

#[test]
fn the_memory_report_gives_resident_memory_and_the_app_sizes() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("memory.jsonl");
    let (diagnostics, clock) = setup(
        temp.path(),
        &[("UBUME_BENCH_MEMORY", format!(" {} ", file.display()))],
    );
    let reporter = diagnostics
        .bench
        .memory_reporter(Box::new(|| {
            let mut sizes = Object::new();
            sizes.insert("events".into(), 3.into());
            sizes
        }))
        .expect("the variable names a file");
    reporter.report();
    clock.advance(Duration::from_millis(1));
    reporter.report();
    let records = lines(&file);
    assert_eq!(records[0]["t"], json!(1000.5));
    assert_eq!(records[1]["sequence"], 2);
    assert!(
        records[0]["memoryUsage"]["rss"]
            .as_u64()
            .is_some_and(|rss| rss > 0)
    );
    assert_eq!(records[0]["sizes"], json!({"events": 3}));
    assert_eq!(
        records[0].as_object().unwrap().keys().collect::<Vec<_>>(),
        ["t", "sequence", "memoryUsage", "sizes"]
    );

    let (without, _) = setup(temp.path(), &[]);
    assert!(
        without
            .bench
            .memory_reporter(Box::new(Object::new))
            .is_none()
    );
}

#[test]
fn profiling_is_off_without_the_flag_and_persists_to_the_home_log() {
    let temp = tempfile::tempdir().unwrap();
    let (off, _) = setup(temp.path(), &[]);
    off.profiler.start_session("1");
    assert!(off.profiler.session().is_none());

    let (on, clock) = setup(temp.path(), &[("UBUME_PERF", "1".to_string())]);
    on.profiler.mark("ignored before a session");
    on.profiler.start_session("7");
    clock.advance(Duration::from_millis(12));
    on.profiler.mark("submit");
    on.profiler.inc("chunks", 1.0);
    on.profiler.inc("chunks", 1.0);
    on.profiler.accumulate("sanitize_ms", 0.25);
    on.profiler.set_meta("status", Value::from("done"));
    let session = on.profiler.session().unwrap();
    on.profiler.persist_session(&session);
    let records = lines(&temp.path().join(".ubume-perf.jsonl"));
    assert_eq!(
        records,
        [json!({
            "runId": "7",
            "marks": {"submit": 12},
            "counters": {"chunks": 2},
            "accumulations": {"sanitize_ms": 0.25},
            "metadata": {"status": "done"},
            "ts": 2_000_012,
        })]
    );
}

#[test]
fn every_diagnostic_file_waits_for_its_flag() {
    let temp = tempfile::tempdir().unwrap();
    let (diagnostics, _) = setup(temp.path(), &[]);
    assert!(diagnostics.channels().is_empty());
    let mut fields = Object::new();
    fields.insert("x".into(), 1.into());
    for channel in ubume_core::perf::Channel::ALL {
        diagnostics.record(channel, "event", fields.clone());
    }
    diagnostics.flush();
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
}
