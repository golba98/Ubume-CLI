//! Goals: what the tools do, compared with the harness's own modules (`parity/agent/goals.ts`),
//! and how an agent works in rounds until its goal ends.

#[path = "support/bench.rs"]
mod bench;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bench::{
    Bench, PATIENCE, calls, entries, fails, finish, from_person, last_text, results, say, says,
    text_of,
};
use ubume_agent::agent::Agent;
use ubume_agent::agent::companion::Companion;
use ubume_agent::agent::inbox::Target;
use ubume_agent::event::{Event, SurfaceOp};
use ubume_agent::message::{ContentBlock, Message, MessageSource, Role};
use ubume_agent::model::ModelRequest;
use ubume_agent::runtime::child::{ChildKind, ChildRequest};
use ubume_agent::session::{LiveSession, SessionStore};
use ubume_agent::stream::{FinishReason, StreamChunk};
use ubume_agent::tool::{Tool, ToolCall};
use ubume_agent::tools::goal::schemas;
use ubume_agent::tools::goal::state::{self, Caller, Change, Goal, GoalRef};
use ubume_core::{CancelToken, Latch};
use ubume_json::{Object, Value, json};
use ubume_testkit::{Report, golden_dir};

// What the harness recorded.

fn golden() -> Value {
    let path = golden_dir("agent").join("goals.json");
    ubume_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

fn event(seq: usize, kind: &str, data: &Value) -> Event {
    Event {
        kind: kind.to_string(),
        seq: seq as u64,
        time: 0.0,
        data: data.clone(),
        source_event_seqs: None,
        surface_op: (kind == "user/message").then_some(SurfaceOp::Append),
        ignorable: false,
    }
}

#[test]
fn the_tools_are_described_as_the_harness_describes_them() {
    let golden = golden();
    let mine = schemas().map(|schema| {
        json!({
            "name": schema.name,
            "description": schema.description,
            "parameters": schema.parameters,
        })
    });
    assert_eq!(
        ubume_json::stringify(&Value::from(mine.to_vec())),
        ubume_json::stringify(&golden["tools"])
    );
    let bench = Bench::new(|_, _| says("done"));
    let sections = bench.blueprint().sections;
    let section = sections.iter().find(|section| section.name == "tool:goal");
    assert_eq!(section.unwrap().text, golden["section"].as_str().unwrap());
}

#[test]
fn a_round_is_asked_for_in_the_harness_s_words() {
    let golden = golden();
    for case in list(&golden["prompts"]) {
        let number = |key: &str| case[key].as_u64().unwrap();
        let objective = case["objective"].as_str().unwrap();
        assert_eq!(
            state::round_prompt(objective, number("round"), number("max")),
            case["text"].as_str().unwrap()
        );
    }
}

/// The goal as the harness's projection holds it.
fn projected(goal: &Goal) -> Value {
    let change = Change {
        operation: state::Operation::Create,
        goal: goal.clone(),
        armed: false,
    };
    let data = change.data();
    json!({
        "goal": data["goal"],
        "roundsStarted": goal.rounds_started,
        "createdAt": goal.created_at,
        "updatedAt": goal.updated_at,
    })
}

#[test]
fn the_goal_of_a_log_is_the_one_the_harness_reads() {
    let golden = golden();
    let mut report = Report::default();
    for (index, case) in list(&golden["folds"]).iter().enumerate() {
        let events: Vec<Event> = list(&case["events"])
            .iter()
            .enumerate()
            .map(|(seq, entry)| event(seq, entry[0].as_str().unwrap(), &entry[1]))
            .collect();
        let got = match state::fold(&events) {
            Ok(goal) => json!({ "goal": goal.as_ref().map(projected) }),
            Err(error) => json!({ "error": error }),
        };
        let want = match case.get("error") {
            Some(error) => json!({ "error": error }),
            None => json!({ "goal": case["goal"] }),
        };
        report.check(|| format!("log {index}: {}", case["events"]), got, want);
    }
    report.finish("goal logs");
}

#[test]
fn calls_and_driver_changes_answer_and_log_as_the_harness_does() {
    let golden = golden();
    let mut report = Report::default();
    for (number, scenario) in list(&golden["scenarios"]).iter().enumerate() {
        let mut events: Vec<Event> = Vec::new();
        let mut armed = false;
        let mut created = 0;
        for (index, step) in list(scenario).iter().enumerate() {
            let what = || format!("scenario {number} step {index}: {step}");
            if let Some(entry) = step.get("append") {
                let kind = entry[0].as_str().unwrap();
                events.push(event(events.len(), kind, &entry[1]));
                continue;
            }
            if step.get("resumed").is_some() || step.get("disarm").is_some() {
                armed = false;
                continue;
            }
            let now = step["now"].as_u64().unwrap();
            let reference = |value: &Value| GoalRef {
                id: value["id"].as_str().unwrap().to_string(),
                revision: value["revision"].as_u64().unwrap(),
            };
            let current = || state::fold(&events).unwrap();
            let mut wrapup = None;
            let outcome = if let Some(wanted) = step.get("pause") {
                state::pause(current().as_ref(), &reference(wanted), now)
                    .map(|change| (None, Some(change)))
            } else if let Some(wanted) = step.get("block") {
                let reason = &step["reason"];
                let code = reason["code"].as_str().unwrap();
                let message = reason["message"].as_str().unwrap();
                state::block(current().as_ref(), &reference(wanted), code, message, now)
                    .map(|change| (None, Some(change)))
            } else {
                let caller = Caller {
                    events: &events,
                    root: step["root"].as_bool().unwrap(),
                    armed,
                    now,
                };
                let arguments: &Object = step["args"].as_object().unwrap();
                let id = || {
                    created += 1;
                    format!("goal-{created}")
                };
                let done = caller.run(step["call"].as_str().unwrap(), arguments, id);
                done.map(|done| {
                    wrapup = done.wrapup;
                    (Some(ubume_json::stringify(&done.value)), done.change)
                })
            };
            let (mut answer, change) = match outcome {
                Ok((text, change)) => {
                    let answer = text.map_or_else(|| json!({}), |text| json!({ "ok": text }));
                    (answer, change)
                }
                Err(error) => {
                    let mut failure = Object::new();
                    failure.insert("message".into(), error.message.into());
                    if let Some((name, code)) = error.info {
                        failure.insert("name".into(), name.into());
                        failure.insert("code".into(), code.into());
                    }
                    (json!({ "error": failure }), None)
                }
            };
            let mut changes = Vec::new();
            if let Some(change) = change {
                armed = change.armed;
                changes.push(change.data());
                events.push(event(events.len(), "goal/change", &change.data()));
            }
            let contexts: Vec<Value> = wrapup
                .iter()
                .map(|message: &Message| {
                    let mut value = message.to_value();
                    value.as_object_mut().unwrap().shift_remove("id");
                    value
                })
                .collect();
            answer["changes"] = changes.into();
            answer["contexts"] = contexts.into();
            let mut want = Object::new();
            for key in ["ok", "error", "changes", "contexts"] {
                if let Some(value) = step.get(key) {
                    want.insert(key.into(), value.clone());
                }
            }
            // As text, so that the order of keys counts too.
            let sorted = |value: &Value| {
                let keys = ["ok", "error", "changes", "contexts"];
                let found = keys.iter().filter_map(|key| value.get(*key));
                found.map(ubume_json::stringify).collect::<Vec<_>>()
            };
            report.check(what, sorted(&answer), sorted(&Value::Object(want)));
        }
    }
    report.finish("goal calls");
}

// Rounds.

/// The round the newest message of a request asks for.
fn round(request: &ModelRequest) -> Option<u64> {
    let text = last_text(request);
    let rest = text.strip_prefix("<goal_round>")?.split_once("Round: ")?.1;
    rest.split_once('/')?.0.parse().ok()
}

/// The id and revision of the goal as a tool last reported it.
fn goal_ref(request: &ModelRequest) -> (String, u64) {
    let reports = request.messages.iter().rev().filter_map(|message| {
        let value = ubume_json::parse(&text_of(message)).ok()?;
        let id = value["goal"]["id"].as_str()?.to_string();
        Some((id, value["goal"]["revision"].as_u64()?))
    });
    reports.into_iter().next().expect("no goal was reported")
}

fn create(cap: u64) -> Vec<StreamChunk> {
    let arguments = json!({ "objective": "ship it", "max_goal_rounds": cap });
    calls(&[("create", "create_goal", arguments)])
}

fn update(
    request: &ModelRequest,
    id: &str,
    action: &str,
    mut arguments: Value,
) -> Vec<StreamChunk> {
    let (goal_id, revision) = goal_ref(request);
    arguments["goal_id"] = goal_id.into();
    arguments["revision"] = revision.into();
    arguments["action"] = action.into();
    calls(&[(id, "update_goal", arguments)])
}

/// The changes of the agent's goal: the operation and the phase after it.
fn changes(agent: &Agent) -> Vec<(String, String)> {
    let changes = entries(agent, "goal/change");
    let text = |value: &Value| value.as_str().unwrap().to_string();
    let pairs = changes
        .iter()
        .map(|change| (text(&change["operation"]), text(&change["goal"]["phase"])));
    pairs.collect()
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = expected.iter();
    owned
        .map(|(operation, phase)| (operation.to_string(), phase.to_string()))
        .collect()
}

/// The rounds that were admitted to the agent's conversation.
fn rounds(agent: &Agent) -> Vec<u64> {
    let messages = entries(agent, "user/message");
    let rounds = messages
        .iter()
        .filter(|message| message["source"]["kind"] == "goal");
    rounds
        .map(|message| message["source"]["round"].as_u64().unwrap())
        .collect()
}

/// Whether rounds would go on, as the model is told.
fn activation(agent: &Arc<Agent>) -> String {
    say(agent, "status");
    let (_, text, _) = results(agent).pop().unwrap();
    let value = ubume_json::parse(&text).unwrap();
    value["activation"].as_str().unwrap().to_string()
}

/// Answers `status` by reading the goal.
fn status(request: &ModelRequest) -> Option<Vec<StreamChunk>> {
    (last_text(request) == "status").then(|| calls(&[("status", "get_goal", json!({}))]))
}

#[test]
fn rounds_go_on_until_the_limit_blocks_the_goal() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "go" => create(3),
        _ => says("working"),
    });
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    assert_eq!(rounds(&agent), [1, 2, 3]);
    let goal = entries(&agent, "goal/change").pop().unwrap();
    assert_eq!(goal["goal"]["phase"], "blocked");
    assert_eq!(
        goal["goal"]["blockedReason"],
        json!({
            "code": "round-limit",
            "message": "Goal reached its configured limit of 3 rounds.",
        })
    );
    // The call, its answer and one request for each round.
    assert_eq!(bench.requests.lock().unwrap().len(), 5);
    // Each round begins a new series of requests.
    let headers = entries(&agent, "request/header");
    assert!(headers.len() >= 4, "{headers:#?}");
}

