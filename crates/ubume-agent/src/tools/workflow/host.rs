//! The runtime's side of a run: it starts the engine's process, gives the script its children and
//! ends everything. The messages are those of [`super::engine`].
//!
//! Nothing the engine sends is trusted: a line has a length limit, and whatever the engine of this
//! program would not send ends the run. One line is read at a time, the next when it has been
//! dealt with. Every wait for the engine has an end: its process is killed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ubume_core::process::start;
use ubume_core::{CancelToken, Host, Platform};
use ubume_json::{Value, json, stringify};

use super::engine::{
    AgentRequest, ENGINE_ARGUMENT, Limits, Member, Report, Script, Stop, Workflow,
};
use super::sys;
use crate::message::ContentBlock;
use crate::runtime::child::{ChildResult, StopReason};

/// The longest line taken from the engine. The longest a script has a use for carries the prompt
/// of one `agent()` call, escaped twice; this takes over 100 MiB of ordinary text, far more than
/// any model reads, and at least 50 MiB of text that is nothing but line breaks.
const MAX_LINE: usize = 256 << 20;

/// What the engine gets beyond its own limit for the part before the script first waits, so that
/// its own report of it comes first where it can.
const MARGIN: Duration = Duration::from_millis(500);

const CANCEL_REASON: &str = "workflow signal aborted";

/// What the engine's process is started from.
#[derive(Debug, Clone)]
pub struct EngineProgram {
    /// The absolute path of this program.
    pub path: String,
    /// All it gets of the environment: the time zone, for the dates of a script, and what a
    /// process needs to start on Windows.
    pub env: Vec<(String, String)>,
}

impl EngineProgram {
    pub fn new(host: &Host, path: &str) -> EngineProgram {
        let names: &[&str] = match host.platform {
            Platform::Win32 => &["TZ", "SystemRoot"],
            _ => &["TZ"],
        };
        let known = |name: &&str| Some((name.to_string(), host.env.get(name)?.to_string()));
        EngineProgram {
            path: path.to_string(),
            env: names.iter().filter_map(known).collect(),
        }
    }
}

enum Event {
    /// A line of the engine, or why there will be no further one.
    Line(Result<Vec<u8>, String>),
    Cancelled,
    /// A child has ended; None when waiting for it broke.
    Settled(u64, Option<ChildResult>),
}

/// The engine's process. It is ended when this is dropped.
struct Engine {
    child: Child,
    /// Lines for it, written by a thread of their own: a process that does not read them stops
    /// that thread only, until it is killed.
    input: Sender<String>,
    /// Lets the next line of it be read.
    next: Sender<()>,
    /// How it ended, once it has been waited for. Its number is not used after that.
    ended: Option<String>,
}

impl Engine {
    fn start(program: &EngineProgram, events: Sender<Event>) -> Result<Engine, String> {
        let mut command = Command::new(&program.path);
        command.arg(ENGINE_ARGUMENT).env_clear();
        command.envs(program.env.iter().map(|(name, value)| (name, value)));
        if let Some(folder) = Path::new(&program.path).parent() {
            command.current_dir(folder);
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        sys::isolate(&mut command);
        let mut child = start::spawn(&mut command).map_err(|error| error.to_string())?;
        let (input, lines) = mpsc::channel::<String>();
        let (next, go) = mpsc::channel::<()>();
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        // Dropped on a failure below, which ends the process.
        let engine = Engine {
            child,
            input,
            next,
            ended: None,
        };
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            return Err("its pipes are missing".to_string());
        };
        // Neither thread is joined: nothing here waits for a pipe.
        let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| {
            let builder = thread::Builder::new().name(name.to_string());
            builder.spawn(run).map_err(|error| error.to_string())
        };
        spawn("workflow input", Box::new(move || write(stdin, &lines)))?;
        spawn(
            "workflow output",
            Box::new(move || read(stdout, &events, &go)),
        )?;
        Ok(engine)
    }

