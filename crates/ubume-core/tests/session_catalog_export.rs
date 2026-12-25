//! Replays `parity/core/session_catalog_export.ts`: the conversation as clipboard text, and the
//! sentence reporting each clipboard outcome.

use serde_json::{Value, json};
use ubume_core::session::transcript_export::{
    CLIPBOARD_NOTICE_TITLE, build_transcript_export, clipboard_notice_content,
};
use ubume_core::session::types::TimelineEvent;
use ubume_core::shared::clipboard::{ClipboardCopyMethod, ClipboardCopyResult};
use ubume_testkit::{Report, load_golden};

#[test]
fn transcripts_are_built_as_the_reference_builds_them() {
    let golden: Value = load_golden("core", "session_catalog_export.json");
    let mut report = Report::default();
    for (index, case) in golden["builds"].as_array().unwrap().iter().enumerate() {
        let events: Vec<TimelineEvent> = serde_json::from_value(case["events"].clone()).unwrap();
        let got = build_transcript_export(&events).map_or(
            Value::Null,
            |export| json!({ "transcript": export.transcript, "turnCount": export.turn_count }),
        );
        report.check(|| format!("build {index}"), got, case["out"].clone());
    }
    report.finish("transcript export");
}

#[test]
fn every_clipboard_outcome_has_the_reference_sentence() {
    let golden: Value = load_golden("core", "session_catalog_export.json");
    let mut report = Report::default();
    for (index, case) in golden["notices"].as_array().unwrap().iter().enumerate() {
        let appended = case["appended"].as_array().unwrap();
        let Some(notice) = appended.first() else {
            report.check(
                || format!("notice {index}: nothing to copy"),
                case["copied"].clone(),
                Value::Null,
            );
            continue;
        };
        let outcome = &case["outcome"];
        let result = if outcome["ok"] == true {
            ClipboardCopyResult::Copied(
                ClipboardCopyMethod::from_id(outcome["method"].as_str().unwrap()).unwrap(),
            )
        } else {
            ClipboardCopyResult::Failed(outcome["reason"].as_str().unwrap().to_string())
        };
        let turns = case["turns"].as_u64().unwrap() as usize;
        report.check(
            || format!("notice {index}: content"),
            Value::String(clipboard_notice_content(turns, &result)),
            notice["content"].clone(),
        );
        report.check(
            || format!("notice {index}: title"),
            Value::String(CLIPBOARD_NOTICE_TITLE.to_string()),
            notice["title"].clone(),
        );
    }
    report.finish("clipboard notices");
}
