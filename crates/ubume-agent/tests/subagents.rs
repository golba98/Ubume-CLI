//! `subagent`, `subagent_fork`, `send_message`, `interrupt_agent` and `list_agents`: what they
//! say, held against the harness, and what the children they start do.

#[path = "support/bench.rs"]
mod bench;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
use std::time::Duration;

use bench::{Bench, PATIENCE, calls, entries, from_person, last_text, results, say, says, text_of};
use ubume_agent::agent::Agent;
use ubume_agent::config::{ApprovalPolicy, RuntimeConfig};
use ubume_agent::event::NewEvent;
use ubume_agent::jobs::JobStatus;
use ubume_agent::message::{ContentBlock, Message};
use ubume_agent::model::ModelRequest;
use ubume_agent::runtime::child::{ChildResult, StopReason};
use ubume_agent::sandbox::SandboxMode;
use ubume_agent::session::{LiveSession, SessionStore};
use ubume_agent::stream::StreamChunk;
use ubume_agent::tool::ToolError;
use ubume_agent::tools::subagent::control::{Node, Row, listing};
use ubume_agent::tools::subagent::manager::{Manager, descriptor};
use ubume_agent::tools::subagent::texts;
use ubume_core::CancelToken;
use ubume_json::{Value, json};

fn golden() -> Value {
    ubume_testkit::load_golden("agent", "subagents.json")
}

fn blocks(value: &Value) -> Vec<ContentBlock> {
    serde_json::from_value(value.clone()).unwrap()
}

fn stop(value: &Value) -> StopReason {
    StopReason::from_id(value.as_str().unwrap()).unwrap()
}

/// A message without the id it was given.
fn without_id(message: &Message) -> Value {
    let mut value = message.to_value();
    value.as_object_mut().unwrap().shift_remove("id");
    value
}

// What is said.

#[test]
fn the_tools_are_worded_as_the_harness_words_them() {
    let golden = golden();
    let bench = Bench::new(|_, _| says("ok"));
    let blueprint = bench.blueprint();
    let schemas = golden["schemas"].as_array().unwrap();
    assert_eq!(schemas.len(), 5);
    for want in schemas {
        let name = want["name"].as_str().unwrap();
        let schema = blueprint.tools.get(name).unwrap().schema();
        assert_eq!(schema.description, want["description"], "{name}");
        let parameters = ubume_json::stringify(&Value::Object(schema.parameters.clone()));
        assert_eq!(
            parameters,
            ubume_json::stringify(&want["parameters"]),
            "{name}"
        );
        let parallel = blueprint.tools.get(name).unwrap();
        let parallel = parallel.runs_in_parallel(&Default::default());
        assert_eq!(parallel, name.starts_with("subagent"), "{name}");
    }
    let mut sections = blueprint.sections.iter();
    let section = sections.find(|section| section.name == "tool:subagent");
    assert_eq!(section.unwrap().text, golden["section"]);
}

#[test]
fn answers_and_notices_are_worded_as_the_harness_words_them() {
    let golden = golden();
    for case in golden["results"].as_array().unwrap() {
        let result = ChildResult {
            output: blocks(&case["output"]),
            structured: None,
            stop: stop(&case["stopReason"]),
        };
        match texts::foreground(&result) {
            Ok(text) => assert_eq!(Value::from(text), case["text"], "{case}"),
            Err(error) => assert_eq!(Value::from(error), case["error"], "{case}"),
        }
        let job = texts::job_outcome(&result);
        let mut got = json!({ "status": job.status.id() });
        if let Some(detail) = job.detail {
            got["detail"] = detail.into();
        }
        if let Some(output) = job.output {
            got["output"] = output.into();
        }
        assert_eq!(got, case["job"], "{case}");
    }
    for case in golden["settled"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let output = (!case["output"].is_null()).then(|| blocks(&case["output"]));
        let notice = texts::settlement_notice(id, stop(&case["stopReason"]), output);
        assert_eq!(without_id(&notice), case["sent"][1], "{case}");
    }
    let hi = vec![ContentBlock::text("hi")];
    for (key, sender) in [("toParent", "child"), ("toChild", "root")] {
        let message = texts::agent_message(sender, hi.clone());
        assert_eq!(without_id(&message), golden["messages"][key][1], "{key}");
    }
    for case in golden["prompts"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        assert_eq!(Value::from(texts::parent_prompt(id)), case["text"]);
    }
}

#[test]
fn descriptors_are_read_as_the_harness_reads_them() {
    for case in golden()["descriptors"].as_array().unwrap() {
        let event = ubume_agent::event::Event {
            kind: "subagent/descriptor".to_string(),
            seq: 0,
            time: 0.0,
            data: case["data"].clone(),
            source_event_seqs: None,
            surface_op: None,
            ignorable: false,
        };
        match descriptor(&[event]) {
            Err(error) => assert_eq!(Value::from(error), case["error"], "{case}"),
            Ok(None) => assert_eq!(case["folded"], Value::Null, "{case}"),
            Ok(Some(found)) => {
                let want = &case["folded"];
                let mode = if found.continuable {
                    "continuable"
                } else {
                    "one-shot"
                };
                assert_eq!(mode, want["mode"], "{case}");
                let text = |value: Option<String>| value.map_or(Value::Null, Value::from);
                assert_eq!(text(found.label), want["label"], "{case}");
                assert_eq!(text(found.agent_provider), want["agentProvider"], "{case}");
                assert_eq!(text(found.agent_model), want["agentModel"], "{case}");
                let effort = text(found.agent_reasoning_effort);
                assert_eq!(effort, want["agentReasoningEffort"], "{case}");
            }
        }
    }
}

