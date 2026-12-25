//! The reference's approval queue tests (`providerApprovalQueue.test.ts`). Prompts run on the
//! queue's own threads here, so each test waits for the state it expects instead of yielding
//! to an event loop.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_core::cancel::CancelToken;
use ubume_core::provider_runtime::provider_approval_queue::{
    ProviderApprovalOutcome, ProviderApprovalQueue, ProviderApprovalQueueOptions,
};
use ubume_core::providers::tool_approval::{
    selected_tool_approval_action, tool_approval_actions, tool_approval_request_id,
};
use ubume_core::providers::types::{
    ProviderEvent, RunHandlers, SharedRunHandlers, ToolApprovalAction, ToolApprovalDecision,
    ToolApprovalRequest, ToolApprovalResult, ToolApprovalSelection,
};
use ubume_json::json;

fn request() -> ToolApprovalRequest {
    serde_json::from_value(json!({
        "tool": "Bash",
        "signature": "Bash:original",
        "command": "printf original",
        "paths": []
    }))
    .unwrap()
}

/// Waits up to five seconds for `done`.
fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Gives the queue's threads time to act on something that must not happen.
fn settle() {
    std::thread::sleep(Duration::from_millis(50));
}

/// Handlers whose prompt answers at once with what `answer` returns.
struct Answering<F: Fn(&ToolApprovalRequest) -> ToolApprovalResult + Send + Sync> {
    answer: F,
    asked: Mutex<usize>,
}

impl<F: Fn(&ToolApprovalRequest) -> ToolApprovalResult + Send + Sync> RunHandlers for Answering<F> {
    fn event(&self, _event: ProviderEvent) {}

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        *self.asked.lock().unwrap() += 1;
        (self.answer)(&request)
    }
}

fn answering<F: Fn(&ToolApprovalRequest) -> ToolApprovalResult + Send + Sync + 'static>(
    answer: F,
) -> Arc<Answering<F>> {
    Arc::new(Answering {
        answer,
        asked: Mutex::new(0),
    })
}

/// Handlers whose prompt waits until the test answers it, like a promise the test settles.
struct Gate {
    shown: Mutex<Sender<(ToolApprovalRequest, Sender<ToolApprovalResult>)>>,
}

impl RunHandlers for Gate {
    fn event(&self, _event: ProviderEvent) {}

    fn tool_approval(
        &self,
        request: ToolApprovalRequest,
        _withdrawn: &CancelToken,
    ) -> ToolApprovalResult {
        let (reply, answer) = mpsc::channel();
        let _ = self.shown.lock().unwrap().send((request, reply));
        // The queue stops listening once the request is withdrawn; an answer that never
        // comes leaves only this thread waiting.
        answer
            .recv()
            .unwrap_or(ToolApprovalResult::Decision(ToolApprovalDecision::Deny))
    }
}

fn gate() -> (
    Arc<Gate>,
    Receiver<(ToolApprovalRequest, Sender<ToolApprovalResult>)>,
) {
    let (shown, receiver) = mpsc::channel();
    (
        Arc::new(Gate {
            shown: Mutex::new(shown),
        }),
        receiver,
    )
}

type Outcomes = Arc<Mutex<Vec<ProviderApprovalOutcome>>>;

fn queue_of<T: Send + 'static>(
    handlers: Option<SharedRunHandlers>,
    to_approval: impl Fn(&T) -> ToolApprovalRequest + Send + Sync + 'static,
) -> (ProviderApprovalQueue<T>, Outcomes) {
    let outcomes: Outcomes = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&outcomes);
    let queue = ProviderApprovalQueue::new(ProviderApprovalQueueOptions {
        handlers,
        to_approval: Box::new(move |item| Ok(to_approval(item))),
        respond: Box::new(move |_, outcome, _| record.lock().unwrap().push(outcome)),
        on_awaiting_user: None,
        on_decision: None,
    });
    (queue, outcomes)
}

fn selection(request_id: &str, action_id: &str) -> ToolApprovalResult {
    ToolApprovalResult::Selection(ToolApprovalSelection {
        request_id: request_id.into(),
        action_id: Some(action_id.into()),
    })
}

#[test]
fn unsupported_or_mismatched_decisions_fail_closed() {
    let results = [
        selection("other", "allow-once"),
        ToolApprovalResult::Decision(ToolApprovalDecision::AllowForRun),
    ];
    for result in results {
        let answer = result.clone();
        let handlers = answering(move |_| answer.clone());
        let (queue, outcomes) = queue_of(Some(handlers), |_: &()| ToolApprovalRequest {
            allow_for_run: Some(false),
            ..request()
        });
        queue.enqueue("a", ());
        wait_until(|| !outcomes.lock().unwrap().is_empty());
        assert_eq!(
            *outcomes.lock().unwrap(),
            [ProviderApprovalOutcome::Deny],
            "{result:?}"
        );
        queue.dispose();
    }
}

