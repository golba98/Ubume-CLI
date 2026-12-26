//! `workflow` and `ralph`: what the script engine does, compared with the harness's, and the two
//! tools with real children.

#[path = "support/bench.rs"]
mod bench;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use bench::{Bench, PATIENCE, calls, entries, last_text, results, say, says};
use ubume_agent::agent::Agent;
use ubume_agent::message::ContentBlock;
use ubume_agent::model::ModelRequest;
use ubume_agent::runtime::child::{ChildResult, StopReason};
use ubume_agent::stream::StreamChunk;
use ubume_agent::tools::ralph;
use ubume_agent::tools::workflow::engine::{
    self, AgentRequest, EngineProgram, Limits, Member, Report, Script, StartedChild, Stop, Workflow,
};
use ubume_agent::tools::workflow::{assert_body_parses, render_result, schema, validate_meta};
use ubume_core::{CancelToken, Latch};
#[cfg(unix)]
use ubume_core::{Env, Host, Platform};
use ubume_json::{Value, json};

type Answer = dyn Fn(&AgentRequest, usize) -> Result<ChildResult, String> + Send + Sync;

/// Children that answer at once, or when their gate opens.
struct Stub {
    answer: Arc<Answer>,
    /// Holds every child back until it is set.
    gate: Latch,
    /// Children started and not yet finished, and the most there were.
    active: Arc<AtomicUsize>,
    peak: usize,
    /// Set to the count of children once that many have started.
    reached: (usize, Latch),
    requests: Vec<Value>,
    logs: Vec<String>,
    members: Vec<Member>,
    ends: Vec<(u64, &'static str)>,
}

fn text_result(text: &str, stop: StopReason, structured: Option<Value>) -> ChildResult {
    ChildResult {
        output: vec![ContentBlock::text("re:"), ContentBlock::text(text)],
        structured,
        stop,
    }
}

/// What the stub of `parity/agent/workflows.ts` answers.
fn scripted_answer(request: &AgentRequest, _index: usize) -> Result<ChildResult, String> {
    let prompt = request.prompt.as_str();
    if prompt == "boom" {
        return Err("Error: Error: no room".into());
    }
    let stop = match prompt {
        "max" => StopReason::MaxTokens,
        "aborted" => StopReason::Aborted,
        _ if prompt.starts_with("fail") => StopReason::Error,
        _ => StopReason::Completed,
    };
    let structured = prompt
        .strip_prefix("struct:")
        .map(|text| ubume_json::parse(text).unwrap());
    Ok(text_result(prompt, stop, structured))
}

impl Stub {
    fn new(
        answer: impl Fn(&AgentRequest, usize) -> Result<ChildResult, String> + Send + Sync + 'static,
    ) -> Stub {
        Stub {
            answer: Arc::new(answer),
            gate: Latch::already_set(),
            active: Arc::default(),
            peak: 0,
            reached: (usize::MAX, Latch::new()),
            requests: Vec::new(),
            logs: Vec::new(),
            members: Vec::new(),
            ends: Vec::new(),
        }
    }

    fn scripted() -> Stub {
        Stub::new(scripted_answer)
    }

    /// Children that do not end before they are stopped.
    fn stuck() -> Stub {
        Stub {
            gate: Latch::new(),
            ..Stub::scripted()
        }
    }
}

impl Workflow for Stub {
    fn start_child(
        &mut self,
        request: AgentRequest,
        cancel: CancelToken,
    ) -> Result<StartedChild, String> {
        let mut asked = ubume_json::Object::new();
        asked.insert("prompt".into(), request.prompt.clone().into());
        if let Some(schema) = &request.schema {
            asked.insert("schema".into(), Value::Object(schema.clone()));
        }
        if let Some(provider) = &request.provider {
            asked.insert("provider".into(), provider.clone().into());
        }
        if let Some(model) = &request.model {
            asked.insert("model".into(), model.clone().into());
        }
        self.requests.push(Value::Object(asked));
        if cancel.is_cancelled() {
            return Err("subagent request was aborted before child publication".into());
        }
        let result = (self.answer)(&request, self.requests.len() - 1)?;
        // A child told to do "left" does not end by itself.
        let gate = match request.prompt.as_str() {
            "left" => Latch::new(),
            _ => self.gate.clone(),
        };
        let set = gate.clone();
        cancel.on_cancel(move || set.set());
        let active = Arc::clone(&self.active);
        self.peak = self.peak.max(active.fetch_add(1, Ordering::SeqCst) + 1);
        if self.requests.len() == self.reached.0 {
            self.reached.1.set();
        }
        Ok(StartedChild {
            id: format!("child-{}", self.requests.len()),
            finish: Box::new(move || {
                assert!(gate.wait_timeout(PATIENCE), "the child was not let go");
                active.fetch_sub(1, Ordering::SeqCst);
                result
            }),
        })
    }

    fn phase(&mut self, title: &str) {
        self.logs.push(format!("phase {title}"));
    }

    fn log(&mut self, message: &str) {
        self.logs.push(format!("log {message}"));
    }

    fn agent_start(&mut self, member: &Member) {
        self.members.push(member.clone());
    }