#[test]
fn a_listing_is_ordered_and_worded_as_the_harness_does_it() {
    let golden = golden();
    for case in golden["listings"].as_array().unwrap() {
        let nodes: Vec<Node> = case["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| Node {
                id: session["id"].as_str().unwrap().to_string(),
                parent: session["parent"].as_str().unwrap().to_string(),
                created_at: session["createdAt"].as_f64().unwrap(),
                row: session["label"]
                    .as_str()
                    .map_or(Row::Hidden, |label| Row::Child(label.to_string())),
            })
            .collect();
        let status = |id: &str| match case["statuses"][id].as_str() {
            Some("running") => "running",
            Some("idle") => "idle",
            _ => "ready",
        };
        let from = case["from"].as_str().unwrap();
        for (scope, descendants) in [("children", false), ("descendants", true)] {
            let got = listing(&nodes, from, descendants, status);
            assert_eq!(Value::from(got), case[scope], "{case}");
        }
    }
}

// What the children do. The scripted model does what the text it is given asks for:
// `call <tool> <arguments>` calls a tool, `wait <gate>` answers once the gate is open.

/// Holds the model back until a test opens it, or the turn is cancelled.
#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    fn pass(&self, cancel: &CancelToken) {
        let state = Arc::clone(&self.0);
        cancel.on_cancel(move || {
            let _open = state.0.lock().unwrap();
            state.1.notify_all();
        });
        let open = self.0.0.lock().unwrap();
        let shut = |open: &mut bool| !*open && !cancel.is_cancelled();
        let (_open, waited) = self.0.1.wait_timeout_while(open, PATIENCE, shut).unwrap();
        assert!(!waited.timed_out(), "the gate was not opened");
    }
}

type Gates = Arc<Mutex<std::collections::HashMap<String, Gate>>>;

fn gate(gates: &Gates, name: &str) -> Gate {
    let mut gates = gates.lock().unwrap();
    gates.entry(name.to_string()).or_default().clone()
}

fn command(request: &ModelRequest, gates: &Gates, cancel: &CancelToken) -> Vec<StreamChunk> {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let text = last_text(request);
    let said = text
        .split_once("sent a message:")
        .map_or(text.as_str(), |(_, said)| said);
    if let Some(call) = said.strip_prefix("call ") {
        let (tool, rest) = call.split_once(' ').unwrap();
        let mut values = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let id = format!("call-{}", CALLS.fetch_add(1, Ordering::Relaxed));
        return calls(&[(&id, tool, values.next().unwrap().unwrap())]);
    }
    if let Some(name) = said.strip_prefix("wait ") {
        // One letter: the next part of the message follows without a space.
        let name = &name[..1];
        gate(gates, name).pass(cancel);
        return says(&format!("waited for {name}"));
    }
    says("ok")
}

struct Stage {
    bench: Bench,
    gates: Gates,
}

fn script(
    gates: &Gates,
) -> impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static {
    let gates = Arc::clone(gates);
    move |request, cancel| command(request, &gates, cancel)
}

fn stage() -> Stage {
    let gates = Gates::default();
    Stage {
        bench: Bench::new(script(&gates)),
        gates,
    }
}

impl Stage {
    fn open(&self, name: &str) {
        gate(&self.gates, name).open();
    }

    fn parent(&self) -> Arc<Agent> {
        self.bench.agent("parent", self.bench.blueprint())
    }

    fn agent(&self, id: &str) -> Arc<Agent> {
        let agent = self.bench.runtime.agents().get(id);
        agent.unwrap_or_else(|| panic!("{id} is not in memory"))
    }

    /// Has `agent` call a tool and returns what it was told.
    fn call(&self, agent: &Arc<Agent>, tool: &str, arguments: Value) -> String {
        say(agent, &format!("call {tool} {arguments}"));
        results(agent).pop().unwrap().1
    }

    /// Starts a background child with `prompt` and returns its id.
    fn spawn(&self, agent: &Arc<Agent>, label: &str, prompt: &str) -> String {
        let arguments = json!({ "description": label, "prompt": prompt });
        let told = self.call(agent, "subagent", arguments);
        let golden = golden();
        let theirs = golden["started"][0].as_str().unwrap();
        let id = told.strip_prefix(theirs.strip_suffix("child-id").unwrap());
        id.unwrap_or_else(|| panic!("{told}")).to_string()
    }

    fn send(&self, agent: &Arc<Agent>, to: &str, message: &str) -> String {
        let arguments = json!({ "agent_id": to, "message": message });
        self.call(agent, "send_message", arguments)
    }

    fn list(&self, agent: &Arc<Agent>, scope: &str) -> String {
        self.call(agent, "list_agents", json!({ "scope": scope }))
    }

    /// Returns when the child is gone from memory and everything about its end is done.
    fn ended(&self, child: &str) -> String {
        let line = self
            .bench
            .front
            .wait_for(&format!("child finished: {child} of"));
        assert!(self.bench.runtime.agents().get(child).is_none());
        line
    }

    /// Returns when the child has ended `times` times.
    fn ended_times(&self, child: &str, times: usize) {
        let start = format!("child finished: {child} of");
        let ended = || {
            let lines = self.bench.front.lines();
            lines.iter().filter(|line| line.starts_with(&start)).count()
        };
        until(|| ended() >= times);
    }

    /// Returns when the model has been asked something that ends like this.
    fn asked(&self, part: &str) {
        let line = |requests: &[ModelRequest]| {
            requests
                .iter()
                .any(|request| last_text(request).contains(part))
        };
        until(|| line(&self.bench.requests.lock().unwrap()));
    }

    fn stored(&self, id: &str) -> Vec<(String, Value)> {
        let stored = self.bench.runtime.store().load(id).unwrap();
        let events = stored.events.into_iter();
        events.map(|event| (event.kind, event.data)).collect()
    }
}

