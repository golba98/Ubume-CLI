//! Agents that another agent starts: what they may do, what they know and what they leave.

#[path = "support/bench.rs"]
mod bench;

use std::sync::{Arc, mpsc};

use bench::{Bench, calls, entries, last_text, results, say, says, text_of};
use ubume_agent::agent::Agent;
use ubume_agent::message::ContentBlock;
use ubume_agent::model::ModelRequest;
use ubume_agent::runtime::child::{ChildKind, ChildRequest, ChildResult, StopReason};
use ubume_agent::sandbox::SandboxMode;
use ubume_agent::session::{LiveSession, SessionStore};
use ubume_agent::stream::StreamChunk;
use ubume_core::{CancelToken, Latch};
use ubume_json::{Value, json};

fn task(kind: ChildKind, prompt: &str) -> ChildRequest {
    ChildRequest {
        kind,
        label: Some("a task".to_string()),
        prompt: vec![ContentBlock::text(prompt)],
        provider: None,
        model: None,
        max_depth: Some(3),
        schema: None,
        cancel: CancelToken::new(),
    }
}

/// The child of `parent` after its work, with its entries as they are on disk.
fn run(bench: &Bench, parent: &Arc<Agent>, request: ChildRequest) -> (ChildResult, Vec<Value>) {
    let child = bench.runtime.start_child(parent, request).unwrap();
    let id = child.id().to_string();
    let result = child.finish();
    assert!(bench.runtime.agents().get(&id).is_none());
    let stored = bench.runtime.store().load(&id).unwrap();
    assert_eq!(stored.header.parent_session.as_deref(), Some(parent.id()));
    assert_eq!(stored.header.origin.as_deref(), Some("subagent"));
    let events = stored.events.iter();
    let entries = events.map(|event| json!({ "type": event.kind, "data": event.data }));
    (result, entries.collect())
}

fn texts(result: &ChildResult) -> String {
    let texts = result.output.iter().map(|block| match block {
        ContentBlock::Text { text } => text.as_str(),
        _ => "",
    });
    texts.collect()
}

#[test]
fn a_child_may_do_no_more_than_its_parent() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "write" => {
            let arguments = json!({ "file_path": "made.txt", "content": "x" });
            calls(&[("call-1", "write", arguments)])
        }
        result => says(result),
    });
    // The parent may only read, although this process was started with more.
    let mut blueprint = bench.blueprint();
    blueprint.sandbox = SandboxMode::ReadOnly;
    let parent = bench.agent("parent", blueprint);
    let (result, events) = run(&bench, &parent, task(ChildKind::Spawn, "write"));
    assert!(texts(&result).starts_with("Error: "), "{result:?}");
    assert!(!bench.workspace.join("made.txt").exists());
    let delegated = |kind: &str, key: &str, value: &str| {
        let data = json!({ key: value, "source": "delegation" });
        json!({ "type": kind, "data": data })
    };
    assert_eq!(
        events[..2],
        [
            delegated("sandbox/mode", "mode", "read-only"),
            delegated("approval/policy", "policy", "never"),
        ]
    );
}

#[test]
fn nobody_is_asked_for_a_child() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "write" => {
            let path = json!({ "file_path": "made.txt", "content": "x" });
            calls(&[("call-1", "write", path)])
        }
        result => says(result),
    });
    let asked = &bench.front.asks_about;
    asked.lock().unwrap().push("write".to_string());
    let parent = bench.agent("parent", bench.blueprint());
    let (result, _) = run(&bench, &parent, task(ChildKind::Spawn, "write"));
    assert_eq!(texts(&result), "Error: the user rejected tool \"write\"");
    assert!(!bench.workspace.join("made.txt").exists());
    let asks = |line: &String| line.starts_with("the person is asked");
    assert!(!bench.front.lines().iter().any(asks));
    // The parent's call is put to the person.
    say(&parent, "write");
    assert!(bench.workspace.join("made.txt").exists());
    assert!(bench.front.lines().iter().any(asks));
}

