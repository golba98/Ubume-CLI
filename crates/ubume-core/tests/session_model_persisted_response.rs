//! Replays the persisted-response goldens dumped from the reference by
//! `parity/core/session_model_persisted_response.ts`, and ports the reference's
//! `persistedResponse.test.ts`.
//!
//! The goldens are read the way a file the reference wrote is read: a half surrogate pair the
//! reference leaves after cutting a command or an error line is dropped.

use ubume_core::session::persisted_response::{
    PersistedFileActivity, PersistedRunOutput, PersistedRunStatus,
    build_persisted_assistant_message, format_run_activity_summary,
    select_persisted_assistant_response,
};
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use ubume_core::workspace::types::RunFileOperation;
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

fn strings(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).expect("strings")
}

fn activity(value: &Value) -> Vec<PersistedFileActivity> {
    serde_json::from_value(value.clone()).expect("file activity")
}

#[test]
fn persisted_responses_match_the_reference() {
    let golden = golden("session_model_persisted_response.json");
    let mut report = Report::default();
    for (index, case) in golden["summaries"].as_array().unwrap().iter().enumerate() {
        report.check(
            || format!("summary {index}: {case}"),
            format_run_activity_summary(
                &strings(&case["toolCommands"]),
                &activity(&case["fileActivity"]),
            ),
            case["summary"].as_str().unwrap().to_string(),
        );
    }
    for (index, case) in golden["messages"].as_array().unwrap().iter().enumerate() {
        let input = &case["input"];
        let commands = strings(&input["toolCommands"]);
        let files = activity(&input["fileActivity"]);
        let message = build_persisted_assistant_message(&PersistedRunOutput {
            status: PersistedRunStatus::from_id(input["status"].as_str().unwrap()).unwrap(),
            rendered_response: input["renderedResponse"].as_str(),
            complete_response: input["completeResponse"].as_str(),
            streamed_text: input["streamedText"].as_str().unwrap(),
            error_message: input["errorMessage"].as_str(),
            tool_commands: &commands,
            file_activity: &files,
        });
        let want: Option<ConversationMessage> =
            serde_json::from_value(case["message"].clone()).unwrap();
        report.check(|| format!("message {index}: {input}"), message, want);
    }
    for case in golden["selections"].as_array().unwrap() {
        report.check(
            || format!("selection {case}"),
            select_persisted_assistant_response(
                case["rendered"].as_str(),
                case["complete"].as_str(),
            ),
            case["selected"].as_str(),
        );
    }
    report.finish("persisted response");
}

fn files(entries: &[(&str, RunFileOperation)]) -> Vec<PersistedFileActivity> {
    entries
        .iter()
        .map(|(path, operation)| PersistedFileActivity {
            path: (*path).into(),
            operation: *operation,
        })
        .collect()
}

fn output<'a>(
    status: PersistedRunStatus,
    streamed_text: &'a str,
    tool_commands: &'a [String],
    file_activity: &'a [PersistedFileActivity],
) -> PersistedRunOutput<'a> {
    PersistedRunOutput {
        status,
        rendered_response: None,
        complete_response: None,
        streamed_text,
        error_message: None,
        tool_commands,
        file_activity,
    }
}

#[test]
fn preserves_the_complete_assistant_response_when_streamed_content_needs_no_replacement() {
    assert_eq!(
        select_persisted_assistant_response(None, Some("streamed answer")),
        Some("streamed answer")
    );
}

#[test]
fn falls_back_to_the_rendered_response_for_non_streaming_providers() {
    assert_eq!(
        select_persisted_assistant_response(Some("final answer"), None),
        Some("final answer")
    );
}

#[test]
fn completed_runs_keep_the_reply_content_unchanged_and_store_the_activity_summary_separately() {
    let commands = ["write_file index.html".to_string()];
    let activity = files(&[("index.html", RunFileOperation::Created)]);
    let mut input = output(
        PersistedRunStatus::Completed,
        "Built the game.",
        &commands,
        &activity,
    );
    input.complete_response = Some("Built the game.");
    let message = build_persisted_assistant_message(&input).unwrap();
    assert_eq!(message.role, ConversationMessageRole::Assistant);
    assert_eq!(message.content, "Built the game.");
    assert_eq!(
        message.activity_summary.as_deref(),
        Some("Files changed: index.html (created)\nCommands run: write_file index.html")
    );
}

#[test]
fn completed_runs_without_activity_store_no_summary_field() {
    let mut input = output(PersistedRunStatus::Completed, "Hello!", &[], &[]);
    input.rendered_response = Some("Hello!");
    let message = build_persisted_assistant_message(&input).unwrap();
    assert_eq!(
        ubume_json::to_string(&message).unwrap(),
        r#"{"role":"assistant","content":"Hello!"}"#
    );
}

#[test]
fn canceled_runs_keep_the_streamed_partial_reply_an_interruption_note_and_the_summary() {
    let commands = ["npm test".to_string()];
    let activity = files(&[("src/game.js", RunFileOperation::Modified)]);
    let message = build_persisted_assistant_message(&output(
        PersistedRunStatus::Canceled,
        "Creating the renderer...\n",
        &commands,
        &activity,
    ))
    .unwrap();
    assert_eq!(
        message.content,
        "Creating the renderer...\n\n[Run canceled before finishing]\n\nFiles changed: src/game.js (modified)\nCommands run: npm test"
    );
    assert_eq!(message.activity_summary, None);
}

#[test]
fn failed_runs_include_the_first_line_of_the_error() {
    let mut input = output(PersistedRunStatus::Failed, "Partial work", &[], &[]);
    input.error_message =
        Some("\nLocal agent request failed: continuation stopped.\n\nBackend: local");
    assert_eq!(
        build_persisted_assistant_message(&input).unwrap().content,
        "Partial work\n\n[Run failed: Local agent request failed: continuation stopped.]"
    );
}

#[test]
fn interrupted_runs_with_no_output_and_no_activity_save_nothing() {
    assert_eq!(
        build_persisted_assistant_message(&output(PersistedRunStatus::Canceled, "   ", &[], &[])),
        None
    );
}

#[test]
fn activity_summary_dedupes_caps_and_truncates_entries() {
    let mut activity = files(&[
        ("new.js", RunFileOperation::Created),
        ("new.js", RunFileOperation::Modified),
    ]);
    activity.extend((0..22).map(|index| PersistedFileActivity {
        path: format!("f{index}.js"),
        operation: RunFileOperation::Modified,
    }));
    let commands = [
        "ls".to_string(),
        "ls".to_string(),
        format!("echo {}", "x".repeat(100)),
    ];
    let summary = format_run_activity_summary(&commands, &activity);
    let mut lines = summary.split('\n');
    let file_line = lines.next().unwrap();
    let command_line = lines.next().unwrap();
    assert!(file_line.starts_with("Files changed: new.js (created), f0.js (modified)"));
    assert!(file_line.ends_with(", +3 more"));
    assert!(command_line.starts_with("Commands run: ls, echo xxx"));
    assert_eq!(command_line.split(", ").count(), 2);
    assert!(command_line.ends_with('…'));
}