fn until(done: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "it did not happen");
        std::thread::yield_now();
    }
}

/// The messages that became part of a conversation, as texts.
fn heard(events: &[(String, Value)]) -> Vec<String> {
    let messages = events.iter().filter(|(kind, _)| kind == "user/message");
    messages
        .map(|(_, data)| text_of(&Message::from_value(data).unwrap()))
        .collect()
}

fn notices(agent: &Agent) -> Vec<String> {
    agent.session().with_log(|log| {
        let events = log.events().iter();
        let messages = events.filter(|event| event.kind == "user/message");
        let messages = messages.filter_map(|event| Message::from_value(&event.data).ok());
        let texts = messages.map(|message| text_of(&message));
        texts
            .filter(|text| text.starts_with("Background subagent "))
            .collect()
    })
}

fn settled(child: &str, what: &str, closing: &str) -> String {
    format!("Background subagent {child} {what}{closing}")
}

const FINISHED: &str = "finished and will do no further work unless you send it more.";
const STOPPED: &str = "was stopped before it finished.";

#[test]
fn a_child_works_in_the_background_and_reports() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "look around", "wait a");
    assert_eq!(
        stage.list(&parent, "children"),
        format!("{child} [running] — look around")
    );
    stage.open("a");
    stage.ended(&child);
    parent.when_idle();
    let closing = "Its closing message:waited for a";
    assert_eq!(notices(&parent), [settled(&child, FINISHED, closing)]);
    assert_eq!(
        stage.list(&parent, "children"),
        format!("{child} [ready] — look around")
    );
    let events = stage.stored(&child);
    let kinds: Vec<_> = events.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds[..4],
        [
            "subagent/descriptor",
            "session/end-seed",
            "sandbox/mode",
            "approval/policy"
        ]
    );
    let descriptor = json!({
        "version": 3, "mode": "continuable", "provider": "spawn", "label": "look around",
        "agentProvider": "ubume-local", "agentModel": "fixture",
    });
    assert_eq!(events[0].1, descriptor);
    assert_eq!(
        heard(&events)[0],
        format!("wait a{}", texts::parent_prompt("parent"))
    );
    // The notice is not sent before the child is gone, and Ubume hears of the end after it.
    let lines = stage.bench.front.lines();
    let at = |start: &str| lines.iter().position(|line| line.contains(start)).unwrap();
    assert!(at("child started: ") < at("started subagent "));
    assert!(at("subagent-settled") < at("child finished: "));
}

#[test]
fn a_notice_steers_a_parent_that_is_at_work() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "quick", "wait a");
    let content = from_person("wait p");
    parent.followup(content).unwrap().start();
    stage.asked("wait p");
    stage.open("a");
    stage.ended(&child);
    let inbox = entries(&parent, "agent/inbox/spliced");
    let notice = inbox
        .iter()
        .find(|data| data.to_string().contains("subagent-settled"));
    assert_eq!(notice.unwrap()["target"], "next-step");
    stage.open("p");
    parent.when_idle();
    assert_eq!(notices(&parent).len(), 1);
}

#[test]
fn a_message_reaches_a_child_that_runs_rests_or_is_gone() {
    let stage = stage();
    let parent = stage.parent();
    let grandchild_task = json!({ "description": "below", "prompt": "wait g" });
    let child = stage.spawn(&parent, "worker", "wait a");

    // Running: it gets the message with its next step.
    let told = stage.send(&parent, &child, &format!("call subagent {grandchild_task}"));
    assert_eq!(told, format!("message delivered to agent {child}"));
    stage.open("a");
    stage.asked("wait g");
    let worker = stage.agent(&child);
    worker.when_idle();
    let started = results(&worker).pop().unwrap().1;
    let grandchild = started
        .strip_prefix("started subagent ")
        .unwrap()
        .to_string();

    // Resting, because its own child still works: the message starts a turn.
    assert_eq!(
        stage.list(&parent, "descendants"),
        format!(
            "{child} [idle] parent=parent depth=1 — worker\n\
             {grandchild} [running] parent={child} depth=2 — below"
        )
    );
    let turns = entries(&worker, "turn/end").len();
    stage.send(&parent, &child, "more");
    stage.asked("more");
    worker.when_idle();
    assert_eq!(entries(&worker, "turn/end").len(), turns + 1);

    // The deepest ends first; its notice is one more turn of the child, which then ends.
    stage.open("g");
    stage.ended(&grandchild);
    stage.ended(&child);
    parent.when_idle();
    let lines = stage.bench.front.lines();
    let ends: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("child finished"))
        .collect();
    assert!(ends[0].contains(&grandchild) && ends[1].contains(&child));
    assert!(
        heard(&stage.stored(&child))
            .iter()
            .any(|text| text.starts_with(&settled(&grandchild, FINISHED, "")))
    );

    // Gone: it is brought back from its log.
    stage.send(&parent, &child, "again");
    stage.asked("again");
    stage.ended_times(&child, 2);
    let started = |line: &&String| line.starts_with(&format!("child started: {child} "));
    assert_eq!(stage.bench.front.lines().iter().filter(started).count(), 2);
    parent.when_idle();
    let heard = heard(&stage.stored(&child));
    assert!(heard.contains(&"Agent parent sent a message:again".to_string()));
}