#[test]
fn a_round_may_complete_its_goal_and_is_then_asked_to_close() {
    let bench = Bench::new(|request, _| {
        let text = last_text(request);
        if text == "go" {
            create(9)
        } else if round(request) == Some(2) {
            update(request, "done", "complete", json!({}))
        } else if text.starts_with("<goal_complete>") {
            says("all done")
        } else {
            says("working")
        }
    });
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    assert_eq!(rounds(&agent), [1, 2]);
    let expected = [("create", "active"), ("complete", "complete")];
    assert_eq!(changes(&agent), pairs(&expected));
    let requests = bench.requests.lock().unwrap();
    assert!(last_text(requests.last().unwrap()).starts_with("<goal_complete>"));
}

#[test]
fn a_goal_is_blocked_only_from_the_third_round() {
    let bench = Bench::new(|request, _| {
        let text = last_text(request);
        let blocked = json!({ "blocked_reason": "no disk" });
        if text == "go" {
            create(9)
        } else if let Some(round @ (2 | 3)) = round(request) {
            update(request, &format!("block-{round}"), "blocked", blocked)
        } else {
            says("working")
        }
    });
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    assert_eq!(rounds(&agent), [1, 2, 3]);
    let early = results(&agent)
        .into_iter()
        .find(|(id, ..)| id == "block-2")
        .unwrap();
    assert_eq!(
        early.1,
        "Error: blocked requires at least 3 consecutive goal rounds; current round is 2"
    );
    let expected = [("create", "active"), ("block", "blocked")];
    assert_eq!(changes(&agent), pairs(&expected));
    let requests = bench.requests.lock().unwrap();
    assert!(last_text(requests.last().unwrap()).starts_with("<goal_blocked>"));
}