    fn agent_end(&mut self, seq: u64, outcome: &'static str) {
        self.ends.push((seq, outcome));
    }
}

fn limits() -> Limits {
    Limits {
        concurrent: 4,
        ..Limits::default()
    }
}

fn engine_at(path: &str) -> EngineProgram {
    EngineProgram {
        path: path.to_string(),
        env: std::env::var("SystemRoot")
            .map(|root| ("SystemRoot".to_string(), root))
            .into_iter()
            .collect(),
    }
}

fn program() -> EngineProgram {
    engine_at(env!("CARGO_BIN_EXE_ubume-agent"))
}

fn run_in(stub: &mut Stub, limits: &Limits, cancel: &CancelToken, body: &str) -> Report {
    run_with(&program(), stub, limits, cancel, body)
}

fn run_with(
    program: &EngineProgram,
    stub: &mut Stub,
    limits: &Limits,
    cancel: &CancelToken,
    body: &str,
) -> Report {
    let script = Script {
        name: "golden",
        body,
        args: None,
    };
    engine::run(program, &script, limits, cancel, stub)
}

/// Runs what `run` runs, and cancels it if it has not ended in time: a run that would wait for
/// ever then fails its test instead of hanging it.
fn watched(run: impl FnOnce(&CancelToken) -> Report) -> Report {
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let ended = Latch::new();
    let done = ended.clone();
    let watch = std::thread::spawn(move || {
        if !done.wait_timeout(PATIENCE) {
            token.cancel();
        }
    });
    let report = run(&cancel);
    ended.set();
    watch.join().unwrap();
    report
}

fn run(body: &str) -> Report {
    run_in(&mut Stub::scripted(), &limits(), &CancelToken::new(), body)
}

fn error_of(report: &Report) -> &str {
    report.error.as_deref().unwrap_or_default()
}

// ---- recorded from the harness ----

/// An error as the two engines both give it: without the frames, which each names its own way.
fn headline(error: &str) -> String {
    let lines = error.lines();
    let own = lines.filter(|line| !line.starts_with("    at "));
    own.collect::<Vec<_>>().join("\n")
}

/// The lines of the script that the frames are in.
fn frame_lines(error: &str) -> Vec<String> {
    let frames = error.lines().filter(|line| line.starts_with("    at "));
    let own = frames.filter_map(|frame| frame.split_once("workflow:golden:"));
    own.filter_map(|(_, rest)| rest.split(':').next())
        .map(str::to_string)
        .collect()
}

fn compare_run(report: &mut ubume_testkit::Report, case: &Value, got: &Report, stub: Stub) {
    let id = case["id"].as_str().unwrap().to_string();
    let want = &case["result"];
    let at = |what: &str| format!("{id}: {what}");
    report.check(
        || at("stop"),
        got.stop.id(),
        want["stopReason"].as_str().unwrap(),
    );
    report.check(|| at("value"), &got.value, &want["value"]);
    report.check(
        || at("agents"),
        Some(got.agents_started),
        want["agentsStarted"].as_u64(),
    );
    let wanted = want["error"].as_str().map(headline);
    let error = got.error.as_deref().map(headline);
    if case["words"] == true {
        // How an engine words its own errors differs; their names do not.
        let name =
            |error: Option<String>| error.map(|text| text.split(':').next().unwrap().to_string());
        report.check(|| at("error name"), name(error), name(wanted));
    } else {
        report.check(|| at("error"), error, wanted);
    }
    // QuickJS also names the constructor of an error class, so the harness's line is looked for.
    let lines = want["error"].as_str().map(frame_lines).unwrap_or_default();
    if let Some(line) = lines.first() {
        let own = got.error.as_deref().map(frame_lines).unwrap_or_default();
        let what = || format!("{id}: line {line} among {own:?}");
        report.check(what, own.contains(line), true);
    }
    report.check(
        || at("requests"),
        &Value::Array(stub.requests),
        &case["requests"],
    );
    report.check(|| at("logs"), &json!(stub.logs), &case["logs"]);
    let mut members = stub.members;
    members.sort_by_key(|member| member.seq);
    let members: Vec<Value> = members
        .iter()
        .map(|member| json!({ "seq": member.seq, "label": member.label, "phase": member.phase }))
        .collect();
    report.check(|| at("members"), &Value::Array(members), &case["members"]);
    let mut ends = stub.ends;
    ends.sort();
    report.check(|| at("ends"), &json!(ends), &case["ends"]);
}

/// Read as this runtime reads JSON: a label cut in the middle of a character loses its half.
fn golden() -> Value {
    let path = ubume_testkit::golden_dir("agent").join("workflows.json");
    ubume_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn cases<'v>(golden: &'v Value, key: &str) -> &'v [Value] {
    golden[key].as_array().unwrap()
}

#[test]
fn scripts_do_what_they_do_in_the_harness() {
    let golden = golden();
    let mut report = ubume_testkit::Report::default();
    for case in cases(&golden, "runs") {
        let set = |key: &str| case["limits"][key].as_u64();
        let mut bounds = limits();
        bounds.concurrent = set("concurrent").map_or(bounds.concurrent, |n| n as usize);
        bounds.total = set("total").unwrap_or(bounds.total);
        bounds.items = set("items").unwrap_or(bounds.items);
        let mut stub = Stub::scripted();
        let script = Script {
            name: "golden",
            body: case["script"].as_str().unwrap(),
            args: case.get("args"),
        };
        let got = engine::run(&program(), &script, &bounds, &CancelToken::new(), &mut stub);
        compare_run(&mut report, case, &got, stub);
    }
    report.finish("workflow scripts");
}

#[test]
fn ralphs_script_asks_and_judges_as_in_the_harness() {
    let golden = golden();
    let mut report = ubume_testkit::Report::default();
    for case in cases(&golden, "ralphRuns") {
        let reports = case["reports"].as_array().unwrap().clone();
        let mut stub = Stub::new(move |_, index| {
            let structured = Some(reports[index].clone()).filter(|value| !value.is_null());
            let stop = match structured {
                Some(_) => StopReason::Completed,
                None => StopReason::Error,
            };
            Ok(ChildResult {
                output: Vec::new(),
                structured,
                stop,
            })
        });
        let mut bounds = limits();
        bounds.total = case["args"]["maxRounds"].as_u64().unwrap();
        let script = Script {
            name: "golden",
            body: ralph::SCRIPT,
            args: case.get("args"),
        };
        let got = engine::run(&program(), &script, &bounds, &CancelToken::new(), &mut stub);
        compare_run(&mut report, case, &got, stub);
    }
    report.finish("ralph runs");
}

#[test]
fn ralph_reads_and_renders_results_as_the_harness_does() {
    let golden = golden();
    let mut report = ubume_testkit::Report::default();
    for case in cases(&golden, "ralphResults") {
        let value = &case["value"];
        let got = ralph::read_run_result(value, 64, 16_384).and_then(|result| {
            let text = ralph::render(&result, 16_384);
            // The tool throws the text of a failed round.
            match result.status {
                "round-failed" => Err(text),
                _ => Ok(text),
            }
        });
        let want = match case["ok"].as_str() {
            Some(text) => Ok(text.to_string()),
            None => Err(case["error"].as_str().unwrap().to_string()),
        };
        report.check(|| value.to_string().chars().take(200).collect(), got, want);
    }
    for case in cases(&golden, "roundCaps") {
        let got = ralph::max_rounds(case["requested"].as_f64());
        let want = match case["error"].as_str() {
            Some(error) => Err(error.to_string()),
            None => Ok(case["ok"].as_u64().unwrap()),
        };
        report.check(|| format!("maxRounds {}", case["requested"]), got, want);
    }
    report.finish("ralph results");
}

