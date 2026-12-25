//! Replays `golden/term/input_raw.json`, dumped from the reference's `rawArrowKeys.ts` and
//! `rawStdinSignals.ts` by `parity/term/input_raw.ts`.

use serde::Deserialize;
use ubume_term::input::raw_arrow_keys::{get_arrow_direction, get_horizontal_arrow_direction};
use ubume_term::input::raw_stdin_signals::is_mouse_report_sequence;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    cases: Vec<(String, Option<String>, Option<String>, bool)>,
}

#[test]
fn raw_chunk_detectors_match_the_reference() {
    let golden: Golden = load_golden("term", "input_raw.json");
    let mut report = Report::default();
    for (raw, arrow, horizontal, mouse) in golden.cases {
        report.check(
            || format!("getArrowDirection({raw:?})"),
            get_arrow_direction(&raw).map(|found| found.as_str().to_string()),
            arrow,
        );
        report.check(
            || format!("getHorizontalArrowDirection({raw:?})"),
            get_horizontal_arrow_direction(&raw).map(|found| found.as_str().to_string()),
            horizontal,
        );
        report.check(
            || format!("isMouseReportSequence({raw:?})"),
            is_mouse_report_sequence(&raw),
            mouse,
        );
    }
    report.finish("input_raw");
}
