//! A whole prompt run from the composer to the saved record.

mod app_conversation;
mod app_support;
mod gaps_run;

use app_support::{app_with_provider, run_app};
use gaps_run::{Scripted, after, notices, prepared_openai, replies, submit};
use ubume_core::providers::types::ProviderEvent;

#[test]
fn a_run_that_changes_files_records_checkpoints_and_activity() {
    let (_sandbox, host) = prepared_openai();
    let root = host.cwd.clone();
    std::fs::write(format!("{root}/old.txt"), "old\n").expect("old");
    let dir = root.clone();
    let provider = Scripted::new(move |_, _, handlers, _| {
        std::fs::write(format!("{dir}/new.txt"), "new\n").expect("new");
        std::fs::write(format!("{dir}/old.txt"), "changed\n").expect("changed");
        handlers.event(ProviderEvent::AssistantDelta("Done.".to_string()));
        handlers.event(ProviderEvent::Response("Done.".to_string()));
    });
    let mut app = app_with_provider(&host, Some(provider.clone()));
    run_app(&mut app, |_, cx| {
        after(100, cx, |app, cx| submit(app, cx, "edit the files"));
    });
    assert!(notices(&app).is_empty());
    // A one-line answer to a prompt that asked for edits is flagged, as the reference flags it.
    assert_eq!(
        replies(&app),
        [
            "No action confirmed \u{2014} response too brief for a write-intent prompt.\nVerify workspace files manually, or retry."
        ]
    );
    assert_eq!(provider.prompts(), ["edit the files"]);
    let record = app
        .state
        .active_conversation
        .clone()
        .expect("a conversation");
    assert_eq!(record.messages.len(), 2);
    assert_eq!(
        record.messages[1].activity_summary.as_deref(),
        Some("Files changed: new.txt (created), old.txt (modified)")
    );
    let saved = app_conversation::snapshot_text(&host, &record.metadata.id);
    let snapshot: ubume_json::Value = ubume_json::from_str(&saved).expect("json");
    let run = snapshot["session"]["events"]
        .as_array()
        .and_then(|events| events.iter().find(|event| event["type"] == "run"))
        .expect("a run");
    assert_eq!(run["status"], "completed");
    assert_eq!(
        run["summary"],
        "Run completed successfully \u{b7} 2 files touched"
    );
    let touched: Vec<(String, String)> = run["activity"]
        .as_array()
        .expect("activity")
        .iter()
        .map(|entry| {
            (
                entry["path"].as_str().unwrap_or_default().to_string(),
                entry["operation"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(
        touched,
        [
            ("new.txt".to_string(), "created".to_string()),
            ("old.txt".to_string(), "modified".to_string())
        ]
    );
    // One checkpoint, with the files before and after the run.
    let checkpoints = &snapshot["session"]["checkpoints"];
    assert_eq!(checkpoints.as_array().map(Vec::len), Some(1));
    assert!(checkpoints[0]["after"].is_object());
    assert!(!gaps_run::lease_on_disk(&app));
}
