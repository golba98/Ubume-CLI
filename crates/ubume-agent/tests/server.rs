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

/// A model that calls `tool` once and then says that it is done; once `slow` is set it takes a
/// second for every answer.
fn model(tool: &'static str, arguments: Value, slow: Arc<AtomicBool>) -> LoopbackServer {
    let arguments = ubume_json::stringify(&arguments);
    LoopbackServer::start(move |request| {
        if slow.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
        }
        let (delta, reason) = if request.body_text().contains("\"role\":\"tool\"") {
            (json!({ "content": "done" }), "stop")
        } else {
            let function = json!({ "name": tool, "arguments": arguments.as_str() });
            let call = json!({
                "index": 0, "id": "call-1", "type": "function", "function": function,
            });
            (json!({ "tool_calls": [call] }), "tool_calls")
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
        let slow = Arc::new(AtomicBool::new(false));
        let model = model(tool, arguments, Arc::clone(&slow));
        let mut child = Command::new(env!("CARGO_BIN_EXE_ubume-agent"))
            .env_clear()
            .envs(env.vars())
            .envs([
                ("DSH_PERMISSION_MODE", "workspace-write"),
                ("UBUME_DSH_APPROVAL_POLICY", "ask"),
                ("UBUME_DSH_PROTOCOL", "openai-completions"),
                ("UBUME_DSH_API_KEY", "test-key"),
                ("UBUME_DSH_MODEL", "fixture"),
                ("UBUME_DSH_CONTEXT_WINDOW", "131072"),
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
        served.send(1, "initialize", json!({ "cwd": cwd, "model": "fixture" }));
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