#[test]
fn a_child_comes_back_after_the_program_was_started_again() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "keeper", "note");
    stage.ended(&child);
    parent.when_idle();
    stage.bench.runtime.dispose(&parent);
    let (stage, parent) = restarted(stage, |_| {});
    stage.send(
        &parent,
        &child,
        "call write {\"file_path\":\"made.txt\",\"content\":\"x\"}",
    );
    stage.ended(&child);
    parent.when_idle();
    assert!(stage.bench.workspace.join("made.txt").exists());
    assert_eq!(
        stage.list(&parent, "children"),
        format!("{child} [ready] — keeper")
    );
    let events = stage.stored(&child);
    let policies = events.iter().filter(|(kind, _)| kind == "approval/policy");
    assert!(policies.clone().count() >= 1);
    assert!(
        policies
            .into_iter()
            .all(|(_, data)| data["policy"] == "never")
    );
}

#[test]
fn an_interrupt_stops_the_turn_and_keeps_what_waits() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "worker", "wait a");
    stage.asked("wait a");
    stage.send(&parent, &child, "kept");
    let told = stage.call(&parent, "interrupt_agent", json!({ "agent_id": child }));
    assert_eq!(told, format!("interrupt requested for agent {child}"));
    let worker = stage.agent(&child);
    worker.when_idle();
    let ended = entries(&worker, "turn/end").pop().unwrap();
    assert_eq!(
        ended["reason"],
        json!({ "kind": "aborted", "reason": { "kind": "parent" } })
    );
    // The message still waits, so the child stays.
    assert_eq!(
        stage.list(&parent, "children"),
        format!("{child} [idle] — worker")
    );
    stage.send(&parent, &child, "wake");
    stage.ended(&child);
    parent.when_idle();
    let heard = heard(&stage.stored(&child));
    for message in ["kept", "wake"] {
        let message = format!("Agent parent sent a message:{message}");
        assert!(heard.contains(&message), "{heard:#?}");
    }
    // With nothing waiting, a stopped child is done for.
    let child = stage.spawn(&parent, "stopped", "wait b");
    stage.asked("wait b");
    stage.call(&parent, "interrupt_agent", json!({ "agent_id": child }));
    stage.ended(&child);
    parent.when_idle();
    let notice = settled(&child, STOPPED, "It left no closing message.");
    assert!(
        notices(&parent).contains(&notice),
        "{:#?}",
        notices(&parent)
    );
    // One that is gone, or never was, is left alone.
    for id in [child.as_str(), "nobody"] {
        let told = stage.call(&parent, "interrupt_agent", json!({ "agent_id": id }));
        assert_eq!(told, format!("interrupt requested for agent {id}"));
    }
}

#[test]
fn children_are_nested_three_deep_at_most() {
    let stage = stage();
    let mut blueprint = stage.bench.blueprint();
    blueprint.approvals = ApprovalPolicy::Never;
    let mut parent = stage.parent();
    for depth in 1..=3 {
        let id = format!("child-{depth}");
        let blueprint = blueprint.clone();
        let runtime = &stage.bench.runtime;
        let child = runtime.create_child(&parent, id, depth, None, None, blueprint);
        parent = child.unwrap();
    }
    let arguments = json!({ "description": "too deep", "prompt": "x" });
    let refused = "Error: subagent depth 4 exceeds maxDepth 3";
    assert_eq!(stage.call(&parent, "subagent", arguments.clone()), refused);
    assert_eq!(stage.call(&parent, "subagent_fork", arguments), refused);
    let arguments = json!({
        "description": "too deep", "prompt": "x", "run_in_background": true,
    });
    let told = stage.call(&parent, "subagent_fork", arguments);
    assert_eq!(told, "started background subagent job subagent-1");
    let jobs = stage.bench.runtime.jobs();
    let job = jobs
        .wait("subagent-1", 20_000.0, parent.id(), &CancelToken::new())
        .unwrap();
    let detail = golden()["tooDeep"]["detail"].as_str().unwrap().to_string();
    assert_eq!((job.status, job.detail), (JobStatus::Failed, Some(detail)));
}

#[test]
fn a_one_shot_child_is_waited_for_or_runs_as_a_job() {
    let stage = stage();
    let parent = stage.parent();
    let arguments = json!({
        "description": "now", "prompt": "note", "run_in_background": false,
    });
    assert_eq!(stage.call(&parent, "subagent", arguments), "ok");
    let arguments = json!({ "description": "forked", "prompt": "note" });
    assert_eq!(stage.call(&parent, "subagent_fork", arguments), "ok");
    let arguments = json!({
        "description": "later", "prompt": "wait a", "run_in_background": true,
    });
    let told = stage.call(&parent, "subagent_fork", arguments);
    assert_eq!(Value::from(told), golden()["started"][1]);
    stage.asked("wait a");
    stage.open("a");
    let arguments = json!({ "job_id": "subagent-1", "wait": true });
    let read = stage.call(&parent, "job_output", arguments);
    assert_eq!(read, "waited for a\n[status: completed]");

    // Killing the job stops the child.
    let arguments = json!({
        "description": "doomed", "prompt": "wait b", "run_in_background": true,
    });
    stage.call(&parent, "subagent_fork", arguments);
    stage.asked("wait b");
    let told = stage.call(&parent, "job_kill", json!({ "job_id": "subagent-2" }));
    assert_eq!(told, "requested cancellation of job subagent-2");
    let arguments = json!({ "job_id": "subagent-2", "wait": true });
    let read = stage.call(&parent, "job_output", arguments);
    assert_eq!(read, "(no new output)\n[status: killed]");
    let killed = |line: &String| line.starts_with("child finished") && line.ends_with(": aborted");
    assert!(stage.bench.front.lines().iter().any(killed));
    assert_eq!(stage.list(&parent, "children"), "(no subagents)");
}

