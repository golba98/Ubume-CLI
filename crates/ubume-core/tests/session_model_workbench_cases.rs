//! Ports the reference's `workbench.test.ts`, plus the behaviour of keys this version does
//! not know when a loaded snapshot is changed and saved again.

use ubume_core::clock::ManualClock;
use ubume_core::session::conversation::to_provider_conversation_history;
use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::types::{
    AssistantEvent, RunEvent, RunPlanBlock, RunResponseSegment, RunToolActivity, StreamStatus,
    SystemEvent, TimelineEvent, ToolStatus, UiState, UserPromptEvent,
};
use ubume_core::session::workbench::{
    PromptQueue, TOOL_OUTPUT_BYTES, ToolOutputBudget, WorkbenchSnapshot, events_before_turn,
    parse_workbench, queued_prompt, restored_events,
};
use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};
use ubume_json::{Tri, Value, json};

fn clock() -> ManualClock {
    ManualClock::new(1_700_000_000_000.0)
}

/// The reference test's `emptySnapshot()`, as saved JSON.
fn empty_snapshot() -> Value {
    json!({
        "version": 1,
        "events": [],
        "uiState": { "kind": "IDLE" },
        "plan": { "kind": "idle" },
        "draft": "draft",
        "cursor": 3,
        "history": ["earlier"],
        "pastes": [],
        "images": [],
        "files": [],
        "queue": [],
        "checkpoints": [],
    })
}

/// A snapshot with one field family replaced.
fn corrupt_snapshot(patch: Value) -> Value {
    let mut snapshot = empty_snapshot();
    for (key, value) in patch.as_object().unwrap() {
        snapshot[key.as_str()] = value.clone();
    }
    snapshot
}

#[test]
fn queue_is_fifo_and_duplicate_async_drains_cannot_dispatch_twice() {
    let clock = clock();
    let mut queue = PromptQueue::new();
    queue.push(queued_prompt("first", "expanded first", &[], &clock));
    queue.push(queued_prompt("second", "second", &[], &clock));
    // The first drain is claimed and its start is in flight.
    assert!(queue.begin_drain());
    let item = queue.next_to_start().unwrap();
    let received = vec![item.submitted.clone()];
    // A second drain meanwhile is refused without starting anything.
    let duplicate: Result<bool, String> =
        queue.drain(None, |_| -> Result<bool, String> { panic!("duplicate") });
    assert_eq!(duplicate, Ok(false));
    assert!(queue.finish_start(true));
    assert_eq!(received, ["expanded first"]);
    let displays: Vec<_> = queue
        .items
        .iter()
        .map(|item| item.display.as_str())
        .collect();
    assert_eq!(displays, ["second"]);
}

#[test]
fn failed_acceptance_retains_instruction_and_pauses_queue() {
    let mut queue = PromptQueue::new();
    queue.push(queued_prompt("first", "first", &[], &clock()));
    assert_eq!(queue.drain::<String>(None, |_| Ok(false)), Ok(false));
    assert_eq!(queue.items.len(), 1);
    assert!(queue.paused);
    let items = queue.items.clone();
    queue.restore(items);
    assert_eq!(queue.drain::<String>(None, |_| Ok(true)), Ok(false));
}

#[test]
fn a_start_that_fails_pauses_the_queue_and_reports_the_error() {
    let mut queue = PromptQueue::new();
    queue.push(queued_prompt("first", "first", &[], &clock()));
    assert_eq!(
        queue.drain(None, |_| Err("boom".to_string())),
        Err("boom".to_string())
    );
    assert!(queue.paused);
    assert!(!queue.is_draining());
    assert_eq!(queue.items.len(), 1);
    // So does a readiness check that fails.
    queue.paused = false;
    assert_eq!(
        queue.drain(Some(&mut || Err("not ready".to_string())), |_| Ok(true)),
        Err("not ready".to_string())
    );
    assert!(queue.paused);
}

#[test]
fn queue_reorder_and_delete_preserve_immutable_attachment_input() {
    let clock = clock();
    let mut queue = PromptQueue::new();
    let first = queued_prompt("chip", "file snapshot", &[], &clock);
    let second = queued_prompt("b", "b", &[], &clock);
    queue.push(first.clone());
    queue.push(second.clone());
    queue.move_by(&second.id, -1);
    queue.remove(&first.id);
    assert_eq!(queue.items, vec![second]);
    assert_eq!(first.submitted, "file snapshot");
    assert_ne!(
        first.id, queue.items[0].id,
        "every prompt gets its own identity"
    );
}