/// Holds the model until the turn is cancelled or `release` is set.
struct Gate {
    reached: Latch,
    release: Latch,
}

impl Gate {
    fn new() -> Arc<Gate> {
        Arc::new(Gate {
            reached: Latch::new(),
            release: Latch::new(),
        })
    }

    fn hold(&self, cancel: &CancelToken) {
        let release = self.release.clone();
        cancel.on_cancel(move || release.set());
        self.reached.set();
        assert!(self.release.wait_timeout(PATIENCE), "never released");
    }
}

/// A goal whose first round waits at `gate`.
fn held(gate: &Arc<Gate>) -> Bench {
    let gate = Arc::clone(gate);
    Bench::new(move |request, cancel| {
        if let Some(answer) = status(request) {
            return answer;
        }
        match round(request) {
            _ if last_text(request) == "go" => create(3),
            Some(1) => {
                gate.hold(cancel);
                says("first")
            }
            _ => says("working"),
        }
    })
}

fn interrupted_round_pauses(stop: impl Fn(&Arc<Agent>)) {
    let gate = Gate::new();
    let bench = held(&gate);
    let agent = bench.agent("s", bench.blueprint());
    agent.followup(from_person("go")).unwrap().start();
    assert!(gate.reached.wait_timeout(PATIENCE));
    stop(&agent);
    agent.when_idle();
    assert_eq!(rounds(&agent), [1]);
    let expected = [("create", "active"), ("pause", "paused")];
    assert_eq!(changes(&agent), pairs(&expected));
    assert_eq!(activation(&agent), "disarmed");
    assert_eq!(rounds(&agent), [1]);
}

