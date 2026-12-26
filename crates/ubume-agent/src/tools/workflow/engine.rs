//! Runs one script in QuickJS, in a process of its own. References: `dsh-workflow-worker-thread`
//! (`worker.cjs` for what the script sees, `index.js` for starting, stopping and ending a run).
//!
//! The harness gives a script a worker thread it can terminate. QuickJS cannot always be
//! interrupted and a thread cannot be ended from outside, so the runtime starts this program
//! again with the single argument [`ENGINE_ARGUMENT`] and ends that process when it must.
//!
//! The script has the standard built-ins and the hooks, and nothing that reaches outside: no
//! module loader, no `std` or `os` module, no timers. The process gets only a time zone and
//! exits when its standard input ends.
//!
//! Every message is one line of JSON. Values of the script cross as the JSON text the script's
//! side wrote, in a string. To the engine:
//!
//! - `{"type":"check","name","body"}`, answered by `checked`; nothing of the body runs.
//! - `{"type":"start","args":text|null,"limits":{"concurrent","total","items","sync","grace",
//!   "memory"}}` runs the script checked last; times are in milliseconds.
//! - `{"type":"settled","seq","reply":text}`, the reply being `{"ok":value}` or `{"error":text}`.
//! - `{"type":"cancel"}`.
//!
//! From it:
//!
//! - `{"type":"checked","error":text|null}`.
//! - `{"type":"waiting"}` once the part before the script first waits is over.
//! - `{"type":"phase","title"}` and `{"type":"log","message"}`.
//! - `{"type":"agent","seq","late","request":text}`, sent when the call has a place among the
//!   children that run at once; `late` when the script has already ended.
//! - `{"type":"done","stop":"completed"|"cancelled"|"error","value":text|null,
//!   "error":text|null,"agents"}`, after which the process ends.

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rquickjs::context::EvalOptions;
use rquickjs::context::intrinsic::{
    Date, Eval, Json, MapSet, Promise, Proxy, RegExp, RegExpCompiler, TypedArrays, WeakRef,
};
use rquickjs::{Array, CatchResultExt, Context, Ctx, Function, Object as JsObject, Runtime, Value};
use ubume_core::CancelToken;
use ubume_json::{Object, Value as Json_, json, stringify};

use super::values::{PRELUDE, from_script};
use crate::runtime::child::ChildResult;

pub use super::host::{EngineProgram, check_parses, run};

/// The argument with which this program runs the engine on its standard input and output.
pub const ENGINE_ARGUMENT: &str = "--ubume-workflow-engine";

/// The bounds of one run.
#[derive(Debug, Clone)]
pub struct Limits {
    /// How many children run at once.
    pub concurrent: usize,
    /// How many `agent()` calls one run may make.
    pub total: u64,
    /// How many items one `parallel()` or `pipeline()` call takes.
    pub items: u64,
    /// How long the script may run before it first waits.
    pub sync: Duration,
    /// How long a cancelled script, and its children, get to end.
    pub grace: Duration,
    /// The most memory the script may hold, in bytes.
    pub memory: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        let processors = thread::available_parallelism().map_or(1, usize::from);
        Limits {
            concurrent: processors.saturating_sub(2).clamp(1, 16),
            total: 1000,
            items: 4096,
            sync: Duration::from_millis(5000),
            grace: Duration::from_millis(5000),
            memory: 512 << 20,
        }
    }
}

/// The stack the script may use. QuickJS's default of 1 MiB does not reach the depth of values
/// this program holds when it is compiled without optimisation; V8 goes far deeper still.
const SCRIPT_STACK: usize = 8 << 20;
/// The stack of the engine's thread, well above what the script may use of it.
const THREAD_STACK: usize = 32 << 20;

/// What a script asks a child to do.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRequest {
    pub prompt: String,
    /// The shape of the result the child has to report.
    pub schema: Option<Object>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// A child that has been started.
pub struct StartedChild {
    pub id: String,
    /// Waits for it to end. Called on a thread of its own.
    pub finish: Box<dyn FnOnce() -> ChildResult + Send>,
}

/// A child of a run, as it is recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Which `agent()` call of the run it is, from 1.
    pub seq: u64,
    pub label: String,
    pub phase: Option<String>,
    pub child_id: String,
}