#[test]
fn texts_and_checks_are_the_harnesses() {
    let golden = golden();
    let mut report = ubume_testkit::Report::default();
    for case in cases(&golden, "renders") {
        let max = case["max"].as_u64().unwrap() as usize;
        let agents = case["agents"].as_u64().unwrap();
        let got = render_result("n-1", agents, &case["result"], max);
        report.check(
            || format!("render {agents} at {max}"),
            got.as_str(),
            case["text"].as_str().unwrap(),
        );
    }
    for case in cases(&golden, "metas") {
        let got = validate_meta(&case["meta"]);
        let want = match case["error"].as_str() {
            Some(error) => Err(error.to_string()),
            None => Ok(case["ok"].as_str().unwrap().to_string()),
        };
        report.check(|| format!("meta {}", case["meta"]), got, want);
    }
    for case in cases(&golden, "schemas") {
        let got = schema::refusal(&case["schema"]);
        let want = case["error"].as_str().map(str::to_string);
        report.check(|| format!("schema {}", case["schema"]), got, want);
    }
    for case in cases(&golden, "parses") {
        let body = case["body"].as_str().unwrap();
        let got = assert_body_parses(&program(), body, "b").err();
        let want = case["error"].as_str();
        // The engines word syntax errors differently.
        let kind = |error: &str| error.split("SyntaxError").next().unwrap().to_string();
        report.check(
            || format!("body {body:?}"),
            got.as_deref().map(kind),
            want.map(kind),
        );
    }
    report.finish("workflow texts");
}

// ---- the engine on its own ----

#[test]
fn a_script_reaches_nothing_outside_it() {
    let report = run(
        "const names = ['require', 'process', 'std', 'os', 'fetch', 'setTimeout', 'setInterval', \
         'Deno', 'module', 'exports', 'Bun', 'print', 'navigator', 'performance', 'scriptArgs', \
         'XMLHttpRequest', 'WebSocket', 'Worker', 'queueMicrotask'];
         const found = names.filter((name) => typeof globalThis[name] !== 'undefined');
         const imports = [];
         for (const module of ['std', 'os', 'fs', 'qjs:std', 'qjs:os', './x.js', '/etc/hosts']) {
             try { await import(module); imports.push(module) } catch (error) { imports.push(error.name) }
         }
         return { found, imports, native: typeof native, own: typeof agent }",
    );
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    assert_eq!(report.value["found"], json!([]));
    let imports = report.value["imports"].as_array().unwrap();
    assert!(
        imports.iter().all(|name| name == "ReferenceError"),
        "{imports:?}"
    );
    assert_eq!(report.value["native"], "undefined");
}

#[cfg(unix)]
#[test]
fn dates_are_in_the_time_zone_ubume_was_started_with() {
    let hours = |zone: &str| {
        let env = Env::from_pairs(Platform::Linux, [("TZ", zone), ("SECRET", "x")]);
        let host = Host::new(Platform::Linux, env, "/", "/");
        let program = EngineProgram::new(&host, env!("CARGO_BIN_EXE_ubume-agent"));
        assert_eq!(program.env, [("TZ".to_string(), zone.to_string())]);
        let body = "return new Date(Date.UTC(2026, 0, 15, 12)).getHours()";
        let (stub, cancel) = (&mut Stub::scripted(), CancelToken::new());
        run_with(&program, stub, &limits(), &cancel, body).value
    };
    assert_eq!(hours("UTC"), 12);
    assert_eq!(hours("Asia/Tokyo"), 21);
}

/// What V8 gives a script and QuickJS does not, or does otherwise.
#[test]
fn what_differs_from_the_built_ins_of_v8() {
    let report = run(
        "let wait;
         try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1) } catch (error) { wait = error.name }
         return [typeof Intl, typeof WebAssembly, typeof Temporal, typeof InternalError,
             (1234.5).toLocaleString(), new Date(2000, 0, 15).toLocaleDateString('de-DE'),
             'a'.localeCompare('A', 'en', { sensitivity: 'base' }), wait]",
    );
    let want = json!([
        "undefined",
        "undefined",
        "undefined",
        "function",
        "1234.5",
        "01/15/2000",
        -1,
        "TypeError"
    ]);
    assert_eq!(report.value, want, "{report:?}");
    let error = assert_body_parses(&program(), "return '\0'", "b").unwrap_err();
    let want = "workflow script does not parse: SyntaxError: the script contains a NUL character";
    assert_eq!(error, want);
}

#[test]
fn a_script_cannot_replace_what_the_hooks_rely_on() {
    let mut stub = Stub::scripted();
    let bounds = Limits {
        total: 2,
        items: 2,
        ..limits()
    };
    let body = "Promise.prototype.then = () => { throw 1 }; Array.prototype.map = () => [];
        Array.prototype.push = () => 0; JSON.stringify = () => '\"x\"'; JSON.parse = () => 1;
        Set.prototype.has = () => false; Object.keys = () => []; String.prototype.indexOf = () => 0;
        globalThis.Promise = null;
        const two = await parallel([() => agent('a'), () => agent('b')]);
        let capped, items;
        try { await agent('c') } catch (error) { capped = error.message.slice(0, 20) }
        try { await pipeline([1, 2, 3], (x) => x) } catch (error) { items = error.message.slice(0, 20) }
        return { two, capped, items }";
    let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    let want = json!({
        "two": ["re:a", "re:b"],
        "capped": "this run reached its",
        "items": "pipeline() received ",
    });
    assert_eq!(report.value, want);
    assert_eq!(stub.requests.len(), 2);
}