#[test]
fn an_interrupted_round_pauses_the_goal() {
    interrupted_round_pauses(|agent| agent.interrupt(json!({ "kind": "user" })));
}

#[test]
fn a_cancelled_round_pauses_the_goal() {
    interrupted_round_pauses(|agent| agent.cancel(json!({ "kind": "user" })));
}

#[test]
fn interrupting_a_persons_turn_disarms_the_goal_without_pausing_it() {
    let gate = Gate::new();
    let held = Arc::clone(&gate);
    let bench = Bench::new(move |request, cancel| {
        if let Some(answer) = status(request) {
            return answer;
        }
        if last_text(request) == "go" {
            return create(3);
        }
        // The answer to the call that created the goal.
        held.hold(cancel);
        says("created")
    });
    let agent = bench.agent("s", bench.blueprint());
    agent.followup(from_person("go")).unwrap().start();
    assert!(gate.reached.wait_timeout(PATIENCE));
    agent.interrupt(json!({ "kind": "user" }));
    agent.when_idle();
    assert_eq!(activation(&agent), "disarmed");
    assert_eq!(rounds(&agent), [0u64; 0]);
    assert_eq!(changes(&agent), pairs(&[("create", "active")]));
}

/// A goal whose first round ends with `answer`.
fn disarmed_by(answer: impl Fn() -> Vec<StreamChunk> + Send + Sync + 'static) {
    let bench = Bench::new(move |request, _| {
        if let Some(answer) = status(request) {
            return answer;
        }
        match round(request) {
            _ if last_text(request) == "go" => create(3),
            Some(1) => answer(),
            _ => says("working"),
        }
    });
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    assert_eq!(rounds(&agent), [1]);
    assert_eq!(activation(&agent), "disarmed");
    assert_eq!(rounds(&agent), [1]);
    assert_eq!(changes(&agent), pairs(&[("create", "active")]));
}