    fn send(&self, message: &Value) {
        let _ = self.input.send(stringify(message));
    }

    /// Ends the process and says how it ended.
    fn stop(&mut self) -> String {
        if let Some(ended) = &self.ended {
            return ended.clone();
        }
        // One that has ended by itself keeps its number until it is waited for.
        sys::kill(&mut self.child);
        let status = self.child.wait();
        let ended = status.map_or_else(|error| error.to_string(), |status| status.to_string());
        self.ended.insert(ended).clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn write(mut stdin: ChildStdin, lines: &Receiver<String>) {
    for mut line in lines {
        line.push('\n');
        if stdin.write_all(line.as_bytes()).is_err() {
            break;
        }
    }
}

fn read(stdout: ChildStdout, events: &Sender<Event>, go: &Receiver<()>) {
    let mut stdout = BufReader::new(stdout);
    loop {
        let line = read_line(&mut stdout, MAX_LINE);
        let last = line.is_err();
        if events.send(Event::Line(line)).is_err() || last || go.recv().is_err() {
            break;
        }
    }
}

/// The next line of `input`, without its end, when it is no longer than `limit`.
fn read_line(input: &mut impl BufRead, limit: usize) -> Result<Vec<u8>, String> {
    let mut line = Vec::new();
    loop {
        let piece = input.fill_buf().map_err(|error| error.to_string())?;
        if piece.is_empty() {
            return Err("the engine process ended before the run did".to_string());
        }
        let end = piece.iter().position(|byte| *byte == b'\n');
        let taken = end.unwrap_or(piece.len());
        if line.len() + taken > limit {
            return Err(format!("a message of the engine is over {limit} bytes"));
        }
        line.extend_from_slice(&piece[..taken]);
        input.consume(taken + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(line);
        }
    }
}

fn message(line: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(line).ok();
    let value = text.and_then(|text| ubume_json::parse(text).ok());
    value.ok_or_else(|| "the engine sent a message that is not JSON".to_string())
}

fn check_message(name: &str, body: &str) -> Value {
    json!({ "type": "check", "name": name, "body": body })
}

/// Fails when `body` is not the body of a script, with what the model is told. Nothing of it is
/// run.
pub fn check_parses(program: &EngineProgram, body: &str, name: &str) -> Result<(), String> {
    let failure = |error: &str| format!("workflow script does not parse: {error}");
    if body.contains('\0') {
        return Err(failure("SyntaxError: the script contains a NUL character"));
    }
    let broken = |error: String| format!("workflow worker failed: {error}");
    let (events, received) = mpsc::channel();
    let engine = Engine::start(program, events).map_err(broken)?;
    engine.send(&check_message(name, body));
    let answer = match received.recv_timeout(Limits::default().sync + MARGIN) {
        Ok(Event::Line(line)) => line.and_then(|line| message(&line)),
        _ => Err("the engine did not answer".to_string()),
    };
    let answer = answer.map_err(broken)?;
    if answer["type"] != "checked" {
        return Err(broken("the engine did not answer the check".to_string()));
    }
    match answer["error"].as_str() {
        Some(error) => Err(failure(error)),
        None => Ok(()),
    }
}

fn failed(error: String, agents_started: u64) -> Report {
    Report {
        value: Value::Null,
        stop: Stop::Error,
        error: Some(error),
        agents_started,
    }
}

fn cancelled(reason: &str, agents_started: u64) -> Report {
    Report {
        value: Value::Null,
        stop: Stop::Cancelled,
        error: Some(format!("workflow run cancelled: {reason}")),
        agents_started,
    }
}

/// Runs `script` and returns when it has ended and no child of it is left. Once cancelled, it
/// waits for the script and the children no longer than `grace`. Everything of `workflow` is
/// called on the calling thread.
pub fn run(
    program: &EngineProgram,
    script: &Script<'_>,
    limits: &Limits,
    cancel: &CancelToken,
    workflow: &mut dyn Workflow,
) -> Report {
    if cancel.is_cancelled() {
        return cancelled("workflow start signal already aborted", 0);
    }
    let broken = |error: String| failed(format!("workflow worker failed: {error}"), 0);
    let (sender, events) = mpsc::channel();
    let engine = match Engine::start(program, sender.clone()) {
        Ok(engine) => engine,
        Err(error) => return broken(error),
    };
    engine.send(&check_message(script.name, script.body));
    engine.send(&json!({
        "type": "start",
        "args": script.args.map(stringify),
        "limits": {
            "concurrent": limits.concurrent,
            "total": limits.total,
            "items": limits.items,
            "sync": limits.sync.as_millis() as u64,
            "grace": limits.grace.as_millis() as u64,
            "memory": limits.memory,
        },
    }));
    // Stops every child of the run.
    let children = CancelToken::new();
    let grace_over = Arc::new(Mutex::new(None));
    let callback = {
        let (sender, input) = (sender.clone(), engine.input.clone());
        let (children, over, grace) = (children.clone(), Arc::clone(&grace_over), limits.grace);
        cancel.on_cancel(move || {
            let deadline = Instant::now().checked_add(grace);
            *over.lock().unwrap_or_else(PoisonError::into_inner) = deadline;
            // Ahead of anything said about a child that this stops.
            let _ = input.send(stringify(&json!({ "type": "cancel" })));
            children.cancel();
            let _ = sender.send(Event::Cancelled);
        })
    };
    let mut run = Run {
        limits,
        engine,
        children,
        sender,
        events,
        grace_over,
        first_part: Instant::now().checked_add(limits.sync + MARGIN),
        checked: false,
        waiting: false,
        seen: BTreeSet::new(),
        late: 0,
        running: BTreeMap::new(),
        waiters: 0,
    };
    let report = run.serve(workflow);
    let report = if cancel.is_cancelled() {
        cancelled(CANCEL_REASON, report.agents_started)
    } else {
        report
    };
    run.end(workflow);
    cancel.remove(callback);
    report
}

struct Run<'r> {
    limits: &'r Limits,
    engine: Engine,
    children: CancelToken,
    sender: Sender<Event>,
    events: Receiver<Event>,
    /// Set when the run is cancelled: when the script has had its grace.
    grace_over: Arc<Mutex<Option<Instant>>>,
    /// When the part before the script first waits must be over. None once it is.
    first_part: Option<Instant>,
    checked: bool,
    waiting: bool,
    /// The `agent()` calls the engine has asked a child for.
    seen: BTreeSet<u64>,
    /// How many of them came after the script had ended.
    late: usize,
    /// The calls with a child at work, with whether a structured result is wanted.
    running: BTreeMap<u64, bool>,
    /// The threads that have not reported.
    waiters: usize,
}

impl Run<'_> {
    fn started(&self) -> u64 {
        self.seen.last().copied().unwrap_or(0)
    }

