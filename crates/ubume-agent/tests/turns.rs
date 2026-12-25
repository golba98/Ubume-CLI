//! How an agent works through turns, with a model and tools made for the test. What a session
//! of Ubume's looks like from the outside is compared with the reference in `replay`.

#[path = "support/bench.rs"]
mod bench;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bench::{Bench, PATIENCE, calls, entries, fails, from_person, last_text, results, say, says};
use ubume_agent::agent::Agent;
use ubume_agent::agent::companion::{Companion, TurnEnd};
use ubume_agent::agent::inbox::Target;
use ubume_agent::jobs::{JobEnd, JobOutcome, JobSpec, JobStatus, JobWork};
use ubume_agent::message::{Message, ToolSchema};
use ubume_agent::runtime::Blueprint;
use ubume_agent::session::LiveSession;
use ubume_agent::tool::{Tool, ToolCall, ToolError, ToolOutput};
use ubume_core::Latch;
use ubume_json::{Object, json};

type Work = dyn Fn(&ToolCall<'_>) -> Result<ToolOutput, ToolError> + Send + Sync;

struct Made {
    schema: ToolSchema,
    parallel: bool,
    timeout: Option<Duration>,
    work: Box<Work>,
}

impl Tool for Made {
    fn schema(&self) -> &ToolSchema {
        &self.schema
    }

    fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    fn runs_in_parallel(&self, _arguments: &Object) -> bool {
        self.parallel
    }

    fn execute(&self, _: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        (self.work)(call)
    }
}

fn tool(
    name: &str,
    parallel: bool,
    work: impl Fn(&ToolCall<'_>) -> Result<ToolOutput, ToolError> + Send + Sync + 'static,
) -> Made {
    Made {
        schema: ToolSchema {
            name: name.to_string(),
            description: String::new(),
            parameters: Object::new(),
        },
        parallel,
        timeout: None,
        work: Box::new(work),
    }
}

/// Waits until the call is cancelled; false when it never is.
fn cancelled(call: &ToolCall<'_>) -> bool {
    let latch = Latch::new();
    let set = latch.clone();
    call.cancel.on_cancel(move || set.set());
    latch.wait_timeout(PATIENCE)
}

fn with(mut blueprint: Blueprint, tools: Vec<Made>) -> Blueprint {
    for tool in tools {
        blueprint.tools = blueprint.tools.with(Arc::new(tool));
    }
    blueprint
}

/// Calls the tools once, then says `done`.
fn once(names: &'static [&'static str]) -> Bench {
    Bench::new(move |request, _| {
        let asked = request.messages.iter().any(|message| {
            let blocks = &message.content;
            blocks.iter().any(|block| block.kind() == "tool-result")
        });
        if asked {
            return says("done");
        }
        let ids: Vec<String> = (1..=names.len()).map(|n| format!("call-{n}")).collect();
        let made = ids.iter().zip(names);
        let made: Vec<_> = made
            .map(|(id, name)| (id.as_str(), *name, json!({})))
            .collect();
        calls(&made)
    })
}

#[test]
fn results_are_logged_in_the_order_of_the_calls() {
    let bench = once(&["slow", "quick"]);
    let quick_ended = Latch::new();
    let waits = quick_ended.clone();
    let tools = vec![
        // Only a call that runs next to the other one can end after it.
        tool("slow", true, move |_| {
            assert!(waits.wait_timeout(PATIENCE), "the calls ran in turn");
            Ok(ToolOutput::text("slow"))
        }),
        tool("quick", true, move |_| {
            quick_ended.set();
            Ok(ToolOutput::text("quick"))
        }),
    ];
    let agent = bench.agent("s", with(bench.blueprint(), tools));
    say(&agent, "go");
    let texts: Vec<_> = results(&agent)
        .into_iter()
        .map(|(_, text, _)| text)
        .collect();
    assert_eq!(texts, ["slow", "quick"]);
}

#[test]
fn a_call_that_changes_things_runs_alone() {
    let bench = once(&["look", "look", "change", "look"]);
    let order: Arc<Mutex<Vec<&str>>> = Arc::default();
    let running = Arc::new(AtomicUsize::new(0));
    let (looks, changes) = (Arc::clone(&order), Arc::clone(&order));
    let (looking, seen) = (Arc::clone(&running), Arc::clone(&running));
    let tools = vec![
        tool("look", true, move |_| {
            looking.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(20));
            looks.lock().unwrap().push("look");
            looking.fetch_sub(1, Ordering::SeqCst);
            Ok(ToolOutput::text("looked"))
        }),
        tool("change", false, move |_| {
            assert_eq!(seen.load(Ordering::SeqCst), 0);
            changes.lock().unwrap().push("change");
            Ok(ToolOutput::text("changed"))
        }),
    ];
    let agent = bench.agent("s", with(bench.blueprint(), tools));
    say(&agent, "go");
    assert_eq!(*order.lock().unwrap(), ["look", "look", "change", "look"]);
}