#[test]
fn closing_ends_the_children_at_work_and_takes_no_more() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "worker", "wait a");
    let task = json!({ "description": "below", "prompt": "wait g" });
    stage.send(&parent, &child, &format!("call subagent {task}"));
    stage.open("a");
    stage.asked("wait g");
    let worker = stage.agent(&child);
    worker.when_idle();
    let turns = entries(&parent, "turn/start").len();
    stage.bench.runtime.close();
    let lines = stage.bench.front.lines();
    let ends: Vec<_> = lines
        .iter()
        .filter(|line| line.starts_with("child finished"))
        .collect();
    assert_eq!(ends.len(), 2, "{ends:#?}");
    assert!(ends[0].ends_with(": aborted") && ends[1].contains(&child));
    assert!(stage.bench.runtime.agents().get(&child).is_none());
    // The parent is told, but not woken.
    parent.when_idle();
    assert_eq!(entries(&parent, "turn/start").len(), turns);
    let inbox = entries(&parent, "agent/inbox/spliced");
    assert!(inbox.last().unwrap().to_string().contains(&child));
    let told = stage.send(&parent, &child, "late");
    let draining = golden()["refusals"]["draining"]["message"].clone();
    assert_eq!(
        Value::from(told),
        format!("Error: {}", draining.as_str().unwrap())
    );
    let told = stage.call(
        &parent,
        "subagent",
        json!({ "description": "d", "prompt": "p" }),
    );
    assert_eq!(
        Value::from(told),
        format!("Error: {}", draining.as_str().unwrap())
    );
}

#[test]
fn a_closed_parent_leaves_its_children_at_work() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "orphan", "wait a");
    stage.asked("wait a");
    stage.bench.runtime.dispose(&parent);
    assert!(stage.agent(&child).is_running());
    stage.open("a");
    let line = stage.ended(&child);
    assert!(line.ends_with(": completed"), "{line}");
    assert!(notices(&parent).is_empty());
}

// Who may speak to whom.

fn refusal(result: Result<(), ToolError>) -> (String, &'static str) {
    let error = result.unwrap_err();
    let (name, code) = error.info.unwrap();
    assert_eq!(name, "SubagentError");
    (error.message, code)
}

/// The harness's refusal, with the ids of this test.
fn want(name: &str, ids: &[(&str, &str)]) -> (String, String) {
    let golden = golden();
    let refusal = &golden["refusals"][name];
    let mut message = refusal["message"].as_str().unwrap().to_string();
    // Placed twice, so that no id is taken for the next one's name.
    for (at, (theirs, _)) in ids.iter().enumerate() {
        message = message.replace(&format!("\"{theirs}\""), &format!("\"#{at}\""));
    }
    for (at, (_, ours)) in ids.iter().enumerate() {
        message = message.replace(&format!("#{at}"), ours);
    }
    (message, refusal["code"].as_str().unwrap().to_string())
}

#[track_caller]
fn refused(result: Result<(), ToolError>, name: &str, ids: &[(&str, &str)]) {
    let (message, code) = refusal(result);
    assert_eq!((message, code.to_string()), want(name, ids));
}

#[test]
fn only_an_agents_parent_and_children_may_speak_to_it() {
    let stage = stage();
    let runtime = &stage.bench.runtime;
    let manager = Manager::new(Arc::downgrade(runtime), Arc::clone(runtime.agents()));
    let none = CancelToken::new();
    let hi = || vec![ContentBlock::text("hi")];
    let root = stage.parent();
    let other = stage.bench.agent("other", stage.bench.blueprint());
    let prompt = vec![ContentBlock::text("wait a")];
    let child = manager.start(&root, "c", prompt, Some(3), &none).unwrap();
    stage.asked("wait a");
    let worker = stage.agent(&child);
    let ids = [("child", child.as_str()), ("root", "parent")];

    // Somebody else's child, and a grandparent's grandchild.
    refused(
        manager.send_message(&other, &child, hi(), &none),
        "notParent",
        &ids,
    );
    let prompt = vec![ContentBlock::text("wait g")];
    let grandchild = manager.start(&worker, "g", prompt, Some(3), &none).unwrap();
    let skipped = manager.send_message(&root, &grandchild, hi(), &none);
    refused(skipped, "notParent", &[("child", &grandchild)]);
    // A child that names itself.
    let own = manager.send_message(&worker, &child, hi(), &none);
    refused(own, "notParent", &[("child", &child)]);
    // Interrupting: not oneself, and only what is below.
    let myself = manager.interrupt(&root, "parent");
    refused(myself, "interruptSelf", &[("root", "parent")]);
    let foreign = manager.interrupt(&other, &child);
    refused(
        foreign,
        "interruptOther",
        &[("child", &child), ("other", "other")],
    );
    let upwards = manager.interrupt(&stage.agent(&grandchild), &child);
    refused(
        upwards,
        "interruptOther",
        &[("child", &child), ("other", &grandchild)],
    );
    // Further up the line, it may, and the turn stops.
    stage.asked("wait g");
    manager.interrupt(&root, &grandchild).unwrap();
    stage.ended(&grandchild);
    let events = stage.stored(&grandchild);
    let end = events.iter().rfind(|(kind, _)| kind == "turn/end").unwrap();
    assert_eq!(
        end.1["reason"],
        json!({ "kind": "aborted", "reason": { "kind": "parent" } })
    );
    // One that never was is left alone, as the harness leaves it.
    assert_eq!(golden()["refusals"]["interruptUnknown"], Value::Null);
    manager.interrupt(&root, "gone").unwrap();

    // A session that is no child of anyone's, and one that does not exist.
    let (message, code) = refusal(manager.send_message(&root, "other", hi(), &none));
    assert_eq!(
        message,
        "subagent \"other\" belongs to another parent session"
    );
    assert_eq!(code, "UNAUTHORIZED");
    let (message, code) = refusal(manager.send_message(&root, "nobody", hi(), &none));
    assert_eq!(message, "subagent \"nobody\" is unavailable");
    assert_eq!(code, "NOT_RESUMABLE");

    // A one-shot child can neither be sent to nor send.
    let blueprint = runtime.child_blueprint(root.route().clone());
    let one_shot = runtime.create_child(&root, "once".into(), 1, None, None, blueprint);
    let one_shot = one_shot.unwrap();
    let state = "subagent \"once\" has no supported continuation state and cannot be resumed; \
                 choose a different target";
    let (message, code) = refusal(manager.send_message(&root, "once", hi(), &none));
    assert_eq!((message.as_str(), code), (state, "NOT_RESUMABLE"));
    let up = manager.send_message(&one_shot, "parent", hi(), &none);
    refused(
        up,
        "notContinuable",
        &[("child", "once"), ("root", "parent")],
    );
    say(&one_shot, "note");
    runtime.dispose(&one_shot);
    let (message, code) = refusal(manager.send_message(&root, "once", hi(), &none));
    assert_eq!((message.as_str(), code), (state, "NOT_RESUMABLE"));

    // A child whose parent is gone cannot reach it.
    let (stale_root, stale_child) = (Arc::clone(&root), Arc::clone(&worker));
    runtime.dispose(&root);
    let lost = manager.send_message(&stale_child, "parent", hi(), &none);
    refused(lost, "noParent", &[]);
    // And an agent that is no longer the one known by its id speaks and stops no more.
    let stale = manager.send_message(&stale_root, &child, hi(), &none);
    refused(stale, "staleSender", &[]);
    let stale = manager.interrupt(&stale_root, &child);
    refused(stale, "interruptStale", &[("child", &child)]);
    stage.open("a");
    stage.open("g");
    manager.drain();
}