/// The reference also tries `"unknown"`, `undefined`, `null` and a selection without a
/// request id. None of them is a [`ToolApprovalResult`] here, so a prompt cannot return them.
#[test]
fn unsupported_decisions_are_not_representable() {
    for value in [
        json!("unknown"),
        json!(null),
        json!({ "actionId": "allow-once" }),
    ] {
        assert!(serde_json::from_value::<ToolApprovalResult>(value).is_err());
    }
}

/// The reference treats a prompt that throws as a denial; a prompt that panics does the same.
#[test]
fn a_failing_prompt_denies() {
    let handlers = answering(|_| panic!("prompt failed"));
    let (queue, outcomes) = queue_of(Some(handlers), |_: &()| request());
    queue.enqueue("a", ());
    wait_until(|| !outcomes.lock().unwrap().is_empty());
    assert_eq!(*outcomes.lock().unwrap(), [ProviderApprovalOutcome::Deny]);
    queue.dispose();
}

#[test]
fn stable_native_action_ids_survive_filtering_and_ambiguous_semantic_decisions_deny() {
    let native = ToolApprovalRequest {
        request_id: Some("native".into()),
        actions: Some(vec![
            ToolApprovalAction {
                id: "scoped-a".into(),
                label: "Scope A".into(),
                decision: ToolApprovalDecision::AllowOnce,
            },
            ToolApprovalAction {
                id: "scoped-b".into(),
                label: "Scope B".into(),
                decision: ToolApprovalDecision::AllowOnce,
            },
        ]),
        ..request()
    };
    assert_eq!(
        selected_tool_approval_action(&native, &selection("native", "scoped-b"))
            .map(|action| action.id),
        Some("scoped-b".to_string())
    );
    assert_eq!(
        selected_tool_approval_action(
            &native,
            &ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce)
        ),
        None
    );
    let ids: Vec<String> = tool_approval_actions(&ToolApprovalRequest {
        allow_for_run: Some(false),
        ..request()
    })
    .into_iter()
    .map(|action| action.id)
    .collect();
    assert_eq!(ids, ["allow-once", "deny"]);
}

/// The reference's third menu, `null`, is the same as no menu here and gets the standard
/// actions; see the package notes.
#[test]
fn invalid_duplicate_and_empty_native_menus_never_fabricate_choices() {
    let menus = [
        Vec::new(),
        vec![
            ToolApprovalAction {
                id: "x".into(),
                label: "a".into(),
                decision: ToolApprovalDecision::AllowOnce,
            },
            ToolApprovalAction {
                id: "x".into(),
                label: "b".into(),
                decision: ToolApprovalDecision::Deny,
            },
        ],
    ];
    for actions in menus {
        let handlers = answering(|_| ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce));
        let asked = Arc::clone(&handlers);
        let (queue, outcomes) = queue_of(Some(handlers), move |_: &()| ToolApprovalRequest {
            actions: Some(actions.clone()),
            ..request()
        });
        queue.enqueue("a", ());
        wait_until(|| !outcomes.lock().unwrap().is_empty());
        assert_eq!(*asked.asked.lock().unwrap(), 0);
        assert_eq!(
            *outcomes.lock().unwrap(),
            [ProviderApprovalOutcome::Unavailable]
        );
        queue.dispose();
    }
}

#[test]
fn run_grants_cache_only_exact_signatures_while_allow_once_always_asks_again() {
    for decision in ["allow-once", "allow-for-run"] {
        let handlers = answering(move |shown| {
            selection(shown.request_id.as_deref().unwrap_or_default(), decision)
        });
        let asked = Arc::clone(&handlers);
        let (queue, outcomes) = queue_of(Some(handlers), |item: &ToolApprovalRequest| item.clone());
        queue.enqueue("a", request());
        queue.enqueue("b", request());
        queue.enqueue(
            "c",
            ToolApprovalRequest {
                signature: "changed".into(),
                command: Some("printf changed".into()),
                ..request()
            },
        );
        wait_until(|| outcomes.lock().unwrap().len() == 3);
        assert_eq!(
            *asked.asked.lock().unwrap(),
            if decision == "allow-once" { 3 } else { 2 }
        );
        assert_eq!(
            *outcomes.lock().unwrap(),
            [ProviderApprovalOutcome::Allow; 3]
        );
        queue.dispose();
    }
}

