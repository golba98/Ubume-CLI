//! The cases of `providerRunSession.test.ts` for file activity and tool approvals, with the
//! late events (a withdrawal after a newer prompt, a stale run) actually arriving.

use std::sync::{Arc, Mutex};

use ubume_cli::app::run::provider_run_session::{
    ApprovalDone, merge_file_activity, present_tool_approval,
};
use ubume_core::cancel::CancelToken;
use ubume_core::providers::types::{ToolApprovalDecision, ToolApprovalRequest, ToolApprovalResult};
use ubume_core::session::persisted_response::PersistedFileActivity;
use ubume_core::session::types::Screen;
use ubume_core::workspace::types::RunFileOperation;
use ubume_json::from_str;

mod app_support;
use app_support::{app, host, run_app};

const RUN: i64 = 11;

fn activity(path: &str, operation: RunFileOperation) -> PersistedFileActivity {
    PersistedFileActivity {
        path: path.to_string(),
        operation,
    }
}

fn operation_of(files: &[(String, PersistedFileActivity)], path: &str) -> Option<RunFileOperation> {
    files
        .iter()
        .find(|(key, _)| key == path)
        .map(|(_, entry)| entry.operation)
}

#[test]
fn a_created_file_stays_created_when_the_run_modifies_it_again() {
    let mut files = Vec::new();
    merge_file_activity(&mut files, &[activity("a.ts", RunFileOperation::Created)]);
    merge_file_activity(
        &mut files,
        &[
            activity("a.ts", RunFileOperation::Modified),
            activity("b.ts", RunFileOperation::Modified),
        ],
    );
    assert_eq!(
        operation_of(&files, "a.ts"),
        Some(RunFileOperation::Created)
    );
    assert_eq!(
        operation_of(&files, "b.ts"),
        Some(RunFileOperation::Modified)
    );
    merge_file_activity(&mut files, &[activity("a.ts", RunFileOperation::Deleted)]);
    assert_eq!(
        operation_of(&files, "a.ts"),
        Some(RunFileOperation::Deleted)
    );
}

fn write_request(signature: &str) -> ToolApprovalRequest {
    from_str(&format!(
        r#"{{"tool":"Write","signature":"{signature}","paths":["index.html"]}}"#
    ))
    .expect("a request")
}

type Answers = Arc<Mutex<Vec<(&'static str, ToolApprovalResult)>>>;

fn recorder(answers: &Answers, name: &'static str) -> ApprovalDone {
    let answers = Arc::clone(answers);
    Box::new(move |_, _, answer| answers.lock().expect("answers").push((name, answer)))
}

fn deny() -> ToolApprovalResult {
    ToolApprovalResult::Decision(ToolApprovalDecision::Deny)
}

#[test]
fn a_tool_approval_opens_the_overlay_and_resolves_with_the_users_decision() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let answers: Answers = Arc::default();
    let sink = Arc::clone(&answers);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(RUN);
        let request = write_request("w");
        present_tool_approval(
            app,
            cx,
            RUN,
            request.clone(),
            None,
            recorder(&sink, "first"),
        );
        assert_eq!(*app.state.screen.latest(), Screen::ToolApproval);
        assert_eq!(*app.state.tool_approval.latest(), Some(request));
        assert!(app.state.prompt_queue.paused);
        let resolver = app.state.tool_approval_resolver.take().expect("a resolver");
        resolver(ToolApprovalResult::Decision(
            ToolApprovalDecision::AllowOnce,
        ));
    });
    assert_eq!(
        *answers.lock().expect("answers"),
        [(
            "first",
            ToolApprovalResult::Decision(ToolApprovalDecision::AllowOnce)
        )]
    );
}

#[test]
fn a_withdrawn_approval_closes_its_own_overlay_and_resolves_as_denied() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let answers: Answers = Arc::default();
    let sink = Arc::clone(&answers);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(RUN);
        let signal = CancelToken::new();
        present_tool_approval(
            app,
            cx,
            RUN,
            write_request("w"),
            Some(&signal),
            recorder(&sink, "first"),
        );
        signal.cancel();
    });
    assert_eq!(*answers.lock().expect("answers"), [("first", deny())]);
    assert_eq!(*app.state.screen.latest(), Screen::Main);
    assert_eq!(*app.state.tool_approval.latest(), None);
    assert!(app.state.tool_approval_resolver.is_none());
}

#[test]
fn a_withdrawal_after_a_newer_prompt_opened_leaves_the_newer_prompt_alone() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let answers: Answers = Arc::default();
    let sink = Arc::clone(&answers);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(RUN);
        let signal = CancelToken::new();
        present_tool_approval(
            app,
            cx,
            RUN,
            write_request("w"),
            Some(&signal),
            recorder(&sink, "first"),
        );
        present_tool_approval(
            app,
            cx,
            RUN,
            write_request("w2"),
            None,
            recorder(&sink, "second"),
        );
        // The first request is denied when the second opens; the late withdrawal then arrives.
        signal.cancel();
    });
    assert_eq!(*answers.lock().expect("answers"), [("first", deny())]);
    assert_eq!(*app.state.screen.latest(), Screen::ToolApproval);
    assert_eq!(
        app.state
            .tool_approval
            .latest()
            .as_ref()
            .map(|request| request.signature.clone()),
        Some("w2".to_string())
    );
    let resolver = app
        .state
        .tool_approval_resolver
        .take()
        .expect("the second resolver");
    resolver(deny());
}

#[test]
fn stale_runs_and_already_withdrawn_requests_are_denied_without_showing_a_prompt() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let answers: Answers = Arc::default();
    let sink = Arc::clone(&answers);
    run_app(&mut app, move |app, cx| {
        app.state.active_run_id = Some(RUN);
        // Another run is the current one.
        present_tool_approval(
            app,
            cx,
            RUN + 1,
            write_request("w"),
            None,
            recorder(&sink, "stale"),
        );
        let withdrawn = CancelToken::new();
        withdrawn.cancel();
        present_tool_approval(
            app,
            cx,
            RUN,
            write_request("w"),
            Some(&withdrawn),
            recorder(&sink, "withdrawn"),
        );
    });
    assert_eq!(
        *answers.lock().expect("answers"),
        [("stale", deny()), ("withdrawn", deny())]
    );
    assert_eq!(*app.state.screen.latest(), Screen::Main);
    assert_eq!(*app.state.tool_approval.latest(), None);
}