#[test]
fn a_cancelled_turn_answers_every_call() {
    let bench = once(&["wait", "after"]);
    let started = Latch::new();
    let running = started.clone();
    let tools = vec![
        tool("wait", false, move |call| {
            running.set();
            assert!(cancelled(call), "it was not cancelled");
            Ok(ToolOutput::text("too late"))
        }),
        tool("after", false, |_| panic!("it must not run")),
    ];
    let agent = bench.agent("s", with(bench.blueprint(), tools));
    agent.followup(from_person("go")).unwrap().start();
    assert!(started.wait_timeout(PATIENCE));
    agent.cancel(json!({ "kind": "user" }));
    // It wants an answer, although the turn that runs has been given up.
    agent.followup(from_person("again")).unwrap().start();
    agent.when_idle();
    let error = |id: &str, text: &str| (id.to_string(), format!("Error: {text}"), true);
    assert_eq!(
        results(&agent),
        [
            error("call-1", "tool call aborted"),
            error("call-2", "tool call aborted before dispatch"),
        ]
    );
    let ends = entries(&agent, "turn/end");
    let aborted = json!({ "kind": "aborted", "reason": { "kind": "user" } });
    assert_eq!(ends[0]["reason"], aborted);
    assert_eq!(ends[1]["reason"], json!({ "kind": "completed" }));
    assert_eq!(ends.len(), 2);
}

#[test]
fn a_call_that_takes_too_long_is_given_up() {
    let bench = once(&["slow"]);
    let slow = Made {
        timeout: Some(Duration::from_millis(30)),
        ..tool("slow", false, |call| {
            assert!(cancelled(call), "it was not stopped");
            Ok(ToolOutput::text("late"))
        })
    };
    let agent = bench.agent("s", with(bench.blueprint(), vec![slow]));
    say(&agent, "go");
    let text = "Error: tool call timed out after 30ms".to_string();
    assert_eq!(results(&agent), [("call-1".to_string(), text, true)]);
}

#[test]
fn a_tool_or_a_model_that_breaks_does_not_stop_the_agent() {
    let bench = Bench::new(|request, _| match last_text(request).as_str() {
        "tool" => calls(&[("call-1", "broken", json!({}))]),
        "model" => panic!("the model breaks"),
        "refused" => fails("no"),
        _ => says("fine"),
    });
    let broken = tool("broken", false, |_| panic!("the tool breaks"));
    let agent = bench.agent("s", with(bench.blueprint(), vec![broken]));
    for text in ["tool", "model", "refused", "last"] {
        say(&agent, text);
        assert!(!agent.is_running());
    }
    let text = "Error: the tool failed unexpectedly".to_string();
    assert_eq!(results(&agent), [("call-1".to_string(), text, true)]);
    let ends = entries(&agent, "turn/end");
    let kinds: Vec<_> = ends
        .iter()
        .map(|end| end["reason"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["completed", "error", "error", "completed"]);
}

/// A message may arrive at the very moment the agent finds nothing left to do.
#[test]
fn a_message_that_comes_as_the_agent_stops_is_not_left_waiting() {
    let bench = Bench::new(|_, _| says("yes"));
    let agent = bench.agent("s", bench.blueprint());
    for round in 0..40 {
        let ends = || entries(&agent, "turn/end").len();
        agent.followup(from_person("first")).unwrap().start();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while ends() == 2 * round {
                    std::hint::spin_loop();
                }
                agent.followup(from_person("second")).unwrap().start();
            });
        });
        agent.when_idle();
        assert_eq!(ends(), 2 * round + 2);
    }
}

