//! Replays the performance report goldens dumped from the reference by
//! `parity/core/perf_summary.ts`.

use indexmap::IndexMap;
use serde::Deserialize;
use ubume_core::perf::profiler::{PerfSession, build_summary};
use ubume_json::{Object, Value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    run_id: String,
    marks: IndexMap<String, f64>,
    counters: IndexMap<String, f64>,
    accumulations: IndexMap<String, f64>,
    metadata: Object,
}

#[derive(Deserialize)]
struct Case {
    session: Session,
    summary: String,
}

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[test]
fn performance_reports_match_the_reference() {
    let golden: Golden = load_golden("core", "perf_summary.json");
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let session = PerfSession {
            run_id: case.session.run_id.clone(),
            marks: case.session.marks.clone(),
            counters: case.session.counters.clone(),
            accumulations: case.session.accumulations.clone(),
            metadata: case.session.metadata.clone(),
        };
        report.check(
            || {
                format!(
                    "case {index}: {}",
                    ubume_json::stringify(&Value::Object(session.to_object()))
                )
            },
            build_summary(&session),
            case.summary.clone(),
        );
    }
    report.finish("perf_summary");
}