#[test]
fn resume_validates_snapshot_and_discards_active_process_state() {
    let mut snapshot = empty_snapshot();
    snapshot["uiState"] = json!({ "kind": "THINKING", "turnId": 99 });
    let parsed = parse_workbench(&snapshot).unwrap();
    assert_eq!(parsed.ui_state, UiState::Idle);
    assert_eq!(parsed.draft, "draft");
    assert_eq!(parsed.cursor, 3);
    assert_eq!(parsed.history, ["earlier"]);
    let mut files = snapshot.clone();
    files["files"] = json!([["token", null]]);
    assert!(parse_workbench(&files).is_none());
    let mut queue = snapshot.clone();
    queue["queue"] = json!([{ "id": "bad" }]);
    assert!(parse_workbench(&queue).is_none());
    let mut events = snapshot.clone();
    events["events"] = json!([{ "id": 1, "type": "run" }]);
    assert!(parse_workbench(&events).is_none());
}

#[test]
fn restored_partial_replies_stay_visible_and_completed_turns_preserve_ids() {
    let events = restored_events(&[TimelineEvent::Assistant(AssistantEvent {
        id: 1,
        created_at: 1.0,
        content: String::new(),
        content_chunks: vec!["partial".into(), " answer".into()],
        turn_id: 22,
    })]);
    let TimelineEvent::Assistant(assistant) = &events[0] else {
        panic!("assistant expected");
    };
    assert_eq!(assistant.content, "partial answer");
    assert_eq!(assistant.turn_id, 22);
    assert!(assistant.content_chunks.is_empty());
}

#[test]
fn provider_history_uses_exact_submitted_context_rather_than_folded_labels() {
    let message = ConversationMessage {
        generation_metadata: None,
        role: ConversationMessageRole::User,
        content: "[Pasted Content 1,000 chars]".into(),
        activity_summary: None,
        submitted_content: Some("full context".into()),
        turn_id: None,
        created_at: None,
    };
    let history = to_provider_conversation_history(&[message], false);
    assert_eq!(
        ubume_json::to_string(&history).unwrap(),
        r#"[{"role":"user","content":"full context"}]"#
    );
}

fn tool(id: &str, output: Option<String>) -> RunToolActivity {
    RunToolActivity {
        authorization: None,
        id: id.into(),
        command: "echo".into(),
        status: ToolStatus::Completed,
        started_at: 1.0,
        completed_at: Tri::Absent,
        summary: Tri::Absent,
        output,
        output_truncated: None,
        stream_seq: None,
        details: Default::default(),
    }
}

#[test]
fn tool_output_is_byte_bounded_without_charging_repeated_updates_twice() {
    let mut budget = ToolOutputBudget::new();
    let activity = tool("same", Some("字".repeat(TOOL_OUTPUT_BYTES)));
    let first = budget.bound(&activity);
    let second = budget.bound(&activity);
    assert!(first.output.as_ref().unwrap().len() <= TOOL_OUTPUT_BYTES);
    assert_eq!(first.output_truncated, Some(true));
    assert_eq!(second.output, first.output);
    // Without output there is nothing to bound or charge.
    assert_eq!(budget.bound(&tool("none", None)), tool("none", None));
}

fn running_run() -> RunEvent {
    serde_json::from_value(json!({
        "id": 1,
        "createdAt": 1,
        "turnId": 1,
        "backendId": "codex-subprocess",
        "backendLabel": "Codex",
        "runtime": {
            "provider": "codex-subprocess", "model": "gpt-5.4", "mode": "full-auto",
            "planMode": false, "reasoningLevel": "high",
            "policy": {
                "approvalPolicy": "on-request", "sandboxMode": "workspace-write",
                "networkAccess": false, "writableRoots": [], "serviceTier": "flex",
                "personality": "none", "allowExternalFileImport": true,
                "attachmentDir": "attachments"
            }
        },
        "prompt": "prompt",
        "summary": "",
        "status": "running",
        "progressEntries": [],
        "toolActivities": [],
        "activity": [],
        "touchedFileCount": 0,
        "truncatedOutput": false,
        "startedAt": 1,
        "durationMs": null,
    }))
    .unwrap()
}