#[test]
fn withdrawal_duplicate_ids_and_disposal_never_route_late_decisions_to_another_request() {
    let (handlers, shown) = gate();
    let (queue, outcomes) = queue_of(Some(handlers), |_: &()| request());
    queue.enqueue("a", ());
    queue.enqueue("a", ());
    queue.enqueue("b", ());
    let (first, answer_first) = shown.recv_timeout(Duration::from_secs(5)).unwrap();
    settle();
    assert!(
        shown.try_recv().is_err(),
        "only one prompt is shown at a time"
    );
    queue.withdraw("a");
    let (_second, answer_second) = shown.recv_timeout(Duration::from_secs(5)).unwrap();
    let _ = answer_first.send(selection(
        first.request_id.as_deref().unwrap_or_default(),
        "allow-once",
    ));
    settle();
    assert!(outcomes.lock().unwrap().is_empty());
    queue.dispose();
    let _ = answer_second.send(ToolApprovalResult::Decision(
        ToolApprovalDecision::AllowOnce,
    ));
    settle();
    assert!(outcomes.lock().unwrap().is_empty());
    wait_until(|| queue.pending() == 0);
}

/// The reference copies the payload on enqueue so a later change to the caller's object
/// cannot alter what is approved. Here the queue owns the item, so the shown command and the
/// answered command are the same by construction; this checks they agree.
#[test]
fn payload_mutation_cannot_approve_a_different_command_than_displayed() {
    let (handlers, shown) = gate();
    let answered = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&answered);
    let queue = ProviderApprovalQueue::new(ProviderApprovalQueueOptions {
        handlers: Some(handlers),
        to_approval: Box::new(|item: &ToolApprovalRequest| Ok(item.clone())),
        respond: Box::new(move |item: &ToolApprovalRequest, _, _| {
            record
                .lock()
                .unwrap()
                .push(item.command.clone().unwrap_or_default())
        }),
        on_awaiting_user: None,
        on_decision: None,
    });
    let mut input = request();
    queue.enqueue("a", input.clone());
    input.command = Some("printf different".into());
    let (displayed, answer) = shown.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(displayed.command.as_deref(), Some("printf original"));
    let _ = answer.send(selection(
        displayed.request_id.as_deref().unwrap_or_default(),
        "allow-once",
    ));
    wait_until(|| !answered.lock().unwrap().is_empty());
    assert_eq!(*answered.lock().unwrap(), ["printf original"]);
    queue.dispose();
}

#[test]
fn awaiting_user_is_reported_around_each_prompt() {
    let (handlers, shown) = gate();
    let waits = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&waits);
    let queue = ProviderApprovalQueue::new(ProviderApprovalQueueOptions {
        handlers: Some(handlers),
        to_approval: Box::new(|_: &()| Ok(request())),
        respond: Box::new(|_, _, _| {}),
        on_awaiting_user: Some(Box::new(move |waiting| {
            record.lock().unwrap().push(waiting)
        })),
        on_decision: None,
    });
    queue.enqueue("a", ());
    let (_, answer) = shown.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(*waits.lock().unwrap(), [true]);
    let _ = answer.send(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
    wait_until(|| waits.lock().unwrap().len() == 2);
    assert_eq!(*waits.lock().unwrap(), [true, false]);
    queue.dispose();
}

#[test]
fn without_approval_handlers_every_request_is_unavailable() {
    let (queue, outcomes) = queue_of(None, |_: &()| request());
    queue.enqueue("a", ());
    assert_eq!(
        *outcomes.lock().unwrap(),
        [ProviderApprovalOutcome::Unavailable]
    );
    assert!(!queue.disposed());
    queue.dispose();
    assert!(queue.disposed());
}

#[test]
fn a_request_with_no_id_or_an_empty_one_is_given_one_that_stays() {
    for missing in [None, Some(String::new())] {
        let mut asked = ToolApprovalRequest {
            request_id: missing,
            ..request()
        };
        let id = tool_approval_request_id(&mut asked);
        assert_eq!(id.len(), 36, "a random UUID: {id}");
        assert_eq!(tool_approval_request_id(&mut asked), id);
        assert_eq!(tool_approval_request_id(&mut asked.clone()), id);
    }
    let mut named = ToolApprovalRequest {
        request_id: Some("native".into()),
        ..request()
    };
    assert_eq!(tool_approval_request_id(&mut named), "native");
}
