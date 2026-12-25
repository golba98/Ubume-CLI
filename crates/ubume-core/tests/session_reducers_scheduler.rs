//! Replays the live-render scheduler goldens dumped from the reference by
//! `parity/core/session_reducers_scheduler.ts`: update streams with arrival times, run under
//! the reference's fake clock there and under a manual clock here. Before each operation the
//! scheduler is polled at every deadline up to the operation's time, as the reference's timer
//! would fire; the batches, their order and times, the pending state and deadline after each
//! operation, and the final statistics must all match.

#[path = "session_reducers_support.rs"]
mod support;

use std::time::{Duration, Instant};

use support::{canonical, golden, json, typed};
use ubume_core::Clock;
use ubume_core::clock::ManualClock;
use ubume_core::session::live_render_scheduler::{LiveRenderScheduler, LiveRenderUpdate};
use ubume_json::Value;
use ubume_testkit::Report;

/// Whole milliseconds from `base` to `at`; the replay only moves the clock in whole ones.
fn ms_since(base: Instant, at: Instant) -> f64 {
    (at - base).as_millis() as f64
}

#[test]
fn scheduler_traces_match_the_reference() {
    let golden = golden("session_reducers_scheduler.json");
    let mut report = Report::default();
    for (index, trace) in golden["traces"].as_array().unwrap().iter().enumerate() {
        let clock = ManualClock::new(0.0);
        let base = clock.instant();
        let move_to = |at: f64| {
            let now = ms_since(base, clock.instant());
            clock.advance(Duration::from_millis((at - now) as u64));
        };
        let mut scheduler = LiveRenderScheduler::new(
            trace["assistantFlushMs"].as_u64().unwrap(),
            trace["progressOnlyFlushMs"].as_u64().unwrap(),
        );
        let mut flushes: Vec<Value> = Vec::new();
        let mut record = |at: f64, updates: Vec<LiveRenderUpdate>| {
            flushes.push(ubume_json::json!({ "at": at, "updates": json(&updates) }));
        };
        let fire_until =
            |scheduler: &mut LiveRenderScheduler,
             at: f64,
             record: &mut dyn FnMut(f64, Vec<LiveRenderUpdate>)| {
                while let Some(deadline) = scheduler.next_deadline() {
                    let due = ms_since(base, deadline);
                    if due > at {
                        break;
                    }
                    move_to(due);
                    let batch = scheduler
                        .poll(&clock)
                        .expect("a batch is due at its deadline");
                    record(due, batch);
                }
                move_to(at);
            };

        for (step, op) in trace["ops"].as_array().unwrap().iter().enumerate() {
            let at = op["at"].as_f64().unwrap();
            fire_until(&mut scheduler, at, &mut record);
            let mut seen = ubume_json::Object::new();
            match op["op"].as_str().unwrap() {
                "enqueue" => scheduler.enqueue(typed(&op["update"]), &clock),
                "flushNow" => {
                    let batch = scheduler.flush_now(&clock);
                    seen.insert("flushed".into(), Value::from(batch.is_some()));
                    if let Some(batch) = batch {
                        record(at, batch);
                    }
                }
                _ => scheduler.cancel(),
            }
            seen.insert(
                "pending".into(),
                Value::from(scheduler.has_pending_updates()),
            );
            let deadline = scheduler
                .next_deadline()
                .map(|deadline| ms_since(base, deadline));
            seen.insert("deadline".into(), deadline.map_or(Value::Null, Value::from));
            seen.insert("timers".into(), Value::from(u64::from(deadline.is_some())));
            let mut want = ubume_json::Object::new();
            for key in ["flushed", "pending", "deadline", "timers"] {
                if let Some(value) = op.get(key) {
                    want.insert(key.into(), value.clone());
                }
            }
            report.check(
                || format!("trace {index} op {step}: {op}"),
                canonical(&Value::Object(seen)),
                canonical(&Value::Object(want)),
            );
        }
        fire_until(&mut scheduler, trace["end"].as_f64().unwrap(), &mut record);

        report.check(
            || format!("trace {index} flushes"),
            canonical(&Value::Array(flushes)),
            canonical(&trace["flushes"]),
        );
        report.check(
            || format!("trace {index} stats"),
            canonical(&json(&scheduler.stats())),
            canonical(&trace["stats"]),
        );
    }
    report.finish("scheduler traces");
}