#[test]
fn resume_finalizes_streamed_segments_so_interrupted_turns_do_not_keep_live_cursors() {
    let mut run = running_run();
    run.response_segments = Some(vec![RunResponseSegment {
        id: "segment".into(),
        stream_seq: 1,
        chunks: vec!["partial".into()],
        status: StreamStatus::Active,
        started_at: 1.0,
    }]);
    run.plan = Tri::Value(RunPlanBlock {
        id: "plan".into(),
        stream_seq: 2,
        chunks: vec!["partial plan".into()],
        status: StreamStatus::Active,
        started_at: 1.0,
    });
    run.active_response_segment_id = Tri::Value("segment".into());
    let original = TimelineEvent::Run(Box::new(run));
    let restored = restored_events(std::slice::from_ref(&original));
    let TimelineEvent::Run(restored) = &restored[0] else {
        panic!("run expected");
    };
    assert_eq!(restored.status.id(), "canceled");
    assert_eq!(restored.summary, "Interrupted before the session closed");
    assert_eq!(
        restored.response_segments.as_ref().unwrap()[0].status,
        StreamStatus::Completed
    );
    assert_eq!(
        restored.plan.value().map(|plan| plan.status),
        Some(StreamStatus::Completed)
    );
    assert_eq!(restored.active_response_segment_id, Tri::Null);
    let TimelineEvent::Run(original) = &original else {
        unreachable!()
    };
    assert_eq!(
        original.response_segments.as_ref().unwrap()[0].status,
        StreamStatus::Active
    );
}

#[test]
fn queue_rechecks_pause_removal_and_order_after_shutdown_completes() {
    for change in ["pause", "remove", "reorder"] {
        let clock = clock();
        let mut queue = PromptQueue::new();
        let first = queued_prompt("first", "first", &[], &clock);
        let second = queued_prompt("second", "second", &[], &clock);
        queue.push(first.clone());
        queue.push(second.clone());
        // The drain is claimed while the previous run shuts down.
        assert!(queue.begin_drain());
        match change {
            "pause" => queue.paused = true,
            "remove" => queue.remove(&first.id),
            _ => queue.move_by(&second.id, -1),
        }
        // Shutdown finished: the drain checks the queue again.
        let mut started: Vec<String> = Vec::new();
        if let Some(item) = queue.next_to_start() {
            started.push(item.id.clone());
            queue.finish_start(true);
        }
        let want = if change == "pause" {
            vec![]
        } else {
            vec![second.id.clone()]
        };
        assert_eq!(started, want, "after {change}");
        assert!(!queue.is_draining());
    }
}

#[test]
fn conversation_rewind_drops_later_events_without_turn_ids() {
    let system = |id: i64, title: &str| {
        TimelineEvent::System(SystemEvent {
            id,
            created_at: id as f64,
            title: title.into(),
            content: String::new(),
        })
    };
    let user = |id: i64, turn_id: i64| {
        TimelineEvent::User(UserPromptEvent {
            id,
            created_at: id as f64,
            prompt: String::new(),
            turn_id,
        })
    };
    let events = [
        system(1, "before"),
        user(2, 1),
        user(3, 2),
        system(4, "later"),
    ];
    let ids: Vec<_> = events_before_turn(&events, 2)
        .iter()
        .map(TimelineEvent::id)
        .collect();
    assert_eq!(ids, [1, 2]);
    assert_eq!(events_before_turn(&events, 9).len(), 4);
}