#[test]
fn a_replaced_array_iterator_does_not_reach_the_stages_of_a_pipeline() {
    let report = run("Array.prototype[Symbol.iterator] = function* () {};
         return await pipeline([1], (x) => x + 1, (x) => x * 10)");
    assert_eq!(
        (report.stop, &report.value),
        (Stop::Completed, &json!([20])),
        "{report:?}"
    );
}

#[test]
fn narration_without_text_cannot_grow_without_end() {
    let mut stub = Stub::scripted();
    let body = "for (let i = 0; i < 1e6; i++) log(''); return 1";
    let bounds = Limits {
        sync: Duration::from_secs(120),
        ..limits()
    };
    let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    assert!(
        !stub.logs.is_empty() && stub.logs.len() <= (1 << 20) / 64,
        "{}",
        stub.logs.len()
    );
}

#[test]
fn calls_that_wait_for_a_place_keep_what_they_ask_in_the_script() {
    let mut stub = Stub::stuck();
    let reached = Latch::new();
    stub.reached = (2, reached.clone());
    // One prompt of 50 MB, asked for 999 times: a copy of each outside the script would be 50 GB.
    let body = "const prompt = 'x'.repeat(50e6);
        const all = [];
        for (let i = 0; i < 999; i++) all.push(() => agent(prompt, { label: 'a' }));
        await parallel(all)";
    // Two prompts of 50 MB take a while to read in an unoptimised build.
    let patience = Duration::from_secs(600);
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let there = reached.clone();
    let canceller = std::thread::spawn(move || {
        assert!(there.wait_timeout(patience), "the script did not get there");
        token.cancel();
    });
    let bounds = Limits {
        concurrent: 2,
        sync: patience,
        grace: patience,
        ..limits()
    };
    let report = run_in(&mut stub, &bounds, &cancel, body);
    // A run that ended by itself must not be waited for.
    reached.set();
    canceller.join().unwrap();
    assert_eq!(
        (report.stop, error_of(&report)),
        (Stop::Cancelled, CANCELLED)
    );
    assert_eq!((report.agents_started, stub.requests.len()), (999, 2));
}

#[test]
fn a_value_too_deep_to_hold_is_refused_in_words() {
    let nested =
        |levels: usize| format!("let v = 1; for (let i = 0; i < {levels}; i++) v = [v]; return v");
    let report = run(&nested(128));
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    let mut value = &report.value;
    for _ in 0..128 {
        value = &value[0];
    }
    assert_eq!(value, &json!(1));
    let report = run(&nested(200));
    let want = "WorkflowError: the workflow's return value cannot be held — JSON Parse error: Arrays and objects nest more than 128 levels deep";
    assert_eq!((report.stop, error_of(&report)), (Stop::Error, want));
}

#[test]
fn a_schema_that_passes_the_check_reaches_the_child() {
    let body = |levels: usize| {
        format!(
            "let s = {{ type: 'string' }};
             for (let i = 0; i < {levels}; i++) s = {{ type: 'object', properties: {{ a: s }} }};
             try {{ await agent('p', {{ schema: s }}) }} catch (error) {{ return error.message }}"
        )
    };
    let mut stub = Stub::scripted();
    let report = run_in(&mut stub, &limits(), &CancelToken::new(), &body(62));
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    let mut schema = &stub.requests[0]["schema"];
    for _ in 0..62 {
        schema = &schema["properties"]["a"];
    }
    assert_eq!(schema, &json!({ "type": "string" }));
    let mut stub = Stub::scripted();
    let report = run_in(&mut stub, &limits(), &CancelToken::new(), &body(70));
    let message = report.value.as_str().unwrap_or_default();
    assert!(message.contains("nest more than 128 levels"), "{report:?}");
    assert!(stub.requests.is_empty());
}

#[test]
fn an_answer_the_script_has_no_room_for_ends_the_run() {
    let mut stub = Stub::new(|_, _| {
        let text = "x".repeat(40 << 20);
        Ok(text_result(&text, StopReason::Completed, None))
    });
    let bounds = Limits {
        memory: 32 << 20,
        ..limits()
    };
    let report = watched(|cancel| {
        let body = "await agent('a'); return 1";
        run_in(&mut stub, &bounds, cancel, body)
    });
    assert_eq!(report.stop, Stop::Error, "{report:?}");
    assert!(error_of(&report).contains("out of memory"), "{report:?}");
}

#[test]
fn no_more_children_run_at_once_than_allowed() {
    let mut stub = Stub::stuck();
    let gate = stub.gate.clone();
    let reached = Latch::new();
    stub.reached = (3, reached.clone());
    let opener = std::thread::spawn(move || {
        assert!(reached.wait_timeout(PATIENCE));
        gate.set();
    });
    let bounds = Limits {
        concurrent: 3,
        ..limits()
    };
    let body = "return await parallel([1, 2, 3, 4, 5, 6, 7, 8].map((n) => () => agent('t' + n)))";
    let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
    opener.join().unwrap();
    assert_eq!(report.stop, Stop::Completed, "{report:?}");
    assert_eq!((stub.peak, stub.requests.len()), (3, 8));
    assert_eq!(stub.active.load(Ordering::SeqCst), 0);
}

#[test]
fn endless_recursion_and_endless_allocation_end_the_script_only() {
    let report = run("function down() { return down() }\nreturn down()");
    assert!(error_of(&report).starts_with("RangeError: "), "{report:?}");
    let bounds = Limits {
        memory: 64 << 20,
        sync: Duration::from_secs(60),
        ..limits()
    };
    for body in [
        "const all = []; for (;;) all.push(new Array(100000).fill(1))",
        "await null; const all = []; for (;;) all.push(new Array(100000).fill(1))",
        "await null; const all = []; for (;;) all.push({ a: 1 })",
    ] {
        let mut stub = Stub::scripted();
        let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
        assert_eq!(report.stop, Stop::Error, "{body}: {report:?}");
        // With no room left to make the error, QuickJS throws null instead.
        let error = error_of(&report);
        assert!(
            error.contains("out of memory") || error == "null",
            "{body}: {report:?}"
        );
    }
    // Calls that never end fill the memory too, and the script may catch that.
    let body = "await null; const f = async () => { await null; return f() };
        return await f().catch(() => 'caught')";
    let mut stub = Stub::scripted();
    let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
    assert_ne!(report.stop, Stop::Cancelled, "{report:?}");
    // Deep values are refused, not followed to the end of the program's stack.
    let report = run("let deep = []; for (let i = 0; i < 1e5; i++) deep = [deep]; return deep");
    assert_eq!(report.stop, Stop::Error, "{report:?}");
}

#[test]
fn the_part_before_the_first_wait_may_not_run_on() {
    let bounds = Limits {
        sync: Duration::from_millis(100),
        ..limits()
    };
    for body in [
        "for (;;) {}",
        "try { for (;;) {} } catch { return 'caught' }",
    ] {
        let mut stub = Stub::scripted();
        let report = run_in(&mut stub, &bounds, &CancelToken::new(), body);
        let error = "Error: Script execution timed out after 100ms";
        assert_eq!(
            (report.stop, error_of(&report)),
            (Stop::Error, error),
            "{body}"
        );
    }
}

/// Runs `body` and cancels it once `when` is set.
fn cancelled_when(body: &str, mut stub: Stub, when: Latch) -> (Report, Stub) {
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let canceller = std::thread::spawn(move || {
        assert!(when.wait_timeout(PATIENCE), "the script did not get there");
        token.cancel();
    });
    let bounds = Limits {
        grace: Duration::from_millis(200),
        concurrent: 2,
        ..limits()
    };
    let started = Instant::now();
    let report = run_in(&mut stub, &bounds, &cancel, body);
    canceller.join().unwrap();
    assert!(started.elapsed() < PATIENCE);
    (report, stub)
}

const CANCELLED: &str = "workflow run cancelled: workflow signal aborted";

#[test]
fn a_cancelled_run_ends_whatever_it_is_doing() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut stub = Stub::scripted();
    let report = run_in(&mut stub, &limits(), &cancel, "log('ran'); return 1");
    let early = "workflow run cancelled: workflow start signal already aborted";
    assert_eq!((report.stop, error_of(&report)), (Stop::Cancelled, early));
    assert!(stub.logs.is_empty());

    // Waiting for children, some of which have no place yet.
    let stuck = "const all = [1, 2, 3, 4].map((n) => () => agent('t' + n));
        try { await parallel(all) } catch (error) { try { log(error.message) } catch (again) { return again.message } }";
    let mut stub = Stub::stuck();
    let reached = Latch::new();
    stub.reached = (2, reached.clone());
    let (report, stub) = cancelled_when(stuck, stub, reached);
    assert_eq!(
        (report.stop, error_of(&report)),
        (Stop::Cancelled, CANCELLED)
    );
    assert_eq!(report.agents_started, 4);
    assert_eq!(stub.requests.len(), 2);
    assert!(stub.logs.is_empty(), "a hook ran after cancelling");
    let mut ends = stub.ends.clone();
    ends.sort();
    assert_eq!(ends, [(1, "cancelled"), (2, "cancelled")]);
    assert_eq!(stub.active.load(Ordering::SeqCst), 0, "a child was left");

    // Waiting on a promise nothing settles, running on after a wait, and running in jobs for ever.
    for body in [
        "await agent('a'); await new Promise(() => {})",
        "await agent('a'); for (;;) {}",
        "await agent('a'); try { for (;;) {} } catch { return 'caught' }",
        "await agent('a'); for (;;) await null",
    ] {
        let mut stub = Stub::scripted();
        let reached = Latch::new();
        stub.reached = (1, reached.clone());
        let (report, stub) = cancelled_when(body, stub, reached);
        assert_eq!(
            (report.stop, error_of(&report)),
            (Stop::Cancelled, CANCELLED),
            "{body}"
        );
        assert_eq!(stub.active.load(Ordering::SeqCst), 0, "{body}");
    }

    // Before the first wait.
    let reached = Latch::new();
    reached.set();
    let (report, _) = cancelled_when("for (;;) {}", Stub::scripted(), reached);
    assert_eq!(report.stop, Stop::Cancelled, "{report:?}");
}