/// What a run needs from outside, and what it tells of itself. `phase` and `log` are passed on
/// when the script next waits.
pub trait Workflow {
    /// Starts a child. `cancel` stops it. A failure says why.
    fn start_child(
        &mut self,
        request: AgentRequest,
        cancel: CancelToken,
    ) -> Result<StartedChild, String>;

    fn phase(&mut self, _title: &str) {}

    fn log(&mut self, _message: &str) {}

    fn agent_start(&mut self, _member: &Member) {}

    /// `outcome` is `completed`, `failed` or `cancelled`.
    fn agent_end(&mut self, _seq: u64, _outcome: &'static str) {}
}

/// The script of a run.
pub struct Script<'a> {
    /// The name its frames carry.
    pub name: &'a str,
    pub body: &'a str,
    /// The `args` global.
    pub args: Option<&'a Json_>,
}

ubume_core::string_enum! {
    /// How a run ended.
    pub enum Stop {
        Completed = "completed",
        Cancelled = "cancelled",
        Error = "error",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    /// What the script returned; null unless it completed.
    pub value: Json_,
    pub stop: Stop,
    pub error: Option<String>,
    pub agents_started: u64,
}

/// The body as the program that is compiled. The line it adds in front is taken off the frames.
fn wrapped(body: &str) -> String {
    format!("(async () => {{\n{body}\n}})()")
}

fn options(name: &str) -> EvalOptions {
    let mut options = EvalOptions::default();
    options.strict = false;
    options.filename = Some(format!("workflow:{}", name.replace('\0', "")));
    options
}

/// A context with the built-ins of an empty V8 context: without `performance`, `atob` and
/// `btoa`, which QuickJS would add.
fn context(runtime: &Runtime) -> rquickjs::Result<Context> {
    Context::custom::<(
        Date,
        Eval,
        RegExpCompiler,
        RegExp,
        Json,
        Proxy,
        MapSet,
        TypedArrays,
        Promise,
        WeakRef,
    )>(runtime)
}

/// What the script threw, as `String(error)` gives it.
fn thrown(ctx: &Ctx<'_>) -> String {
    let error = ctx.catch();
    let text = error.get::<rquickjs::Coerced<String>>();
    text.map_or_else(|_| "[unrenderable thrown value]".to_string(), |text| text.0)
}

/// Why `body` is not the body of a script. Nothing of it is run.
fn syntax_error(body: &str, name: &str) -> Option<String> {
    let runtime = match Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return Some(error.to_string()),
    };
    let context = match context(&runtime) {
        Ok(context) => context,
        Err(error) => return Some(error.to_string()),
    };
    context.with(|ctx| {
        // The whole program is compiled before its first statement runs, which throws.
        let program = format!("throw null;{}", wrapped(body));
        let compiled: rquickjs::Result<Value> = ctx.eval_with_options(program, options(name));
        compiled.err()?;
        let error = ctx.catch();
        if error.is_null() {
            return None;
        }
        let text = error.get::<rquickjs::Coerced<String>>();
        Some(text.map_or_else(|_| String::new(), |text| text.0))
    })
}

enum Signal {
    Cancelled,
    /// The reply for a call that has asked for its child.
    Settled(u64, String),
    Check {
        name: String,
        body: String,
    },
    Start(Json_),
}

fn send(message: &Json_) {
    let mut out = std::io::stdout().lock();
    let written = writeln!(out, "{}", stringify(message)).and_then(|()| out.flush());
    if written.is_err() {
        // There is nobody to run for.
        std::process::exit(1);
    }
}

/// Reads what the runtime says. The process ends when there is no more of it, at once and
/// whatever the script is doing.
fn listen(sender: &Sender<Signal>, cancel: &CancelToken) {
    for line in std::io::stdin().lock().lines() {
        let Some(message) = line.ok().and_then(|line| ubume_json::parse(&line).ok()) else {
            break;
        };
        let text = |key: &str| message[key].as_str().unwrap_or_default().to_string();
        let signal = match message["type"].as_str() {
            Some("cancel") => {
                cancel.cancel();
                continue;
            }
            Some("check") => Signal::Check {
                name: text("name"),
                body: text("body"),
            },
            Some("start") => Signal::Start(message.clone()),
            Some("settled") => {
                let seq = message["seq"].as_u64().unwrap_or_default();
                Signal::Settled(seq, text("reply"))
            }
            _ => break,
        };
        if sender.send(signal).is_err() {
            break;
        }
    }
    std::process::exit(0);
}

