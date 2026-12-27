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

/// A report about a call: running, or finished with a summary and an output.
fn activity(id: &str, command: &str, finished: Option<(&str, &str)>) -> RunToolActivity {
    RunToolActivity {
        authorization: None,
        id: id.to_string(),
        command: command.to_string(),
        status: if finished.is_some() {
            ToolStatus::Completed
        } else {
            ToolStatus::Running
        },
        started_at: START,
        completed_at: finished.map_or(Tri::Absent, |_| Tri::Value(START)),
        summary: finished.map_or(Tri::Absent, |(summary, _)| Tri::Value(summary.to_string())),
        output: finished.map(|(_, output)| output.to_string()),
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    }
}

/// The provider a scenario names: `writer`, `gated`, `approving`, `approving-twice`, or
/// `refusing`, which asks about a call and reports any answer as that call's ordinary result.
/// The gate is the file a gated run waits for.
pub fn provider(kind: &str, gate: PathBuf) -> Option<Arc<Scripted>> {
    let runs = Arc::new(AtomicUsize::new(0));
    let kind = kind.to_string();
    match kind.as_str() {
        "none" => None,
        "writer" | "gated" | "approving" | "approving-twice" | "refusing" => {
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
                    "refusing" => {
                        let mut request = approval_request(1);
                        request.tool_use_id = Some("call-1".to_string());
                        let report = |finished| {
                            let call = activity("call-1", "write notes.txt", finished);
                            handlers.event(ProviderEvent::ToolActivity(call));
                        };
                        report(None);
                        handlers.tool_approval(request, token);
                        // Some report the end of a call more than once.
                        report(Some(("Not allowed", "The user said no.")));
                        report(Some(("Not allowed", "The user said no.")));
                        handlers.event(ProviderEvent::Response("I may not.".to_string()));
                    }
                    _ => {
                        handlers.event(ProviderEvent::ToolActivity(activity(
                            "tool-1",
                            "cat keep.txt",
                            None,
                        )));
                        let text = if run == 1 {
                            "line one\nline two\nline three\n".to_string()
                        } else {
                            format!("run {run}\n")
                        };
                        let _ = std::fs::write(&notes, text);
                        handlers.event(ProviderEvent::ToolActivity(activity(
                            "tool-1",
                            "cat keep.txt",
                            Some(("Read keep.txt", "keep\n")),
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