#[test]
fn an_error_disarms_the_goal() {
    disarmed_by(|| fails("boom"));
}

#[test]
fn a_cut_off_answer_disarms_the_goal() {
    disarmed_by(|| vec![finish(FinishReason::MaxTokens)]);
}

#[test]
fn a_persons_message_goes_before_the_next_round() {
    let gate = Gate::new();
    let bench = held(&gate);
    let agent = bench.agent("s", bench.blueprint());
    agent.followup(from_person("go")).unwrap().start();
    assert!(gate.reached.wait_timeout(PATIENCE));
    agent.followup(from_person("urgent")).unwrap().start();
    gate.release.set();
    agent.when_idle();
    let requests = bench.requests.lock().unwrap();
    let asked: Vec<_> = requests.iter().map(last_text).collect();
    let urgent = asked.iter().position(|text| text == "urgent").unwrap();
    let second = requests
        .iter()
        .position(|request| round(request) == Some(2));
    assert!(urgent < second.unwrap(), "{asked:#?}");
}

type Act = Box<dyn Fn(&Arc<Agent>) + Send + Sync>;

/// Does `act` when a goal round is put into the inbox.
struct OnRound(Act, AtomicUsize);

impl Companion for OnRound {
    fn inserted(&self, agent: &Arc<Agent>, _target: Target, message: &Message) {
        let goal = matches!(&message.source, MessageSource::Other(source)
            if source.get("kind").is_some_and(|kind| kind == "goal"));
        if goal && self.1.fetch_add(1, Ordering::SeqCst) == 0 {
            (self.0)(agent);
        }
    }
}

fn on_round(bench: &Bench, act: impl Fn(&Arc<Agent>) + Send + Sync + 'static) -> Arc<Agent> {
    let mut blueprint = bench.blueprint();
    let companion = OnRound(Box::new(act), AtomicUsize::new(0));
    blueprint.companions.push(Arc::new(companion));
    bench.agent("s", blueprint)
}

#[test]
fn a_message_that_arrives_before_the_round_starts_makes_the_round_wait() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "go" => create(1),
        _ => says("working"),
    });
    // The person writes when the round waits but has not started.
    let agent = on_round(&bench, |agent| {
        agent.followup(from_person("urgent")).unwrap().start();
    });
    say(&agent, "go");
    let requests = bench.requests.lock().unwrap();
    let asked: Vec<_> = requests.iter().map(last_text).collect();
    let urgent = asked.iter().position(|text| text == "urgent").unwrap();
    let first = requests
        .iter()
        .position(|request| round(request) == Some(1));
    assert!(urgent < first.unwrap(), "{asked:#?}");
    assert_eq!(rounds(&agent), [1]);
    let ends = entries(&agent, "turn/end");
    assert!(ends.iter().any(|end| end["reason"]["kind"] == "blocked"));
}

#[test]
fn a_round_that_is_given_up_before_it_starts_pauses_the_goal() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "go" => create(3),
        _ => says("working"),
    });
    let agent = on_round(&bench, |agent| agent.cancel(json!({ "kind": "user" })));
    say(&agent, "go");
    assert_eq!(rounds(&agent), [0u64; 0]);
    let expected = [("create", "active"), ("pause", "paused")];
    assert_eq!(changes(&agent), pairs(&expected));
}