#[test]
fn a_child_is_told_of_between_its_first_and_last_event() {
    let bench = Bench::new(|_, _| says("found it"));
    let parent = bench.agent("parent", bench.blueprint());
    let (result, events) = run(&bench, &parent, task(ChildKind::Spawn, "look"));
    assert_eq!(
        (texts(&result).as_str(), result.stop),
        ("found it", StopReason::Completed)
    );
    let lines = bench.front.lines();
    let child = lines
        .iter()
        .position(|line| line.starts_with("child started"));
    let ended = lines
        .iter()
        .position(|line| line.starts_with("child finished"));
    let turn = |kind: &str| lines.iter().position(|line| line.contains(kind));
    assert!(
        child < turn("turn/start") && turn("turn/end") < ended,
        "{lines:#?}"
    );
    let kinds: Vec<_> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds[..7],
        [
            "sandbox/mode",
            "approval/policy",
            "agent/inbox/spliced",
            "turn/start",
            "agent/inbox/spliced",
            "subagent/descriptor",
            "step/start",
        ]
    );
    let descriptor =
        json!({ "version": 3, "mode": "one-shot", "provider": "spawn", "label": "a task" });
    assert_eq!(events[5]["data"], descriptor);
}

#[test]
fn a_fork_knows_the_finished_turns() {
    let bench = Bench::new(|request, _| says(&format!("answer to {}", last_text(request))));
    let parent = bench.agent("parent", bench.blueprint());
    say(&parent, "first");
    let (result, events) = run(&bench, &parent, task(ChildKind::Fork, "second"));
    assert_eq!(texts(&result), "answer to second");
    let seed = parent.session().with_log(|log| log.events().len());
    assert_eq!(events[seed]["type"], "session/end-seed");
    let last = bench.requests.lock().unwrap().last().unwrap().clone();
    let known: Vec<_> = last.messages.iter().map(text_of).collect();
    assert_eq!(known[0], "first");
    assert!(known.contains(&"answer to first".to_string()), "{known:#?}");
    // Its parent does not know what the fork did.
    assert_eq!(entries(&parent, "turn/end").len(), 1);
}

#[test]
fn a_child_reports_a_result_of_the_wanted_shape() {
    fn answer(request: &ModelRequest) -> Vec<StreamChunk> {
        let report = |value: Value| ("call-2", "structured_output", value);
        match last_text(request).as_str() {
            "good" => calls(&[
                report(json!({ "count": 3 })),
                ("call-3", "glob", json!({ "pattern": "*" })),
            ]),
            "wrong" => calls(&[report(json!({ "count": "three" }))]),
            _ => says("three"),
        }
    }
    let bench = Bench::new(|request, _| answer(request));
    let parent = bench.agent("parent", bench.blueprint());
    let schema = json!({
        "type": "object",
        "properties": { "count": { "type": "integer" } },
        "required": ["count"],
    });
    let wanted = |prompt: &str| ChildRequest {
        schema: schema.as_object().cloned(),
        ..task(ChildKind::Spawn, prompt)
    };
    let (result, events) = run(&bench, &parent, wanted("good"));
    assert_eq!(result.structured, Some(json!({ "count": 3 })));
    assert_eq!(result.stop, StopReason::Completed);
    let refused = "structured output already recorded: the run is complete, so `glob` is not \
                   executed";
    assert!(
        events
            .iter()
            .any(|event| event.to_string().contains(refused))
    );
    // A result that does not fit is not one, and neither is plain text.
    let (result, events) = run(&bench, &parent, wanted("wrong"));
    let problem = "invalid arguments: \\\"count\\\" must be an integer";
    assert!(
        events
            .iter()
            .any(|event| event.to_string().contains(problem)),
        "{events:#?}"
    );
    assert_eq!((result.structured, result.stop), (None, StopReason::Error));
}

#[test]
fn a_child_stops_when_it_is_told_to() {
    let (running, started) = mpsc::channel();
    let (told, stopped) = mpsc::channel();
    let bench = Bench::new(move |_, cancel| {
        running.send(()).unwrap();
        let stop = Latch::new();
        let set = stop.clone();
        cancel.on_cancel(move || set.set());
        told.send(stop.wait_timeout(bench::PATIENCE)).unwrap();
        Vec::new()
    });
    let parent = bench.agent("parent", bench.blueprint());
    let request = task(ChildKind::Spawn, "wait");
    let cancel = request.cancel.clone();
    let child = bench.runtime.start_child(&parent, request).unwrap();
    started.recv_timeout(bench::PATIENCE).unwrap();
    cancel.cancel();
    assert_eq!(child.finish().stop, StopReason::Aborted);
    assert_eq!(stopped.try_recv(), Ok(true));
    bench.front.wait_for("child finished");
    // One that nobody waits for any more is stopped as well.
    let request = task(ChildKind::Spawn, "wait");
    let child = bench.runtime.start_child(&parent, request).unwrap();
    started.recv_timeout(bench::PATIENCE).unwrap();
    let id = child.id().to_string();
    drop(child);
    assert_eq!(stopped.try_recv(), Ok(true));
    assert!(bench.runtime.agents().get(&id).is_none());
    let request = task(ChildKind::Spawn, "wait");
    request.cancel.cancel();
    let refused = bench.runtime.start_child(&parent, request).err();
    let reason = "subagent request was aborted before child publication";
    assert_eq!(refused.as_deref(), Some(reason));
}