#[test]
fn snapshot_validation_rejects_every_corrupt_field_family() {
    // A cursor beyond the draft would corrupt editing after restore.
    assert!(parse_workbench(&corrupt_snapshot(json!({ "cursor": 99 }))).is_none());
    assert!(parse_workbench(&corrupt_snapshot(json!({ "history": ["ok", 5] }))).is_none());
    assert!(
        parse_workbench(&corrupt_snapshot(
            json!({ "pastes": [["token", ["line", 7]]] })
        ))
        .is_none()
    );
    assert!(
        parse_workbench(&corrupt_snapshot(
            json!({ "images": [["token", { "path": "/p", "name": "n" }]] })
        ))
        .is_none()
    );
    assert!(
        parse_workbench(&corrupt_snapshot(json!({
            "checkpoints": [
                { "id": "cp", "turnId": 0, "messageCount": 0, "prompt": "p", "before": { "complete": true } }
            ]
        })))
        .is_none()
    );
    assert!(
        parse_workbench(&corrupt_snapshot(json!({
            "restoredFileBoundary": { "complete": "yes", "skipped": [], "files": {} }
        })))
        .is_none()
    );
}

#[test]
fn snapshot_checkpoints_validate_their_file_boundaries() {
    let valid_boundary = json!({
        "complete": true,
        "skipped": [],
        "files": { "a.txt": { "hash": "a".repeat(64), "mode": 0o644 } },
    });
    let checkpoint = json!({
        "id": "cp-1",
        "turnId": 2,
        "messageCount": 2,
        "prompt": "do it",
        "before": valid_boundary,
    });
    let parsed =
        parse_workbench(&corrupt_snapshot(json!({ "checkpoints": [checkpoint] }))).unwrap();
    assert_eq!(
        ubume_json::to_value(&parsed.checkpoints).unwrap(),
        json!([checkpoint])
    );
    let mut bad = checkpoint.clone();
    bad["before"]["files"] = json!({ "a.txt": { "hash": "zz", "mode": 6 } });
    assert!(parse_workbench(&corrupt_snapshot(json!({ "checkpoints": [bad] }))).is_none());
}

#[test]
fn restore_keeps_only_the_ui_and_plan_states_that_survive_a_restart() {
    // An awaiting question survives; mid-run states restart idle.
    let awaiting =
        json!({ "kind": "AWAITING_USER_ACTION", "turnId": 4, "question": "Which file?" });
    assert_eq!(
        parse_workbench(&corrupt_snapshot(json!({ "uiState": awaiting })))
            .unwrap()
            .ui_state,
        UiState::AwaitingUserAction {
            turn_id: 4,
            question: "Which file?".into()
        }
    );
    assert_eq!(
        parse_workbench(&corrupt_snapshot(
            json!({ "uiState": { "kind": "RESPONDING", "turnId": 9 } })
        ))
        .unwrap()
        .ui_state,
        UiState::Idle
    );

    // The user-facing plan review states survive; a generating plan restarts idle.
    let review_plan = json!({
        "kind": "awaiting_action",
        "originalPrompt": "p",
        "executionMode": "auto-edit",
        "constraints": [],
        "planFilePath": null,
        "currentPlan": "the plan",
    });
    let parsed = parse_workbench(&corrupt_snapshot(json!({ "plan": review_plan }))).unwrap();
    assert_eq!(ubume_json::to_value(&parsed.plan).unwrap(), review_plan);
    let generating = json!({
        "kind": "generating",
        "originalPrompt": "p",
        "executionMode": "suggest",
        "constraints": [],
        "planFilePath": null,
        "currentPlan": null,
        "pendingFeedback": null,
    });
    assert_eq!(
        parse_workbench(&corrupt_snapshot(json!({ "plan": generating })))
            .unwrap()
            .plan,
        PlanFlowState::Idle
    );
}

#[test]
fn unknown_snapshot_fields_from_a_newer_version_survive_a_parse_round_trip() {
    let parsed = parse_workbench(&corrupt_snapshot(
        json!({ "futureField": { "nested": true } }),
    ))
    .unwrap();
    let saved = parsed.to_json().unwrap();
    assert_eq!(saved["futureField"], json!({ "nested": true }));
}

#[test]
fn restoring_queue_contents_pauses_draining_until_the_queue_is_unpaused() {
    let mut queue = PromptQueue::new();
    queue.restore(vec![queued_prompt("display", "submitted", &[], &clock())]);
    assert!(queue.paused);
    assert_eq!(queue.items.len(), 1);
    let mut started: Vec<String> = Vec::new();
    let paused_drain = queue.drain::<String>(None, |item| {
        started.push(item.submitted.clone());
        Ok(true)
    });
    assert_eq!(paused_drain, Ok(false));
    assert!(started.is_empty());
    queue.paused = false;
    let active_drain = queue.drain::<String>(None, |item| {
        started.push(item.submitted.clone());
        Ok(true)
    });
    assert_eq!(active_drain, Ok(true));
    assert_eq!(started, ["submitted"]);
    assert!(queue.items.is_empty());
}