#[test]
fn what_an_outdated_round_had_taken_with_it_goes_back_in_its_order() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "go" => create(1),
        _ => says("working"),
    });
    // The first two wait for the step the round would start; the third makes the round wait.
    let agent = on_round(&bench, |agent| {
        agent.inject(from_person("first")).unwrap();
        agent.inject(from_person("second")).unwrap();
        agent.followup(from_person("urgent")).unwrap().start();
    });
    say(&agent, "go");
    let taken_back = entries(&agent, "agent/inbox/spliced")
        .iter()
        .filter(|splice| splice["target"] == "next-step" && splice["start"] == 0)
        .filter_map(|splice| splice["inserted"][0]["content"][0]["text"].as_str())
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(taken_back, ["first", "second", "first"]);
    let requests = bench.requests.lock().unwrap();
    let last: Vec<_> = requests
        .last()
        .unwrap()
        .messages
        .iter()
        .map(text_of)
        .collect();
    let place = |said: &str| last.iter().position(|text| text == said).unwrap();
    assert!(place("first") < place("second"), "{last:#?}");
}

/// Refuses the step of goal rounds. It stops after a few, so that a goal that is sent again
/// and again fails its test instead of keeping it running for ever.
#[derive(Default)]
struct NoRounds(AtomicUsize);

impl Companion for NoRounds {
    fn allows(&self, _: &Arc<Agent>, messages: &[Message], _: &CancelToken) -> bool {
        let round = messages.iter().any(|message| {
            matches!(&message.source, MessageSource::Other(source)
                if source.get("kind").is_some_and(|kind| kind == "goal"))
        });
        !round || self.0.fetch_add(1, Ordering::SeqCst) >= 5
    }
}

#[test]
fn a_round_that_something_else_refuses_blocks_the_goal() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "go" => create(3),
        _ => says("working"),
    });
    let mut blueprint = bench.blueprint();
    let refusals = Arc::new(NoRounds::default());
    blueprint.companions.push(Arc::clone(&refusals) as _);
    let agent = bench.agent("s", blueprint);
    say(&agent, "go");
    assert_eq!(refusals.0.load(Ordering::SeqCst), 1);
    let goal = entries(&agent, "goal/change").pop().unwrap();
    assert_eq!(
        goal["goal"]["blockedReason"],
        json!({
            "code": "prompt-rejected",
            "message": "Goal round was rejected before entering its step.",
        })
    );
    assert_eq!(rounds(&agent), [0u64; 0]);
}

#[test]
fn a_resumed_goal_waits_until_a_person_resumes_it() {
    let failed = Arc::new(AtomicUsize::new(0));
    let bench = Bench::new(move |request, _| {
        if let Some(answer) = status(request) {
            return answer;
        }
        let text = last_text(request);
        match round(request) {
            _ if text == "go" => create(3),
            // The first run breaks off and leaves the goal active.
            Some(1) if failed.fetch_add(1, Ordering::SeqCst) == 0 => fails("boom"),
            _ if text == "carry on" => update(request, "resume", "resume", json!({})),
            _ => says("working"),
        }
    });
    let first = bench.agent("s", bench.blueprint());
    say(&first, "go");
    bench.runtime.dispose(&first);
    let store = Arc::clone(bench.runtime.store());
    let stored = store.load("s").unwrap();
    let clock = Arc::clone(bench.runtime.clock());
    let session = LiveSession::resume(store, stored, clock).unwrap();
    let agent = bench
        .runtime
        .build(Arc::new(session), bench.blueprint(), true);
    let agent = agent.unwrap();
    assert_eq!(activation(&agent), "disarmed");
    assert_eq!(rounds(&agent), [1]);
    say(&agent, "carry on");
    assert_eq!(rounds(&agent), [1, 2, 3]);
    let expected = [
        ("create", "active"),
        ("resume", "active"),
        ("block", "blocked"),
    ];
    assert_eq!(changes(&agent), pairs(&expected));
}