#[test]
fn a_message_that_meets_a_child_as_it_ends_is_not_lost() {
    let stage = stage();
    let runtime = &stage.bench.runtime;
    let manager = Manager::new(Arc::downgrade(runtime), Arc::clone(runtime.agents()));
    let none = CancelToken::new();
    let root = stage.parent();
    let prompt = vec![ContentBlock::text("note")];
    let child = manager.start(&root, "c", prompt, Some(3), &none).unwrap();
    let rounds = 150;
    for round in 0..rounds {
        // Some meet it at work, some at rest and some while it ends: the delays spread over
        // the few milliseconds it takes to do all three. Every tenth finds it gone.
        std::thread::sleep(Duration::from_micros(round * 397 % 9_000));
        if round % 10 == 0 {
            until(|| runtime.agents().get(&child).is_none());
        }
        let content = vec![ContentBlock::text(format!("message {round}."))];
        manager.send_message(&root, &child, content, &none).unwrap();
    }
    // What was accepted keeps the child, so once it is gone everything has been taken.
    until(|| runtime.agents().get(&child).is_none());
    manager.drain();
    let said = heard(&stage.stored(&child)).join("\n");
    for round in 0..rounds {
        let message = format!("sent a message:message {round}.");
        assert_eq!(said.matches(&message).count(), 1, "{message}");
    }
    let revivals = |line: &&String| line.starts_with("child started");
    let revivals = stage.bench.front.lines().iter().filter(revivals).count();
    assert!(revivals > 1, "no message ever found the child gone");
}

// The end of a child, and what meets it.

/// Holds up the first thing Ubume is told that starts with `start`.
struct Held {
    reached: mpsc::Receiver<String>,
    release: mpsc::Sender<()>,
}

impl Stage {
    fn hold(&self, start: &str) -> Held {
        let start = start.to_string();
        let (tell, reached) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let once = Mutex::new(Some((tell, released)));
        let hook = move |line: &str| {
            if !line.starts_with(&start) {
                return;
            }
            let Some((tell, released)) = once.lock().unwrap().take() else {
                return;
            };
            tell.send(line.to_string()).unwrap();
            released.recv_timeout(PATIENCE).expect("it was not let go");
        };
        *self.bench.front.holds.lock().unwrap() = Some(Arc::new(hook));
        Held { reached, release }
    }

    /// A manager of its own, whose children the test can reach without a turn of the parent.
    fn manager(&self) -> Arc<Manager> {
        let runtime = &self.bench.runtime;
        Manager::new(Arc::downgrade(runtime), Arc::clone(runtime.agents()))
    }
}

fn start(manager: &Arc<Manager>, parent: &Arc<Agent>, prompt: &str) -> String {
    let prompt = vec![ContentBlock::text(prompt)];
    let none = CancelToken::new();
    manager.start(parent, "c", prompt, Some(3), &none).unwrap()
}

fn send(
    manager: &Arc<Manager>,
    from: &Arc<Agent>,
    to: &str,
    message: &str,
) -> std::thread::JoinHandle<Result<(), ToolError>> {
    let (manager, from, to) = (Arc::clone(manager), Arc::clone(from), to.to_string());
    let content = vec![ContentBlock::text(message)];
    std::thread::spawn(move || manager.send_message(&from, &to, content, &CancelToken::new()))
}

/// Gives a thread that is expected to be held up the time to get there, or to get through.
fn settle_down<T>(thread: &std::thread::JoinHandle<T>) {
    let start = std::time::Instant::now();
    while !thread.is_finished() && start.elapsed() < Duration::from_secs(2) {
        std::thread::yield_now();
    }
}