// ─── Unknown keys after changes ─────────────────────────────────────────────────────────

fn snapshot_with_unknown_keys() -> WorkbenchSnapshot {
    let value = corrupt_snapshot(json!({
        "futureTop": [1, 2],
        "uiState": { "kind": "AWAITING_USER_ACTION", "turnId": 1, "question": "q", "futureUi": 1 },
        "events": [
            { "id": 1, "type": "system", "createdAt": 1, "title": "t", "content": "c" },
            { "id": 2, "type": "user", "createdAt": 2, "prompt": "p", "turnId": 1, "futureUser": "kept" },
            { "id": 3, "type": "user", "createdAt": 3, "prompt": "q", "turnId": 2, "futureLater": true },
            {
                "id": 4, "type": "shell", "createdAt": 4, "command": "ls", "lines": [],
                "stderrLines": [], "status": "completed", "futureShell": null
            },
        ],
    }));
    parse_workbench(&value).unwrap()
}

#[test]
fn unknown_event_keys_follow_their_event_through_rewinds_and_new_events() {
    let snapshot = snapshot_with_unknown_keys();
    let mut events = events_before_turn(&snapshot.events, 2);
    events.push(TimelineEvent::User(UserPromptEvent {
        id: 9,
        created_at: 9.0,
        prompt: "new".into(),
        turn_id: 2,
    }));
    let next = WorkbenchSnapshot { events, ..snapshot };
    let saved = next.to_json().unwrap();
    assert_eq!(saved["futureTop"], json!([1, 2]));
    assert_eq!(saved["events"][1]["futureUser"], json!("kept"));
    assert!(saved["events"][2].get("futureLater").is_none());
    assert_eq!(saved["events"].as_array().unwrap().len(), 3);
}

#[test]
fn keys_the_model_adds_are_dropped_until_the_value_changes() {
    let snapshot = snapshot_with_unknown_keys();
    // The shell event left out its exit code and duration; they stay out.
    let saved = snapshot.to_json().unwrap();
    assert!(saved["events"][3].get("exitCode").is_none());
    assert!(saved["events"][3].get("durationMs").is_none());
    assert_eq!(saved["events"][3]["futureShell"], Value::Null);
    let mut changed = snapshot.clone();
    if let TimelineEvent::Shell(shell) = &mut changed.events[3] {
        shell.exit_code = Some(0);
    }
    let saved = changed.to_json().unwrap();
    assert_eq!(saved["events"][3]["exitCode"], json!(0));
    assert!(saved["events"][3].get("durationMs").is_none());
}

#[test]
fn a_replaced_ui_state_does_not_inherit_the_old_ones_unknown_keys() {
    let snapshot = snapshot_with_unknown_keys();
    assert_eq!(snapshot.to_json().unwrap()["uiState"]["futureUi"], json!(1));
    let idle = WorkbenchSnapshot {
        ui_state: UiState::Idle,
        ..snapshot
    };
    assert_eq!(
        idle.to_json().unwrap()["uiState"],
        json!({ "kind": "IDLE" })
    );
}

#[test]
fn a_new_snapshot_has_no_unknown_keys_and_reads_back_unchanged() {
    let snapshot = parse_workbench(&empty_snapshot()).unwrap();
    assert!(snapshot.unknown.is_empty());
    let text = ubume_json::to_string(&snapshot).unwrap();
    assert_eq!(
        text,
        r#"{"version":1,"events":[],"uiState":{"kind":"IDLE"},"plan":{"kind":"idle"},"draft":"draft","cursor":3,"history":["earlier"],"pastes":[],"images":[],"files":[],"queue":[],"checkpoints":[]}"#
    );
    let read: WorkbenchSnapshot = ubume_json::from_str(&text).unwrap();
    assert_eq!(read, snapshot);
    assert!(ubume_json::from_str::<WorkbenchSnapshot>(r#"{"version":2}"#).is_err());
}
