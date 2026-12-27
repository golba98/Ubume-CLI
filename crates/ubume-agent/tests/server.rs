//! The runtime as its own program, with the test in Ubume's place: who may run a tool, and what
//! is left when the program ends. The messages themselves are compared with the reference in
//! `replay`.

use std::cell::Cell;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ubume_json::{Value, json};
use ubume_testkit::{IsolatedEnv, LoopbackResponse, LoopbackServer};

const PATIENCE: Duration = Duration::from_secs(30);

/// What Ubume says when it is asked `tool/policy` and `approval/request`.
type Answers = fn(&str) -> Value;

struct Served {
    env: IsolatedEnv,
    /// Closed when None.
    input: Option<ChildStdin>,
    child: Child,
    messages: Receiver<Value>,
    answers: Answers,
    /// The methods Ubume was asked, in order.
    asked: Vec<String>,
    model: LoopbackServer,
    /// Makes the model slow.
    slow: Arc<AtomicBool>,
}

/// What the model answers a request with: one call, by its id, or `None` when it is done.
type Script = Box<dyn Fn(&str) -> Option<(String, &'static str, Value)> + Send + Sync>;

/// A model that calls what `script` says; once `slow` is set it takes a second for every
/// answer.
fn model(script: Script, slow: Arc<AtomicBool>) -> LoopbackServer {
    LoopbackServer::start(move |request| {
        if slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
        }
        let (delta, reason) = match script(&request.body_text()) {
            None => (json!({ "content": "done" }), "stop"),
            Some((id, tool, arguments)) => {
                let arguments = ubume_json::stringify(&arguments);
                let function = json!({ "name": tool, "arguments": arguments });
                let call = json!({
                    "index": 0, "id": id, "type": "function", "function": function,
                });
                (json!({ "tool_calls": [call] }), "tool_calls")
            }
        };
        let choice = json!({ "index": 0, "delta": delta, "finish_reason": reason });
        let piece = json!({ "id": "x", "object": "chat.completion.chunk", "choices": [choice] });
        let body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            ubume_json::stringify(&piece)
        );
        LoopbackResponse::status(200)
            .header("content-type", "text/event-stream")
            .body(body)
    })
}