/// Runs the engine on standard input and output.
pub fn serve() -> ExitCode {
    let engine = thread::Builder::new()
        .name("workflow".into())
        .stack_size(THREAD_STACK);
    let engine = engine.spawn(engine_thread);
    match engine.map(thread::JoinHandle::join) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        _ => ExitCode::FAILURE,
    }
}

fn engine_thread() {
    let (sender, signals) = mpsc::channel();
    let clock = Arc::new(Clock::default());
    let cancel = CancelToken::new();
    let grace = Arc::new(Mutex::new(Duration::ZERO));
    {
        let (sender, clock, grace) = (sender.clone(), Arc::clone(&clock), Arc::clone(&grace));
        cancel.on_cancel(move || {
            let grace = *grace.lock().unwrap_or_else(PoisonError::into_inner);
            set(&clock.cancelled, Instant::now().checked_add(grace));
            let _ = sender.send(Signal::Cancelled);
        });
    }
    let token = cancel.clone();
    let reader = thread::Builder::new().name("workflow input".into());
    if reader.spawn(move || listen(&sender, &token)).is_err() {
        return;
    }
    let mut checked = None;
    while let Ok(signal) = signals.recv() {
        match signal {
            Signal::Check { name, body } => {
                let error = syntax_error(&body, &name);
                send(&json!({ "type": "checked", "error": error }));
                checked = Some((name, body));
            }
            Signal::Start(message) => {
                let Some((name, body)) = checked.take() else {
                    return;
                };
                let limit = |key: &str| message["limits"][key].as_u64().unwrap_or_default();
                let limits = Limits {
                    concurrent: limit("concurrent") as usize,
                    total: limit("total"),
                    items: limit("items"),
                    sync: Duration::from_millis(limit("sync")),
                    grace: Duration::from_millis(limit("grace")),
                    memory: limit("memory") as usize,
                };
                *grace.lock().unwrap_or_else(PoisonError::into_inner) = limits.grace;
                // A cancel that came before the grace was known.
                if cancel.is_cancelled() {
                    set(&clock.cancelled, Instant::now().checked_add(limits.grace));
                }
                let script = Script {
                    name: &name,
                    body: &body,
                    args: None,
                };
                let run = Run {
                    limits: &limits,
                    clock,
                    signals,
                    open: BTreeSet::new(),
                };
                return run.script(&script, message["args"].as_str(), &cancel);
            }
            Signal::Cancelled | Signal::Settled(..) => {}
        }
    }
}

/// Why the interrupt handler stops the script.
#[derive(Default)]
struct Clock {
    /// Set for the part before the script first waits.
    first_part: Mutex<Option<Instant>>,
    /// Set when the run is cancelled: when the script has had its grace.
    cancelled: Mutex<Option<Instant>>,
    /// Whether the first part ran out of time.
    first_part_timed_out: AtomicBool,
}