/// Work that ends when the test says so.
struct Idle;

impl JobWork for Idle {
    fn cancel(&self, _reason: Option<&str>) {}
}

fn start_a_job(bench: &Bench) -> JobEnd {
    let mut end: Option<JobEnd> = None;
    let spec = JobSpec {
        kind: "bash",
        label: "work".to_string(),
        owner: "s".to_string(),
        output_limit_bytes: None,
    };
    let started = bench.runtime.jobs().start(spec, |given| {
        end = Some(given);
        Ok(Arc::new(Idle) as Arc<dyn JobWork>)
    });
    started.unwrap();
    end.unwrap()
}

fn completed() -> JobOutcome {
    JobOutcome {
        status: JobStatus::Completed,
        detail: None,
        output: None,
    }
}

#[test]
fn the_ends_of_jobs_wake_the_agent_three_times_in_a_row() {
    let bench = Bench::new(|_, _| says("noted"));
    let agent = bench.agent("s", bench.blueprint());
    let end_a_job = || {
        start_a_job(&bench).settle(completed());
        agent.when_idle();
    };
    let turns = || entries(&agent, "turn/end").len();
    for expected in [1, 2, 3, 3, 3] {
        end_a_job();
        assert_eq!(turns(), expected);
    }
    // The person's message takes along what waits, and the count starts again.
    say(&agent, "hello");
    assert_eq!(turns(), 4);
    let last = bench.requests.lock().unwrap().last().unwrap().clone();
    let texts: Vec<_> = last.messages.iter().map(bench::text_of).collect();
    let notices = texts.iter().filter(|text| text.contains("background job"));
    assert_eq!(notices.count(), 5, "{texts:#?}");
    end_a_job();
    assert_eq!(turns(), 5);
}

#[test]
fn an_interrupted_agent_keeps_the_messages_that_wait() {
    let bench = once(&["wait"]);
    let started = Latch::new();
    let running = started.clone();
    let wait = tool("wait", false, move |call| {
        running.set();
        assert!(cancelled(call), "it was not interrupted");
        Ok(ToolOutput::default())
    });
    let agent = bench.agent("s", with(bench.blueprint(), vec![wait]));
    agent.followup(from_person("go")).unwrap().start();
    assert!(started.wait_timeout(PATIENCE));
    agent.followup(from_person("later")).unwrap().start();
    agent.interrupt(json!({ "kind": "parent" }));
    agent.when_idle();
    assert_eq!(agent.waiting(Target::NextTurn).len(), 1);
    assert_eq!(entries(&agent, "turn/end").len(), 1);
    // They are taken up in their order when the next one comes.
    say(&agent, "now");
    assert!(agent.waiting(Target::NextTurn).is_empty());
    assert_eq!(entries(&agent, "turn/end").len(), 3);
}

/// The entries that say which messages waited and which the model was given, one line each.
fn traffic(agent: &ubume_agent::agent::Agent) -> Vec<String> {
    let name = |message: &ubume_json::Value| {
        let source = &message["source"];
        let kind = source["plugin"].as_str().or(source["kind"].as_str());
        kind.unwrap_or_default().to_string()
    };
    agent.session().with_log(|log| {
        let lines = log.events().iter().filter_map(|event| {
            let data = &event.data;
            match event.kind.as_str() {
                "step/start" | "step/end" | "turn/end" => Some(event.kind.clone()),
                "user/message" => Some(format!("message {}", name(data))),
                "agent/inbox/spliced" if data["target"] == "next-step" => {
                    let inserted = data["inserted"].as_array().unwrap().iter().map(name);
                    Some(format!(
                        "waiting -{} +{:?} {}",
                        data["removedCount"].as_u64().unwrap_or(0),
                        inserted.collect::<Vec<_>>(),
                        data["outcome"].as_str().unwrap_or("claimed"),
                    ))
                }
                _ => None,
            }
        });
        lines.collect()
    })
}

