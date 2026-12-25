//! The browser worker against the conversations recorded with the reference's, in
//! `golden/agent/browser_worker.json`. Both have the same stand-in for the browser.

use std::io::{BufRead, BufReader, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use ubume_agent::browser::worker::{Access, Backend, BrowserProcess, MakeBackend, serve};
use ubume_core::CancelToken;
use ubume_core::computer_use::types::ComputerUseRequest;
use ubume_core::provider_runtime::local_harness::runtime::transport::Place;
use ubume_json::{Object, Value, json, stringify};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Conversation {
    name: String,
    steps: Vec<Step>,
    backend: Vec<String>,
}

#[derive(Deserialize)]
struct Step {
    send: Option<Vec<String>>,
    end: Option<String>,
    #[serde(rename = "await")]
    awaited: usize,
    got: Vec<String>,
}

type Notes = Arc<Mutex<Vec<String>>>;

/// What the stand-in does is asked for in a call's arguments.
struct StandIn {
    notes: Notes,
    process: BrowserProcess,
}

impl StandIn {
    fn note(&self, note: String) {
        self.notes.lock().unwrap().push(note);
    }
}

fn wait_for(cancel: &CancelToken) {
    let (sender, receiver) = mpsc::channel();
    cancel.on_cancel(move || {
        let _ = sender.send(());
    });
    let _ = receiver.recv();
}

/// Takes the call's turn, as a backend does before it runs one.
fn enter(place: Place) {
    place.wait();
}

impl Backend for StandIn {
    fn execute(
        &self,
        request: &ComputerUseRequest,
        access: &Access,
        cancel: &CancelToken,
        place: Place,
    ) -> Value {
        enter(place);
        let arguments = &request.arguments;
        if arguments.contains_key("spawn") {
            (self.process)(4321, false);
        }
        if arguments.contains_key("die") {
            (self.process)(4321, true);
        }
        if arguments.contains_key("throw") {
            std::panic::resume_unwind(Box::new("raw"));
        }
        if arguments.contains_key("hang") {
            wait_for(cancel);
            self.note(format!("aborted {}", request.call_id));
            return json!({
                "ok": false,
                "error": { "code": "ABORTED", "message": "Browser action cancelled." },
            });
        }
        json!({
            "ok": true,
            "value": {
                "tool": request.tool.id(),
                "sessionId": request.session_id,
                "callId": request.call_id,
                "networkAccess": access.network,
                "dshHome": access.dsh_home,
            },
        })
    }

    fn approval_state(
        &self,
        session_id: &str,
        arguments: &Object,
        typing: bool,
        cancel: &CancelToken,
        place: Place,
    ) -> Result<Value, String> {
        enter(place);
        if arguments.contains_key("hang") {
            wait_for(cancel);
            self.note("aborted approval".into());
            return Err("raw".into());
        }
        if arguments.contains_key("throw") {
            return Err("raw two".into());
        }
        Ok(json!({
            "description": format!("{session_id} {typing}"),
            "identity": arguments.get("element"),
        }))
    }

    fn close_session(&self, session_id: &str, place: Place) {
        enter(place);
        if session_id == "throw" {
            std::panic::resume_unwind(Box::new("raw close"));
        }
        self.note(format!("close {session_id}"));
    }

    fn shutdown(&self) {
        self.note("shutdown".into());
    }
}

/// The lines that come until there are `count`, then those that follow closely.
fn lines(output: &Receiver<String>, count: usize) -> Vec<String> {
    let mut got = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while got.len() < count {
        let left = deadline.saturating_duration_since(Instant::now());
        match output.recv_timeout(left) {
            Ok(line) => got.push(line),
            Err(_) => break,
        }
    }
    while let Ok(line) = output.recv_timeout(Duration::from_millis(150)) {
        got.push(line);
    }
    got.sort();
    got
}

#[test]
fn answers_as_the_reference_does() {
    let conversations: Vec<Conversation> = load_golden("agent", "browser_worker.json");
    let mut report = Report::default();
    for conversation in conversations {
        let name = &conversation.name;
        let notes = Notes::default();
        let (input, ubume) = std::io::pipe().unwrap();
        let (from_worker, output) = std::io::pipe().unwrap();
        let log = Arc::clone(&notes);
        let make: MakeBackend = Box::new(move |capability, process| {
            let stand_in = StandIn {
                notes: log,
                process,
            };
            stand_in.note(format!("capability {}", stringify(capability)));
            Arc::new(stand_in)
        });
        let worker = thread::spawn(move || serve(input, output, make));
        let (sender, answers) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(from_worker).lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut ubume = Some(ubume);
        for (number, step) in conversation.steps.iter().enumerate() {
            match &mut ubume {
                Some(pipe) if step.end.is_none() => {
                    for line in step.send.iter().flatten() {
                        writeln!(pipe, "{line}").unwrap();
                    }
                }
                // A signal cannot be sent to a part of this process; the end of the input
                // stands for it, and the worker's own tests cover the signals.
                _ => drop(ubume.take()),
            }
            report.check(
                || format!("{name}, step {number}"),
                lines(&answers, step.awaited),
                step.got.clone(),
            );
        }
        drop(ubume);
        assert_eq!(worker.join().unwrap(), ExitCode::SUCCESS, "{name}");
        report.check(
            || format!("{name}: what the backend saw"),
            {
                let mut seen = notes.lock().unwrap().clone();
                seen.sort();
                seen
            },
            conversation
                .backend
                .iter()
                .filter(|line| !line.contains("TimeoutNaN") && !line.contains("Timeout duration"))
                .filter(|line| !line.starts_with('('))
                .cloned()
                .collect(),
        );
    }
    report.finish("browser_worker.json");
}

/// Records the order in which calls enter their session's queue, after making them arrive
/// there in no order of their own.
struct Recording {
    entered: Notes,
    delays: AtomicUsize,
}

impl Recording {
    fn record(&self, entry: String, place: Place) {
        let delay = self.delays.fetch_add(1, Ordering::SeqCst) * 7919 % 5;
        thread::sleep(Duration::from_millis(delay as u64));
        place.wait();
        self.entered.lock().unwrap().push(entry);
        place.release();
    }
}

impl Backend for Recording {
    fn execute(
        &self,
        request: &ComputerUseRequest,
        _: &Access,
        _: &CancelToken,
        place: Place,
    ) -> Value {
        self.record(
            format!("{} {}", request.tool.id(), request.session_id),
            place,
        );
        json!({ "ok": true })
    }

    fn approval_state(
        &self,
        session_id: &str,
        _: &Object,
        _: bool,
        _: &CancelToken,
        place: Place,
    ) -> Result<Value, String> {
        self.record(format!("approval {session_id}"), place);
        Ok(json!({}))
    }

    fn close_session(&self, session_id: &str, place: Place) {
        self.record(format!("close {session_id}"), place);
    }

    fn shutdown(&self) {
        self.entered.lock().unwrap().push("shutdown".into());
    }
}

#[test]
fn calls_enter_their_queue_in_the_order_they_arrive() {
    let mut sent = String::new();
    let mut expected = Vec::new();
    let mut request = |method: &str, params: Value, entry: String| {
        let id = expected.len();
        let message = json!({ "id": id, "method": method, "params": params });
        sent.push_str(&stringify(&message));
        sent.push('\n');
        expected.push(entry);
    };
    let execute = |call: String, tool: &str, session: &str| json!({ "callId": call, "tool": tool, "sessionId": session, "arguments": {} });
    for pair in 0..100 {
        for (half, tool) in ["browser_navigate", "browser_click"]
            .into_iter()
            .enumerate()
        {
            let params = execute(format!("a{pair}-{half}"), tool, &format!("s{pair}"));
            request("browser/execute", params, format!("{tool} s{pair}"));
        }
        request(
            "browser/close-session",
            json!({ "sessionId": format!("s{pair}") }),
            format!("close s{pair}"),
        );
        let params = execute(format!("o{pair}"), "browser_open", &format!("s{pair}"));
        request("browser/execute", params, format!("browser_open s{pair}"));
    }
    request(
        "browser/approval-state",
        json!({ "callId": "p", "sessionId": "s0", "arguments": {} }),
        "approval s0".into(),
    );
    expected.push("shutdown".into());
    sent.push_str("{\"id\":\"end\",\"method\":\"shutdown\"}\n");
    let initialize = "{\"id\":\"i\",\"method\":\"initialize\",\"params\":{}}\n";

    let entered = Notes::default();
    let log = Arc::clone(&entered);
    let make: MakeBackend = Box::new(move |_, _| {
        Arc::new(Recording {
            entered: log,
            delays: AtomicUsize::new(0),
        })
    });
    let input = std::io::Cursor::new(format!("{initialize}{sent}").into_bytes());
    assert_eq!(serve(input, std::io::sink(), make), ExitCode::SUCCESS);
    assert_eq!(expected.len(), 402);
    assert_eq!(*entered.lock().unwrap(), expected);
}