#[test]
fn a_message_sent_as_a_child_ends_waits_until_it_is_over() {
    let stage = stage();
    stage.bench.front.forgets.store(true, Ordering::Relaxed);
    let manager = stage.manager();
    let root = stage.parent();
    let middle = start(&manager, &root, "wait m");
    stage.asked("wait m");
    let worker = stage.agent(&middle);
    let leaf = start(&manager, &worker, "wait a");
    stage.asked("wait a");

    let held = stage.hold(&format!("child finished: {leaf} "));
    stage.open("a");
    held.reached.recv_timeout(PATIENCE).unwrap();
    let sender = send(&manager, &worker, &leaf, "wait r");
    settle_down(&sender);
    held.release.send(()).unwrap();
    sender.join().unwrap().unwrap();
    stage.asked("wait r");

    // The parent owns the child again, so it stays when its own turn is over.
    stage.open("m");
    worker.when_idle();
    let write = r#"call write {"file_path":"made.txt","content":"x"}"#;
    send(&manager, &worker, &leaf, write)
        .join()
        .unwrap()
        .unwrap();
    assert!(stage.bench.runtime.agents().get(&middle).is_some());
    stage.open("r");
    stage.ended_times(&leaf, 2);
    assert!(stage.bench.workspace.join("made.txt").exists());
    stage.ended(&middle);

    let lines = stage.bench.front.lines();
    let told: Vec<_> = lines
        .iter()
        .filter(|line| line.contains(&format!(": {leaf} of")))
        .map(|line| line.split(':').next().unwrap())
        .collect();
    let in_turn = ["child started", "child finished"];
    assert_eq!(told, [in_turn, in_turn].concat());
    manager.drain();
}

#[test]
fn a_parent_that_goes_while_its_message_waits_is_refused() {
    let stage = stage();
    let manager = stage.manager();
    let root = stage.parent();
    let child = start(&manager, &root, "wait a");
    stage.asked("wait a");
    let held = stage.hold(&format!("child finished: {child} "));
    stage.open("a");
    held.reached.recv_timeout(PATIENCE).unwrap();
    let sender = send(&manager, &root, &child, "late");
    settle_down(&sender);
    // Gone, but not yet at rest: the notice has work for it that starts when the child is over.
    stage.bench.runtime.agents().remove(root.id());
    held.release.send(()).unwrap();
    let refused_it = sender.join().unwrap();
    refused(refused_it, "noExactParent", &[("child", &child)]);
    stage.bench.runtime.dispose(&root);
}

#[test]
fn two_messages_at_once_bring_a_child_back_once() {
    let stage = stage();
    let manager = stage.manager();
    let root = stage.parent();
    let child = start(&manager, &root, "note");
    stage.ended(&child);
    root.when_idle();
    let barrier = Arc::new(Barrier::new(2));
    let senders: Vec<_> = ["wait t1", "wait t2"]
        .into_iter()
        .map(|message| {
            let (manager, root) = (Arc::clone(&manager), Arc::clone(&root));
            let (child, barrier) = (child.clone(), Arc::clone(&barrier));
            std::thread::spawn(move || {
                barrier.wait();
                let content = vec![ContentBlock::text(message)];
                manager.send_message(&root, &child, content, &CancelToken::new())
            })
        })
        .collect();
    for sender in senders {
        sender.join().unwrap().unwrap();
    }
    let started = |line: &&String| line.starts_with(&format!("child started: {child} "));
    assert_eq!(stage.bench.front.lines().iter().filter(started).count(), 2);
    stage.open("t");
    stage.ended_times(&child, 2);
    let said = heard(&stage.stored(&child)).join("\n");
    for message in ["wait t1", "wait t2"] {
        assert_eq!(said.matches(message).count(), 1, "{said}");
    }
    manager.drain();
}

#[test]
fn closing_waits_for_a_child_that_is_being_made() {
    let stage = stage();
    let manager = stage.manager();
    let root = stage.parent();
    let held = stage.hold("child started: ");
    let (making, parent) = (Arc::clone(&manager), Arc::clone(&root));
    let starter = std::thread::spawn(move || {
        let prompt = vec![ContentBlock::text("note")];
        making.start(&parent, "c", prompt, Some(3), &CancelToken::new())
    });
    let line = held.reached.recv_timeout(PATIENCE).unwrap();
    let child = line.split(' ').nth(2).unwrap().to_string();
    let closing = Arc::clone(&manager);
    let drain = std::thread::spawn(move || closing.drain());
    settle_down(&drain);
    assert!(!drain.is_finished(), "closing did not wait for the child");
    held.release.send(()).unwrap();
    drain.join().unwrap();
    let error = starter.join().unwrap().unwrap_err();
    let draining = golden()["refusals"]["draining"]["message"].clone();
    assert_eq!(Value::from(error.message), draining);
    assert!(stage.bench.runtime.agents().get(&child).is_none());
    // Ubume was told of it, so it is told that it is over.
    stage.ended(&child);
}

#[test]
fn a_child_is_refused_what_the_person_would_be_asked_about() {
    let stage = stage();
    let asks = vec!["write".to_string()];
    *stage.bench.front.asks_about.lock().unwrap() = asks;
    let parent = stage.parent();
    let write = r#"call write {"file_path":"made.txt","content":"x"}"#;
    let child = stage.spawn(&parent, "writer", write);
    stage.ended(&child);
    parent.when_idle();
    assert!(!stage.bench.workspace.join("made.txt").exists());
    let events = stage.stored(&child);
    let result = events.iter().find(|(kind, _)| kind == "tool/result");
    assert_eq!(result.unwrap().1["message"]["content"][0]["isError"], true);
    let lines = stage.bench.front.lines();
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("the person is asked"))
    );
}

/// The same home after the program was started again, with the parent session open.
fn restarted(stage: Stage, change: impl FnOnce(&mut RuntimeConfig)) -> (Stage, Arc<Agent>) {
    stage.bench.runtime.close();
    let gates = stage.gates.clone();
    let bench = stage.bench.reopened_with(script(&gates), change);
    let stage = Stage { bench, gates };
    let store = Arc::clone(stage.bench.runtime.store());
    let stored = store.load("parent").unwrap();
    let clock = Arc::clone(stage.bench.runtime.clock());
    let session = Arc::new(LiveSession::resume(store, stored, clock).unwrap());
    let blueprint = stage.bench.blueprint();
    let parent = stage.bench.runtime.build(session, blueprint, true).unwrap();
    (stage, parent)
}