#[test]
fn two_agents_do_not_disturb_each_other() {
    let gate = Gate::new();
    let held = Arc::clone(&gate);
    let bench = Bench::new(move |request, cancel| {
        let text = last_text(request);
        match text.as_str() {
            "two" => create(2),
            "three" => create(3),
            _ => {
                // The first agent's first round waits while the second does all of its work.
                if round(request) == Some(1) && text.contains("Round: 1/2") {
                    held.hold(cancel);
                }
                says("working")
            }
        }
    });
    let one = bench.agent("one", bench.blueprint());
    let other = bench.agent("other", bench.blueprint());
    one.followup(from_person("two")).unwrap().start();
    assert!(gate.reached.wait_timeout(PATIENCE));
    say(&other, "three");
    assert_eq!(rounds(&other), [1, 2, 3]);
    assert_eq!(rounds(&one), [1]);
    gate.release.set();
    one.when_idle();
    assert_eq!(rounds(&one), [1, 2]);
    let expected = [("create", "active"), ("block", "blocked")];
    assert_eq!(changes(&one), pairs(&expected));
    assert_eq!(changes(&other), pairs(&expected));
}

// Who may change a goal.

const HUMAN: &str = "Error: this goal operation requires a direct human turn on a top-level agent";

#[test]
fn a_goal_round_may_not_create_edit_pause_or_resume() {
    let bench = Bench::new(|request, _| {
        if last_text(request) == "go" {
            return create(1);
        }
        if round(request) != Some(1) {
            return says("working");
        }
        let (id, revision) = goal_ref(request);
        let arguments = |action: &str| json!({ "goal_id": id, "revision": revision, "action": action, "objective": "other" });
        calls(&[
            ("create", "create_goal", json!({ "objective": "another" })),
            ("edit", "update_goal", arguments("edit")),
            ("pause", "update_goal", arguments("pause")),
            ("resume", "update_goal", arguments("resume")),
        ])
    });
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    let refused: Vec<_> = results(&agent).into_iter().skip(1).collect();
    assert_eq!(refused.len(), 4);
    assert!(
        refused.iter().all(|(_, text, _)| text == HUMAN),
        "{refused:#?}"
    );
}

#[test]
fn a_message_of_a_plugin_gives_no_authority() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "do it" => create(3),
        _ => says("done"),
    });
    let agent = bench.agent("s", bench.blueprint());
    let content = vec![ContentBlock::text("do it")];
    let source = MessageSource::plugin("other", None, Object::new());
    let message = Message::new(Role::User, content, source);
    agent.followup(message).unwrap().start();
    agent.when_idle();
    assert_eq!(results(&agent)[0].1, HUMAN);
    assert!(entries(&agent, "goal/change").is_empty());
}

#[test]
fn a_child_may_not_create_a_goal() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let noted = Arc::clone(&seen);
    let bench = Bench::new(move |request, _| {
        let text = last_text(request);
        if text.starts_with("Error: ") {
            noted.lock().unwrap().push(text);
            return says("refused");
        }
        create(3)
    });
    let parent = bench.agent("parent", bench.blueprint());
    let request = ChildRequest {
        kind: ChildKind::Spawn,
        label: None,
        prompt: vec![ContentBlock::text("work")],
        provider: None,
        model: None,
        max_depth: Some(3),
        schema: None,
        cancel: CancelToken::new(),
    };
    bench
        .runtime
        .start_child(&parent, request)
        .unwrap()
        .finish();
    assert_eq!(*seen.lock().unwrap(), [HUMAN]);
}

#[test]
fn an_agent_that_is_not_at_work_may_not_use_the_tools() {
    let bench = Bench::new(|_, _| says("done"));
    let agent = bench.agent("s", bench.blueprint());
    let tool: &Arc<dyn Tool> = agent.tools().get("get_goal").unwrap();
    let cancel = CancelToken::new();
    let call = ToolCall {
        id: "call",
        session: agent.context(),
        cancel: &cancel,
    };
    let error = tool.execute(&Object::new(), &call).unwrap_err();
    assert_eq!(
        error.message,
        "goal tools require the exact live calling agent inside its active driver"
    );
}