/// A script that makes `calls` one after another.
fn in_turn(calls: Vec<(&'static str, Value)>) -> Script {
    Box::new(move |body| {
        let made = body.matches("\"role\":\"tool\"").count();
        let (tool, arguments) = calls.get(made)?;
        Some((format!("call-{}", made + 1), *tool, arguments.clone()))
    })
}

impl Served {
    /// Starts the runtime, opens the session `s` and has the model call `tool`.
    fn start(tool: &'static str, arguments: Value, answers: Answers) -> Served {
        Served::start_in(IsolatedEnv::new(), "0", tool, arguments, answers)
    }

    /// The same in a prepared `env`; `vision` is `1` for a model that takes pictures.
    fn start_in(
        env: IsolatedEnv,
        vision: &str,
        tool: &'static str,
        arguments: Value,
        answers: Answers,
    ) -> Served {
        let script = in_turn(vec![(tool, arguments)]);
        Served::start_with(env, vision, script, &[], answers)
    }

    /// The same with a model that follows `script`, and an Ubume that can do with
    /// `capabilities`.
    fn start_with(
        env: IsolatedEnv,
        vision: &str,
        script: Script,
        capabilities: &[&str],
        answers: Answers,
    ) -> Served {
        Served::start_window(env, vision, "131072", script, capabilities, answers)
    }

    /// The same with a model whose context holds `window` tokens.
    fn start_window(
        env: IsolatedEnv,
        vision: &str,
        window: &str,
        script: Script,
        capabilities: &[&str],
        answers: Answers,
    ) -> Served {
        let slow = Arc::new(AtomicBool::new(false));
        let model = model(script, Arc::clone(&slow));
        let mut child = Command::new(env!("CARGO_BIN_EXE_ubume-agent"))
            .env_clear()
            .envs(env.vars())
            .envs([
                ("DSH_PERMISSION_MODE", "workspace-write"),
                ("UBUME_DSH_APPROVAL_POLICY", "ask"),
                ("UBUME_DSH_PROTOCOL", "openai-completions"),
                ("UBUME_DSH_API_KEY", "test-key"),
                ("UBUME_DSH_MODEL", "fixture"),
                ("UBUME_DSH_CONTEXT_WINDOW", window),
                ("UBUME_DSH_MAX_TOKENS", "4096"),
                ("UBUME_DSH_STREAMING", "1"),
                ("UBUME_DSH_TOOLS", "1"),
                ("UBUME_DSH_VISION", vision),
            ])
            .env("UBUME_DSH_BASE_URL", format!("{}/v1", model.url()))
            .env("DSH_HOME", env.home().join("dsh"))
            .current_dir(env.project())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = sender.send(ubume_json::parse(&line).unwrap());
            }
        });
        let mut served = Served {
            input: child.stdin.take(),
            child,
            messages,
            answers,
            asked: Vec::new(),
            model,
            slow,
            env,
        };
        let cwd = served.env.project().to_string_lossy().into_owned();
        let mut initialize = json!({ "cwd": cwd, "model": "fixture" });
        if !capabilities.is_empty() {
            initialize["capabilities"] = json!(capabilities);
        }
        served.send(1, "initialize", initialize);
        served.send(2, "session/open", json!({ "sessionId": "s" }));
        let prompt = json!({ "sessionId": "s", "content": "go" });
        served.send(3, "session/prompt", prompt);
        served
    }

    fn write(&mut self, message: &Value) {
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{}", ubume_json::stringify(message)).unwrap();
    }

    fn send(&mut self, id: u64, method: &str, params: Value) {
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.write(&request);
    }

    /// Answers what the runtime asks until `wanted` is found among its messages.
    fn until(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + PATIENCE;
        let mut seen = Vec::new();
        loop {
            // The runtime reports its memory all the time, so there is always a next message.
            let left = end.saturating_duration_since(Instant::now());
            let Ok(message) = self.messages.recv_timeout(left) else {
                panic!("it did not come; what came: {seen:#?}");
            };
            if let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) {
                let answer = (self.answers)(method);
                self.asked.push(method.to_string());
                let answer = json!({ "jsonrpc": "2.0", "id": id.clone(), "result": answer });
                self.write(&answer);
            }
            if wanted(&message) {
                return message;
            }
            if message["method"] != "harness.memory" {
                seen.push(message);
            }
        }
    }

    /// The text of the tool's result, once the turn has ended.
    fn result(&mut self) -> String {
        let is = |message: &Value, kind: &str| message["params"]["event"]["type"] == kind;
        let result = self.until(|message| is(message, "tool/result"));
        self.until(|message| is(message, "turn/end"));
        ubume_json::stringify(&result["params"]["event"])
    }

    #[cfg(unix)]
    fn exit_code(&mut self) -> Option<i32> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(started.elapsed() < PATIENCE, "the runtime does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn made(&self) -> PathBuf {
        self.env.project().join("made.txt")
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_a_file(answers: Answers) -> (Served, String) {
    let arguments = json!({ "file_path": "made.txt", "content": "x" });
    let mut served = Served::start("write", arguments, answers);
    let result = served.result();
    (served, result)
}

#[test]
fn a_tool_runs_only_when_ubume_allows_it() {
    let (served, _) = write_a_file(|_| json!({ "kind": "allow" }));
    assert!(served.made().exists());
    assert_eq!(served.asked, ["tool/policy"]);
    let refusals: [(Answers, &str); 4] = [
        (
            |_| json!({ "kind": "deny", "reason": "Not now." }),
            "Not now.",
        ),
        (
            |_| json!({ "kind": "deny" }),
            "Ubume denied this tool call.",
        ),
        (
            |_| json!({ "kind": "something" }),
            "Ubume denied this tool call.",
        ),
        (
            |_| json!(true),
            "Ubume returned an invalid tool-policy decision.",
        ),
    ];
    for (answers, reason) in refusals {
        let (served, result) = write_a_file(answers);
        assert!(result.contains(reason), "{result}");
        assert!(!served.made().exists(), "{reason}");
        assert_eq!(served.asked, ["tool/policy"]);
    }
}

#[test]
fn a_tool_that_needs_approval_runs_only_with_it() {
    fn asks(method: &str, outcome: Value) -> Value {
        match method {
            "tool/policy" => json!({ "kind": "ask", "reason": "It writes." }),
            _ => outcome,
        }
    }
    let cases: [(Answers, bool); 6] = [
        (|m| asks(m, json!({ "outcome": "allowed-once" })), true),
        (|m| asks(m, json!({ "outcome": "rejected" })), false),
        (|m| asks(m, json!({ "outcome": "cancelled" })), false),
        (|m| asks(m, json!({ "outcome": "allowed-always" })), false),
        (|m| asks(m, json!({})), false),
        (|m| asks(m, json!("allowed-once")), false),
    ];
    for (index, (answers, runs)) in cases.into_iter().enumerate() {
        let (served, result) = write_a_file(answers);
        assert_eq!(served.made().exists(), runs, "case {index}: {result}");
        assert_eq!(served.asked, ["tool/policy", "approval/request"]);
    }
}

/// A runtime with a job in the background that would go on for minutes, and the file it adds
/// to as long as it lives. The number of its process says nothing: a sandbox has its own.
#[cfg(unix)]
fn with_a_job() -> (Served, std::path::PathBuf) {
    let arguments = json!({
        "command": "while :; do echo >> alive; sleep 0.05; done",
        "description": "Wait",
        "run_in_background": true,
    });
    let mut served = Served::start("bash", arguments, |_| json!({ "kind": "allow" }));
    served.result();
    let file = served.env.project().join("alive");
    let started = Instant::now();
    while !lives(&file) {
        assert!(started.elapsed() < PATIENCE, "the job does not start");
    }
    (served, file)
}

/// Whether the job still adds to its file.
#[cfg(unix)]
fn lives(file: &std::path::Path) -> bool {
    let size = || std::fs::metadata(file).map_or(0, |found| found.len());
    let before = size();
    std::thread::sleep(Duration::from_millis(600));
    size() > before
}

#[cfg(unix)]
fn signal(name: &str, pid: &str) -> bool {
    let kill = Command::new("/bin/kill")
        .args([name, pid])
        .stderr(Stdio::null())
        .status();
    kill.unwrap().success()
}

#[cfg(unix)]
#[test]
fn a_signal_ends_the_jobs_and_saves_the_session() {
    for (name, code) in [("-TERM", 0), ("-INT", 130)] {
        let (mut served, job) = with_a_job();
        assert!(signal(name, &served.child.id().to_string()));
        assert_eq!(served.exit_code(), Some(code));
        assert!(!lives(&job), "the job goes on after {name}");
        // Another runtime finds the whole turn.
        let sessions = served.env.home().join("dsh");
        let host = ubume_core::Host::current();
        let store = ubume_agent::session::JsonlStore::new(&host, sessions.to_str().unwrap());
        let stored = ubume_agent::session::SessionStore::load(&store, "s").unwrap();
        let ends = stored
            .events
            .iter()
            .filter(|event| event.kind == "turn/end");
        assert_eq!(ends.count(), 1);
    }
}

#[cfg(unix)]
#[test]
fn it_ends_only_when_its_jobs_have_ended() {
    // Ubume asks for the end and is gone before it has the answer.
    let (mut served, job) = with_a_job();
    served.send(4, "shutdown", json!({}));
    served.input = None;
    assert_eq!(served.exit_code(), Some(0));
    assert!(!lives(&job), "the job goes on");
}

#[test]
fn a_cancellation_right_after_a_prompt_cancels_it() {
    let arguments = json!({ "file_path": "made.txt", "content": "x" });
    let mut served = Served::start("write", arguments, |_| json!({ "kind": "allow" }));
    served.result();
    // From here on an answer takes so long that a turn that completes was not cancelled, and
    // not just done before this test came to cancel it.
    served.slow.store(true, Ordering::SeqCst);
    let reason = |message: &Value| message["params"]["event"]["data"]["reason"].clone();
    for round in 0..100 {
        let id = 10 + 3 * round;
        let prompt = json!({ "sessionId": "s", "content": "go on" });
        served.send(id, "session/prompt", prompt);
        served.send(id + 1, "session/cancel", json!({ "sessionId": "s" }));
        // Whatever the prompt started would show by the time a later request is answered.
        served.send(id + 2, "session/flush", json!({ "sessionId": "s" }));
        let running = Cell::new(false);
        let seen = |message: &Value| {
            assert_ne!(
                reason(message),
                json!({ "kind": "completed" }),
                "round {round}"
            );
            if message["method"] == "session.status" {
                running.set(message["params"]["status"] == "running");
            }
        };
        let mut left = vec![id, id + 1, id + 2];
        while !left.is_empty() {
            let answered = served.until(|message| {
                seen(message);
                message["method"].is_null() && left.iter().any(|id| message["id"] == *id)
            });
            if answered["id"] == id + 1 {
                assert_eq!(answered["result"], json!({ "cancelled": true }));
            }
            left.retain(|id| answered["id"] != *id);
        }
        assert!(!running.get(), "round {round}: the turn goes on");
    }
}

/// A picture of one pixel.
const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

#[test]
fn a_picture_that_is_read_reaches_a_model_that_sees() {
    for (vision, sees) in [("1", true), ("0", false)] {
        let env = IsolatedEnv::new();
        let data = STANDARD.decode(PIXEL).unwrap();
        std::fs::write(env.project().join("pixel.png"), data).unwrap();
        let arguments = json!({ "file_path": "pixel.png" });
        let allow: Answers = |_| json!({ "kind": "allow" });
        let mut served = Served::start_in(env, vision, "read_image", arguments, allow);
        let result = served.result();
        let requests = served.model.requests();
        let last = requests.last().unwrap().body_text();
        assert_eq!(last.contains(PIXEL), sees, "{result}");
        let store = served.env.home().join("dsh/attachments/v1/objects");
        assert_eq!(store.exists(), sees, "{result}");
    }
}

/// The `tool/call` and `tool/result` events of a turn in `env` that makes `calls`.
fn events_of(
    env: IsolatedEnv,
    capabilities: &[&str],
    calls: Vec<(&'static str, Value)>,
) -> (Served, Vec<Value>) {
    let allow: Answers = |_| json!({ "kind": "allow" });
    let mut served = Served::start_with(env, "0", in_turn(calls), capabilities, allow);
    let mut events = Vec::new();
    loop {
        let message = served.until(|message| message["method"] == "session.event");
        let event = message["params"]["event"].clone();
        match event["type"].as_str() {
            Some("tool/call" | "tool/result") => events.push(event),
            Some("turn/end") => return (served, events),
            _ => {}
        }
    }
}

/// The details sent with call `number` and with its result.
fn details(events: &[Value], number: usize) -> (&Value, &Value) {
    let data = |kind: &str| {
        let mut of_kind = events.iter().filter(|event| event["type"] == kind);
        &of_kind.nth(number).unwrap()["data"]["details"]
    };
    (data("tool/call"), data("tool/result"))
}

fn calls_of_every_sort(project: &str) -> Vec<(&'static str, Value)> {
    let bash = |command: &str| json!({ "command": command, "description": "Run it" });
    vec![
        ("bash", bash("echo '[exit code: 9]'; echo oops >&2; exit 3")),
        ("bash", bash("seq 1 1000; exit 1")),
        (
            "write",
            json!({ "file_path": "made.txt", "content": "one\ntwo\n" }),
        ),
        (
            "edit",
            json!({ "file_path": "made.txt", "old_string": "two", "new_string": "2" }),
        ),
        ("grep", json!({ "pattern": "one" })),
        ("read", json!({ "file_path": "made.txt" })),
        (
            "str_replace_editor",
            json!({
                "command": "str_replace", "path": format!("{project}/made.txt"),
                "old_str": "one", "new_str": "1\nand a half",
            }),
        ),
    ]
}

#[cfg(unix)]
#[test]
fn a_call_and_its_result_say_what_their_row_shows() {
    let env = IsolatedEnv::new();
    let calls = calls_of_every_sort(&env.project().to_string_lossy());
    let (_served, events) = events_of(env, &["tool-details"], calls);

    let (call, result) = details(&events, 0);
    assert_eq!(call, &json!({ "kind": "command" }));
    // What the command prints about its ending is not how it ended, and a short result is sent
    // whole, so it has no tail.
    assert_eq!(result, &json!({ "exitCode": 3 }));

    let (_, result) = details(&events, 1);
    assert_eq!(result["exitCode"], 1);
    assert_eq!(
        result["outputTail"],
        "993\n994\n995\n996\n997\n998\n999\n1000"
    );

    let (call, result) = details(&events, 2);
    assert_eq!(call, &json!({ "kind": "write", "target": "made.txt" }));
    let change = &result["changes"][0];
    assert_eq!(change["kind"], "create");
    assert_eq!(
        (&change["added"], &change["removed"]),
        (&json!(2), &json!(0))
    );

    let (call, result) = details(&events, 3);
    assert_eq!(call, &json!({ "kind": "edit", "target": "made.txt" }));
    let change = &result["changes"][0];
    assert_eq!(
        (&change["added"], &change["removed"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        change["lines"],
        json!([
            { "kind": "context", "number": 1, "text": "one" },
            { "kind": "removed", "number": 2, "text": "two" },
            { "kind": "added", "number": 2, "text": "2" },
        ])
    );

    let (call, _) = details(&events, 4);
    assert_eq!(call, &json!({ "kind": "search", "target": "one" }));
    let (call, _) = details(&events, 5);
    assert_eq!(call, &json!({ "kind": "read", "target": "made.txt" }));

    let (call, result) = details(&events, 6);
    assert_eq!(call["kind"], "edit");
    let change = &result["changes"][0];
    assert_eq!(
        (&change["added"], &change["removed"]),
        (&json!(2), &json!(1))
    );
}

#[cfg(unix)]
#[test]
fn an_ubume_that_does_not_ask_for_details_gets_and_keeps_none() {
    for capabilities in [&[][..], &["something-else"]] {
        let calls = calls_of_every_sort("/nowhere");
        let (served, events) = events_of(IsolatedEnv::new(), capabilities, calls);
        assert_eq!(events.len(), 14, "{events:#?}");
        let sent = events.iter().map(ubume_json::stringify);
        assert!(sent.into_iter().all(|event| !event.contains("\"details\"")));
        let host = ubume_core::Host::current();
        let sessions = served.env.home().join("dsh");
        let store = ubume_agent::session::JsonlStore::new(&host, sessions.to_str().unwrap());
        let mut served = served;
        served.send(4, "session/flush", json!({ "sessionId": "s" }));
        served.until(|message| message["id"] == 4);
        let stored = ubume_agent::session::SessionStore::load(&store, "s").unwrap();
        assert!(
            stored
                .events
                .iter()
                .all(|event| event.data.get("details").is_none())
        );
    }
}

/// Whether each result among `events` is told as a failure.
fn told_as_failed(events: &[Value]) -> Vec<bool> {
    let results = events.iter().filter(|event| event["type"] == "tool/result");
    results
        .map(|event| !event["data"]["error"].is_null())
        .collect()
}

#[test]
fn every_failure_is_told_to_an_ubume_that_draws_the_rows() {
    let calls = || {
        let edit = json!({ "file_path": "made.txt", "old_string": "a", "new_string": "a" });
        vec![
            // This error has a code, the next two have none.
            ("read", json!({ "file_path": "missing.txt" })),
            ("edit", edit),
            ("job_output", json!({ "job_id": "none" })),
            ("glob", json!({ "pattern": "*.none" })),
        ]
    };
    let (_served, events) = events_of(IsolatedEnv::new(), &["tool-details"], calls());
    assert_eq!(told_as_failed(&events), [true, true, true, false]);
    // As the reference tells it.
    let (_served, events) = events_of(IsolatedEnv::new(), &[], calls());
    assert_eq!(told_as_failed(&events), [true, false, false, false]);
}

#[test]
fn a_refused_call_is_told_as_one_that_did_not_work() {
    let deny: Answers = |_| json!({ "kind": "deny", "reason": "Not now." });
    let write = json!({ "file_path": "made.txt", "content": "x" });
    let script = in_turn(vec![("write", write)]);
    let env = IsolatedEnv::new();
    let mut served = Served::start_with(env, "0", script, &["tool-details"], deny);
    let result = served.until(|message| message["params"]["event"]["type"] == "tool/result");
    let event = result["params"]["event"].clone();
    assert_eq!(told_as_failed(std::slice::from_ref(&event)), [true]);
    assert!(event["data"]["message"].to_string().contains("Not now."));
}

#[test]
fn the_calls_of_a_subagent_have_details_too() {
    for background in [true, false] {
        subagent_call_has_details(background);
    }
}

fn subagent_call_has_details(background: bool) {
    let script: Script = Box::new(move |body| {
        let made = body.contains("\"role\":\"tool\"");
        // Only a child is told that it is one.
        let child = body.contains("You are a delegated subagent");
        match (child, made) {
            (_, true) => None,
            (true, false) => Some(("child-call".into(), "glob", json!({ "pattern": "*.none" }))),
            (false, false) => Some((
                "parent-call".into(),
                "subagent",
                json!({
                    "description": "Look around",
                    "prompt": "the child task",
                    "run_in_background": background,
                }),
            )),
        }
    });
    let allow: Answers = |_| json!({ "kind": "allow" });
    let env = IsolatedEnv::new();
    let mut served = Served::start_with(env, "0", script, &["tool-details"], allow);
    let call = |id: &'static str| {
        move |message: &Value| {
            let event = &message["params"]["event"];
            event["type"] == "tool/call" && event["data"]["callId"] == id
        }
    };
    let parent = served.until(call("parent-call"));
    assert_eq!(
        parent["params"]["event"]["data"]["details"],
        json!({ "kind": "agent", "target": "Look around" })
    );
    assert_eq!(parent["params"]["childSessionId"], Value::Null);
    let child = served.until(call("child-call"));
    let session = child["params"]["childSessionId"].clone();
    assert!(session.is_string(), "{child}");
    let asked = served.until(|message| {
        message["method"] == "tool/policy" && message["params"]["callId"] == "child-call"
    });
    assert_eq!(asked["params"]["childSessionId"], session);
    assert_eq!(
        child["params"]["event"]["data"]["details"],
        json!({ "kind": "list", "target": "*.none" }),
        "in the background: {background}"
    );
}

/// A result that is shortened for the model later is sent again, which Ubume would draw as a
/// call of its own: the reference does send it, so only an Ubume that asks for details is spared.
#[test]
fn a_result_shortened_for_the_model_is_not_sent_to_ubume_again() {
    for (capabilities, sent) in [(&["tool-details"][..], 2), (&[][..], 4)] {
        let env = IsolatedEnv::new();
        let long = format!("{}\n", "x".repeat(99)).repeat(400);
        std::fs::write(env.project().join("long.txt"), long).unwrap();
        let read = ("read", json!({ "file_path": "long.txt" }));
        let allow: Answers = |_| json!({ "kind": "allow" });
        let script = in_turn(vec![read.clone(), read]);
        let mut served = Served::start_window(env, "0", "24000", script, capabilities, allow);
        let mut results = 0;
        loop {
            let message = served.until(|message| message["method"] == "session.event");
            match message["params"]["event"]["type"].as_str() {
                Some("tool/result") => results += 1,
                Some("turn/end") => break,
                _ => {}
            }
        }
        let requests = served.model.requests();
        let last = requests.last().unwrap().body_text();
        assert!(
            last.contains("tool result middle pruned"),
            "nothing was shortened"
        );
        assert_eq!(results, sent, "{capabilities:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_command_that_was_stopped_says_why_instead_of_an_exit_code() {
    let bash = |command: &str| {
        let arguments = json!({ "command": command, "description": "Run it", "timeoutMs": 700 });
        ("bash", arguments)
    };
    let calls = vec![
        // It ends with 0 all the same.
        bash("seq 1 1000; trap 'exit 0' TERM; sleep 20"),
        bash("seq 1 1000; kill -9 $$"),
    ];
    let (_served, events) = events_of(IsolatedEnv::new(), &["tool-details"], calls);
    let notes = ["[timed out after 700ms]", "[killed by signal: SIGKILL]"];
    for (number, note) in notes.into_iter().enumerate() {
        let (_, result) = details(&events, number);
        assert_eq!(result["exitCode"], Value::Null, "{result}");
        let tail = result["outputTail"].as_str().unwrap();
        // The shell may add a line of its own before the note.
        assert!(tail.contains("1000\n") && tail.ends_with(note), "{tail}");
    }
}

#[test]
fn a_write_over_a_file_too_large_to_compare_has_no_lines_and_no_counts() {
    let env = IsolatedEnv::new();
    let large = format!("{}\n", "x".repeat(1023)).repeat(10 * 1024);
    std::fs::write(env.project().join("large.txt"), large).unwrap();
    let calls = vec![
        ("read", json!({ "file_path": "large.txt", "limit": 1 })),
        (
            "write",
            json!({ "file_path": "large.txt", "content": "small\n" }),
        ),
    ];
    let (_served, events) = events_of(env, &["tool-details"], calls);
    let (_, result) = details(&events, 1);
    assert_eq!(
        result["changes"],
        json!([{ "path": "large.txt", "kind": "edit" }])
    );
}
