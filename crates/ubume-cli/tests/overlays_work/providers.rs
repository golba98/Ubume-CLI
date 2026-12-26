//! The providers of the work overlay tests, as the parity script `overlays_work_screens.ts`
//! scripts them: they write a file in the project, and may ask the user first.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ubume_core::providers::types::{
    ProviderEvent, ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult,
};
use ubume_core::session::types::{RunToolActivity, ToolStatus};
use ubume_json::{Tri, Value, from_str, stringify, to_value};

use super::plan::START;
use crate::gaps_run::Scripted;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The request the approving providers ask about.
pub fn approval_request(n: usize) -> ToolApprovalRequest {
    let text = format!(
        r#"{{"requestId":"req-{n}","tool":"Write","signature":"Write notes.txt ({n})","paths":["notes.txt"],"provider":"Claude","kind":"file","description":"Create the notes file in the project folder.","details":"Request {n}: the notes file does not exist yet.","actions":[{{"id":"allow-once","label":"Allow once","decision":"allow-once"}},{{"id":"allow-run","label":"Allow this exact action for this run","decision":"allow-for-run"}},{{"id":"deny","label":"Deny","decision":"deny"}}]}}"#
    );
    from_str(&text).expect("a request")
}

fn allowed(answer: &ToolApprovalResult) -> bool {
    match answer {
        ToolApprovalResult::Decision(decision) => !matches!(decision, ToolApprovalDecision::Deny),
        ToolApprovalResult::Selection(selection) => matches!(
            selection.action_id.as_deref(),
            Some("allow-once" | "allow-run" | "allow-for-run")
        ),
    }
}

/// The provider a scenario names: `writer`, `gated`, `approving` or `approving-twice`. The
/// gate is the file a gated run waits for.
pub fn provider(kind: &str, gate: PathBuf) -> Option<Arc<Scripted>> {
    let runs = Arc::new(AtomicUsize::new(0));
    let kind = kind.to_string();
    match kind.as_str() {
        "none" => None,
        "writer" | "gated" | "approving" | "approving-twice" => {
            Some(Scripted::new(move |_, options, handlers, token| {
                let run = runs.fetch_add(1, Ordering::SeqCst) + 1;
                let notes = PathBuf::from(&options.workspace_root).join("notes.txt");
                pause(30);
                match kind.as_str() {
                    "gated" => {
                        while !gate.exists() && !token.is_cancelled() {
                            pause(20);
                        }
                        let _ = std::fs::write(&notes, format!("gated run {run}\n"));
                        handlers.event(ProviderEvent::Response(format!("Finished run {run}.")));
                    }
                    "approving" | "approving-twice" => {
                        let asks = if kind == "approving" { 1 } else { 2 };
                        let mut answers = Vec::new();
                        for n in 1..=asks {
                            answers.push(handlers.tool_approval(approval_request(n), token));
                        }
                        if answers.iter().all(allowed) {
                            let _ = std::fs::write(&notes, "approved notes\n");
                        }
                        let listed: Vec<Value> = answers
                            .iter()
                            .map(|answer| to_value(answer).expect("an answer"))
                            .collect();
                        handlers.event(ProviderEvent::Response(format!(
                            "Answers: {}",
                            stringify(&Value::Array(listed))
                        )));
                    }
                    _ => {
                        let activity = |status, finished: bool| RunToolActivity {
                            authorization: None,
                            id: "tool-1".to_string(),
                            command: "cat keep.txt".to_string(),
                            status,
                            started_at: START,
                            completed_at: if finished {
                                Tri::Value(START)
                            } else {
                                Tri::Absent
                            },
                            summary: if finished {
                                Tri::Value("Read keep.txt".to_string())
                            } else {
                                Tri::Absent
                            },
                            output: finished.then(|| "keep\n".to_string()),
                            output_truncated: None,
                            stream_seq: None,
                            details: Default::default(),
                        };
                        handlers.event(ProviderEvent::ToolActivity(activity(
                            ToolStatus::Running,
                            false,
                        )));
                        let text = if run == 1 {
                            "line one\nline two\nline three\n".to_string()
                        } else {
                            format!("run {run}\n")
                        };
                        let _ = std::fs::write(&notes, text);
                        handlers.event(ProviderEvent::ToolActivity(activity(
                            ToolStatus::Completed,
                            true,
                        )));
                        handlers
                            .event(ProviderEvent::AssistantDelta("Working on it. ".to_string()));
                        handlers.event(ProviderEvent::Response(
                            "Done: wrote notes.txt with three lines.".to_string(),
                        ));
                    }
                }
            }))
        }
        other => panic!("unknown provider {other}"),
    }
}