fn rules_in_a_folder(bench: &Bench) -> String {
    rules_in(bench, "sub")
}

fn rules_in(bench: &Bench, name: &str) -> String {
    let folder = bench.workspace.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("AGENTS.md"), format!("{name} rule")).unwrap();
    std::fs::write(folder.join("f.txt"), "text").unwrap();
    folder.join("f.txt").to_string_lossy().into_owned()
}

/// The order was recorded from the harness: what a tool brought up enters the inbox after the
/// next step has claimed, and goes right after what it claimed.
#[test]
fn instructions_of_a_touched_folder_follow_what_the_step_claimed() {
    let path: Arc<Mutex<String>> = Arc::default();
    let file = Arc::clone(&path);
    let bench = Bench::new(move |request, _| {
        if request.messages.iter().any(|message| {
            message
                .content
                .iter()
                .any(|block| block.kind() == "tool-result")
        }) {
            return says("done");
        }
        let arguments = json!({ "file_path": *file.lock().unwrap() });
        calls(&[
            ("1", "read", arguments.clone()),
            ("2", "read", arguments.clone()),
            ("3", "read", arguments),
        ])
    });
    *path.lock().unwrap() = rules_in_a_folder(&bench);
    let agent = bench.agent("s", bench.blueprint());
    say(&agent, "go");
    let found = traffic(&agent);
    let from = found.iter().position(|line| line == "step/end").unwrap() - 1;
    assert_eq!(
        found[from..from + 9],
        [
            "waiting -0 +[\"repeat-tool-reminder\"] claimed",
            "step/end",
            "waiting -1 +[] claimed",
            "waiting -0 +[\"agent-instructions\"] claimed",
            "waiting -1 +[] canceled",
            "step/start",
            "message repeat-tool-reminder",
            "message agent-instructions",
            "step/end",
        ]
    );
}

#[test]
fn instructions_found_by_the_last_step_of_a_turn_wait_for_the_next_one() {
    let path: Arc<Mutex<String>> = Arc::default();
    let file = Arc::clone(&path);
    let bench = Bench::new(move |_, _| {
        let arguments = json!({ "file_path": format!("  {}  ", file.lock().unwrap()) });
        calls(&[("1", "write", arguments), ("2", "finish", json!({}))])
    });
    *path.lock().unwrap() = rules_in_a_folder(&bench);
    let tools = vec![
        // The path reaches the instructions trimmed.
        tool("write", false, |_| Ok(ToolOutput::text("written"))),
        tool("finish", false, |_| {
            let mut output = ToolOutput::text("finished");
            output.concludes_turn = true;
            Ok(output)
        }),
    ];
    let mut blueprint = bench.blueprint();
    blueprint.tools = blueprint.tools.restricted(|name| name != "write");
    let agent = bench.agent("s", with(blueprint, tools));
    say(&agent, "go");
    let waiting = agent.waiting(Target::NextStep);
    assert_eq!(waiting.len(), 1);
    assert!(bench::text_of(&waiting[0]).contains("sub rule"));
    assert_eq!(entries(&agent, "turn/start").len(), 1);
}

#[test]
fn instructions_of_folders_touched_together_come_in_the_order_of_the_calls() {
    let first_waits = Latch::new();
    let bench = Bench::new(|request, _| {
        if request.messages.len() > 3 {
            return says("done");
        }
        calls(&[
            ("1", "read", json!({ "file_path": "slow/f.txt" })),
            ("2", "read", json!({ "file_path": "fast/f.txt" })),
        ])
    });
    rules_in(&bench, "slow");
    rules_in(&bench, "fast");
    // The first call ends only after the second.
    let read = tool("read", true, move |call| {
        if call.id == "2" {
            first_waits.set();
        } else {
            assert!(first_waits.wait_timeout(PATIENCE));
        }
        Ok(ToolOutput::text("text"))
    });
    let mut blueprint = bench.blueprint();
    blueprint.tools = blueprint.tools.restricted(|name| name != "read");
    let agent = bench.agent("s", with(blueprint, vec![read]));
    say(&agent, "go");
    let told = entries(&agent, "user/message");
    let told = ubume_json::stringify(&json!(told));
    let (slow, fast) = (told.find("slow rule"), told.find("fast rule"));
    assert!(slow.is_some() && slow < fast, "{told}");
}