/// Scripts QuickJS cannot interrupt: a throwing executor swallows the interrupt, and some
/// built-ins loop without looking for one. The last can be interrupted.
const UNSTOPPABLE: [&str; 5] = [
    "for (;;) new Promise(() => { for (;;) {} })",
    "Array.prototype.join.call({ length: 2 ** 53 - 1 }, '')",
    "Array.prototype.reverse.call({ length: 2 ** 53 - 1 })",
    "Array.prototype.copyWithin.call({ length: 2 ** 53 - 1 }, 0, 1)",
    "const long = 'a'.repeat(1 << 26); for (;;) long.indexOf('b')",
];

#[test]
fn a_script_that_cannot_be_interrupted_is_ended_by_the_limit() {
    let bounds = Limits {
        sync: Duration::from_millis(500),
        ..limits()
    };
    for body in UNSTOPPABLE {
        let started = Instant::now();
        let report = run_in(&mut Stub::scripted(), &bounds, &CancelToken::new(), body);
        // The limit, and room for a busy machine.
        assert!(started.elapsed() < Duration::from_secs(10), "{body}");
        let error = "Error: Script execution timed out after 500ms";
        assert_eq!(
            (report.stop, error_of(&report)),
            (Stop::Error, error),
            "{body}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_script_that_cannot_be_interrupted_is_ended_by_cancelling() {
    let bounds = Limits {
        sync: Duration::from_secs(60),
        grace: Duration::from_millis(200),
        ..limits()
    };
    for script in UNSTOPPABLE {
        // Before the first wait, and after one.
        for body in [script.to_string(), format!("await agent('a'); {script}")] {
            let engine = Wrapped::new();
            let cancel = CancelToken::new();
            let token = cancel.clone();
            let pid_file = engine.pid_file();
            let canceller = std::thread::spawn(move || {
                in_its_loop(&pid_file);
                token.cancel();
                Instant::now()
            });
            let mut stub = Stub::scripted();
            let report = run_with(&engine.program, &mut stub, &bounds, &cancel, &body);
            let ended = Instant::now();
            let cancelled = canceller.join().unwrap();
            assert_eq!(
                (report.stop, error_of(&report)),
                (Stop::Cancelled, CANCELLED),
                "{body}"
            );
            // The grace, and room for a busy machine.
            assert!(ended - cancelled < Duration::from_secs(10), "{body}");
            assert!(gone(engine.pid()), "{body}: the engine is left");
        }
    }
}

/// An engine program that notes which process it is.
#[cfg(unix)]
struct Wrapped {
    folder: tempfile::TempDir,
    program: EngineProgram,
}

#[cfg(unix)]
fn script_file(folder: &std::path::Path, text: &str) -> String {
    let path = folder.join("engine");
    std::fs::write(&path, format!("#!/bin/sh\n{text}")).unwrap();
    ubume_testkit::make_executable(&path);
    path.to_string_lossy().into_owned()
}

#[cfg(unix)]
impl Wrapped {
    fn new() -> Wrapped {
        let folder = tempfile::tempdir().unwrap();
        let pid = folder.path().join("pid");
        let real = env!("CARGO_BIN_EXE_ubume-agent");
        let text = format!("echo $$ > '{}'\nexec '{real}' \"$@\"\n", pid.display());
        let program = engine_at(&script_file(folder.path(), &text));
        Wrapped { folder, program }
    }

    fn pid_file(&self) -> std::path::PathBuf {
        self.folder.path().join("pid")
    }

    fn pid(&self) -> u32 {
        let text = std::fs::read_to_string(self.pid_file()).unwrap();
        text.trim().parse().unwrap()
    }
}

#[cfg(unix)]
fn ps(arguments: &[&str]) -> String {
    let output = std::process::Command::new("ps").args(arguments).output();
    String::from_utf8_lossy(&output.unwrap().stdout).into_owned()
}

/// Waits for `found` to give something.
#[cfg(unix)]
fn await_that<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(started.elapsed() < PATIENCE, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until the engine has used a second of processor time: starting takes far less, so it
/// is in its loop.
#[cfg(unix)]
fn in_its_loop(pid_file: &std::path::Path) {
    await_that("the engine did not get into its loop", || {
        let pid = std::fs::read_to_string(pid_file).ok()?;
        let time = ps(&["-o", "time=", "-p", pid.trim()]);
        let seconds = time.trim().split(':').try_fold(0.0, |total, part| {
            part.parse::<f64>().ok().map(|part| total * 60.0 + part)
        })?;
        (seconds >= 1.0).then_some(())
    });
}

/// Whether the process is no longer running; one that only waits to be collected is not.
#[cfg(unix)]
fn gone(pid: u32) -> bool {
    let state = ps(&["-o", "state=", "-p", &pid.to_string()]);
    state.trim().is_empty() || state.trim().starts_with('Z')
}

/// The runtime of the two tests below, in a process of its own that can be killed, or whose
/// engine can be told apart from those of other tests.
#[cfg(unix)]
fn helper(mode: &str, folder: &std::path::Path) -> std::process::Child {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "helper_runtime", "--ignored", "--nocapture"])
        .env("UBUME_WORKFLOW_HELPER", mode)
        .env("UBUME_WORKFLOW_FOLDER", folder)
        .stdout(std::process::Stdio::piped());
    command.spawn().unwrap()
}

#[cfg(unix)]
#[test]
#[ignore = "run by the tests that kill it or its engine"]
fn helper_runtime() {
    let Ok(mode) = std::env::var("UBUME_WORKFLOW_HELPER") else {
        return;
    };
    if mode == "stuck" {
        let folder = std::env::var("UBUME_WORKFLOW_FOLDER").unwrap();
        let pid = std::path::Path::new(&folder).join("pid");
        let real = env!("CARGO_BIN_EXE_ubume-agent");
        let text = format!("echo $$ > '{}'\nexec '{real}' \"$@\"\n", pid.display());
        let program = engine_at(&script_file(std::path::Path::new(&folder), &text));
        let bounds = Limits {
            sync: Duration::from_secs(600),
            ..limits()
        };
        let body = UNSTOPPABLE[0];
        let mut stub = Stub::scripted();
        run_with(&program, &mut stub, &bounds, &CancelToken::new(), body);
        return;
    }
    let waiting = Arc::new(Meet::new(3));
    let script = "return await parallel([() => agent('t1'), () => agent('t2')])";
    let bench = Bench::new(stuck_children(script, Arc::clone(&waiting)));
    let parent = bench.agent("parent", bench.blueprint());
    parent.followup(bench::from_person("go")).unwrap().start();
    waiting.wait();
    println!("\nready");
    parent.when_idle();
    let (text, failed) = result_of(&parent);
    let want = "Error: workflow run failed: workflow worker failed: the engine process ended before the run did";
    assert!(failed && text.starts_with(want), "{text}");
    assert_only(&bench, &parent);
}

#[cfg(unix)]
#[test]
fn a_runtime_that_is_killed_leaves_no_engine() {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = helper("stuck", folder.path());
    let pid_file = folder.path().join("pid");
    in_its_loop(&pid_file);
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!gone(pid));
    // SIGKILL: the runtime gets no chance to end anything.
    runtime.kill().unwrap();
    runtime.wait().unwrap();
    await_that("the engine is left", || gone(pid).then_some(()));
}

