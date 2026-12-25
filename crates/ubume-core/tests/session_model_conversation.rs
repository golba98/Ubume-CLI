//! Replays the conversation goldens dumped from the reference by
//! `parity/core/session_model_conversation.ts`, and ports the reference's
//! `conversation.test.ts`.

use std::sync::Mutex;
use std::time::Instant;

use ubume_core::clock::{Clock, ManualClock, Millis};
use ubume_core::provider_launcher::types::{LocalBackendId, ProviderId};
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderRoute};
use ubume_core::session::conversation::{
    ResumeRouteMetadata, build_resumed_provider_route, conversation_messages_to_timeline,
    format_conversation_history, select_conversation_context, to_provider_conversation_history,
};
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use ubume_json::Value;
use ubume_testkit::{Report, golden_dir};

fn golden(name: &str) -> Value {
    let path = golden_dir("core").join(name);
    let text = std::fs::read_to_string(&path).expect("the golden is readable");
    ubume_json::parse(&text).expect("the golden is JSON")
}

fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    ubume_json::stringify(&sorted(value))
}

fn as_canonical<T: serde::Serialize>(value: &T) -> String {
    canonical(&ubume_json::to_value(value).expect("serializes"))
}

/// A wall clock that moves 7 ms forward every time it is read, like the parity script's.
struct CountingClock(Mutex<Millis>);

impl Clock for CountingClock {
    fn now_ms(&self) -> Millis {
        let mut now = self.0.lock().unwrap();
        *now += 7.0;
        *now
    }

    fn instant(&self) -> Instant {
        Instant::now()
    }
}

fn messages(value: &Value) -> Vec<ConversationMessage> {
    serde_json::from_value(value.clone()).expect("messages read")
}

#[test]
fn saved_messages_become_the_reference_timeline() {
    let golden = golden("session_model_conversation.json");
    let mut report = Report::default();
    for (index, case) in golden["timelines"].as_array().unwrap().iter().enumerate() {
        let input = messages(&case["messages"]);
        let clock = CountingClock(Mutex::new(case["clockStart"].as_f64().unwrap()));
        let mut event_id = case["eventStart"].as_i64().unwrap();
        let mut turn = case["turnStart"].as_i64().unwrap();
        let mut zero_given = false;
        let mut next_event = || {
            event_id += 1;
            event_id
        };
        let events = match case["turnMode"].as_str().unwrap() {
            "none" => conversation_messages_to_timeline(&input, &mut next_event, None, &clock),
            "counter" => {
                let mut next_turn = || {
                    turn += 1;
                    turn - 1
                };
                conversation_messages_to_timeline(
                    &input,
                    &mut next_event,
                    Some(&mut next_turn),
                    &clock,
                )
            }
            _ => {
                let mut next_turn = || {
                    if !zero_given {
                        zero_given = true;
                        return 0;
                    }
                    turn += 1;
                    turn - 1
                };
                conversation_messages_to_timeline(
                    &input,
                    &mut next_event,
                    Some(&mut next_turn),
                    &clock,
                )
            }
        };
        report.check(
            || format!("timeline {index}"),
            as_canonical(&events),
            canonical(&case["events"]),
        );
        report.check(
            || format!("timeline {index} next turn"),
            turn,
            case["nextTurn"].as_i64().unwrap(),
        );
        report.check(
            || format!("timeline {index} next event"),
            event_id,
            case["nextEvent"].as_i64().unwrap(),
        );
    }
    report.finish("conversation timeline");
}