/// Holds up a cancellation until the turn has ended.
struct Slow(Latch);

impl Companion for Slow {
    fn discarded(&self, _: &Arc<Agent>, _: &Message) {
        assert!(self.0.wait_timeout(PATIENCE), "the turn does not end");
    }

    fn turn_ended(&self, _: &Arc<Agent>, _: TurnEnd) {
        self.0.set();
    }
}

#[test]
fn a_turn_that_ends_during_its_cancellation_counts_as_cancelled() {
    let bench = once(&["wait"]);
    let started = Latch::new();
    let go_on = Latch::new();
    let (running, may) = (started.clone(), go_on.clone());
    let wait = tool("wait", false, move |_| {
        running.set();
        assert!(may.wait_timeout(PATIENCE));
        Ok(ToolOutput::text("done"))
    });
    let mut blueprint = with(bench.blueprint(), vec![wait]);
    blueprint.companions.push(Arc::new(Slow(Latch::new())));
    let agent = bench.agent("s", blueprint);
    agent.followup(from_person("go")).unwrap().start();
    assert!(started.wait_timeout(PATIENCE));
    agent.followup(from_person("given up")).unwrap().start();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // Once the inbox is empty the cancellation is on its way.
            while !agent.waiting(Target::NextTurn).is_empty() {
                std::thread::yield_now();
            }
            go_on.set();
        });
        agent.cancel(json!({ "kind": "user" }));
    });
    agent.when_idle();
    let ends = entries(&agent, "turn/end");
    let aborted = json!({ "kind": "aborted", "reason": { "kind": "user" } });
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0]["reason"], aborted);
}

struct Broken(ToolSchema);

impl Tool for Broken {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn timeout(&self) -> Option<Duration> {
        panic!("the wrapper of a tool breaks")
    }

    fn execute(&self, _: &Object, _: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        unreachable!()
    }
}

#[test]
fn a_call_that_breaks_outside_its_tool_does_not_hang_the_turn() {
    let bench = once(&["broken"]);
    let mut blueprint = bench.blueprint();
    let schema = tool("broken", false, |_| unreachable!()).schema;
    blueprint.tools = blueprint.tools.with(Arc::new(Broken(schema)));
    let agent = bench.agent("s", blueprint);
    say(&agent, "go");
    let (_, text, failed) = results(&agent).remove(0);
    assert_eq!(text, "Error: the tool failed unexpectedly");
    assert!(failed);
}

#[test]
fn jobs_that_end_together_wake_a_resting_agent_once() {
    for round in 0..40 {
        let ended = Latch::new();
        let both = ended.clone();
        let bench = Bench::new(move |_, _| {
            assert!(both.wait_timeout(PATIENCE));
            says("noted")
        });
        let agent = bench.agent("s", bench.blueprint());
        let ends = [start_a_job(&bench), start_a_job(&bench)];
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for end in ends {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    end.settle(completed());
                });
            }
        });
        ended.set();
        agent.when_idle();
        assert_eq!(entries(&agent, "turn/end").len(), 1, "round {round}");
        assert!(agent.waiting(Target::NextStep).is_empty());
    }
}

#[test]
fn an_agent_may_write_in_the_folder_of_its_session() {
    let bench = Bench::new(|_, _| says("ok"));
    let other = bench.workspace.join("other");
    std::fs::create_dir(&other).unwrap();
    let other = other.to_string_lossy().into_owned();
    let mut header = bench.header("s");
    header.cwd = Some(other.clone());
    let runtime = &bench.runtime;
    let store = Arc::clone(runtime.store());
    let session = LiveSession::create(store, header, Arc::clone(runtime.clock())).unwrap();
    let agent = runtime.build(Arc::new(session), bench.blueprint(), false);
    let agent = agent.unwrap();
    assert_eq!(agent.context().policy.workspace_root, other);
    assert_eq!(agent.context().cwd, other);
}