#[cfg(unix)]
#[test]
fn an_engine_killed_from_outside_fails_the_run_and_leaves_no_child() {
    use std::io::BufRead;
    if !two_children_at_once() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = helper("agents", folder.path());
    let output = std::io::BufReader::new(runtime.stdout.take().unwrap());
    let mut lines = output.lines().map(Result::unwrap);
    assert!(
        lines.any(|line| line == "ready"),
        "the helper did not get there"
    );
    let processes = ps(&["-A", "-o", "pid=,ppid=,command="]);
    let engine = processes.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (pid, parent) = (fields.next()?, fields.next()?);
        let engine = parent == runtime.id().to_string() && line.ends_with(engine::ENGINE_ARGUMENT);
        engine.then(|| pid.to_string())
    });
    let engine = engine.expect("the engine of the helper");
    let kill = std::process::Command::new("kill")
        .args(["-9", &engine])
        .status();
    assert!(kill.unwrap().success());
    let rest: Vec<String> = lines.collect();
    assert!(runtime.wait().unwrap().success(), "{rest:?}");
}

/// An engine that is not one: it takes the two messages a run starts with and says `say`.
#[cfg(unix)]
fn fake_engine(folder: &std::path::Path, say: &str, then: &str) -> EngineProgram {
    let said = folder.join("say");
    std::fs::write(&said, say).unwrap();
    let text = format!(
        "read check\nread start\n/bin/cat '{}'\n{then}\n",
        said.display()
    );
    engine_at(&script_file(folder, &text))
}

#[cfg(unix)]
#[test]
fn nothing_an_engine_says_is_trusted() {
    let begun = "{\"type\":\"checked\",\"error\":null}\n{\"type\":\"waiting\"}\n";
    let agent = |seq: u64| {
        let request = json!({ "prompt": "p" }).to_string();
        let message = json!({ "type": "agent", "seq": seq, "late": false, "request": request });
        format!("{message}\n")
    };
    let done = "{\"type\":\"done\",\"stop\":\"completed\",\"value\":\"1\",\"error\":null,\"agents\":100000}\n";
    let said = [
        "this is not JSON\n".to_string(),
        "{\"type\":\"wrong\"}\n".to_string(),
        "{\"type\":\"waiting\"}\n".to_string(),
        "{\"type\":\"agent\",\"seq\":1,\"late\":false}\n".to_string(),
        agent(0),
        agent(1001),
        agent(1) + &agent(1),
        agent(1) + &agent(2) + &agent(3),
        done.to_string(),
        "{\"type\":\"done\",\"stop\":\"cancelled\",\"agents\":0}\n".to_string(),
    ];
    let bounds = Limits {
        concurrent: 2,
        sync: Duration::from_secs(60),
        ..limits()
    };
    let stays = "exec /bin/sleep 600";
    let cases = said
        .iter()
        .map(|say| (format!("{begun}{say}"), stays.to_string()))
        // It ends early, and writes a line without an end.
        .chain([
            (begun.to_string(), "exit 3".to_string()),
            (
                begun.to_string(),
                format!("/usr/bin/head -c 300000000 /dev/zero; {stays}"),
            ),
        ]);
    for (say, then) in cases {
        let folder = tempfile::tempdir().unwrap();
        let program = fake_engine(folder.path(), &say, &then);
        let mut stub = Stub::stuck();
        let started = Instant::now();
        let report = watched(|cancel| run_with(&program, &mut stub, &bounds, cancel, ""));
        assert_eq!(report.stop, Stop::Error, "{say} {then}: {report:?}");
        assert!(
            error_of(&report).starts_with("workflow worker failed: "),
            "{say} {then}: {report:?}"
        );
        assert!(started.elapsed() < PATIENCE, "{say} {then}");
        assert_eq!(stub.active.load(Ordering::SeqCst), 0, "{say} {then}");
    }
    // One that never gets past its first part, and reads nothing of a script too long for the
    // pipe to hold.
    let folder = tempfile::tempdir().unwrap();
    let program = engine_at(&script_file(folder.path(), "exec /bin/sleep 600\n"));
    let bounds = Limits {
        sync: Duration::from_millis(300),
        ..limits()
    };
    let long = " ".repeat(4 << 20);
    let report = run_with(
        &program,
        &mut Stub::scripted(),
        &bounds,
        &CancelToken::new(),
        &long,
    );
    let error = "Error: Script execution timed out after 300ms";
    assert_eq!((report.stop, error_of(&report)), (Stop::Error, error));
}

