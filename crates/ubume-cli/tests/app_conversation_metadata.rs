//! The pure helpers of the conversation metadata against the reference's output.

use serde::Deserialize;
use ubume_cli::app::conversation::conversation_metadata::{
    conversation_char_count, interrupted_run_message, prompt_history_from_messages,
    rewind_checkpoints,
};
use ubume_core::Platform;
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::session::chat_lifecycle::{RunEventParams, create_run_event};
use ubume_core::session::types::{AssistantEvent, RunStatus, TimelineEvent, UserPromptEvent};
use ubume_core::workspace::conversation_store::ConversationMessage;
use ubume_json::{Value, to_value};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageCase {
    messages: Vec<ConversationMessage>,
    char_count: u64,
    history: Vec<String>,
    rewind: Vec<Value>,
}

#[derive(Deserialize)]
struct EventSpec {
    kind: String,
    status: Option<String>,
    #[serde(rename = "turnId")]
    turn_id: i64,
    content: Option<String>,
    chunks: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct InterruptedCase {
    events: Vec<EventSpec>,
    messages: Vec<ConversationMessage>,
    result: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    message_cases: Vec<MessageCase>,
    interrupted_cases: Vec<InterruptedCase>,
}

fn event(spec: &EventSpec) -> TimelineEvent {
    match spec.kind.as_str() {
        "assistant" => TimelineEvent::Assistant(AssistantEvent {
            id: 2,
            created_at: 0.0,
            content: spec.content.clone().unwrap_or_default(),
            content_chunks: spec.chunks.clone().unwrap_or_default(),
            turn_id: spec.turn_id,
        }),
        "run" => {
            let runtime = resolve_runtime_config(&default_runtime_config(), Platform::current());
            let mut run = create_run_event(
                RunEventParams {
                    id: 1,
                    backend_id: "b".to_string(),
                    backend_label: "B".to_string(),
                    runtime,
                    prompt: "p".to_string(),
                    turn_id: spec.turn_id,
                    started_at_ms: None,
                    approved_plan: None,
                    response_presentation: None,
                },
                &ManualClock::new(0.0),
            );
            run.status = match spec.status.as_deref() {
                Some("running") => RunStatus::Running,
                _ => RunStatus::Completed,
            };
            TimelineEvent::Run(Box::new(run))
        }
        _ => TimelineEvent::User(UserPromptEvent {
            id: 0,
            created_at: 0.0,
            prompt: "q".to_string(),
            turn_id: spec.turn_id,
        }),
    }
}

#[test]
fn counts_history_and_rewind_points_match_the_reference() {
    let golden: Golden = load_golden("cli", "app_conversation_metadata.json");
    let mut report = Report::default();
    for (index, case) in golden.message_cases.iter().enumerate() {
        report.check(
            || format!("case {index}: characters"),
            conversation_char_count(&case.messages),
            case.char_count,
        );
        report.check(
            || format!("case {index}: history"),
            prompt_history_from_messages(&case.messages),
            case.history.clone(),
        );
        let rewind: Vec<Value> = rewind_checkpoints(&[], &case.messages)
            .iter()
            .map(|point| to_value(point).expect("a value"))
            .collect();
        report.check(
            || format!("case {index}: rewind"),
            rewind,
            case.rewind.clone(),
        );
    }
    report.finish("conversation metadata counts");
}

#[test]
fn the_interrupted_run_message_matches_the_reference() {
    let golden: Golden = load_golden("cli", "app_conversation_metadata.json");
    let mut report = Report::default();
    for (index, case) in golden.interrupted_cases.iter().enumerate() {
        let events: Vec<TimelineEvent> = case.events.iter().map(event).collect();
        let got = interrupted_run_message(&events, &case.messages)
            .map(|message| to_value(&message).expect("a value"));
        report.check(|| format!("case {index}"), got, case.result.clone());
    }
    report.finish("interrupted run message");
}