#[test]
fn a_child_that_comes_back_keeps_its_mode_however_wide_the_programs_is() {
    let stage = stage();
    let parent = stage.parent();
    let child = stage.spawn(&parent, "keeper", "note");
    stage.ended(&child);
    parent.when_idle();
    stage.bench.runtime.dispose(&parent);
    let wider = |config: &mut RuntimeConfig| config.sandbox = SandboxMode::DangerFullAccess;
    let (stage, parent) = restarted(stage, wider);
    stage.send(&parent, &child, "wait w");
    stage.asked("wait w");
    let mode = stage.agent(&child).context().policy.mode;
    assert_eq!(mode, SandboxMode::WorkspaceWrite);
    stage.open("w");
    stage.ended(&child);
    let events = stage.stored(&child);
    let modes = events.iter().filter(|(kind, _)| kind == "sandbox/mode");
    assert!(modes.clone().count() >= 1);
    assert!(
        modes
            .into_iter()
            .all(|(_, data)| data["mode"] == "workspace-write")
    );
}

#[test]
fn saved_children_are_listed_after_the_program_was_started_again() {
    let stage = stage();
    let parent = stage.parent();
    let task = json!({ "description": "below", "prompt": "note" });
    let child = stage.spawn(&parent, "keeper", &format!("call subagent {task}"));
    stage.ended(&child);
    parent.when_idle();
    let started = stage.stored(&child);
    let grandchild = started
        .iter()
        .find_map(|(kind, data)| {
            let text = data["message"]["content"][0]["content"][0]["text"].as_str()?;
            let id = text.strip_prefix("started subagent ")?;
            (kind == "tool/result").then(|| id.to_string())
        })
        .unwrap();
    // A child whose log does not say what it is.
    let runtime = &stage.bench.runtime;
    let blueprint = runtime.child_blueprint(parent.route().clone());
    let silent = runtime.create_child(&parent, "silent".into(), 1, None, None, blueprint);
    let silent = silent.unwrap();
    say(&silent, "note");
    let listed = stage.list(&parent, "children");
    assert_eq!(listed, format!("{child} [ready] — keeper"));
    runtime.dispose(&silent);
    runtime.dispose(&parent);

    let (stage, parent) = restarted(stage, |_| {});
    assert_eq!(
        stage.list(&parent, "children"),
        format!("{child} [ready] — keeper\nsilent [diagnostic: corrupt]")
    );
    assert_eq!(
        stage.list(&parent, "descendants"),
        format!(
            "{child} [ready] parent=parent depth=1 — keeper\n\
             {grandchild} [ready] parent={child} depth=2 — below\n\
             silent [diagnostic: corrupt] parent=parent depth=1"
        )
    );
    // A listing changes nothing on disk, and a damaged log is said to be one.
    let store = stage.bench.runtime.store();
    let header = store.load(&grandchild).unwrap().header;
    let path = store.path_of(&header).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    let end = bytes.len();
    for byte in &mut bytes[end - 4..] {
        *byte ^= 0xff;
    }
    std::fs::write(&path, &bytes).unwrap();
    let listed = stage.list(&parent, "descendants");
    let damaged = format!("{grandchild} [diagnostic: unavailable] parent={child} depth=2");
    assert!(listed.contains(&damaged), "{listed}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // A log cut off before its header is whole is passed over; one that is no log fails all.
    std::fs::write(&path, &bytes[..6]).unwrap();
    assert!(!stage.list(&parent, "descendants").contains(&grandchild));
    std::fs::write(&path, b"not a session").unwrap();
    assert_eq!(
        stage.list(&parent, "children"),
        "Error: session persistence listing failed: corrupt Zstandard session log: invalid \
         frame magic at byte 0"
    );
}

#[test]
fn a_child_disposed_while_it_is_listed_holds_nothing_up() {
    let stage = stage();
    let parent = stage.parent();
    let blueprint = stage.bench.runtime.child_blueprint(parent.route().clone());
    let runtime = &stage.bench.runtime;
    let child = runtime.create_child(&parent, "child".into(), 1, None, None, blueprint);
    let child = child.unwrap();
    say(&child, "note");
    parent.followup(from_person("wait l")).unwrap().start();
    stage.asked("wait l");
    let call = r#"call list_agents {}"#;
    parent.steer(from_person(call)).unwrap().start();
    let held = Arc::strong_count(&child);
    // An entry that is not on disk yet, so that letting go of the session has to write it.
    let entry = NewEvent::new("todo/write", json!({ "todos": [] }));
    child.session().append(entry).unwrap();
    child.session().with_log(|_| {
        stage.open("l");
        // The listing has the child and waits for its log, under the store's lock.
        until(|| Arc::strong_count(&child) > held);
        stage.bench.runtime.agents().remove("child");
    });
    drop(child);
    let (done, idle) = mpsc::channel();
    let waiting = Arc::clone(&parent);
    std::thread::spawn(move || {
        waiting.when_idle();
        done.send(()).unwrap();
    });
    if idle.recv_timeout(PATIENCE).is_err() {
        // Taking the rest apart would wait for the same lock.
        std::mem::forget(stage);
        panic!("the listing froze the sessions");
    }
    let listed = results(&parent).pop().unwrap().1;
    // It was cold by the time the logs were read, and its log does not say what it is.
    assert_eq!(listed, "child [diagnostic: corrupt]");
}