#[test]
fn provider_history_matches_the_reference() {
    let golden = golden("session_model_conversation.json");
    let mut report = Report::default();
    for (index, case) in golden["histories"].as_array().unwrap().iter().enumerate() {
        let input = messages(&case["messages"]);
        report.check(
            || format!("history {index} plain"),
            as_canonical(&to_provider_conversation_history(&input, false)),
            canonical(&case["plain"]),
        );
        report.check(
            || format!("history {index} with summaries"),
            as_canonical(&to_provider_conversation_history(&input, true)),
            canonical(&case["withSummaries"]),
        );
        report.check(
            || format!("history {index} formatted"),
            format_conversation_history(&input),
            case["formatted"].as_str().unwrap().to_string(),
        );
    }
    for (index, case) in golden["selections"].as_array().unwrap().iter().enumerate() {
        let input = messages(&case["messages"]);
        let limit = match &case["limit"] {
            Value::Null => None,
            Value::String(_) => Some(f64::NAN),
            number => number.as_f64(),
        };
        report.check(
            || format!("selection {index} at {limit:?}"),
            as_canonical(&select_conversation_context(&input, limit)),
            canonical(&case["selected"]),
        );
    }
    report.finish("conversation history");
}

#[test]
fn resumed_routes_match_the_reference() {
    let golden = golden("session_model_conversation.json");
    let mut report = Report::default();
    let mut unknown_kinds = 0;
    for case in golden["routes"].as_array().unwrap() {
        let metadata = &case["metadata"];
        let local_backend = metadata["localBackend"]
            .as_str()
            .map(|id| LocalBackendId::from_id(id).unwrap());
        let route = build_resumed_provider_route(
            ResumeRouteMetadata {
                model_id: metadata["modelId"].as_str().unwrap(),
                backend_kind: metadata["backendKind"].as_str(),
                reasoning: metadata["reasoning"].as_str(),
                local_backend,
            },
            ProviderId::from_id(case["providerId"].as_str().unwrap()).unwrap(),
            ProviderBackendKind::from_id(case["fallback"].as_str().unwrap()).unwrap(),
        );
        let want_kind = case["route"]["backendKind"].as_str().unwrap();
        if ProviderBackendKind::from_id(want_kind).is_none() {
            // The reference passes a saved kind it does not know through unchanged; a route
            // here holds only known kinds, so the fallback is used instead.
            unknown_kinds += 1;
            assert_eq!(route.backend_kind.id(), case["fallback"].as_str().unwrap());
            continue;
        }
        report.check(
            || format!("route {case}"),
            as_canonical(&route),
            canonical(&case["route"]),
        );
    }
    assert!(unknown_kinds > 0, "the corpus holds unknown saved kinds");
    report.finish("resumed routes");
}

fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content: content.into(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

use ConversationMessageRole::{Assistant, User};

#[test]
fn conversation_context_restores_dialogue_as_normal_user_and_assistant_timeline_events() {
    let mut next_id = 0;
    let events = conversation_messages_to_timeline(
        &[message(User, "Hello"), message(Assistant, "Hi there")],
        &mut || {
            next_id += 1;
            next_id
        },
        None,
        &ManualClock::new(1.0),
    );
    let kinds: Vec<_> = events.iter().map(TimelineEvent::type_name).collect();
    assert_eq!(kinds, ["user", "assistant"]);
    assert_eq!(events[0].turn_id(), Some(1));
    assert_eq!(events[1].turn_id(), Some(1));
}

#[test]
fn resumed_assistant_replies_show_their_saved_activity_summary() {
    let mut next_id = 0;
    let mut reply = message(Assistant, "Done.");
    reply.activity_summary = Some("Files changed: index.html (created)".into());
    let events = conversation_messages_to_timeline(
        &[message(User, "Build it"), reply],
        &mut || {
            next_id += 1;
            next_id
        },
        None,
        &ManualClock::new(1.0),
    );
    let TimelineEvent::Assistant(assistant) = &events[1] else {
        panic!("assistant expected");
    };
    assert_eq!(
        assistant.content,
        "Done.\n\n---\nFiles changed: index.html (created)"
    );
}

#[test]
fn provider_history_strips_extra_fields_and_folds_summaries_only_when_requested() {
    let mut reply = message(Assistant, "Done.");
    reply.activity_summary = Some("Commands run: npm test".into());
    let input = [message(User, "Build it"), reply];
    assert_eq!(
        to_provider_conversation_history(&input, false),
        vec![message(User, "Build it"), message(Assistant, "Done.")]
    );
    assert_eq!(
        to_provider_conversation_history(&input, true)[1].content,
        "Done.\n\nCommands run: npm test"
    );
}

#[test]
fn conversation_context_keeps_complete_history_while_selecting_only_a_request_tail() {
    let input = [
        message(User, "old"),
        message(Assistant, "old answer"),
        message(User, "new"),
        message(Assistant, "new answer"),
    ];
    let selected: Vec<_> = select_conversation_context(&input, Some(13.0))
        .into_iter()
        .map(|message| message.content)
        .collect();
    assert_eq!(selected, ["new", "new answer"]);
    assert_eq!(input.len(), 4);
}

#[test]
fn conversation_context_serializes_prior_turns_without_credentials_or_provider_state() {
    assert_eq!(
        format_conversation_history(&[message(User, "Question"), message(Assistant, "Answer")]),
        "User:\nQuestion\n\nAssistant:\nAnswer"
    );
}

#[test]
fn resumed_local_route_keeps_the_saved_backend_instead_of_defaulting_to_lm_studio() {
    assert_eq!(
        build_resumed_provider_route(
            ResumeRouteMetadata {
                model_id: "Ornith-1.5-35B-A3B-Q4_K_M",
                backend_kind: Some("local-openai-compatible"),
                reasoning: Some("medium"),
                local_backend: Some(LocalBackendId::Unsloth),
            },
            ProviderId::Local,
            ProviderBackendKind::LocalOpenaiCompatible,
        ),
        ProviderRoute {
            provider_id: ProviderId::Local,
            model_id: "Ornith-1.5-35B-A3B-Q4_K_M".into(),
            backend_kind: ProviderBackendKind::LocalOpenaiCompatible,
            reasoning: Some("medium".into()),
            local_backend: Some(LocalBackendId::Unsloth),
        }
    );
}

#[test]
fn resumed_routes_omit_a_missing_backend_and_never_give_non_local_providers_one() {
    let legacy_local = build_resumed_provider_route(
        ResumeRouteMetadata {
            model_id: "qwen",
            backend_kind: None,
            reasoning: None,
            local_backend: None,
        },
        ProviderId::Local,
        ProviderBackendKind::LocalOpenaiCompatible,
    );
    assert_eq!(legacy_local.local_backend, None);
    assert_eq!(
        legacy_local.backend_kind,
        ProviderBackendKind::LocalOpenaiCompatible
    );
    let openai = build_resumed_provider_route(
        ResumeRouteMetadata {
            model_id: "gpt",
            backend_kind: Some("unavailable"),
            reasoning: None,
            local_backend: Some(LocalBackendId::Unsloth),
        },
        ProviderId::Openai,
        ProviderBackendKind::CodexCliAuth,
    );
    assert_eq!(openai.local_backend, None);
    assert_eq!(openai.backend_kind, ProviderBackendKind::CodexCliAuth);
    let written = ubume_json::to_value(&openai).unwrap();
    assert!(written.get("localBackend").is_none());
}

#[test]
fn restored_turns_take_ids_from_the_provided_turn_counter_so_they_cannot_collide_with_live_turns() {
    let mut next_event_id = 0;
    let mut next_turn_id = 100;
    let events = conversation_messages_to_timeline(
        &[
            message(User, "Hi"),
            message(Assistant, "Hello"),
            message(User, "Build it"),
        ],
        &mut || {
            next_event_id += 1;
            next_event_id
        },
        Some(&mut || {
            next_turn_id += 1;
            next_turn_id - 1
        }),
        &ManualClock::new(1.0),
    );
    let turns: Vec<_> = events.iter().map(TimelineEvent::turn_id).collect();
    assert_eq!(turns, [Some(100), Some(100), Some(101)]);
    assert_eq!(
        next_turn_id, 102,
        "the next live turn starts after the restored ones"
    );
}