#[test]
fn children_are_nested_three_deep_at_most() {
    let bench = Bench::new(|_, _| says("ok"));
    let mut blueprint = bench.blueprint();
    blueprint.approvals = ubume_agent::config::ApprovalPolicy::Never;
    let root = bench.agent("root", bench.blueprint());
    let mut parent = root;
    for depth in 1..=3 {
        let id = format!("child-{depth}");
        let blueprint = blueprint.clone();
        let runtime = &bench.runtime;
        let child = runtime.create_child(&parent, id, depth, None, None, blueprint);
        parent = child.unwrap();
    }
    let request = task(ChildKind::Spawn, "deeper");
    let refused = bench.runtime.start_child(&parent, request).err();
    assert_eq!(
        refused.as_deref(),
        Some("subagent depth 4 exceeds maxDepth 3")
    );
    let request = ChildRequest {
        max_depth: None,
        ..task(ChildKind::Spawn, "deeper")
    };
    let (result, _) = run(&bench, &parent, request);
    assert_eq!(result.stop, StopReason::Completed);
    assert!(results(&parent).is_empty());
}

#[test]
fn a_child_gets_the_mode_its_parent_works_in_not_the_one_in_the_log() {
    let bench = Bench::new(|_, _| says("ok"));
    let runtime = &bench.runtime;
    let parent = bench.agent("parent", bench.blueprint());
    assert_eq!(parent.context().policy.mode, SandboxMode::WorkspaceWrite);
    runtime.dispose(&parent);
    // It comes back in a runtime that allows it less than its log does.
    let stored = runtime.store().load("parent").unwrap();
    let store = Arc::clone(runtime.store());
    let session = LiveSession::resume(store, stored, Arc::clone(runtime.clock())).unwrap();
    let mut blueprint = bench.blueprint();
    blueprint.sandbox = SandboxMode::ReadOnly;
    let parent = runtime.build(Arc::new(session), blueprint, true).unwrap();
    assert_eq!(parent.context().policy.mode, SandboxMode::ReadOnly);
    let blueprint = runtime.child_blueprint(parent.route().clone());
    let id = "child".to_string();
    let child = runtime.create_child(&parent, id, 1, None, None, blueprint);
    let child = child.unwrap();
    assert_eq!(child.context().policy.mode, SandboxMode::ReadOnly);
    let modes = entries(&child, "sandbox/mode");
    let expected = json!({ "mode": "read-only", "source": "delegation" });
    assert_eq!(modes, [expected]);
}

#[test]
fn a_child_that_comes_back_keeps_its_permissions() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "write" => {
            let arguments = json!({ "file_path": "made.txt", "content": "x" });
            calls(&[("call-1", "write", arguments)])
        }
        result => says(result),
    });
    let runtime = &bench.runtime;
    let mut blueprint = bench.blueprint();
    blueprint.sandbox = SandboxMode::ReadOnly;
    let parent = bench.agent("parent", blueprint);
    // The blueprints allow writing: only the parent's log and then the child's say no.
    let blueprint = || runtime.child_blueprint(parent.route().clone());
    let id = "child".to_string();
    let child = runtime.create_child(&parent, id, 1, None, None, blueprint());
    let child = child.unwrap();
    say(&child, "hello");
    runtime.dispose(&child);
    runtime.child_ended("parent", "child", StopReason::Completed);
    let stored = runtime.store().load("child").unwrap();
    let child = runtime.resume_child(&parent, stored, blueprint()).unwrap();
    assert_eq!(child.context().policy.mode, SandboxMode::ReadOnly);
    say(&child, "write");
    assert!(!bench.workspace.join("made.txt").exists());
    assert_eq!(entries(&child, "session/end-seed").len(), 1);
    assert_eq!(entries(&child, "turn/end").len(), 2);
    let started = |line: &&String| line.starts_with("child started");
    assert_eq!(bench.front.lines().iter().filter(started).count(), 2);
}
