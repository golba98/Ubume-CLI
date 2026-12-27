//! The tool approval question: which key answers what, that an answer reaches the provider
//! exactly once, and that an answer for a request that is no longer the one shown does nothing.

mod app_overlays;
mod app_support;
mod gaps_run;
#[macro_use]
mod overlays_work;

use overlays_work::world::{run, text, world};
use overlays_work::{Action, act, keys, pace, press_text, say, screens, see};
use ubume_cli::app::App;
use ubume_core::providers::types::{ToolApprovalDecision, ToolApprovalResult};
use ubume_core::session::types::{Screen, TimelineEvent, ToolAuthorization, ToolStatus};

fn notes(root: &str) -> Option<String> {
    std::fs::read_to_string(format!("{root}/project/notes.txt")).ok()
}

/// What the scripted provider reported back: the answers it was given.
fn answers(app: &App) -> Vec<String> {
    gaps_run::replies(app)
        .into_iter()
        .filter(|reply| reply.starts_with("Answers: "))
        .collect()
}

/// A run that asks once, with the question on screen.
fn asked() -> Vec<Action> {
    plan![pace(70), say("write the notes"), see("Allow once")]
}

#[test]
fn the_first_choice_allows_once_and_the_provider_gets_that_decision() {
    let world = world(&[]);
    let (ran, pictures) = run(&world, "approving", || {
        plan![asked(), Action::Snap, keys("\r"), pace(500)]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("Allow once"),
        "{}",
        text(&shown[0])
    );
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert_eq!(notes(&world.root).as_deref(), Some("approved notes\n"));
    let given = answers(&ran.app);
    assert_eq!(given.len(), 1, "{given:?}");
    assert!(given[0].contains("\"allow-once\""), "{}", given[0]);
    assert!(given[0].contains("req-1"), "{}", given[0]);
    assert!(ran.app.state.tool_approval.get().is_none());
}

#[test]
fn the_second_choice_allows_for_the_run() {
    let world = world(&[]);
    let (ran, _) = run(&world, "approving", || {
        plan![asked(), keys("\x1b[B"), keys("\r"), pace(500)]
    });
    assert_eq!(notes(&world.root).as_deref(), Some("approved notes\n"));
    let given = answers(&ran.app);
    assert!(given[0].contains("\"allow-run\""), "{given:?}");
}

#[test]
fn escape_denies_and_the_provider_gets_a_deny() {
    let world = world(&[]);
    let (ran, _) = run(&world, "approving", || {
        plan![asked(), keys("\x1b"), pace(500)]
    });
    assert_eq!(notes(&world.root), None, "denied, so nothing was written");
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    let given = answers(&ran.app);
    assert_eq!(given.len(), 1, "{given:?}");
    // The reference answers Escape with the request and no chosen action.
    assert_eq!(
        given[0],
        r#"Answers: [{"requestId":"req-1","actionId":null}]"#
    );
}

#[test]
fn a_refused_call_stays_refused_whatever_the_provider_reports_for_it() {
    let world = world(&[]);
    let (ran, _) = run(&world, "refusing", || {
        plan![asked(), keys("\x1b"), pace(500)]
    });
    let session = ran.app.session.latest();
    let calls: Vec<_> = session
        .static_events
        .iter()
        .filter_map(|event| match event {
            TimelineEvent::Run(run) => Some(run.tool_activities.iter()),
            _ => None,
        })
        .flatten()
        .map(|call| (call.id.as_str(), call.authorization, call.status))
        .collect();
    assert_eq!(
        calls,
        [(
            "call-1",
            Some(ToolAuthorization::Denied),
            ToolStatus::Failed
        )]
    );
}

#[test]
fn the_last_choice_denies() {
    let world = world(&[]);
    let (ran, _) = run(&world, "approving", || {
        plan![
            asked(),
            keys("\x1b[B"),
            keys("\x1b[B"),
            keys("\r"),
            pace(500)
        ]
    });
    assert_eq!(notes(&world.root), None);
    assert!(answers(&ran.app)[0].contains("\"deny\""));
}

#[test]
fn a_second_request_asks_again_and_each_is_answered_once() {
    let world = world(&[]);
    let (ran, pictures) = run(&world, "approving-twice", || {
        plan![
            asked(),
            Action::Snap,
            keys("\r"),
            see("Request 2"),
            Action::Snap,
            keys("\r"),
            pace(500),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(text(&shown[0]).contains("Request 1"), "{}", text(&shown[0]));
    assert!(text(&shown[1]).contains("Request 2"), "{}", text(&shown[1]));
    let given = answers(&ran.app);
    assert_eq!(given.len(), 1, "one reply for the run: {given:?}");
    assert!(
        given[0].contains("req-1") && given[0].contains("req-2"),
        "{}",
        given[0]
    );
    assert_eq!(notes(&world.root).as_deref(), Some("approved notes\n"));
}

#[test]
fn a_key_after_the_request_was_replaced_in_the_same_turn_answers_nothing() {
    let world = world(&[]);
    let (ran, pictures) = run(&world, "approving", || {
        plan![
            asked(),
            act(|app, cx| {
                // Another request arrives and the key is read before it is drawn.
                app.state
                    .tool_approval
                    .set(Some(overlays_work::providers::approval_request(9)));
                press_text(app, cx, "\r");
            }),
            see("Request 9"),
            Action::Snap,
            // Drawn now: the same key answers the request that is on screen.
            keys("\r"),
            pace(500),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(text(&shown[0]).contains("Request 9"), "{}", text(&shown[0]));
    let given = answers(&ran.app);
    assert_eq!(given.len(), 1, "{given:?}");
    assert!(
        given[0].contains("req-9"),
        "answered what was shown: {}",
        given[0]
    );
}

#[test]
fn keys_with_nothing_pending_do_nothing() {
    let world = world(&[]);
    let (ran, _) = run(&world, "approving", || {
        plan![
            asked(),
            act(|app, cx| {
                // The request is withdrawn without an answer; the resolver is gone with it.
                app.state.tool_approval.set(None);
                press_text(app, cx, "\r");
            }),
            pace(300),
            act(|app, _| {
                // The key answered nothing: the provider still waits. Let it finish.
                assert!(app.state.tool_approval_resolver.is_some(), "still pending");
                if let Some(resolve) = app.state.tool_approval_resolver.take() {
                    resolve(ToolApprovalResult::Decision(ToolApprovalDecision::Deny));
                }
            }),
            pace(300),
        ]
    });
    assert_eq!(notes(&world.root), None);
    assert!(
        answers(&ran.app)
            .iter()
            .all(|reply| !reply.contains("allow"))
    );
}