#[test]
fn a_child_the_script_does_not_wait_for_is_stopped() {
    let mut stub = Stub::scripted();
    let body = "agent('left'); await agent('waited for'); return 1";
    let report = run_in(&mut stub, &limits(), &CancelToken::new(), body);
    assert_eq!((report.stop, &report.value), (Stop::Completed, &json!(1)));
    let mut ends = stub.ends.clone();
    ends.sort();
    assert_eq!(ends, [(1, "cancelled"), (2, "completed")]);
    assert_eq!(stub.active.load(Ordering::SeqCst), 0);
    // A script that ends at once leaves no child behind, and none in the record.
    let mut stub = Stub::scripted();
    let report = run_in(
        &mut stub,
        &limits(),
        &CancelToken::new(),
        "agent('left'); return 1",
    );
    assert_eq!(report.stop, Stop::Completed);
    assert!(stub.members.is_empty() && stub.active.load(Ordering::SeqCst) == 0);
}

// ---- the tools, with real children ----

fn workflow_call(script: &str) -> Vec<StreamChunk> {
    let meta = json!({ "name": "check", "description": "d" });
    let arguments = json!({ "script": script, "meta": meta });
    calls(&[("call-1", "workflow", arguments)])
}

/// The result of the parent's one tool call.
fn result_of(agent: &Agent) -> (String, bool) {
    let results = results(agent);
    assert_eq!(results.len(), 1, "{results:?}");
    (results[0].1.clone(), results[0].2)
}

fn records(agent: &Agent) -> Vec<(String, Value)> {
    agent.session().with_log(|log| {
        let events = log.events().iter();
        let own = events.filter(|event| event.kind.starts_with("tool-workflow/"));
        own.map(|event| (event.kind.clone(), event.data.clone()))
            .collect()
    })
}

/// Whether a workflow here runs two children at once: it keeps two processors free, so a
/// computer with three or fewer runs them one after another.
fn two_children_at_once() -> bool {
    let enough = Limits::default().concurrent >= 2;
    if !enough {
        eprintln!("skipped: this computer has too few processors for two children at once");
    }
    enough
}

/// Lets `count` callers through together, and none before all of them are there.
struct Meet {
    count: usize,
    there: Mutex<usize>,
    all: Condvar,
}

impl Meet {
    fn new(count: usize) -> Meet {
        Meet {
            count,
            there: Mutex::new(0),
            all: Condvar::new(),
        }
    }

    fn wait(&self) {
        let mut there = self.there.lock().unwrap();
        *there += 1;
        self.all.notify_all();
        let waiting = |there: &mut usize| *there < self.count;
        let waited = self.all.wait_timeout_while(there, PATIENCE, waiting);
        assert!(!waited.unwrap().1.timed_out(), "they did not meet");
    }
}

#[test]
fn a_workflow_runs_children_side_by_side() {
    if !two_children_at_once() {
        return;
    }
    let meet = Arc::new(Meet::new(2));
    let both = Arc::clone(&meet);
    let bench = Bench::new(move |request, _| {
        let text = last_text(request);
        match text.as_str() {
            "go" => workflow_call(
                "phase('look'); log('two'); return await parallel([() => agent('one'), () => agent('two'), () => agent('fails')])",
            ),
            "one" | "two" => {
                both.wait();
                says(&format!("did {text}"))
            }
            "fails" => bench::fails("no"),
            _ => says("done"),
        }
    });
    let parent = bench.agent("parent", bench.blueprint());
    say(&parent, "go");
    let (text, failed) = result_of(&parent);
    let want = "workflow \"check\" completed (3 agents).\nReturn value:\n[\n  \"did one\",\n  \"did two\",\n  null\n]";
    assert_eq!((text.as_str(), failed), (want, false));
    let records = records(&parent);
    let run = records[0].1["runId"].as_str().unwrap().to_string();
    assert_eq!(records[0].1, json!({ "runId": run, "name": "check" }));
    let starts: Vec<&Value> = records
        .iter()
        .filter(|(kind, _)| kind == "tool-workflow/agent-start")
        .map(|(_, data)| data)
        .collect();
    let keys: Vec<&String> = starts[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["runId", "seq", "label", "phase", "childId"]);
    assert_eq!(starts.len(), 3);
    let mut ends: Vec<(u64, String)> = records
        .iter()
        .filter(|(kind, _)| kind == "tool-workflow/agent-end")
        .map(|(_, data)| {
            let outcome = data["outcome"].as_str().unwrap().to_string();
            (data["seq"].as_u64().unwrap(), outcome)
        })
        .collect();
    ends.sort();
    let want = [(1, "completed"), (2, "completed"), (3, "failed")];
    assert_eq!(ends, want.map(|(seq, outcome)| (seq, outcome.to_string())));
    let last = records.last().unwrap();
    assert_eq!(last.0, "tool-workflow/run-end");
    assert_eq!(last.1, json!({ "runId": run, "stopReason": "completed" }));
    assert_only(&bench, &parent);
}

/// Every child has been disposed of.
fn assert_only(bench: &Bench, parent: &Agent) {
    let requests = bench.requests.lock().unwrap().len();
    assert!(requests > 0);
    for line in bench.front.lines() {
        if let Some(rest) = line.strip_prefix("child started: ") {
            let child = rest.split(' ').next().unwrap();
            assert!(
                bench.runtime.agents().get(child).is_none(),
                "{child} is left"
            );
        }
    }
    assert!(bench.runtime.agents().get(parent.id()).is_some());
}

