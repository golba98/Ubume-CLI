//! Replays the goldens dumped by `parity/ui/stream_rows_matrix.ts`: hand-assembled render items
//! (padded or not, every opacity and run phase, pending questions, runs in every state, legacy
//! runs, standalone events, the startup intro) built several times in a row on one warm set of
//! caches with one option changed between builds. Every build is also checked with empty caches.

mod stream_rows_support;

use serde_json::Value;
use stream_rows_support::{Config, decode_render_item, empty_env, encode_parts, expand_parts};
use ubume_testkit::{Report, load_golden};
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::native_transcript::build_native_transcript_parts;
use ubume_ui::timeline::measure::stable_snapshot::TimelineBuildOptions;

const FILES: usize = 4;

#[test]
fn matrix_matches_the_reference() {
    let mut report = Report::default();
    let env = empty_env();
    for file in 0..FILES {
        let golden: Value = load_golden("ui", &format!("stream_rows_matrix_{file}.json"));
        let runtime = &golden["runRuntime"];
        let rows: Vec<Value> = golden["rows"].as_array().expect("rows").clone();
        for (case_number, case) in golden["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .enumerate()
        {
            let items: Vec<_> = case["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|item| decode_render_item(item, runtime))
                .collect();
            let mut warm = TimelineMeasureCaches::new();
            for (build_number, build) in case["builds"]
                .as_array()
                .expect("builds")
                .iter()
                .enumerate()
            {
                let config = Config::from_build(build);
                let options = TimelineBuildOptions {
                    total_width: config.width,
                    verbose_mode: config.verbose,
                    debug_label: Some("parity"),
                    workspace_root: config.root.as_deref(),
                };
                let want = expand_parts(&build["out"], &rows);
                let got = build_native_transcript_parts(&items, &options, &mut warm, &env)
                    .expect("warm parts");
                report.check(
                    || format!("warm: file {file} case {case_number} build {build_number} at {config:?}"),
                    encode_parts(&got),
                    want.clone(),
                );
                let mut cold = TimelineMeasureCaches::new();
                let got = build_native_transcript_parts(&items, &options, &mut cold, &env)
                    .expect("cold parts");
                report.check(
                    || format!("cold: file {file} case {case_number} build {build_number} at {config:?}"),
                    encode_parts(&got),
                    want,
                );
            }
        }
    }
    report.finish("stream row matrix");
}