    fn grace_over(&self) -> Option<Instant> {
        *self
            .grace_over
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves the engine until the script has ended, one way or another.
    fn serve(&mut self, workflow: &mut dyn Workflow) -> Report {
        loop {
            let grace = self.grace_over();
            let deadline = self.first_part.into_iter().chain(grace).min();
            let now = Instant::now();
            if deadline.is_some_and(|deadline| now >= deadline) {
                if grace.is_some_and(|grace| now >= grace) {
                    return cancelled(CANCEL_REASON, self.started());
                }
                let limit = self.limits.sync.as_millis();
                let error = format!("Error: Script execution timed out after {limit}ms");
                return failed(error, self.started());
            }
            let event = match deadline {
                Some(deadline) => self.events.recv_timeout(deadline - now),
                None => self
                    .events
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
            };
            let outcome = match event {
                Ok(Event::Line(line)) => {
                    let ended = line.is_err();
                    let outcome = line.and_then(|line| self.heard(&line, workflow));
                    let _ = self.engine.next.send(());
                    outcome.map_err(|error| {
                        // How it ended says more than that it did.
                        let how = ended.then(|| format!(" ({})", self.engine.stop()));
                        format!("{error}{}", how.unwrap_or_default())
                    })
                }
                Ok(Event::Cancelled) => {
                    for seq in std::mem::take(&mut self.running).into_keys() {
                        workflow.agent_end(seq, "cancelled");
                    }
                    Ok(None)
                }
                Ok(Event::Settled(seq, result)) => {
                    self.settled(seq, result, workflow);
                    Ok(None)
                }
                Err(RecvTimeoutError::Timeout) => Ok(None),
                Err(RecvTimeoutError::Disconnected) => Err("the run lost its engine".to_string()),
            };
            match outcome {
                Ok(Some(report)) => return report,
                Ok(None) => {}
                Err(error) => {
                    let error = format!("workflow worker failed: {error}");
                    return failed(error, self.started());
                }
            }
        }
    }

    /// What one line of the engine asks for; the report once it says the script has ended.
    fn heard(
        &mut self,
        line: &[u8],
        workflow: &mut dyn Workflow,
    ) -> Result<Option<Report>, String> {
        let message = message(line)?;
        let kind = message["type"].as_str().unwrap_or_default();
        let text = |key: &str| {
            let text = message[key].as_str();
            text.ok_or_else(|| format!("the engine sent a {kind} message without its {key}"))
        };
        match kind {
            "checked" if !self.checked => {
                self.checked = true;
                if !self.waiting {
                    self.first_part = Instant::now().checked_add(self.limits.sync + MARGIN);
                }
            }
            "waiting" if self.checked && !self.waiting => {
                self.waiting = true;
                self.first_part = None;
            }
            "phase" if self.checked => workflow.phase(text("title")?),
            "log" if self.checked => workflow.log(text("message")?),
            "agent" if self.checked => self.agent(&message, workflow)?,
            "done" if self.checked => return self.done(&message).map(Some),
            _ => return Err("the engine sent a message out of turn".to_string()),
        }
        Ok(None)
    }

    fn done(&self, message: &Value) -> Result<Report, String> {
        let unreadable = || "the engine's report cannot be read".to_string();
        let agents = message["agents"].as_u64().ok_or_else(unreadable)?;
        if agents > self.limits.total {
            return Err("the engine reports more agents than the run may have".to_string());
        }
        match message["stop"].as_str() {
            Some("completed") => {
                let value = message["value"].as_str().ok_or_else(unreadable)?;
                Ok(match ubume_json::parse(value) {
                    Ok(value) => Report {
                        value,
                        stop: Stop::Completed,
                        error: None,
                        agents_started: agents,
                    },
                    Err(error) => failed(
                        format!(
                            "WorkflowError: the workflow's return value cannot be held — {error}"
                        ),
                        agents,
                    ),
                })
            }
            Some("error") => {
                let error = message["error"].as_str().ok_or_else(unreadable)?;
                Ok(failed(error.to_string(), agents))
            }
            Some("cancelled") if self.children.is_cancelled() => {
                Ok(cancelled(CANCEL_REASON, agents))
            }
            _ => Err(unreadable()),
        }
    }

    /// Starts the child a call asks for.
    fn agent(&mut self, message: &Value, workflow: &mut dyn Workflow) -> Result<(), String> {
        let unreadable = || "the engine asked for a child it does not describe".to_string();
        let seq = message["seq"].as_u64().ok_or_else(unreadable)?;
        if seq == 0 || seq > self.limits.total || !self.seen.insert(seq) {
            return Err(format!(
                "the engine asked for agent {seq}, which it may not"
            ));
        }
        let request = message["request"].as_str().ok_or_else(unreadable)?;
        let request = ubume_json::parse(request)
            .map_err(|error| format!("an agent() request cannot be read: {error}"))?;
        let text = |key: &str| request[key].as_str().map(str::to_string);
        let asked = AgentRequest {
            prompt: text("prompt").ok_or_else(unreadable)?,
            schema: request["schema"].as_object().cloned(),
            provider: text("provider"),
            model: text("model"),
        };
        let late = message["late"].as_bool().ok_or_else(unreadable)?;
        if self.running.len() + self.late >= self.limits.concurrent {
            return Err("the engine asked for more children at once than allowed".to_string());
        }
        if late {
            // The harness has asked for these already when the script ends, and then refuses
            // them: they are asked for with a token that is cancelled.
            self.late += 1;
            self.children.cancel();
            drop(workflow.start_child(asked, self.children.clone()));
            return Ok(());
        }
        if self.children.is_cancelled() {
            return Ok(());
        }
        let wants_structured = asked.schema.is_some();
        let child = match workflow.start_child(asked, self.children.clone()) {
            Ok(child) => child,
            Err(error) => {
                self.refuse(seq, &error);
                return Ok(());
            }
        };
        let member = Member {
            seq,
            label: text("label").unwrap_or_default(),
            phase: text("phase"),
            child_id: child.id,
        };
        workflow.agent_start(&member);
        let (sender, finish) = (self.sender.clone(), child.finish);
        let waiter = thread::Builder::new().name("workflow child".into());
        let spawned = waiter.spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(finish)).ok();
            let _ = sender.send(Event::Settled(seq, result));
        });
        if let Err(error) = spawned {
            workflow.agent_end(seq, "failed");
            self.refuse(seq, &error.to_string());
            return Ok(());
        }
        self.waiters += 1;
        self.running.insert(seq, wants_structured);
        Ok(())
    }

    fn reply(&self, seq: u64, reply: &Value) {
        let reply = stringify(reply);
        self.engine
            .send(&json!({ "type": "settled", "seq": seq, "reply": reply }));
    }

    fn refuse(&self, seq: u64, error: &str) {
        let error = format!("agent() could not start a child: {error}");
        self.reply(seq, &json!({ "error": error }));
    }

    fn settled(&mut self, seq: u64, result: Option<ChildResult>, workflow: &mut dyn Workflow) {
        self.waiters -= 1;
        // None: the call was failed when the run was cancelled.
        let Some(wants_structured) = self.running.remove(&seq) else {
            return;
        };
        if self.children.is_cancelled() {
            workflow.agent_end(seq, "cancelled");
            let message = format!("workflow run cancelled: {CANCEL_REASON}");
            return self.reply(seq, &json!({ "error": message }));
        }
        let (outcome, reply) = match result {
            None => (
                "failed",
                json!({ "error": "child agent run failed: Error: waiting for the child failed" }),
            ),
            Some(result) => answer(result, wants_structured),
        };
        workflow.agent_end(seq, outcome);
        self.reply(seq, &reply);
    }

    /// Ends the engine and the children that are left, and waits for them no longer than the
    /// grace.
    fn end(mut self, workflow: &mut dyn Workflow) {
        self.engine.stop();
        self.children.cancel();
        let deadline = Instant::now().checked_add(self.limits.grace);
        let deadline = self.grace_over().or(deadline);
        for seq in std::mem::take(&mut self.running).into_keys() {
            workflow.agent_end(seq, "cancelled");
        }
        while self.waiters > 0 {
            let wait = deadline.map_or(Duration::ZERO, |deadline| {
                deadline.saturating_duration_since(Instant::now())
            });
            match self.events.recv_timeout(wait) {
                Ok(Event::Settled(..)) => self.waiters -= 1,
                // A line read before the engine was ended.
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
}

/// What a child's result means for the call that asked for it.
fn answer(result: ChildResult, wants_structured: bool) -> (&'static str, Value) {
    if result.stop != StopReason::Completed {
        return ("failed", json!({ "ok": null }));
    }
    if wants_structured {
        return match result.structured {
            Some(value) => ("completed", json!({ "ok": value })),
            None => ("failed", json!({ "ok": null })),
        };
    }
    let texts = result.output.iter().filter_map(|block| match block {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    });
    ("completed", json!({ "ok": texts.collect::<String>() }))
}
