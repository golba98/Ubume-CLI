//! Replays `parity/ui/stream_rows_plain.ts`: with the plain-actions render diagnostic on, an
//! action is one uncached row. The flag is process-wide, so this has a test binary of its own.

mod stream_rows_support;

use serde_json::Value;
use stream_rows_support::encode_rows;
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::perf;
use ubume_core::session::types::RunToolActivity;
use ubume_testkit::{Report, load_golden};
use ubume_ui::rows::Tone;
use ubume_ui::timeline::measure::caches::TimelineMeasureCaches;
use ubume_ui::timeline::measure::stream_rows::{ActionRowsParams, build_action_event_rows};

#[test]
fn plain_action_rows_match_the_reference() {
    let host = Host::new(
        Platform::Linux,
        Env::from_pairs(Platform::Linux, [("UBUME_DEBUG_PLAIN_ACTIONS", "1")]),
        "/home/user",
        "/work",
    );
    perf::install_from_host(&host);
    assert!(ubume_core::perf::render_debug::is_plain_actions_debug_enabled());

    let golden: Value = load_golden("ui", "stream_rows_plain.json");
    let mut report = Report::default();
    let mut caches = TimelineMeasureCaches::new();
    for (index, case) in golden["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .enumerate()
    {
        let tool: RunToolActivity = serde_json::from_value(case["tool"].clone()).expect("tool");
        let params = &case["params"];
        let rows = build_action_event_rows(
            &mut caches,
            &ActionRowsParams {
                key_prefix: params["keyPrefix"].as_str().expect("keyPrefix"),
                width: params["width"].as_u64().expect("width") as usize,
                stream_seq: params["streamSeq"].as_u64().expect("streamSeq"),
                tool: &tool,
                border_tone: Tone::BorderActive,
                verbose: params["verbose"].as_bool().expect("verbose"),
                is_live: params["isLive"].as_bool().expect("isLive"),
            },
        );
        report.check(
            || format!("plain action case {index}: {case}"),
            encode_rows(&rows),
            case["rows"].clone(),
        );
    }
    report.finish("plain action rows");
}