fn passed(deadline: &Mutex<Option<Instant>>) -> bool {
    let deadline = *deadline.lock().unwrap_or_else(PoisonError::into_inner);
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

fn set(deadline: &Mutex<Option<Instant>>, value: Option<Instant>) {
    *deadline.lock().unwrap_or_else(PoisonError::into_inner) = value;
}

/// What the hooks leave for the engine to do.
#[derive(Default)]
struct Board {
    /// The calls that have a place and have not been passed on, with what each asks as JSON.
    queued: VecDeque<(u64, String)>,
    /// How many calls hold a place among the children that run at once.
    active: usize,
    started: u64,
    /// What `phase` and `log` said since it was last passed on: whether it is a phase.
    told: Vec<(bool, String)>,
    /// What `told` counts for.
    told_bytes: usize,
    /// How the script ended, and as JSON its value or what it threw.
    done: Option<(bool, String)>,
}

/// How much narration is kept until the script waits; a script that never does cannot fill the
/// memory with it.
const MAX_TOLD_BYTES: usize = 1 << 20;
/// What a message counts for besides its text.
const TOLD_COST: usize = 64;

impl Board {
    fn tell(&mut self, phase: bool, text: &str) {
        let text = from_script(text);
        let text = text.as_str().unwrap_or_default();
        let cost = text.len() + TOLD_COST;
        if self.told_bytes + cost <= MAX_TOLD_BYTES {
            self.told_bytes += cost;
            self.told.push((phase, text.to_string()));
        }
    }

    fn pass_on(&mut self) {
        self.told_bytes = 0;
        for (phase, text) in self.told.drain(..) {
            send(&if phase {
                json!({ "type": "phase", "title": text })
            } else {
                json!({ "type": "log", "message": text })
            });
        }
    }

    /// Asks for the children of the queued calls.
    fn ask(&mut self, late: bool) -> Vec<u64> {
        let asked = self.queued.drain(..).map(|(seq, request)| {
            send(&json!({ "type": "agent", "seq": seq, "late": late, "request": request }));
            seq
        });
        asked.collect()
    }
}

type Shared = Rc<RefCell<Board>>;

struct Run<'r> {
    limits: &'r Limits,
    clock: Arc<Clock>,
    signals: Receiver<Signal>,
    /// The calls that have asked for a child and have no reply.
    open: BTreeSet<u64>,
}

const CANCEL_REASON: &str = "workflow signal aborted";