#[test]
fn a_workflow_gets_structured_results_and_reports_its_failures() {
    let bench = Bench::new(|request, _| {
        match last_text(request).as_str() {
        "go" => workflow_call(
            "const schema = { type: 'object', properties: { n: { type: 'integer' } }, required: ['n'] };
             return [await agent('count', { schema }), await agent('talk', { schema })]",
        ),
        "count" => calls(&[("call-2", "structured_output", json!({ "n": 3 }))]),
        "caps" => workflow_call("return await parallel(Array.from({ length: 4097 }, () => () => 1))"),
        "bad" => workflow_call("const a = 1\nthrow new Error('boom')"),
        "meta" => calls(&[(
            "call-1",
            "workflow",
            json!({ "script": "return 1", "meta": { "name": "", "description": "d" } }),
        )]),
        "talk" => says("three"),
        _ => says("done"),
    }
    });
    let run = |id: &str, prompt: &str| {
        let agent = bench.agent(id, bench.blueprint());
        say(&agent, prompt);
        let result = result_of(&agent);
        (result, records(&agent).len())
    };
    let ((text, failed), _) = run("parent", "go");
    let want = "workflow \"check\" completed (2 agents).\nReturn value:\n[\n  {\n    \"n\": 3\n  },\n  null\n]";
    assert_eq!((text.as_str(), failed), (want, false));
    let ((text, failed), records) = run("caps", "caps");
    let want = "Error: workflow run failed: WorkflowError: parallel() received 4097 items — over the per-call cap (4096); split the work or raise maxItemsPerCall in the engine config";
    assert!(failed && text.starts_with(want), "{text}");
    assert_eq!(records, 2);
    let ((text, _), _) = run("bad", "bad");
    assert!(
        text.starts_with("Error: workflow run failed: Error: boom\n    at "),
        "{text}"
    );
    assert!(text.contains("workflow:check:2:"), "{text}");
    let ((text, _), records) = run("meta", "meta");
    let want = "Error: invalid meta: meta.name must be a non-empty string";
    assert_eq!((text.as_str(), records), (want, 0));
}

/// A model whose children never answer before they are stopped. The count is of those waiting.
fn stuck_children(
    script: &'static str,
    waiting: Arc<Meet>,
) -> impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static {
    move |request, cancel| match last_text(request).as_str() {
        "go" => workflow_call(script),
        text if text.starts_with('t') => {
            let stopped = Latch::new();
            let set = stopped.clone();
            cancel.on_cancel(move || set.set());
            waiting.wait();
            assert!(stopped.wait_timeout(PATIENCE), "it was not stopped");
            Vec::new()
        }
        _ => says("done"),
    }
}

#[test]
fn cancelling_a_turn_ends_its_workflow_and_children() {
    if !two_children_at_once() {
        return;
    }
    // The test is the third to arrive.
    let waiting = Arc::new(Meet::new(3));
    let script = "return await parallel([() => agent('t1'), () => agent('t2')])";
    let bench = Bench::new(stuck_children(script, Arc::clone(&waiting)));
    let parent = bench.agent("parent", bench.blueprint());
    parent.followup(bench::from_person("go")).unwrap().start();
    waiting.wait();
    parent.cancel(json!({ "kind": "user" }));
    parent.when_idle();
    let (text, failed) = result_of(&parent);
    let want =
        "Error: workflow run was cancelled (workflow run cancelled: workflow signal aborted)";
    assert_eq!((text.as_str(), failed), (want, true));
    let records = records(&parent);
    let cancelled = records
        .iter()
        .filter(|(_, data)| data["outcome"] == "cancelled");
    assert_eq!(cancelled.count(), 2);
    assert_eq!(records.last().unwrap().1["stopReason"], "cancelled");
    assert_only(&bench, &parent);
}

/// The model of a ralph loop: round `n` reports `reports[n - 1]`, or fails without one.
fn ralph_model(
    arguments: Value,
    reports: Vec<Value>,
) -> impl Fn(&ModelRequest, &CancelToken) -> Vec<StreamChunk> + Send + Sync + 'static {
    move |request, _| {
        let text = last_text(request);
        if text == "go" {
            return calls(&[("call-1", "ralph", arguments.clone())]);
        }
        let Some((_, rest)) = text.split_once("Ralph round: ") else {
            return says("done");
        };
        let round: usize = rest.split(' ').next().unwrap().parse().unwrap();
        match reports.get(round - 1) {
            Some(report) => calls(&[("call-2", "structured_output", report.clone())]),
            None => bench::fails("no"),
        }
    }
}

fn going_on() -> Value {
    json!({ "status": "continue", "summary": "half", "evidence": [], "nextSteps": ["rest"], "blocker": "" })
}

fn ralph_result(arguments: Value, reports: Vec<Value>) -> (String, bool) {
    let bench = Bench::new(ralph_model(arguments, reports));
    let parent = bench.agent("parent", bench.blueprint());
    say(&parent, "go");
    assert!(records(&parent).is_empty());
    assert_eq!(entries(&parent, "turn/end").len(), 1);
    result_of(&parent)
}

#[test]
fn ralph_goes_round_until_a_child_is_done() {
    let done = json!({ "status": "complete", "summary": "all", "evidence": ["ran it"], "nextSteps": [], "blocker": "" });
    let objective = json!({ "objective": "  make it  " });
    let (text, failed) = ralph_result(objective.clone(), vec![going_on(), done]);
    let want = "Ralph worker reported completion after 2 rounds.\nFinal report:\n{\n  \"status\": \"complete\",\n  \"summary\": \"all\",\n  \"evidence\": [\n    \"ran it\"\n  ],\n  \"nextSteps\": [],\n  \"blocker\": \"\"\n}";
    assert_eq!((text.as_str(), failed), (want, false));
    let (text, failed) = ralph_result(objective, vec![going_on()]);
    let want = "Error: Ralph round 2 child failed before producing a structured report.\nLast successful handoff:\n{";
    assert!(failed && text.starts_with(want), "{text}");
    let one = json!({ "objective": "x", "maxRounds": 1 });
    let (text, _) = ralph_result(one, vec![going_on()]);
    let want = "Ralph reached its 1 round limit; the worker reported work remaining.";
    assert!(text.starts_with(want), "{text}");
    let many = json!({ "objective": "x", "maxRounds": 65 });
    let (text, _) = ralph_result(many, Vec::new());
    assert_eq!(
        text,
        "Error: Ralph maxRounds 65 exceeds the deployment ceiling 64"
    );
    let (text, _) = ralph_result(json!({ "objective": " " }), Vec::new());
    assert_eq!(text, "Error: Ralph objective must be a non-empty string");
}

#[test]
fn cancelling_a_turn_ends_a_ralph_loop() {
    let waiting = Arc::new(Meet::new(2));
    let child = Arc::clone(&waiting);
    let bench = Bench::new(move |request, cancel| {
        if last_text(request) == "go" {
            return calls(&[("call-1", "ralph", json!({ "objective": "x" }))]);
        }
        let stopped = Latch::new();
        let set = stopped.clone();
        cancel.on_cancel(move || set.set());
        child.wait();
        assert!(stopped.wait_timeout(PATIENCE), "it was not stopped");
        Vec::new()
    });
    let parent = bench.agent("parent", bench.blueprint());
    parent.followup(bench::from_person("go")).unwrap().start();
    waiting.wait();
    parent.cancel(json!({ "kind": "user" }));
    parent.when_idle();
    let want =
        "Error: Ralph workflow was cancelled (workflow run cancelled: workflow signal aborted)";
    assert_eq!(result_of(&parent), (want.to_string(), true));
    assert_only(&bench, &parent);
}