impl Run<'_> {
    fn script(mut self, script: &Script<'_>, args: Option<&str>, cancel: &CancelToken) {
        let board = Shared::default();
        let outcome = self.evaluate(script, args, cancel, &board);
        let mut board = board.borrow_mut();
        // The harness has asked for these when the script ends.
        board.ask(true);
        board.pass_on();
        let done = board.done.take();
        let outcome = outcome
            .and_then(|()| done.ok_or_else(|| "the workflow script did not settle".to_string()));
        let (stop, value, error) = match outcome {
            _ if cancel.is_cancelled() => (Stop::Cancelled, None, None),
            Ok((true, value)) => (Stop::Completed, Some(value), None),
            Ok((false, thrown)) => {
                let thrown = from_script(&thrown);
                let thrown = thrown.as_str().unwrap_or_default().to_string();
                (Stop::Error, None, Some(thrown))
            }
            Err(error) => (Stop::Error, None, Some(error)),
        };
        send(&json!({
            "type": "done",
            "stop": stop.id(),
            "value": value,
            "error": error,
            "agents": board.started,
        }));
    }

    /// Runs the script until it has ended or cannot go on.
    fn evaluate(
        &mut self,
        script: &Script<'_>,
        args: Option<&str>,
        cancel: &CancelToken,
        board: &Shared,
    ) -> Result<(), String> {
        let engine_failed = |error: rquickjs::Error| format!("workflow worker failed: {error}");
        let runtime = Runtime::new().map_err(engine_failed)?;
        runtime.set_memory_limit(self.limits.memory);
        runtime.set_max_stack_size(SCRIPT_STACK);
        let clock = Arc::clone(&self.clock);
        runtime.set_interrupt_handler(Some(Box::new(move || {
            if passed(&clock.first_part) {
                clock.first_part_timed_out.store(true, Ordering::SeqCst);
                return true;
            }
            passed(&clock.cancelled)
        })));
        let context = context(&runtime).map_err(engine_failed)?;
        context.with(|ctx| self.drive(&ctx, script, args, cancel, board))
    }

    /// Sets the globals up, runs the script and serves it until it has ended.
    fn drive<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        script: &Script<'_>,
        args: Option<&str>,
        cancel: &CancelToken,
        board: &Shared,
    ) -> Result<(), String> {
        let internal =
            |error: rquickjs::CaughtError<'js>| format!("workflow worker failed: {error}");
        let native = self
            .natives(ctx, script.name, cancel, board)
            .catch(ctx)
            .map_err(internal)?;
        let prelude: Function = ctx.eval(PRELUDE).catch(ctx).map_err(internal)?;
        let functions: Array = prelude.call((native, args)).catch(ctx).map_err(internal)?;
        let drive: Function = functions.get(0).catch(ctx).map_err(internal)?;
        let settle: Function = functions.get(1).catch(ctx).map_err(internal)?;
        let release: Function = functions.get(2).catch(ctx).map_err(internal)?;

        let self_clock = Arc::clone(&self.clock);
        let started = Instant::now();
        set(
            &self.clock.first_part,
            started.checked_add(self.limits.sync),
        );
        let promise: rquickjs::Result<Value> =
            ctx.eval_with_options(wrapped(script.body), options(script.name));
        set(&self.clock.first_part, None);
        send(&json!({ "type": "waiting" }));
        if self.clock.first_part_timed_out.load(Ordering::SeqCst) {
            let limit = self.limits.sync.as_millis();
            return Err(format!("Error: Script execution timed out after {limit}ms"));
        }
        let promise = match promise {
            Ok(promise) => promise,
            Err(_) => return Err(thrown(ctx)),
        };
        drive
            .call::<_, ()>((promise,))
            .catch(ctx)
            .map_err(internal)?;

        // The script cannot be relied on to end by itself once this has happened.
        let give_up = |left: Value<'js>| {
            let text = left.get::<rquickjs::Coerced<String>>();
            let text = text.ok().map(|text| text.0).filter(|_| !left.is_null());
            let text = text.unwrap_or_else(|| "InternalError: out of memory".to_string());
            board.borrow_mut().done = Some((false, stringify(&text.into())));
        };
        // A call into the prelude fails on an interrupt or for lack of memory.
        let check = |result: rquickjs::Result<()>| {
            if result.is_err() {
                let left = ctx.catch();
                if !passed(&self_clock.cancelled) {
                    give_up(left);
                }
            }
        };
        let answer = |seq: u64, reply: &str| check(settle.call((seq as f64, reply)));
        // A promise that never settles: waiting for it runs the script's jobs until none is left.
        let (never, _resolve, _reject) =
            rquickjs::Promise::new(ctx).catch(ctx).map_err(internal)?;
        let run_jobs = || {
            loop {
                let ran = never.finish::<()>();
                // An exception left behind: a job was stopped by the interrupt handler, or there
                // was no memory left to fail the script's promise with.
                let left = ctx.catch();
                if left.type_of() == rquickjs::Type::Uninitialized || passed(&self_clock.cancelled)
                {
                    return;
                }
                give_up(left);
                if !matches!(ran, Err(rquickjs::Error::Exception)) {
                    return;
                }
            }
        };
        let mut rejected = false;
        while board.borrow().done.is_none() && !passed(&self.clock.cancelled) {
            if cancel.is_cancelled() && !rejected {
                rejected = true;
                // Fails every call that is waiting for a place or for its child.
                let message = format!("workflow run cancelled: {CANCEL_REASON}");
                let reply = stringify(&json!({ "error": message }));
                let mut open = std::mem::take(&mut self.open);
                open.extend(board.borrow_mut().queued.drain(..).map(|(seq, _)| seq));
                for seq in open {
                    answer(seq, &reply);
                }
                check(release.call(()));
            }
            run_jobs();
            board.borrow_mut().pass_on();
            if board.borrow().done.is_some() {
                break;
            }
            if cancel.is_cancelled() {
                // Once the calls have been failed, nothing is left that could run the script on.
                if rejected {
                    break;
                }
                continue;
            }
            // The script has run as far as it can: one that has ended needs no child.
            self.open.extend(board.borrow_mut().ask(false));
            match self.signals.recv() {
                Ok(Signal::Settled(seq, reply)) => {
                    if self.open.remove(&seq) {
                        answer(seq, &reply);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Ok(())
    }

    /// The functions the prelude calls.
    fn natives<'js>(
        &self,
        ctx: &Ctx<'js>,
        name: &str,
        cancel: &CancelToken,
        board: &Shared,
    ) -> rquickjs::Result<JsObject<'js>> {
        let native = JsObject::new(ctx.clone())?;
        let define = |name: &str, function: Function<'js>| native.set(name, function);

        let token = cancel.clone();
        let cancelled = move || match token.is_cancelled() {
            true => format!("workflow run cancelled: {CANCEL_REASON}"),
            false => String::new(),
        };
        define("cancelled", Function::new(ctx.clone(), cancelled)?)?;

        let (calls, total) = (Rc::clone(board), self.limits.total);
        let reserve = move || {
            let mut board = calls.borrow_mut();
            if board.started >= total {
                return 0.0;
            }
            board.started += 1;
            board.started as f64
        };
        define("reserve", Function::new(ctx.clone(), reserve)?)?;
        let cap = move || {
            format!(
                "this run reached its total agent cap ({total}) — a runaway-loop backstop; raise the applicable maxTotalAgents limit if the scale is intentional"
            )
        };
        define("cap", Function::new(ctx.clone(), cap)?)?;

        let (places, concurrent) = (Rc::clone(board), self.limits.concurrent);
        let acquire = move || {
            let mut board = places.borrow_mut();
            let free = board.active < concurrent;
            board.active += usize::from(free);
            free
        };
        define("acquire", Function::new(ctx.clone(), acquire)?)?;
        let places = Rc::clone(board);
        let release = move || {
            let mut board = places.borrow_mut();
            board.active = board.active.saturating_sub(1);
        };
        define("release", Function::new(ctx.clone(), release)?)?;

        let limit = self.limits.items;
        let items = move |length: f64, hook: String| {
            if length <= limit as f64 {
                return String::new();
            }
            format!(
                "{hook} received {length} items — over the per-call cap ({limit}); split the work or raise maxItemsPerCall in the engine config"
            )
        };
        define("items", Function::new(ctx.clone(), items)?)?;

        define("schema", Function::new(ctx.clone(), schema_refusal)?)?;

        let compare = |left: String, right: String| {
            let (left, right) = (from_script(&left), from_script(&right));
            let text = |value: &Json_| value.as_str().unwrap_or_default().to_string();
            ubume_text::js::locale_compare(&text(&left), &text(&right)) as i32
        };
        define("compare", Function::new(ctx.clone(), compare)?)?;

        let queue = Rc::clone(board);
        let request = move |seq: f64, text: String| {
            queue.borrow_mut().queued.push_back((seq as u64, text));
        };
        define("request", Function::new(ctx.clone(), request)?)?;

        let ended = Rc::clone(board);
        let done = move |ok: bool, text: String| {
            ended.borrow_mut().done = Some((ok, text));
        };
        define("done", Function::new(ctx.clone(), done)?)?;

        let told = Rc::clone(board);
        let phase = move |text: String| told.borrow_mut().tell(true, &text);
        define("phase", Function::new(ctx.clone(), phase)?)?;
        let told = Rc::clone(board);
        let log = move |text: String| told.borrow_mut().tell(false, &text);
        define("log", Function::new(ctx.clone(), log)?)?;

        define("isError", Function::new(ctx.clone(), is_error)?)?;
        let file = format!("workflow:{}:", name.replace('\0', ""));
        let own = move |stack: String| frames(&stack, &file);
        define("frames", Function::new(ctx.clone(), own)?)?;
        Ok(native)
    }
}

fn is_error(value: Value<'_>) -> bool {
    value.is_error()
}

/// The frames of `stack` that are in the script, with the line numbers of its body.
fn frames(stack: &str, file: &str) -> String {
    let own = stack.lines().filter_map(|frame| {
        let start = frame.find(file)? + file.len();
        let (line, rest) = frame[start..].split_once(':')?;
        let line: u64 = line.parse().ok()?;
        let line = line.saturating_sub(1);
        Some(format!("{}{line}:{rest}", &frame[..start]))
    });
    own.collect::<Vec<_>>().join("\n")
}

/// Why a schema, given as JSON, is refused; empty when it is not.
fn schema_refusal(text: String) -> String {
    // As deep as it will be in the request, so that a schema that passes arrives.
    match ubume_json::parse(&format!("{{\"schema\":{text}}}")) {
        Ok(request) => super::schema::refusal(&request["schema"]).unwrap_or_default(),
        Err(error) => format!("unsupported JSON schema: {error}"),
    }
}
